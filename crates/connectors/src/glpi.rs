use async_trait::async_trait;
use serde_json::{Value as JsonValue, json};
use servcat_model::{TargetSystem, TicketProgress, TicketState};

use crate::{
    ConnectorError, DispatchResult, TicketConnector, http_client, limits, read_json, read_ticket,
    ticket_body::html_text,
};

/// GLPI REST API (`apirest.php`), session-token based. `base_url` is the
/// GLPI root (e.g. `https://glpi.example.com`), not the `apirest.php` path
/// itself. `app_token` is the API client's application token (GLPI Setup,
/// General, API); `user_token` is a per-user personal token (User Settings,
/// Remote access keys) used only to establish a session -- GLPI issues a
/// short-lived `Session-Token` for the actual `Ticket` creation call, which
/// this connector closes with `killSession` once dispatch completes.
pub struct GlpiConnector {
    client: reqwest::Client,
    base_url: String,
    app_token: String,
    user_token: String,
}

impl GlpiConnector {
    pub fn new(base_url: String, app_token: String, user_token: String) -> Self {
        Self {
            client: http_client(),
            base_url: base_url.trim_end_matches('/').to_string(),
            app_token,
            user_token,
        }
    }

    /// Uses `client` in place of the usual one.
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/apirest.php/{}", self.base_url, path)
    }

    async fn init_session(&self) -> Result<String, ConnectorError> {
        let response = self
            .client
            .get(self.api_url("initSession"))
            .header("App-Token", &self.app_token)
            .header("Authorization", format!("user_token {}", self.user_token))
            .timeout(limits::SESSION_OPEN)
            .send()
            .await?;
        let body = read_json(response).await?;

        body.get("session_token")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                ConnectorError::UnexpectedResponse(
                    "missing 'session_token' in GLPI response".into(),
                )
            })
    }

    async fn kill_session(&self, session_token: &str) {
        let result = self
            .client
            .get(self.api_url("killSession"))
            .header("App-Token", &self.app_token)
            .header("Session-Token", session_token)
            .timeout(limits::SESSION_CLOSE)
            .send()
            .await;
        if let Err(err) = result {
            tracing::warn!(error = %err, "failed to close GLPI session cleanly");
        }
    }

    fn ticket(&self, id: Option<&JsonValue>) -> Result<DispatchResult, ConnectorError> {
        let id = id.and_then(number).ok_or_else(|| {
            ConnectorError::UnexpectedResponse("missing ticket id in GLPI response".into())
        })?;
        Ok(DispatchResult {
            external_ticket_id: id.to_string(),
            external_ticket_url: Some(format!("{}/front/ticket.form.php?id={}", self.base_url, id)),
        })
    }

    async fn create(
        &self,
        session_token: &str,
        ticket: &JsonValue,
    ) -> Result<DispatchResult, ConnectorError> {
        let response = self
            .client
            .post(self.api_url("Ticket"))
            .header("App-Token", &self.app_token)
            .header("Session-Token", session_token)
            .json(&json!({ "input": ticket }))
            .send()
            .await?;
        self.ticket(read_json(response).await?.get("id"))
    }

    async fn search(
        &self,
        session_token: &str,
        reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError> {
        let response = self
            .client
            .get(self.api_url("search/Ticket"))
            .header("App-Token", &self.app_token)
            .header("Session-Token", session_token)
            .query(&[
                ("criteria[0][field]", SEARCH_CONTENT),
                ("criteria[0][searchtype]", "contains"),
                ("criteria[0][value]", reference),
                ("forcedisplay[0]", SEARCH_ID),
                ("range", "0-0"),
            ])
            .send()
            .await?;
        let body = read_json(response).await?;
        if !body.is_object() {
            return Err(ConnectorError::UnexpectedResponse(
                "GLPI search didn't return results".into(),
            ));
        }
        // An array, or an object keyed by item id, depending on version;
        // absent or empty when nothing matched.
        let first = match body.get("data") {
            Some(JsonValue::Array(rows)) => rows.first(),
            Some(JsonValue::Object(rows)) => rows.values().next(),
            _ => None,
        };
        first.map(|row| self.ticket(row.get(SEARCH_ID))).transpose()
    }

    async fn status(
        &self,
        session_token: &str,
        ticket_id: &str,
    ) -> Result<Option<TicketState>, ConnectorError> {
        let response = self
            .client
            .get(self.api_url(&format!("Ticket/{ticket_id}")))
            .header("App-Token", &self.app_token)
            .header("Session-Token", session_token)
            .send()
            .await?;
        let Some(ticket) = read_ticket(response).await? else {
            return Ok(None);
        };
        if number(&ticket["is_deleted"]) == Some(1) {
            return Ok(None);
        }
        let (progress, name) = match number(&ticket["status"]) {
            Some(1) => (TicketProgress::Submitted, "New"),
            Some(2) => (TicketProgress::InProgressIt, "Processing (assigned)"),
            Some(3) => (TicketProgress::InProgressIt, "Processing (planned)"),
            Some(4) => (TicketProgress::InProgressIt, "Pending"),
            Some(5) => (TicketProgress::Resolved, "Solved"),
            Some(6) => (TicketProgress::Closed, "Closed"),
            other => {
                return Err(ConnectorError::UnexpectedResponse(format!(
                    "unknown ticket status in GLPI response: {other:?}"
                )));
            }
        };
        Ok(Some(TicketState {
            progress,
            name: Some(name.into()),
            // GLPI's `date_mod` is in its own unstated timezone.
            updated_at: None,
        }))
    }

    async fn follow_up(
        &self,
        session_token: &str,
        ticket_id: &str,
        text: &str,
    ) -> Result<(), ConnectorError> {
        let response = self
            .client
            .post(self.api_url("ITILFollowup"))
            .header("App-Token", &self.app_token)
            .header("Session-Token", session_token)
            .json(&json!({ "input": {
                "itemtype": "Ticket",
                "items_id": ticket_id,
                "content": html_text(text),
            }}))
            .send()
            .await?;
        read_json(response).await.map(drop)
    }
}

/// Some GLPI versions give numbers as strings.
fn number(value: &JsonValue) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

/// GLPI's search-option numbers for a ticket's description and id.
const SEARCH_CONTENT: &str = "21";
const SEARCH_ID: &str = "2";

/// `payload` with the reference as a last line of its (HTML) description,
/// the one place every GLPI version can search without extra setup.
fn with_reference(payload: &JsonValue, reference: &str) -> JsonValue {
    let mut marked = payload.clone();
    if let Some(root) = marked.as_object_mut() {
        let content = root
            .get("content")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let content = format!("{content}<p>ServCat reference: {reference}</p>");
        root.insert("content".into(), JsonValue::String(content));
    }
    marked
}

#[async_trait]
impl TicketConnector for GlpiConnector {
    fn target_system(&self) -> TargetSystem {
        TargetSystem::Glpi
    }

    async fn dispatch(
        &self,
        payload: &JsonValue,
        reference: &str,
    ) -> Result<DispatchResult, ConnectorError> {
        let session_token = self.init_session().await?;
        let result = self
            .create(&session_token, &with_reference(payload, reference))
            .await;
        self.kill_session(&session_token).await;
        result
    }

    async fn find_existing(
        &self,
        reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError> {
        let session_token = self.init_session().await?;
        let result = self.search(&session_token, reference).await;
        self.kill_session(&session_token).await;
        result
    }

    async fn check(&self) -> Result<Option<String>, ConnectorError> {
        let session_token = self.init_session().await?;
        self.kill_session(&session_token).await;
        Ok(None)
    }

    fn reports_status(&self) -> bool {
        true
    }

    async fn fetch_status(&self, ticket_id: &str) -> Result<Option<TicketState>, ConnectorError> {
        let session_token = self.init_session().await?;
        let result = self.status(&session_token, ticket_id).await;
        self.kill_session(&session_token).await;
        result
    }

    fn accepts_comments(&self) -> bool {
        true
    }

    async fn add_comment(&self, ticket_id: &str, text: &str) -> Result<(), ConnectorError> {
        let session_token = self.init_session().await?;
        let result = self.follow_up(&session_token, ticket_id, text).await;
        self.kill_session(&session_token).await;
        result
    }
}

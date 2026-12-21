use async_trait::async_trait;
use serde_json::{Value as JsonValue, json};
use servcat_model::TargetSystem;

use crate::{ConnectorError, DispatchResult, TicketConnector, http_client, limits, read_json};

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
        // Search results give numbers as strings in some GLPI versions.
        let id = id
            .and_then(|id| id.as_u64().or_else(|| id.as_str()?.parse().ok()))
            .ok_or_else(|| {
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
}

use async_trait::async_trait;
use serde_json::{Value as JsonValue, json};
use servcat_model::{TargetSystem, TicketProgress, TicketState};

use crate::{
    ConnectorError, DispatchResult, TicketConnector, http_client, parse_time, read_json,
    read_ticket, rejects_field, ticket_body::html_text, with_tag,
};

/// Freshservice REST API v2 (`/api/v2/tickets`, API-key basic auth with a
/// dummy password, per Freshservice's docs). The rendered `field_mapping`
/// payload is the ticket object itself (`email`, `subject`, `description`,
/// `status`, `priority`, ...) -- as with Jira, which fields are required
/// varies per account and is exactly what an admin's mapping configures.
/// `description` is HTML (see `ticket_body`).
pub struct FreshserviceConnector {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
}

impl FreshserviceConnector {
    pub fn new(base_url: String, api_key: String) -> Self {
        Self {
            client: http_client(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
        }
    }

    async fn create(&self, ticket: &JsonValue) -> Result<DispatchResult, ConnectorError> {
        let response = self
            .client
            .post(format!("{}/api/v2/tickets", self.base_url))
            .basic_auth(&self.api_key, Some("X"))
            .json(ticket)
            .send()
            .await?;
        let body = read_json(response).await?;
        self.ticket(body.pointer("/ticket/id"))
    }

    fn ticket(&self, id: Option<&JsonValue>) -> Result<DispatchResult, ConnectorError> {
        let id = id.and_then(JsonValue::as_u64).ok_or_else(|| {
            ConnectorError::UnexpectedResponse("missing ticket id in Freshservice response".into())
        })?;
        Ok(DispatchResult {
            external_ticket_id: id.to_string(),
            external_ticket_url: Some(format!("{}/a/tickets/{}", self.base_url, id)),
        })
    }

    /// Uses `client` in place of the usual one.
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }
}

/// Fields Freshservice only takes as numbers. A mapping can only render
/// text.
const NUMBERS: &[&str] = &[
    "status",
    "priority",
    "source",
    "urgency",
    "impact",
    "group_id",
    "department_id",
    "requester_id",
    "responder_id",
    "workspace_id",
];

fn with_numbers(payload: &JsonValue) -> JsonValue {
    let mut payload = payload.clone();
    for field in NUMBERS {
        if let Some(value) = payload.get_mut(field)
            && let Some(number) = value.as_str().and_then(|s| s.trim().parse::<i64>().ok())
        {
            *value = json!(number);
        }
    }
    payload
}

#[async_trait]
impl TicketConnector for FreshserviceConnector {
    fn target_system(&self) -> TargetSystem {
        TargetSystem::Freshservice
    }

    /// Marked with a tag; as with Jira, the ticket still goes in without it
    /// if tags are refused.
    async fn dispatch(
        &self,
        payload: &JsonValue,
        reference: &str,
    ) -> Result<DispatchResult, ConnectorError> {
        let payload = &with_numbers(payload);
        match self.create(&with_tag(payload, "tags", reference)).await {
            Err(err) if rejects_field(&err, "tags") => {
                tracing::warn!(%reference, "Freshservice refused the ServCat tag; creating the ticket without it");
                self.create(payload).await
            }
            other => other,
        }
    }

    async fn find_existing(
        &self,
        reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError> {
        let response = self
            .client
            .get(format!("{}/api/v2/tickets/filter", self.base_url))
            .basic_auth(&self.api_key, Some("X"))
            .query(&[("query", format!("\"tag:'{reference}'\""))])
            .send()
            .await?;
        let body = read_json(response).await?;
        let tickets = body
            .get("tickets")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                ConnectorError::UnexpectedResponse(
                    "missing 'tickets' in Freshservice filter response".into(),
                )
            })?;
        tickets
            .first()
            .map(|ticket| self.ticket(ticket.get("id")))
            .transpose()
    }

    async fn check(&self) -> Result<Option<String>, ConnectorError> {
        let response = self
            .client
            .get(format!("{}/api/v2/tickets", self.base_url))
            .basic_auth(&self.api_key, Some("X"))
            .query(&[("per_page", "1")])
            .send()
            .await?;
        let body = read_json(response).await?;
        if !body["tickets"].is_array() {
            return Err(ConnectorError::UnexpectedResponse(
                "that isn't Freshservice's ticket list".into(),
            ));
        }
        Ok(None)
    }

    fn reports_status(&self) -> bool {
        true
    }

    async fn fetch_status(&self, ticket_id: &str) -> Result<Option<TicketState>, ConnectorError> {
        let response = self
            .client
            .get(format!("{}/api/v2/tickets/{ticket_id}", self.base_url))
            .basic_auth(&self.api_key, Some("X"))
            .send()
            .await?;
        let Some(body) = read_ticket(response).await? else {
            return Ok(None);
        };
        let ticket = &body["ticket"];
        if ticket["deleted"] == json!(true) {
            return Ok(None);
        }
        let (progress, name) = match ticket["status"].as_i64() {
            Some(2) => (TicketProgress::Submitted, Some("Open")),
            Some(3) => (TicketProgress::InProgressIt, Some("Pending")),
            Some(4) => (TicketProgress::Resolved, Some("Resolved")),
            Some(5) => (TicketProgress::Closed, Some("Closed")),
            // One the account added itself; only its number is given.
            Some(_) => (TicketProgress::InProgressIt, None),
            None => {
                return Err(ConnectorError::UnexpectedResponse(
                    "missing ticket status in Freshservice response".into(),
                ));
            }
        };
        Ok(Some(TicketState {
            progress,
            name: name.map(str::to_string),
            updated_at: parse_time(ticket.get("updated_at")),
        }))
    }

    fn accepts_comments(&self) -> bool {
        true
    }

    /// As a private note: Freshservice emails public ones to the ticket's
    /// requester, who is usually the person who wrote it.
    async fn add_comment(&self, ticket_id: &str, text: &str) -> Result<(), ConnectorError> {
        let response = self
            .client
            .post(format!(
                "{}/api/v2/tickets/{ticket_id}/notes",
                self.base_url
            ))
            .basic_auth(&self.api_key, Some("X"))
            .json(&json!({ "body": html_text(text), "private": true }))
            .send()
            .await?;
        read_json(response).await.map(drop)
    }
}

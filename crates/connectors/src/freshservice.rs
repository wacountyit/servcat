use async_trait::async_trait;
use serde_json::Value as JsonValue;
use servcat_model::TargetSystem;

use crate::{
    ConnectorError, DispatchResult, TicketConnector, http_client, read_json, rejects_field,
    with_tag,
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
}

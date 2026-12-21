use async_trait::async_trait;
use serde_json::Value as JsonValue;
use servcat_model::TargetSystem;

use crate::{ConnectorError, DispatchResult, TicketConnector, http_client};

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
}

#[async_trait]
impl TicketConnector for FreshserviceConnector {
    fn target_system(&self) -> TargetSystem {
        TargetSystem::Freshservice
    }

    async fn dispatch(&self, payload: &JsonValue) -> Result<DispatchResult, ConnectorError> {
        let url = format!("{}/api/v2/tickets", self.base_url);
        let response = self
            .client
            .post(&url)
            .basic_auth(&self.api_key, Some("X"))
            .json(payload)
            .send()
            .await?;

        let status = response.status();
        let body: JsonValue = response.json().await.unwrap_or(JsonValue::Null);
        if !status.is_success() {
            return Err(ConnectorError::RejectedByTarget {
                status: status.as_u16(),
                body: body.to_string(),
            });
        }

        let id = body
            .pointer("/ticket/id")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| {
                ConnectorError::UnexpectedResponse(
                    "missing 'ticket.id' in Freshservice response".into(),
                )
            })?;

        Ok(DispatchResult {
            external_ticket_id: id.to_string(),
            external_ticket_url: Some(format!("{}/a/tickets/{}", self.base_url, id)),
        })
    }
}

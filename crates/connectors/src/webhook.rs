use async_trait::async_trait;
use serde_json::Value as JsonValue;
use servcat_model::TargetSystem;

use crate::{ConnectorError, DispatchResult, TicketConnector, http_client, read_json};

/// Generic REST webhook: POSTs the rendered payload as JSON to a fixed URL
/// with an optional bearer token. Works with almost anything that can accept
/// a webhook (Freshservice, Zendesk, a custom internal queue, ...), which is
/// why it's the connector every other one can fall back to.
///
/// There is no way to ask an arbitrary receiver what it already has, so
/// delivery is at-least-once: a retry repeats the same `Idempotency-Key`
/// header, which the receiver can use to ignore a request it already handled.
///
/// The one from the server's environment may point anywhere. Ones set up in
/// the admin pages go through `Egress`.
pub struct WebhookConnector {
    client: reqwest::Client,
    url: String,
    bearer_token: Option<String>,
}

impl WebhookConnector {
    pub fn new(url: String, bearer_token: Option<String>) -> Self {
        Self {
            client: http_client(),
            url,
            bearer_token,
        }
    }

    /// Uses `client` in place of the usual one.
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }
}

#[async_trait]
impl TicketConnector for WebhookConnector {
    fn target_system(&self) -> TargetSystem {
        TargetSystem::Webhook
    }

    async fn dispatch(
        &self,
        payload: &JsonValue,
        reference: &str,
    ) -> Result<DispatchResult, ConnectorError> {
        let mut request = self
            .client
            .post(&self.url)
            .header("Idempotency-Key", reference)
            .json(payload);
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }

        let body = read_json(request.send().await?).await?;

        // Best-effort: use whatever identifier the receiving system returned,
        // if any; otherwise this is a fire-and-forget webhook with no ticket
        // identity to track.
        let external_ticket_id = body
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let external_ticket_url = body
            .get("url")
            .and_then(JsonValue::as_str)
            .map(str::to_string);

        Ok(DispatchResult {
            external_ticket_id,
            external_ticket_url,
        })
    }

    async fn find_existing(
        &self,
        _reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError> {
        Ok(None)
    }

    /// Any answer will do: only a real ticket would show more.
    async fn check(&self) -> Result<Option<String>, ConnectorError> {
        let request = self.client.request(reqwest::Method::OPTIONS, &self.url);
        let status = request.send().await?.status();
        Ok(Some(format!(
            "something answered (HTTP {}); send a test ticket to be sure",
            status.as_u16()
        )))
    }
}

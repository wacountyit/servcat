use async_trait::async_trait;
use serde_json::{Value as JsonValue, json};
use servcat_model::TargetSystem;

use crate::{
    ConnectorError, DispatchResult, TicketConnector, http_client, read_json, rejects_field,
    with_tag,
};

/// Jira Cloud/Server REST API (`/rest/api/3/issue`, API-token basic auth).
/// The rendered `field_mapping` payload is expected to already be shaped
/// like Jira's `fields` object (e.g. target fields `"project.key"`,
/// `"issuetype.name"`, `"summary"`, `"priority.name"`), since Jira's project
/// scheme, issue types and required custom fields vary per org/project and
/// are exactly what an admin configures via that mapping rather than code.
pub struct JiraConnector {
    client: reqwest::Client,
    base_url: String,
    email: String,
    api_token: String,
}

impl JiraConnector {
    pub fn new(base_url: String, email: String, api_token: String) -> Self {
        Self {
            client: http_client(),
            base_url: base_url.trim_end_matches('/').to_string(),
            email,
            api_token,
        }
    }

    async fn create(&self, fields: &JsonValue) -> Result<DispatchResult, ConnectorError> {
        let response = self
            .client
            .post(format!("{}/rest/api/3/issue", self.base_url))
            .basic_auth(&self.email, Some(&self.api_token))
            .json(&json!({ "fields": fields }))
            .send()
            .await?;
        self.issue(&read_json(response).await?)
    }

    fn issue(&self, issue: &JsonValue) -> Result<DispatchResult, ConnectorError> {
        let key = issue
            .get("key")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                ConnectorError::UnexpectedResponse("missing 'key' in Jira response".into())
            })?;
        Ok(DispatchResult {
            external_ticket_id: key.to_string(),
            external_ticket_url: Some(format!("{}/browse/{}", self.base_url, key)),
        })
    }
}

#[async_trait]
impl TicketConnector for JiraConnector {
    fn target_system(&self) -> TargetSystem {
        TargetSystem::Jira
    }

    /// Marked with a label. A project that doesn't allow labels on create
    /// still gets its ticket, just without one, so a repeat of it can't be
    /// detected.
    async fn dispatch(
        &self,
        payload: &JsonValue,
        reference: &str,
    ) -> Result<DispatchResult, ConnectorError> {
        match self.create(&with_tag(payload, "labels", reference)).await {
            Err(err) if rejects_field(&err, "labels") => {
                tracing::warn!(%reference, "Jira refused the ServCat label; creating the issue without it");
                self.create(payload).await
            }
            other => other,
        }
    }

    /// Jira's search can lag a little behind issue creation, which is why
    /// the server waits before asking.
    async fn find_existing(
        &self,
        reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError> {
        let response = self
            .client
            .get(format!("{}/rest/api/3/search/jql", self.base_url))
            .basic_auth(&self.email, Some(&self.api_token))
            .query(&[
                ("jql", format!("labels = \"{reference}\"").as_str()),
                ("fields", "key"),
                ("maxResults", "1"),
            ])
            .send()
            .await?;
        let body = read_json(response).await?;
        let issues = body
            .get("issues")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                ConnectorError::UnexpectedResponse(
                    "missing 'issues' in Jira search response".into(),
                )
            })?;
        issues.first().map(|issue| self.issue(issue)).transpose()
    }
}

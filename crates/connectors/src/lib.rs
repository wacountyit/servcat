pub mod egress;
pub mod field_mapping;
pub mod freshservice;
pub mod glpi;
pub mod jira;
pub mod target_fields;
pub mod ticket_body;
pub mod webhook;

#[cfg(test)]
mod timeout_tests;

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value as JsonValue;
use servcat_model::{TicketState, Timestamp};

pub use egress::Egress;
pub use field_mapping::{TemplateContext, render as render_field_mapping};
pub use freshservice::FreshserviceConnector;
pub use glpi::GlpiConnector;
pub use jira::JiraConnector;
pub use target_fields::{TargetField, target_fields, title_field};
pub use ticket_body::TicketSection;
pub use webhook::WebhookConnector;

/// Limits on calls to a target system. One whole attempt has to end well
/// inside the server's dispatch lease (`dispatch::LEASE_SECONDS`), or a
/// second worker could start sending the same ticket.
#[cfg(not(test))]
mod limits {
    use super::Duration;
    pub const CONNECT: Duration = Duration::from_secs(5);
    pub const REQUEST: Duration = Duration::from_secs(15);
    pub const SESSION_OPEN: Duration = Duration::from_secs(5);
    pub const SESSION_CLOSE: Duration = Duration::from_secs(3);
}

/// Shortened so the hung-target tests don't wait out the real limits.
#[cfg(test)]
mod limits {
    use super::Duration;
    pub const CONNECT: Duration = Duration::from_millis(500);
    pub const REQUEST: Duration = Duration::from_millis(500);
    pub const SESSION_OPEN: Duration = Duration::from_millis(500);
    pub const SESSION_CLOSE: Duration = Duration::from_millis(500);
}

/// The HTTP client every connector uses, so none can wait forever on a
/// target system that accepts a connection and never answers.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(limits::CONNECT)
        .timeout(limits::REQUEST)
        .build()
        .expect("HTTP client with static settings always builds")
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectorError {
    #[error("{}", describe_transport(.0))]
    Transport(#[source] reqwest::Error),

    #[error("target system rejected the request (HTTP {status}): {body}")]
    RejectedByTarget { status: u16, body: String },

    #[error("target system response could not be parsed: {0}")]
    UnexpectedResponse(String),

    #[error("connector misconfigured: {0}")]
    Config(String),
}

fn describe_transport(err: &reqwest::Error) -> String {
    if err.is_connect() {
        "couldn't connect to the target system".into()
    } else if err.is_timeout() {
        "the target system didn't answer in time".into()
    } else {
        format!("request to the target system failed: {err}")
    }
}

/// Drops the URL: this text is shown to staff, and a webhook's URL can
/// itself be a secret.
impl From<reqwest::Error> for ConnectorError {
    fn from(err: reqwest::Error) -> Self {
        ConnectorError::Transport(err.without_url())
    }
}

impl ConnectorError {
    /// Whether trying again later could help, as opposed to the target
    /// having understood the request and refused it.
    pub fn is_retryable(&self) -> bool {
        match self {
            ConnectorError::Transport(_) | ConnectorError::UnexpectedResponse(_) => true,
            ConnectorError::RejectedByTarget { status, .. } => {
                *status >= 500 || matches!(status, 408 | 425 | 429)
            }
            ConnectorError::Config(_) => false,
        }
    }

    /// Whether the ticket might exist despite the error.
    pub fn maybe_delivered(&self) -> bool {
        match self {
            ConnectorError::Transport(err) => !err.is_connect(),
            ConnectorError::UnexpectedResponse(_) => true,
            ConnectorError::RejectedByTarget { status, .. } => *status >= 500 || *status == 408,
            ConnectorError::Config(_) => false,
        }
    }
}

/// Parses a target's reply, or turns an error status into `RejectedByTarget`.
async fn read_json(response: reqwest::Response) -> Result<JsonValue, ConnectorError> {
    let status = response.status();
    let body: JsonValue = response.json().await.unwrap_or(JsonValue::Null);
    if !status.is_success() {
        return Err(ConnectorError::RejectedByTarget {
            status: status.as_u16(),
            body: body.to_string(),
        });
    }
    Ok(body)
}

/// As `read_json`, with "no such ticket" as `None`.
async fn read_ticket(response: reqwest::Response) -> Result<Option<JsonValue>, ConnectorError> {
    match read_json(response).await {
        Err(ConnectorError::RejectedByTarget {
            status: 404 | 410, ..
        }) => Ok(None),
        other => other.map(Some),
    }
}

/// Freshservice and Jira write a UTC offset differently (`Z`, `+0000`).
fn parse_time(value: Option<&JsonValue>) -> Option<Timestamp> {
    let text = value?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text)
        .or_else(|_| chrono::DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|t| t.to_utc())
}

/// Whether `err` is the target refusing `field` specifically (HTTP 400
/// naming it), e.g. a Jira project whose create screen has no labels.
fn rejects_field(err: &ConnectorError, field: &str) -> bool {
    matches!(err, ConnectorError::RejectedByTarget { status: 400, body }
        if body.contains(&format!("\"{field}\"")))
}

/// `payload` with `tag` added to its `field` array, for targets that can be
/// searched by label. A mapping can only render text, so an existing string
/// is read as a comma-separated list.
fn with_tag(payload: &JsonValue, field: &str, tag: &str) -> JsonValue {
    let mut tagged = payload.clone();
    if let Some(root) = tagged.as_object_mut() {
        let mut tags = match root.remove(field) {
            Some(JsonValue::Array(tags)) => tags,
            Some(JsonValue::String(text)) => text
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(JsonValue::from)
                .collect(),
            _ => Vec::new(),
        };
        tags.push(JsonValue::from(tag));
        root.insert(field.to_string(), JsonValue::Array(tags));
    }
    tagged
}

#[derive(Debug, Clone)]
pub struct DispatchResult {
    pub external_ticket_id: String,
    pub external_ticket_url: Option<String>,
}

/// Implemented once per target ticketing system. `payload` is the already
/// rendered/nested JSON object produced by `render_field_mapping` for that
/// workflow's `field_mapping` -- connectors should not need to know about
/// answers, templates, or the workflow graph at all.
#[async_trait]
pub trait TicketConnector: Send + Sync {
    fn target_system(&self) -> servcat_model::TargetSystem;

    /// Creates the ticket, marked with `reference` in whatever way
    /// `find_existing` can look up.
    async fn dispatch(
        &self,
        payload: &JsonValue,
        reference: &str,
    ) -> Result<DispatchResult, ConnectorError>;

    /// The ticket an earlier `dispatch` with this `reference` created, if
    /// any. Asked before trying again after a failure that may in fact have
    /// gone through.
    async fn find_existing(
        &self,
        reference: &str,
    ) -> Result<Option<DispatchResult>, ConnectorError>;

    /// Whether the target can be reached and takes our credentials, without
    /// leaving anything behind there. What it says about itself, if useful.
    async fn check(&self) -> Result<Option<String>, ConnectorError>;

    /// Whether `fetch_status` can answer.
    fn reports_status(&self) -> bool {
        false
    }

    /// The ticket's current status; `None` if it isn't there any more.
    async fn fetch_status(&self, _ticket_id: &str) -> Result<Option<TicketState>, ConnectorError> {
        Err(ConnectorError::Config(
            "this target can't be asked for a ticket's status".into(),
        ))
    }

    fn accepts_comments(&self) -> bool {
        false
    }

    /// Adds plain text to the ticket as a comment.
    async fn add_comment(&self, _ticket_id: &str, _text: &str) -> Result<(), ConnectorError> {
        Err(ConnectorError::Config(
            "this target doesn't take comments".into(),
        ))
    }
}

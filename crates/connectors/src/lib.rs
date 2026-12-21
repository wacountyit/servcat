pub mod field_mapping;
pub mod freshservice;
pub mod glpi;
pub mod jira;
pub mod ticket_body;
pub mod webhook;

#[cfg(test)]
mod timeout_tests;

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value as JsonValue;

pub use field_mapping::{TemplateContext, render as render_field_mapping};
pub use freshservice::FreshserviceConnector;
pub use glpi::GlpiConnector;
pub use jira::JiraConnector;
pub use ticket_body::TicketSection;
pub use webhook::WebhookConnector;

/// Limits on calls to a target system. Dispatch currently runs inside the
/// caller's HTTP request, which the server abandons after 30s (see
/// `routes::build_router`), leaving the ticket `pending` with nothing to
/// pick it up. So one whole dispatch has to finish or fail before that,
/// including GLPI's three calls: 5s + 15s + 3s.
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
    #[error("request to target system failed: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("target system rejected the request (HTTP {status}): {body}")]
    RejectedByTarget { status: u16, body: String },

    #[error("target system response could not be parsed: {0}")]
    UnexpectedResponse(String),

    #[error("connector misconfigured: {0}")]
    Config(String),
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

    async fn dispatch(&self, payload: &JsonValue) -> Result<DispatchResult, ConnectorError>;
}

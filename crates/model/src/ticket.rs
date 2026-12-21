use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{Id, TargetSystem, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchStatus {
    Pending,
    Sent,
    Failed,
    Acked,
}

sql_string_enum!(DispatchStatus {
    Pending => "pending",
    Sent => "sent",
    Failed => "failed",
    Acked => "acked",
});

impl Ticket {
    /// What this ticket is tagged with in the target system, so a later
    /// attempt can find it instead of creating a duplicate.
    pub fn reference(&self) -> String {
        format!("servcat-{}", self.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Ticket {
    pub id: Id,
    pub workflow_instance_id: Id,
    /// This and the payload are `None` when the ticket couldn't be prepared
    /// (see `last_error`).
    pub target_system: Option<TargetSystem>,
    pub rendered_payload_json: Option<JsonValue>,
    pub external_ticket_id: Option<String>,
    pub external_ticket_url: Option<String>,
    pub dispatch_status: DispatchStatus,
    pub attempts: i32,
    pub next_attempt_at: Option<Timestamp>,
    /// An attempt may have created the ticket without us hearing back.
    pub maybe_delivered: bool,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

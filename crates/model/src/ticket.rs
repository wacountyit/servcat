use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{Id, InstanceStatus, TargetSystem, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchStatus {
    Pending,
    Sent,
    Failed,
    Acked,
    /// Withdrawn before it was sent.
    Cancelled,
}

sql_string_enum!(DispatchStatus {
    Pending => "pending",
    Sent => "sent",
    Failed => "failed",
    Acked => "acked",
    Cancelled => "cancelled",
});

/// What a ticket's status in the ticketing system amounts to, whatever it's
/// called there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketProgress {
    Submitted,
    #[serde(alias = "in_progress")]
    InProgressIt,
    Resolved,
    Closed,
}

sql_string_enum!(TicketProgress {
    Submitted => "submitted",
    InProgressIt => "in_progress_it",
    Resolved => "resolved",
    Closed => "closed",
});

impl TicketProgress {
    pub fn instance_status(&self) -> InstanceStatus {
        match self {
            TicketProgress::Submitted => InstanceStatus::Submitted,
            TicketProgress::InProgressIt => InstanceStatus::InProgressIt,
            TicketProgress::Resolved => InstanceStatus::Resolved,
            TicketProgress::Closed => InstanceStatus::Closed,
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self, TicketProgress::Resolved | TicketProgress::Closed)
    }
}

/// A ticket's status as its ticketing system reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketState {
    pub progress: TicketProgress,
    /// What the ticketing system calls it, if it says.
    pub name: Option<String>,
    /// When the ticket last changed there, if it says.
    pub updated_at: Option<Timestamp>,
}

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
    /// The connection it goes through; `None` for the environment's.
    pub connector_id: Option<Id>,
    pub rendered_payload_json: Option<JsonValue>,
    pub external_ticket_id: Option<String>,
    pub external_ticket_url: Option<String>,
    pub dispatch_status: DispatchStatus,
    pub attempts: i32,
    pub next_attempt_at: Option<Timestamp>,
    /// An attempt may have created the ticket without us hearing back.
    pub maybe_delivered: bool,
    pub last_error: Option<String>,
    /// The last status seen in the target, if any (see `TicketState`).
    pub progress: Option<TicketProgress>,
    pub external_status: Option<String>,
    pub external_updated_at: Option<Timestamp>,
    pub next_status_check_at: Option<Timestamp>,
    pub status_failures: i32,
    pub status_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

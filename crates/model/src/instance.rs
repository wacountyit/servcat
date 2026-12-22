use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{Id, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceStatus {
    InProgress,
    AwaitingApproval,
    /// Answered and approved; its ticket is queued or being retried.
    Submitting,
    /// Its ticket is with IT, who haven't started. This and the next three
    /// follow the ticket's own status (see `TicketProgress`).
    Submitted,
    InProgressIt,
    Resolved,
    Closed,
    /// Finished as far as ServCat can tell: there's no ticket, or none whose
    /// status can be followed.
    Completed,
    Rejected,
    Cancelled,
    Failed,
}

sql_string_enum!(InstanceStatus {
    InProgress => "in_progress",
    AwaitingApproval => "awaiting_approval",
    Submitting => "submitting",
    Submitted => "submitted",
    InProgressIt => "in_progress_it",
    Resolved => "resolved",
    Closed => "closed",
    Completed => "completed",
    Rejected => "rejected",
    Cancelled => "cancelled",
    Failed => "failed",
});

impl InstanceStatus {
    pub const ALL: [InstanceStatus; 11] = [
        InstanceStatus::InProgress,
        InstanceStatus::AwaitingApproval,
        InstanceStatus::Submitting,
        InstanceStatus::Submitted,
        InstanceStatus::InProgressIt,
        InstanceStatus::Resolved,
        InstanceStatus::Closed,
        InstanceStatus::Completed,
        InstanceStatus::Rejected,
        InstanceStatus::Cancelled,
        InstanceStatus::Failed,
    ];

    /// Still going somewhere, whoever it's waiting on.
    pub fn is_open(&self) -> bool {
        matches!(
            self,
            InstanceStatus::InProgress
                | InstanceStatus::AwaitingApproval
                | InstanceStatus::Submitting
                | InstanceStatus::Submitted
                | InstanceStatus::InProgressIt
        )
    }

    /// Moves with the ticket's status in the ticketing system.
    pub fn follows_ticket(&self) -> bool {
        matches!(
            self,
            InstanceStatus::Submitted
                | InstanceStatus::InProgressIt
                | InstanceStatus::Resolved
                | InstanceStatus::Closed
        )
    }

    /// Human-readable label for UI surfaces (the web UI's request list/detail
    /// pages).
    pub fn label(&self) -> &'static str {
        match self {
            InstanceStatus::InProgress => "In progress",
            InstanceStatus::AwaitingApproval => "Awaiting approval",
            InstanceStatus::Submitting => "Submitting to IT",
            InstanceStatus::Submitted => "With IT",
            InstanceStatus::InProgressIt => "IT is working on it",
            InstanceStatus::Resolved => "Resolved",
            InstanceStatus::Closed => "Closed",
            InstanceStatus::Completed => "Completed",
            InstanceStatus::Rejected => "Rejected",
            InstanceStatus::Cancelled => "Cancelled",
            InstanceStatus::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct WorkflowInstance {
    pub id: Id,
    pub workflow_definition_id: Id,
    pub catalog_item_id: Id,
    /// Set on a request spawned by another one (see `FormField::child_service`).
    pub parent_instance_id: Option<Id>,
    pub requester_user_id: Id,
    pub status: InstanceStatus,
    pub current_step_id: String,
    pub answers_json: JsonValue,
    /// The accepted self-help attestation (a `SelfHelpRecord`), for a
    /// request started against a gated `troubleshooting` item.
    pub self_help_json: Option<JsonValue>,
    pub created_at: Timestamp,
    /// `None` while it's still being filled in.
    pub submitted_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    /// Set while an approver waits for the requester to answer a question.
    pub info_requested_at: Option<Timestamp>,
    pub info_requested_by: Option<Id>,
    /// When its answers, files and comments were deleted (`RetentionRules`).
    pub purged_at: Option<Timestamp>,
    /// Why it's exempt from that. Not for the requester to see.
    #[serde(skip_serializing, default)]
    pub hold_reason: Option<String>,
}

/// Which requests to list; `None` everywhere means all of them.
#[derive(Debug, Clone, Default)]
pub struct RequestFilter {
    pub requester: Option<Id>,
    pub state: Option<RequestState>,
    /// Leave out requests nobody has submitted yet.
    pub submitted_only: bool,
    pub catalog_item: Option<Id>,
    /// The requester's department.
    pub department: Option<Id>,
    /// Submitted at or after.
    pub from: Option<Timestamp>,
    /// Submitted strictly before.
    pub before: Option<Timestamp>,
    /// Open, and nothing has happened to it for this many days.
    pub stuck_days: Option<i64>,
    /// Matches the service, the requester's name or email, the ticket
    /// number, or a whole request id.
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestState {
    Open,
    Finished,
    /// Waiting for the requester to answer an approver.
    NeedsReply,
    Status(InstanceStatus),
}

/// One request in a list.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RequestSummary {
    pub id: Id,
    pub item_name: String,
    pub requester_name: String,
    pub department_name: Option<String>,
    pub status: InstanceStatus,
    pub needs_reply: bool,
    pub submitted_at: Timestamp,
    pub last_activity_at: Timestamp,
    pub external_ticket_id: Option<String>,
    pub external_ticket_url: Option<String>,
    pub external_status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartWorkflowInstance {
    pub catalog_item_id: Id,
    /// Required for a gated `troubleshooting` item (the server rejects the
    /// start with 422 without a valid one); ignored otherwise.
    #[serde(default)]
    pub self_help: Option<crate::SelfHelpAttestation>,
}

/// Answer(s) for the instance's current step: `{field_key, value}` for a
/// `Question` step, `{values: {field_key: value, ...}}` for a `Group`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum SubmitAnswer {
    Single {
        field_key: String,
        value: JsonValue,
    },
    Group {
        values: serde_json::Map<String, JsonValue>,
    },
}

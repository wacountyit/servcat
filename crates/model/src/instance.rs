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
    Completed,
    Rejected,
    Cancelled,
    Failed,
}

sql_string_enum!(InstanceStatus {
    InProgress => "in_progress",
    AwaitingApproval => "awaiting_approval",
    Submitting => "submitting",
    Completed => "completed",
    Rejected => "rejected",
    Cancelled => "cancelled",
    Failed => "failed",
});

impl InstanceStatus {
    /// Human-readable label for UI surfaces (the web UI's request list/detail
    /// pages).
    pub fn label(&self) -> &'static str {
        match self {
            InstanceStatus::InProgress => "In progress",
            InstanceStatus::AwaitingApproval => "Awaiting approval",
            InstanceStatus::Submitting => "Submitting to IT",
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
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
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

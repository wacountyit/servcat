//! Self-help checklists that gate `ServiceKind::Troubleshooting` catalog
//! items. The gate itself (what makes an attestation acceptable) lives in
//! the server crate's `self_help` module; these are just the shapes stored
//! in and read from the database and API.

use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp, sql_enum::sql_string_enum};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ServiceChecklist {
    pub id: Id,
    pub service_id: Id,
    /// Bumped on every edit to this checklist's items; an attestation must
    /// carry the current value.
    pub version: i32,
    pub intro_text: Option<String>,
    /// An inactive checklist doesn't gate anything, even on a
    /// `troubleshooting` item.
    pub active: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ChecklistItem {
    pub id: Id,
    pub checklist_id: Id,
    pub position: i32,
    pub label: String,
    /// Markdown subset, shown as a collapsible "How?" under the item.
    pub help_text: Option<String>,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ChecklistBypass {
    pub id: Id,
    pub checklist_id: Id,
    pub label: String,
    pub reason_code: String,
}

/// A checklist with its items (in `position` order) and bypass options, as
/// the gate, the web UI, and `GET /api/catalog/{id}/checklist` all need it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChecklistWithItems {
    #[serde(flatten)]
    pub checklist: ServiceChecklist,
    pub items: Vec<ChecklistItem>,
    pub bypasses: Vec<ChecklistBypass>,
}

impl ChecklistWithItems {
    pub fn required_item_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.items.iter().filter(|i| i.required).map(|i| i.id)
    }
}

/// What a requester submits to get past the gate: either every required
/// item of `checklist_version` checked, or a valid `bypass_reason_code`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelfHelpAttestation {
    pub checklist_version: Option<i32>,
    #[serde(default)]
    pub checked_item_ids: Vec<Id>,
    #[serde(default)]
    pub bypass_reason_code: Option<String>,
}

/// The accepted attestation as stored on the instance (`self_help_json`)
/// and reported in the outbound ticket: a snapshot of what the requester
/// saw, not a reference to rows that may since have been edited.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfHelpRecord {
    pub checklist_version: i32,
    pub items: Vec<SelfHelpRecordItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<SelfHelpRecordBypass>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfHelpRecordItem {
    pub label: String,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfHelpRecordBypass {
    pub reason_code: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecklistEventKind {
    Viewed,
    /// Every required item checked (recorded once per user per version, when
    /// their saved progress first becomes complete).
    Completed,
    /// A request was started after checking every required item.
    Submitted,
    /// A request was started via a bypass reason instead.
    Bypassed,
}

sql_string_enum!(ChecklistEventKind {
    Viewed => "viewed",
    Completed => "completed",
    Submitted => "submitted",
    Bypassed => "bypassed",
});

/// Admin-editable content for one checklist item, as submitted to `PUT
/// /api/catalog/{id}/checklist`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChecklistItemInput {
    pub label: String,
    #[serde(default)]
    pub help_text: Option<String>,
    #[serde(default = "default_true")]
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChecklistBypassInput {
    pub label: String,
    pub reason_code: String,
}

/// Full replacement of a service's checklist (the JSON API's shape; the web
/// admin UI edits items one at a time instead).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceChecklist {
    #[serde(default)]
    pub intro_text: Option<String>,
    #[serde(default = "default_true")]
    pub active: bool,
    pub items: Vec<ChecklistItemInput>,
    #[serde(default)]
    pub bypasses: Vec<ChecklistBypassInput>,
}

fn default_true() -> bool {
    true
}

/// Distinct users per event over the report window. `deflection_rate` is
/// the share of viewers who did not go on to submit (via the checklist or
/// a bypass) -- `None` with no viewers yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChecklistReport {
    pub days: i64,
    pub viewers: i64,
    pub completions: i64,
    pub submissions: i64,
    pub bypasses: i64,
    pub deflection_rate: Option<f64>,
}

impl ChecklistReport {
    pub fn from_counts(
        days: i64,
        viewers: i64,
        completions: i64,
        submissions: i64,
        bypasses: i64,
        deflected_viewers: i64,
    ) -> Self {
        Self {
            days,
            viewers,
            completions,
            submissions,
            bypasses,
            deflection_rate: (viewers > 0).then(|| deflected_viewers as f64 / viewers as f64),
        }
    }
}

/// One requester-attached file for a `File` field (`intake_uploads`).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct IntakeUpload {
    pub id: Id,
    pub workflow_instance_id: Id,
    pub field_key: String,
    pub original_filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    #[serde(skip_serializing)]
    pub storage_path: String,
    pub uploaded_by: Option<Id>,
    pub created_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deflection_rate_is_share_of_viewers_who_never_submitted() {
        let report = ChecklistReport::from_counts(90, 10, 6, 4, 1, 6);
        assert_eq!(report.deflection_rate, Some(0.6));
        assert_eq!(
            ChecklistReport::from_counts(90, 0, 0, 0, 0, 0).deflection_rate,
            None
        );
    }
}

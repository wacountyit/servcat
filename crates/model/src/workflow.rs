use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::{Id, Role, Timestamp, sql_enum::sql_string_enum};

/// External systems a rendered ticket can be dispatched to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetSystem {
    Jira,
    Glpi,
    Freshservice,
    Webhook,
}

sql_string_enum!(TargetSystem {
    Jira => "jira",
    Glpi => "glpi",
    Freshservice => "freshservice",
    Webhook => "webhook",
});

/// Row stored in `workflow_definitions`. `graph` is the parsed
/// `definition_json` column; `field_mapping` is the parsed
/// `field_mapping_json` column. Kept as separate typed fields at this layer
/// (rather than raw `JsonValue`) so the engine and connectors never have to
/// re-parse or guess at shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub id: Id,
    pub name: String,
    pub version: i32,
    pub graph: WorkflowGraph,
    pub field_mapping: Option<FieldMapping>,
    pub target_system: Option<TargetSystem>,
    /// Which of the target's connections; its default one if `None`.
    pub connector_id: Option<Id>,
    /// Whether this is the version its family offers.
    pub is_published: bool,
    /// When this version was first published. Until then it's a draft, and
    /// can be edited.
    pub published_at: Option<Timestamp>,
    /// How many times it has been saved.
    pub revision: i32,
    /// Written by the starter catalog, and not edited since.
    #[serde(skip_serializing, default)]
    pub seeded: bool,
    pub created_by: Option<Id>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewWorkflowDefinition {
    pub name: String,
    pub graph: WorkflowGraph,
    pub field_mapping: Option<FieldMapping>,
    pub target_system: Option<TargetSystem>,
    #[serde(default)]
    pub connector_id: Option<Id>,
}

impl WorkflowDefinition {
    pub fn is_draft(&self) -> bool {
        self.published_at.is_none()
    }
}

/// The step graph an admin authors (today via JSON, eventually via a
/// drag-and-drop builder). `entry_step_id` is where a new `WorkflowInstance`
/// starts; every `next`/`on_true`/`on_false`/`on_approve`/`on_reject` value
/// elsewhere in the graph must reference a valid step id. The engine
/// validates this at publish time, not at every step transition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowGraph {
    pub entry_step_id: String,
    pub steps: Vec<Step>,
}

impl WorkflowGraph {
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.id == id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    pub label: String,
    pub kind: StepKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepKind {
    /// Collects one answer keyed by `field_key` and stores it into the
    /// instance's `answers` map before moving to `next`.
    Question {
        field_key: String,
        input_type: InputType,
        required: bool,
        #[serde(default)]
        options: Vec<QuestionOption>,
        next: String,
    },
    /// Collects several answers on one screen (e.g. a set of yes/no
    /// questions, or a `CheckboxGroup` plus its follow-ups) and stores each
    /// under its own `field_key`. Every field is validated together, so a
    /// `show_if` can refer to another field in the same group.
    Group {
        fields: Vec<FormField>,
        next: String,
    },
    /// Pure control-flow node: evaluates `condition` against the instance's
    /// answers so far and branches without collecting new input.
    Branch {
        condition: Condition,
        on_true: String,
        on_false: String,
    },
    /// Pauses the instance until an approver acts. See `approvals` crate for
    /// resolution and resume logic.
    WaitForApproval {
        approver_resolution: ApproverResolution,
        on_approve: String,
        on_reject: String,
        /// Auto-expire (and treat as rejected) if untouched this long.
        timeout_seconds: Option<i64>,
    },
    /// Renders the workflow's `field_mapping` against the collected answers
    /// and hands the result to the connectors crate for dispatch.
    SubmitTicket { next: String },
    /// Terminal node.
    End { outcome: EndOutcome },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndOutcome {
    Completed,
    Rejected,
    Cancelled,
}

/// The answer shape each input type produces (see the workflow-engine
/// crate's `validate` module for the authoritative rules):
///
/// - `Text`/`TextArea`/`Date` (`YYYY-MM-DD`): a string
/// - `Number`: a number
/// - `Boolean`/`YesNo`/`Checkbox`: a bool
/// - `Select`/`Radio`: one option `value` string
/// - `MultiSelect`/`CheckboxGroup`: an array of option `value` strings
/// - `File`: an object describing a stored upload (`FileAnswer`)
///
/// `Boolean`/`MultiSelect` predate `YesNo`/`CheckboxGroup` and differ only
/// in how the web UI renders them (a dropdown and a free-text list).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Text,
    #[serde(alias = "textarea")]
    TextArea,
    Number,
    Boolean,
    Select,
    MultiSelect,
    Date,
    YesNo,
    /// A single on/off checkbox. Unchecked is `false`, not missing, so
    /// `required` has no effect on it.
    Checkbox,
    CheckboxGroup,
    Radio,
    File,
}

impl InputType {
    /// Choice inputs whose answers must be one of the field's `options`.
    pub fn has_options(&self) -> bool {
        matches!(
            self,
            InputType::Select
                | InputType::Radio
                | InputType::MultiSelect
                | InputType::CheckboxGroup
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionOption {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_text: Option<String>,
    /// Like `FormField::queue`, for one option of a `CheckboxGroup` /
    /// `MultiSelect` / `Select` / `Radio`: routes that option to a queue
    /// when it's chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
}

/// One input inside a `StepKind::Group`. Everything past `input_type` is
/// optional and skipped when serializing an unset value, so a graph that
/// doesn't use a feature serializes exactly as it did before that feature
/// existed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormField {
    pub field_key: String,
    pub label: String,
    pub input_type: InputType,
    #[serde(default = "default_required")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_text: Option<String>,
    /// Only shown, validated, and stored when this condition holds. A
    /// hidden field's submitted value is discarded rather than stored, and
    /// `required` doesn't apply to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_if: Option<ShowIf>,
    /// Limits for a `File` field; `FileConstraints::default()` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileConstraints>,
    /// Fulfillment queue to route this line item to (e.g. "Telephone &
    /// Mobile") when the answer is affirmative -- a yes/checked bool, a
    /// non-empty selection, or any text. The ticket body lists these under
    /// "Fulfillment tasks" so one request can name the separate pieces of
    /// work it needs from different teams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    /// Slug of another catalog item to open a linked child request for
    /// when this answer is affirmative (e.g. a laptop checkbox on a new-hire
    /// form opens a "New Computer Request"). The child runs that service's
    /// own approval chain rather than riding on the parent's approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_service: Option<String>,
}

fn default_required() -> bool {
    true
}

/// `{ "field": "mobile_provided", "equals": true }`. Holds when the
/// answer to `field` equals `equals`, or, for an array answer (a
/// `CheckboxGroup`), when it contains `equals`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShowIf {
    pub field: String,
    pub equals: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileConstraints {
    #[serde(default = "default_file_accept")]
    pub accept: Vec<String>,
    #[serde(default = "default_file_max_bytes")]
    pub max_bytes: u64,
}

impl Default for FileConstraints {
    fn default() -> Self {
        Self {
            accept: default_file_accept(),
            max_bytes: default_file_max_bytes(),
        }
    }
}

fn default_file_accept() -> Vec<String> {
    vec![
        "image/png".to_string(),
        "image/jpeg".to_string(),
        "image/webp".to_string(),
    ]
}

/// Server-wide ceiling, enforced on the upload itself before a field's own
/// `max_bytes` is checked. A field may set a lower limit, never a higher
/// one.
pub const MAX_INTAKE_UPLOAD_BYTES: u64 = 10 * 1024 * 1024;

fn default_file_max_bytes() -> u64 {
    MAX_INTAKE_UPLOAD_BYTES
}

/// The stored answer for a `File` field. Always filled in by the server
/// from its own `intake_uploads` row, never taken from the client as-is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAnswer {
    pub upload_id: Id,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: u64,
}

/// Who must act on a `WaitForApproval` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApproverResolution {
    /// A specific, fixed user.
    Static { user_id: Id },
    /// The requester's `manager_user_id`. Resolution fails the instance
    /// (rather than silently skipping approval) if the requester has none.
    ManagerOfRequester,
    /// Any active user holding `role` in the requester's department.
    RoleInDepartment { role: Role },
}

/// Simple boolean expression evaluated against an instance's `answers` JSON
/// object. Intentionally not a general expression language: it covers the
/// branching a catalog admin actually needs (a visual builder will only ever
/// emit these shapes), and it never executes admin-authored code.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Condition {
    Equals {
        field_key: String,
        value: JsonValue,
    },
    NotEquals {
        field_key: String,
        value: JsonValue,
    },
    Exists {
        field_key: String,
    },
    In {
        field_key: String,
        values: Vec<JsonValue>,
    },
    And {
        conditions: Vec<Condition>,
    },
    Or {
        conditions: Vec<Condition>,
    },
    Not {
        condition: Box<Condition>,
    },
}

/// Maps a target ticketing system's field name to a Tera template string,
/// rendered at dispatch time with the instance's answers, requester profile
/// and instance metadata in scope. Stored as `field_mapping_json`; letting an
/// org reconfigure e.g. their Jira project key/issue type/priority scheme
/// without a code change or redeploy.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FieldMapping(pub HashMap<String, String>);

impl FieldMapping {
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }
}

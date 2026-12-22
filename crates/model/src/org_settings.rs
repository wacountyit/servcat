use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// Organization-wide branding and auth-policy settings, editable at runtime
/// by an admin (`PATCH /admin/settings`) rather than baked into a redeploy.
/// Always exactly one row (`id = 1` in the backing table).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct OrgSettings {
    pub app_name: String,
    pub logo_url: Option<String>,
    pub allow_local_signup: bool,
    /// Passwords only work for accounts marked `User::break_glass`.
    pub sso_only: bool,
    /// IANA timezone name (e.g. `"America/Chicago"`) used only to render
    /// timestamps in the web UI and in notification emails -- every stored
    /// timestamp remains UTC regardless of this setting. Defaults to `"UTC"`.
    pub timezone: String,
    /// Approver group a request is routed to when its normal approver
    /// can't be resolved; `None` keeps the hard 409 (with the reason).
    pub fallback_approver_group_id: Option<crate::Id>,
    /// Who a requester should contact when their request can't be routed.
    pub support_contact: Option<String>,
    pub head_self_escalation: HeadSelfEscalation,
    /// A chain approval pending this many days gets a reminder (and, with
    /// `escalate_to_delegate`, is also offered to the department's delegate).
    pub approval_reminder_days: i32,
    pub escalate_to_delegate: bool,
    /// Departments, managers and leavers come from Entra ID (`server::directory`).
    pub directory_sync: bool,
    pub updated_at: Timestamp,
}

/// Where a department-head approval goes when the requester *is* that
/// department's head (nobody approves their own request).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HeadSelfEscalation {
    /// The parent department's head, falling back to the fallback group.
    #[default]
    ParentDepartment,
    FallbackGroup,
}

crate::sql_enum::sql_string_enum!(HeadSelfEscalation {
    ParentDepartment => "parent_department",
    FallbackGroup => "fallback_group",
});

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UpdateOrgSettings {
    pub app_name: Option<String>,
    pub allow_local_signup: Option<bool>,
    pub sso_only: Option<bool>,
    pub timezone: Option<String>,
}

/// The approval-routing half of `OrgSettings` (`PATCH
/// /api/admin/routing-settings`, `/admin/routing`). A full replacement:
/// `None` clears the fallback group / contact.
#[derive(Debug, Clone, Deserialize)]
pub struct RoutingSettings {
    pub fallback_approver_group_id: Option<crate::Id>,
    pub support_contact: Option<String>,
    #[serde(default)]
    pub head_self_escalation: HeadSelfEscalation,
    pub approval_reminder_days: i32,
    pub escalate_to_delegate: bool,
}

/// Unauthenticated projection served to a browser/Tauri app that doesn't
/// have a session yet, so it can render the org's name/seal and decide
/// whether to show a local sign-up option before login.
#[derive(Debug, Clone, Serialize)]
pub struct PublicConfig {
    pub app_name: String,
    pub logo_url: Option<String>,
    pub allow_local_signup: bool,
    pub sso_enabled: bool,
    pub sso_only: bool,
}

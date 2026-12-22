use serde::{Deserialize, Serialize};

use crate::{Id, Role, Timestamp, sql_enum::sql_string_enum};

/// Whoever signs in with `claim_value` among their Entra ID app roles or
/// groups gets `role_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DirectoryRoleMapping {
    /// An app role's value, or a group's object ID.
    pub claim_value: String,
    #[serde(rename = "role")]
    pub role_id: Role,
    /// What the group is called, since an object ID says nothing.
    #[serde(default)]
    pub description: Option<String>,
}

/// Which department people in Entra ID's `directory_name` belong to, where
/// the names differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DirectoryDepartmentMapping {
    pub directory_name: String,
    /// `None`: deliberately no department.
    pub department_id: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Applied,
    /// Would have deactivated too many people to do unasked, so changed
    /// nothing.
    Held,
    Failed,
}

sql_string_enum!(SyncStatus {
    Applied => "applied",
    Held => "held",
    Failed => "failed",
});

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DirectorySyncRun {
    pub id: Id,
    /// `None` if it ran by itself.
    pub started_by: Option<Id>,
    pub status: SyncStatus,
    pub error: Option<String>,
    pub plan_json: Option<String>,
    pub finished_at: Timestamp,
}

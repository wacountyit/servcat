use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Department {
    pub id: Id,
    pub name: String,
    /// Public URL to this department's seal/logo, overriding the org-wide
    /// one from `OrgSettings` wherever this department's identity is shown.
    /// Set via `POST /departments/{id}/logo`, not through `UpdateDepartment`.
    pub logo_url: Option<String>,
    pub parent_department_id: Option<Id>,
    /// Must hold `Role::DepartmentHead` (enforced on assignment, and that
    /// role can't be revoked while they're a head).
    pub head_user_id: Option<Id>,
    /// Covers the head's department-head approvals while
    /// `delegation_active` is set (and when a reminder escalates to them).
    pub delegate_user_id: Option<Id>,
    pub delegation_active: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewDepartment {
    pub name: String,
    pub parent_department_id: Option<Id>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateDepartment {
    pub name: Option<String>,
    pub parent_department_id: Option<Id>,
}

/// `PATCH /api/departments/{id}/head`: the full head/delegate assignment
/// (each `None` clears it).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DepartmentHeadAssignment {
    pub head_user_id: Option<Id>,
    pub delegate_user_id: Option<Id>,
    #[serde(default)]
    pub delegation_active: bool,
}

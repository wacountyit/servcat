use serde::{Deserialize, Serialize};

use crate::{Id, Timestamp, sql_enum::sql_string_enum};

/// Coarse-grained role used for authorization. A user can additionally be the
/// resolved approver for a specific step without holding the `approver` role
/// globally (see `ApproverResolution`); this field mainly gates admin/agent
/// surfaces of the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Requester,
    Approver,
    Agent,
    Admin,
    /// Eligible to be a department's head (`Department::head_user_id`).
    DepartmentHead,
}

sql_string_enum!(Role {
    Requester => "requester",
    Approver => "approver",
    Agent => "agent",
    Admin => "admin",
    DepartmentHead => "department_head",
});

impl Role {
    /// Human-readable label for UI surfaces (the web UI's nav/user badges,
    /// admin user list, etc.).
    pub fn label(&self) -> &'static str {
        match self {
            Role::Requester => "Requester",
            Role::Approver => "Approver",
            Role::Agent => "Agent",
            Role::Admin => "Admin",
            Role::DepartmentHead => "Department head",
        }
    }

    /// Every role, in the order the admin UI lists them.
    pub const ALL: [Role; 5] = [
        Role::Requester,
        Role::Approver,
        Role::DepartmentHead,
        Role::Agent,
        Role::Admin,
    ];

    /// Roles that are actually granted (stored in `user_roles`); everyone
    /// holds `Requester` implicitly.
    pub const GRANTABLE: [Role; 4] = [
        Role::Approver,
        Role::DepartmentHead,
        Role::Agent,
        Role::Admin,
    ];
}

/// The roles a user holds. Permissions are the union of these; `Requester`
/// is always implied, whether or not it's stored. Loaded with the `User`
/// row on every request (see `servcat_db::repositories::users`), so a role
/// change applies to the user's very next request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoleSet(Vec<Role>);

impl RoleSet {
    pub fn new(roles: impl IntoIterator<Item = Role>) -> Self {
        let mut list: Vec<Role> = roles
            .into_iter()
            .filter(|r| *r != Role::Requester)
            .collect();
        list.sort_by_key(|r| Role::ALL.iter().position(|a| a == r));
        list.dedup();
        Self(list)
    }

    pub fn has(&self, role: Role) -> bool {
        role == Role::Requester || self.0.contains(&role)
    }

    pub fn has_any(&self, roles: &[Role]) -> bool {
        roles.iter().any(|r| self.has(*r))
    }

    /// Granted roles only (never `Requester`).
    pub fn granted(&self) -> &[Role] {
        &self.0
    }

    /// The most privileged role held, for places that show a single role
    /// (e.g. the nav badge) and for the JSON API's legacy `role` field.
    pub fn primary(&self) -> Role {
        [
            Role::Admin,
            Role::Agent,
            Role::DepartmentHead,
            Role::Approver,
        ]
        .into_iter()
        .find(|r| self.0.contains(r))
        .unwrap_or(Role::Requester)
    }

    pub fn labels(&self) -> String {
        if self.0.is_empty() {
            return Role::Requester.label().to_string();
        }
        self.0
            .iter()
            .map(Role::label)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Decodes the comma-separated `GROUP_CONCAT(role_id)` the users
/// repository selects alongside each row (`NULL` when no role is granted).
impl TryFrom<Option<String>> for RoleSet {
    type Error = String;

    fn try_from(value: Option<String>) -> Result<Self, Self::Error> {
        let roles = value
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect::<Result<Vec<Role>, _>>()?;
        Ok(RoleSet::new(roles))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct User {
    pub id: Id,
    pub email: String,
    pub display_name: String,
    /// Kept up to date from Entra ID, if directory sync is on.
    pub job_title: Option<String>,
    /// Argon2id hash. `None` for SSO-only accounts.
    #[serde(skip_serializing)]
    pub password_hash: Option<String>,
    pub external_idp_subject: Option<String>,
    pub department_id: Option<Id>,
    pub manager_user_id: Option<Id>,
    #[sqlx(try_from = "Option<String>")]
    pub roles: RoleSet,
    /// Those of `roles` that came from an Entra ID group or app role.
    #[sqlx(try_from = "Option<String>")]
    #[serde(skip)]
    pub directory_roles: RoleSet,
    pub is_active: bool,
    /// Deactivated by directory sync, which will also undo it.
    #[serde(skip)]
    pub directory_deactivated: bool,
    /// May sign in with a password even when `OrgSettings::sso_only` is on.
    pub break_glass: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl User {
    pub fn has_role(&self, role: Role) -> bool {
        self.roles.has(role)
    }

    pub fn has_any_role(&self, roles: &[Role]) -> bool {
        self.roles.has_any(roles)
    }

    /// Whether this account could get in and run ServCat with single
    /// sign-on required but not working.
    pub fn is_emergency_admin(&self) -> bool {
        self.is_active && self.break_glass && self.password_hash.is_some() && self.is_admin()
    }

    pub fn is_admin(&self) -> bool {
        self.has_role(Role::Admin)
    }

    /// Admins and agents: may see any request, not only their own.
    pub fn is_staff(&self) -> bool {
        self.has_any_role(&[Role::Admin, Role::Agent])
    }
}

/// Safe-to-serialize projection of `User` for API responses; never carries
/// `password_hash` even by accident.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: Id,
    pub email: String,
    pub display_name: String,
    pub job_title: Option<String>,
    pub department_id: Option<Id>,
    pub manager_user_id: Option<Id>,
    /// The most privileged role held -- kept for API clients written
    /// against the single-role model; prefer `roles`.
    pub role: Role,
    pub roles: Vec<Role>,
    pub is_active: bool,
    pub break_glass: bool,
}

impl From<User> for UserProfile {
    fn from(u: User) -> Self {
        Self {
            id: u.id,
            email: u.email,
            display_name: u.display_name,
            job_title: u.job_title,
            department_id: u.department_id,
            manager_user_id: u.manager_user_id,
            role: u.roles.primary(),
            roles: u.roles.granted().to_vec(),
            is_active: u.is_active,
            break_glass: u.break_glass,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewUser {
    pub email: String,
    pub display_name: String,
    /// Plaintext password from the admin/registration form; hashed before
    /// it ever reaches the db crate. Omitted for SSO-provisioned accounts.
    pub password: Option<String>,
    pub external_idp_subject: Option<String>,
    pub department_id: Option<Id>,
    pub manager_user_id: Option<Id>,
    /// Roles to grant (`requester` is implied and may be omitted).
    #[serde(default)]
    pub roles: Vec<Role>,
    /// Single-role form accepted from older API clients; merged into
    /// `roles`.
    #[serde(default)]
    pub role: Option<Role>,
}

impl NewUser {
    pub fn all_roles(&self) -> RoleSet {
        RoleSet::new(self.roles.iter().copied().chain(self.role))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateUser {
    pub display_name: Option<String>,
    pub department_id: Option<Id>,
    pub manager_user_id: Option<Id>,
    /// Replaces the user's whole role set when present.
    #[serde(default)]
    pub roles: Option<Vec<Role>>,
    /// Single-role form accepted from older API clients: replaces the role
    /// set with just this role. Ignored when `roles` is also given.
    #[serde(default)]
    pub role: Option<Role>,
    pub is_active: Option<bool>,
    pub break_glass: Option<bool>,
}

impl UpdateUser {
    pub fn requested_roles(&self) -> Option<RoleSet> {
        match (&self.roles, self.role) {
            (Some(roles), _) => Some(RoleSet::new(roles.iter().copied())),
            (None, Some(role)) => Some(RoleSet::new([role])),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_sets_imply_requester_and_union_permissions() {
        let roles = RoleSet::try_from(Some("agent,department_head".to_string())).unwrap();
        assert!(roles.has(Role::Requester));
        assert!(roles.has(Role::Agent) && roles.has(Role::DepartmentHead));
        assert!(!roles.has(Role::Admin));
        assert!(roles.has_any(&[Role::Admin, Role::Agent]));
        assert_eq!(roles.primary(), Role::Agent);
        assert_eq!(roles.granted(), &[Role::DepartmentHead, Role::Agent]);
        assert_eq!(RoleSet::try_from(None).unwrap().primary(), Role::Requester);
        assert!(RoleSet::try_from(Some("wizard".to_string())).is_err());
        assert_eq!(
            RoleSet::new([Role::Requester, Role::Admin, Role::Admin]).granted(),
            &[Role::Admin]
        );
    }
}

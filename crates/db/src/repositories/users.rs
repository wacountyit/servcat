use servcat_model::{NewUser, Role, RoleSet, UpdateUser, User};
use uuid::Uuid;

use crate::{DbError, Pool};

/// `roles` is the user's granted roles as one comma-separated string,
/// decoded into a `RoleSet` (see its `TryFrom`), so every way of loading a
/// user carries their current roles without a second query.
const SELECT: &str = "SELECT id, email, display_name, job_title, password_hash, external_idp_subject, \
     department_id, manager_user_id, \
     (SELECT GROUP_CONCAT(ur.role_id ORDER BY ur.role_id) FROM user_roles ur \
      WHERE ur.user_id = users.id) AS roles, \
     (SELECT GROUP_CONCAT(ur.role_id) FROM user_roles ur \
      WHERE ur.user_id = users.id AND ur.from_directory) AS directory_roles, \
     is_active, directory_deactivated, break_glass, created_at, updated_at FROM users";

/// Inserts a new user. `password_hash` must already be an Argon2id hash
/// (or `None` for an SSO-only account) -- this layer never sees, hashes, or
/// logs a plaintext password.
pub async fn create(
    pool: &Pool,
    new: &NewUser,
    password_hash: Option<&str>,
) -> Result<User, DbError> {
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash, external_idp_subject, \
         department_id, manager_user_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&new.email)
    .bind(&new.display_name)
    .bind(password_hash)
    .bind(&new.external_idp_subject)
    .bind(new.department_id)
    .bind(new.manager_user_id)
    .execute(&mut *tx)
    .await?;
    for role in new.all_roles().granted() {
        sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES (?, ?)")
            .bind(id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    get_by_id(pool, id).await?.ok_or_else(|| DbError::NotFound {
        entity: "user",
        id: id.to_string(),
    })
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<User>, DbError> {
    let user = sqlx::query_as::<_, User>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(user)
}

pub async fn get_by_email(pool: &Pool, email: &str) -> Result<Option<User>, DbError> {
    let user = sqlx::query_as::<_, User>(&format!("{SELECT} WHERE email = ?"))
        .bind(email)
        .fetch_optional(pool)
        .await?;
    Ok(user)
}

pub async fn get_by_external_idp_subject(
    pool: &Pool,
    subject: &str,
) -> Result<Option<User>, DbError> {
    let user = sqlx::query_as::<_, User>(&format!("{SELECT} WHERE external_idp_subject = ?"))
        .bind(subject)
        .fetch_optional(pool)
        .await?;
    Ok(user)
}

pub async fn list(pool: &Pool, include_inactive: bool) -> Result<Vec<User>, DbError> {
    let sql = if include_inactive {
        format!("{SELECT} ORDER BY display_name")
    } else {
        format!("{SELECT} WHERE is_active = TRUE ORDER BY display_name")
    };
    let users = sqlx::query_as::<_, User>(&sql).fetch_all(pool).await?;
    Ok(users)
}

/// Users holding `role`, optionally narrowed to a single department -- used by
/// the approvals crate to resolve `ApproverResolution::RoleInDepartment`.
pub async fn list_active_by_role_in_department(
    pool: &Pool,
    role: Role,
    department_id: Uuid,
) -> Result<Vec<User>, DbError> {
    let users = sqlx::query_as::<_, User>(&format!(
        "{SELECT} WHERE EXISTS (SELECT 1 FROM user_roles r WHERE r.user_id = users.id AND r.role_id = ?) \
         AND department_id = ? AND is_active = TRUE ORDER BY display_name"
    ))
    .bind(role)
    .bind(department_id)
    .fetch_all(pool)
    .await?;
    Ok(users)
}

/// Note: `COALESCE` means `None` in the patch always leaves a field
/// unchanged; there's currently no way to explicitly clear
/// `department_id`/`manager_user_id` through this call (see
/// `set_department_and_manager` for that). Roles are not touched here --
/// use `set_roles`, which callers guard (last admin, current heads).
pub async fn update(pool: &Pool, id: Uuid, patch: &UpdateUser) -> Result<Option<User>, DbError> {
    sqlx::query(
        "UPDATE users SET \
            display_name = COALESCE(?, display_name), \
            department_id = COALESCE(?, department_id), \
            manager_user_id = COALESCE(?, manager_user_id), \
            directory_deactivated = directory_deactivated AND NOT COALESCE(?, FALSE), \
            is_active = COALESCE(?, is_active) \
         WHERE id = ?",
    )
    .bind(&patch.display_name)
    .bind(patch.department_id)
    .bind(patch.manager_user_id)
    .bind(patch.is_active)
    .bind(patch.is_active)
    .bind(id)
    .execute(pool)
    .await?;

    get_by_id(pool, id).await
}

/// Links a previously admin-provisioned, password-less account (created with
/// just an email, ahead of that person's first SSO login) to the IdP
/// subject asserted on that first login. Only called when the target row's
/// `external_idp_subject` is currently `NULL` -- see `routes/sso.rs`.
pub async fn link_external_idp_subject(
    pool: &Pool,
    id: Uuid,
    subject: &str,
) -> Result<Option<User>, DbError> {
    sqlx::query("UPDATE users SET external_idp_subject = ? WHERE id = ?")
        .bind(subject)
        .bind(id)
        .execute(pool)
        .await?;

    get_by_id(pool, id).await
}

pub async fn set_password_hash(pool: &Pool, id: Uuid, password_hash: &str) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET password_hash = ?, has_setup_password = FALSE WHERE id = ?")
        .bind(password_hash)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Notes that this is the account the server was installed with, until its
/// password is changed.
pub async fn mark_setup_password(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET has_setup_password = TRUE WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The email of an active account that still has its setup password.
pub async fn setup_account(pool: &Pool) -> Result<Option<String>, DbError> {
    let email = sqlx::query_scalar(
        "SELECT email FROM users WHERE has_setup_password AND is_active LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(email)
}

pub async fn set_break_glass(pool: &Pool, id: Uuid, break_glass: bool) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET break_glass = ? WHERE id = ?")
        .bind(break_glass)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deactivates rather than deletes: `WorkflowInstance.requester_user_id` and
/// `PendingApproval.approver_user_id` reference users with `ON DELETE
/// RESTRICT`, so a departed employee's history stays intact and auditable.
pub async fn deactivate(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET is_active = FALSE WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Replaces a user's granted roles with `roles`, recording `granted_by` on
/// each new grant, and returns `(granted, revoked)` so the caller can audit
/// each change. `Requester` is implied and never stored.
pub async fn set_roles(
    pool: &Pool,
    user_id: Uuid,
    roles: &RoleSet,
    granted_by: Option<Uuid>,
) -> Result<(Vec<Role>, Vec<Role>), DbError> {
    let mut tx = pool.begin().await?;
    let current: Vec<(String,)> =
        sqlx::query_as("SELECT role_id FROM user_roles WHERE user_id = ? FOR UPDATE")
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await?;
    let current: Vec<Role> = current
        .into_iter()
        .filter_map(|(r,)| r.parse().ok())
        .collect();
    let granted: Vec<Role> = roles
        .granted()
        .iter()
        .copied()
        .filter(|r| !current.contains(r))
        .collect();
    let revoked: Vec<Role> = current
        .iter()
        .copied()
        .filter(|r| !roles.granted().contains(r))
        .collect();
    for role in &granted {
        sqlx::query("INSERT INTO user_roles (user_id, role_id, granted_by) VALUES (?, ?, ?)")
            .bind(user_id)
            .bind(role)
            .bind(granted_by)
            .execute(&mut *tx)
            .await?;
    }
    for role in &revoked {
        sqlx::query("DELETE FROM user_roles WHERE user_id = ? AND role_id = ?")
            .bind(user_id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok((granted, revoked))
}

/// Active users holding `role`.
pub async fn count_active_with_role(pool: &Pool, role: Role) -> Result<i64, DbError> {
    let (count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM users u JOIN user_roles r ON r.user_id = u.id \
         WHERE r.role_id = ? AND u.is_active = TRUE",
    )
    .bind(role)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// See `User::is_emergency_admin`.
pub async fn count_emergency_admins(pool: &Pool) -> Result<i64, DbError> {
    let count = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users u JOIN user_roles r ON r.user_id = u.id \
         WHERE r.role_id = ? AND u.is_active AND u.break_glass AND u.password_hash IS NOT NULL",
    )
    .bind(Role::Admin)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

pub async fn list_by_department(pool: &Pool, department_id: Uuid) -> Result<Vec<User>, DbError> {
    let users = sqlx::query_as::<_, User>(&format!(
        "{SELECT} WHERE department_id = ? ORDER BY display_name"
    ))
    .bind(department_id)
    .fetch_all(pool)
    .await?;
    Ok(users)
}

/// Sets (or, with `None`, clears) a user's department and manager --
/// unlike `update`, which can only ever set them.
pub async fn set_department_and_manager(
    pool: &Pool,
    id: Uuid,
    department_id: Option<Uuid>,
    manager_user_id: Option<Uuid>,
) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET department_id = ?, manager_user_id = ? WHERE id = ?")
        .bind(department_id)
        .bind(manager_user_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Grants and takes away roles that come from Entra ID. One an admin granted
/// by hand is left alone either way. Returns what changed.
pub async fn sync_directory_roles(
    pool: &Pool,
    user_id: Uuid,
    grant: &[Role],
    revoke: &[Role],
) -> Result<(Vec<Role>, Vec<Role>), DbError> {
    let mut tx = pool.begin().await?;
    let (mut granted, mut revoked) = (Vec::new(), Vec::new());
    for role in grant {
        let added = sqlx::query(
            "INSERT IGNORE INTO user_roles (user_id, role_id, from_directory) VALUES (?, ?, TRUE)",
        )
        .bind(user_id)
        .bind(role)
        .execute(&mut *tx)
        .await?;
        if added.rows_affected() > 0 {
            granted.push(*role);
        }
    }
    for role in revoke {
        let removed = sqlx::query(
            "DELETE FROM user_roles WHERE user_id = ? AND role_id = ? AND from_directory",
        )
        .bind(user_id)
        .bind(role)
        .execute(&mut *tx)
        .await?;
        if removed.rows_affected() > 0 {
            revoked.push(*role);
        }
    }
    tx.commit().await?;
    Ok((granted, revoked))
}

/// What directory sync keeps up to date; `None` for a department or manager
/// leaves it as it is.
pub async fn set_directory_details(
    pool: &Pool,
    id: Uuid,
    department_id: Option<Uuid>,
    manager_user_id: Option<Uuid>,
    job_title: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE users SET department_id = COALESCE(?, department_id), \
             manager_user_id = COALESCE(?, manager_user_id), job_title = ? WHERE id = ?",
    )
    .bind(department_id)
    .bind(manager_user_id)
    .bind(job_title)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn set_active_from_directory(
    pool: &Pool,
    id: Uuid,
    is_active: bool,
) -> Result<(), DbError> {
    sqlx::query("UPDATE users SET is_active = ?, directory_deactivated = ? WHERE id = ?")
        .bind(is_active)
        .bind(!is_active)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

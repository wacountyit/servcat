//! Guarded user changes shared by the JSON API (`routes::users`) and the
//! admin UI (`web::pages::admin::users`): role grants/revokes (never
//! removing the last admin, never revoking `department_head` from someone
//! who still heads a department), deactivation (never the last admin), and
//! an audit entry for every change.

use serde_json::json;
use servcat_db::{
    Pool,
    repositories::{departments, org_settings, users},
};
use servcat_model::{Role, RoleSet, User};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
};

/// Replaces `target_id`'s roles with `roles`. Returns the updated user.
pub async fn set_roles(
    pool: &Pool,
    actor: &User,
    target_id: Uuid,
    roles: &RoleSet,
) -> Result<User, ApiError> {
    let target = users::get_by_id(pool, target_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;

    for role in target.roles.granted() {
        if !roles.has(*role) {
            ensure_can_revoke(pool, &target, *role).await?;
        }
    }

    let (granted, revoked) = users::set_roles(pool, target.id, roles, Some(actor.id)).await?;
    for (action, role) in granted
        .iter()
        .map(|r| ("user.role.grant", r))
        .chain(revoked.iter().map(|r| ("user.role.revoke", r)))
    {
        audit_trail::record(
            pool,
            Some(actor.id),
            action,
            Entity::new("user", target.id, &target.display_name),
            json!({ "role": role }),
        )
        .await?;
    }

    users::get_by_id(pool, target.id)
        .await?
        .ok_or(ApiError::Internal)
}

/// `Conflict` if taking `role` from `target` would leave ServCat without an
/// admin, or a department with a head who isn't one.
pub async fn ensure_can_revoke(pool: &Pool, target: &User, role: Role) -> Result<(), ApiError> {
    if role == Role::Admin {
        ensure_not_last_admin(pool, target).await?;
    }
    if role == Role::DepartmentHead {
        let headed = departments::list_headed_by(pool, target.id).await?;
        if !headed.is_empty() {
            return Err(ApiError::Conflict(format!(
                "{} is the head of {} -- assign a new head there before removing their \
                 department head role",
                target.display_name,
                headed
                    .iter()
                    .map(|d| format!("\"{}\"", d.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    Ok(())
}

async fn ensure_not_last_admin(pool: &Pool, target: &User) -> Result<(), ApiError> {
    if target.is_active && users::count_active_with_role(pool, Role::Admin).await? <= 1 {
        return Err(ApiError::Conflict(format!(
            "{} is the only active admin -- make someone else an admin first",
            target.display_name
        )));
    }
    ensure_not_last_emergency_admin(pool, target).await
}

/// With single sign-on required, somebody must be able to get in without it.
async fn ensure_not_last_emergency_admin(pool: &Pool, target: &User) -> Result<(), ApiError> {
    if target.is_emergency_admin()
        && org_settings::get(pool).await?.sso_only
        && users::count_emergency_admins(pool).await? <= 1
    {
        return Err(ApiError::Conflict(format!(
            "{} is the only emergency account with the admin role, and single sign-on is \
             required -- mark another one first",
            target.display_name
        )));
    }
    Ok(())
}

/// Lets an account use its password even when single sign-on is required.
pub async fn set_break_glass(
    pool: &Pool,
    actor: &User,
    target_id: Uuid,
    break_glass: bool,
) -> Result<(), ApiError> {
    let before = users::get_by_id(pool, target_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;
    if before.break_glass == break_glass {
        return Ok(());
    }
    if break_glass && before.password_hash.is_none() {
        return Err(ApiError::BadRequest(format!(
            "{} has no password, so can't be an emergency account",
            before.display_name
        )));
    }
    if !break_glass {
        ensure_not_last_emergency_admin(pool, &before).await?;
    }
    users::set_break_glass(pool, before.id, break_glass).await?;
    if !break_glass && org_settings::get(pool).await?.sso_only {
        crate::auth::revoke_all_sessions(pool, before.id).await?;
    }
    let after = users::get_by_id(pool, before.id)
        .await?
        .ok_or(ApiError::Internal)?;
    record_updated(pool, actor, &before, &after).await
}

/// Deactivating also counts as removing an admin.
pub async fn ensure_can_deactivate(
    pool: &Pool,
    actor: &User,
    target_id: Uuid,
) -> Result<(), ApiError> {
    if actor.id == target_id {
        return Err(ApiError::BadRequest(
            "you cannot deactivate your own account".into(),
        ));
    }
    if let Some(target) = users::get_by_id(pool, target_id).await?
        && target.has_role(Role::Admin)
    {
        ensure_not_last_admin(pool, &target).await?;
    }
    Ok(())
}

/// Deactivates an account and signs it out everywhere.
pub async fn deactivate(pool: &Pool, actor: &User, target_id: Uuid) -> Result<(), ApiError> {
    ensure_can_deactivate(pool, actor, target_id).await?;
    let target = users::get_by_id(pool, target_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;
    users::deactivate(pool, target.id).await?;
    crate::auth::revoke_all_sessions(pool, target.id).await?;
    audit_trail::record(
        pool,
        Some(actor.id),
        "user.deactivate",
        Entity::new("user", target.id, &target.display_name),
        json!({ "email": target.email }),
    )
    .await
}

pub async fn record_created(pool: &Pool, actor: &User, created: &User) -> Result<(), ApiError> {
    audit_trail::record(
        pool,
        Some(actor.id),
        "user.create",
        Entity::new("user", created.id, &created.display_name),
        json!({
            "email": created.email,
            "roles": created.roles,
            "department_id": created.department_id,
            "manager_user_id": created.manager_user_id,
        }),
    )
    .await
}

/// Role changes have their own entries (see `set_roles`), so take `before`
/// after making them.
pub async fn record_updated(
    pool: &Pool,
    actor: &User,
    before: &User,
    after: &User,
) -> Result<(), ApiError> {
    let entity = Entity::new("user", after.id, &after.display_name);
    audit_trail::record_change(pool, actor.id, "user.update", entity, before, after).await
}

/// Parses a submitted list of role ids.
pub fn parse_roles<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<RoleSet, ApiError> {
    let roles = values
        .into_iter()
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.parse::<Role>()
                .map_err(|_| ApiError::BadRequest(format!("'{v}' is not a role")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RoleSet::new(roles))
}

/// Sets a department's head and delegate. The head must be an active user
/// holding `Role::DepartmentHead`; the delegate must be active and someone
/// other than the head. Audited.
pub async fn assign_department_head(
    pool: &Pool,
    actor: &User,
    department_id: Uuid,
    assignment: &servcat_model::DepartmentHeadAssignment,
) -> Result<servcat_model::Department, ApiError> {
    let department = departments::get_by_id(pool, department_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("department not found".into()))?;

    if let Some(head_id) = assignment.head_user_id {
        let head = users::get_by_id(pool, head_id)
            .await?
            .filter(|u| u.is_active)
            .ok_or_else(|| {
                ApiError::BadRequest("the department head must be an active user".into())
            })?;
        if !head.has_role(Role::DepartmentHead) {
            return Err(ApiError::BadRequest(format!(
                "{} doesn't hold the Department head role -- grant it on the Users page first",
                head.display_name
            )));
        }
    }
    if let Some(delegate_id) = assignment.delegate_user_id {
        if Some(delegate_id) == assignment.head_user_id {
            return Err(ApiError::BadRequest(
                "the delegate must be someone other than the head".into(),
            ));
        }
        users::get_by_id(pool, delegate_id)
            .await?
            .filter(|u| u.is_active)
            .ok_or_else(|| ApiError::BadRequest("the delegate must be an active user".into()))?;
    }
    if assignment.delegation_active && assignment.delegate_user_id.is_none() {
        return Err(ApiError::BadRequest(
            "choose a delegate before turning delegation on".into(),
        ));
    }

    let updated = departments::set_head(
        pool,
        department.id,
        assignment.head_user_id,
        assignment.delegate_user_id,
        assignment.delegation_active,
    )
    .await?
    .ok_or(ApiError::Internal)?;
    crate::admin_ops::department_changed(
        pool,
        actor,
        "department.head.assign",
        &department,
        &updated,
    )
    .await?;
    Ok(updated)
}

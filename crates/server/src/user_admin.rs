//! Guarded user changes shared by the JSON API (`routes::users`) and the
//! admin UI (`web::pages::admin::users`): role grants/revokes (never
//! removing the last admin, never revoking `department_head` from someone
//! who still heads a department), deactivation (never the last admin), and
//! an audit entry for every change.

use servcat_db::{
    Pool,
    repositories::{audit, departments, users},
};
use servcat_model::{NewAuditLogEntry, Role, RoleSet, User};
use uuid::Uuid;

use crate::error::ApiError;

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

    if target.has_role(Role::Admin) && !roles.has(Role::Admin) {
        ensure_not_last_admin(pool, &target).await?;
    }
    if target.has_role(Role::DepartmentHead) && !roles.has(Role::DepartmentHead) {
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

    let (granted, revoked) = users::set_roles(pool, target.id, roles, Some(actor.id)).await?;
    for (action, role) in granted
        .iter()
        .map(|r| ("user.role.grant", r))
        .chain(revoked.iter().map(|r| ("user.role.revoke", r)))
    {
        audit::record(
            pool,
            &NewAuditLogEntry {
                actor_user_id: Some(actor.id),
                action: action.into(),
                entity_type: "user".into(),
                entity_id: Some(target.id.to_string()),
                metadata_json: Some(serde_json::json!({ "role": role })),
            },
        )
        .await?;
    }

    users::get_by_id(pool, target.id)
        .await?
        .ok_or(ApiError::Internal)
}

async fn ensure_not_last_admin(pool: &Pool, target: &User) -> Result<(), ApiError> {
    if target.is_active && users::count_active_with_role(pool, Role::Admin).await? <= 1 {
        return Err(ApiError::Conflict(format!(
            "{} is the only active admin -- make someone else an admin first",
            target.display_name
        )));
    }
    Ok(())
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
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor.id),
            action: "department.head.assign".into(),
            entity_type: "department".into(),
            entity_id: Some(department.id.to_string()),
            metadata_json: Some(serde_json::json!({
                "head_user_id": assignment.head_user_id,
                "delegate_user_id": assignment.delegate_user_id,
                "delegation_active": assignment.delegation_active,
            })),
        },
    )
    .await?;
    Ok(updated)
}

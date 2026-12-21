use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post, put},
};
use serde::Deserialize;
use servcat_db::repositories::approver_groups;
use servcat_model::{ApproverGroup, OrgSettings, Role, RoutingSettings};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    routing_admin::{self, GroupWithMembers, RoutingReport},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/routing-issues", get(issues))
        .route("/admin/routing-settings", put(update_settings))
        .route("/approver-groups", get(list_groups).post(create_group))
        .route("/approver-groups/{id}/members", put(set_members))
        .route("/approver-groups/{id}/delete", post(delete_group))
}

/// Users whose approvals can't be routed today (no manager, no
/// department, department without a head, ...) and departments without a
/// usable head.
async fn issues(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<RoutingReport>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(routing_admin::report(&state.pool).await?))
}

async fn update_settings(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(routing): Json<RoutingSettings>,
) -> Result<Json<OrgSettings>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        routing_admin::update_settings(&state.pool, &auth_user.0, &routing).await?,
    ))
}

async fn list_groups(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<GroupWithMembers>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(routing_admin::groups(&state.pool).await?))
}

#[derive(Deserialize)]
struct NewGroup {
    name: String,
    description: Option<String>,
}

async fn create_group(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new): Json<NewGroup>,
) -> Result<Json<ApproverGroup>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    routing_admin::validate_group_name(&new.name)?;
    let group = approver_groups::ensure(&state.pool, &new.name, new.description.as_deref()).await?;
    routing_admin::audit_group_change(
        &state.pool,
        &auth_user.0,
        &group,
        "approver_group.create",
        None,
    )
    .await?;
    Ok(Json(group))
}

#[derive(Deserialize)]
struct Members {
    user_ids: Vec<Uuid>,
}

/// Replaces the group's membership.
async fn set_members(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(members): Json<Members>,
) -> Result<Json<Vec<Uuid>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let group = approver_groups::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("approver group not found".into()))?;
    let current = approver_groups::members(&state.pool, id).await?;
    for user_id in current.iter().filter(|u| !members.user_ids.contains(u)) {
        approver_groups::remove_member(&state.pool, id, *user_id).await?;
        routing_admin::audit_group_change(
            &state.pool,
            &auth_user.0,
            &group,
            "approver_group.member.remove",
            Some(*user_id),
        )
        .await?;
    }
    for user_id in members.user_ids.iter().filter(|u| !current.contains(u)) {
        servcat_db::repositories::users::get_by_id(&state.pool, *user_id)
            .await?
            .ok_or_else(|| ApiError::BadRequest(format!("user {user_id} doesn't exist")))?;
        approver_groups::add_member(&state.pool, id, *user_id).await?;
        routing_admin::audit_group_change(
            &state.pool,
            &auth_user.0,
            &group,
            "approver_group.member.add",
            Some(*user_id),
        )
        .await?;
    }
    Ok(Json(approver_groups::members(&state.pool, id).await?))
}

async fn delete_group(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let group = approver_groups::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("approver group not found".into()))?;
    if routing_admin::DEFAULT_GROUPS
        .iter()
        .any(|(name, _)| *name == group.name)
    {
        return Err(ApiError::Conflict(format!(
            "\"{}\" backs a built-in approval step type and can't be deleted",
            group.name
        )));
    }
    approver_groups::delete(&state.pool, id).await?;
    routing_admin::audit_group_change(
        &state.pool,
        &auth_user.0,
        &group,
        "approver_group.delete",
        None,
    )
    .await?;
    Ok(())
}

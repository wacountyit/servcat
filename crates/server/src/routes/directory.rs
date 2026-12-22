use axum::{
    Json, Router,
    extract::State,
    routing::{get, post, put},
};
use serde::Deserialize;
use servcat_model::{DirectoryRoleMapping, Role};

use crate::{
    auth::AuthUser,
    directory::{self, Status, plan::Plan},
    error::ApiError,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/directory", get(status))
        .route("/admin/directory/check", post(check))
        .route("/admin/directory/apply", post(apply))
        .route("/admin/directory/turn-off", post(turn_off))
        .route("/admin/directory/role-mappings", put(set_role_mappings))
        .route("/admin/directory/departments", put(set_department))
}

async fn status(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Status>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(directory::status(&state).await?))
}

async fn check(auth_user: AuthUser, State(state): State<AppState>) -> Result<Json<Plan>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(directory::check(&state).await?))
}

async fn apply(auth_user: AuthUser, State(state): State<AppState>) -> Result<Json<Plan>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(directory::apply_checked(&state, &auth_user.0).await?))
}

async fn turn_off(auth_user: AuthUser, State(state): State<AppState>) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    directory::turn_off(&state, &auth_user.0).await
}

/// Replaces the whole list.
async fn set_role_mappings(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(mappings): Json<Vec<DirectoryRoleMapping>>,
) -> Result<Json<Vec<DirectoryRoleMapping>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        directory::set_role_mappings(&state.pool, &auth_user.0, &mappings).await?,
    ))
}

#[derive(Deserialize)]
struct DepartmentMapping {
    directory_name: String,
    /// `same_name`, `none`, `create`, or a department's id.
    target: String,
}

async fn set_department(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(mapping): Json<DepartmentMapping>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let target = mapping.target.parse()?;
    directory::set_department(&state, &auth_user.0, &mapping.directory_name, target).await
}

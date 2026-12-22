use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, put},
};
use serde::Deserialize;
use servcat_model::{RetentionRules, Role, WorkflowInstance};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    retention::{self, Overview, Saved},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/retention", get(show).put(save))
        .route("/instances/{id}/hold", put(hold).delete(release))
}

async fn show(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Overview>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(retention::overview(&state).await?))
}

#[derive(Deserialize)]
struct Save {
    #[serde(flatten)]
    rules: RetentionRules,
    #[serde(default)]
    confirm: bool,
}

async fn save(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<Save>,
) -> Result<Json<Overview>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    match retention::save(&state, &auth_user.0, &req.rules, req.confirm).await? {
        Saved::Done => Ok(Json(retention::overview(&state).await?)),
        Saved::NeedsConfirming(due) => Err(ApiError::Conflict(format!(
            "this would permanently clear {} requests within the hour; send \"confirm\": true to \
             go ahead",
            due.total
        ))),
    }
}

#[derive(Deserialize)]
struct Hold {
    reason: String,
}

async fn hold(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Hold>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        retention::set_hold(&state, &auth_user.0, id, Some(&req.reason)).await?,
    ))
}

async fn release(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        retention::set_hold(&state, &auth_user.0, id, None).await?,
    ))
}

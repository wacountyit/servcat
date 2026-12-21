use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::approvals as approvals_repo;
use servcat_model::{DecideApproval, PendingApproval, WorkflowInstance};
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, orchestrator, request_ops, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/approvals", get(list_mine))
        .route("/approvals/{id}/decide", post(decide))
        .route("/approvals/{id}/request-info", post(request_info))
}

async fn list_mine(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<PendingApproval>>, ApiError> {
    Ok(Json(
        approvals_repo::list_pending_for_approver(&state.pool, auth_user.0.id).await?,
    ))
}

async fn decide(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<DecideApproval>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    let approval =
        servcat_approvals::decide(&state.pool, id, auth_user.0.id, req.decision, req.comment)
            .await?;

    let deps = orchestrator::Deps::from_state(&state);
    let instance =
        orchestrator::resume_after_approval(&deps, &approval, Some(&auth_user.0)).await?;

    Ok(Json(instance))
}

#[derive(Deserialize)]
struct RequestInfo {
    comment: String,
}

async fn request_info(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<RequestInfo>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    Ok(Json(
        request_ops::request_info(&state, &auth_user.0, id, &req.comment).await?,
    ))
}

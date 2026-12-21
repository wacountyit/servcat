use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::workflow_definitions;
use servcat_model::{NewWorkflowDefinition, Role, WorkflowDefinition};
use uuid::Uuid;

use crate::{admin_ops, auth::AuthUser, error::ApiError, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/workflow-definitions", get(list).post(create))
        .route("/workflow-definitions/{id}/publish", post(publish))
        .route("/workflow-definitions/{id}/unpublish", post(unpublish))
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    published_only: bool,
}

async fn list(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<WorkflowDefinition>>, ApiError> {
    // Authoring/publishing a graph is an admin concern; only admins need the
    // full list including unpublished drafts.
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_definitions::list(&state.pool, query.published_only).await?,
    ))
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_def): Json<NewWorkflowDefinition>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        admin_ops::create_workflow(&state.pool, &auth_user.0, &new_def).await?,
    ))
}

async fn publish(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    admin_ops::set_workflow_published(&state.pool, &auth_user.0, id, true).await
}

async fn unpublish(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    admin_ops::set_workflow_published(&state.pool, &auth_user.0, id, false).await
}

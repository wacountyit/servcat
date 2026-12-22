use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value as JsonValue};
use servcat_db::repositories::workflow_definitions;
use servcat_model::{NewWorkflowDefinition, Role, WorkflowDefinition};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::ApiError,
    state::AppState,
    ticket_preview::{self, Preview, TestTicket},
    workflow_diff::{self, Diff},
    workflow_ops,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/workflow-definitions", get(list).post(create))
        .route("/workflow-definitions/preview", post(preview))
        .route("/workflow-definitions/test-ticket", post(test_ticket))
        .route(
            "/workflow-definitions/{id}",
            get(show).put(save).delete(discard),
        )
        .route("/workflow-definitions/{id}/draft", post(edit))
        .route("/workflow-definitions/{id}/copy", post(copy))
        .route("/workflow-definitions/{id}/diff", get(diff))
        .route("/workflow-definitions/{id}/publish", post(publish))
        .route("/workflow-definitions/{id}/unpublish", post(unpublish))
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    published_only: bool,
}

/// Every version of every workflow.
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

async fn show(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(workflow_ops::get(&state.pool, id).await?))
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_def): Json<NewWorkflowDefinition>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_ops::create(&state, &auth_user.0, &new_def).await?,
    ))
}

/// The workflow's draft, copied from this version if there isn't one.
async fn edit(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_ops::edit(&state.pool, &auth_user.0, id).await?,
    ))
}

#[derive(Deserialize)]
struct SaveRequest {
    /// The draft's `revision` when it was read; 409 if it has changed since.
    revision: i32,
    #[serde(flatten)]
    definition: NewWorkflowDefinition,
}

async fn save(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<SaveRequest>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_ops::save(&state, &auth_user.0, id, req.revision, &req.definition).await?,
    ))
}

async fn discard(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    workflow_ops::discard(&state.pool, &auth_user.0, id).await
}

#[derive(Deserialize)]
struct CopyRequest {
    name: String,
}

async fn copy(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<CopyRequest>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_ops::copy(&state, &auth_user.0, id, &req.name).await?,
    ))
}

#[derive(Deserialize)]
struct DiffQuery {
    from: Uuid,
}

async fn diff(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<Diff>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let from = workflow_ops::get(&state.pool, query.from).await?;
    let to = workflow_ops::get(&state.pool, id).await?;
    Ok(Json(workflow_diff::diff(&from, &to)))
}

async fn publish(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowDefinition>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        workflow_ops::publish(&state, &auth_user.0, id, None).await?,
    ))
}

async fn unpublish(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    workflow_ops::archive(&state.pool, &auth_user.0, id).await
}

#[derive(Deserialize)]
struct PreviewRequest {
    #[serde(flatten)]
    definition: NewWorkflowDefinition,
    /// In place of some of the sample answers.
    #[serde(default)]
    answers: Option<Map<String, JsonValue>>,
}

async fn preview(
    auth_user: AuthUser,
    Json(req): Json<PreviewRequest>,
) -> Result<Json<Preview>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    ticket_preview::preview(&req.definition, req.answers, &auth_user.0)
        .map(Json)
        .map_err(ApiError::BadRequest)
}

/// Creates a real ticket.
async fn test_ticket(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PreviewRequest>,
) -> Result<Json<TestTicket>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        ticket_preview::send_test(&state, &auth_user.0, &req.definition, req.answers).await?,
    ))
}

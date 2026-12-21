use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{instances, request_events};
use servcat_model::{
    FileAnswer, RequestEvent, StartWorkflowInstance, SubmitAnswer, WorkflowInstance,
};
use uuid::Uuid;

use crate::{
    auth::AuthUser, error::ApiError, intake_files, orchestrator, request_ops, state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/instances", get(list_mine).post(start))
        .route("/instances/{id}", get(get_one))
        .route("/instances/{id}/answers", post(submit_answer))
        .route("/instances/{id}/withdraw", post(withdraw))
        .route("/instances/{id}/timeline", get(timeline))
        .route("/instances/{id}/comments", post(comment))
        .route(
            "/instances/{id}/uploads/{field_key}",
            post(upload_file).layer(DefaultBodyLimit::max(
                intake_files::MAX_UPLOAD_REQUEST_BYTES,
            )),
        )
        .route("/instances/{id}/files/{upload_id}", get(download_file))
}

async fn start(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StartWorkflowInstance>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    let deps = orchestrator::Deps::from_state(&state);
    let instance = orchestrator::start_instance(
        &deps,
        req.catalog_item_id,
        &auth_user.0,
        req.self_help.as_ref(),
    )
    .await?;
    Ok(Json(instance))
}

async fn list_mine(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<WorkflowInstance>>, ApiError> {
    Ok(Json(
        instances::list_for_requester(&state.pool, auth_user.0.id).await?,
    ))
}

async fn get_one(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    Ok(Json(
        request_ops::load(&state.pool, &auth_user.0, id).await?,
    ))
}

#[derive(Deserialize)]
struct Withdraw {
    reason: Option<String>,
}

async fn withdraw(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<Withdraw>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    Ok(Json(
        request_ops::withdraw(&state, &auth_user.0, id, req.reason.as_deref()).await?,
    ))
}

async fn timeline(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<RequestEvent>>, ApiError> {
    request_ops::load(&state.pool, &auth_user.0, id).await?;
    Ok(Json(
        request_events::list_for_instance(&state.pool, id).await?,
    ))
}

#[derive(Deserialize)]
struct NewComment {
    comment: String,
}

async fn comment(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<NewComment>,
) -> Result<Json<Vec<RequestEvent>>, ApiError> {
    request_ops::comment(&state, &auth_user.0, id, &req.comment).await?;
    timeline(auth_user, State(state), Path(id)).await
}

async fn submit_answer(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(answer): Json<SubmitAnswer>,
) -> Result<Json<WorkflowInstance>, ApiError> {
    let deps = orchestrator::Deps::from_state(&state);
    let instance = match answer {
        SubmitAnswer::Single { field_key, value } => {
            orchestrator::submit_answer(&deps, id, &auth_user.0, &field_key, value).await?
        }
        SubmitAnswer::Group { values } => {
            orchestrator::submit_group(&deps, id, &auth_user.0, values).await?
        }
    };
    Ok(Json(instance))
}

/// Stores the raw request body as the file for `field_key` on the
/// instance's current step (same raw-body convention as the logo upload
/// routes, not multipart) and returns the value to submit for that field
/// -- `{"upload_id": ...}` is enough; the server fills in the rest. The
/// type is sniffed from the bytes; `X-Filename` is only used for display.
async fn upload_file(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path((id, field_key)): Path<(Uuid, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<FileAnswer>, ApiError> {
    let filename = headers
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("upload");
    let answer = intake_files::save(
        &state.pool,
        &state.uploads_dir,
        id,
        &auth_user.0,
        &field_key,
        filename,
        &body,
    )
    .await?;
    Ok(Json(answer))
}

async fn download_file(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path((id, upload_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let (upload, bytes) =
        intake_files::load_for_viewer(&state.pool, &state.uploads_dir, id, upload_id, &auth_user.0)
            .await?;
    Ok((intake_files::response_headers(&upload), bytes).into_response())
}

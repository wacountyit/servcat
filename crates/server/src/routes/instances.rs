use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use servcat_db::repositories::instances;
use servcat_model::{FileAnswer, StartWorkflowInstance, SubmitAnswer, WorkflowInstance};
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, intake_files, orchestrator, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/instances", get(list_mine).post(start))
        .route("/instances/{id}", get(get_one))
        .route("/instances/{id}/answers", post(submit_answer))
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
    let instance = instances::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;

    let is_owner = instance.requester_user_id == auth_user.0.id;
    let is_staff = auth_user.0.is_staff();
    if !is_owner
        && !is_staff
        && !servcat_db::repositories::approvals::is_involved_approver(
            &state.pool,
            instance.id,
            auth_user.0.id,
        )
        .await?
    {
        return Err(ApiError::Forbidden);
    }

    Ok(Json(instance))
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

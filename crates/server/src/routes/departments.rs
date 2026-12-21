use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, header},
    routing::{get, patch, post},
};
use servcat_db::repositories::departments;
use servcat_model::{
    Department, DepartmentHeadAssignment, NewDepartment, Role, UpdateDepartment, UserProfile,
};
use uuid::Uuid;

use crate::{admin_ops, auth::AuthUser, error::ApiError, state::AppState, uploads};

const MAX_LOGO_UPLOAD_BYTES: usize = 6 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/departments", get(list).post(create))
        .route("/departments/{id}", patch(update).delete(delete))
        .route("/departments/{id}/head", patch(assign_head))
        .route("/departments/{id}/members", get(members))
        .route(
            "/departments/{id}/logo",
            post(upload_logo).delete(remove_logo),
        )
        .layer(DefaultBodyLimit::max(MAX_LOGO_UPLOAD_BYTES))
}

async fn list(
    _auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Department>>, ApiError> {
    Ok(Json(departments::list(&state.pool).await?))
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_department): Json<NewDepartment>,
) -> Result<Json<Department>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        admin_ops::create_department(&state.pool, &auth_user.0, &new_department).await?,
    ))
}

async fn update(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(patch): Json<UpdateDepartment>,
) -> Result<Json<Department>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        admin_ops::update_department(&state.pool, &auth_user.0, id, &patch).await?,
    ))
}

async fn delete(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    admin_ops::delete_department(&state.pool, &auth_user.0, id).await
}

async fn upload_logo(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Department>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Content-Type header is required".into()))?;

    let current = admin_ops::department(&state.pool, id).await?;
    let logo_url = uploads::save_logo(
        &state.uploads_dir,
        "departments",
        &id.to_string(),
        content_type,
        body,
        current.logo_url.as_deref(),
    )
    .await?;

    Ok(Json(
        admin_ops::set_department_logo(&state.pool, &auth_user.0, &current, Some(&logo_url))
            .await?,
    ))
}

async fn remove_logo(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Department>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let current = admin_ops::department(&state.pool, id).await?;
    uploads::delete_logo(&state.uploads_dir, current.logo_url.as_deref()).await;

    Ok(Json(
        admin_ops::set_department_logo(&state.pool, &auth_user.0, &current, None).await?,
    ))
}

/// Replaces the department's head/delegate assignment (see
/// `user_admin::assign_department_head` for the rules).
async fn assign_head(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(assignment): Json<DepartmentHeadAssignment>,
) -> Result<Json<Department>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        crate::user_admin::assign_department_head(&state.pool, &auth_user.0, id, &assignment)
            .await?,
    ))
}

async fn members(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<UserProfile>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        servcat_db::repositories::users::list_by_department(&state.pool, id)
            .await?
            .into_iter()
            .map(UserProfile::from)
            .collect(),
    ))
}

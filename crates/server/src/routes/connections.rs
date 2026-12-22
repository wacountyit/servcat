use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post, put},
};
use serde::Serialize;
use servcat_model::Role;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    connections::{self, ConnectionForm, ConnectionView},
    connector_registry::Health,
    error::ApiError,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/connections", get(list).post(create))
        .route("/admin/connections/{id}", put(update).delete(remove))
        .route("/admin/connections/{id}/check", post(check))
        .route("/admin/connections/{id}/enable", post(enable))
        .route("/admin/connections/{id}/disable", post(disable))
}

async fn list(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ConnectionView>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let all = state.connectors.all();
    Ok(Json(
        all.iter().map(|c| connections::view(&state, c)).collect(),
    ))
}

#[derive(Serialize)]
struct Saved {
    id: Uuid,
    health: Health,
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(form): Json<ConnectionForm>,
) -> Result<Json<Saved>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let (id, health) = connections::save(&state, &auth_user.0, None, &form).await?;
    Ok(Json(Saved { id, health }))
}

async fn update(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(form): Json<ConnectionForm>,
) -> Result<Json<Saved>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let (id, health) = connections::save(&state, &auth_user.0, Some(id), &form).await?;
    Ok(Json(Saved { id, health }))
}

async fn remove(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    connections::delete(&state, &auth_user.0, id).await
}

async fn check(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Health>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let connection = connections::get(&state, id)?;
    Ok(Json(state.connectors.check(&connection).await))
}

async fn enable(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    connections::set_enabled(&state, &auth_user.0, id, true).await
}

async fn disable(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    connections::set_enabled(&state, &auth_user.0, id, false).await
}

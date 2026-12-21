use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, patch, post},
};
use serde::Deserialize;
use servcat_db::repositories::{notification_prefs, org_settings, users};
use servcat_model::{NewUser, NotificationKind, Role, UpdateUser, UserProfile};
use uuid::Uuid;

use crate::{
    auth::{AuthUser, hash_password},
    error::ApiError,
    state::AppState,
    user_admin,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/users/me", get(me))
        .route(
            "/users/me/notifications",
            get(notifications).put(set_notifications),
        )
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}", patch(update_user))
        .route("/users/{id}/deactivate", post(deactivate_user))
}

async fn me(AuthUser(user): AuthUser) -> Json<UserProfile> {
    Json(user.into())
}

/// Which optional emails you get: `{"submitted": true, ...}`.
async fn notifications(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
) -> Result<Json<HashMap<NotificationKind, bool>>, ApiError> {
    let off = notification_prefs::opted_out(&state.pool, user.id).await?;
    Ok(Json(
        NotificationKind::ALL
            .into_iter()
            .map(|kind| (kind, !off.contains(&kind)))
            .collect(),
    ))
}

/// Any left out stay as they are.
async fn set_notifications(
    AuthUser(user): AuthUser,
    State(state): State<AppState>,
    Json(wanted): Json<HashMap<NotificationKind, bool>>,
) -> Result<Json<HashMap<NotificationKind, bool>>, ApiError> {
    let mut off = notification_prefs::opted_out(&state.pool, user.id).await?;
    off.retain(|kind| !wanted.contains_key(kind));
    off.extend(wanted.iter().filter(|(_, on)| !**on).map(|(kind, _)| *kind));
    notification_prefs::set_opted_out(&state.pool, user.id, &off).await?;
    notifications(AuthUser(user), State(state)).await
}

#[derive(Deserialize)]
struct ListUsersQuery {
    #[serde(default)]
    include_inactive: bool,
}

async fn list_users(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ListUsersQuery>,
) -> Result<Json<Vec<UserProfile>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let users = users::list(&state.pool, query.include_inactive).await?;
    Ok(Json(users.into_iter().map(UserProfile::from).collect()))
}

async fn create_user(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_user): Json<NewUser>,
) -> Result<Json<UserProfile>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;

    if new_user.password.is_none()
        && new_user.external_idp_subject.is_none()
        && !org_settings::get(&state.pool).await?.sso_only
    {
        return Err(ApiError::BadRequest(
            "a new user needs either a password or an external_idp_subject".into(),
        ));
    }
    let password_hash = new_user
        .password
        .as_deref()
        .map(hash_password)
        .transpose()?;

    let created = users::create(&state.pool, &new_user, password_hash.as_deref()).await?;

    user_admin::record_created(&state.pool, &auth_user.0, &created).await?;
    Ok(Json(created.into()))
}

async fn update_user(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(patch): Json<UpdateUser>,
) -> Result<Json<UserProfile>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;

    if patch.is_active == Some(false) {
        user_admin::ensure_can_deactivate(&state.pool, &auth_user.0, id).await?;
    }
    if let Some(roles) = patch.requested_roles() {
        user_admin::set_roles(&state.pool, &auth_user.0, id, &roles).await?;
    }
    if let Some(break_glass) = patch.break_glass {
        user_admin::set_break_glass(&state.pool, &auth_user.0, id, break_glass).await?;
    }
    let before = users::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;
    let updated = users::update(&state.pool, id, &patch)
        .await?
        .ok_or_else(|| ApiError::NotFound("user not found".into()))?;

    user_admin::record_updated(&state.pool, &auth_user.0, &before, &updated).await?;
    Ok(Json(updated.into()))
}

async fn deactivate_user(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    user_admin::deactivate(&state.pool, &auth_user.0, id).await
}

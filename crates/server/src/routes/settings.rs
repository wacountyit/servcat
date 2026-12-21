use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, header},
    routing::{get, patch, post},
};
use servcat_db::repositories::org_settings;
use servcat_model::{OrgSettings, PublicConfig, Role, UpdateOrgSettings};

use crate::{admin_ops, auth::AuthUser, error::ApiError, state::AppState, uploads};

const MAX_LOGO_UPLOAD_BYTES: usize = 6 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new().route("/config", get(public_config)).merge(
        Router::new()
            .route("/admin/settings", patch(update_settings))
            .route(
                "/admin/settings/logo",
                post(upload_logo).delete(remove_logo),
            )
            .layer(DefaultBodyLimit::max(MAX_LOGO_UPLOAD_BYTES)),
    )
}

async fn public_config(State(state): State<AppState>) -> Result<Json<PublicConfig>, ApiError> {
    let settings = org_settings::get(&state.pool).await?;
    Ok(Json(PublicConfig {
        app_name: settings.app_name,
        logo_url: settings.logo_url,
        allow_local_signup: settings.allow_local_signup && !settings.sso_only,
        sso_enabled: state.sso.is_some(),
        sso_only: settings.sso_only,
    }))
}

async fn update_settings(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(patch): Json<UpdateOrgSettings>,
) -> Result<Json<OrgSettings>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    if let Some(tz) = &patch.timezone
        && !crate::timezone::is_valid(tz)
    {
        return Err(ApiError::BadRequest(format!(
            "'{tz}' is not a recognized IANA timezone name"
        )));
    }
    Ok(Json(
        admin_ops::update_settings(&state, &auth_user.0, &patch).await?,
    ))
}

fn content_type(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Content-Type header is required".into()))
}

async fn upload_logo(
    auth_user: AuthUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<OrgSettings>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let content_type = content_type(&headers)?;

    let current = org_settings::get(&state.pool).await?;
    let logo_url = uploads::save_logo(
        &state.uploads_dir,
        "org",
        "org",
        content_type,
        body,
        current.logo_url.as_deref(),
    )
    .await?;
    Ok(Json(
        admin_ops::set_logo(&state.pool, &auth_user.0, &current, Some(&logo_url)).await?,
    ))
}

async fn remove_logo(
    auth_user: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<OrgSettings>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let current = org_settings::get(&state.pool).await?;
    uploads::delete_logo(&state.uploads_dir, current.logo_url.as_deref()).await;
    Ok(Json(
        admin_ops::set_logo(&state.pool, &auth_user.0, &current, None).await?,
    ))
}

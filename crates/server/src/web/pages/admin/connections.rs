//! `/admin/connections`: the ticketing systems tickets can go to.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_model::{TargetSystem, User};
use uuid::Uuid;

use super::require_admin;
use crate::{
    connections::{self, ConnectionForm, ConnectionView},
    connector_registry::{TARGETS, target_label},
    error::ApiError,
    state::AppState,
    timezone::ago,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/connections", get(list).post(create))
        .route("/admin/connections/new/{target}", get(new))
        .route("/admin/connections/check/{target}", post(check_builtin))
        .route("/admin/connections/{id}", get(edit).post(update))
        .route("/admin/connections/{id}/check", post(check))
        .route("/admin/connections/{id}/enable", post(enable))
        .route("/admin/connections/{id}/disable", post(disable))
        .route("/admin/connections/{id}/delete", post(remove))
}

struct Row {
    view: ConnectionView,
    target: &'static str,
    /// "2 minutes ago".
    checked: String,
    ok: bool,
    detail: Option<String>,
    is_default: bool,
}

#[derive(Template)]
#[template(path = "admin/connections.html")]
struct ListTemplate {
    layout: Layout,
    admin_section: &'static str,
    rows: Vec<Row>,
    targets: Vec<(&'static str, &'static str)>,
    message: Option<&'static str>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ListQuery {
    done: Option<String>,
}

async fn list(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(query): Query<ListQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let message = match query.done.as_deref() {
        Some("saved") => Some("Saved, and tried. How it went is shown below."),
        Some("deleted") => Some("Deleted."),
        _ => None,
    };
    render(&state, &user, message, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    message: Option<&'static str>,
    error: Option<ApiError>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let rows = state
        .connectors
        .all()
        .iter()
        .map(|connection| {
            let view = connections::view(state, connection);
            let default = state.connectors.for_new(connection.target, None);
            Row {
                target: target_label(connection.target),
                checked: view
                    .health
                    .as_ref()
                    .map(|h| ago(&h.checked_at))
                    .unwrap_or_default(),
                ok: view.health.as_ref().is_some_and(|h| h.ok),
                detail: view.health.as_ref().and_then(|h| h.detail.clone()),
                is_default: default.is_ok_and(|d| d.id == connection.id),
                view,
            }
        })
        .collect();
    let code = error.as_ref().map_or(StatusCode::OK, |e| e.status_code());
    let page = html(ListTemplate {
        layout,
        admin_section: "connections",
        rows,
        targets: TARGETS
            .iter()
            .map(|t| (t.as_str(), target_label(*t)))
            .collect(),
        message,
        error: error.map(|e| e.to_string()),
    });
    Ok((code, page).into_response())
}

#[derive(Template)]
#[template(path = "admin/connection_edit.html")]
struct EditTemplate {
    layout: Layout,
    admin_section: &'static str,
    id: Option<Uuid>,
    target: &'static str,
    target_name: &'static str,
    name: String,
    url: String,
    url_hint: String,
    account: String,
    has_hook_secret: bool,
    /// Where its webhooks should be sent.
    hook_url: Option<String>,
    error: Option<String>,
}

async fn form_page(
    state: &AppState,
    user: &User,
    id: Option<Uuid>,
    target: TargetSystem,
    submitted: Option<(&ConnectionForm, ApiError)>,
) -> Result<Response, WebError> {
    let saved = id.map(|id| connections::get(state, id)).transpose()?;
    // A webhook's address may be a secret, so like one it's only replaced.
    let secret_url = target == TargetSystem::Webhook;
    let (name, url, account) = match (&submitted, &saved) {
        (Some((form, _)), _) => (
            form.name.clone(),
            if secret_url {
                String::new()
            } else {
                form.url.clone()
            },
            form.account.clone(),
        ),
        (None, Some(saved)) => (
            saved.name.clone(),
            if secret_url {
                String::new()
            } else {
                saved.settings.url.clone()
            },
            saved.settings.account.clone(),
        ),
        (None, None) => Default::default(),
    };
    let base = state.config.app_base_url.as_deref().unwrap_or("");
    let code = submitted
        .as_ref()
        .map_or(StatusCode::OK, |(_, e)| e.status_code());
    let page = html(EditTemplate {
        layout: Layout::load(state, user, "admin").await?,
        admin_section: "connections",
        id,
        target: target.as_str(),
        target_name: target_label(target),
        name,
        url,
        url_hint: saved
            .as_ref()
            .filter(|_| secret_url)
            .map(|s| s.settings.shown_url(target))
            .unwrap_or_default(),
        account,
        has_hook_secret: saved.as_ref().is_some_and(|s| s.hook_secret().is_some()),
        hook_url: id
            .filter(|_| target != TargetSystem::Glpi)
            .map(|id| format!("{}/api/hooks/connections/{id}", base.trim_end_matches('/'))),
        error: submitted.map(|(_, e)| e.to_string()),
    });
    Ok((code, page).into_response())
}

fn parse_target(target: &str) -> Result<TargetSystem, ApiError> {
    target
        .parse()
        .map_err(|_| ApiError::NotFound("page not found".into()))
}

async fn new(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(target): Path<String>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    form_page(&state, &user, None, parse_target(&target)?, None).await
}

async fn edit(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let target = connections::get(&state, id)?.target;
    form_page(&state, &user, Some(id), target, None).await
}

async fn create(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<ConnectionForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let target = parse_target(&form.target_system)?;
    save(&state, &user, None, target, &form).await
}

async fn update(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<ConnectionForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let target = connections::get(&state, id)?.target;
    save(&state, &user, Some(id), target, &form).await
}

async fn save(
    state: &AppState,
    user: &User,
    id: Option<Uuid>,
    target: TargetSystem,
    form: &ConnectionForm,
) -> Result<Response, WebError> {
    match connections::save(state, user, id, form).await {
        Ok(_) => Ok(Redirect::to("/admin/connections?done=saved").into_response()),
        Err(err @ (ApiError::BadRequest(_) | ApiError::Conflict(_))) => {
            form_page(state, user, id, target, Some((form, err))).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn finish(
    state: &AppState,
    user: &User,
    result: Result<(), ApiError>,
    done: &str,
) -> Result<Response, WebError> {
    match result {
        Ok(()) => Ok(Redirect::to(&format!("/admin/connections{done}")).into_response()),
        Err(err @ ApiError::Conflict(_)) => render(state, user, None, Some(err)).await,
        Err(err) => Err(err.into()),
    }
}

async fn check(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let connection = connections::get(&state, id)?;
    state.connectors.check(&connection).await;
    finish(&state, &user, Ok(()), "").await
}

async fn check_builtin(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(target): Path<String>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let connection = state
        .connectors
        .find(parse_target(&target)?, None)
        .ok_or_else(|| ApiError::NotFound("connection not found".into()))?;
    state.connectors.check(&connection).await;
    finish(&state, &user, Ok(()), "").await
}

async fn enable(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = connections::set_enabled(&state, &user, id, true).await;
    finish(&state, &user, result, "").await
}

async fn disable(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = connections::set_enabled(&state, &user, id, false).await;
    finish(&state, &user, result, "").await
}

async fn remove(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = connections::delete(&state, &user, id).await;
    finish(&state, &user, result, "?done=deleted").await
}

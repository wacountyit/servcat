//! `/admin/catalog/{id}/checklist`: the service's kind (whether it's gated
//! at all), its self-help checklist (intro, items, bypass options), and the
//! deflection report. Every item add/edit/reorder/delete bumps the
//! checklist's version, which invalidates outstanding attestations and
//! saved progress against the old list -- see `repositories::checklists`.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{catalog, checklists};
use servcat_model::{
    ChecklistReport, ChecklistWithItems, ServiceCatalogItem, ServiceKind, UpdateServiceCatalogItem,
    User,
};
use uuid::Uuid;

use crate::{
    error::ApiError,
    self_help,
    state::AppState,
    web::{
        layout::Layout,
        markdown,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/catalog/{id}/checklist", get(show))
        .route("/admin/catalog/{id}/checklist/kind", post(set_kind))
        .route(
            "/admin/catalog/{id}/checklist/settings",
            post(save_settings),
        )
        .route("/admin/catalog/{id}/checklist/items", post(add_item))
        .route(
            "/admin/catalog/{id}/checklist/items/{item_id}",
            post(edit_item),
        )
        .route(
            "/admin/catalog/{id}/checklist/items/{item_id}/delete",
            post(delete_item),
        )
        .route(
            "/admin/catalog/{id}/checklist/items/{item_id}/move",
            post(move_item),
        )
        .route("/admin/catalog/{id}/checklist/bypasses", post(add_bypass))
        .route(
            "/admin/catalog/{id}/checklist/bypasses/{bypass_id}/delete",
            post(delete_bypass),
        )
}

struct KindOption {
    value: &'static str,
    label: &'static str,
    selected: bool,
}

struct ItemRow {
    id: Uuid,
    label: String,
    help_text: String,
    help_preview: Option<String>,
    required: bool,
    is_first: bool,
    is_last: bool,
}

#[derive(Template)]
#[template(path = "admin/catalog_checklist.html")]
struct ChecklistAdminTemplate {
    layout: Layout,
    admin_section: &'static str,
    item: ServiceCatalogItem,
    kinds: Vec<KindOption>,
    checklist: ChecklistWithItems,
    items: Vec<ItemRow>,
    report: ChecklistReport,
    deflection_percent: String,
    report_days: i64,
    gating: bool,
    error: Option<String>,
}

async fn load_item(state: &AppState, id: Uuid) -> Result<ServiceCatalogItem, WebError> {
    Ok(catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?)
}

/// Every item gets a checklist row on first visit, so the forms below
/// always have a checklist id to edit against.
async fn ensure_checklist(state: &AppState, id: Uuid) -> Result<ChecklistWithItems, WebError> {
    if let Some(existing) = checklists::get_for_service(&state.pool, id).await? {
        return Ok(existing);
    }
    checklists::create(&state.pool, id, None).await?;
    Ok(checklists::get_for_service(&state.pool, id)
        .await?
        .ok_or(ApiError::Internal)?)
}

#[derive(Deserialize)]
struct ShowQuery {
    days: Option<i64>,
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ShowQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    render(&state, &user, id, query.days, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    id: Uuid,
    days: Option<i64>,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let item = load_item(state, id).await?;
    let checklist = ensure_checklist(state, id).await?;
    let report_days = days.unwrap_or(self_help::DEFAULT_REPORT_DAYS);
    let report = self_help::report(&state.pool, id, report_days).await?;
    let count = checklist.items.len();
    let items = checklist
        .items
        .iter()
        .enumerate()
        .map(|(i, entry)| ItemRow {
            id: entry.id,
            label: entry.label.clone(),
            help_text: entry.help_text.clone().unwrap_or_default(),
            help_preview: entry
                .help_text
                .as_deref()
                .filter(|t| !t.trim().is_empty())
                .map(markdown::to_html),
            required: entry.required,
            is_first: i == 0,
            is_last: i + 1 == count,
        })
        .collect();
    let kinds = ServiceKind::ALL
        .iter()
        .map(|k| KindOption {
            value: k.as_str(),
            label: k.label(),
            selected: *k == item.kind,
        })
        .collect();
    let gating = self_help::gating_checklist(&item, Some(&checklist)).is_some();
    let deflection_percent = report
        .deflection_rate
        .map(|r| format!("{:.0}%", r * 100.0))
        .unwrap_or_else(|| "--".to_string());
    let status = if error.is_some() {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    Ok((
        status,
        html(ChecklistAdminTemplate {
            layout,
            admin_section: "catalog",
            report_days: report.days,
            item,
            kinds,
            checklist,
            items,
            report,
            deflection_percent,
            gating,
            error,
        }),
    )
        .into_response())
}

fn back(id: Uuid, anchor: &str) -> Response {
    Redirect::to(&format!("/admin/catalog/{id}/checklist#{anchor}")).into_response()
}

async fn audit(state: &AppState, user: &User, id: Uuid, action: &str) -> Result<(), WebError> {
    let checklist = ensure_checklist(state, id).await?;
    self_help::record_checklist_change(&state.pool, user.id, id, action, &checklist).await?;
    Ok(())
}

#[derive(Deserialize)]
struct KindForm {
    kind: String,
}

async fn set_kind(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<KindForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let kind: ServiceKind = form
        .kind
        .parse()
        .map_err(|e: String| WebError(ApiError::BadRequest(e)))?;
    let before = load_item(&state, id).await?;
    let after = catalog::update(
        &state.pool,
        id,
        &UpdateServiceCatalogItem {
            name: None,
            description: None,
            summary: None,
            details: None,
            approval_label: None,
            target_value: None,
            target_unit: None,
            category: None,
            kind: Some(kind),
            icon: None,
            sort_order: None,
            is_active: None,
        },
    )
    .await?
    .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    if before.kind != after.kind {
        self_help::record_kind_change(&state.pool, user.id, &before, &after).await?;
    }
    Ok(back(id, "kind"))
}

#[derive(Deserialize)]
struct SettingsForm {
    intro_text: String,
    #[serde(default)]
    active: bool,
}

async fn save_settings(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<SettingsForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let checklist = ensure_checklist(&state, id).await?;
    let intro = form.intro_text.trim();
    checklists::update_settings(
        &state.pool,
        checklist.checklist.id,
        Some(intro).filter(|t| !t.is_empty()),
        form.active,
    )
    .await?;
    audit(&state, &user, id, "catalog.checklist.settings").await?;
    Ok(back(id, "settings"))
}

#[derive(Deserialize)]
struct ItemForm {
    label: String,
    #[serde(default)]
    help_text: String,
    #[serde(default)]
    required: bool,
}

async fn add_item(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<ItemForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    if form.label.trim().is_empty() {
        return render(
            &state,
            &user,
            id,
            None,
            Some("A step needs a label.".into()),
        )
        .await;
    }
    let checklist = ensure_checklist(&state, id).await?;
    checklists::add_item(
        &state.pool,
        checklist.checklist.id,
        form.label.trim(),
        Some(form.help_text.trim()).filter(|t| !t.is_empty()),
        form.required,
    )
    .await?;
    audit(&state, &user, id, "catalog.checklist.item.add").await?;
    Ok(back(id, "items"))
}

async fn edit_item(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<ItemForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    if form.label.trim().is_empty() {
        return render(
            &state,
            &user,
            id,
            None,
            Some("A step needs a label.".into()),
        )
        .await;
    }
    let checklist = ensure_checklist(&state, id).await?;
    checklists::update_item(
        &state.pool,
        checklist.checklist.id,
        item_id,
        form.label.trim(),
        Some(form.help_text.trim()).filter(|t| !t.is_empty()),
        form.required,
    )
    .await?;
    audit(&state, &user, id, "catalog.checklist.item.edit").await?;
    Ok(back(id, "items"))
}

async fn delete_item(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let checklist = ensure_checklist(&state, id).await?;
    checklists::delete_item(&state.pool, checklist.checklist.id, item_id).await?;
    audit(&state, &user, id, "catalog.checklist.item.delete").await?;
    Ok(back(id, "items"))
}

#[derive(Deserialize)]
struct MoveForm {
    direction: String,
}

async fn move_item(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<MoveForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let checklist = ensure_checklist(&state, id).await?;
    checklists::move_item(
        &state.pool,
        checklist.checklist.id,
        item_id,
        form.direction == "up",
    )
    .await?;
    audit(&state, &user, id, "catalog.checklist.item.move").await?;
    Ok(back(id, "items"))
}

#[derive(Deserialize)]
struct BypassForm {
    label: String,
    reason_code: String,
}

async fn add_bypass(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<BypassForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let label = form.label.trim();
    let code = form.reason_code.trim();
    if let Err(ApiError::BadRequest(message)) = self_help::validate_bypass(label, code) {
        return render(&state, &user, id, None, Some(message)).await;
    }
    let checklist = ensure_checklist(&state, id).await?;
    if checklist.bypasses.iter().any(|b| b.reason_code == code) {
        return render(
            &state,
            &user,
            id,
            None,
            Some(format!(
                "A bypass with reason code '{code}' already exists."
            )),
        )
        .await;
    }
    checklists::add_bypass(&state.pool, checklist.checklist.id, label, code).await?;
    audit(&state, &user, id, "catalog.checklist.bypass.add").await?;
    Ok(back(id, "bypasses"))
}

async fn delete_bypass(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, bypass_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let checklist = ensure_checklist(&state, id).await?;
    checklists::delete_bypass(&state.pool, checklist.checklist.id, bypass_id).await?;
    audit(&state, &user, id, "catalog.checklist.bypass.delete").await?;
    Ok(back(id, "bypasses"))
}

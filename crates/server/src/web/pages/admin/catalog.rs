use askama::Template;
use axum::{
    Form, Router,
    body::Bytes,
    extract::{Path, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{catalog, departments, workflow_definitions};
use servcat_model::{
    CatalogItemDetails, ItemAudience, NewServiceCatalogItem, Role, ServiceCatalogItem, ServiceKind,
    TargetUnit, UpdateServiceCatalogItem, WorkflowDefinition,
};
use uuid::Uuid;

use crate::{
    admin_ops, catalog_access,
    error::ApiError,
    state::AppState,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/catalog", get(list).post(create))
        .route("/admin/catalog/{id}/toggle", post(toggle))
        .route("/admin/catalog/{id}/edit", get(edit_form).post(edit))
        .route("/admin/catalog/{id}/visibility", post(set_visibility))
        .route("/admin/catalog/load-starter", post(load_starter))
}

#[derive(Template)]
#[template(path = "admin/catalog.html")]
struct CatalogAdminTemplate {
    layout: Layout,
    admin_section: &'static str,
    items: Vec<ServiceCatalogItem>,
    workflow_definitions: Vec<WorkflowDefinition>,
    seed_message: Option<String>,
    seed_item_count: usize,
}

#[derive(Deserialize)]
struct ListQuery {
    seed_added: Option<usize>,
    seed_upgraded: Option<usize>,
    seed_skipped: Option<usize>,
}

async fn list(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    axum::extract::Query(query): axum::extract::Query<ListQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let layout = Layout::load(&state, &user, "admin").await?;
    let items = catalog::list(&state.pool, true).await?;
    let definitions = workflow_definitions::list(&state.pool, true).await?;
    let seed_message = match (query.seed_added, query.seed_skipped) {
        (Some(added), Some(skipped)) => Some(format!(
            "Loaded the starter catalog: added {added} item{}, upgraded {}, skipped {skipped} \
             already present or customized.",
            if added == 1 { "" } else { "s" },
            query.seed_upgraded.unwrap_or(0)
        )),
        _ => None,
    };
    Ok(html(CatalogAdminTemplate {
        layout,
        admin_section: "catalog",
        items,
        workflow_definitions: definitions,
        seed_message,
        seed_item_count: crate::catalog_seed::seed_item_count(),
    }))
}

/// Shared by the create and edit forms -- newline-separated text areas for
/// the four list-shaped fields, since a plain HTML form has no clean way
/// to submit a `Vec<String>` otherwise, and this is far more pleasant to
/// hand-edit than a JSON array in a text box.
#[derive(Deserialize)]
struct CatalogItemForm {
    name: String,
    summary: String,
    description: String,
    category: String,
    icon: String,
    approval_label: String,
    target_value: String,
    target_unit: String,
    included: String,
    not_included: String,
    needed: String,
    keywords: String,
    #[serde(default)]
    workflow_definition_id: Option<Uuid>,
    #[serde(default)]
    is_active: bool,
    /// Only on the edit form; a new item starts as a plain `request`.
    #[serde(default)]
    kind: Option<String>,
}

fn lines_to_vec(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parses the target-time pair, requiring both-or-neither -- a value with
/// no unit (or vice versa) can't be rendered ("3 <nothing>"?) so it's
/// rejected here rather than silently stored half-complete.
fn parse_target(value: &str, unit: &str) -> Result<(Option<i32>, Option<TargetUnit>), String> {
    let value = value.trim();
    let unit = unit.trim();
    match (value.is_empty(), unit.is_empty()) {
        (true, true) => Ok((None, None)),
        (false, false) => {
            let parsed_value: i32 = value
                .parse()
                .map_err(|_| format!("target time '{value}' isn't a whole number"))?;
            if parsed_value < 0 {
                return Err("target time can't be negative".to_string());
            }
            let parsed_unit: TargetUnit = unit
                .parse()
                .map_err(|_| format!("'{unit}' isn't a recognized target time unit"))?;
            Ok((Some(parsed_value), Some(parsed_unit)))
        }
        _ => Err("set both a target time and a unit, or leave both blank".to_string()),
    }
}

fn details_from_form(form: &CatalogItemForm) -> CatalogItemDetails {
    CatalogItemDetails {
        included: lines_to_vec(&form.included),
        not_included: lines_to_vec(&form.not_included),
        needed: lines_to_vec(&form.needed),
        keywords: lines_to_vec(&form.keywords),
    }
}

async fn create(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<CatalogItemForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;

    let Some(workflow_definition_id) = form.workflow_definition_id else {
        return list_with_error(&state, &user, "Choose a workflow for this catalog item.").await;
    };
    let (target_value, target_unit) = match parse_target(&form.target_value, &form.target_unit) {
        Ok(t) => t,
        Err(err) => return list_with_error(&state, &user, &err).await,
    };

    let details = details_from_form(&form);
    admin_ops::create_item(
        &state.pool,
        &user,
        &NewServiceCatalogItem {
            slug: None,
            name: form.name,
            description: Some(form.description).filter(|s| !s.is_empty()),
            summary: Some(form.summary).filter(|s| !s.is_empty()),
            details: Some(details),
            approval_label: Some(form.approval_label).filter(|s| !s.is_empty()),
            target_value,
            target_unit,
            category: Some(form.category).filter(|s| !s.is_empty()),
            kind: Default::default(),
            icon: Some(form.icon).filter(|s| !s.is_empty()),
            sort_order: 0,
            workflow_definition_id,
        },
    )
    .await?;
    Ok(Redirect::to("/admin/catalog").into_response())
}

async fn list_with_error(
    state: &AppState,
    user: &servcat_model::User,
    error: &str,
) -> Result<Response, WebError> {
    // Re-render the list page with an error banner rather than a generic
    // 500/400 -- there's no dedicated "create item" page to redisplay
    // (the form lives inline on the list page), so this is that page's
    // own equivalent of the workflow builder's `workflow_form_error`.
    let layout = Layout::load(state, user, "admin").await?;
    let items = catalog::list(&state.pool, true).await?;
    let definitions = workflow_definitions::list(&state.pool, true).await?;
    Ok((
        axum::http::StatusCode::BAD_REQUEST,
        html(CatalogAdminTemplate {
            layout,
            admin_section: "catalog",
            items,
            workflow_definitions: definitions,
            seed_message: Some(format!("Couldn't save: {error}")),
            seed_item_count: crate::catalog_seed::seed_item_count(),
        }),
    )
        .into_response())
}

#[derive(Deserialize)]
struct ToggleForm {
    is_active: bool,
}

async fn toggle(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<ToggleForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    admin_ops::update_item(
        &state.pool,
        &user,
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
            kind: None,
            icon: None,
            sort_order: None,
            is_active: Some(form.is_active),
        },
    )
    .await?;
    Ok(Redirect::to("/admin/catalog").into_response())
}

#[derive(Template)]
#[template(path = "admin/catalog_edit.html")]
struct CatalogEditTemplate {
    layout: Layout,
    admin_section: &'static str,
    item: ServiceCatalogItem,
    details: CatalogItemDetails,
    kinds: Vec<(&'static str, &'static str)>,
    has_audience: bool,
    audience_departments: Vec<Checkbox>,
    audience_roles: Vec<Checkbox>,
    error: Option<String>,
}

struct Checkbox {
    value: String,
    label: String,
    checked: bool,
}

/// The "Who can see it" departments and roles.
async fn audience_options(
    state: &AppState,
    id: Uuid,
) -> Result<(bool, Vec<Checkbox>, Vec<Checkbox>), WebError> {
    let audience = catalog::audience(&state.pool, id).await?;
    let departments = departments::list(&state.pool)
        .await?
        .into_iter()
        .map(|d| Checkbox {
            value: d.id.to_string(),
            label: d.name,
            checked: audience.department_ids.contains(&d.id),
        })
        .collect();
    // Admins and agents see everything anyway.
    let roles = [Role::Approver, Role::DepartmentHead]
        .iter()
        .map(|r| Checkbox {
            value: r.as_str().into(),
            label: r.label().into(),
            checked: audience.roles.contains(r),
        })
        .collect();
    let any = !audience.department_ids.is_empty() || !audience.roles.is_empty();
    Ok((any, departments, roles))
}

/// Repeated `department` and `role` fields, so read by hand.
async fn set_visibility(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let bad = || ApiError::BadRequest("unknown department or role".into());
    let mut restricted = false;
    let mut audience = ItemAudience::default();
    for (key, value) in url::form_urlencoded::parse(&body) {
        match &*key {
            "restricted" => restricted = value == "true",
            "department" => audience
                .department_ids
                .push(value.parse().map_err(|_| bad())?),
            "role" => audience.roles.push(value.parse().map_err(|_| bad())?),
            _ => {}
        }
    }
    let audience = restricted.then_some(audience);
    match catalog_access::set_audience(&state.pool, &user, id, audience).await {
        Ok(()) => Ok(Redirect::to("/admin/catalog").into_response()),
        Err(err @ ApiError::BadRequest(_)) => {
            let page = edit_page(&state, &user, id, Some(err.to_string())).await?;
            Ok((axum::http::StatusCode::BAD_REQUEST, page).into_response())
        }
        Err(err) => Err(err.into()),
    }
}

fn kind_options() -> Vec<(&'static str, &'static str)> {
    ServiceKind::ALL
        .iter()
        .map(|k| (k.as_str(), k.label()))
        .collect()
}

async fn edit_form(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    edit_page(&state, &user, id, None).await
}

async fn edit_page(
    state: &AppState,
    user: &servcat_model::User,
    id: Uuid,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let item = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    let (has_audience, audience_departments, audience_roles) = audience_options(state, id).await?;
    Ok(html(CatalogEditTemplate {
        layout,
        admin_section: "catalog",
        details: item.details(),
        item,
        kinds: kind_options(),
        has_audience,
        audience_departments,
        audience_roles,
        error,
    }))
}

async fn edit(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<CatalogItemForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;

    let (target_value, target_unit) = match parse_target(&form.target_value, &form.target_unit) {
        Ok(t) => t,
        Err(err) => return edit_form_error(&state, &user, id, &form, &err).await,
    };
    let kind = match form
        .kind
        .as_deref()
        .map(str::parse::<ServiceKind>)
        .transpose()
    {
        Ok(kind) => kind,
        Err(err) => return edit_form_error(&state, &user, id, &form, &err).await,
    };
    // Every field below is a full resubmission of the edit form (not a
    // partial patch), so it's always `Some(...)` -- including on an empty
    // string, which is a deliberate "clear this field" rather than "leave
    // it alone" (unlike `target_value`/`target_unit`: `catalog::update`'s
    // COALESCE-based SQL treats `None` as "don't touch", with no way to
    // explicitly null out a field through it, so leaving *both* target
    // inputs blank here means "no change", not "remove the target" --
    // the same known limitation `UpdateUser` already has for
    // department_id/manager_user_id).
    admin_ops::update_item(
        &state.pool,
        &user,
        id,
        &UpdateServiceCatalogItem {
            name: Some(form.name.clone()),
            description: Some(form.description.clone()),
            summary: Some(form.summary.clone()),
            details: Some(details_from_form(&form)),
            approval_label: Some(form.approval_label.clone()),
            target_value,
            target_unit,
            category: Some(form.category.clone()),
            kind,
            icon: Some(form.icon.clone()),
            sort_order: None,
            is_active: Some(form.is_active),
        },
    )
    .await?;
    Ok(Redirect::to("/admin/catalog").into_response())
}

async fn edit_form_error(
    state: &AppState,
    user: &servcat_model::User,
    id: Uuid,
    form: &CatalogItemForm,
    error: &str,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    // Re-fetch so we still have `workflow_definition_id`/`created_at`/etc,
    // then overlay it with exactly what was submitted so nothing the admin
    // just typed is lost.
    let mut item = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    item.name = form.name.clone();
    item.description = Some(form.description.clone());
    item.summary = Some(form.summary.clone());
    item.approval_label = Some(form.approval_label.clone());
    item.category = Some(form.category.clone());
    item.icon = Some(form.icon.clone());
    item.is_active = form.is_active;
    let details = details_from_form(form);
    let (has_audience, audience_departments, audience_roles) = audience_options(state, id).await?;
    Ok(html(CatalogEditTemplate {
        has_audience,
        audience_departments,
        audience_roles,
        layout,
        admin_section: "catalog",
        item,
        details,
        kinds: kind_options(),
        error: Some(error.to_string()),
    }))
}

async fn load_starter(
    State(state): State<AppState>,
    WebUser(user): WebUser,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let summary = admin_ops::load_starter_catalog(&state.pool, &user).await?;
    Ok(Redirect::to(&format!(
        "/admin/catalog?seed_added={}&seed_upgraded={}&seed_skipped={}",
        summary.added, summary.upgraded, summary.skipped
    ))
    .into_response())
}

//! `/admin/catalog/{id}/approvals`: a service's ordered approval chain.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{approval_chains, approver_groups, catalog};
use servcat_model::{ApprovalStepSpec, ApprovalStepType, ServiceCatalogItem, User, chain_label};
use uuid::Uuid;

use crate::{
    approval_chain,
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
        .route("/admin/catalog/{id}/approvals", get(show))
        .route("/admin/catalog/{id}/approvals/add", post(add))
        .route(
            "/admin/catalog/{id}/approvals/{index}/move",
            post(move_step),
        )
        .route("/admin/catalog/{id}/approvals/{index}/remove", post(remove))
}

struct StepRow {
    index: usize,
    label: String,
    code: String,
    is_first: bool,
    is_last: bool,
}

#[derive(Template)]
#[template(path = "admin/catalog_approvals.html")]
struct ApprovalStepsTemplate {
    layout: Layout,
    admin_section: &'static str,
    item: ServiceCatalogItem,
    steps: Vec<StepRow>,
    label: String,
    step_types: Vec<(&'static str, &'static str)>,
    groups: Vec<String>,
    error: Option<String>,
}

async fn load(
    state: &AppState,
    id: Uuid,
) -> Result<(ServiceCatalogItem, Vec<ApprovalStepSpec>), WebError> {
    let item = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    let steps = approval_chains::service_steps(&state.pool, id)
        .await?
        .iter()
        .map(|s| s.spec())
        .collect();
    Ok((item, steps))
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    render(&state, &user, id, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    id: Uuid,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let (item, specs) = load(state, id).await?;
    let count = specs.len();
    let steps = specs
        .iter()
        .enumerate()
        .map(|(index, s)| StepRow {
            index,
            label: s.label(),
            code: s.to_string(),
            is_first: index == 0,
            is_last: index + 1 == count,
        })
        .collect();
    let groups = approver_groups::list(&state.pool)
        .await?
        .into_iter()
        .map(|g| g.name)
        .filter(|name| !["finance", "security", "data_owner"].contains(&name.as_str()))
        .collect();
    let status = if error.is_some() {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    Ok((
        status,
        html(ApprovalStepsTemplate {
            layout,
            admin_section: "catalog",
            label: chain_label(&specs),
            item,
            steps,
            step_types: ApprovalStepType::ALL
                .iter()
                .filter(|t| **t != ApprovalStepType::Group)
                .map(|t| (t.as_str(), t.label()))
                .collect(),
            groups,
            error,
        }),
    )
        .into_response())
}

async fn save(
    state: &AppState,
    user: &User,
    item: &ServiceCatalogItem,
    steps: &[ApprovalStepSpec],
) -> Result<Response, WebError> {
    match approval_chain::set_service_steps(&state.pool, Some(user), item, steps).await {
        Ok(()) => {
            Ok(Redirect::to(&format!("/admin/catalog/{}/approvals", item.id)).into_response())
        }
        Err(ApiError::BadRequest(message)) => render(state, user, item.id, Some(message)).await,
        Err(err) => Err(err.into()),
    }
}

#[derive(Deserialize)]
struct AddForm {
    step: String,
}

async fn add(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<AddForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let (item, mut steps) = load(&state, id).await?;
    let spec = match ApprovalStepSpec::parse(&form.step) {
        Ok(spec) => spec,
        Err(message) => return render(&state, &user, id, Some(message)).await,
    };
    if steps.contains(&spec) {
        return render(
            &state,
            &user,
            id,
            Some(format!(
                "The chain already has a {} step.",
                spec.label().to_lowercase()
            )),
        )
        .await;
    }
    steps.push(spec);
    save(&state, &user, &item, &steps).await
}

#[derive(Deserialize)]
struct MoveForm {
    direction: String,
}

async fn move_step(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, index)): Path<(Uuid, usize)>,
    Form(form): Form<MoveForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let (item, mut steps) = load(&state, id).await?;
    let other = if form.direction == "up" {
        index.checked_sub(1)
    } else {
        Some(index + 1)
    };
    if let Some(other) = other
        && index < steps.len()
        && other < steps.len()
    {
        steps.swap(index, other);
    }
    save(&state, &user, &item, &steps).await
}

async fn remove(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, index)): Path<(Uuid, usize)>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let (item, mut steps) = load(&state, id).await?;
    if index < steps.len() {
        steps.remove(index);
    }
    save(&state, &user, &item, &steps).await
}

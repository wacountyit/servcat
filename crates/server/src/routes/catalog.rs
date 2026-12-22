use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use servcat_db::repositories::{catalog, checklists};
use servcat_model::{
    ChecklistReport, ChecklistWithItems, ItemAudience, NewServiceCatalogItem, ReplaceChecklist,
    Role, ServiceCatalogItem, UpdateServiceCatalogItem,
};
use uuid::Uuid;

use crate::{
    admin_ops,
    auth::AuthUser,
    catalog_access::{self, active_item},
    error::ApiError,
    self_help,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/catalog", get(list).post(create))
        .route("/catalog/{id}", patch(update))
        .route("/catalog/{id}/deactivate", post(deactivate))
        .route(
            "/catalog/{id}/checklist",
            get(get_checklist).put(replace_checklist),
        )
        .route("/catalog/{id}/checklist/progress", post(save_progress))
        .route("/catalog/{id}/checklist/report", get(checklist_report))
        .route(
            "/catalog/{id}/approval-steps",
            get(get_approval_steps).put(put_approval_steps),
        )
        .route(
            "/catalog/{id}/visibility",
            get(get_visibility).put(put_visibility),
        )
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    include_inactive: bool,
}

async fn list(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<ServiceCatalogItem>>, ApiError> {
    // Only admins/agents get to see retired/draft items; everyone else only
    // ever sees what's actually available to request.
    let include_inactive = query.include_inactive && auth_user.0.is_staff();
    Ok(Json(if include_inactive {
        catalog::list(&state.pool, true).await?
    } else {
        catalog_access::visible(&state.pool, &auth_user.0).await?
    }))
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_item): Json<NewServiceCatalogItem>,
) -> Result<Json<ServiceCatalogItem>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        admin_ops::create_item(&state.pool, &auth_user.0, &new_item).await?,
    ))
}

async fn update(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(patch): Json<UpdateServiceCatalogItem>,
) -> Result<Json<ServiceCatalogItem>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        admin_ops::update_item(&state.pool, &auth_user.0, id, &patch).await?,
    ))
}

async fn deactivate(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    admin_ops::deactivate_item(&state.pool, &auth_user.0, id).await
}

#[derive(Serialize)]
struct ChecklistView {
    /// Whether starting a request for this item currently needs an
    /// attestation (see `self_help::gating_checklist`).
    gated: bool,
    checklist: Option<ChecklistWithItems>,
    /// The caller's saved progress for the current version.
    checked_item_ids: Vec<Uuid>,
}

/// The item's self-help checklist as a requester sees it. Counts as a
/// `viewed` event for the deflection report when the item is gated.
async fn get_checklist(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ChecklistView>, ApiError> {
    let item = active_item(&state.pool, &auth_user.0, id).await?;
    let checklist = checklists::get_for_service(&state.pool, item.id).await?;
    let gating = self_help::gating_checklist(&item, checklist.as_ref());
    let checked_item_ids = match gating {
        Some(gating) => {
            self_help::record_view(&state.pool, &item, gating, auth_user.0.id).await?;
            self_help::draft_for(&state.pool, gating, auth_user.0.id).await?
        }
        None => Vec::new(),
    };
    Ok(Json(ChecklistView {
        gated: gating.is_some(),
        checklist: gating.cloned(),
        checked_item_ids,
    }))
}

#[derive(Deserialize)]
struct ProgressRequest {
    checklist_version: i32,
    #[serde(default)]
    checked_item_ids: Vec<Uuid>,
}

#[derive(Serialize)]
struct ProgressResponse {
    complete: bool,
}

async fn save_progress(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<ProgressRequest>,
) -> Result<Json<ProgressResponse>, ApiError> {
    let item = active_item(&state.pool, &auth_user.0, id).await?;
    let checklist = checklists::get_for_service(&state.pool, item.id).await?;
    let gating = self_help::gating_checklist(&item, checklist.as_ref())
        .ok_or_else(|| ApiError::NotFound("this service has no self-help checklist".into()))?;
    let complete = self_help::save_progress(
        &state.pool,
        &item,
        gating,
        auth_user.0.id,
        req.checklist_version,
        &req.checked_item_ids,
    )
    .await?;
    Ok(Json(ProgressResponse { complete }))
}

/// Replaces the item's checklist wholesale (creating one if needed) and
/// bumps its version, which invalidates every outstanding attestation and
/// saved draft against the old list.
async fn replace_checklist(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(replacement): Json<ReplaceChecklist>,
) -> Result<Json<ChecklistWithItems>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    self_help::validate_replacement(&replacement)?;
    checklists::replace(&state.pool, id, &replacement).await?;
    let updated = checklists::get_for_service(&state.pool, id)
        .await?
        .ok_or(ApiError::Internal)?;
    self_help::record_checklist_change(
        &state.pool,
        auth_user.0.id,
        id,
        "catalog.checklist.replace",
        &updated,
    )
    .await?;
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct ReportQuery {
    days: Option<i64>,
}

async fn checklist_report(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<ReportQuery>,
) -> Result<Json<ChecklistReport>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    Ok(Json(
        self_help::report(
            &state.pool,
            id,
            query.days.unwrap_or(self_help::DEFAULT_REPORT_DAYS),
        )
        .await?,
    ))
}

#[derive(Serialize)]
struct ApprovalStepsView {
    /// Compact form: `manager`, `department_head`, `finance`, `security`,
    /// `data_owner`, `group:<name>`.
    steps: Vec<String>,
    label: String,
}

async fn get_approval_steps(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApprovalStepsView>, ApiError> {
    if !auth_user.0.is_staff() {
        active_item(&state.pool, &auth_user.0, id).await?;
    }
    let steps: Vec<servcat_model::ApprovalStepSpec> =
        servcat_db::repositories::approval_chains::service_steps(&state.pool, id)
            .await?
            .iter()
            .map(|s| s.spec())
            .collect();
    Ok(Json(ApprovalStepsView {
        label: servcat_model::chain_label(&steps),
        steps: steps.iter().map(|s| s.to_string()).collect(),
    }))
}

#[derive(Deserialize)]
struct ApprovalStepsBody {
    steps: Vec<String>,
}

/// Replaces the service's approval chain. Requests already in progress
/// keep the chain they started with.
async fn put_approval_steps(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ApprovalStepsBody>,
) -> Result<Json<ApprovalStepsView>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let item = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    let specs = body
        .steps
        .iter()
        .map(|s| servcat_model::ApprovalStepSpec::parse(s).map_err(ApiError::BadRequest))
        .collect::<Result<Vec<_>, _>>()?;
    crate::approval_chain::set_service_steps(&state.pool, Some(&auth_user.0), &item, &specs)
        .await?;
    Ok(Json(ApprovalStepsView {
        label: servcat_model::chain_label(&specs),
        steps: specs.iter().map(|s| s.to_string()).collect(),
    }))
}

/// `null` for a service everyone sees.
async fn get_visibility(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<ItemAudience>>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let item = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    Ok(Json(if item.is_restricted {
        Some(catalog::audience(&state.pool, id).await?)
    } else {
        None
    }))
}

async fn put_visibility(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(audience): Json<Option<ItemAudience>>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    catalog_access::set_audience(&state.pool, &auth_user.0, id, audience).await
}

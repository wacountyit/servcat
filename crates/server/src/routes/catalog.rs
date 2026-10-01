use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use servcat_db::repositories::{audit, catalog, checklists};
use servcat_model::{
    ChecklistReport, ChecklistWithItems, NewAuditLogEntry, NewServiceCatalogItem, ReplaceChecklist,
    Role, ServiceCatalogItem, UpdateServiceCatalogItem,
};
use uuid::Uuid;

use crate::{auth::AuthUser, error::ApiError, self_help, state::AppState};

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
    let include_inactive =
        query.include_inactive && matches!(auth_user.0.role, Role::Admin | Role::Agent);
    Ok(Json(catalog::list(&state.pool, include_inactive).await?))
}

async fn create(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Json(new_item): Json<NewServiceCatalogItem>,
) -> Result<Json<ServiceCatalogItem>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    Ok(Json(
        catalog::create(&state.pool, &new_item, auth_user.0.id).await?,
    ))
}

async fn update(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(patch): Json<UpdateServiceCatalogItem>,
) -> Result<Json<ServiceCatalogItem>, ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    let before = catalog::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    let updated = catalog::update(&state.pool, id, &patch)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    if updated.kind != before.kind {
        record_kind_change(&state, auth_user.0.id, &before, &updated).await?;
    }
    Ok(Json(updated))
}

async fn deactivate(
    auth_user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(), ApiError> {
    auth_user.require_role(&[Role::Admin])?;
    catalog::deactivate(&state.pool, id).await?;
    Ok(())
}

/// A change of `kind` turns the self-help gate on or off for everyone, so
/// it's audited the same way checklist edits are.
pub async fn record_kind_change(
    state: &AppState,
    actor: Uuid,
    before: &ServiceCatalogItem,
    after: &ServiceCatalogItem,
) -> Result<(), ApiError> {
    audit::record(
        &state.pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor),
            action: "catalog.kind.update".into(),
            entity_type: "service_catalog_item".into(),
            entity_id: Some(after.id.to_string()),
            metadata_json: Some(serde_json::json!({ "from": before.kind, "to": after.kind })),
        },
    )
    .await?;
    Ok(())
}

async fn active_item(state: &AppState, id: Uuid) -> Result<ServiceCatalogItem, ApiError> {
    catalog::get_by_id(&state.pool, id)
        .await?
        .filter(|item| item.is_active)
        .ok_or_else(|| ApiError::NotFound("service catalog item not found".into()))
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
    let item = active_item(&state, id).await?;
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
    let item = active_item(&state, id).await?;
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
    record_checklist_change(
        &state,
        auth_user.0.id,
        id,
        "catalog.checklist.replace",
        &updated,
    )
    .await?;
    Ok(Json(updated))
}

pub async fn record_checklist_change(
    state: &AppState,
    actor: Uuid,
    service_id: Uuid,
    action: &str,
    checklist: &ChecklistWithItems,
) -> Result<(), ApiError> {
    audit::record(
        &state.pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor),
            action: action.into(),
            entity_type: "service_catalog_item".into(),
            entity_id: Some(service_id.to_string()),
            metadata_json: Some(serde_json::json!({
                "checklist_version": checklist.checklist.version,
                "items": checklist.items.len(),
                "bypasses": checklist.bypasses.len(),
                "active": checklist.checklist.active,
            })),
        },
    )
    .await?;
    Ok(())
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

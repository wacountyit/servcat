//! Catalog, workflow, department, and settings changes, shared by the JSON
//! API and the admin pages so that neither can make one without its audit
//! entry. (Users are in `user_admin`, approval routing in `routing_admin`.)

use serde_json::json;
use servcat_db::{
    Pool,
    repositories::{catalog, departments, org_settings, users, workflow_definitions},
};
use servcat_model::{
    Department, NewDepartment, NewServiceCatalogItem, NewWorkflowDefinition, OrgSettings,
    ServiceCatalogItem, UpdateDepartment, UpdateOrgSettings, UpdateServiceCatalogItem, User,
    WorkflowDefinition,
};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
    state::AppState,
};

const ITEM: &str = "service_catalog_item";
const WORKFLOW: &str = "workflow_definition";
const DEPARTMENT: &str = "department";

pub async fn create_item(
    pool: &Pool,
    actor: &User,
    new: &NewServiceCatalogItem,
) -> Result<ServiceCatalogItem, ApiError> {
    let item = catalog::create(pool, new, actor.id).await?;
    audit_trail::record(
        pool,
        Some(actor.id),
        "catalog.create",
        Entity::new(ITEM, item.id, &item.name),
        json!({ "kind": item.kind, "workflow_definition_id": item.workflow_definition_id }),
    )
    .await?;
    Ok(item)
}

async fn item(pool: &Pool, id: Uuid) -> Result<ServiceCatalogItem, ApiError> {
    catalog::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))
}

pub async fn update_item(
    pool: &Pool,
    actor: &User,
    id: Uuid,
    patch: &UpdateServiceCatalogItem,
) -> Result<ServiceCatalogItem, ApiError> {
    let before = item(pool, id).await?;
    let after = catalog::update(pool, id, patch)
        .await?
        .ok_or_else(|| ApiError::NotFound("catalog item not found".into()))?;
    item_changed(pool, actor, &before, &after).await?;
    Ok(after)
}

pub async fn deactivate_item(pool: &Pool, actor: &User, id: Uuid) -> Result<(), ApiError> {
    let before = item(pool, id).await?;
    catalog::deactivate(pool, id).await?;
    item_changed(pool, actor, &before, &item(pool, id).await?).await
}

async fn item_changed(
    pool: &Pool,
    actor: &User,
    before: &ServiceCatalogItem,
    after: &ServiceCatalogItem,
) -> Result<(), ApiError> {
    let entity = Entity::new(ITEM, after.id, &after.name);
    audit_trail::record_change(pool, actor.id, "catalog.update", entity, before, after).await
}

/// Loads (or upgrades) the starter catalog on an admin's request.
pub async fn load_starter_catalog(
    pool: &Pool,
    actor: &User,
) -> Result<crate::catalog_seed::SeedSummary, ApiError> {
    let summary = crate::catalog_seed::run(pool, actor.id).await?;
    if summary.added + summary.upgraded > 0 {
        audit_trail::record(
            pool,
            Some(actor.id),
            "catalog.load_starter",
            Entity {
                kind: ITEM,
                id: None,
                name: "Starter catalog",
            },
            json!({ "added": summary.added, "upgraded": summary.upgraded_names }),
        )
        .await?;
    }
    Ok(summary)
}

pub fn workflow_name(definition: &WorkflowDefinition) -> String {
    format!("{} v{}", definition.name, definition.version)
}

pub async fn create_workflow(
    pool: &Pool,
    actor: &User,
    new: &NewWorkflowDefinition,
) -> Result<WorkflowDefinition, ApiError> {
    let created = workflow_definitions::create(pool, new, actor.id).await?;
    // The steps themselves never change once created, so they can always be
    // read from the workflow.
    audit_trail::record(
        pool,
        Some(actor.id),
        "workflow_definition.create",
        Entity::new(WORKFLOW, created.id, &workflow_name(&created)),
        json!({
            "steps": created.graph.steps.len(),
            "target_system": created.target_system,
            "field_mapping": created.field_mapping,
        }),
    )
    .await?;
    Ok(created)
}

pub async fn set_workflow_published(
    pool: &Pool,
    actor: &User,
    id: Uuid,
    published: bool,
) -> Result<(), ApiError> {
    let definition = workflow_definitions::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("workflow not found".into()))?;
    if definition.is_published == published {
        return Ok(());
    }
    workflow_definitions::set_published(pool, id, published).await?;
    audit_trail::record(
        pool,
        Some(actor.id),
        if published {
            "workflow_definition.publish"
        } else {
            "workflow_definition.unpublish"
        },
        Entity::new(WORKFLOW, id, &workflow_name(&definition)),
        json!({}),
    )
    .await
}

pub async fn create_department(
    pool: &Pool,
    actor: &User,
    new: &NewDepartment,
) -> Result<Department, ApiError> {
    let created = departments::create(pool, new).await?;
    audit_trail::record(
        pool,
        Some(actor.id),
        "department.create",
        Entity::new(DEPARTMENT, created.id, &created.name),
        json!({ "parent_department_id": created.parent_department_id }),
    )
    .await?;
    Ok(created)
}

pub async fn department(pool: &Pool, id: Uuid) -> Result<Department, ApiError> {
    departments::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("department not found".into()))
}

pub async fn update_department(
    pool: &Pool,
    actor: &User,
    id: Uuid,
    patch: &UpdateDepartment,
) -> Result<Department, ApiError> {
    let before = department(pool, id).await?;
    let after = departments::update(pool, id, patch)
        .await?
        .ok_or_else(|| ApiError::NotFound("department not found".into()))?;
    department_changed(pool, actor, "department.update", &before, &after).await?;
    Ok(after)
}

pub async fn set_department_logo(
    pool: &Pool,
    actor: &User,
    before: &Department,
    logo_url: Option<&str>,
) -> Result<Department, ApiError> {
    let after = departments::set_logo_url(pool, before.id, logo_url)
        .await?
        .ok_or_else(|| ApiError::NotFound("department not found".into()))?;
    department_changed(pool, actor, "department.update", before, &after).await?;
    Ok(after)
}

pub async fn department_changed(
    pool: &Pool,
    actor: &User,
    action: &str,
    before: &Department,
    after: &Department,
) -> Result<(), ApiError> {
    let entity = Entity::new(DEPARTMENT, after.id, &after.name);
    audit_trail::record_change(pool, actor.id, action, entity, before, after).await
}

pub async fn delete_department(pool: &Pool, actor: &User, id: Uuid) -> Result<(), ApiError> {
    // Deleting one that's already gone stays a no-op.
    let Some(deleted) = departments::get_by_id(pool, id).await? else {
        return Ok(());
    };
    departments::delete(pool, id).await?;
    audit_trail::record(
        pool,
        Some(actor.id),
        "department.delete",
        Entity::new(DEPARTMENT, id, &deleted.name),
        json!({
            "parent_department_id": deleted.parent_department_id,
            "head_user_id": deleted.head_user_id,
        }),
    )
    .await
}

/// Requiring single sign-on needs a way back in for when it's down.
pub async fn update_settings(
    state: &AppState,
    actor: &User,
    patch: &UpdateOrgSettings,
) -> Result<OrgSettings, ApiError> {
    let pool = &state.pool;
    let before = org_settings::get(pool).await?;
    let requiring_sso = patch.sso_only == Some(true) && !before.sso_only;
    if requiring_sso {
        if state.sso.is_none() {
            return Err(ApiError::BadRequest(
                "set up single sign-on before requiring it".into(),
            ));
        }
        if users::count_emergency_admins(pool).await? == 0 {
            return Err(ApiError::Conflict(
                "first mark an admin account that has a password as an emergency account, on \
                 the Users page -- otherwise nobody could get in if Microsoft sign-in stopped \
                 working"
                    .into(),
            ));
        }
    }
    let after = org_settings::update(pool, patch).await?;
    if requiring_sso {
        crate::auth::revoke_sessions_requiring_sso(pool).await?;
    }
    settings_changed(pool, actor, "settings.update", &before, &after).await?;
    Ok(after)
}

pub async fn set_logo(
    pool: &Pool,
    actor: &User,
    before: &OrgSettings,
    logo_url: Option<&str>,
) -> Result<OrgSettings, ApiError> {
    let after = org_settings::set_logo_url(pool, logo_url).await?;
    settings_changed(pool, actor, "settings.update", before, &after).await?;
    Ok(after)
}

pub async fn settings_changed(
    pool: &Pool,
    actor: &User,
    action: &str,
    before: &OrgSettings,
    after: &OrgSettings,
) -> Result<(), ApiError> {
    let entity = Entity {
        kind: "org_settings",
        id: None,
        name: "Organization settings",
    };
    audit_trail::record_change(pool, actor.id, action, entity, before, after).await
}

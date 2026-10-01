use servcat_model::{NewServiceCatalogItem, ServiceCatalogItem, UpdateServiceCatalogItem};
use sqlx::types::Json;
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, slug, seed_revision, name, description, summary, details_json, \
     approval_label, target_value, target_unit, category, kind, icon, sort_order, \
     workflow_definition_id, is_active, created_by, created_at, updated_at FROM service_catalog_items";

pub async fn create(
    pool: &Pool,
    new: &NewServiceCatalogItem,
    created_by: Uuid,
) -> Result<ServiceCatalogItem, DbError> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO service_catalog_items \
         (id, slug, name, description, summary, details_json, approval_label, target_value, \
          target_unit, category, kind, icon, sort_order, workflow_definition_id, created_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&new.slug)
    .bind(&new.name)
    .bind(&new.description)
    .bind(&new.summary)
    .bind(new.details.as_ref().map(Json))
    .bind(&new.approval_label)
    .bind(new.target_value)
    .bind(new.target_unit)
    .bind(&new.category)
    .bind(new.kind)
    .bind(&new.icon)
    .bind(new.sort_order)
    .bind(new.workflow_definition_id)
    .bind(created_by)
    .execute(pool)
    .await?;

    get_by_id(pool, id).await?.ok_or_else(|| DbError::NotFound {
        entity: "service_catalog_item",
        id: id.to_string(),
    })
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<ServiceCatalogItem>, DbError> {
    let item = sqlx::query_as::<_, ServiceCatalogItem>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(item)
}

/// Used by the starter-catalog seed to decide whether an item has already
/// been seeded (in which case it's skipped entirely, even if an admin has
/// since edited or deactivated it -- see `crate` root docs on seeding).
pub async fn get_by_slug(pool: &Pool, slug: &str) -> Result<Option<ServiceCatalogItem>, DbError> {
    let item = sqlx::query_as::<_, ServiceCatalogItem>(&format!("{SELECT} WHERE slug = ?"))
        .bind(slug)
        .fetch_optional(pool)
        .await?;
    Ok(item)
}

/// Items visible on the self-service catalog. Admins pass
/// `include_inactive = true` to manage draft/retired items too.
pub async fn list(pool: &Pool, include_inactive: bool) -> Result<Vec<ServiceCatalogItem>, DbError> {
    let sql = if include_inactive {
        format!("{SELECT} ORDER BY category, sort_order, name")
    } else {
        format!("{SELECT} WHERE is_active = TRUE ORDER BY category, sort_order, name")
    };
    let items = sqlx::query_as::<_, ServiceCatalogItem>(&sql)
        .fetch_all(pool)
        .await?;
    Ok(items)
}

pub async fn update(
    pool: &Pool,
    id: Uuid,
    patch: &UpdateServiceCatalogItem,
) -> Result<Option<ServiceCatalogItem>, DbError> {
    sqlx::query(
        "UPDATE service_catalog_items SET \
            name = COALESCE(?, name), \
            description = COALESCE(?, description), \
            summary = COALESCE(?, summary), \
            details_json = COALESCE(?, details_json), \
            approval_label = COALESCE(?, approval_label), \
            target_value = COALESCE(?, target_value), \
            target_unit = COALESCE(?, target_unit), \
            category = COALESCE(?, category), \
            kind = COALESCE(?, kind), \
            icon = COALESCE(?, icon), \
            sort_order = COALESCE(?, sort_order), \
            is_active = COALESCE(?, is_active) \
         WHERE id = ?",
    )
    .bind(&patch.name)
    .bind(&patch.description)
    .bind(&patch.summary)
    .bind(patch.details.as_ref().map(Json))
    .bind(&patch.approval_label)
    .bind(patch.target_value)
    .bind(patch.target_unit)
    .bind(&patch.category)
    .bind(patch.kind)
    .bind(&patch.icon)
    .bind(patch.sort_order)
    .bind(patch.is_active)
    .bind(id)
    .execute(pool)
    .await?;

    get_by_id(pool, id).await
}

/// Retires the catalog item without touching history. Prefer this over a
/// hard delete: `workflow_instances.catalog_item_id` has `ON DELETE
/// RESTRICT`, so a hard delete would fail once anyone has submitted a
/// request against it.
pub async fn deactivate(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE service_catalog_items SET is_active = FALSE WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Records that the starter-catalog seed's upgrades up to `revision` have
/// been applied to this item (see the server crate's `catalog_seed`).
pub async fn set_seed_revision(pool: &Pool, id: Uuid, revision: i32) -> Result<(), DbError> {
    sqlx::query("UPDATE service_catalog_items SET seed_revision = ? WHERE id = ?")
        .bind(revision)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Repoints an item at a different workflow definition. In-flight
/// instances are unaffected: each references its own
/// `workflow_definition_id` directly, not the item's current one.
pub async fn set_workflow_definition(
    pool: &Pool,
    id: Uuid,
    workflow_definition_id: Uuid,
) -> Result<(), DbError> {
    sqlx::query("UPDATE service_catalog_items SET workflow_definition_id = ? WHERE id = ?")
        .bind(workflow_definition_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_approval_label(pool: &Pool, id: Uuid, label: &str) -> Result<(), DbError> {
    sqlx::query("UPDATE service_catalog_items SET approval_label = ? WHERE id = ?")
        .bind(label)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

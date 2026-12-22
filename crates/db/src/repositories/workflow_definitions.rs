use serde_json::Value as JsonValue;
use servcat_model::{
    FieldMapping, NewWorkflowDefinition, TargetSystem, WorkflowDefinition, WorkflowGraph,
};
use uuid::Uuid;

use crate::{DbError, Pool};

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    version: i32,
    definition_json: JsonValue,
    field_mapping_json: Option<JsonValue>,
    target_system: Option<TargetSystem>,
    connector_id: Option<Uuid>,
    is_published: bool,
    published_at: Option<servcat_model::Timestamp>,
    revision: i32,
    seeded: bool,
    created_by: Option<Uuid>,
    created_at: servcat_model::Timestamp,
    updated_at: servcat_model::Timestamp,
}

impl Row {
    fn into_model(self) -> Result<WorkflowDefinition, DbError> {
        let entity = "workflow_definition";
        let graph: WorkflowGraph =
            serde_json::from_value(self.definition_json).map_err(|source| {
                DbError::CorruptJson {
                    entity,
                    id: self.id.to_string(),
                    source,
                }
            })?;
        let field_mapping = self
            .field_mapping_json
            .map(serde_json::from_value::<FieldMapping>)
            .transpose()
            .map_err(|source| DbError::CorruptJson {
                entity,
                id: self.id.to_string(),
                source,
            })?;

        Ok(WorkflowDefinition {
            id: self.id,
            name: self.name,
            version: self.version,
            graph,
            field_mapping,
            target_system: self.target_system,
            connector_id: self.connector_id,
            is_published: self.is_published,
            published_at: self.published_at,
            revision: self.revision,
            seeded: self.seeded,
            created_by: self.created_by,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const SELECT: &str = "SELECT id, name, version, definition_json, field_mapping_json, target_system, \
     connector_id, is_published, published_at, revision, seeded, created_by, created_at, updated_at FROM workflow_definitions";

fn graph_json(graph: &WorkflowGraph) -> JsonValue {
    serde_json::to_value(graph).expect("WorkflowGraph always serializes")
}

fn mapping_json(mapping: Option<&FieldMapping>) -> Option<JsonValue> {
    mapping.map(|m| serde_json::to_value(m).expect("FieldMapping always serializes"))
}

/// A new family's first version, as a draft.
pub async fn create(
    pool: &Pool,
    new: &NewWorkflowDefinition,
    created_by: Uuid,
) -> Result<WorkflowDefinition, DbError> {
    let id = Uuid::new_v4();
    insert(pool, id, new, 1, created_by).await?;
    fetch(pool, id).await
}

async fn insert(
    executor: impl sqlx::Executor<'_, Database = sqlx::MySql>,
    id: Uuid,
    new: &NewWorkflowDefinition,
    version: i32,
    created_by: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO workflow_definitions (id, name, version, definition_json, \
            field_mapping_json, target_system, connector_id, created_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&new.name)
    .bind(version)
    .bind(graph_json(&new.graph))
    .bind(mapping_json(new.field_mapping.as_ref()))
    .bind(new.target_system)
    .bind(new.connector_id)
    .bind(created_by)
    .execute(executor)
    .await?;
    Ok(())
}

async fn fetch(pool: &Pool, id: Uuid) -> Result<WorkflowDefinition, DbError> {
    get_by_id(pool, id).await?.ok_or_else(|| DbError::NotFound {
        entity: "workflow_definition",
        id: id.to_string(),
    })
}

/// Adds `new` as its family's next version, as a draft.
pub async fn create_next_version(
    pool: &Pool,
    new: &NewWorkflowDefinition,
    created_by: Uuid,
) -> Result<WorkflowDefinition, DbError> {
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    let latest = latest_version(&mut tx, &new.name).await?;
    insert(&mut *tx, id, new, latest + 1, created_by).await?;
    tx.commit().await?;
    fetch(pool, id).await
}

/// Locks the family, so its versions can't change until the transaction ends.
async fn latest_version(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    name: &str,
) -> Result<i32, DbError> {
    let versions: Vec<i32> =
        sqlx::query_scalar("SELECT version FROM workflow_definitions WHERE name = ? FOR UPDATE")
            .bind(name)
            .fetch_all(&mut **tx)
            .await?;
    Ok(versions.into_iter().max().unwrap_or(0))
}

/// The family's draft, copied from `source` if there isn't one yet.
pub async fn draft_from(
    pool: &Pool,
    source: &WorkflowDefinition,
    created_by: Uuid,
) -> Result<(WorkflowDefinition, bool), DbError> {
    let mut tx = pool.begin().await?;
    let latest = latest_version(&mut tx, &source.name).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM workflow_definitions WHERE name = ? AND published_at IS NULL \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(&source.name)
    .fetch_optional(&mut *tx)
    .await?;
    let id = match existing {
        Some(id) => id,
        None => {
            let id = Uuid::new_v4();
            let new = NewWorkflowDefinition {
                name: source.name.clone(),
                graph: source.graph.clone(),
                field_mapping: source.field_mapping.clone(),
                target_system: source.target_system,
                connector_id: source.connector_id,
            };
            insert(&mut *tx, id, &new, latest + 1, created_by).await?;
            id
        }
    };
    tx.commit().await?;
    Ok((fetch(pool, id).await?, existing.is_none()))
}

/// Saves a draft. `false`, changing nothing, if it isn't one any more or
/// someone has saved it since `revision`.
pub async fn update_draft(
    pool: &Pool,
    id: Uuid,
    revision: i32,
    new: &NewWorkflowDefinition,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE workflow_definitions SET definition_json = ?, field_mapping_json = ?, \
            target_system = ?, connector_id = ?, revision = revision + 1 \
         WHERE id = ? AND revision = ? AND published_at IS NULL",
    )
    .bind(graph_json(&new.graph))
    .bind(mapping_json(new.field_mapping.as_ref()))
    .bind(new.target_system)
    .bind(new.connector_id)
    .bind(id)
    .bind(revision)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn delete_draft(pool: &Pool, id: Uuid) -> Result<bool, DbError> {
    let result =
        sqlx::query("DELETE FROM workflow_definitions WHERE id = ? AND published_at IS NULL")
            .bind(id)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() > 0)
}

/// Every version of a family, newest first.
pub async fn versions(pool: &Pool, name: &str) -> Result<Vec<WorkflowDefinition>, DbError> {
    let rows = sqlx::query_as::<_, Row>(&format!("{SELECT} WHERE name = ? ORDER BY version DESC"))
        .bind(name)
        .fetch_all(pool)
        .await?;
    rows.into_iter().map(Row::into_model).collect()
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<WorkflowDefinition>, DbError> {
    let row = sqlx::query_as::<_, Row>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    row.map(Row::into_model).transpose()
}

pub async fn list(pool: &Pool, published_only: bool) -> Result<Vec<WorkflowDefinition>, DbError> {
    let sql = if published_only {
        format!("{SELECT} WHERE is_published = TRUE ORDER BY name, version DESC")
    } else {
        format!("{SELECT} ORDER BY name, version DESC")
    };
    let rows = sqlx::query_as::<_, Row>(&sql).fetch_all(pool).await?;
    rows.into_iter().map(Row::into_model).collect()
}

/// Corrects where a version's tickets go and how they're filled in, even
/// once published: in-flight requests need the correction too. The steps
/// themselves never change.
pub async fn set_ticket_mapping(
    pool: &Pool,
    id: Uuid,
    target_system: TargetSystem,
    connector_id: Option<Uuid>,
    field_mapping: &FieldMapping,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE workflow_definitions SET target_system = ?, connector_id = ?, \
            field_mapping_json = ?, revision = revision + 1 WHERE id = ?",
    )
    .bind(target_system)
    .bind(connector_id)
    .bind(mapping_json(Some(field_mapping)))
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_seeded(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE workflow_definitions SET seeded = TRUE WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Makes `id` the version its family offers, and moves the family's catalog
/// items to it. Works for a draft, or to go back to an earlier version.
/// With `revision`, `false` (changing nothing) if a draft was saved since.
pub async fn publish(pool: &Pool, id: Uuid, revision: Option<i32>) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let Some((name,)) =
        sqlx::query_as::<_, (String,)>("SELECT name FROM workflow_definitions WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
    else {
        return Ok(false);
    };
    let latest = latest_version(&mut tx, &name).await?;
    let row: Option<(i32, i32, bool)> = sqlx::query_as(
        "SELECT version, revision, published_at IS NOT NULL FROM workflow_definitions WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((version, current, was_published)) = row else {
        return Ok(false);
    };
    if revision.is_some_and(|r| r != current) {
        return Ok(false);
    }
    // The starter catalog may have added a version after this draft.
    let version = if was_published || version == latest {
        version
    } else {
        latest + 1
    };
    sqlx::query("UPDATE workflow_definitions SET is_published = FALSE WHERE name = ? AND id <> ?")
        .bind(&name)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE workflow_definitions SET is_published = TRUE, version = ?, \
            published_at = COALESCE(published_at, CURRENT_TIMESTAMP) WHERE id = ?",
    )
    .bind(version)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE service_catalog_items i \
            JOIN workflow_definitions w ON w.id = i.workflow_definition_id \
         SET i.workflow_definition_id = ? WHERE w.name = ?",
    )
    .bind(id)
    .bind(&name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Stops offering any version of a family.
pub async fn retire(pool: &Pool, name: &str) -> Result<(), DbError> {
    sqlx::query("UPDATE workflow_definitions SET is_published = FALSE WHERE name = ?")
        .bind(name)
        .execute(pool)
        .await?;
    Ok(())
}

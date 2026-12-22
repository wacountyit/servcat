//! Connections to ticketing systems set up in ServCat. Their settings are
//! encrypted before they get here.

use servcat_model::{TargetSystem, Timestamp};
use uuid::Uuid;

use crate::{DbError, Pool};

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct ConnectorRow {
    pub id: Uuid,
    pub name: String,
    pub target_system: TargetSystem,
    pub config_enc: Vec<u8>,
    pub is_enabled: bool,
    pub created_at: Timestamp,
}

/// Oldest first: the first enabled one of its kind is that kind's default.
pub async fn list(pool: &Pool) -> Result<Vec<ConnectorRow>, DbError> {
    Ok(sqlx::query_as(
        "SELECT id, name, target_system, config_enc, is_enabled, created_at FROM connectors \
         ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn create(
    pool: &Pool,
    id: Uuid,
    name: &str,
    target_system: TargetSystem,
    config_enc: &[u8],
) -> Result<(), DbError> {
    sqlx::query("INSERT INTO connectors (id, name, target_system, config_enc) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(name)
        .bind(target_system)
        .bind(config_enc)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update(pool: &Pool, id: Uuid, name: &str, config_enc: &[u8]) -> Result<(), DbError> {
    sqlx::query("UPDATE connectors SET name = ?, config_enc = ? WHERE id = ?")
        .bind(name)
        .bind(config_enc)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_enabled(pool: &Pool, id: Uuid, enabled: bool) -> Result<(), DbError> {
    sqlx::query("UPDATE connectors SET is_enabled = ? WHERE id = ?")
        .bind(enabled)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// `false` if a workflow version or ticket still refers to it.
pub async fn delete_unused(pool: &Pool, id: Uuid) -> Result<bool, DbError> {
    let result = sqlx::query(
        "DELETE FROM connectors WHERE id = ? \
           AND NOT EXISTS (SELECT 1 FROM tickets WHERE connector_id = ?) \
           AND NOT EXISTS (SELECT 1 FROM workflow_definitions WHERE connector_id = ?)",
    )
    .bind(id)
    .bind(id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Names of the workflows whose offered version or draft names this
/// connection.
pub async fn workflows_using(pool: &Pool, id: Uuid) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT name FROM workflow_definitions \
         WHERE connector_id = ? AND (is_published = TRUE OR published_at IS NULL) ORDER BY name",
    )
    .bind(id)
    .fetch_all(pool)
    .await?)
}

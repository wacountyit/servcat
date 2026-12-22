use servcat_model::{
    DirectoryDepartmentMapping, DirectoryRoleMapping, DirectorySyncRun, SyncStatus,
};
use uuid::Uuid;

use crate::{DbError, Pool};

const RUN: &str = "SELECT id, started_by, status, error, plan_json, finished_at \
     FROM directory_sync_runs";
const KEEP_RUNS_DAYS: i64 = 90;

pub async fn role_mappings(pool: &Pool) -> Result<Vec<DirectoryRoleMapping>, DbError> {
    Ok(sqlx::query_as(
        "SELECT claim_value, role_id, description FROM directory_role_mappings \
         ORDER BY role_id, claim_value",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn set_role_mappings(
    pool: &Pool,
    mappings: &[DirectoryRoleMapping],
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM directory_role_mappings")
        .execute(&mut *tx)
        .await?;
    for mapping in mappings {
        sqlx::query(
            "INSERT INTO directory_role_mappings (claim_value, role_id, description) \
             VALUES (?, ?, ?)",
        )
        .bind(&mapping.claim_value)
        .bind(mapping.role_id)
        .bind(&mapping.description)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn department_mappings(pool: &Pool) -> Result<Vec<DirectoryDepartmentMapping>, DbError> {
    Ok(sqlx::query_as(
        "SELECT directory_name, department_id FROM directory_department_mappings \
         ORDER BY directory_name",
    )
    .fetch_all(pool)
    .await?)
}

pub async fn set_department_mapping(
    pool: &Pool,
    mapping: &DirectoryDepartmentMapping,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO directory_department_mappings (directory_name, department_id) VALUES (?, ?) \
         ON DUPLICATE KEY UPDATE department_id = VALUES(department_id)",
    )
    .bind(&mapping.directory_name)
    .bind(mapping.department_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Back to matching by name.
pub async fn clear_department_mapping(pool: &Pool, directory_name: &str) -> Result<(), DbError> {
    sqlx::query("DELETE FROM directory_department_mappings WHERE directory_name = ?")
        .bind(directory_name)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_enabled(pool: &Pool, enabled: bool) -> Result<(), DbError> {
    sqlx::query("UPDATE org_settings SET directory_sync = ? WHERE id = 1")
        .bind(enabled)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn record_run(
    pool: &Pool,
    started_by: Option<Uuid>,
    status: SyncStatus,
    error: Option<&str>,
    plan_json: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO directory_sync_runs (id, started_by, status, error, plan_json) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(started_by)
    .bind(status)
    .bind(error)
    .bind(plan_json)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM directory_sync_runs WHERE finished_at < CURRENT_TIMESTAMP - INTERVAL ? DAY",
    )
    .bind(KEEP_RUNS_DAYS)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn last_run(pool: &Pool) -> Result<Option<DirectorySyncRun>, DbError> {
    Ok(
        sqlx::query_as(&format!("{RUN} ORDER BY finished_at DESC LIMIT 1"))
            .fetch_optional(pool)
            .await?,
    )
}

pub async fn preview(pool: &Pool) -> Result<Option<String>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT plan_json FROM directory_preview WHERE id = 1")
            .fetch_optional(pool)
            .await?,
    )
}

pub async fn set_preview(pool: &Pool, plan_json: Option<&str>) -> Result<(), DbError> {
    match plan_json {
        Some(plan) => {
            sqlx::query("REPLACE INTO directory_preview (id, plan_json) VALUES (1, ?)").bind(plan)
        }
        None => sqlx::query("DELETE FROM directory_preview"),
    }
    .execute(pool)
    .await?;
    Ok(())
}

/// The latest that got as far as working out what to do.
pub async fn last_run_with_plan(pool: &Pool) -> Result<Option<DirectorySyncRun>, DbError> {
    Ok(sqlx::query_as(&format!(
        "{RUN} WHERE plan_json IS NOT NULL ORDER BY finished_at DESC LIMIT 1"
    ))
    .fetch_optional(pool)
    .await?)
}

use servcat_model::{AuditActor, AuditFilter, AuditLogEntry, NewAuditLogEntry, Timestamp};
use sqlx::{MySql, QueryBuilder};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, actor_user_id, action, entity_type, entity_id, metadata_json, \
     created_at FROM audit_log";

pub async fn record(pool: &Pool, entry: &NewAuditLogEntry) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO audit_log (id, actor_user_id, action, entity_type, entity_id, metadata_json) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(Uuid::new_v4())
    .bind(entry.actor_user_id)
    .bind(&entry.action)
    .bind(&entry.entity_type)
    .bind(&entry.entity_id)
    .bind(&entry.metadata_json)
    .execute(pool)
    .await?;
    Ok(())
}

/// For events recorded partway through moving a request along: failing
/// there would strand the request, so a write error goes to the server log,
/// with the entry itself, instead of to the caller.
pub async fn record_or_log(pool: &Pool, entry: &NewAuditLogEntry) {
    if let Err(err) = record(pool, entry).await {
        tracing::error!(error = %err, ?entry, "could not write audit log entry");
    }
}

fn filtered(select: &str, filter: &AuditFilter) -> QueryBuilder<'static, MySql> {
    let mut query = QueryBuilder::new(select);
    query.push(" WHERE TRUE");
    match filter.actor {
        Some(AuditActor::User(id)) => {
            query.push(" AND actor_user_id = ").push_bind(id);
        }
        Some(AuditActor::System) => {
            query.push(" AND actor_user_id IS NULL");
        }
        None => {}
    }
    if let Some(action) = &filter.action {
        match action.strip_suffix('*') {
            Some(prefix) => {
                let escaped = prefix
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                query
                    .push(" AND action LIKE ")
                    .push_bind(format!("{escaped}%"));
            }
            None => {
                query.push(" AND action = ").push_bind(action.clone());
            }
        }
    }
    if let Some(entity_type) = &filter.entity_type {
        query
            .push(" AND entity_type = ")
            .push_bind(entity_type.clone());
    }
    if let Some(entity_id) = &filter.entity_id {
        query.push(" AND entity_id = ").push_bind(entity_id.clone());
    }
    if let Some(from) = filter.from {
        query.push(" AND created_at >= ").push_bind(from);
    }
    if let Some(before) = filter.before {
        query.push(" AND created_at < ").push_bind(before);
    }
    query
}

/// Newest-first page of the audit trail. `page` is zero-based; `page_size`
/// is the caller's responsibility to cap (see `routes/audit_log.rs` and
/// `web/pages/admin/audit_log.rs`, which both clamp it before calling this).
pub async fn list(
    pool: &Pool,
    filter: &AuditFilter,
    page: i64,
    page_size: i64,
) -> Result<Vec<AuditLogEntry>, DbError> {
    let entries = filtered(SELECT, filter)
        .push(" ORDER BY created_at DESC, id DESC LIMIT ")
        .push_bind(page_size)
        .push(" OFFSET ")
        .push_bind(page.max(0).saturating_mul(page_size))
        .build_query_as()
        .fetch_all(pool)
        .await?;
    Ok(entries)
}

/// The `limit` entries that follow `after` (the last entry already read),
/// newest first. For reading everything: unlike `list`'s pages, entries
/// written meanwhile can't shift what comes next.
pub async fn list_after(
    pool: &Pool,
    filter: &AuditFilter,
    after: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<AuditLogEntry>, DbError> {
    let mut query = filtered(SELECT, filter);
    if let Some((created_at, id)) = after {
        query
            .push(" AND (created_at < ")
            .push_bind(created_at)
            .push(" OR (created_at = ")
            .push_bind(created_at)
            .push(" AND id < ")
            .push_bind(id)
            .push("))");
    }
    let entries = query
        .push(" ORDER BY created_at DESC, id DESC LIMIT ")
        .push_bind(limit)
        .build_query_as()
        .fetch_all(pool)
        .await?;
    Ok(entries)
}

pub async fn count(pool: &Pool, filter: &AuditFilter) -> Result<i64, DbError> {
    let count = filtered("SELECT COUNT(*) FROM audit_log", filter)
        .build_query_scalar()
        .fetch_one(pool)
        .await?;
    Ok(count)
}

/// Every action and entity type that has been recorded, for the filters.
pub async fn actions(pool: &Pool) -> Result<Vec<String>, DbError> {
    let actions = sqlx::query_scalar("SELECT DISTINCT action FROM audit_log ORDER BY action")
        .fetch_all(pool)
        .await?;
    Ok(actions)
}

pub async fn entity_types(pool: &Pool) -> Result<Vec<String>, DbError> {
    let types =
        sqlx::query_scalar("SELECT DISTINCT entity_type FROM audit_log ORDER BY entity_type")
            .fetch_all(pool)
            .await?;
    Ok(types)
}

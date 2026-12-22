//! Clearing old requests down to a stub.

use servcat_model::{HeldRequest, RetentionClass, RetentionRules};
use sqlx::{MySql, Transaction};
use uuid::Uuid;

use crate::{DbError, Pool};

pub async fn rules(pool: &Pool) -> Result<RetentionRules, DbError> {
    let rows: Vec<(String, i32)> =
        sqlx::query_as("SELECT applies_to, keep_months FROM retention_rules")
            .fetch_all(pool)
            .await?;
    let mut rules = RetentionRules::default();
    for class in RetentionClass::ALL {
        let months = rows.iter().find(|(name, _)| name == class.as_str());
        rules.set(class, months.map(|(_, months)| *months));
    }
    Ok(rules)
}

pub async fn set_rules(pool: &Pool, rules: &RetentionRules) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM retention_rules")
        .execute(&mut *tx)
        .await?;
    for class in RetentionClass::ALL {
        if let Some(months) = rules.get(class) {
            sqlx::query("INSERT INTO retention_rules (applies_to, keep_months) VALUES (?, ?)")
                .bind(class.as_str())
                .bind(months)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// `FROM` and `WHERE` for requests due to be cleared; binds how many months.
fn due(class: RetentionClass) -> String {
    let ended = match class {
        RetentionClass::Unsubmitted => "i.status = 'in_progress' AND i.submitted_at IS NULL \
             AND i.updated_at < DATE_SUB(CURRENT_TIMESTAMP, INTERVAL ? MONTH)"
            .to_string(),
        RetentionClass::Finished(kind) => format!(
            "i.status IN ('resolved', 'closed', 'completed', 'rejected', 'cancelled', 'failed') \
             AND c.kind = '{}' AND COALESCE(i.completed_at, i.updated_at) \
                 < DATE_SUB(CURRENT_TIMESTAMP, INTERVAL ? MONTH)",
            kind.as_str()
        ),
    };
    format!(
        "FROM workflow_instances i JOIN service_catalog_items c ON c.id = i.catalog_item_id \
         WHERE i.purged_at IS NULL AND i.hold_reason IS NULL AND {ended}"
    )
}

pub async fn count_due(pool: &Pool, class: RetentionClass, months: i32) -> Result<i64, DbError> {
    Ok(
        sqlx::query_scalar(&format!("SELECT COUNT(*) {}", due(class)))
            .bind(months)
            .fetch_one(pool)
            .await?,
    )
}

/// In order of id, starting after `after`.
pub async fn list_due(
    pool: &Pool,
    class: RetentionClass,
    months: i32,
    after: Uuid,
    limit: i64,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT i.id {} AND i.id > ? ORDER BY i.id LIMIT ?",
        due(class)
    ))
    .bind(months)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// A request locked so that nobody can change it, or put it on hold, while
/// its files are deleted. Nothing happens unless `finish` is called.
pub struct Purge {
    tx: Transaction<'static, MySql>,
    id: Uuid,
    pub files: i64,
}

/// `None` if it isn't due any more.
pub async fn begin(
    pool: &Pool,
    id: Uuid,
    class: RetentionClass,
    months: i32,
) -> Result<Option<Purge>, DbError> {
    let mut tx = pool.begin().await?;
    // The ticket first, in the order dispatch takes them.
    sqlx::query("SELECT id FROM tickets WHERE workflow_instance_id = ? FOR UPDATE")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    let still_due: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT i.id {} AND i.id = ? FOR UPDATE",
        due(class)
    ))
    .bind(months)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if still_due.is_none() {
        return Ok(None);
    }
    let files =
        sqlx::query_scalar("SELECT COUNT(*) FROM intake_uploads WHERE workflow_instance_id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    Ok(Some(Purge { tx, id, files }))
}

impl Purge {
    pub async fn finish(mut self) -> Result<(), DbError> {
        for sql in [
            "DELETE FROM intake_uploads WHERE workflow_instance_id = ?",
            // A failed ticket has nothing left to send again.
            "UPDATE tickets SET rendered_payload_json = NULL, last_error = NULL, \
                status_error = NULL, next_attempt_at = NULL, next_status_check_at = NULL, \
                dispatch_status = CASE WHEN dispatch_status IN ('pending', 'failed') \
                    THEN 'cancelled' ELSE dispatch_status END \
             WHERE workflow_instance_id = ?",
            "UPDATE request_events SET body = NULL, push_status = NULL, next_push_at = NULL, \
                push_error = NULL, email_pending = FALSE WHERE workflow_instance_id = ?",
            "UPDATE pending_approvals SET comment = NULL WHERE workflow_instance_id = ?",
            "UPDATE instance_approval_steps SET comment = NULL WHERE workflow_instance_id = ?",
            // Never submitted: it isn't going to be now. `updated_at` keeps
            // saying when somebody last did something.
            "UPDATE workflow_instances SET answers_json = JSON_OBJECT(), self_help_json = NULL, \
                completed_at = COALESCE(completed_at, updated_at), \
                status = CASE WHEN status = 'in_progress' THEN 'cancelled' ELSE status END, \
                purged_at = CURRENT_TIMESTAMP, updated_at = updated_at WHERE id = ?",
        ] {
            sqlx::query(sql)
                .bind(self.id)
                .execute(&mut *self.tx)
                .await?;
        }
        self.tx.commit().await?;
        Ok(())
    }
}

/// `false` if it has already been cleared.
pub async fn set_hold(pool: &Pool, id: Uuid, reason: Option<&str>) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE workflow_instances SET hold_reason = ?, updated_at = updated_at \
         WHERE id = ? AND purged_at IS NULL",
    )
    .bind(reason)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn list_held(pool: &Pool) -> Result<Vec<HeldRequest>, DbError> {
    Ok(sqlx::query_as(
        "SELECT i.id, c.name AS item_name, u.display_name AS requester_name, i.hold_reason, \
            i.created_at \
         FROM workflow_instances i JOIN service_catalog_items c ON c.id = i.catalog_item_id \
         JOIN users u ON u.id = i.requester_user_id \
         WHERE i.hold_reason IS NOT NULL ORDER BY i.created_at",
    )
    .fetch_all(pool)
    .await?)
}

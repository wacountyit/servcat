//! How much is waiting, for monitoring.

use crate::{DbError, Pool};

#[derive(Debug, sqlx::FromRow)]
pub struct Operations {
    pub tickets_queued: i64,
    pub oldest_ticket_seconds: i64,
    pub tickets_failed: i64,
    pub comments_queued: i64,
    pub emails_queued: i64,
    pub approvals_pending: i64,
    pub oldest_approval_seconds: i64,
    pub requests_open: i64,
}

pub async fn operations(pool: &Pool) -> Result<Operations, DbError> {
    // An approval offered to several people is one wait, not several.
    Ok(sqlx::query_as(
        "SELECT t.queued AS tickets_queued, t.oldest AS oldest_ticket_seconds, \
            t.failed AS tickets_failed, e.comments AS comments_queued, \
            e.emails AS emails_queued, a.pending AS approvals_pending, \
            a.oldest AS oldest_approval_seconds, i.open_requests AS requests_open \
         FROM (SELECT COUNT(CASE WHEN dispatch_status = 'pending' THEN 1 END) AS queued, \
                    COUNT(CASE WHEN dispatch_status = 'failed' THEN 1 END) AS failed, \
                    CAST(COALESCE(MAX(CASE WHEN dispatch_status = 'pending' \
                        THEN GREATEST(TIMESTAMPDIFF(SECOND, created_at, CURRENT_TIMESTAMP), 0) \
                        END), 0) AS SIGNED) AS oldest \
                FROM tickets WHERE dispatch_status IN ('pending', 'failed')) t, \
              (SELECT COUNT(CASE WHEN push_status = 'pending' THEN 1 END) AS comments, \
                    COUNT(CASE WHEN email_pending THEN 1 END) AS emails \
                FROM request_events WHERE push_status = 'pending' OR email_pending) e, \
              (SELECT COUNT(DISTINCT workflow_instance_id) AS pending, \
                    CAST(COALESCE(MAX(GREATEST( \
                        TIMESTAMPDIFF(SECOND, created_at, CURRENT_TIMESTAMP), 0)), 0) AS SIGNED) \
                        AS oldest \
                FROM pending_approvals WHERE status = 'pending') a, \
              (SELECT COUNT(*) AS open_requests FROM workflow_instances \
                WHERE submitted_at IS NOT NULL AND status IN ('in_progress', \
                    'awaiting_approval', 'submitting', 'submitted', 'in_progress_it')) i",
    )
    .fetch_one(pool)
    .await?)
}

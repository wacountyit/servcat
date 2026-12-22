use chrono::{DateTime, Utc};
use servcat_model::{ApprovalStatus, PendingApproval};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, workflow_instance_id, step_id, chain_step_id, approver_user_id, \
     status, comment, decided_by_user_id, decided_at, expires_at, created_at FROM pending_approvals";

/// The same columns, qualified for queries that join `pending_approvals pa`.
const SELECT_PA: &str = "SELECT pa.id, pa.workflow_instance_id, pa.step_id, pa.chain_step_id, \
     pa.approver_user_id, pa.status, pa.comment, pa.decided_by_user_id, pa.decided_at, \
     pa.expires_at, pa.created_at FROM pending_approvals pa";

/// Who may decide a pending approval: its own approver, or -- for a
/// department-head chain step -- that department's delegate, while
/// delegation is active or once the step has been escalated to them.
/// Never the requester (`wi.requester_user_id <> ?`), whoever they are.
const DECIDER_FILTER: &str = "pa.status = 'pending' AND wi.status = 'awaiting_approval' \
     AND wi.requester_user_id <> ? \
     AND (pa.approver_user_id = ? OR EXISTS ( \
         SELECT 1 FROM instance_approval_steps s JOIN departments d ON d.id = s.department_id \
         WHERE s.id = pa.chain_step_id AND s.step_type = 'department_head' \
           AND pa.approver_user_id = d.head_user_id AND d.delegate_user_id = ? \
           AND (d.delegation_active OR s.escalated_at IS NOT NULL)))";

pub async fn create(
    pool: &Pool,
    workflow_instance_id: Uuid,
    step_id: &str,
    chain_step_id: Option<Uuid>,
    approver_user_id: Uuid,
    expires_at: Option<DateTime<Utc>>,
) -> Result<PendingApproval, DbError> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO pending_approvals \
         (id, workflow_instance_id, step_id, chain_step_id, approver_user_id, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(workflow_instance_id)
    .bind(step_id)
    .bind(chain_step_id)
    .bind(approver_user_id)
    .bind(expires_at)
    .execute(pool)
    .await?;

    get_by_id(pool, id).await?.ok_or_else(|| DbError::NotFound {
        entity: "pending_approval",
        id: id.to_string(),
    })
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<PendingApproval>, DbError> {
    let approval = sqlx::query_as::<_, PendingApproval>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(approval)
}

/// Everything `user_id` may decide right now: their own pending approvals
/// plus, as a delegate, their department head's (see `DECIDER_FILTER`).
pub async fn list_pending_for_approver(
    pool: &Pool,
    user_id: Uuid,
) -> Result<Vec<PendingApproval>, DbError> {
    let approvals = sqlx::query_as::<_, PendingApproval>(&format!(
        "{SELECT_PA} JOIN workflow_instances wi ON wi.id = pa.workflow_instance_id \
         WHERE {DECIDER_FILTER} ORDER BY pa.created_at"
    ))
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(approvals)
}

pub async fn count_pending_for_approver(pool: &Pool, user_id: Uuid) -> Result<i64, DbError> {
    let (count,): (i64,) = sqlx::query_as(&format!(
        "SELECT COUNT(*) FROM pending_approvals pa \
         JOIN workflow_instances wi ON wi.id = pa.workflow_instance_id WHERE {DECIDER_FILTER}"
    ))
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

/// Whether `user_id` may decide approval `id` (same rule as the inbox).
pub async fn can_decide(pool: &Pool, id: Uuid, user_id: Uuid) -> Result<bool, DbError> {
    let row: Option<(i32,)> = sqlx::query_as(&format!(
        "SELECT 1 FROM pending_approvals pa \
         JOIN workflow_instances wi ON wi.id = pa.workflow_instance_id \
         WHERE pa.id = ? AND {DECIDER_FILTER}"
    ))
    .bind(id)
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

pub async fn list_for_instance(
    pool: &Pool,
    workflow_instance_id: Uuid,
) -> Result<Vec<PendingApproval>, DbError> {
    let approvals = sqlx::query_as::<_, PendingApproval>(&format!(
        "{SELECT} WHERE workflow_instance_id = ? ORDER BY created_at, id"
    ))
    .bind(workflow_instance_id)
    .fetch_all(pool)
    .await?;
    Ok(approvals)
}

/// Once one approver decides a step, the step's other pending approvals
/// (other group members, a delegate's copy) are closed as `superseded`.
pub async fn supersede_siblings(
    pool: &Pool,
    workflow_instance_id: Uuid,
    step_id: &str,
    decided_id: Uuid,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE pending_approvals SET status = 'superseded', decided_at = CURRENT_TIMESTAMP \
         WHERE workflow_instance_id = ? AND step_id = ? AND id <> ? AND status = 'pending'",
    )
    .bind(workflow_instance_id)
    .bind(step_id)
    .bind(decided_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Closes every still-pending approval of an instance (its chain was
/// rejected, so nothing else needs deciding).
pub async fn supersede_all_pending(pool: &Pool, workflow_instance_id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE pending_approvals SET status = 'superseded', decided_at = CURRENT_TIMESTAMP \
         WHERE workflow_instance_id = ? AND status = 'pending'",
    )
    .bind(workflow_instance_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Approvals whose `expires_at` has passed and are still `pending` -- polled
/// by the approvals crate's background task to auto-expire and resume the
/// owning instance down its `on_reject` path. The clock is stopped while an
/// approver waits for an answer from the requester.
pub async fn list_expired(pool: &Pool) -> Result<Vec<PendingApproval>, DbError> {
    let approvals = sqlx::query_as::<_, PendingApproval>(&format!(
        "{SELECT_PA} JOIN workflow_instances wi ON wi.id = pa.workflow_instance_id \
         WHERE pa.status = 'pending' AND pa.expires_at IS NOT NULL \
           AND pa.expires_at <= CURRENT_TIMESTAMP AND wi.info_requested_at IS NULL"
    ))
    .fetch_all(pool)
    .await?;
    Ok(approvals)
}

/// Flips status from `pending` to `status`, atomically via the `WHERE`
/// clause, so a decision and an auto-expiry racing each other can't both
/// apply -- only the first write wins and the second affects zero rows.
pub async fn decide(
    pool: &Pool,
    id: Uuid,
    status: ApprovalStatus,
    comment: Option<&str>,
    decided_by_user_id: Option<Uuid>,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE pending_approvals SET status = ?, comment = ?, decided_by_user_id = ?, \
         decided_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'pending'",
    )
    .bind(status)
    .bind(comment)
    .bind(decided_by_user_id)
    .bind(id)
    .execute(pool)
    .await?;

    Ok(result.rows_affected() > 0)
}

/// Whether `user_id` is (or was) asked to approve anything on this
/// instance -- as an approver, the decider, or a department head's
/// delegate -- which lets them view the request they're deciding.
pub async fn is_involved_approver(
    pool: &Pool,
    workflow_instance_id: Uuid,
    user_id: Uuid,
) -> Result<bool, DbError> {
    let row: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM pending_approvals pa \
         LEFT JOIN instance_approval_steps s ON s.id = pa.chain_step_id \
         LEFT JOIN departments d ON d.id = s.department_id \
         WHERE pa.workflow_instance_id = ? AND (pa.approver_user_id = ? \
            OR pa.decided_by_user_id = ? OR (s.step_type = 'department_head' \
            AND d.delegate_user_id = ?)) LIMIT 1",
    )
    .bind(workflow_instance_id)
    .bind(user_id)
    .bind(user_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

/// Open requests whose every remaining approver has been deactivated:
/// `(request, one of the approvers)`.
pub async fn stranded(pool: &Pool) -> Result<Vec<(Uuid, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT wi.id, MIN(u.display_name) FROM workflow_instances wi \
         JOIN pending_approvals pa ON pa.workflow_instance_id = wi.id AND pa.status = 'pending' \
         JOIN users u ON u.id = pa.approver_user_id \
         LEFT JOIN departments d ON d.head_user_id = u.id AND d.delegation_active \
         LEFT JOIN users cover ON cover.id = d.delegate_user_id AND cover.is_active \
         WHERE wi.status = 'awaiting_approval' \
         GROUP BY wi.id HAVING SUM(u.is_active) = 0 AND COUNT(cover.id) = 0 \
         ORDER BY MIN(pa.created_at)",
    )
    .fetch_all(pool)
    .await?)
}

use chrono::{DateTime, Utc};
use servcat_model::{ApprovalStepSpec, ChainStepStatus, InstanceApprovalStep, ServiceApprovalStep};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT_SERVICE: &str =
    "SELECT id, service_id, position, step_type, group_name FROM service_approval_steps";

const SELECT_INSTANCE: &str = "SELECT id, workflow_instance_id, position, step_type, group_name, \
     label, status, routed_via, routing_note, department_id, planned_approver_ids, decided_by, \
     decided_at, comment, \
     activated_at, reminded_at, escalated_at, created_at FROM instance_approval_steps";

pub async fn service_steps(
    pool: &Pool,
    service_id: Uuid,
) -> Result<Vec<ServiceApprovalStep>, DbError> {
    let steps = sqlx::query_as::<_, ServiceApprovalStep>(&format!(
        "{SELECT_SERVICE} WHERE service_id = ? ORDER BY position"
    ))
    .bind(service_id)
    .fetch_all(pool)
    .await?;
    Ok(steps)
}

/// Replaces a service's whole chain, in order.
pub async fn replace_service_steps(
    pool: &Pool,
    service_id: Uuid,
    steps: &[ApprovalStepSpec],
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM service_approval_steps WHERE service_id = ?")
        .bind(service_id)
        .execute(&mut *tx)
        .await?;
    for (i, step) in steps.iter().enumerate() {
        sqlx::query(
            "INSERT INTO service_approval_steps (id, service_id, position, step_type, group_name) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4())
        .bind(service_id)
        .bind(i as i32 + 1)
        .bind(step.step_type)
        .bind(&step.group_name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub struct NewInstanceStep<'a> {
    pub position: i32,
    pub spec: &'a ApprovalStepSpec,
    pub label: &'a str,
    pub status: ChainStepStatus,
    pub routed_via: Option<&'a str>,
    pub routing_note: Option<&'a str>,
    pub department_id: Option<Uuid>,
    pub planned_approver_ids: &'a [Uuid],
}

/// Inserts a request's whole chain snapshot in one transaction.
pub async fn create_instance_steps(
    pool: &Pool,
    workflow_instance_id: Uuid,
    steps: &[NewInstanceStep<'_>],
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    for step in steps {
        sqlx::query(
            "INSERT INTO instance_approval_steps \
             (id, workflow_instance_id, position, step_type, group_name, label, status, \
              routed_via, routing_note, department_id, planned_approver_ids) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4())
        .bind(workflow_instance_id)
        .bind(step.position)
        .bind(step.spec.step_type)
        .bind(&step.spec.group_name)
        .bind(step.label)
        .bind(step.status)
        .bind(step.routed_via)
        .bind(step.routing_note)
        .bind(step.department_id)
        .bind(sqlx::types::Json(step.planned_approver_ids))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn instance_steps(
    pool: &Pool,
    workflow_instance_id: Uuid,
) -> Result<Vec<InstanceApprovalStep>, DbError> {
    let steps = sqlx::query_as::<_, InstanceApprovalStep>(&format!(
        "{SELECT_INSTANCE} WHERE workflow_instance_id = ? ORDER BY position"
    ))
    .bind(workflow_instance_id)
    .fetch_all(pool)
    .await?;
    Ok(steps)
}

pub async fn get_instance_step(
    pool: &Pool,
    id: Uuid,
) -> Result<Option<InstanceApprovalStep>, DbError> {
    let step =
        sqlx::query_as::<_, InstanceApprovalStep>(&format!("{SELECT_INSTANCE} WHERE id = ?"))
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(step)
}

/// Marks a step active (`pending`), possibly re-routed since the chain
/// started (an updated assignment is recorded over the original one).
pub async fn activate(
    pool: &Pool,
    id: Uuid,
    routed_via: Option<&str>,
    routing_note: Option<&str>,
    department_id: Option<Uuid>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE instance_approval_steps SET status = 'pending', activated_at = CURRENT_TIMESTAMP, \
         routed_via = COALESCE(?, routed_via), routing_note = COALESCE(?, routing_note), \
         department_id = COALESCE(?, department_id) WHERE id = ?",
    )
    .bind(routed_via)
    .bind(routing_note)
    .bind(department_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn skip(pool: &Pool, id: Uuid, routed_via: &str, note: &str) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE instance_approval_steps SET status = 'skipped', routed_via = ?, routing_note = ? \
         WHERE id = ?",
    )
    .bind(routed_via)
    .bind(note)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records the decision on an active step. Returns false if the step was
/// no longer `pending` (decided concurrently).
pub async fn decide(
    pool: &Pool,
    id: Uuid,
    status: ChainStepStatus,
    decided_by: Uuid,
    comment: Option<&str>,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE instance_approval_steps SET status = ?, decided_by = ?, comment = ?, \
         decided_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'pending'",
    )
    .bind(status)
    .bind(decided_by)
    .bind(comment)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// After a rejection, nothing further in the chain will be asked.
pub async fn skip_remaining(pool: &Pool, workflow_instance_id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE instance_approval_steps SET status = 'skipped', routed_via = 'chain_rejected', \
         routing_note = 'Not reached: an earlier step was rejected' \
         WHERE workflow_instance_id = ? AND status IN ('waiting', 'pending')",
    )
    .bind(workflow_instance_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Active steps that have been pending since before `older_than` and not
/// reminded yet -- polled by the server's reminder task. Not while the
/// requester owes the approver an answer.
pub async fn due_for_reminder(
    pool: &Pool,
    older_than: DateTime<Utc>,
) -> Result<Vec<InstanceApprovalStep>, DbError> {
    let steps = sqlx::query_as::<_, InstanceApprovalStep>(&format!(
        "{SELECT_INSTANCE} WHERE status = 'pending' AND reminded_at IS NULL \
         AND activated_at IS NOT NULL AND activated_at <= ? \
         AND NOT EXISTS (SELECT 1 FROM workflow_instances wi \
            WHERE wi.id = instance_approval_steps.workflow_instance_id \
              AND wi.info_requested_at IS NOT NULL)"
    ))
    .bind(older_than)
    .fetch_all(pool)
    .await?;
    Ok(steps)
}

pub async fn mark_reminded(pool: &Pool, id: Uuid, escalated: bool) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE instance_approval_steps SET reminded_at = CURRENT_TIMESTAMP, \
         escalated_at = CASE WHEN ? THEN CURRENT_TIMESTAMP ELSE escalated_at END WHERE id = ?",
    )
    .bind(escalated)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Every service's chain, keyed by service id (one query for the catalog
/// page's generated approval labels).
pub async fn all_service_steps(
    pool: &Pool,
) -> Result<std::collections::HashMap<Uuid, Vec<ApprovalStepSpec>>, DbError> {
    let steps = sqlx::query_as::<_, ServiceApprovalStep>(&format!(
        "{SELECT_SERVICE} ORDER BY service_id, position"
    ))
    .fetch_all(pool)
    .await?;
    let mut map: std::collections::HashMap<Uuid, Vec<ApprovalStepSpec>> = Default::default();
    for step in steps {
        map.entry(step.service_id).or_default().push(step.spec());
    }
    Ok(map)
}

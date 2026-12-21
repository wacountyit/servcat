use serde_json::Value as JsonValue;
use servcat_model::{InstanceStatus, WorkflowInstance};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, workflow_definition_id, catalog_item_id, parent_instance_id, \
     requester_user_id, status, \
     current_step_id, answers_json, self_help_json, created_at, updated_at, completed_at \
     FROM workflow_instances";

pub async fn create(
    pool: &Pool,
    workflow_definition_id: Uuid,
    catalog_item_id: Uuid,
    requester_user_id: Uuid,
    entry_step_id: &str,
    self_help_json: Option<&JsonValue>,
) -> Result<WorkflowInstance, DbError> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workflow_instances \
         (id, workflow_definition_id, catalog_item_id, requester_user_id, current_step_id, \
          answers_json, self_help_json) \
         VALUES (?, ?, ?, ?, ?, JSON_OBJECT(), ?)",
    )
    .bind(id)
    .bind(workflow_definition_id)
    .bind(catalog_item_id)
    .bind(requester_user_id)
    .bind(entry_step_id)
    .bind(self_help_json)
    .execute(pool)
    .await?;

    get_by_id(pool, id).await?.ok_or_else(|| DbError::NotFound {
        entity: "workflow_instance",
        id: id.to_string(),
    })
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<WorkflowInstance>, DbError> {
    let instance = sqlx::query_as::<_, WorkflowInstance>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(instance)
}

pub async fn list_for_requester(
    pool: &Pool,
    requester_user_id: Uuid,
) -> Result<Vec<WorkflowInstance>, DbError> {
    let instances = sqlx::query_as::<_, WorkflowInstance>(&format!(
        "{SELECT} WHERE requester_user_id = ? ORDER BY created_at DESC"
    ))
    .bind(requester_user_id)
    .fetch_all(pool)
    .await?;
    Ok(instances)
}

pub async fn list_awaiting_approval(pool: &Pool) -> Result<Vec<WorkflowInstance>, DbError> {
    let instances = sqlx::query_as::<_, WorkflowInstance>(&format!(
        "{SELECT} WHERE status = 'awaiting_approval' ORDER BY created_at"
    ))
    .fetch_all(pool)
    .await?;
    Ok(instances)
}

/// Persists the workflow-engine's result of advancing an instance: its new
/// current step, merged answers, and status. Terminal statuses also stamp
/// `completed_at`. Only touches a request that is still open for changes:
/// `None` means it has since been submitted or closed (e.g. by a double
/// click), and nothing was written.
pub async fn save_progress(
    pool: &Pool,
    id: Uuid,
    current_step_id: &str,
    answers_json: &JsonValue,
    status: InstanceStatus,
) -> Result<Option<WorkflowInstance>, DbError> {
    let is_terminal = matches!(
        status,
        InstanceStatus::Completed
            | InstanceStatus::Rejected
            | InstanceStatus::Cancelled
            | InstanceStatus::Failed
    );

    let result = sqlx::query(
        "UPDATE workflow_instances SET \
            current_step_id = ?, \
            answers_json = ?, \
            status = ?, \
            completed_at = CASE WHEN ? THEN CURRENT_TIMESTAMP ELSE completed_at END \
         WHERE id = ? AND status IN ('in_progress', 'awaiting_approval')",
    )
    .bind(current_step_id)
    .bind(answers_json)
    .bind(status)
    .bind(is_terminal)
    .bind(id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }

    get_by_id(pool, id).await
}

/// Moves a request on from `submitting` once its ticket is delivered.
/// `false` if something else already did.
pub async fn finish_submitting(
    pool: &Pool,
    id: Uuid,
    current_step_id: &str,
    status: InstanceStatus,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE workflow_instances SET current_step_id = ?, status = ?, \
            completed_at = CASE WHEN ? THEN NULL ELSE CURRENT_TIMESTAMP END \
         WHERE id = ? AND status = 'submitting'",
    )
    .bind(current_step_id)
    .bind(status)
    .bind(status == InstanceStatus::InProgress)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Requests whose ticket was delivered but which never moved on, because
/// the process stopped in between.
pub async fn list_delivered_but_submitting(pool: &Pool) -> Result<Vec<WorkflowInstance>, DbError> {
    let instances = sqlx::query_as::<_, WorkflowInstance>(&format!(
        "{SELECT} WHERE status = 'submitting' \
           AND EXISTS (SELECT 1 FROM tickets t WHERE t.workflow_instance_id = workflow_instances.id) \
           AND NOT EXISTS (SELECT 1 FROM tickets t WHERE t.workflow_instance_id = workflow_instances.id \
                           AND t.dispatch_status IN ('pending', 'failed'))"
    ))
    .fetch_all(pool)
    .await?;
    Ok(instances)
}

/// Requests that are ready for a ticket but have none: at a `submit_ticket`
/// step, with every approval passed (or none needed), untouched for
/// `min_age_seconds`. Left behind when the web request that should have
/// queued the ticket was cut short after the approval was recorded.
pub async fn list_ready_without_ticket(
    pool: &Pool,
    min_age_seconds: i64,
) -> Result<Vec<WorkflowInstance>, DbError> {
    let instances = sqlx::query_as::<_, WorkflowInstance>(&format!(
        "{SELECT} WHERE status IN ('in_progress', 'awaiting_approval') \
           AND updated_at < DATE_SUB(CURRENT_TIMESTAMP, INTERVAL ? SECOND) \
           AND NOT EXISTS (SELECT 1 FROM tickets t WHERE t.workflow_instance_id = workflow_instances.id) \
           AND EXISTS (SELECT 1 FROM workflow_definitions d \
                WHERE d.id = workflow_instances.workflow_definition_id \
                  AND JSON_CONTAINS(d.definition_json, \
                      JSON_OBJECT('id', current_step_id, 'kind', JSON_OBJECT('type', 'submit_ticket')), \
                      '$.steps')) \
           AND NOT EXISTS (SELECT 1 FROM instance_approval_steps s \
                WHERE s.workflow_instance_id = workflow_instances.id \
                  AND (s.status NOT IN ('approved', 'skipped') \
                       OR s.decided_at >= DATE_SUB(CURRENT_TIMESTAMP, INTERVAL ? SECOND))) \
           AND (EXISTS (SELECT 1 FROM instance_approval_steps s \
                    WHERE s.workflow_instance_id = workflow_instances.id) \
                OR NOT EXISTS (SELECT 1 FROM service_approval_steps s \
                    WHERE s.service_id = workflow_instances.catalog_item_id))"
    ))
    .bind(min_age_seconds)
    .bind(min_age_seconds)
    .fetch_all(pool)
    .await?;
    Ok(instances)
}

pub async fn set_parent(pool: &Pool, id: Uuid, parent_instance_id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE workflow_instances SET parent_instance_id = ? WHERE id = ?")
        .bind(parent_instance_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_children(
    pool: &Pool,
    parent_instance_id: Uuid,
) -> Result<Vec<WorkflowInstance>, DbError> {
    let instances = sqlx::query_as::<_, WorkflowInstance>(&format!(
        "{SELECT} WHERE parent_instance_id = ? ORDER BY created_at"
    ))
    .bind(parent_instance_id)
    .fetch_all(pool)
    .await?;
    Ok(instances)
}

/// Replaces an instance's answers without touching its step or status
/// (used to pre-fill a child request).
pub async fn set_answers(pool: &Pool, id: Uuid, answers_json: &JsonValue) -> Result<(), DbError> {
    sqlx::query("UPDATE workflow_instances SET answers_json = ? WHERE id = ?")
        .bind(answers_json)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

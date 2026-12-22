use serde_json::Value as JsonValue;
use servcat_model::{
    DispatchStatus, InstanceStatus, RequestEventKind, RequestFilter, RequestState, RequestSummary,
    WorkflowInstance,
};
use sqlx::{MySql, QueryBuilder};
use uuid::Uuid;

use super::request_events::{self, NewEvent};
use crate::{DbError, Pool, escape_like};

const SELECT: &str = "SELECT id, workflow_definition_id, catalog_item_id, parent_instance_id, \
     requester_user_id, status, \
     current_step_id, answers_json, self_help_json, created_at, submitted_at, updated_at, \
     completed_at, info_requested_at, info_requested_by, purged_at, hold_reason \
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
    .bind(!status.is_open())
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
    .bind(status.is_open())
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

/// Notes that a request has been submitted, the first time it's called.
pub async fn mark_submitted(pool: &Pool, id: Uuid, email: bool) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE workflow_instances SET submitted_at = CURRENT_TIMESTAMP \
         WHERE id = ? AND submitted_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() > 0 {
        let requester: Uuid =
            sqlx::query_scalar("SELECT requester_user_id FROM workflow_instances WHERE id = ?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        let event = NewEvent {
            actor: Some(requester),
            email,
            ..NewEvent::new(RequestEventKind::Submitted)
        };
        request_events::insert(&mut tx, id, &event).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    Done,
    /// Its ticket is being sent, or may have got through; there's no telling
    /// yet whether IT has it.
    MaybeWithIt,
    /// IT has it, and can't be told from here.
    WithIt,
    /// It had already ended.
    AlreadyOver,
}

/// Cancels an open or failed request and everything still pending on it. If
/// IT already has the ticket, a note saying so is queued for it, provided
/// `can_tell_it`.
pub async fn withdraw(
    pool: &Pool,
    id: Uuid,
    actor: Uuid,
    reason: Option<&str>,
    can_tell_it: bool,
) -> Result<Withdrawal, DbError> {
    let mut tx = pool.begin().await?;
    // The ticket first, in the order dispatch takes them.
    let ticket_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM tickets WHERE workflow_instance_id = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let ticket: Option<(DispatchStatus, bool)> = match ticket_id {
        Some(ticket_id) => {
            sqlx::query_as(
                "SELECT dispatch_status, maybe_delivered FROM tickets WHERE id = ? FOR UPDATE",
            )
            .bind(ticket_id)
            .fetch_optional(&mut *tx)
            .await?
        }
        None => None,
    };
    let (status, requester): (InstanceStatus, Uuid) = sqlx::query_as(
        "SELECT status, requester_user_id FROM workflow_instances WHERE id = ? FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;

    if !status.is_open() && status != InstanceStatus::Failed {
        return Ok(Withdrawal::AlreadyOver);
    }
    let with_it = match ticket {
        // Queued a moment ago, after we looked.
        None if status == InstanceStatus::Submitting => return Ok(Withdrawal::MaybeWithIt),
        None => false,
        Some((DispatchStatus::Pending | DispatchStatus::Failed, true)) => {
            return Ok(Withdrawal::MaybeWithIt);
        }
        Some((DispatchStatus::Pending | DispatchStatus::Failed, false)) => {
            sqlx::query(
                "UPDATE tickets SET dispatch_status = 'cancelled', next_attempt_at = NULL WHERE id = ?",
            )
            .bind(ticket_id)
            .execute(&mut *tx)
            .await?;
            false
        }
        Some((DispatchStatus::Cancelled, _)) => false,
        Some((DispatchStatus::Sent | DispatchStatus::Acked, _)) if !can_tell_it => {
            return Ok(Withdrawal::WithIt);
        }
        Some((DispatchStatus::Sent | DispatchStatus::Acked, _)) => {
            sqlx::query("UPDATE tickets SET next_status_check_at = NULL WHERE id = ?")
                .bind(ticket_id)
                .execute(&mut *tx)
                .await?;
            true
        }
    };

    sqlx::query(
        "UPDATE workflow_instances SET status = 'cancelled', completed_at = CURRENT_TIMESTAMP, \
            info_requested_at = NULL, info_requested_by = NULL WHERE id = ?",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE instance_approval_steps SET status = 'skipped', routed_via = 'withdrawn', \
            routing_note = 'Not needed: the request was withdrawn' \
         WHERE workflow_instance_id = ? AND status IN ('waiting', 'pending')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE pending_approvals SET status = 'superseded', decided_at = CURRENT_TIMESTAMP \
         WHERE workflow_instance_id = ? AND status = 'pending'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let event = NewEvent {
        actor: Some(actor),
        body: reason,
        email: actor != requester,
        push: with_it,
        ..NewEvent::new(RequestEventKind::Cancelled)
    };
    request_events::insert(&mut tx, id, &event).await?;
    tx.commit().await?;
    Ok(Withdrawal::Done)
}

/// Puts a request's approval on hold until the requester answers
/// `question`. `false` if it isn't waiting on an approval any more.
pub async fn request_info(
    pool: &Pool,
    id: Uuid,
    approver: Uuid,
    question: &str,
    push: bool,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE workflow_instances SET info_requested_at = COALESCE(info_requested_at, CURRENT_TIMESTAMP), \
            info_requested_by = ?, updated_at = CURRENT_TIMESTAMP \
         WHERE id = ? AND status = 'awaiting_approval'",
    )
    .bind(approver)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    let event = NewEvent {
        actor: Some(approver),
        body: Some(question),
        email: true,
        push,
        ..NewEvent::new(RequestEventKind::InfoRequested)
    };
    request_events::insert(&mut tx, id, &event).await?;
    tx.commit().await?;
    Ok(true)
}

/// Records the requester's answer and lets the approval carry on, its
/// reminder and expiry pushed back by however long it was on hold. `false`
/// (writing nothing) if nobody was waiting for one.
pub async fn answer_info(
    pool: &Pool,
    id: Uuid,
    requester: Uuid,
    answer: &str,
    push: bool,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let held: Option<i64> = sqlx::query_scalar(
        "SELECT TIMESTAMPDIFF(SECOND, info_requested_at, CURRENT_TIMESTAMP) \
         FROM workflow_instances WHERE id = ? AND info_requested_at IS NOT NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(held) = held else {
        return Ok(false);
    };
    for (table, column) in [
        ("pending_approvals", "expires_at"),
        ("instance_approval_steps", "activated_at"),
    ] {
        sqlx::query(&format!(
            "UPDATE {table} SET {column} = DATE_ADD({column}, INTERVAL ? SECOND) \
             WHERE workflow_instance_id = ? AND status = 'pending'"
        ))
        .bind(held)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE workflow_instances SET info_requested_at = NULL, info_requested_by = NULL WHERE id = ?",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let event = NewEvent {
        actor: Some(requester),
        body: Some(answer),
        email: true,
        push,
        ..NewEvent::new(RequestEventKind::InfoProvided)
    };
    request_events::insert(&mut tx, id, &event).await?;
    tx.commit().await?;
    Ok(true)
}

/// An approver decided without waiting for the answer.
pub async fn clear_info_request(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE workflow_instances SET info_requested_at = NULL, info_requested_by = NULL \
         WHERE id = ? AND info_requested_at IS NOT NULL",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// When anything last happened to a request, here or in the ticketing system.
const LAST_ACTIVITY: &str = "GREATEST(wi.updated_at, \
     COALESCE((SELECT MAX(e.created_at) FROM request_events e \
        WHERE e.workflow_instance_id = wi.id), wi.updated_at), \
     COALESCE(t.external_updated_at, wi.updated_at))";

const SEARCH_FROM: &str = " FROM workflow_instances wi \
     JOIN service_catalog_items i ON i.id = wi.catalog_item_id \
     JOIN users u ON u.id = wi.requester_user_id \
     LEFT JOIN departments d ON d.id = u.department_id \
     LEFT JOIN tickets t ON t.id = (SELECT t2.id FROM tickets t2 \
        WHERE t2.workflow_instance_id = wi.id ORDER BY t2.created_at DESC LIMIT 1)";

fn search_query(select: &str, filter: &RequestFilter) -> QueryBuilder<'static, MySql> {
    let statuses = |open: bool| {
        InstanceStatus::ALL
            .iter()
            .filter(|s| s.is_open() == open)
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut query = QueryBuilder::new(format!("{select}{SEARCH_FROM} WHERE TRUE"));
    if let Some(id) = filter.requester {
        query.push(" AND wi.requester_user_id = ").push_bind(id);
    }
    if filter.submitted_only {
        query.push(" AND wi.submitted_at IS NOT NULL");
    }
    match filter.state {
        Some(RequestState::Open) => {
            query.push(format!(" AND wi.status IN ({})", statuses(true)));
        }
        Some(RequestState::Finished) => {
            query.push(format!(" AND wi.status IN ({})", statuses(false)));
        }
        Some(RequestState::NeedsReply) => {
            query.push(" AND wi.info_requested_at IS NOT NULL");
        }
        Some(RequestState::Status(status)) => {
            query.push(" AND wi.status = ").push_bind(status);
        }
        None => {}
    }
    if let Some(id) = filter.catalog_item {
        query.push(" AND wi.catalog_item_id = ").push_bind(id);
    }
    if let Some(id) = filter.department {
        query.push(" AND u.department_id = ").push_bind(id);
    }
    if let Some(from) = filter.from {
        query
            .push(" AND COALESCE(wi.submitted_at, wi.created_at) >= ")
            .push_bind(from);
    }
    if let Some(before) = filter.before {
        query
            .push(" AND COALESCE(wi.submitted_at, wi.created_at) < ")
            .push_bind(before);
    }
    if let Some(days) = filter.stuck_days {
        query
            .push(format!(
                " AND wi.status IN ({}) AND {LAST_ACTIVITY} < DATE_SUB(CURRENT_TIMESTAMP, INTERVAL ",
                statuses(true)
            ))
            .push_bind(days)
            .push(" DAY)");
    }
    if let Some(text) = &filter.text {
        let like = format!("%{}%", escape_like(text));
        query.push(" AND (i.name LIKE ").push_bind(like.clone());
        for column in ["u.display_name", "u.email", "t.external_ticket_id"] {
            query
                .push(format!(" OR {column} LIKE "))
                .push_bind(like.clone());
        }
        if let Ok(id) = text.parse::<Uuid>() {
            query.push(" OR wi.id = ").push_bind(id);
        }
        query.push(")");
    }
    query
}

/// A page of requests, latest first. `page` is zero-based.
pub async fn search(
    pool: &Pool,
    filter: &RequestFilter,
    page: i64,
    page_size: i64,
) -> Result<Vec<RequestSummary>, DbError> {
    let select = format!(
        "SELECT wi.id, i.name AS item_name, u.display_name AS requester_name, \
         d.name AS department_name, wi.status, \
         wi.info_requested_at IS NOT NULL AS needs_reply, \
         COALESCE(wi.submitted_at, wi.created_at) AS submitted_at, \
         {LAST_ACTIVITY} AS last_activity_at, \
         t.external_ticket_id, t.external_ticket_url, t.external_status"
    );
    let rows = search_query(&select, filter)
        .push(" ORDER BY COALESCE(wi.submitted_at, wi.created_at) DESC, wi.id DESC LIMIT ")
        .push_bind(page_size)
        .push(" OFFSET ")
        .push_bind(page.max(0).saturating_mul(page_size))
        .build_query_as()
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn count(pool: &Pool, filter: &RequestFilter) -> Result<i64, DbError> {
    let count = search_query("SELECT COUNT(*)", filter)
        .build_query_scalar()
        .fetch_one(pool)
        .await?;
    Ok(count)
}

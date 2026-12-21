//! The ticket outbox. A ticket is `pending` from the moment its request is
//! ready until a dispatch attempt succeeds (`sent`) or is given up on
//! (`failed`). Every transition is conditional on the current status, so
//! two workers, or a worker and an admin, can't both act on one ticket.

use serde_json::Value as JsonValue;
use servcat_model::{TargetSystem, Ticket};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT id, workflow_instance_id, target_system, rendered_payload_json, \
     external_ticket_id, external_ticket_url, dispatch_status, attempts, next_attempt_at, \
     maybe_delivered, last_error, created_at, updated_at FROM tickets";

/// A ticket's content, or why it couldn't be prepared.
pub type Prepared<'a> = Result<(TargetSystem, &'a JsonValue), &'a str>;

/// Writes a request's ticket and moves the request on, in one transaction:
/// to `submitting` with the ticket due now, or, if it couldn't be prepared,
/// both to `failed`. `false` (writing nothing) if the request has already
/// been submitted or closed.
pub async fn queue(
    pool: &Pool,
    id: Uuid,
    workflow_instance_id: Uuid,
    current_step_id: &str,
    answers_json: &JsonValue,
    prepared: Prepared<'_>,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let moved = sqlx::query(
        "UPDATE workflow_instances SET current_step_id = ?, answers_json = ?, status = ?, \
            completed_at = CASE WHEN ? THEN CURRENT_TIMESTAMP ELSE NULL END \
         WHERE id = ? AND status IN ('in_progress', 'awaiting_approval')",
    )
    .bind(current_step_id)
    .bind(answers_json)
    .bind(if prepared.is_ok() {
        "submitting"
    } else {
        "failed"
    })
    .bind(prepared.is_err())
    .bind(workflow_instance_id)
    .execute(&mut *tx)
    .await?;
    if moved.rows_affected() == 0 {
        return Ok(false);
    }

    let insert = match prepared {
        Ok((target_system, payload)) => sqlx::query(
            "INSERT INTO tickets (id, workflow_instance_id, target_system, \
                rendered_payload_json, next_attempt_at) \
             VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP)",
        )
        .bind(id)
        .bind(workflow_instance_id)
        .bind(target_system)
        .bind(payload),
        Err(error) => sqlx::query(
            "INSERT INTO tickets (id, workflow_instance_id, dispatch_status, last_error) \
             VALUES (?, ?, 'failed', ?)",
        )
        .bind(id)
        .bind(workflow_instance_id)
        .bind(error),
    };
    insert.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn get_by_id(pool: &Pool, id: Uuid) -> Result<Option<Ticket>, DbError> {
    let ticket = sqlx::query_as::<_, Ticket>(&format!("{SELECT} WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(ticket)
}

/// The latest ticket for a request, if its workflow has reached a
/// `SubmitTicket` step.
pub async fn get_by_instance_id(
    pool: &Pool,
    workflow_instance_id: Uuid,
) -> Result<Option<Ticket>, DbError> {
    let ticket = sqlx::query_as::<_, Ticket>(&format!(
        "{SELECT} WHERE workflow_instance_id = ? ORDER BY created_at DESC LIMIT 1"
    ))
    .bind(workflow_instance_id)
    .fetch_optional(pool)
    .await?;
    Ok(ticket)
}

pub async fn list_due(pool: &Pool, limit: i64) -> Result<Vec<Uuid>, DbError> {
    let ids = sqlx::query_scalar(
        "SELECT id FROM tickets WHERE dispatch_status = 'pending' \
           AND next_attempt_at <= CURRENT_TIMESTAMP ORDER BY next_attempt_at LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Takes a due ticket for one attempt, for up to `lease_seconds`. Returns
/// it with that attempt counted, but with `maybe_delivered` as it was
/// *before*: the stored flag is set for the duration, so if the process
/// dies mid-send the next attempt knows to look first. `None` if another
/// worker got there first.
pub async fn claim(pool: &Pool, id: Uuid, lease_seconds: i64) -> Result<Option<Ticket>, DbError> {
    let Some(mut ticket) = get_by_id(pool, id).await? else {
        return Ok(None);
    };
    let result = sqlx::query(
        "UPDATE tickets SET attempts = attempts + 1, maybe_delivered = TRUE, \
            next_attempt_at = DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND) \
         WHERE id = ? AND dispatch_status = 'pending' AND attempts = ? \
           AND next_attempt_at <= CURRENT_TIMESTAMP",
    )
    .bind(lease_seconds)
    .bind(id)
    .bind(ticket.attempts)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    ticket.attempts += 1;
    Ok(Some(ticket))
}

pub async fn mark_sent(
    pool: &Pool,
    id: Uuid,
    external_ticket_id: &str,
    external_ticket_url: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE tickets SET dispatch_status = 'sent', external_ticket_id = ?, \
         external_ticket_url = ?, last_error = NULL, next_attempt_at = NULL, \
         maybe_delivered = FALSE WHERE id = ? AND dispatch_status = 'pending'",
    )
    .bind(external_ticket_id)
    .bind(external_ticket_url)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn schedule_retry(
    pool: &Pool,
    id: Uuid,
    delay_seconds: i64,
    error: &str,
    maybe_delivered: bool,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE tickets SET last_error = ?, maybe_delivered = ?, \
            next_attempt_at = DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND) \
         WHERE id = ? AND dispatch_status = 'pending'",
    )
    .bind(error)
    .bind(maybe_delivered)
    .bind(delay_seconds)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Gives up on a ticket, failing its request with it.
pub async fn mark_failed(
    pool: &Pool,
    ticket: &Ticket,
    error: &str,
    maybe_delivered: bool,
) -> Result<(), DbError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE tickets SET dispatch_status = 'failed', last_error = ?, maybe_delivered = ?, \
            next_attempt_at = NULL WHERE id = ? AND dispatch_status = 'pending'",
    )
    .bind(error)
    .bind(maybe_delivered)
    .bind(ticket.id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() > 0 {
        sqlx::query(
            "UPDATE workflow_instances SET status = 'failed', completed_at = CURRENT_TIMESTAMP \
             WHERE id = ? AND status = 'submitting'",
        )
        .bind(ticket.workflow_instance_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Puts a failed ticket back in the queue with fresh content, and its
/// request back to `submitting`. `false` if it isn't failed any more.
pub async fn requeue(
    pool: &Pool,
    ticket: &Ticket,
    target_system: TargetSystem,
    payload: &JsonValue,
    maybe_delivered: bool,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE tickets SET dispatch_status = 'pending', target_system = ?, \
            rendered_payload_json = ?, maybe_delivered = ?, attempts = 0, \
            next_attempt_at = CURRENT_TIMESTAMP, last_error = NULL, failure_notified_at = NULL \
         WHERE id = ? AND dispatch_status = 'failed'",
    )
    .bind(target_system)
    .bind(payload)
    .bind(maybe_delivered)
    .bind(ticket.id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE workflow_instances SET status = 'submitting', completed_at = NULL \
         WHERE id = ? AND status = 'failed'",
    )
    .bind(ticket.workflow_instance_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Failed tickets first, then those still being retried or queued.
pub async fn list_undelivered(pool: &Pool, limit: i64) -> Result<Vec<Ticket>, DbError> {
    let tickets = sqlx::query_as::<_, Ticket>(&format!(
        "{SELECT} WHERE dispatch_status IN ('failed', 'pending') \
         ORDER BY dispatch_status = 'pending', created_at DESC LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(tickets)
}

pub async fn count_failed(pool: &Pool) -> Result<i64, DbError> {
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM tickets WHERE dispatch_status = 'failed'")
        .fetch_one(pool)
        .await?;
    Ok(count)
}

/// Failed tickets admins haven't been emailed about.
pub async fn list_unnotified_failures(pool: &Pool) -> Result<Vec<Ticket>, DbError> {
    let tickets = sqlx::query_as::<_, Ticket>(&format!(
        "{SELECT} WHERE dispatch_status = 'failed' AND failure_notified_at IS NULL \
         ORDER BY created_at LIMIT 100"
    ))
    .fetch_all(pool)
    .await?;
    Ok(tickets)
}

pub async fn mark_failure_notified(pool: &Pool, id: Uuid) -> Result<(), DbError> {
    sqlx::query("UPDATE tickets SET failure_notified_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

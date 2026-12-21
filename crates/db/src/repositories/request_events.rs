//! A request's timeline. Entries double as two small outboxes: emails still
//! to send about them (`email_pending`), and messages still to add to the
//! ticket (`push_status`).

use servcat_model::{RequestEvent, RequestEventKind};
use sqlx::{MySql, mysql::MySqlConnection};
use uuid::Uuid;

use crate::{DbError, Pool};

const SELECT: &str = "SELECT e.id, e.workflow_instance_id, e.kind, e.actor_user_id, e.detail, \
     e.body, e.created_at, e.push_status, e.push_attempts, e.push_error FROM request_events e";

const MAX_DETAIL_CHARS: usize = 500;

#[derive(Debug, Clone, Copy)]
pub struct NewEvent<'a> {
    pub kind: RequestEventKind,
    pub actor: Option<Uuid>,
    pub detail: Option<&'a str>,
    pub body: Option<&'a str>,
    /// Email whoever this concerns.
    pub email: bool,
    /// Add it to the ticket too, once there is one.
    pub push: bool,
}

impl NewEvent<'_> {
    pub fn new(kind: RequestEventKind) -> Self {
        NewEvent {
            kind,
            actor: None,
            detail: None,
            body: None,
            email: false,
            push: false,
        }
    }
}

/// Takes a connection so it can join the transaction that made it happen.
pub async fn insert(
    conn: &mut MySqlConnection,
    workflow_instance_id: Uuid,
    event: &NewEvent<'_>,
) -> Result<(), DbError> {
    let detail: Option<String> = event
        .detail
        .map(|d| d.chars().take(MAX_DETAIL_CHARS).collect());
    sqlx::query(
        "INSERT INTO request_events \
         (workflow_instance_id, kind, actor_user_id, detail, body, email_pending, push_status, next_push_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP)",
    )
    .bind(workflow_instance_id)
    .bind(event.kind)
    .bind(event.actor)
    .bind(detail)
    .bind(event.body)
    .bind(event.email)
    .bind(event.push.then_some("pending"))
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn add(
    pool: &Pool,
    workflow_instance_id: Uuid,
    event: &NewEvent<'_>,
) -> Result<(), DbError> {
    let mut conn = pool.acquire().await?;
    insert(&mut conn, workflow_instance_id, event).await
}

/// For events noted partway through moving a request along, where failing
/// would strand it.
pub async fn add_or_log(pool: &Pool, workflow_instance_id: Uuid, event: &NewEvent<'_>) {
    if let Err(err) = add(pool, workflow_instance_id, event).await {
        tracing::error!(error = %err, %workflow_instance_id, ?event, "could not add to request timeline");
    }
}

pub async fn list_for_instance(
    pool: &Pool,
    workflow_instance_id: Uuid,
) -> Result<Vec<RequestEvent>, DbError> {
    let events = sqlx::query_as::<_, RequestEvent>(&format!(
        "{SELECT} WHERE e.workflow_instance_id = ? ORDER BY e.id"
    ))
    .bind(workflow_instance_id)
    .fetch_all(pool)
    .await?;
    Ok(events)
}

/// Takes the oldest events with an email still to send. Each is marked as
/// it's taken: a mail server that hangs must not cause repeats.
pub async fn take_emails(pool: &Pool, limit: i64) -> Result<Vec<RequestEvent>, DbError> {
    let mut events = sqlx::query_as::<_, RequestEvent>(&format!(
        "{SELECT} WHERE e.email_pending ORDER BY e.id LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut taken = Vec::with_capacity(events.len());
    for event in events.drain(..) {
        let result = sqlx::query::<MySql>(
            "UPDATE request_events SET email_pending = FALSE WHERE id = ? AND email_pending",
        )
        .bind(event.id)
        .execute(pool)
        .await?;
        if result.rows_affected() > 0 {
            taken.push(event);
        }
    }
    Ok(taken)
}

/// Messages due to be added to a ticket that exists.
pub async fn list_due_pushes(pool: &Pool, limit: i64) -> Result<Vec<RequestEvent>, DbError> {
    let events = sqlx::query_as::<_, RequestEvent>(&format!(
        "{SELECT} WHERE e.push_status = 'pending' AND e.next_push_at <= CURRENT_TIMESTAMP \
           AND EXISTS (SELECT 1 FROM tickets t \
                WHERE t.workflow_instance_id = e.workflow_instance_id AND t.dispatch_status = 'sent') \
         ORDER BY e.id LIMIT ?"
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(events)
}

/// Takes a due message for one attempt, for up to `lease_seconds`. `false`
/// if another worker got there first.
pub async fn claim_push(
    pool: &Pool,
    event: &RequestEvent,
    lease_seconds: i64,
) -> Result<bool, DbError> {
    let result = sqlx::query(
        "UPDATE request_events SET push_attempts = push_attempts + 1, \
            next_push_at = DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND) \
         WHERE id = ? AND push_status = 'pending' AND push_attempts = ?",
    )
    .bind(lease_seconds)
    .bind(event.id)
    .bind(event.push_attempts)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// `status` is `sent` or `failed`, or `None` if this ticket's target
/// doesn't take comments after all.
pub async fn finish_push(
    pool: &Pool,
    id: i64,
    status: Option<&str>,
    error: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query("UPDATE request_events SET push_status = ?, push_error = ? WHERE id = ?")
        .bind(status)
        .bind(error)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn retry_push(
    pool: &Pool,
    id: i64,
    delay_seconds: i64,
    error: &str,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE request_events SET push_error = ?, \
            next_push_at = DATE_ADD(CURRENT_TIMESTAMP, INTERVAL ? SECOND) WHERE id = ?",
    )
    .bind(error)
    .bind(delay_seconds)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

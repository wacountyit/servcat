//! Delivers queued tickets (see `servcat_db::repositories::tickets`) to
//! their target systems, off the request path: whoever submits or approves
//! a request never waits on Jira, and a ticketing system that is down only
//! delays tickets.
//!
//! Each attempt runs under a lease, so a crash mid-send just makes the
//! ticket due again. After any attempt that might have got through, the
//! target is searched for the ticket before it is sent again.

use std::time::{Duration, Instant};

use servcat_connectors::{ConnectorError, DispatchResult};
use servcat_db::repositories::{audit, catalog, instances, tickets, users};
use servcat_model::{NewAuditLogEntry, Role, Ticket, User, WorkflowDefinition};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
    orchestrator::{self, Deps},
    state::AppState,
    status_sync, ticket_comments,
};

/// Comfortably longer than the slowest possible attempt (GLPI: a search and
/// then a create, each its own session; under a minute in total).
const LEASE_SECONDS: i64 = 180;
/// With `retry_delay`, about 24 hours of trying.
const MAX_ATTEMPTS: i32 = 100;
const MAX_RETRY_DELAY: i64 = 15 * 60;
/// After an attempt that may have worked, long enough for the new ticket to
/// show up in the target's own search.
const MIN_AMBIGUOUS_DELAY: i64 = 2 * 60;
const CONCURRENCY: i64 = 4;
/// How long a request may sit fully approved without a ticket before it is
/// treated as abandoned mid-request rather than still being processed.
const STALLED_AFTER_SECONDS: i64 = 5 * 60;

pub fn spawn(state: AppState, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        let mut last_recovery: Option<Instant> = None;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.dispatch_wake.notified() => {}
            }
            if last_recovery.is_none_or(|at| at.elapsed() >= Duration::from_secs(300)) {
                last_recovery = Some(Instant::now());
                if let Err(err) = recover(&state, STALLED_AFTER_SECONDS).await {
                    tracing::error!(error = %err, "recovering interrupted requests failed");
                }
            }
            if let Err(err) = run_once(&state).await {
                tracing::error!(error = %err, "ticket dispatch pass failed");
            }
        }
    })
}

/// Attempts every ticket that is due, then tells admins about any that have
/// been given up on and passes on comments to those that got through.
pub async fn run_once(state: &AppState) -> Result<(), ApiError> {
    loop {
        let due = tickets::list_due(&state.pool, CONCURRENCY).await?;
        if due.is_empty() {
            break;
        }
        // One of them may use a connection just set up on another copy.
        state.connectors.reload(&state.pool).await?;
        let mut attempts = JoinSet::new();
        for id in due {
            let state = state.clone();
            attempts.spawn(async move { (id, attempt(&state, id).await) });
        }
        let mut failed = false;
        while let Some(joined) = attempts.join_next().await {
            match joined {
                Ok((_, Ok(()))) => {}
                Ok((id, Err(err))) => {
                    failed = true;
                    tracing::error!(ticket_id = %id, error = %err, "ticket attempt could not be recorded");
                }
                Err(err) => {
                    failed = true;
                    tracing::error!(error = %err, "ticket attempt panicked");
                }
            }
        }
        // Something is wrong on our side (e.g. the database); wait for the
        // next pass instead of spinning on the same tickets.
        if failed {
            break;
        }
    }
    notify_failures(state).await?;
    ticket_comments::run_once(state).await
}

/// Picks up requests left between two steps by a crash, restart, or
/// dropped web request.
pub async fn recover(state: &AppState, stalled_after_seconds: i64) -> Result<(), ApiError> {
    let deps = Deps::from_state(state);
    for instance in instances::list_delivered_but_submitting(&state.pool).await? {
        tracing::warn!(instance_id = %instance.id, "resuming a request whose ticket was already delivered");
        if let Err(err) = orchestrator::resume_after_dispatch(&deps, instance.id).await {
            tracing::error!(instance_id = %instance.id, error = %err, "could not resume request");
        }
    }
    for instance in instances::list_ready_without_ticket(&state.pool, stalled_after_seconds).await?
    {
        tracing::warn!(instance_id = %instance.id, "queueing the ticket for an interrupted request");
        if let Err(err) = orchestrator::resume_ready(&deps, &instance).await {
            tracing::error!(instance_id = %instance.id, error = %err, "could not queue ticket");
        }
    }
    Ok(())
}

async fn attempt(state: &AppState, id: Uuid) -> Result<(), ApiError> {
    let Some(ticket) = tickets::claim(&state.pool, id, LEASE_SECONDS).await? else {
        return Ok(());
    };
    let started = Instant::now();
    let sent = send(state, &ticket).await;
    let result = match &sent {
        Ok(_) => "sent",
        Err(f) if f.retryable && ticket.attempts < MAX_ATTEMPTS => "retry",
        Err(_) => "failed",
    };
    let target = ticket.target_system.map_or("none", |t| t.as_str());
    state
        .metrics
        .ticket_attempt(target, result, started.elapsed());
    match sent {
        Ok(sent) => {
            tickets::mark_sent(
                &state.pool,
                &ticket,
                &sent.external_ticket_id,
                sent.external_ticket_url.as_deref(),
                state
                    .connectors
                    .can_check_status(&ticket)
                    .then_some(status_sync::FIRST_CHECK_SECONDS),
            )
            .await?;
            tracing::info!(ticket_id = %ticket.id, external_id = %sent.external_ticket_id, attempts = ticket.attempts, "ticket delivered");
            record_outcome(
                &state.pool,
                "ticket.sent",
                ticket.id,
                serde_json::json!({
                    "request_id": ticket.workflow_instance_id,
                    "target_system": ticket.target_system,
                    "external_id": sent.external_ticket_id,
                    "attempts": ticket.attempts,
                }),
            )
            .await;
            // The ticket is safely out; if this fails, `recover` retries it.
            let deps = Deps::from_state(state);
            if let Err(err) =
                orchestrator::resume_after_dispatch(&deps, ticket.workflow_instance_id).await
            {
                tracing::error!(instance_id = %ticket.workflow_instance_id, error = %err, "could not move request on after its ticket was delivered");
            }
        }
        Err(failure) => {
            let error: String = failure.message.chars().take(2000).collect();
            tracing::warn!(ticket_id = %ticket.id, attempt = ticket.attempts, retryable = failure.retryable, %error, "ticket attempt failed");
            if failure.retryable && ticket.attempts < MAX_ATTEMPTS {
                let delay = retry_delay(ticket.attempts, failure.maybe_delivered);
                tickets::schedule_retry(
                    &state.pool,
                    ticket.id,
                    delay,
                    &error,
                    failure.maybe_delivered,
                )
                .await?;
            } else {
                tickets::mark_failed(&state.pool, &ticket, &error, failure.maybe_delivered).await?;
                record_outcome(
                    &state.pool,
                    "ticket.failed",
                    ticket.id,
                    serde_json::json!({
                        "request_id": ticket.workflow_instance_id,
                        "target_system": ticket.target_system,
                        "error": error,
                        "attempts": ticket.attempts,
                    }),
                )
                .await;
            }
        }
    }
    Ok(())
}

/// How a ticket ended up. Individual retries aren't audited, only logged.
pub async fn record_outcome(
    pool: &servcat_db::Pool,
    action: &str,
    ticket_id: Uuid,
    metadata: serde_json::Value,
) {
    audit::record_or_log(
        pool,
        &NewAuditLogEntry {
            actor_user_id: None,
            action: action.into(),
            entity_type: "ticket".into(),
            entity_id: Some(ticket_id.to_string()),
            metadata_json: Some(metadata),
        },
    )
    .await;
}

struct Failure {
    message: String,
    retryable: bool,
    maybe_delivered: bool,
}

async fn send(state: &AppState, ticket: &Ticket) -> Result<DispatchResult, Failure> {
    let (Some(_), Some(payload)) = (ticket.target_system, &ticket.rendered_payload_json) else {
        return Err(Failure {
            message: "the ticket has no content to send".into(),
            retryable: false,
            maybe_delivered: false,
        });
    };
    let connector = state
        .connectors
        .for_ticket(ticket)
        .map_err(|message| Failure {
            message,
            retryable: false,
            maybe_delivered: ticket.maybe_delivered,
        })?;
    let reference = ticket.reference();

    if ticket.maybe_delivered {
        match connector.find_existing(&reference).await {
            Ok(Some(existing)) => return Ok(existing),
            Ok(None) => {}
            // Never send blind: an unanswered check leaves the question open.
            Err(err) => {
                return Err(Failure {
                    message: format!(
                        "couldn't check whether an earlier attempt already created this ticket: {err}"
                    ),
                    retryable: err.is_retryable(),
                    maybe_delivered: true,
                });
            }
        }
    }
    connector
        .dispatch(payload, &reference)
        .await
        .map_err(|err: ConnectorError| Failure {
            message: err.to_string(),
            retryable: err.is_retryable(),
            maybe_delivered: err.maybe_delivered(),
        })
}

/// 30 seconds, doubling up to 15 minutes.
pub fn retry_delay(attempt: i32, maybe_delivered: bool) -> i64 {
    let delay = (30_i64 << (attempt - 1).clamp(0, 10)).min(MAX_RETRY_DELAY);
    if maybe_delivered {
        delay.max(MIN_AMBIGUOUS_DELAY)
    } else {
        delay
    }
}

/// One email per admin per pass, however many tickets failed in it.
async fn notify_failures(state: &AppState) -> Result<(), ApiError> {
    let failures = tickets::list_unnotified_failures(&state.pool).await?;
    if failures.is_empty() {
        return Ok(());
    }
    let mut lines = Vec::new();
    for ticket in &failures {
        // Marked first: a mail server that hangs must not cause repeats.
        if !tickets::mark_failure_notified(&state.pool, ticket.id).await? {
            continue;
        }
        lines.push(format!(
            "{}: {}",
            describe_request(state, ticket).await?,
            ticket.last_error.as_deref().unwrap_or("unknown error")
        ));
    }
    let admins: Vec<User> = users::list(&state.pool, true)
        .await?
        .into_iter()
        .filter(|u| u.roles.has(Role::Admin))
        .collect();
    if lines.is_empty() {
        return Ok(());
    }
    for admin in &admins {
        state
            .notifier
            .notify_dispatch_failed(&servcat_approvals::DispatchFailureNotification {
                admin,
                failures: &lines,
            })
            .await;
    }
    Ok(())
}

/// "New Laptop for Rae Requester".
pub async fn describe_request(state: &AppState, ticket: &Ticket) -> Result<String, ApiError> {
    let Some(instance) = instances::get_by_id(&state.pool, ticket.workflow_instance_id).await?
    else {
        return Ok("(deleted request)".into());
    };
    let item = catalog::get_by_id(&state.pool, instance.catalog_item_id)
        .await?
        .map(|i| i.name)
        .unwrap_or_else(|| "(removed service)".into());
    let requester = users::get_by_id(&state.pool, instance.requester_user_id)
        .await?
        .map(|u| u.display_name)
        .unwrap_or_else(|| "(removed user)".into());
    Ok(format!("{item} for {requester}"))
}

/// Puts a failed ticket back in the queue, rendered afresh from
/// `definition` -- which may carry a corrected target or mapping. Refuses,
/// leaving it failed, if it still can't be prepared. `skip_check` is an
/// admin's word that no earlier attempt got through.
pub async fn resend(
    state: &AppState,
    actor: &User,
    ticket: &Ticket,
    definition: &WorkflowDefinition,
    skip_check: bool,
) -> Result<(), ApiError> {
    let deps = Deps::from_state(state);
    let prepared = orchestrator::prepare_ticket(&deps, definition, ticket.workflow_instance_id)
        .await?
        .map_err(ApiError::BadRequest)?;
    let maybe_delivered = ticket.maybe_delivered
        && !skip_check
        && ticket.target_system == Some(prepared.target)
        && ticket.connector_id == prepared.connector_id;
    let requeued = tickets::requeue(
        &state.pool,
        ticket,
        prepared.target,
        prepared.connector_id,
        &prepared.payload,
        maybe_delivered,
    )
    .await?;
    if !requeued {
        return Err(ApiError::Conflict(
            "this ticket is no longer failed; someone else may have re-sent it".into(),
        ));
    }
    audit_trail::record(
        &state.pool,
        Some(actor.id),
        "ticket.resend",
        Entity::new("ticket", ticket.id, &describe_request(state, ticket).await?),
        serde_json::json!({
            "request_id": ticket.workflow_instance_id,
            "target_system": prepared.target,
            "previous_error": ticket.last_error,
            "skipped_duplicate_check": skip_check && ticket.maybe_delivered,
        }),
    )
    .await?;
    state.dispatch_wake.notify_one();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_and_span_about_a_day() {
        assert_eq!(retry_delay(1, false), 30);
        assert_eq!(retry_delay(2, false), 60);
        assert_eq!(retry_delay(6, false), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(MAX_ATTEMPTS, false), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(1, true), MIN_AMBIGUOUS_DELAY);
        let total: i64 = (1..MAX_ATTEMPTS).map(|n| retry_delay(n, false)).sum();
        assert!((23 * 3600..25 * 3600).contains(&total), "{total}");
    }
}

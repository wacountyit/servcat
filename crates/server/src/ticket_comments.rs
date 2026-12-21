//! Adds what people write on a request to its ticket, so IT sees it where
//! they work, and tells IT when a request is withdrawn.

use servcat_connectors::ConnectorError;
use servcat_db::repositories::{request_events, tickets, users};
use servcat_model::{RequestEvent, RequestEventKind, Role};

use crate::{dispatch, error::ApiError, state::AppState};

const LEASE_SECONDS: i64 = 120;
const BATCH: i64 = 50;
/// With the delays below, about a day.
const MAX_ATTEMPTS: i32 = 100;
/// There's no looking a comment up first, so one that may have got through
/// is only repeated this often.
const MAX_AMBIGUOUS_ATTEMPTS: i32 = 3;

pub async fn run_once(state: &AppState) -> Result<(), ApiError> {
    for event in request_events::list_due_pushes(&state.pool, BATCH).await? {
        if !request_events::claim_push(&state.pool, &event, LEASE_SECONDS).await? {
            continue;
        }
        let attempts = event.push_attempts + 1;
        match push(state, &event).await? {
            Pushed::Sent => {
                request_events::finish_push(&state.pool, event.id, Some("sent"), None).await?;
            }
            Pushed::NotPossible => {
                request_events::finish_push(&state.pool, event.id, None, None).await?;
            }
            Pushed::Failed(err) => {
                let limit = if err.maybe_delivered() {
                    MAX_AMBIGUOUS_ATTEMPTS
                } else {
                    MAX_ATTEMPTS
                };
                let error: String = err.to_string().chars().take(2000).collect();
                tracing::warn!(event_id = event.id, attempts, %error, "could not add a comment to a ticket");
                if err.is_retryable() && attempts < limit {
                    let delay = dispatch::retry_delay(attempts, false);
                    request_events::retry_push(&state.pool, event.id, delay, &error).await?;
                } else {
                    request_events::finish_push(
                        &state.pool,
                        event.id,
                        Some("failed"),
                        Some(&error),
                    )
                    .await?;
                    if event.kind == RequestEventKind::Cancelled {
                        warn_admins(state, &event, &error).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

enum Pushed {
    Sent,
    /// This target doesn't take comments.
    NotPossible,
    Failed(ConnectorError),
}

async fn push(state: &AppState, event: &RequestEvent) -> Result<Pushed, ApiError> {
    let Some(ticket) = tickets::get_by_instance_id(&state.pool, event.workflow_instance_id).await?
    else {
        return Ok(Pushed::NotPossible);
    };
    let connector = ticket.target_system.and_then(|t| state.connectors.get(t));
    let (Some(connector), Some(ticket_id)) = (connector, &ticket.external_ticket_id) else {
        return Ok(Pushed::NotPossible);
    };
    if !connector.accepts_comments() {
        return Ok(Pushed::NotPossible);
    }
    let who = match event.actor_user_id {
        Some(id) => users::get_by_id(&state.pool, id).await?,
        None => None,
    }
    .map_or_else(|| "Someone".into(), |u| u.display_name);
    let body = event.body.as_deref().unwrap_or("");
    let text = match event.kind {
        RequestEventKind::Cancelled if body.is_empty() => {
            format!("{who} withdrew this request in ServCat. It's no longer needed.")
        }
        RequestEventKind::Cancelled => {
            format!(
                "{who} withdrew this request in ServCat. It's no longer needed.\nReason: {body}"
            )
        }
        _ => format!("{who} wrote in ServCat:\n{body}"),
    };
    Ok(match connector.add_comment(ticket_id, &text).await {
        Ok(()) => Pushed::Sent,
        Err(err) => Pushed::Failed(err),
    })
}

/// IT would otherwise go on working on something nobody wants.
async fn warn_admins(state: &AppState, event: &RequestEvent, error: &str) -> Result<(), ApiError> {
    let Some(ticket) = tickets::get_by_instance_id(&state.pool, event.workflow_instance_id).await?
    else {
        return Ok(());
    };
    let request = dispatch::describe_request(state, &ticket).await?;
    let ticket_id = ticket.external_ticket_id.as_deref().unwrap_or("(unknown)");
    for admin in users::list(&state.pool, true)
        .await?
        .iter()
        .filter(|u| u.is_active && u.roles.has(Role::Admin))
    {
        state
            .notifier
            .notify_request_update(&servcat_approvals::RequestUpdateNotification {
                recipient: admin,
                subject: format!("ServCat: tell IT that {ticket_id} was withdrawn"),
                body: format!(
                    "This request was withdrawn, but ServCat couldn't say so on its ticket. \
                     Please close {ticket_id} by hand.\n\n{request}\nError: {error}\n"
                ),
                path: format!("/requests/{}", event.workflow_instance_id),
            })
            .await;
    }
    Ok(())
}

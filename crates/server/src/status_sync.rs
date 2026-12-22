//! Keeps requests in step with their tickets. ServCat asks each ticketing
//! system how its tickets are getting on, often for ones that moved
//! recently and less often as they age. A webhook from Jira or Freshservice
//! only makes that check happen now (see `routes::hooks`), so it doesn't
//! matter if one is lost, late or repeated.

use std::{collections::HashMap, time::Duration};

use chrono::Utc;
use servcat_db::repositories::tickets;
use servcat_model::{TargetSystem, Ticket, TicketProgress};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::{error::ApiError, state::AppState};

/// How soon after it's created a ticket is first checked.
pub const FIRST_CHECK_SECONDS: i64 = 60;
/// Longer than any one check can take (see the connectors' own limits).
const LEASE_SECONDS: i64 = 120;
const BATCH: i64 = 200;
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;

pub fn spawn(state: AppState, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            if let Err(err) = run_once(&state).await {
                tracing::error!(error = %err, "ticket status pass failed");
            }
        }
    })
}

/// Checks every ticket that's due, one at a time per connection.
pub async fn run_once(state: &AppState) -> Result<(), ApiError> {
    let mut by_target: HashMap<(TargetSystem, Option<Uuid>), Vec<Ticket>> = HashMap::new();
    for ticket in tickets::list_due_status_checks(&state.pool, BATCH).await? {
        if let Some(target) = ticket.target_system {
            let connection = (target, ticket.connector_id);
            by_target.entry(connection).or_default().push(ticket);
        }
    }
    let mut targets = JoinSet::new();
    for due in by_target.into_values() {
        let state = state.clone();
        targets.spawn(async move {
            for ticket in due {
                match check(&state, &ticket).await {
                    Ok(true) => {}
                    // Down, most likely; the rest stay due for the next pass.
                    Ok(false) => break,
                    Err(err) => {
                        tracing::error!(ticket_id = %ticket.id, error = %err, "ticket status could not be recorded");
                        break;
                    }
                }
            }
        });
    }
    while let Some(joined) = targets.join_next().await {
        if let Err(err) = joined {
            tracing::error!(error = %err, "ticket status check panicked");
        }
    }
    Ok(())
}

/// `false` if the ticketing system didn't answer.
async fn check(state: &AppState, ticket: &Ticket) -> Result<bool, ApiError> {
    let connector = state.connectors.for_ticket(ticket);
    let (Ok(connector), Some(external_id)) = (&connector, &ticket.external_ticket_id) else {
        // Its connection settings were removed; look again tomorrow.
        if let Some(lease) =
            tickets::claim_status_check(&state.pool, ticket.id, LEASE_SECONDS).await?
        {
            let error = connector.err().unwrap_or_default();
            tickets::finish_status_check(&state.pool, ticket.id, lease, Some(DAY), Some(&error))
                .await?;
        }
        return Ok(true);
    };
    let Some(lease) = tickets::claim_status_check(&state.pool, ticket.id, LEASE_SECONDS).await?
    else {
        return Ok(true);
    };

    let poll = state.config.ticket_status_poll_seconds;
    let failed = |error: String, longest: i64| {
        let delay = (poll << ticket.status_failures.clamp(0, 10)).min(longest);
        tracing::warn!(ticket_id = %ticket.id, external_id = %external_id, %error, "could not read ticket status");
        (Some(delay), Some(error))
    };
    let mut answered = true;
    let (next, error) = match connector.fetch_status(external_id).await {
        Ok(Some(found)) => {
            tickets::apply_state(&state.pool, ticket.id, &found, false).await?;
            let changed = ticket.progress != Some(found.progress);
            let last_change = found
                .updated_at
                .or(ticket.external_updated_at.filter(|_| !changed))
                .unwrap_or_else(Utc::now);
            let age = (Utc::now() - last_change).num_seconds().max(0);
            (next_check(found.progress, age, poll), None)
        }
        Ok(None) => failed(
            "The ticket isn't in the ticketing system any more, or ServCat isn't allowed to see it."
                .into(),
            DAY,
        ),
        Err(err) => {
            answered = !err.is_retryable();
            let error: String = err.to_string().chars().take(2000).collect();
            failed(error, HOUR)
        }
    };
    tickets::finish_status_check(&state.pool, ticket.id, lease, next, error.as_deref()).await?;
    Ok(answered)
}

/// How long to wait before looking at a ticket that last changed
/// `age_seconds` ago. A finished one is watched for a while in case it's
/// reopened; `None` once that's unlikely (a webhook can still revive it).
fn next_check(progress: TicketProgress, age_seconds: i64, poll: i64) -> Option<i64> {
    match progress {
        TicketProgress::Closed => (age_seconds < 7 * DAY).then_some(DAY),
        TicketProgress::Resolved => (age_seconds < 30 * DAY).then_some(6 * HOUR),
        _ => Some((age_seconds / 20).clamp(poll, poll.max(HOUR))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_tickets_are_checked_less_often() {
        let open = |age| next_check(TicketProgress::InProgressIt, age, 300);
        assert_eq!(open(0), Some(300));
        assert_eq!(open(4 * HOUR), Some(720));
        assert_eq!(open(90 * DAY), Some(HOUR));
        assert_eq!(next_check(TicketProgress::Submitted, 0, 7200), Some(7200));
        assert_eq!(
            next_check(TicketProgress::Resolved, DAY, 300),
            Some(6 * HOUR)
        );
        assert_eq!(next_check(TicketProgress::Resolved, 31 * DAY, 300), None);
        assert_eq!(next_check(TicketProgress::Closed, 8 * DAY, 300), None);
    }
}

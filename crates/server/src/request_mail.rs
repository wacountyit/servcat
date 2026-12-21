//! Emails about what happens to a request, sent in the background from its
//! timeline so nobody waits on the mail server.

use std::{collections::HashSet, time::Duration};

use servcat_approvals::RequestUpdateNotification;
use servcat_db::repositories::{
    approvals, instances, notification_prefs, request_events, tickets, users,
};
use servcat_model::{
    ApprovalStatus, NotificationKind, RequestEvent, RequestEventKind, User, WorkflowInstance,
};
use uuid::Uuid;

use crate::{error::ApiError, request_ops, state::AppState};

const BATCH: i64 = 50;

pub fn spawn(state: AppState, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            if let Err(err) = run_once(&state).await {
                tracing::error!(error = %err, "request email pass failed");
            }
        }
    })
}

pub async fn run_once(state: &AppState) -> Result<(), ApiError> {
    for event in request_events::take_emails(&state.pool, BATCH).await? {
        if let Err(err) = send(state, &event).await {
            tracing::error!(event_id = event.id, error = %err, "could not send request email");
        }
    }
    Ok(())
}

/// The setting that turns this email off, if there is one.
fn preference(kind: RequestEventKind) -> Option<NotificationKind> {
    use RequestEventKind as E;
    match kind {
        E::Submitted => Some(NotificationKind::Submitted),
        E::Approved => Some(NotificationKind::Approved),
        E::TicketCreated => Some(NotificationKind::TicketCreated),
        E::Resolved | E::Closed => Some(NotificationKind::Resolved),
        E::Comment => Some(NotificationKind::Comment),
        _ => None,
    }
}

async fn recipients(
    state: &AppState,
    event: &RequestEvent,
    instance: &WorkflowInstance,
) -> Result<Vec<User>, ApiError> {
    use RequestEventKind as E;
    let mut ids: Vec<Uuid> = Vec::new();
    if event.kind != E::InfoProvided {
        ids.push(instance.requester_user_id);
    }
    if event.kind.is_message() && event.kind != E::InfoRequested {
        // Whoever has been asking, or for a comment, talking at all.
        ids.extend(
            request_events::list_for_instance(&state.pool, instance.id)
                .await?
                .iter()
                .filter(|e| match event.kind {
                    E::InfoProvided => e.kind == E::InfoRequested,
                    _ => e.kind.is_message(),
                })
                .filter_map(|e| e.actor_user_id),
        );
    }
    if event.kind == E::Comment {
        ids.extend(
            approvals::list_for_instance(&state.pool, instance.id)
                .await?
                .iter()
                .filter(|a| a.status == ApprovalStatus::Pending)
                .map(|a| a.approver_user_id),
        );
    }

    let mut seen = HashSet::new();
    let mut people = Vec::new();
    for id in ids {
        // Nobody needs telling what they just did, except as a receipt.
        if (event.actor_user_id == Some(id) && event.kind != E::Submitted) || !seen.insert(id) {
            continue;
        }
        let Some(user) = users::get_by_id(&state.pool, id).await? else {
            continue;
        };
        if !user.is_active || !request_ops::can_view(&state.pool, &user, instance).await? {
            continue;
        }
        if let Some(kind) = preference(event.kind)
            && notification_prefs::opted_out(&state.pool, id)
                .await?
                .contains(&kind)
        {
            continue;
        }
        people.push(user);
    }
    Ok(people)
}

async fn send(state: &AppState, event: &RequestEvent) -> Result<(), ApiError> {
    let Some(instance) = instances::get_by_id(&state.pool, event.workflow_instance_id).await?
    else {
        return Ok(());
    };
    let people = recipients(state, event, &instance).await?;
    if people.is_empty() {
        return Ok(());
    }
    let item = servcat_approvals::item_name(&state.pool, instance.id).await?;
    let who = match event.actor_user_id {
        Some(id) => users::get_by_id(&state.pool, id).await?,
        None => None,
    }
    .map_or_else(|| "Someone".into(), |u| u.display_name);
    let ticket = tickets::get_by_instance_id(&state.pool, instance.id).await?;
    let ticket_line = ticket
        .as_ref()
        .and_then(|t| {
            let id = t.external_ticket_id.as_ref()?;
            Some(match &t.external_ticket_url {
                Some(url) => format!("Ticket {id}: {url}\n"),
                None => format!("Ticket {id}\n"),
            })
        })
        .unwrap_or_default();
    let written = event.body.as_deref().unwrap_or("");

    use RequestEventKind as E;
    let (subject, body) = match event.kind {
        E::Submitted => (
            format!("Request received: {item}"),
            format!(
                "We have your request for \"{item}\". You'll hear from us as it moves along.\n"
            ),
        ),
        E::Approved => (
            format!("Request approved: {item}"),
            format!("Your request for \"{item}\" has been approved.\n"),
        ),
        E::TicketCreated => (
            format!("With IT: {item}"),
            format!("Your request for \"{item}\" is now with IT.\n\n{ticket_line}"),
        ),
        E::Resolved => (
            format!("Resolved: {item}"),
            format!("IT has resolved your request for \"{item}\".\n\n{ticket_line}"),
        ),
        E::Closed => (
            format!("Closed: {item}"),
            format!("IT has closed your request for \"{item}\".\n\n{ticket_line}"),
        ),
        E::Cancelled => (
            format!("Request withdrawn: {item}"),
            if written.is_empty() {
                format!("{who} withdrew your request for \"{item}\".\n")
            } else {
                format!("{who} withdrew your request for \"{item}\".\n\nReason: {written}\n")
            },
        ),
        E::InfoRequested => (
            format!("Question about your request: {item}"),
            format!(
                "{who} needs to know more before deciding on your request for \"{item}\":\n\n\
                 {written}\n\nIt's on hold until you answer.\n"
            ),
        ),
        E::InfoProvided => (
            format!("Question answered: {item}"),
            format!("{who} answered about their request for \"{item}\":\n\n{written}\n"),
        ),
        E::Comment => (
            format!("New comment: {item}"),
            format!("{who} commented on the request for \"{item}\":\n\n{written}\n"),
        ),
        E::StepApproved | E::Rejected | E::TicketFailed | E::ItStatus | E::Reopened => {
            return Ok(());
        }
    };
    let path = match event.kind {
        E::InfoProvided => "/approvals".to_string(),
        _ => format!("/requests/{}", instance.id),
    };
    for recipient in &people {
        state
            .notifier
            .notify_request_update(&RequestUpdateNotification {
                recipient,
                subject: subject.clone(),
                body: body.clone(),
                path: path.clone(),
            })
            .await;
    }
    Ok(())
}

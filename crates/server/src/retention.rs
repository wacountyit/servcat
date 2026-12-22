//! Clearing old requests down to a stub, by rules an admin sets. Off until
//! then. The answers, files, comments and ticket text go; what was asked
//! for, by whom, when, how it ended and the ticket number stay.

use std::{io::ErrorKind, path::Path, time::Duration};

use serde::Serialize;
use serde_json::json;
use servcat_db::{
    lock,
    repositories::{instances, retention},
};
use servcat_model::{HeldRequest, RetentionClass, RetentionRules, User, WorkflowInstance};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
    intake_files::INTAKE_SUBDIR,
    state::AppState,
};

const BATCH: i64 = 200;
const MAX_MONTHS: i32 = 1200;
const MAX_REASON_CHARS: usize = 500;

const ENTITY: Entity<'static> = Entity {
    kind: "retention",
    id: None,
    name: "Retention rules",
};

/// How many requests a set of rules would clear right away.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Due {
    pub request: i64,
    pub troubleshooting: i64,
    pub urgent: i64,
    pub unsubmitted: i64,
    pub total: i64,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub rules: RetentionRules,
    /// What the next hourly pass will clear.
    pub due: Due,
    pub held: Vec<HeldRequest>,
}

pub enum Saved {
    Done,
    /// Nothing was changed: these would be cleared, so ask first.
    NeedsConfirming(Due),
}

async fn due(state: &AppState, rules: &RetentionRules) -> Result<Due, ApiError> {
    let mut counts = [0; RetentionClass::ALL.len()];
    for (count, class) in counts.iter_mut().zip(RetentionClass::ALL) {
        if let Some(months) = rules.get(class) {
            *count = retention::count_due(&state.pool, class, months).await?;
        }
    }
    let [request, troubleshooting, urgent, unsubmitted] = counts;
    Ok(Due {
        request,
        troubleshooting,
        urgent,
        unsubmitted,
        total: counts.iter().sum(),
    })
}

pub async fn overview(state: &AppState) -> Result<Overview, ApiError> {
    let rules = retention::rules(&state.pool).await?;
    Ok(Overview {
        due: due(state, &rules).await?,
        rules,
        held: retention::list_held(&state.pool).await?,
    })
}

pub async fn save(
    state: &AppState,
    actor: &User,
    rules: &RetentionRules,
    confirmed: bool,
) -> Result<Saved, ApiError> {
    for class in RetentionClass::ALL {
        if rules
            .get(class)
            .is_some_and(|months| !(1..=MAX_MONTHS).contains(&months))
        {
            return Err(ApiError::BadRequest(format!(
                "keep requests for between 1 and {MAX_MONTHS} months, or leave it blank to keep \
                 them forever"
            )));
        }
    }
    let before = retention::rules(&state.pool).await?;
    if *rules != before && !confirmed {
        let due = due(state, rules).await?;
        if due.total > 0 {
            return Ok(Saved::NeedsConfirming(due));
        }
    }
    retention::set_rules(&state.pool, rules).await?;
    audit_trail::record_change(
        &state.pool,
        actor.id,
        "retention.update",
        ENTITY,
        &before,
        rules,
    )
    .await?;
    Ok(Saved::Done)
}

/// Keeps a request whatever the rules say, or with no reason stops doing so.
pub async fn set_hold(
    state: &AppState,
    actor: &User,
    id: Uuid,
    reason: Option<&str>,
) -> Result<WorkflowInstance, ApiError> {
    let instance = instances::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;
    let reason = reason.map(str::trim);
    if let Some(reason) = reason
        && !(1..=MAX_REASON_CHARS).contains(&reason.chars().count())
    {
        return Err(ApiError::BadRequest(format!(
            "say why it has to be kept, in up to {MAX_REASON_CHARS} characters"
        )));
    }
    if instance.hold_reason.as_deref() == reason {
        return Ok(instance);
    }
    if !retention::set_hold(&state.pool, id, reason).await? {
        return Err(ApiError::Conflict(
            "this request has already been cleared under the retention rules".into(),
        ));
    }
    let (action, metadata) = match reason {
        Some(reason) => ("request.hold", json!({ "reason": reason })),
        None => (
            "request.release_hold",
            json!({ "was": instance.hold_reason }),
        ),
    };
    let name = servcat_approvals::item_name(&state.pool, id).await?;
    audit_trail::record(
        &state.pool,
        Some(actor.id),
        action,
        Entity::new("workflow_instance", id, &name),
        metadata,
    )
    .await?;
    instances::get_by_id(&state.pool, id)
        .await?
        .ok_or(ApiError::Internal)
}

pub fn spawn(state: AppState, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        loop {
            ticker.tick().await;
            if let Err(err) = run_once(&state).await {
                tracing::error!(error = %err, "clearing old requests failed");
            }
        }
    })
}

/// Clears everything that's due; returns how many requests that was. Does
/// nothing if another copy of the server is at it.
pub async fn run_once(state: &AppState) -> Result<usize, ApiError> {
    let ran = lock::with(&state.pool, "retention", 0, clear(state)).await?;
    ran.unwrap_or(Ok(0))
}

async fn clear(state: &AppState) -> Result<usize, ApiError> {
    let mut cleared = 0;
    for class in RetentionClass::ALL {
        let mut after = Uuid::nil();
        loop {
            // Read again each time, so turning a rule off stops this.
            let Some(months) = retention::rules(&state.pool).await?.get(class) else {
                break;
            };
            let due = retention::list_due(&state.pool, class, months, after, BATCH).await?;
            let Some(last) = due.last() else { break };
            after = *last;
            for id in due {
                match clear_one(state, id, class, months).await {
                    Ok(true) => cleared += 1,
                    Ok(false) => {}
                    // It stays due for the next pass.
                    Err(err) => {
                        tracing::error!(instance_id = %id, error = %err, "could not clear an old request");
                    }
                }
            }
        }
    }
    if cleared > 0 {
        tracing::info!(cleared, "cleared old requests under the retention rules");
    }
    Ok(cleared)
}

async fn clear_one(
    state: &AppState,
    id: Uuid,
    class: RetentionClass,
    months: i32,
) -> Result<bool, ApiError> {
    let Some(purge) = retention::begin(&state.pool, id, class, months).await? else {
        return Ok(false);
    };
    let files = purge.files;
    // Files first: if that fails nothing says they're gone, and it's tried
    // again. The other way round they'd be left behind for good.
    delete_files(&state.uploads_dir, id).await?;
    purge.finish().await?;
    let name = servcat_approvals::item_name(&state.pool, id).await?;
    audit_trail::record(
        &state.pool,
        None,
        "request.purge",
        Entity::new("workflow_instance", id, &name),
        json!({ "rule": class.as_str(), "keep_months": months, "files_deleted": files }),
    )
    .await?;
    Ok(true)
}

async fn delete_files(uploads_dir: &Path, id: Uuid) -> Result<(), ApiError> {
    let dir = uploads_dir.join(INTAKE_SUBDIR).join(id.to_string());
    match tokio::fs::remove_dir_all(&dir).await {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            tracing::error!(dir = %dir.display(), error = %err, "could not delete a request's files");
            Err(ApiError::Internal)
        }
        _ => Ok(()),
    }
}

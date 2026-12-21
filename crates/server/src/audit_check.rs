//! Checks the audit log for changes made behind ServCat's back (see
//! `servcat_db::repositories::audit_chain`): daily, and when an admin asks.

use std::time::Duration;

use serde_json::json;
use servcat_db::{
    Pool,
    repositories::audit_chain::{self, Checkpoint, Report},
};

use crate::{
    audit_trail::{self, Entity},
    config::AppConfig,
    error::ApiError,
    state::AppState,
};

#[derive(Debug, Default)]
pub struct AuditWatch {
    /// The latest entry at the last clean check, so that the next one
    /// notices if the end of the log has been cut off since.
    last_good: Option<Checkpoint>,
    pub problem_found: bool,
}

/// Run at startup, before anything is recorded.
pub async fn start(pool: &Pool, config: &AppConfig) -> Result<(), ApiError> {
    audit_chain::set_key(&config.audit_log_key);
    if let Some(existing) = audit_chain::start(pool).await? {
        // Expected once. Seeing it again means the protection was removed
        // and put back, so it goes in both logs.
        tracing::warn!(existing, "audit log tamper protection started");
        audit_trail::record(
            pool,
            None,
            "audit_log.protect",
            Entity {
                kind: "audit_log",
                id: None,
                name: "Audit log",
            },
            json!({ "existing_entries": existing }),
        )
        .await?;
    }
    Ok(())
}

pub async fn run(state: &AppState) -> Result<Report, ApiError> {
    let earlier = state.audit_watch.lock().unwrap().last_good.clone();
    let report = audit_chain::verify(&state.pool, earlier.as_ref()).await?;
    let clean = report.problem_count == 0;
    {
        let mut watch = state.audit_watch.lock().unwrap();
        watch.problem_found = !clean;
        if clean {
            watch.last_good = report.latest.clone();
        }
    }
    // The server log is outside the database, so these lines are also the
    // checkpoints to compare with if the whole log is ever in doubt.
    let (entry, fingerprint) = match &report.latest {
        Some(latest) => (latest.seq, latest.hash.as_str()),
        None => (0, ""),
    };
    if clean {
        tracing::info!(
            entry,
            fingerprint,
            checked = report.checked,
            oldest_removed = report.oldest_removed,
            "audit log checked: no sign of tampering"
        );
    } else {
        tracing::error!(
            entry,
            fingerprint,
            problems = report.problem_count,
            first = ?report.problems.first(),
            "audit log has been changed outside ServCat"
        );
    }
    Ok(report)
}

pub fn spawn(state: AppState, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        loop {
            ticker.tick().await;
            if let Err(err) = run(&state).await {
                tracing::error!(error = %err, "checking the audit log failed");
            }
        }
    })
}

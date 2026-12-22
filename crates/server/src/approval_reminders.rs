//! Reminds approvers about chain approvals that have been waiting longer
//! than `OrgSettings::approval_reminder_days`, once per step. With
//! `escalate_to_delegate`, a waiting department-head step is also offered
//! to that department's delegate (who can then decide it even though
//! delegation isn't switched on -- see `approvals_repo::DECIDER_FILTER`).

use std::time::Duration;

use servcat_db::repositories::{
    approval_chains, approvals as approvals_repo, departments, instances, org_settings, users,
};
use servcat_model::{ApprovalStatus, ApprovalStepType, InstanceStatus};

use crate::{error::ApiError, orchestrator::Deps, state::AppState};

pub fn spawn(state: AppState, interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            let deps = Deps::from_state(&state);
            if let Err(err) = run_once(&deps).await {
                tracing::error!(error = %err, "approval reminder pass failed");
            }
        }
    })
}

/// One pass; returns how many steps were reminded. Does nothing if another
/// copy of the server is at it.
pub async fn run_once(deps: &Deps<'_>) -> Result<usize, ApiError> {
    let ran = servcat_db::lock::with(deps.pool, "approval-reminders", 0, remind(deps)).await?;
    ran.unwrap_or(Ok(0))
}

async fn remind(deps: &Deps<'_>) -> Result<usize, ApiError> {
    let settings = org_settings::get(deps.pool).await?;
    let cutoff =
        chrono::Utc::now() - chrono::Duration::days(settings.approval_reminder_days.max(1) as i64);
    let mut reminded = 0;

    for step in approval_chains::due_for_reminder(deps.pool, cutoff).await? {
        let Some(instance) = instances::get_by_id(deps.pool, step.workflow_instance_id).await?
        else {
            continue;
        };
        if instance.status != InstanceStatus::AwaitingApproval {
            approval_chains::mark_reminded(deps.pool, step.id, false).await?;
            continue;
        }
        let Some(requester) = users::get_by_id(deps.pool, instance.requester_user_id).await? else {
            continue;
        };
        let pending: Vec<_> = approvals_repo::list_for_instance(deps.pool, instance.id)
            .await?
            .into_iter()
            .filter(|a| a.chain_step_id == Some(step.id) && a.status == ApprovalStatus::Pending)
            .collect();
        for approval in &pending {
            servcat_approvals::notify(deps.pool, deps.notifier, approval, &requester, true).await?;
        }

        let mut escalated = false;
        if settings.escalate_to_delegate
            && step.step_type == ApprovalStepType::DepartmentHead
            && let Some(department_id) = step.department_id
            && let Some(department) = departments::get_by_id(deps.pool, department_id).await?
            && let Some(delegate_id) = department.delegate_user_id
            && delegate_id != requester.id
            && users::get_by_id(deps.pool, delegate_id)
                .await?
                .is_some_and(|u| u.is_active)
            && let Some(head_approval) = pending
                .iter()
                .find(|a| Some(a.approver_user_id) == department.head_user_id)
        {
            servcat_approvals::notify_user(
                deps.pool,
                deps.notifier,
                head_approval,
                delegate_id,
                &requester,
                true,
            )
            .await?;
            escalated = true;
        }
        approval_chains::mark_reminded(deps.pool, step.id, escalated).await?;
        reminded += 1;
    }
    Ok(reminded)
}

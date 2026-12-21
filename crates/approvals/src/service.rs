use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use servcat_db::{
    Pool,
    repositories::{
        approvals as approvals_repo, audit, catalog, instances as instances_repo, org_settings,
        users,
    },
};
use servcat_model::{
    ApprovalDecision, ApprovalStatus, ApproverResolution, NewAuditLogEntry, PendingApproval, User,
};
use uuid::Uuid;

use crate::{
    ApprovalNotifier, ApprovalsError,
    notifier::NewApprovalNotification,
    resolution::{ApproverTarget, ResolvedApprovers, resolve},
};

/// Resolves a legacy `WaitForApproval` step's `resolution` against
/// `requester` (falling back to the fallback approver group if needed),
/// creates one `PendingApproval` row per eligible approver, and fires a
/// (best-effort) notification to each. Does not touch the owning
/// `WorkflowInstance` row -- the caller (the server's workflow
/// orchestrator) is responsible for setting its status to
/// `awaiting_approval`, since it also owns `current_step_id`.
pub async fn create_for_instance(
    pool: &Pool,
    notifier: &dyn ApprovalNotifier,
    workflow_instance_id: Uuid,
    step_id: &str,
    requester: &User,
    resolution: &ApproverResolution,
    timeout_seconds: Option<i64>,
) -> Result<Vec<PendingApproval>, ApprovalsError> {
    let settings = org_settings::get(pool).await?;
    let resolved = resolve(
        pool,
        &settings,
        requester,
        &ApproverTarget::from(resolution),
    )
    .await?;
    let expires_at = timeout_seconds.map(|secs| Utc::now() + ChronoDuration::seconds(secs));
    create_approvals(
        pool,
        notifier,
        workflow_instance_id,
        step_id,
        None,
        requester,
        &resolved,
        expires_at,
    )
    .await
}

/// One pending approval per resolved approver, each notified.
#[allow(clippy::too_many_arguments)]
pub async fn create_approvals(
    pool: &Pool,
    notifier: &dyn ApprovalNotifier,
    workflow_instance_id: Uuid,
    step_id: &str,
    chain_step_id: Option<Uuid>,
    requester: &User,
    resolved: &ResolvedApprovers,
    expires_at: Option<chrono::DateTime<Utc>>,
) -> Result<Vec<PendingApproval>, ApprovalsError> {
    let mut created = Vec::new();
    for approver_id in &resolved.approver_ids {
        if *approver_id == requester.id {
            continue;
        }
        let approval = approvals_repo::create(
            pool,
            workflow_instance_id,
            step_id,
            chain_step_id,
            *approver_id,
            expires_at,
        )
        .await?;
        notify(pool, notifier, &approval, requester, false).await?;
        created.push(approval);
    }
    Ok(created)
}

/// Sends the "approval needed" email for `approval` (or, with `reminder`,
/// the "still waiting" one) to its approver.
pub async fn notify(
    pool: &Pool,
    notifier: &dyn ApprovalNotifier,
    approval: &PendingApproval,
    requester: &User,
    reminder: bool,
) -> Result<(), ApprovalsError> {
    notify_user(
        pool,
        notifier,
        approval,
        approval.approver_user_id,
        requester,
        reminder,
    )
    .await
}

/// Like `notify`, to someone other than the approval's own approver (a
/// delegate the step was escalated to).
pub async fn notify_user(
    pool: &Pool,
    notifier: &dyn ApprovalNotifier,
    approval: &PendingApproval,
    recipient_id: Uuid,
    requester: &User,
    reminder: bool,
) -> Result<(), ApprovalsError> {
    let Some(approver) = users::get_by_id(pool, recipient_id).await? else {
        return Ok(());
    };
    let catalog_item_name = item_name(pool, approval.workflow_instance_id).await?;
    let org_timezone = org_settings::get(pool).await?.timezone;
    notifier
        .notify_new_approval(&NewApprovalNotification {
            approval,
            approver: &approver,
            requester,
            catalog_item_name: &catalog_item_name,
            org_timezone: &org_timezone,
            reminder,
        })
        .await;
    Ok(())
}

pub async fn item_name(pool: &Pool, workflow_instance_id: Uuid) -> Result<String, ApprovalsError> {
    Ok(
        match instances_repo::get_by_id(pool, workflow_instance_id).await? {
            Some(instance) => catalog::get_by_id(pool, instance.catalog_item_id)
                .await?
                .map(|item| item.name)
                .unwrap_or_else(|| "(deleted service)".to_string()),
            None => "(unknown request)".to_string(),
        },
    )
}

/// Records a decision. `deciding_user_id` must be allowed to decide it --
/// its approver, or a department head's delegate (see
/// `approvals_repo::can_decide`) -- and is never the requester, whatever
/// role they hold. A rejection needs a reason. The step's other pending
/// approvals (other group members) are closed as superseded. Returns the
/// decided `PendingApproval`; the caller still owns resuming the workflow
/// instance, since that may itself require the workflow graph and a
/// connector dispatch.
pub async fn decide(
    pool: &Pool,
    approval_id: Uuid,
    deciding_user_id: Uuid,
    decision: ApprovalDecision,
    comment: Option<String>,
) -> Result<PendingApproval, ApprovalsError> {
    let approval = approvals_repo::get_by_id(pool, approval_id)
        .await?
        .ok_or(ApprovalsError::NotFound(approval_id))?;
    if approval.status != ApprovalStatus::Pending {
        return Err(ApprovalsError::AlreadyDecided(approval_id));
    }
    let instance = instances_repo::get_by_id(pool, approval.workflow_instance_id)
        .await?
        .ok_or(ApprovalsError::NotFound(approval_id))?;
    if instance.requester_user_id == deciding_user_id {
        return Err(ApprovalsError::SelfApproval);
    }
    if !approvals_repo::can_decide(pool, approval_id, deciding_user_id).await? {
        return Err(ApprovalsError::NotTheApprover {
            approval_id,
            user_id: deciding_user_id,
        });
    }

    let comment = comment
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    if decision == ApprovalDecision::Reject && comment.is_none() {
        return Err(ApprovalsError::RejectionNeedsReason);
    }

    let status = match decision {
        ApprovalDecision::Approve => ApprovalStatus::Approved,
        ApprovalDecision::Reject => ApprovalStatus::Rejected,
    };

    let flipped = approvals_repo::decide(
        pool,
        approval_id,
        status,
        comment.as_deref(),
        Some(deciding_user_id),
    )
    .await?;
    if !flipped {
        // Lost a race against the expiry poller, another group member, or a
        // duplicate request.
        return Err(ApprovalsError::AlreadyDecided(approval_id));
    }
    let action = match decision {
        ApprovalDecision::Approve => "approval.approve",
        ApprovalDecision::Reject => "approval.reject",
    };
    record_outcome(
        pool,
        action,
        &approval,
        Some(deciding_user_id),
        comment.as_deref(),
    )
    .await;
    approvals_repo::supersede_siblings(
        pool,
        approval.workflow_instance_id,
        &approval.step_id,
        approval_id,
    )
    .await?;

    approvals_repo::get_by_id(pool, approval_id)
        .await?
        .ok_or(ApprovalsError::NotFound(approval_id))
}

/// Audits how `approval` ended, against the request it was for. The
/// decision has already been made, so nothing here can fail it.
pub(crate) async fn record_outcome(
    pool: &Pool,
    action: &str,
    approval: &PendingApproval,
    actor: Option<Uuid>,
    comment: Option<&str>,
) {
    let name = item_name(pool, approval.workflow_instance_id)
        .await
        .unwrap_or_else(|_| "(unknown request)".into());
    let mut metadata = serde_json::json!({
        "name": name,
        "approval_id": approval.id,
        "step": approval.step_id,
    });
    if let Some(comment) = comment {
        metadata["comment"] = comment.into();
    }
    if actor != Some(approval.approver_user_id) {
        metadata["assigned_to_user_id"] = approval.approver_user_id.to_string().into();
    }
    audit::record_or_log(
        pool,
        &NewAuditLogEntry {
            actor_user_id: actor,
            action: action.into(),
            entity_type: "workflow_instance".into(),
            entity_id: Some(approval.workflow_instance_id.to_string()),
            metadata_json: Some(metadata),
        },
    )
    .await;
}

pub fn default_notifier() -> Arc<dyn ApprovalNotifier> {
    Arc::new(crate::notifier::LoggingNotifier)
}

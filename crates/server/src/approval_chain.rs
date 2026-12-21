//! Drives a request through its service's approval chain (see
//! `servcat_model::approval_chain`). The chain gates ticket dispatch: when
//! the workflow engine says a request is ready to submit its ticket, the
//! orchestrator asks `gate` first, and the ticket is only dispatched once
//! every step has passed. Until then the request is `awaiting_approval`
//! ("Pending approval: <step>").
//!
//! Every step is resolved up front when the chain starts, so a request
//! that can't be routed fails (or falls back) at submission, not when some
//! later approver acts. Nobody is ever asked to approve their own request.

use servcat_approvals::{ApproverTarget, ResolvedApprovers, RoutingProblem};
use servcat_db::repositories::{
    approval_chains::{self, NewInstanceStep},
    approvals as approvals_repo, catalog, org_settings, users,
};
use servcat_model::{
    ApprovalStatus, ApprovalStepSpec, ApprovalStepType, ChainStepStatus, InstanceApprovalStep,
    OrgSettings, PendingApproval, Timestamp, User, WorkflowInstance,
};
use uuid::Uuid;

use crate::{error::ApiError, orchestrator::Deps};

pub enum Gate {
    /// No chain, or every step passed: dispatch the ticket.
    Proceed,
    /// Waiting on an approval step.
    Awaiting,
    Rejected,
}

fn target_for(spec: &ApprovalStepSpec) -> ApproverTarget {
    match spec.step_type {
        ApprovalStepType::Manager => ApproverTarget::Manager,
        ApprovalStepType::DepartmentHead => ApproverTarget::DepartmentHead,
        _ => ApproverTarget::Group(spec.group().unwrap_or_default().to_string()),
    }
}

/// Converts a routing failure into the 409 the requester sees.
pub fn routing_error(
    err: servcat_approvals::ApprovalsError,
    settings: &OrgSettings,
    viewer: &User,
) -> ApiError {
    match err {
        servcat_approvals::ApprovalsError::Routing(problem) => {
            ApiError::routing(&problem, settings.support_contact.as_deref()).for_viewer(viewer)
        }
        other => other.into(),
    }
}

/// Where `instance` stands with respect to its chain, starting the chain
/// (and its first step) if this is the first time it's been asked.
pub async fn gate(
    deps: &Deps<'_>,
    instance: &WorkflowInstance,
    requester: &User,
) -> Result<Gate, ApiError> {
    let steps = approval_chains::instance_steps(deps.pool, instance.id).await?;
    if steps.is_empty() {
        let service_steps =
            approval_chains::service_steps(deps.pool, instance.catalog_item_id).await?;
        if service_steps.is_empty() {
            return Ok(Gate::Proceed);
        }
        let specs: Vec<ApprovalStepSpec> = service_steps.iter().map(|s| s.spec()).collect();
        start(deps, instance, requester, &specs).await?;
        return advance(deps, instance, requester).await;
    }
    state_of(&steps)
}

fn state_of(steps: &[InstanceApprovalStep]) -> Result<Gate, ApiError> {
    if steps.iter().any(|s| s.status == ChainStepStatus::Rejected) {
        return Ok(Gate::Rejected);
    }
    if steps.iter().any(|s| {
        matches!(
            s.status,
            ChainStepStatus::Pending | ChainStepStatus::Waiting
        )
    }) {
        return Ok(Gate::Awaiting);
    }
    Ok(Gate::Proceed)
}

/// Resolves every step and writes the request's chain snapshot. Fails --
/// writing nothing -- if any step can't be routed and there's no fallback.
async fn start(
    deps: &Deps<'_>,
    instance: &WorkflowInstance,
    requester: &User,
    specs: &[ApprovalStepSpec],
) -> Result<(), ApiError> {
    let settings = org_settings::get(deps.pool).await?;
    let parent_approvers = match instance.parent_instance_id {
        Some(parent_id) => approved_by(deps, parent_id).await?,
        None => Vec::new(),
    };

    struct Planned {
        spec: ApprovalStepSpec,
        label: String,
        resolved: ResolvedApprovers,
        skip: Option<(&'static str, String)>,
    }
    let mut planned: Vec<Planned> = Vec::new();
    for spec in specs {
        let resolved =
            servcat_approvals::resolve(deps.pool, &settings, requester, &target_for(spec))
                .await
                .map_err(|err| routing_error(err, &settings, requester))?;
        let single = match resolved.approver_ids.as_slice() {
            [one] => Some(*one),
            _ => None,
        };
        let skip = match single {
            Some(id) if parent_approvers.contains(&id) => Some((
                "parent_request",
                "Already approved by the same person on the parent request".to_string(),
            )),
            Some(id) => planned
                .iter()
                .find(|p| p.skip.is_none() && p.resolved.approver_ids == [id])
                .map(|earlier| {
                    (
                        "same_approver",
                        format!("Same approver as the {} step", earlier.label.to_lowercase()),
                    )
                }),
            None => None,
        };
        planned.push(Planned {
            label: spec.label(),
            spec: spec.clone(),
            resolved,
            skip,
        });
    }

    let rows: Vec<NewInstanceStep> = planned
        .iter()
        .enumerate()
        .map(|(i, p)| NewInstanceStep {
            position: i as i32 + 1,
            spec: &p.spec,
            label: &p.label,
            status: if p.skip.is_some() {
                ChainStepStatus::Skipped
            } else {
                ChainStepStatus::Waiting
            },
            routed_via: Some(
                p.skip
                    .as_ref()
                    .map(|(via, _)| *via)
                    .unwrap_or(p.resolved.routed_via.as_str()),
            ),
            routing_note: p
                .skip
                .as_ref()
                .map(|(_, note)| note.as_str())
                .or(p.resolved.note.as_deref()),
            department_id: p.resolved.department_id,
            planned_approver_ids: &p.resolved.approver_ids,
        })
        .collect();
    approval_chains::create_instance_steps(deps.pool, instance.id, &rows).await?;
    Ok(())
}

/// The people who approved an instance's steps (for skipping a child
/// request's steps its parent already covered).
async fn approved_by(deps: &Deps<'_>, instance_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    Ok(approvals_repo::list_for_instance(deps.pool, instance_id)
        .await?
        .into_iter()
        .filter(|a| a.status == ApprovalStatus::Approved)
        .filter_map(|a| a.decided_by_user_id.or(Some(a.approver_user_id)))
        .collect())
}

/// Activates the next waiting step, if no step is active yet, and reports
/// where the chain now stands.
async fn advance(
    deps: &Deps<'_>,
    instance: &WorkflowInstance,
    requester: &User,
) -> Result<Gate, ApiError> {
    let steps = approval_chains::instance_steps(deps.pool, instance.id).await?;
    if steps.iter().any(|s| s.status == ChainStepStatus::Pending) {
        return state_of(&steps);
    }
    if let Some(next) = steps.iter().find(|s| s.status == ChainStepStatus::Waiting) {
        activate(deps, instance, requester, next).await?;
        return Ok(Gate::Awaiting);
    }
    state_of(&steps)
}

async fn activate(
    deps: &Deps<'_>,
    instance: &WorkflowInstance,
    requester: &User,
    step: &InstanceApprovalStep,
) -> Result<(), ApiError> {
    let settings = org_settings::get(deps.pool).await?;
    // Re-resolve, so a manager or head reassigned since the chain started
    // is the one asked; keep the original plan if that now fails.
    let fresh =
        servcat_approvals::resolve(deps.pool, &settings, requester, &target_for(&step.spec()))
            .await;
    let resolved = match fresh {
        Ok(resolved) => resolved,
        Err(servcat_approvals::ApprovalsError::Routing(problem)) => {
            let mut planned = Vec::new();
            for id in step
                .planned_approver_ids
                .as_ref()
                .map(|j| j.0.clone())
                .unwrap_or_default()
            {
                if id != requester.id
                    && users::get_by_id(deps.pool, id)
                        .await?
                        .is_some_and(|u| u.is_active)
                {
                    planned.push(id);
                }
            }
            tracing::warn!(
                instance_id = %instance.id,
                step = %step.label,
                reason = problem.code(),
                "approval step no longer resolves; using the approvers planned when the chain started"
            );
            if planned.is_empty() {
                note_unroutable(deps, step, &problem).await?;
                return Ok(());
            }
            ResolvedApprovers {
                approver_ids: planned,
                routed_via: servcat_approvals::RoutedVia::Direct,
                note: Some(format!("Planned approver kept: {problem}")),
                department_id: step.department_id,
            }
        }
        Err(other) => return Err(other.into()),
    };

    approval_chains::activate(
        deps.pool,
        step.id,
        Some(resolved.routed_via.as_str()),
        resolved.note.as_deref(),
        resolved.department_id,
    )
    .await?;
    servcat_approvals::create_approvals(
        deps.pool,
        deps.notifier,
        instance.id,
        &step.approval_step_id(),
        Some(step.id),
        requester,
        &resolved,
        None,
    )
    .await?;
    Ok(())
}

/// A step that can't be routed at activation (everyone planned for it has
/// since been deactivated) stays pending with the reason recorded, visible
/// on the request page and the admin routing report.
async fn note_unroutable(
    deps: &Deps<'_>,
    step: &InstanceApprovalStep,
    problem: &RoutingProblem,
) -> Result<(), ApiError> {
    tracing::error!(step_id = %step.id, reason = problem.code(), "approval step has no available approver");
    approval_chains::activate(
        deps.pool,
        step.id,
        Some("unroutable"),
        Some(&format!("No approver available: {problem}")),
        None,
    )
    .await?;
    Ok(())
}

pub enum Decided {
    /// The next step is now active.
    Continue,
    /// Every step passed: dispatch the ticket.
    Complete,
    Rejected,
}

/// Records a decided chain approval on its step and moves the chain on.
pub async fn on_decided(
    deps: &Deps<'_>,
    approval: &PendingApproval,
    instance: &WorkflowInstance,
    requester: &User,
) -> Result<Decided, ApiError> {
    let Some(step_id) = approval.chain_step_id else {
        return Err(ApiError::Internal);
    };
    let status = match approval.status {
        ApprovalStatus::Approved => ChainStepStatus::Approved,
        _ => ChainStepStatus::Rejected,
    };
    let decided_by = approval
        .decided_by_user_id
        .unwrap_or(approval.approver_user_id);
    approval_chains::decide(
        deps.pool,
        step_id,
        status,
        decided_by,
        approval.comment.as_deref(),
    )
    .await?;

    if status == ChainStepStatus::Rejected {
        approval_chains::skip_remaining(deps.pool, instance.id).await?;
        approvals_repo::supersede_all_pending(deps.pool, instance.id).await?;
        return Ok(Decided::Rejected);
    }
    Ok(match advance(deps, instance, requester).await? {
        Gate::Awaiting => Decided::Continue,
        Gate::Proceed => Decided::Complete,
        Gate::Rejected => Decided::Rejected,
    })
}

/// Tells the requester their request was rejected, and why.
pub async fn notify_rejection(
    deps: &Deps<'_>,
    instance: &WorkflowInstance,
    approval: &PendingApproval,
    step_label: &str,
) -> Result<(), ApiError> {
    let Some(requester) = users::get_by_id(deps.pool, instance.requester_user_id).await? else {
        return Ok(());
    };
    let decider_id = approval
        .decided_by_user_id
        .unwrap_or(approval.approver_user_id);
    let rejected_by = users::get_by_id(deps.pool, decider_id)
        .await?
        .map(|u| u.display_name)
        .unwrap_or_else(|| "an approver".into());
    let item_name = catalog::get_by_id(deps.pool, instance.catalog_item_id)
        .await?
        .map(|i| i.name)
        .unwrap_or_default();
    deps.notifier
        .notify_rejected(&servcat_approvals::RejectionNotification {
            requester: &requester,
            catalog_item_name: &item_name,
            step_label,
            rejected_by: &rejected_by,
            reason: approval.comment.as_deref().unwrap_or("(no reason given)"),
        })
        .await;
    Ok(())
}

/// One line of a request's approval history, for the request page, the
/// approvals inbox, and the outbound ticket.
#[derive(Debug, Clone)]
pub struct TrailEntry {
    pub label: String,
    pub status: String,
    /// Who decided it, or who it's waiting on.
    pub who: Option<String>,
    pub when: Option<Timestamp>,
    pub comment: Option<String>,
    pub note: Option<String>,
}

impl TrailEntry {
    pub fn line(&self, timezone: &str) -> String {
        let mut line = format!("{}: {}", self.label, self.status);
        if let Some(who) = &self.who {
            line.push_str(&format!(" {who}"));
        }
        if let Some(when) = &self.when {
            line.push_str(&format!(
                " on {}",
                crate::timezone::format_local(when, timezone)
            ));
        }
        if let Some(comment) = &self.comment {
            line.push_str(&format!(" -- \"{comment}\""));
        }
        if let Some(note) = &self.note {
            line.push_str(&format!(" ({note})"));
        }
        line
    }
}

async fn name_of(deps_pool: &servcat_db::Pool, id: Uuid) -> Result<String, ApiError> {
    Ok(users::get_by_id(deps_pool, id)
        .await?
        .map(|u| u.display_name)
        .unwrap_or_else(|| "(unknown user)".into()))
}

/// A request's approvals so far: its chain steps if it has a chain,
/// otherwise its legacy workflow-graph approvals.
pub async fn trail(
    pool: &servcat_db::Pool,
    instance_id: Uuid,
) -> Result<Vec<TrailEntry>, ApiError> {
    let steps = approval_chains::instance_steps(pool, instance_id).await?;
    let approvals = approvals_repo::list_for_instance(pool, instance_id).await?;
    let mut out = Vec::new();

    if !steps.is_empty() {
        for step in steps {
            let (status, who, when) = match step.status {
                ChainStepStatus::Approved | ChainStepStatus::Rejected => (
                    if step.status == ChainStepStatus::Approved {
                        "Approved by"
                    } else {
                        "Rejected by"
                    },
                    match step.decided_by {
                        Some(id) => Some(name_of(pool, id).await?),
                        None => None,
                    },
                    step.decided_at,
                ),
                ChainStepStatus::Pending => {
                    let mut names = Vec::new();
                    for a in approvals.iter().filter(|a| {
                        a.chain_step_id == Some(step.id) && a.status == ApprovalStatus::Pending
                    }) {
                        names.push(name_of(pool, a.approver_user_id).await?);
                    }
                    let who = (!names.is_empty()).then(|| names.join(" or "));
                    ("Waiting on", who, None)
                }
                ChainStepStatus::Waiting => ("Not yet reached", None, None),
                ChainStepStatus::Skipped => ("Skipped", None, None),
            };
            let note = match step.routed_via.as_deref() {
                Some("direct") | None => step
                    .routing_note
                    .clone()
                    .filter(|_| step.status != ChainStepStatus::Approved),
                _ => step.routing_note.clone(),
            };
            out.push(TrailEntry {
                label: step.label,
                status: status.to_string(),
                who,
                when,
                comment: step.comment,
                note,
            });
        }
        return Ok(out);
    }

    for a in approvals.iter().filter(|a| {
        a.chain_step_id.is_none()
            && matches!(
                a.status,
                ApprovalStatus::Approved
                    | ApprovalStatus::Rejected
                    | ApprovalStatus::Expired
                    | ApprovalStatus::Pending
            )
    }) {
        let (status, who_id) = match a.status {
            ApprovalStatus::Approved => (
                "Approved by",
                a.decided_by_user_id.or(Some(a.approver_user_id)),
            ),
            ApprovalStatus::Rejected => (
                "Rejected by",
                a.decided_by_user_id.or(Some(a.approver_user_id)),
            ),
            ApprovalStatus::Expired => {
                ("Expired without a decision from", Some(a.approver_user_id))
            }
            _ => ("Waiting on", Some(a.approver_user_id)),
        };
        out.push(TrailEntry {
            label: "Approval".into(),
            status: status.into(),
            who: match who_id {
                Some(id) => Some(name_of(pool, id).await?),
                None => None,
            },
            when: a.decided_at,
            comment: a
                .comment
                .clone()
                .filter(|_| a.status != ApprovalStatus::Expired),
            note: None,
        });
    }
    Ok(out)
}

/// Replaces a service's approval chain (admin edit or seeding), keeping
/// its stored `approval_label` in sync with the generated one. Clearing the
/// chain only resets the label to "None" when the service's workflow has
/// no approval steps of its own either (a hand-built graph's
/// `WaitForApproval` steps keep their label). Group steps must name an
/// existing approver group.
pub async fn set_service_steps(
    pool: &servcat_db::Pool,
    actor: Option<&User>,
    item: &servcat_model::ServiceCatalogItem,
    steps: &[ApprovalStepSpec],
) -> Result<(), ApiError> {
    for step in steps {
        if let Some(group) = step.group()
            && servcat_db::repositories::approver_groups::get_by_name(pool, group)
                .await?
                .is_none()
        {
            return Err(ApiError::BadRequest(format!(
                "approver group \"{group}\" doesn't exist -- create it on the Approval routing page first"
            )));
        }
    }
    let before: Vec<String> = approval_chains::service_steps(pool, item.id)
        .await?
        .iter()
        .map(|s| s.spec().to_string())
        .collect();
    approval_chains::replace_service_steps(pool, item.id, steps).await?;

    let label = if steps.is_empty() {
        let graph_has_approvals = servcat_db::repositories::workflow_definitions::get_by_id(
            pool,
            item.workflow_definition_id,
        )
        .await?
        .is_some_and(|d| {
            d.graph
                .steps
                .iter()
                .any(|s| matches!(s.kind, servcat_model::StepKind::WaitForApproval { .. }))
        });
        (!graph_has_approvals).then(|| "None".to_string())
    } else {
        Some(servcat_model::chain_label(steps))
    };
    if let Some(label) = label {
        catalog::set_approval_label(pool, item.id, &label).await?;
    }

    if let Some(actor) = actor {
        let list = |steps: Vec<String>| serde_json::json!({ "steps": steps });
        crate::audit_trail::record_change(
            pool,
            actor.id,
            "catalog.approval_steps.update",
            crate::audit_trail::Entity::new("service_catalog_item", item.id, &item.name),
            &list(before),
            &list(steps.iter().map(|s| s.to_string()).collect()),
        )
        .await?;
    }
    Ok(())
}

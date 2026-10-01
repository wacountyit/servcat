//! Who approves a step. Every failure is a specific `RoutingProblem`; with
//! a fallback approver group configured (`OrgSettings`), a step that can't
//! be routed goes to that group's members instead of failing the request.
//! The requester is never among the resolved approvers.

use servcat_db::{
    Pool,
    repositories::{approver_groups, departments, users},
};
use servcat_model::{ApproverResolution, HeadSelfEscalation, OrgSettings, Role, User};
use uuid::Uuid;

use crate::{ApprovalsError, RoutingProblem};

/// What an approval step routes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproverTarget {
    User(Uuid),
    Manager,
    DepartmentHead,
    RoleInDepartment(Role),
    Group(String),
}

impl From<&ApproverResolution> for ApproverTarget {
    fn from(resolution: &ApproverResolution) -> Self {
        match resolution {
            ApproverResolution::Static { user_id } => ApproverTarget::User(*user_id),
            ApproverResolution::ManagerOfRequester => ApproverTarget::Manager,
            ApproverResolution::RoleInDepartment { role } => {
                ApproverTarget::RoleInDepartment(*role)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutedVia {
    Direct,
    /// The requester heads their own department; went to the parent's head.
    ParentDepartment,
    /// Couldn't be routed normally; went to the fallback approver group.
    Fallback,
}

impl RoutedVia {
    pub fn as_str(&self) -> &'static str {
        match self {
            RoutedVia::Direct => "direct",
            RoutedVia::ParentDepartment => "parent_department",
            RoutedVia::Fallback => "fallback",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedApprovers {
    /// Anyone of these may decide (one for a person, several for a group).
    pub approver_ids: Vec<Uuid>,
    pub routed_via: RoutedVia,
    pub note: Option<String>,
    /// For a department-head step: whose head (and delegate) this is.
    pub department_id: Option<Uuid>,
}

impl ResolvedApprovers {
    fn direct(approver_ids: Vec<Uuid>) -> Self {
        Self {
            approver_ids,
            routed_via: RoutedVia::Direct,
            note: None,
            department_id: None,
        }
    }
}

/// Resolves `target` for `requester`, falling back to the org's fallback
/// approver group when the normal route fails. Fails only when there's no
/// usable fallback either, with the specific reason the normal route failed.
pub async fn resolve(
    pool: &Pool,
    settings: &OrgSettings,
    requester: &User,
    target: &ApproverTarget,
) -> Result<ResolvedApprovers, ApprovalsError> {
    match resolve_direct(pool, settings, requester, target).await? {
        Ok(resolved) => Ok(resolved),
        Err(problem) => {
            if let Some(group_id) = settings.fallback_approver_group_id {
                let members = eligible(
                    approver_groups::active_members(pool, group_id).await?,
                    requester,
                );
                if !members.is_empty() {
                    tracing::warn!(
                        reason = problem.code(),
                        detail = %problem,
                        requester_id = %requester.id,
                        "approval routed to the fallback approver group"
                    );
                    return Ok(ResolvedApprovers {
                        approver_ids: members,
                        routed_via: RoutedVia::Fallback,
                        note: Some(format!("Routed to the fallback approver group: {problem}")),
                        department_id: None,
                    });
                }
            }
            tracing::warn!(
                reason = problem.code(),
                detail = %problem,
                requester_id = %requester.id,
                "approval could not be routed and no fallback approver group is available"
            );
            Err(ApprovalsError::Routing(problem))
        }
    }
}

fn eligible(users: Vec<User>, requester: &User) -> Vec<Uuid> {
    users
        .into_iter()
        .filter(|u| u.is_active && u.id != requester.id)
        .map(|u| u.id)
        .collect()
}

/// The normal route, without the fallback. The outer `Result` is a database
/// failure; the inner one is a routing problem.
pub async fn resolve_direct(
    pool: &Pool,
    settings: &OrgSettings,
    requester: &User,
    target: &ApproverTarget,
) -> Result<Result<ResolvedApprovers, RoutingProblem>, ApprovalsError> {
    Ok(match target {
        ApproverTarget::User(user_id) => match users::get_by_id(pool, *user_id).await? {
            Some(u) if u.id == requester.id => Err(RoutingProblem::ApproverIsRequester),
            Some(u) if u.is_active => Ok(ResolvedApprovers::direct(vec![u.id])),
            _ => Err(RoutingProblem::StaticApproverUnavailable),
        },
        ApproverTarget::Manager => match requester.manager_user_id {
            None => Err(RoutingProblem::RequesterHasNoManager),
            Some(id) if id == requester.id => Err(RoutingProblem::ManagerIsRequester),
            Some(id) => match users::get_by_id(pool, id).await? {
                Some(m) if m.is_active => Ok(ResolvedApprovers::direct(vec![m.id])),
                Some(m) => Err(RoutingProblem::ManagerInactive(m.display_name)),
                None => Err(RoutingProblem::RequesterHasNoManager),
            },
        },
        ApproverTarget::DepartmentHead => {
            resolve_department_head(pool, settings, requester).await?
        }
        ApproverTarget::RoleInDepartment(role) => match requester.department_id {
            None => Err(RoutingProblem::RequesterHasNoDepartment),
            Some(department_id) => {
                let candidates = eligible(
                    users::list_active_by_role_in_department(pool, *role, department_id).await?,
                    requester,
                );
                // First match only, as before: one approver per legacy step.
                match candidates.first() {
                    Some(id) => Ok(ResolvedApprovers::direct(vec![*id])),
                    None => Err(RoutingProblem::NoUserWithRoleInDepartment(*role)),
                }
            }
        },
        ApproverTarget::Group(name) => match approver_groups::get_by_name(pool, name).await? {
            None => Err(RoutingProblem::GroupMissing(name.clone())),
            Some(group) => {
                let members = eligible(
                    approver_groups::active_members(pool, group.id).await?,
                    requester,
                );
                if members.is_empty() {
                    Err(RoutingProblem::GroupHasNoEligibleMembers(name.clone()))
                } else {
                    Ok(ResolvedApprovers::direct(members))
                }
            }
        },
    })
}

async fn resolve_department_head(
    pool: &Pool,
    settings: &OrgSettings,
    requester: &User,
) -> Result<Result<ResolvedApprovers, RoutingProblem>, ApprovalsError> {
    let Some(department_id) = requester.department_id else {
        return Ok(Err(RoutingProblem::RequesterHasNoDepartment));
    };
    let Some(department) = departments::get_by_id(pool, department_id).await? else {
        return Ok(Err(RoutingProblem::RequesterHasNoDepartment));
    };
    let Some(head_id) = department.head_user_id else {
        return Ok(Err(RoutingProblem::DepartmentHasNoHead(department.name)));
    };

    if head_id == requester.id {
        // Nobody approves their own request: escalate.
        if settings.head_self_escalation == HeadSelfEscalation::ParentDepartment
            && let Some(parent_id) = department.parent_department_id
            && let Some(parent) = departments::get_by_id(pool, parent_id).await?
            && let Some(parent_head_id) = parent.head_user_id
            && parent_head_id != requester.id
            && let Some(parent_head) = users::get_by_id(pool, parent_head_id).await?
            && parent_head.is_active
        {
            return Ok(Ok(ResolvedApprovers {
                approver_ids: vec![parent_head.id],
                routed_via: RoutedVia::ParentDepartment,
                note: Some(format!(
                    "Requester heads \"{}\"; escalated to the head of \"{}\"",
                    department.name, parent.name
                )),
                department_id: Some(parent.id),
            }));
        }
        return Ok(Err(RoutingProblem::RequesterIsDepartmentHead(
            department.name,
        )));
    }

    match users::get_by_id(pool, head_id).await? {
        Some(head) if head.is_active => Ok(Ok(ResolvedApprovers {
            approver_ids: vec![head.id],
            routed_via: RoutedVia::Direct,
            note: None,
            department_id: Some(department.id),
        })),
        Some(head) => Ok(Err(RoutingProblem::DepartmentHeadInactive {
            department: department.name,
            head: head.display_name,
        })),
        None => Ok(Err(RoutingProblem::DepartmentHasNoHead(department.name))),
    }
}

/// Every routing problem `user` would hit for a `Manager` or
/// `DepartmentHead` step, for the admin routing-issues report.
pub async fn setup_problems(
    pool: &Pool,
    settings: &OrgSettings,
    user: &User,
) -> Result<Vec<RoutingProblem>, ApprovalsError> {
    let mut problems = Vec::new();
    for target in [ApproverTarget::Manager, ApproverTarget::DepartmentHead] {
        if let Err(problem) = resolve_direct(pool, settings, user, &target).await? {
            // A head of a top-level department is expected to escalate to
            // the fallback group; that's not a setup gap unless there's none.
            if matches!(problem, RoutingProblem::RequesterIsDepartmentHead(_))
                && settings.fallback_approver_group_id.is_some()
            {
                continue;
            }
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
    }
    Ok(problems)
}

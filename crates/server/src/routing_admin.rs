//! Approval-routing setup, shared by the JSON API (`routes::routing`) and
//! the admin page (`/admin/routing`): which users would hit a routing
//! problem today, the fallback/escalation/reminder settings, and approver
//! group membership.

use serde::Serialize;
use servcat_db::{
    Pool,
    repositories::{approver_groups, audit, departments, org_settings, users},
};
use servcat_model::{
    ApproverGroup, NewAuditLogEntry, OrgSettings, RoutingSettings, User, UserProfile,
};
use uuid::Uuid;

use crate::error::ApiError;

/// Groups every install has, so the `finance`/`security`/`data_owner` step
/// types always point somewhere an admin can add members to. Created at
/// startup if missing; never emptied or removed by the server.
pub const DEFAULT_GROUPS: &[(&str, &str)] = &[
    ("finance", "Approves the finance step of an approval chain"),
    (
        "security",
        "Approves the security step of an approval chain",
    ),
    (
        "data_owner",
        "Approves the data owner step of an approval chain",
    ),
];

pub async fn ensure_default_groups(pool: &Pool) -> Result<(), ApiError> {
    for (name, description) in DEFAULT_GROUPS {
        approver_groups::ensure(pool, name, Some(description)).await?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    pub code: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutingIssue {
    pub user: UserProfile,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DepartmentIssue {
    pub department_id: Uuid,
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutingReport {
    pub users: Vec<RoutingIssue>,
    pub departments: Vec<DepartmentIssue>,
    pub fallback_configured: bool,
}

/// Every active user whose manager or department-head step wouldn't
/// route today, and every department without a usable head.
pub async fn report(pool: &Pool) -> Result<RoutingReport, ApiError> {
    let settings = org_settings::get(pool).await?;
    let mut issues = Vec::new();
    for user in users::list(pool, false).await? {
        let problems = servcat_approvals::setup_problems(pool, &settings, &user).await?;
        if !problems.is_empty() {
            issues.push(RoutingIssue {
                problems: problems
                    .iter()
                    .map(|p| Problem {
                        code: p.code(),
                        detail: p.to_string(),
                    })
                    .collect(),
                user: user.into(),
            });
        }
    }
    let mut department_issues = Vec::new();
    for department in departments::list(pool).await? {
        let detail = match department.head_user_id {
            None => Some("No department head assigned".to_string()),
            Some(id) => match users::get_by_id(pool, id).await? {
                Some(head) if head.is_active => None,
                _ => Some("The department head is deactivated".to_string()),
            },
        };
        if let Some(detail) = detail {
            department_issues.push(DepartmentIssue {
                department_id: department.id,
                name: department.name,
                detail,
            });
        }
    }
    Ok(RoutingReport {
        users: issues,
        departments: department_issues,
        fallback_configured: settings.fallback_approver_group_id.is_some(),
    })
}

pub async fn update_settings(
    pool: &Pool,
    actor: &User,
    routing: &RoutingSettings,
) -> Result<OrgSettings, ApiError> {
    if routing.approval_reminder_days < 1 || routing.approval_reminder_days > 365 {
        return Err(ApiError::BadRequest(
            "reminder days must be between 1 and 365".into(),
        ));
    }
    if let Some(group_id) = routing.fallback_approver_group_id
        && approver_groups::get_by_id(pool, group_id).await?.is_none()
    {
        return Err(ApiError::BadRequest(
            "that fallback group doesn't exist".into(),
        ));
    }
    let settings = org_settings::update_routing(pool, routing).await?;
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor.id),
            action: "settings.routing.update".into(),
            entity_type: "org_settings".into(),
            entity_id: None,
            metadata_json: Some(serde_json::json!({
                "fallback_approver_group_id": routing.fallback_approver_group_id,
                "head_self_escalation": routing.head_self_escalation,
                "approval_reminder_days": routing.approval_reminder_days,
                "escalate_to_delegate": routing.escalate_to_delegate,
            })),
        },
    )
    .await?;
    Ok(settings)
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupWithMembers {
    #[serde(flatten)]
    pub group: ApproverGroup,
    pub members: Vec<UserProfile>,
}

pub async fn groups(pool: &Pool) -> Result<Vec<GroupWithMembers>, ApiError> {
    let mut out = Vec::new();
    for group in approver_groups::list(pool).await? {
        let mut members = Vec::new();
        for id in approver_groups::members(pool, group.id).await? {
            if let Some(user) = users::get_by_id(pool, id).await? {
                members.push(user.into());
            }
        }
        out.push(GroupWithMembers { group, members });
    }
    Ok(out)
}

pub fn validate_group_name(name: &str) -> Result<(), ApiError> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(format!(
            "group name '{name}' must be 1-100 lowercase letters, digits, '-' or '_' \
             (it's what a group:<name> approval step refers to)"
        )))
    }
}

pub async fn audit_group_change(
    pool: &Pool,
    actor: &User,
    group_id: Uuid,
    action: &str,
    user_id: Option<Uuid>,
) -> Result<(), ApiError> {
    audit::record(
        pool,
        &NewAuditLogEntry {
            actor_user_id: Some(actor.id),
            action: action.into(),
            entity_type: "approver_group".into(),
            entity_id: Some(group_id.to_string()),
            metadata_json: user_id.map(|id| serde_json::json!({ "user_id": id })),
        },
    )
    .await?;
    Ok(())
}

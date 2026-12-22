//! Approval-routing setup, shared by the JSON API (`routes::routing`) and
//! the admin page (`/admin/routing`): which users would hit a routing
//! problem today, the fallback/escalation/reminder settings, and approver
//! group membership.

use serde::Serialize;
use servcat_db::{
    Pool,
    repositories::{approvals, approver_groups, departments, directory, org_settings, users},
};
use servcat_model::{ApproverGroup, OrgSettings, RoutingSettings, User, UserProfile};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    directory::Run,
    error::ApiError,
};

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
    /// Open requests nobody active can decide.
    pub stranded: Vec<StrandedRequest>,
    /// Present while directory sync is on.
    pub directory: Option<DirectoryReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StrandedRequest {
    pub request_id: Uuid,
    pub item: String,
    pub approver: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectoryReport {
    pub last_checked: Option<servcat_model::Timestamp>,
    pub error: Option<String>,
    pub exceptions: Vec<crate::directory::plan::Exception>,
}

async fn directory_report(pool: &Pool) -> Result<DirectoryReport, ApiError> {
    let last = directory::last_run(pool).await?.map(Run::from);
    let exceptions = match last.as_ref().and_then(|run| run.plan.as_ref()) {
        Some(plan) => plan.exceptions.clone(),
        None => directory::last_run_with_plan(pool)
            .await?
            .and_then(|run| Run::from(run).plan)
            .map(|plan| plan.exceptions)
            .unwrap_or_default(),
    };
    Ok(DirectoryReport {
        last_checked: last.as_ref().map(|run| run.finished_at),
        error: last.and_then(|run| run.error),
        exceptions,
    })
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
    let mut stranded = Vec::new();
    for (request_id, approver) in approvals::stranded(pool).await? {
        stranded.push(StrandedRequest {
            request_id,
            item: servcat_approvals::item_name(pool, request_id).await?,
            approver,
        });
    }
    let directory = match settings.directory_sync {
        true => Some(directory_report(pool).await?),
        false => None,
    };
    Ok(RoutingReport {
        stranded,
        directory,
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
    let before = org_settings::get(pool).await?;
    let settings = org_settings::update_routing(pool, routing).await?;
    crate::admin_ops::settings_changed(pool, actor, "settings.routing.update", &before, &settings)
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
    group: &ApproverGroup,
    action: &str,
    user_id: Option<Uuid>,
) -> Result<(), ApiError> {
    let metadata = match user_id {
        Some(id) => serde_json::json!({ "user_id": id }),
        None => serde_json::json!({}),
    };
    audit_trail::record(
        pool,
        Some(actor.id),
        action,
        Entity::new("approver_group", group.id, &group.name),
        metadata,
    )
    .await
}

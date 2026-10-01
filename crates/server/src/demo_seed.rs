//! Optional demo/dev data (`SEED_DEMO_DATA=true` plus `DEMO_USER_PASSWORD`)
//! so a fresh install has a complete approval chain to try requests
//! against: a requester, their manager, a department head, an IT approver
//! (in the finance/security/data owner groups and the fallback group),
//! and the bootstrap admin placed in the same department. Without it, the
//! bootstrap admin has no manager or department, so any request needing
//! approval is refused as "can't be routed" -- by design, not a bug.
//!
//! Idempotent by email, and it only fills in what's missing: an existing
//! user's roles, manager, or department are never changed, and the
//! fallback group is only set if none is configured.

use servcat_db::{
    Pool,
    repositories::{approver_groups, departments, org_settings, users},
};
use servcat_model::{NewDepartment, NewUser, Role, RoutingSettings, User};
use uuid::Uuid;

use crate::{auth::hash_password, error::ApiError};

pub const DEMO_DEPARTMENT: &str = "Demo Department";
pub const DEMO_PARENT_DEPARTMENT: &str = "County Administration";
pub const FALLBACK_GROUP: &str = "it_approvers";

async fn department(pool: &Pool, name: &str, parent: Option<Uuid>) -> Result<Uuid, ApiError> {
    if let Some(existing) = departments::get_by_name(pool, name).await? {
        return Ok(existing.id);
    }
    Ok(departments::create(
        pool,
        &NewDepartment {
            name: name.into(),
            parent_department_id: parent,
        },
    )
    .await?
    .id)
}

async fn user(
    pool: &Pool,
    password_hash: &str,
    email: &str,
    name: &str,
    roles: Vec<Role>,
    department_id: Uuid,
    manager_user_id: Option<Uuid>,
) -> Result<User, ApiError> {
    if let Some(existing) = users::get_by_email(pool, email).await? {
        return Ok(existing);
    }
    Ok(users::create(
        pool,
        &NewUser {
            email: email.into(),
            display_name: name.into(),
            password: None,
            external_idp_subject: None,
            department_id: Some(department_id),
            manager_user_id,
            roles,
            role: None,
        },
        Some(password_hash),
    )
    .await?)
}

pub async fn run(
    pool: &Pool,
    password: &str,
    bootstrap_admin_email: Option<&str>,
) -> Result<(), ApiError> {
    let hash = hash_password(password)?;
    let parent = department(pool, DEMO_PARENT_DEPARTMENT, None).await?;
    let dept = department(pool, DEMO_DEPARTMENT, Some(parent)).await?;

    let admin = match bootstrap_admin_email {
        Some(email) => users::get_by_email(pool, email).await?,
        None => None,
    };
    let head = user(
        pool,
        &hash,
        "demo.head@example.com",
        "Dana Head (demo department head)",
        vec![Role::DepartmentHead, Role::Approver],
        dept,
        admin.as_ref().map(|a| a.id),
    )
    .await?;
    let manager = user(
        pool,
        &hash,
        "demo.manager@example.com",
        "Morgan Manager (demo manager)",
        vec![Role::Approver],
        dept,
        Some(head.id),
    )
    .await?;
    user(
        pool,
        &hash,
        "demo.requester@example.com",
        "Riley Requester (demo requester)",
        vec![],
        dept,
        Some(manager.id),
    )
    .await?;
    let it_approver = user(
        pool,
        &hash,
        "demo.it-approver@example.com",
        "Iris IT (demo IT approver)",
        vec![Role::Approver, Role::Agent],
        dept,
        Some(head.id),
    )
    .await?;

    let department = departments::get_by_id(pool, dept)
        .await?
        .ok_or(ApiError::Internal)?;
    if department.head_user_id.is_none() {
        departments::set_head(pool, dept, Some(head.id), Some(manager.id), false).await?;
    }
    if let Some(admin) = &admin
        && admin.department_id.is_none()
        && admin.manager_user_id.is_none()
    {
        users::set_department_and_manager(pool, admin.id, Some(dept), Some(head.id)).await?;
    }

    let fallback = approver_groups::ensure(
        pool,
        FALLBACK_GROUP,
        Some("IT approvers: the fallback when a request's normal approver can't be resolved"),
    )
    .await?;
    for name in ["finance", "security", "data_owner"] {
        if let Some(group) = approver_groups::get_by_name(pool, name).await? {
            approver_groups::add_member(pool, group.id, it_approver.id).await?;
        }
    }
    approver_groups::add_member(pool, fallback.id, it_approver.id).await?;

    let settings = org_settings::get(pool).await?;
    if settings.fallback_approver_group_id.is_none() {
        org_settings::update_routing(
            pool,
            &RoutingSettings {
                fallback_approver_group_id: Some(fallback.id),
                support_contact: settings
                    .support_contact
                    .or(Some("the IT Service Desk".to_string())),
                head_self_escalation: settings.head_self_escalation,
                approval_reminder_days: settings.approval_reminder_days,
                escalate_to_delegate: settings.escalate_to_delegate,
            },
        )
        .await?;
    }
    tracing::warn!(
        "demo data is enabled (SEED_DEMO_DATA): demo.requester@, demo.manager@, demo.head@, and \
         demo.it-approver@example.com share DEMO_USER_PASSWORD -- never enable this in production"
    );
    Ok(())
}

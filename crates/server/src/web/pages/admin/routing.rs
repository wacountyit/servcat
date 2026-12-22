//! `/admin/routing`: who can't be routed for approval today (and a bulk
//! fix for their department/manager), the fallback approver group and
//! escalation/reminder settings, and approver group membership.

use askama::Template;
use axum::{
    Form, Router,
    body::Bytes,
    extract::{Path, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{approver_groups, departments, org_settings, users};
use servcat_model::{ApproverGroup, HeadSelfEscalation, RoutingSettings, UpdateUser, User};
use uuid::Uuid;

use crate::{
    error::ApiError,
    routing_admin::{self, GroupWithMembers, RoutingReport},
    state::AppState,
    timezone::ago,
    user_admin,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/routing", get(show))
        .route("/admin/routing/settings", post(save_settings))
        .route("/admin/routing/bulk", post(bulk_fix))
        .route("/admin/routing/groups", post(create_group))
        .route("/admin/routing/groups/{id}/members", post(add_member))
        .route(
            "/admin/routing/groups/{id}/members/{user_id}/remove",
            post(remove_member),
        )
}

struct Choice {
    id: String,
    name: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "admin/routing.html")]
struct RoutingTemplate {
    layout: Layout,
    admin_section: &'static str,
    report: RoutingReport,
    groups: Vec<GroupWithMembers>,
    fallback_groups: Vec<Choice>,
    departments: Vec<Choice>,
    people: Vec<Choice>,
    support_contact: String,
    escalate_to_parent: bool,
    approval_reminder_days: i32,
    escalate_to_delegate: bool,
    /// "2 hours ago", while directory sync is on.
    directory_checked: Option<String>,
    message: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
struct ShowQuery {
    fixed: Option<usize>,
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    axum::extract::Query(query): axum::extract::Query<ShowQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let message = query
        .fixed
        .map(|n| format!("Updated {n} user{}.", if n == 1 { "" } else { "s" }));
    render(&state, &user, message, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    message: Option<String>,
    error: Option<String>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let settings = org_settings::get(&state.pool).await?;
    let report = routing_admin::report(&state.pool).await?;
    let groups = routing_admin::groups(&state.pool).await?;
    let fallback_groups = groups
        .iter()
        .map(|g| Choice {
            id: g.group.id.to_string(),
            name: g.group.name.clone(),
            selected: settings.fallback_approver_group_id == Some(g.group.id),
        })
        .collect();
    let departments = departments::list(&state.pool)
        .await?
        .into_iter()
        .map(|d| Choice {
            id: d.id.to_string(),
            name: d.name,
            selected: false,
        })
        .collect();
    let people = users::list(&state.pool, false)
        .await?
        .into_iter()
        .map(|u| Choice {
            id: u.id.to_string(),
            name: u.display_name,
            selected: false,
        })
        .collect();
    let status = if error.is_some() {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::OK
    };
    Ok((
        status,
        html(RoutingTemplate {
            layout,
            admin_section: "routing",
            directory_checked: report
                .directory
                .as_ref()
                .map(|d| d.last_checked.as_ref().map_or("never".into(), ago)),
            report,
            groups,
            fallback_groups,
            departments,
            people,
            support_contact: settings.support_contact.unwrap_or_default(),
            escalate_to_parent: settings.head_self_escalation
                == HeadSelfEscalation::ParentDepartment,
            approval_reminder_days: settings.approval_reminder_days,
            escalate_to_delegate: settings.escalate_to_delegate,
            message,
            error,
        }),
    )
        .into_response())
}

#[derive(Deserialize)]
struct SettingsForm {
    fallback_approver_group_id: String,
    support_contact: String,
    head_self_escalation: String,
    approval_reminder_days: String,
    #[serde(default)]
    escalate_to_delegate: Option<String>,
}

async fn save_settings(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<SettingsForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let Ok(days) = form.approval_reminder_days.trim().parse::<i32>() else {
        return render(
            &state,
            &user,
            None,
            Some("Reminder days must be a number.".into()),
        )
        .await;
    };
    let routing = RoutingSettings {
        fallback_approver_group_id: Uuid::parse_str(&form.fallback_approver_group_id).ok(),
        support_contact: Some(form.support_contact.trim().to_string()).filter(|s| !s.is_empty()),
        head_self_escalation: form.head_self_escalation.parse().unwrap_or_default(),
        approval_reminder_days: days,
        escalate_to_delegate: form.escalate_to_delegate.as_deref() == Some("true"),
    };
    match routing_admin::update_settings(&state.pool, &user, &routing).await {
        Ok(_) => Ok(Redirect::to("/admin/routing").into_response()),
        Err(ApiError::BadRequest(message)) => render(&state, &user, None, Some(message)).await,
        Err(err) => Err(err.into()),
    }
}

/// Sets the chosen department and/or manager on every checked user;
/// leaving either select on "(no change)" leaves it alone.
async fn bulk_fix(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    body: Bytes,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let values: Vec<(String, String)> = url::form_urlencoded::parse(&body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |key: &str| {
        values
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| Uuid::parse_str(v).ok())
    };
    let department_id = get("department_id");
    let manager_user_id = get("manager_user_id");
    let targets: Vec<Uuid> = values
        .iter()
        .filter(|(k, _)| k == "user")
        .filter_map(|(_, v)| Uuid::parse_str(v).ok())
        .collect();
    if targets.is_empty() || (department_id.is_none() && manager_user_id.is_none()) {
        return render(
            &state,
            &user,
            None,
            Some("Check at least one user, and choose a department or a manager to set.".into()),
        )
        .await;
    }
    let mut fixed = 0;
    for target in targets {
        if manager_user_id == Some(target) {
            continue;
        }
        let Some(before) = users::get_by_id(&state.pool, target).await? else {
            continue;
        };
        let patch = UpdateUser {
            department_id,
            manager_user_id,
            ..Default::default()
        };
        if let Some(after) = users::update(&state.pool, target, &patch).await? {
            user_admin::record_updated(&state.pool, &user, &before, &after).await?;
        }
        fixed += 1;
    }
    Ok(Redirect::to(&format!("/admin/routing?fixed={fixed}")).into_response())
}

#[derive(Deserialize)]
struct GroupForm {
    name: String,
    description: String,
}

async fn create_group(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<GroupForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let name = form.name.trim();
    if let Err(ApiError::BadRequest(message)) = routing_admin::validate_group_name(name) {
        return render(&state, &user, None, Some(message)).await;
    }
    let description = Some(form.description.trim()).filter(|d| !d.is_empty());
    let group = approver_groups::ensure(&state.pool, name, description).await?;
    routing_admin::audit_group_change(&state.pool, &user, &group, "approver_group.create", None)
        .await?;
    Ok(Redirect::to("/admin/routing#groups").into_response())
}

#[derive(Deserialize)]
struct MemberForm {
    user_id: Uuid,
}

async fn load_group(state: &AppState, id: Uuid) -> Result<ApproverGroup, ApiError> {
    approver_groups::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("approver group not found".into()))
}

async fn add_member(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<MemberForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let group = load_group(&state, id).await?;
    approver_groups::add_member(&state.pool, id, form.user_id).await?;
    routing_admin::audit_group_change(
        &state.pool,
        &user,
        &group,
        "approver_group.member.add",
        Some(form.user_id),
    )
    .await?;
    Ok(Redirect::to("/admin/routing#groups").into_response())
}

async fn remove_member(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let group = load_group(&state, id).await?;
    approver_groups::remove_member(&state.pool, id, user_id).await?;
    routing_admin::audit_group_change(
        &state.pool,
        &user,
        &group,
        "approver_group.member.remove",
        Some(user_id),
    )
    .await?;
    Ok(Redirect::to("/admin/routing#groups").into_response())
}

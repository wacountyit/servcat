//! "My approvals": everything the signed-in user may decide right now,
//! across every way it can reach them -- as someone's manager, as a
//! department head, as an active delegate for a head, as a member of an
//! approver group (finance, security, the fallback group, ...). The same
//! rule (`approvals_repo::can_decide`) decides what's listed here and what
//! the decide endpoint accepts, so hiding a row is never the only check.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use servcat_db::repositories::{
    approval_chains, approvals as approvals_repo, catalog, departments, instances, request_events,
    users, workflow_definitions,
};
use servcat_model::{ApprovalDecision, ApprovalStepType, PendingApproval, User};
use servcat_workflow_engine::labels::labelled_answers;
use uuid::Uuid;

use crate::{
    approval_chain,
    error::ApiError,
    orchestrator, request_ops,
    state::AppState,
    web::{
        layout::Layout,
        paging::Pager,
        render::{WebError, html},
        session::WebUser,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/approvals", get(list_mine))
        .route("/approvals/{id}/decide", post(decide))
}

struct ApprovalRow {
    id: Uuid,
    instance_id: Uuid,
    catalog_item_id: Uuid,
    catalog_item_name: String,
    requester_display_name: String,
    requester_department: String,
    step_label: String,
    /// Why this reached you ("as their manager", "as delegate for ...").
    context: &'static str,
    context_label: String,
    summary: Vec<(String, String)>,
    cost_estimate: Option<String>,
    prior: Vec<String>,
    /// Questions asked and answered so far, "Pat asked ...", and the text.
    conversation: Vec<(String, String)>,
    /// On hold: a question hasn't been answered yet.
    on_hold: bool,
    created_at: chrono::DateTime<chrono::Utc>,
    error: Option<String>,
}

struct FilterOption {
    value: String,
    label: String,
    selected: bool,
}

#[derive(Template)]
#[template(path = "approvals_list.html")]
struct ApprovalsListTemplate {
    layout: Layout,
    approvals: Vec<ApprovalRow>,
    total: usize,
    matching: usize,
    pager: Pager,
    services: Vec<FilterOption>,
    contexts: Vec<FilterOption>,
    filtered: bool,
}

#[derive(Deserialize, Default)]
struct ListQuery {
    service: Option<String>,
    context: Option<String>,
    page: Option<i64>,
}

const PAGE_SIZE: i64 = 20;

const CONTEXTS: &[(&str, &str)] = &[
    ("manager", "As their manager"),
    ("department_head", "As department head"),
    ("delegate", "As a delegate"),
    ("group", "As an approver group member"),
    ("fallback", "Via the fallback group"),
    ("other", "Other"),
];

async fn list_mine(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(query): Query<ListQuery>,
) -> Result<Response, WebError> {
    render(&state, &user, &query, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    query: &ListQuery,
    error_for: Option<(Uuid, String)>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "approvals").await?;
    let pending = approvals_repo::list_pending_for_approver(&state.pool, user.id).await?;
    let timezone = layout.timezone.clone();

    let mut rows = Vec::with_capacity(pending.len());
    for approval in &pending {
        if let Some(row) = build_row(state, user, approval, &timezone).await? {
            rows.push(row);
        }
    }
    let total = rows.len();

    let mut services: Vec<FilterOption> = Vec::new();
    for row in &rows {
        if !services
            .iter()
            .any(|s| s.value == row.catalog_item_id.to_string())
        {
            services.push(FilterOption {
                value: row.catalog_item_id.to_string(),
                label: row.catalog_item_name.clone(),
                selected: query.service.as_deref() == Some(&row.catalog_item_id.to_string()),
            });
        }
    }
    services.sort_by(|a, b| a.label.cmp(&b.label));
    let contexts = CONTEXTS
        .iter()
        .filter(|(value, _)| rows.iter().any(|r| r.context == *value))
        .map(|(value, label)| FilterOption {
            value: value.to_string(),
            label: label.to_string(),
            selected: query.context.as_deref() == Some(*value),
        })
        .collect();

    let service_filter = query.service.as_deref().filter(|s| !s.is_empty());
    let context_filter = query.context.as_deref().filter(|s| !s.is_empty());
    let mut approvals: Vec<ApprovalRow> = rows
        .into_iter()
        .filter(|r| service_filter.is_none_or(|s| r.catalog_item_id.to_string() == s))
        .filter(|r| context_filter.is_none_or(|c| r.context == c))
        .collect();
    let mut filters = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in [("service", service_filter), ("context", context_filter)] {
        if let Some(value) = value {
            filters.append_pair(key, value);
        }
    }
    let matching = approvals.len();
    // An error is shown on its own approval, whichever page that's on.
    let page = match &error_for {
        Some((id, _)) => approvals
            .iter()
            .position(|r| r.id == *id)
            .map(|at| at as i64 / PAGE_SIZE + 1),
        None => query.page,
    };
    let pager = Pager::new(
        "/approvals",
        &filters.finish(),
        page,
        matching as i64,
        PAGE_SIZE,
    );
    approvals = approvals
        .into_iter()
        .skip(((pager.page - 1) * PAGE_SIZE) as usize)
        .take(PAGE_SIZE as usize)
        .collect();
    if let Some((id, message)) = error_for {
        for row in approvals.iter_mut().filter(|r| r.id == id) {
            row.error = Some(message.clone());
        }
    }

    Ok(html(ApprovalsListTemplate {
        layout,
        approvals,
        total,
        matching,
        pager,
        services,
        contexts,
        filtered: service_filter.is_some() || context_filter.is_some(),
    }))
}

fn display_value(value: &JsonValue) -> String {
    match value {
        JsonValue::String(s) => s.clone(),
        other => other.to_string(),
    }
}

async fn build_row(
    state: &AppState,
    user: &User,
    approval: &PendingApproval,
    timezone: &str,
) -> Result<Option<ApprovalRow>, ApiError> {
    let Some(instance) = instances::get_by_id(&state.pool, approval.workflow_instance_id).await?
    else {
        return Ok(None);
    };
    let item_name = catalog::get_by_id(&state.pool, instance.catalog_item_id)
        .await?
        .map(|i| i.name)
        .unwrap_or_else(|| "(deleted service)".to_string());
    let requester = users::get_by_id(&state.pool, instance.requester_user_id).await?;
    let requester_department = match requester.as_ref().and_then(|r| r.department_id) {
        Some(id) => departments::get_by_id(&state.pool, id)
            .await?
            .map(|d| d.name)
            .unwrap_or_default(),
        None => String::new(),
    };

    let step = match approval.chain_step_id {
        Some(id) => approval_chains::get_instance_step(&state.pool, id).await?,
        None => None,
    };
    let (context, context_label) = if approval.approver_user_id != user.id {
        let head = users::get_by_id(&state.pool, approval.approver_user_id)
            .await?
            .map(|u| u.display_name)
            .unwrap_or_default();
        ("delegate", format!("As delegate for {head}"))
    } else {
        match step.as_ref() {
            Some(s) if s.routed_via.as_deref() == Some("fallback") => (
                "fallback",
                "Via the fallback approver group (normal routing wasn't set up)".to_string(),
            ),
            Some(s) => match s.step_type {
                ApprovalStepType::Manager => ("manager", "As their manager".to_string()),
                ApprovalStepType::DepartmentHead => {
                    if s.routed_via.as_deref() == Some("parent_department") {
                        (
                            "department_head",
                            "As head of the parent department (the requester heads their own)"
                                .to_string(),
                        )
                    } else {
                        ("department_head", "As department head".to_string())
                    }
                }
                _ => (
                    "group",
                    format!(
                        "As a member of the {} group",
                        s.spec().group().unwrap_or_default()
                    ),
                ),
            },
            None => ("other", "Workflow approval step".to_string()),
        }
    };

    let definition =
        workflow_definitions::get_by_id(&state.pool, instance.workflow_definition_id).await?;
    let answers = instance
        .answers_json
        .as_object()
        .cloned()
        .unwrap_or_default();
    let labelled = definition
        .as_ref()
        .map(|d| labelled_answers(&d.graph, &answers))
        .unwrap_or_default();
    let cost_estimate = labelled
        .iter()
        .find(|a| a.field_key == "cost_estimate" || a.label.to_lowercase().contains("cost"))
        .map(|a| a.value.clone());
    let summary = if labelled.is_empty() {
        answers
            .iter()
            .map(|(k, v)| (k.clone(), display_value(v)))
            .collect()
    } else {
        labelled
            .into_iter()
            .filter(|a| a.file.is_none())
            .take(10)
            .map(|a| (a.label, a.value))
            .collect()
    };
    let prior = approval_chain::trail(&state.pool, instance.id)
        .await?
        .into_iter()
        .filter(|e| e.status.starts_with("Approved") || e.status == "Skipped")
        .map(|e| e.line(timezone))
        .collect();

    let mut conversation = Vec::new();
    for event in request_events::list_for_instance(&state.pool, instance.id).await? {
        if !event.kind.is_message() {
            continue;
        }
        let who = match event.actor_user_id {
            Some(id) => users::get_by_id(&state.pool, id).await?,
            None => None,
        };
        let title = super::requests::describe(&event, who.as_ref().map(|u| &*u.display_name));
        conversation.push((title, event.body.unwrap_or_default()));
    }

    Ok(Some(ApprovalRow {
        conversation,
        on_hold: instance.info_requested_at.is_some(),
        id: approval.id,
        instance_id: instance.id,
        catalog_item_id: instance.catalog_item_id,
        catalog_item_name: item_name,
        requester_display_name: requester
            .map(|u| u.display_name)
            .unwrap_or_else(|| "(deactivated user)".to_string()),
        requester_department,
        step_label: step
            .map(|s| s.label)
            .unwrap_or_else(|| "Approval".to_string()),
        context,
        context_label,
        summary,
        cost_estimate,
        prior,
        created_at: approval.created_at,
        error: None,
    }))
}

async fn ask(
    state: &AppState,
    user: &User,
    id: Uuid,
    question: Option<&str>,
) -> Result<Response, WebError> {
    match request_ops::request_info(state, user, id, question.unwrap_or("")).await {
        Ok(_) => Ok(Redirect::to("/approvals").into_response()),
        Err(ApiError::Unprocessable { .. }) => {
            let error = "Write what you need to know in the comment box.".to_string();
            let page = render(state, user, &ListQuery::default(), Some((id, error))).await?;
            Ok((axum::http::StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(err) => Err(err.into()),
    }
}

#[derive(Deserialize)]
struct DecideForm {
    decision: String,
    comment: Option<String>,
}

async fn decide(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<DecideForm>,
) -> Result<Response, WebError> {
    let decision = match form.decision.as_str() {
        "approve" => ApprovalDecision::Approve,
        "reject" => ApprovalDecision::Reject,
        "request_info" => return ask(&state, &user, id, form.comment.as_deref()).await,
        _ => return Err(WebError(ApiError::BadRequest("invalid decision".into()))),
    };

    let approval =
        match servcat_approvals::decide(&state.pool, id, user.id, decision, form.comment).await {
            Ok(approval) => approval,
            Err(servcat_approvals::ApprovalsError::RejectionNeedsReason) => {
                let page = render(
                    &state,
                    &user,
                    &ListQuery::default(),
                    Some((
                        id,
                        "Please give a reason for rejecting this request.".into(),
                    )),
                )
                .await?;
                return Ok((axum::http::StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
            }
            Err(err) => return Err(err.into()),
        };

    let deps = orchestrator::Deps::from_state(&state);
    orchestrator::resume_after_approval(&deps, &approval, Some(&user)).await?;

    Ok(Redirect::to("/approvals").into_response())
}

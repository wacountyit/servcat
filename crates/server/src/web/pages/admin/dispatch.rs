//! Tickets that haven't reached their target system: what went wrong, and
//! re-sending them, with a corrected target or field mapping if needed.

use std::collections::HashMap;

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use servcat_db::repositories::{audit, instances, tickets, workflow_definitions};
use servcat_model::{
    DispatchStatus, FieldMapping, NewAuditLogEntry, TargetSystem, Ticket, WorkflowDefinition,
};
use uuid::Uuid;

use crate::{
    dispatch,
    error::ApiError,
    state::AppState,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
};

use super::require_admin;

const LIST_LIMIT: i64 = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/dispatch", get(list))
        .route("/admin/dispatch/{id}", get(show))
        .route("/admin/dispatch/{id}/resend", post(resend))
}

struct Row {
    ticket: Ticket,
    request: String,
}

#[derive(Template)]
#[template(path = "admin/dispatch.html")]
struct ListTemplate {
    layout: Layout,
    admin_section: &'static str,
    failed: Vec<Row>,
    pending: Vec<Row>,
}

async fn list(State(state): State<AppState>, WebUser(user): WebUser) -> Result<Response, WebError> {
    require_admin(&user)?;
    let layout = Layout::load(&state, &user, "admin").await?;
    let (mut failed, mut pending) = (Vec::new(), Vec::new());
    for ticket in tickets::list_undelivered(&state.pool, LIST_LIMIT).await? {
        let row = Row {
            request: dispatch::describe_request(&state, &ticket).await?,
            ticket,
        };
        if row.ticket.dispatch_status == DispatchStatus::Failed {
            failed.push(row);
        } else {
            pending.push(row);
        }
    }
    Ok(html(ListTemplate {
        layout,
        admin_section: "dispatch",
        failed,
        pending,
    }))
}

struct TargetOption {
    value: &'static str,
    /// Whether this server has connection settings for it.
    configured: bool,
    selected: bool,
}

#[derive(Template)]
#[template(path = "admin/dispatch_ticket.html")]
struct TicketTemplate {
    layout: Layout,
    admin_section: &'static str,
    ticket: Ticket,
    request: String,
    workflow_name: String,
    targets: Vec<TargetOption>,
    field_mapping_json: String,
    payload: Option<String>,
    error: Option<String>,
}

async fn load(state: &AppState, id: Uuid) -> Result<(Ticket, WorkflowDefinition), ApiError> {
    let ticket = tickets::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("ticket not found".into()))?;
    let instance = instances::get_by_id(&state.pool, ticket.workflow_instance_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let definition = workflow_definitions::get_by_id(&state.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    Ok((ticket, definition))
}

async fn render(
    state: &AppState,
    user: &servcat_model::User,
    ticket: Ticket,
    definition: &WorkflowDefinition,
    submitted: Option<(&ResendForm, String)>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let (target_system, field_mapping_json, error) = match submitted {
        Some((form, error)) => (
            form.target_system.clone(),
            form.field_mapping_json.clone(),
            Some(error),
        ),
        None => (
            definition
                .target_system
                .map(|t| t.to_string())
                .unwrap_or_default(),
            mapping_json(definition),
            None,
        ),
    };
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let page = html(TicketTemplate {
        layout,
        admin_section: "dispatch",
        request: dispatch::describe_request(state, &ticket).await?,
        workflow_name: definition.name.clone(),
        targets: [
            TargetSystem::Jira,
            TargetSystem::Glpi,
            TargetSystem::Freshservice,
            TargetSystem::Webhook,
        ]
        .into_iter()
        .map(|t| TargetOption {
            value: t.as_str(),
            configured: state.connectors.get(t).is_some(),
            selected: t.as_str() == target_system,
        })
        .collect(),
        field_mapping_json,
        payload: ticket
            .rendered_payload_json
            .as_ref()
            .and_then(|p| serde_json::to_string_pretty(p).ok()),
        error,
        ticket,
    });
    Ok((status, page).into_response())
}

fn mapping_json(definition: &WorkflowDefinition) -> String {
    let Some(mapping) = &definition.field_mapping else {
        return "{}".into();
    };
    // Sorted, so the text is the same every time it's shown.
    let sorted: std::collections::BTreeMap<_, _> = mapping.iter().collect();
    serde_json::to_string_pretty(&sorted).unwrap_or_default()
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let (ticket, definition) = load(&state, id).await?;
    render(&state, &user, ticket, &definition, None).await
}

/// The list's one-click button posts none of these; the ticket page posts
/// the target and mapping, edited or not.
#[derive(Deserialize)]
struct ResendForm {
    #[serde(default)]
    target_system: String,
    #[serde(default)]
    field_mapping_json: String,
    #[serde(default)]
    save_to_workflow: bool,
    #[serde(default)]
    skip_check: bool,
}

async fn resend(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<ResendForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let (ticket, saved) = load(&state, id).await?;
    let mut definition = saved.clone();

    if !form.target_system.is_empty() {
        let parsed = form
            .target_system
            .parse::<TargetSystem>()
            .and_then(|target| {
                serde_json::from_str::<HashMap<String, String>>(&form.field_mapping_json)
                    .map(|mapping| (target, FieldMapping(mapping)))
                    .map_err(|err| format!("field mapping JSON: {err}"))
            });
        match parsed {
            Ok((target, mapping)) => {
                definition.target_system = Some(target);
                definition.field_mapping = Some(mapping);
            }
            Err(error) => {
                return render(&state, &user, ticket, &saved, Some((&form, error))).await;
            }
        }
    }

    match dispatch::resend(&state, &user, &ticket, &definition, form.skip_check).await {
        Ok(()) => {}
        Err(ApiError::BadRequest(error)) => {
            return render(&state, &user, ticket, &saved, Some((&form, error))).await;
        }
        Err(err) => return Err(err.into()),
    }

    let changed = definition.target_system != saved.target_system
        || mapping_json(&definition) != mapping_json(&saved);
    if form.save_to_workflow
        && changed
        && let (Some(target), Some(mapping)) = (definition.target_system, &definition.field_mapping)
    {
        workflow_definitions::set_ticket_mapping(&state.pool, saved.id, target, mapping).await?;
        audit::record(
            &state.pool,
            &NewAuditLogEntry {
                actor_user_id: Some(user.id),
                action: "workflow_definition.ticket_mapping.update".into(),
                entity_type: "workflow_definition".into(),
                entity_id: Some(saved.id.to_string()),
                metadata_json: Some(serde_json::json!({
                    "before": { "target_system": saved.target_system, "field_mapping": saved.field_mapping },
                    "after": { "target_system": target, "field_mapping": mapping },
                })),
            },
        )
        .await?;
    }
    Ok(Redirect::to("/admin/dispatch").into_response())
}

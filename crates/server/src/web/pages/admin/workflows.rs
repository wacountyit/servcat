//! `/admin/workflows`: every workflow, one workflow's versions, and the
//! editor for drafts.

use std::collections::{BTreeMap, HashMap};

use askama::Template;
use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value as JsonValue, json};
use servcat_connectors::target_fields;
use servcat_db::repositories::{catalog, users, workflow_definitions};
use servcat_model::{
    FieldMapping, NewWorkflowDefinition, ServiceCatalogItem, User, WorkflowDefinition,
};
use uuid::Uuid;

use super::require_admin;
use crate::{
    connections::{self, Destination, DestinationOption},
    connector_registry::TARGETS,
    error::ApiError,
    state::AppState,
    ticket_preview,
    web::{
        layout::Layout,
        render::{WebError, html},
        session::WebUser,
    },
    workflow_diff::{self, Diff},
    workflow_ops,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/workflows", get(list).post(create))
        .route("/admin/workflows/new", get(new))
        .route("/admin/workflows/preview", post(preview))
        .route("/admin/workflows/test-ticket", post(test_ticket))
        .route("/admin/workflows/{id}", get(show))
        .route("/admin/workflows/{id}/edit", get(edit_form).post(edit))
        .route("/admin/workflows/{id}/save", post(save))
        .route("/admin/workflows/{id}/publish", post(publish))
        .route("/admin/workflows/{id}/unpublish", post(unpublish))
        .route("/admin/workflows/{id}/discard", post(discard))
        .route("/admin/workflows/{id}/copy", post(copy))
}

struct Family {
    /// The version its page opens on.
    shown: WorkflowDefinition,
    draft: bool,
    archived: bool,
    services: usize,
}

#[derive(Template)]
#[template(path = "admin/workflows.html")]
struct ListTemplate {
    layout: Layout,
    admin_section: &'static str,
    workflows: Vec<Family>,
    archived: Vec<Family>,
}

async fn list(State(state): State<AppState>, WebUser(user): WebUser) -> Result<Response, WebError> {
    require_admin(&user)?;
    let layout = Layout::load(&state, &user, "admin").await?;
    let items = catalog::list(&state.pool, true).await?;
    let mut by_name: BTreeMap<String, Vec<WorkflowDefinition>> = BTreeMap::new();
    for version in workflow_definitions::list(&state.pool, false).await? {
        by_name
            .entry(version.name.to_lowercase())
            .or_default()
            .push(version);
    }
    let (archived, workflows) = by_name
        .into_values()
        .filter_map(|versions| {
            let offered = workflow_ops::offered(&versions);
            let draft = versions.iter().any(WorkflowDefinition::is_draft);
            Some(Family {
                archived: offered.is_none() && !draft,
                draft,
                services: items
                    .iter()
                    .filter(|i| versions.iter().any(|v| v.id == i.workflow_definition_id))
                    .count(),
                shown: offered.or(versions.first())?.clone(),
            })
        })
        .partition(|f| f.archived);
    Ok(html(ListTemplate {
        layout,
        admin_section: "workflows",
        workflows,
        archived,
    }))
}

struct VersionRow {
    version: WorkflowDefinition,
    published: String,
    shown: bool,
}

#[derive(Template)]
#[template(path = "admin/workflow.html")]
struct WorkflowTemplate {
    layout: Layout,
    admin_section: &'static str,
    workflow: WorkflowDefinition,
    versions: Vec<VersionRow>,
    has_draft: bool,
    destination: String,
    services: Vec<ServiceCatalogItem>,
    /// Compared with this version, if there's one to compare with.
    compared_with: Option<i32>,
    changes: Diff,
    /// What stops a draft from being published.
    problems: Vec<String>,
    message: Option<&'static str>,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
struct ShowQuery {
    done: Option<String>,
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ShowQuery>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let message = match query.done.as_deref() {
        Some("saved") => Some("Draft saved. Nobody sees it until it's published."),
        Some("published") => {
            Some("Published. New requests use this version; ones already started don't change.")
        }
        Some("archived") => Some("Archived. Publish any version to bring it back."),
        Some("discarded") => Some("Draft discarded."),
        _ => None,
    };
    render(&state, &user, id, message, None).await
}

async fn render(
    state: &AppState,
    user: &User,
    id: Uuid,
    message: Option<&'static str>,
    error: Option<ApiError>,
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "admin").await?;
    let workflow = workflow_ops::get(&state.pool, id).await?;
    let versions = workflow_definitions::versions(&state.pool, &workflow.name).await?;
    let offered = workflow_ops::offered(&versions);
    // A draft against what's offered; anything else against the version
    // before it.
    let before = offered.filter(|_| workflow.is_draft()).or_else(|| {
        versions
            .iter()
            .find(|v| v.version < workflow.version && !v.is_draft())
    });
    let changes = before
        .map(|b| workflow_diff::diff(b, &workflow))
        .unwrap_or_default();
    let code = error.as_ref().map_or(StatusCode::OK, |e| e.status_code());
    let page = html(WorkflowTemplate {
        admin_section: "workflows",
        has_draft: versions.iter().any(WorkflowDefinition::is_draft),
        destination: describe_destination(state, &workflow),
        services: workflow_ops::services_using(&state.pool, &workflow.name).await?,
        compared_with: before.map(|b| b.version),
        changes,
        problems: if workflow.is_draft() {
            workflow_ops::problems(state, user, &workflow)
        } else {
            vec![]
        },
        message,
        error: error.map(|e| e.to_string()),
        versions: versions
            .into_iter()
            .map(|version| VersionRow {
                published: version
                    .published_at
                    .map(|at| layout.format_local(&at))
                    .unwrap_or_default(),
                shown: version.id == id,
                version,
            })
            .collect(),
        workflow,
        layout,
    });
    Ok((code, page).into_response())
}

fn destination(definition: &WorkflowDefinition) -> String {
    definition
        .target_system
        .map(|target| {
            Destination {
                target,
                connector_id: definition.connector_id,
            }
            .to_string()
        })
        .unwrap_or_default()
}

fn describe_destination(state: &AppState, definition: &WorkflowDefinition) -> String {
    let value = destination(definition);
    connections::destinations(state, &value)
        .into_iter()
        .find(|d| d.selected)
        .map_or_else(|| "Nowhere yet".into(), |d| d.label)
}

/// Back to the workflow's page, saying how it went.
async fn finish(
    state: &AppState,
    user: &User,
    id: Uuid,
    result: Result<(), ApiError>,
    done: &str,
) -> Result<Response, WebError> {
    match result {
        Ok(()) => Ok(Redirect::to(&format!("/admin/workflows/{id}?done={done}")).into_response()),
        Err(err @ (ApiError::BadRequest(_) | ApiError::Conflict(_))) => {
            render(state, user, id, None, Some(err)).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn publish(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = workflow_ops::publish(&state, &user, id, None).await;
    finish(&state, &user, id, result.map(drop), "published").await
}

async fn unpublish(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = workflow_ops::archive(&state.pool, &user, id).await;
    finish(&state, &user, id, result, "archived").await
}

async fn discard(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let name = workflow_ops::get(&state.pool, id).await?.name;
    if let Err(err) = workflow_ops::discard(&state.pool, &user, id).await {
        return finish(&state, &user, id, Err(err), "").await;
    }
    let left = workflow_definitions::versions(&state.pool, &name).await?;
    Ok(match workflow_ops::offered(&left).or(left.first()) {
        Some(v) => Redirect::to(&format!("/admin/workflows/{}?done=discarded", v.id)),
        None => Redirect::to("/admin/workflows"),
    }
    .into_response())
}

#[derive(Deserialize)]
struct CopyForm {
    name: String,
}

async fn copy(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<CopyForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    match workflow_ops::copy(&state, &user, id, &form.name).await {
        Ok(copy) => Ok(Redirect::to(&format!("/admin/workflows/{}/edit", copy.id)).into_response()),
        Err(err) => finish(&state, &user, id, Err(err), "").await,
    }
}

/// Opens the workflow's draft, making one if needed.
async fn edit(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let draft = workflow_ops::edit(&state.pool, &user, id).await?;
    Ok(Redirect::to(&format!("/admin/workflows/{}/edit", draft.id)).into_response())
}

/// The editor, as submitted. `graph_json` and `field_mapping_json` are kept
/// in step with it by its scripts.
#[derive(Deserialize, Default, Clone)]
struct EditorForm {
    #[serde(default)]
    name: String,
    /// See `Destination`.
    #[serde(default)]
    target_system: String,
    #[serde(default)]
    graph_json: String,
    #[serde(default)]
    field_mapping_json: String,
    #[serde(default)]
    revision: i32,
    #[serde(default)]
    publish: bool,
    /// In place of sample answers, for a preview or test ticket.
    #[serde(default)]
    answers_json: String,
}

impl EditorForm {
    fn parse(&self) -> Result<NewWorkflowDefinition, ApiError> {
        let bad = |what: &str, err: serde_json::Error| {
            ApiError::BadRequest(format!("the {what} isn't right: {err}"))
        };
        let destination = match self.target_system.as_str() {
            "" => None,
            text => Some(text.parse::<Destination>().map_err(ApiError::BadRequest)?),
        };
        let mapping = match self.field_mapping_json.trim() {
            "" => None,
            text => Some(FieldMapping(
                serde_json::from_str::<HashMap<String, String>>(text)
                    .map_err(|err| bad("field mapping JSON", err))?,
            )),
        };
        Ok(NewWorkflowDefinition {
            name: self.name.clone(),
            graph: serde_json::from_str(&self.graph_json)
                .map_err(|err| bad("step graph JSON", err))?,
            field_mapping: mapping,
            target_system: destination.map(|d| d.target),
            connector_id: destination.and_then(|d| d.connector_id),
        })
    }

    fn answers(&self) -> Result<Option<Map<String, JsonValue>>, ApiError> {
        match self.answers_json.trim() {
            "" => Ok(None),
            text => serde_json::from_str(text)
                .map(Some)
                .map_err(|err| ApiError::BadRequest(format!("the sample answers: {err}"))),
        }
    }
}

#[derive(Template)]
#[template(path = "admin/workflow_edit.html")]
struct EditorTemplate {
    layout: Layout,
    admin_section: &'static str,
    /// `None` for a workflow that hasn't been saved yet.
    id: Option<Uuid>,
    version: i32,
    form: EditorForm,
    destinations: Vec<DestinationOption>,
    /// `{"jira": [TargetField, ...], ...}`, for the mapping editor.
    target_fields_json: String,
    /// For the builder's "a specific person" approver.
    users: Vec<User>,
    error: Option<String>,
}

async fn editor(
    state: &AppState,
    user: &User,
    draft: Option<&WorkflowDefinition>,
    form: EditorForm,
    error: Option<ApiError>,
) -> Result<Response, WebError> {
    let fields: BTreeMap<&str, _> = TARGETS
        .iter()
        .map(|t| (t.as_str(), target_fields(*t)))
        .collect();
    let code = error.as_ref().map_or(StatusCode::OK, |e| e.status_code());
    let page = html(EditorTemplate {
        layout: Layout::load(state, user, "admin").await?,
        admin_section: "workflows",
        id: draft.map(|d| d.id),
        version: draft.map_or(1, |d| d.version),
        destinations: connections::destinations(state, &form.target_system),
        target_fields_json: json!(fields).to_string(),
        users: users::list(&state.pool, false).await?,
        form,
        error: error.map(|e| e.to_string()),
    });
    Ok((code, page).into_response())
}

async fn new(State(state): State<AppState>, WebUser(user): WebUser) -> Result<Response, WebError> {
    require_admin(&user)?;
    editor(&state, &user, None, EditorForm::default(), None).await
}

async fn edit_form(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let draft = workflow_ops::get(&state.pool, id).await?;
    if !draft.is_draft() {
        return Ok(Redirect::to(&format!("/admin/workflows/{id}")).into_response());
    }
    let mapping: Option<BTreeMap<_, _>> = draft.field_mapping.as_ref().map(|m| m.iter().collect());
    let pretty = |value: JsonValue| serde_json::to_string_pretty(&value).unwrap_or_default();
    let form = EditorForm {
        name: draft.name.clone(),
        target_system: destination(&draft),
        graph_json: pretty(json!(draft.graph)),
        field_mapping_json: mapping.map(|m| pretty(json!(m))).unwrap_or_default(),
        revision: draft.revision,
        ..Default::default()
    };
    editor(&state, &user, Some(&draft), form, None).await
}

fn can_retry(err: &ApiError) -> bool {
    matches!(err, ApiError::BadRequest(_) | ApiError::Conflict(_))
}

async fn create(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<EditorForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let result = match form.parse() {
        Ok(new) => workflow_ops::create(&state, &user, &new).await,
        Err(err) => Err(err),
    };
    match result {
        Ok(created) => after_saving(&state, &user, &created, form.publish).await,
        Err(err) if can_retry(&err) => editor(&state, &user, None, form, Some(err)).await,
        Err(err) => Err(err.into()),
    }
}

async fn save(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(mut form): Form<EditorForm>,
) -> Result<Response, WebError> {
    require_admin(&user)?;
    let draft = workflow_ops::get(&state.pool, id).await?;
    form.name.clone_from(&draft.name);
    let result = match form.parse() {
        Ok(new) => workflow_ops::save(&state, &user, id, form.revision, &new).await,
        Err(err) => Err(err),
    };
    match result {
        Ok(saved) => after_saving(&state, &user, &saved, form.publish).await,
        Err(err) if can_retry(&err) => editor(&state, &user, Some(&draft), form, Some(err)).await,
        Err(err) => Err(err.into()),
    }
}

async fn after_saving(
    state: &AppState,
    user: &User,
    saved: &WorkflowDefinition,
    publish: bool,
) -> Result<Response, WebError> {
    if !publish {
        return finish(state, user, saved.id, Ok(()), "saved").await;
    }
    let result = workflow_ops::publish(state, user, saved.id, Some(saved.revision)).await;
    finish(state, user, saved.id, result.map(drop), "published").await
}

/// Answers the editor's scripts: `{"error": ...}` if it didn't work.
fn answer<T: serde::Serialize>(result: Result<T, ApiError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn preview(WebUser(user): WebUser, Form(form): Form<EditorForm>) -> Response {
    let result = require_admin(&user).map_err(|err| err.0).and_then(|()| {
        ticket_preview::preview(&form.parse()?, form.answers()?, &user)
            .map_err(ApiError::BadRequest)
    });
    answer(result)
}

async fn test_ticket(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Form(form): Form<EditorForm>,
) -> Response {
    let result = async {
        require_admin(&user).map_err(|err| err.0)?;
        ticket_preview::send_test(&state, &user, &form.parse()?, form.answers()?).await
    };
    answer(result.await)
}

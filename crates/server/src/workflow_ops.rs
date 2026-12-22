//! Editing workflows. A published version never changes: editing makes a
//! draft of the next one, and publishing that moves the services using the
//! workflow over to it. Requests already started finish on the version they
//! began with.

use serde_json::json;
use servcat_db::{
    Pool,
    repositories::{catalog, workflow_definitions as repo},
};
use servcat_model::{
    FieldMapping, NewWorkflowDefinition, ServiceCatalogItem, TargetSystem, User, WorkflowDefinition,
};
use servcat_workflow_engine::check::check_graph;
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
    state::AppState,
    ticket_preview,
};

const WORKFLOW: &str = "workflow_definition";

pub fn versioned_name(definition: &WorkflowDefinition) -> String {
    format!("{} v{}", definition.name, definition.version)
}

pub async fn get(pool: &Pool, id: Uuid) -> Result<WorkflowDefinition, ApiError> {
    repo::get_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("workflow not found".into()))
}

async fn record(
    pool: &Pool,
    actor: &User,
    action: &str,
    definition: &WorkflowDefinition,
    metadata: serde_json::Value,
) -> Result<(), ApiError> {
    audit_trail::record(
        pool,
        Some(actor.id),
        &format!("workflow_definition.{action}"),
        Entity::new(WORKFLOW, definition.id, &versioned_name(definition)),
        metadata,
    )
    .await
}

fn check_connection(state: &AppState, new: &NewWorkflowDefinition) -> Result<(), ApiError> {
    let Some(id) = new.connector_id else {
        return Ok(());
    };
    match new.target_system {
        Some(target) if state.connectors.find(target, Some(id)).is_some() => Ok(()),
        _ => Err(ApiError::BadRequest(
            "that connection doesn't exist, or is for another kind of system".into(),
        )),
    }
}

/// Starts a new workflow, as a draft.
pub async fn create(
    state: &AppState,
    actor: &User,
    new: &NewWorkflowDefinition,
) -> Result<WorkflowDefinition, ApiError> {
    let pool = &state.pool;
    let new = NewWorkflowDefinition {
        name: new.name.trim().to_string(),
        ..new.clone()
    };
    if new.name.is_empty() || new.name.chars().count() > 200 {
        return Err(ApiError::BadRequest(
            "give the workflow a name of up to 200 characters".into(),
        ));
    }
    check_connection(state, &new)?;
    if !repo::versions(pool, &new.name).await?.is_empty() {
        return Err(ApiError::Conflict(format!(
            "there's already a workflow called \"{}\"; edit that one, or choose another name",
            new.name
        )));
    }
    let created = repo::create(pool, &new, actor.id).await?;
    let metadata = json!({
        "steps": created.graph.steps.len(),
        "target_system": created.target_system,
        "field_mapping": created.field_mapping,
    });
    record(pool, actor, "create", &created, metadata).await?;
    Ok(created)
}

/// The workflow's draft, made from version `id` if there isn't one.
pub async fn edit(pool: &Pool, actor: &User, id: Uuid) -> Result<WorkflowDefinition, ApiError> {
    let source = get(pool, id).await?;
    let (draft, is_new) = repo::draft_from(pool, &source, actor.id).await?;
    if is_new {
        let metadata = json!({ "copied_from": versioned_name(&source) });
        record(pool, actor, "draft", &draft, metadata).await?;
    }
    Ok(draft)
}

fn saved_meanwhile() -> ApiError {
    ApiError::Conflict(
        "someone else has saved or published this draft since you opened it. Copy anything you \
         need from here, then open it again"
            .into(),
    )
}

/// Saves a draft last seen at `revision`. The name can't change.
pub async fn save(
    state: &AppState,
    actor: &User,
    id: Uuid,
    revision: i32,
    new: &NewWorkflowDefinition,
) -> Result<WorkflowDefinition, ApiError> {
    let before = get(&state.pool, id).await?;
    check_connection(state, new)?;
    if !repo::update_draft(&state.pool, id, revision, new).await? {
        return Err(saved_meanwhile());
    }
    let after = get(&state.pool, id).await?;
    let changes = crate::workflow_diff::diff(&before, &after);
    if !changes.is_empty() {
        let metadata = json!({
            "steps": changes.steps.iter().map(|c| json!({ "step": c.step, "change": c.kind }))
                .collect::<Vec<_>>(),
            "ticket": changes.ticket,
        });
        record(&state.pool, actor, "save_draft", &after, metadata).await?;
    }
    Ok(after)
}

/// Everything that would stop version `definition` from working.
pub fn problems(state: &AppState, actor: &User, definition: &WorkflowDefinition) -> Vec<String> {
    let mut problems = check_graph(&definition.graph);
    if let Some(target) = definition.target_system {
        let draft = as_new(definition);
        if let Err(err) = ticket_preview::preview(&draft, None, actor) {
            problems.push(err);
        }
        if let Some(id) = definition.connector_id
            && let Err(err) = state.connectors.for_new(target, Some(id))
        {
            problems.push(err);
        }
    }
    problems
}

pub fn as_new(definition: &WorkflowDefinition) -> NewWorkflowDefinition {
    NewWorkflowDefinition {
        name: definition.name.clone(),
        graph: definition.graph.clone(),
        field_mapping: definition.field_mapping.clone(),
        target_system: definition.target_system,
        connector_id: definition.connector_id,
    }
}

/// Offers version `id`: a draft, or an earlier version to go back to.
/// `revision` is the draft as last seen, if that matters.
pub async fn publish(
    state: &AppState,
    actor: &User,
    id: Uuid,
    revision: Option<i32>,
) -> Result<WorkflowDefinition, ApiError> {
    let pool = &state.pool;
    let definition = get(pool, id).await?;
    if definition.is_published {
        return Ok(definition);
    }
    let problems = problems(state, actor, &definition);
    if !problems.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "it can't be published yet: {}",
            problems.join("; ")
        )));
    }
    let previous = offered(&repo::versions(pool, &definition.name).await?).cloned();
    // What was checked is what's published.
    let checked = revision.unwrap_or(definition.revision);
    if !repo::publish(pool, id, Some(checked)).await? {
        return Err(saved_meanwhile());
    }
    let published = get(pool, id).await?;
    let services = services_using(pool, &published.name).await?;
    let metadata = json!({
        "previous": previous.as_ref().map(versioned_name),
        "services": services.iter().map(|s| &s.name).collect::<Vec<_>>(),
    });
    record(pool, actor, "publish", &published, metadata).await?;
    Ok(published)
}

/// The version of a family (newest first) that's offered.
pub fn offered(versions: &[WorkflowDefinition]) -> Option<&WorkflowDefinition> {
    versions.iter().find(|v| v.is_published)
}

pub async fn services_using(pool: &Pool, name: &str) -> Result<Vec<ServiceCatalogItem>, ApiError> {
    let ids: Vec<Uuid> = repo::versions(pool, name)
        .await?
        .iter()
        .map(|v| v.id)
        .collect();
    Ok(catalog::list(pool, true)
        .await?
        .into_iter()
        .filter(|item| ids.contains(&item.workflow_definition_id))
        .collect())
}

/// Stops offering a workflow. Publishing any version brings it back.
pub async fn archive(pool: &Pool, actor: &User, id: Uuid) -> Result<(), ApiError> {
    let definition = get(pool, id).await?;
    let versions = repo::versions(pool, &definition.name).await?;
    let Some(current) = offered(&versions) else {
        return Ok(());
    };
    let services: Vec<String> = services_using(pool, &definition.name)
        .await?
        .into_iter()
        .filter(|s| s.is_active)
        .map(|s| s.name)
        .collect();
    if !services.is_empty() {
        return Err(ApiError::Conflict(format!(
            "these services use it: {}. Unpublish them first",
            services.join(", ")
        )));
    }
    repo::retire(pool, &definition.name).await?;
    record(pool, actor, "unpublish", current, json!({})).await
}

pub async fn discard(pool: &Pool, actor: &User, id: Uuid) -> Result<(), ApiError> {
    let definition = get(pool, id).await?;
    if !repo::delete_draft(pool, id).await? {
        return Err(ApiError::Conflict("only a draft can be discarded".into()));
    }
    record(pool, actor, "discard_draft", &definition, json!({})).await
}

/// A new workflow starting out the same as version `id`.
pub async fn copy(
    state: &AppState,
    actor: &User,
    id: Uuid,
    name: &str,
) -> Result<WorkflowDefinition, ApiError> {
    let source = get(&state.pool, id).await?;
    let new = NewWorkflowDefinition {
        name: name.into(),
        ..as_new(&source)
    };
    create(state, actor, &new).await
}

fn same_ticket(a: &WorkflowDefinition, b: &WorkflowDefinition) -> bool {
    let fields = |d: &WorkflowDefinition| d.field_mapping.as_ref().map(|m| m.0.clone());
    a.target_system == b.target_system && a.connector_id == b.connector_id && fields(a) == fields(b)
}

/// Corrects where version `saved` sends tickets, in place: requests already
/// started on it need the correction too. The offered version and the draft
/// get it as well if they have the same mistake.
pub async fn correct_ticket(
    pool: &Pool,
    actor: &User,
    saved: &WorkflowDefinition,
    target: TargetSystem,
    connector_id: Option<Uuid>,
    mapping: &FieldMapping,
) -> Result<(), ApiError> {
    for version in repo::versions(pool, &saved.name).await? {
        let shares_it =
            (version.is_published || version.is_draft()) && same_ticket(&version, saved);
        if version.id != saved.id && !shares_it {
            continue;
        }
        let corrected = WorkflowDefinition {
            target_system: Some(target),
            connector_id,
            field_mapping: Some(mapping.clone()),
            ..version.clone()
        };
        if same_ticket(&version, &corrected) {
            continue;
        }
        repo::set_ticket_mapping(pool, version.id, target, connector_id, mapping).await?;
        audit_trail::record_change(
            pool,
            actor.id,
            "workflow_definition.ticket_mapping.update",
            Entity::new(WORKFLOW, version.id, &versioned_name(&version)),
            &version,
            &corrected,
        )
        .await?;
    }
    Ok(())
}

//! Linked child requests: a form field with `child_service` (e.g. the
//! laptop checkbox on New Employee Account Creation) opens a separate
//! request for that service when answered yes, once the parent request has
//! cleared its own approvals. The child skips its service's questions (it
//! is pre-filled from the parent) but runs that service's full approval
//! chain -- so equipment requested on a new-hire form still goes through
//! the department-head gate rather than riding on the parent's approval.
//! A step whose approver already approved the parent is skipped.

use serde_json::{Map, Value as JsonValue, json};
use servcat_db::{
    Pool,
    repositories::{catalog, instances, workflow_definitions},
};
use servcat_model::{InstanceStatus, StepKind, User, WorkflowInstance};
use servcat_workflow_engine::{Outcome, labels::graph_fields};

use crate::{
    error::ApiError,
    orchestrator::{Deps, apply_outcome},
};

fn affirmative(value: &JsonValue) -> bool {
    match value {
        JsonValue::Bool(b) => *b,
        JsonValue::Array(items) => !items.is_empty(),
        JsonValue::String(s) => !s.is_empty(),
        _ => false,
    }
}

/// Opens the parent's child requests (once; a no-op if it already has
/// any, or is itself a child). A child that fails to start -- e.g. its
/// approval can't be routed -- is marked failed and logged; it never
/// blocks the parent.
pub async fn spawn(
    deps: &Deps<'_>,
    parent: &WorkflowInstance,
    requester: &User,
    answers: &Map<String, JsonValue>,
) -> Result<(), ApiError> {
    if parent.parent_instance_id.is_some()
        || !instances::list_children(deps.pool, parent.id)
            .await?
            .is_empty()
    {
        return Ok(());
    }
    let Some(definition) =
        workflow_definitions::get_by_id(deps.pool, parent.workflow_definition_id).await?
    else {
        return Ok(());
    };
    let parent_item_name = catalog::get_by_id(deps.pool, parent.catalog_item_id)
        .await?
        .map(|i| i.name)
        .unwrap_or_default();

    for field in graph_fields(&definition.graph) {
        let Some(slug) = &field.child_service else {
            continue;
        };
        if !answers.get(&field.field_key).is_some_and(affirmative) {
            continue;
        }
        let Some(item) = catalog::get_by_slug(deps.pool, slug)
            .await?
            .filter(|i| i.is_active)
        else {
            tracing::warn!(slug = %slug, "child request's service is missing or inactive; not opened");
            continue;
        };
        let Some(child_definition) =
            workflow_definitions::get_by_id(deps.pool, item.workflow_definition_id).await?
        else {
            continue;
        };
        let Some(submit_step) = child_definition
            .graph
            .steps
            .iter()
            .find(|s| matches!(s.kind, StepKind::SubmitTicket { .. }))
            .map(|s| s.id.clone())
        else {
            tracing::warn!(slug = %slug, "child request's workflow never submits a ticket; not opened");
            continue;
        };

        let child = instances::create(
            deps.pool,
            child_definition.id,
            item.id,
            requester.id,
            &submit_step,
            None,
        )
        .await?;
        instances::set_parent(deps.pool, child.id, parent.id).await?;
        // Even if it can't be started, so staff see it among the rest.
        instances::mark_submitted(deps.pool, child.id, false).await?;

        let requested_for = answers
            .get("employee_name")
            .and_then(JsonValue::as_str)
            .unwrap_or(&requester.display_name);
        let mut child_answers = Map::new();
        child_answers.insert("Requested for".into(), json!(requested_for));
        child_answers.insert("Item".into(), json!(field.label));
        child_answers.insert(
            "Parent request".into(),
            json!(format!("{parent_item_name} ({})", parent.id)),
        );
        instances::set_answers(
            deps.pool,
            child.id,
            &JsonValue::Object(child_answers.clone()),
        )
        .await?;

        let child_instance = instances::get_by_id(deps.pool, child.id)
            .await?
            .ok_or(ApiError::Internal)?;
        let result = Box::pin(apply_outcome(
            deps,
            &child_definition,
            child_instance.id,
            requester.id,
            child_answers.clone(),
            submit_step.clone(),
            Outcome::ReadyToSubmitTicket,
        ))
        .await;
        if let Err(err) = result {
            tracing::error!(
                parent_id = %parent.id,
                child_id = %child.id,
                error = %err,
                "child request could not be started"
            );
            instances::save_progress(
                deps.pool,
                child.id,
                &submit_step,
                &JsonValue::Object(child_answers),
                InstanceStatus::Failed,
            )
            .await?;
        }
    }
    Ok(())
}

/// "New Computer Request -- Computer, laptop: Pending approval (request …)"
/// lines for the parent's ticket.
pub async fn summary_lines(pool: &Pool, parent_id: uuid::Uuid) -> Result<Vec<String>, ApiError> {
    let mut lines = Vec::new();
    for child in instances::list_children(pool, parent_id).await? {
        let item_name = catalog::get_by_id(pool, child.catalog_item_id)
            .await?
            .map(|i| i.name)
            .unwrap_or_default();
        let what = child
            .answers_json
            .get("Item")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let status = match child.status {
            InstanceStatus::AwaitingApproval => "Pending approval".to_string(),
            other => other.label().to_string(),
        };
        lines.push(format!(
            "{item_name} -- {what}: {status} (request {})",
            child.id
        ));
    }
    Ok(lines)
}

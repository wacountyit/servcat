//! Wires the pure `workflow-engine` interpreter to the side effects it
//! triggers: persisting instance progress, resolving and notifying
//! approvers, and rendering + queueing tickets (`dispatch` delivers them). This
//! is the "glue" layer the engine itself deliberately stays free of.

use serde_json::{Map, Value as JsonValue};
use servcat_approvals::ApprovalNotifier;
use servcat_connectors::{
    TemplateContext, field_mapping::references_ticket_text, render_field_mapping, ticket_body,
};
use servcat_db::{
    Pool,
    repositories::{
        catalog, checklists, instances, intake_uploads,
        request_events::{self, NewEvent},
        tickets as tickets_repo, users, workflow_definitions,
    },
};
use servcat_model::{
    ApprovalDecision, ApprovalStatus, DispatchStatus, EndOutcome, FileAnswer, FormField, InputType,
    InstanceStatus, PendingApproval, RequestEventKind, SelfHelpAttestation, SelfHelpRecord,
    StepKind, TargetSystem, TicketProgress, User, WorkflowDefinition, WorkflowInstance,
};
use servcat_workflow_engine::{self as engine, Outcome};
use uuid::Uuid;

use crate::{
    approval_chain, child_requests, connector_registry::ConnectorRegistry, error::ApiError,
    self_help, state::AppState, ticket_text,
};

/// The handles every orchestration step needs. Bundled so call signatures
/// stay readable as the number of collaborators grows.
pub struct Deps<'a> {
    pub pool: &'a Pool,
    pub notifier: &'a dyn ApprovalNotifier,
    pub connectors: &'a ConnectorRegistry,
    /// Wakes the dispatch worker when a ticket is queued.
    pub dispatch_wake: &'a tokio::sync::Notify,
    /// For absolute links in ticket bodies (e.g. to an attached file);
    /// relative paths are used when unset.
    pub app_base_url: Option<&'a str>,
}

impl<'a> Deps<'a> {
    pub fn from_state(state: &'a AppState) -> Self {
        Self {
            pool: &state.pool,
            notifier: state.notifier.as_ref(),
            connectors: &state.connectors,
            dispatch_wake: &state.dispatch_wake,
            app_base_url: state.config.app_base_url.as_deref(),
        }
    }
}

/// A double click or an expired approval can act on a request that has
/// already been submitted or closed; the repository refuses to write then.
fn moved_on() -> ApiError {
    ApiError::Conflict("this request has already been submitted or closed".into())
}

fn answers_map(value: &JsonValue) -> Map<String, JsonValue> {
    value.as_object().cloned().unwrap_or_default()
}

/// Starts a request for `catalog_item_id`. For a gated `troubleshooting`
/// item, `self_help` must get past `self_help::evaluate` (or this fails
/// with 422 before anything is created); it's ignored for every other item.
pub async fn start_instance(
    deps: &Deps<'_>,
    catalog_item_id: Uuid,
    requester: &User,
    self_help: Option<&SelfHelpAttestation>,
) -> Result<WorkflowInstance, ApiError> {
    start_instance_inner(deps, catalog_item_id, requester, self_help)
        .await
        .map_err(|e| e.for_viewer(requester))
}

async fn start_instance_inner(
    deps: &Deps<'_>,
    catalog_item_id: Uuid,
    requester: &User,
    self_help: Option<&SelfHelpAttestation>,
) -> Result<WorkflowInstance, ApiError> {
    let item = catalog::get_by_id(deps.pool, catalog_item_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("service catalog item not found".into()))?;
    if !item.is_active {
        return Err(ApiError::Conflict(
            "this service is not currently offered".into(),
        ));
    }

    let checklist = checklists::get_for_service(deps.pool, item.id).await?;
    let gate = match self_help::gating_checklist(&item, checklist.as_ref()) {
        Some(checklist) => Some((checklist, self_help::evaluate(checklist, self_help)?)),
        None => None,
    };

    let definition = workflow_definitions::get_by_id(deps.pool, item.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;

    let (step_id, outcome) = engine::start(&definition.graph)?;
    let self_help_json = gate
        .as_ref()
        .map(|(_, (record, _))| serde_json::to_value(record).expect("SelfHelpRecord serializes"));
    let instance = instances::create(
        deps.pool,
        definition.id,
        item.id,
        requester.id,
        &step_id,
        self_help_json.as_ref(),
    )
    .await?;

    if let Some((checklist, (record, event))) = &gate {
        checklists::record_event(
            deps.pool,
            item.id,
            requester.id,
            record.checklist_version,
            *event,
        )
        .await?;
        checklists::delete_draft(deps.pool, requester.id, checklist.checklist.id).await?;
    }

    apply_outcome(
        deps,
        &definition,
        instance.id,
        requester.id,
        answers_map(&instance.answers_json),
        step_id,
        outcome,
    )
    .await
}

/// The instance and its definition, if `requester` may answer it right
/// now -- shared by `submit_answer` and `submit_group`.
async fn load_for_input(
    deps: &Deps<'_>,
    instance_id: Uuid,
    requester: &User,
) -> Result<(WorkflowInstance, WorkflowDefinition), ApiError> {
    let instance = instances::get_by_id(deps.pool, instance_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;
    if instance.requester_user_id != requester.id {
        return Err(ApiError::Forbidden);
    }
    if instance.status != InstanceStatus::InProgress {
        return Err(ApiError::Conflict(
            "this request is not currently awaiting input".into(),
        ));
    }

    let definition = workflow_definitions::get_by_id(deps.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    Ok((instance, definition))
}

pub async fn submit_answer(
    deps: &Deps<'_>,
    instance_id: Uuid,
    requester: &User,
    field_key: &str,
    value: JsonValue,
) -> Result<WorkflowInstance, ApiError> {
    submit_answer_inner(deps, instance_id, requester, field_key, value)
        .await
        .map_err(|e| e.for_viewer(requester))
}

async fn submit_answer_inner(
    deps: &Deps<'_>,
    instance_id: Uuid,
    requester: &User,
    field_key: &str,
    value: JsonValue,
) -> Result<WorkflowInstance, ApiError> {
    let (instance, definition) = load_for_input(deps, instance_id, requester).await?;

    let mut submitted = Map::new();
    submitted.insert(field_key.to_string(), value);
    let mut submitted = resolve_file_answers(
        deps.pool,
        instance.id,
        &current_fields(&definition, &instance.current_step_id),
        submitted,
    )
    .await?;
    let value = submitted.remove(field_key).unwrap_or(JsonValue::Null);

    let mut answers = answers_map(&instance.answers_json);
    let (step_id, outcome) = engine::submit_answer(
        &definition.graph,
        &instance.current_step_id,
        &mut answers,
        field_key,
        value,
    )?;

    apply_outcome(
        deps,
        &definition,
        instance.id,
        requester.id,
        answers,
        step_id,
        outcome,
    )
    .await
}

pub async fn submit_group(
    deps: &Deps<'_>,
    instance_id: Uuid,
    requester: &User,
    values: Map<String, JsonValue>,
) -> Result<WorkflowInstance, ApiError> {
    submit_group_inner(deps, instance_id, requester, values)
        .await
        .map_err(|e| e.for_viewer(requester))
}

async fn submit_group_inner(
    deps: &Deps<'_>,
    instance_id: Uuid,
    requester: &User,
    values: Map<String, JsonValue>,
) -> Result<WorkflowInstance, ApiError> {
    let (instance, definition) = load_for_input(deps, instance_id, requester).await?;

    let values = resolve_file_answers(
        deps.pool,
        instance.id,
        &current_fields(&definition, &instance.current_step_id),
        values,
    )
    .await?;

    let mut answers = answers_map(&instance.answers_json);
    let (step_id, outcome) = engine::submit_group(
        &definition.graph,
        &instance.current_step_id,
        &mut answers,
        &values,
    )?;

    apply_outcome(
        deps,
        &definition,
        instance.id,
        requester.id,
        answers,
        step_id,
        outcome,
    )
    .await
}

/// The fields the instance's current step asks for (one for a `Question`,
/// several for a `Group`, none otherwise).
pub fn current_fields(definition: &WorkflowDefinition, step_id: &str) -> Vec<FormField> {
    match definition.graph.step(step_id).map(|s| (&s.label, &s.kind)) {
        Some((
            label,
            StepKind::Question {
                field_key,
                input_type,
                required,
                options,
                ..
            },
        )) => vec![engine::labels::question_as_field(
            field_key,
            label,
            *input_type,
            *required,
            options,
        )],
        Some((_, StepKind::Group { fields, .. })) => fields.clone(),
        _ => Vec::new(),
    }
}

/// Replaces each `File` field's submitted value -- an upload id, as a bare
/// string or `{"upload_id": ...}` -- with the `FileAnswer` built from that
/// upload's own `intake_uploads` row. The client never gets to assert a
/// file's name, type, or size, and can only reference an upload made for
/// this same instance and field.
async fn resolve_file_answers(
    pool: &servcat_db::Pool,
    instance_id: Uuid,
    fields: &[FormField],
    mut values: Map<String, JsonValue>,
) -> Result<Map<String, JsonValue>, ApiError> {
    for field in fields.iter().filter(|f| f.input_type == InputType::File) {
        let Some(raw) = values.get(&field.field_key) else {
            continue;
        };
        let upload_id = match raw {
            JsonValue::String(s) if s.is_empty() => None,
            JsonValue::String(s) => Some(s.as_str()),
            JsonValue::Object(obj) => obj.get("upload_id").and_then(JsonValue::as_str),
            _ => None,
        };
        let resolved = match upload_id.map(Uuid::parse_str) {
            None => JsonValue::Null,
            Some(Ok(id)) => match intake_uploads::get_by_id(pool, id).await? {
                Some(upload)
                    if upload.workflow_instance_id == instance_id
                        && upload.field_key == field.field_key =>
                {
                    serde_json::to_value(FileAnswer {
                        upload_id: upload.id,
                        filename: upload.original_filename,
                        content_type: upload.content_type,
                        size_bytes: upload.size_bytes.max(0) as u64,
                    })
                    .expect("FileAnswer always serializes")
                }
                _ => return Err(unknown_upload(&field.field_key)),
            },
            Some(Err(_)) => return Err(unknown_upload(&field.field_key)),
        };
        values.insert(field.field_key.clone(), resolved);
    }
    Ok(values)
}

fn unknown_upload(field_key: &str) -> ApiError {
    ApiError::Unprocessable {
        message: "some answers need fixing before this request can continue".into(),
        field_errors: vec![engine::FieldError {
            field_key: field_key.to_string(),
            message: "refers to a file that wasn't uploaded for this request".into(),
        }],
    }
}

/// Resumes a request after one of its approvals was decided (by a person,
/// via the approvals API/UI, or by the expiry poller timing out a legacy
/// approval). A chain approval moves the request's approval chain on; a
/// legacy `WaitForApproval` approval resumes the workflow graph down
/// `on_approve`/`on_reject`. Either way a rejection ends the request and
/// tells the requester why. `actor` is whoever acted, for error detail.
pub async fn resume_after_approval(
    deps: &Deps<'_>,
    approval: &PendingApproval,
    actor: Option<&User>,
) -> Result<WorkflowInstance, ApiError> {
    let result = resume_after_approval_inner(deps, approval).await;
    match actor {
        Some(actor) => result.map_err(|e| e.for_viewer(actor)),
        None => result,
    }
}

async fn resume_after_approval_inner(
    deps: &Deps<'_>,
    approval: &PendingApproval,
) -> Result<WorkflowInstance, ApiError> {
    let instance = instances::get_by_id(deps.pool, approval.workflow_instance_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let definition = workflow_definitions::get_by_id(deps.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let answers = answers_map(&instance.answers_json);
    // Withdrawn between the decision and now.
    if instance.status != InstanceStatus::AwaitingApproval {
        return Err(moved_on());
    }
    instances::clear_info_request(deps.pool, instance.id).await?;
    let decided = NewEvent {
        actor: (approval.status != ApprovalStatus::Expired).then(|| {
            approval
                .decided_by_user_id
                .unwrap_or(approval.approver_user_id)
        }),
        body: approval
            .comment
            .as_deref()
            .filter(|_| approval.status != ApprovalStatus::Expired),
        ..NewEvent::new(RequestEventKind::Rejected)
    };

    if approval.chain_step_id.is_some() {
        let label = step_label(deps, approval).await?;
        let decided = NewEvent {
            kind: if approval.status == ApprovalStatus::Approved {
                RequestEventKind::StepApproved
            } else {
                RequestEventKind::Rejected
            },
            detail: Some(&label),
            ..decided
        };
        request_events::add_or_log(deps.pool, instance.id, &decided).await;
        let requester = users::get_by_id(deps.pool, instance.requester_user_id)
            .await?
            .ok_or(ApiError::Internal)?;
        return match approval_chain::on_decided(deps, approval, &instance, &requester).await? {
            approval_chain::Decided::Continue => Ok(instance),
            approval_chain::Decided::Rejected => {
                approval_chain::notify_rejection(deps, &instance, approval, &label).await?;
                instances::save_progress(
                    deps.pool,
                    instance.id,
                    &instance.current_step_id,
                    &instance.answers_json,
                    InstanceStatus::Rejected,
                )
                .await?
                .ok_or_else(moved_on)
            }
            approval_chain::Decided::Complete => {
                let approved = NewEvent {
                    email: true,
                    ..NewEvent::new(RequestEventKind::Approved)
                };
                request_events::add_or_log(deps.pool, instance.id, &approved).await;
                apply_outcome(
                    deps,
                    &definition,
                    instance.id,
                    instance.requester_user_id,
                    answers,
                    instance.current_step_id.clone(),
                    Outcome::ReadyToSubmitTicket,
                )
                .await
            }
        };
    }

    let decision = match approval.status {
        ApprovalStatus::Approved => ApprovalDecision::Approve,
        _ => ApprovalDecision::Reject,
    };
    if approval.status == ApprovalStatus::Rejected {
        approval_chain::notify_rejection(deps, &instance, approval, "approval").await?;
    }
    let (next_step_id, outcome) =
        engine::resume_after_approval(&definition.graph, &approval.step_id, &answers, decision)?;
    let approved = approval.status == ApprovalStatus::Approved;
    let decided = NewEvent {
        kind: match (approved, &outcome) {
            (true, Outcome::AwaitingApproval { .. }) => RequestEventKind::StepApproved,
            (true, _) => RequestEventKind::Approved,
            (false, _) => RequestEventKind::Rejected,
        },
        email: approved && !matches!(outcome, Outcome::AwaitingApproval { .. }),
        ..decided
    };
    request_events::add_or_log(deps.pool, instance.id, &decided).await;

    apply_outcome(
        deps,
        &definition,
        instance.id,
        instance.requester_user_id,
        answers,
        next_step_id,
        outcome,
    )
    .await
}

async fn step_label(deps: &Deps<'_>, approval: &PendingApproval) -> Result<String, ApiError> {
    Ok(match approval.chain_step_id {
        Some(id) => servcat_db::repositories::approval_chains::get_instance_step(deps.pool, id)
            .await?
            .map(|s| s.label.to_lowercase())
            .unwrap_or_else(|| "approval".into()),
        None => "approval".into(),
    })
}

/// Performs whatever side effect `outcome` implies and saves where that
/// leaves the request. `step_id` is the step `outcome` was produced for/at.
pub(crate) async fn apply_outcome(
    deps: &Deps<'_>,
    definition: &WorkflowDefinition,
    instance_id: Uuid,
    requester_user_id: Uuid,
    answers: Map<String, JsonValue>,
    step_id: String,
    outcome: Outcome,
) -> Result<WorkflowInstance, ApiError> {
    match outcome {
        Outcome::AwaitingAnswer { .. } | Outcome::AwaitingAnswers { .. } => {
            instances::save_progress(
                deps.pool,
                instance_id,
                &step_id,
                &JsonValue::Object(answers),
                InstanceStatus::InProgress,
            )
            .await?
            .ok_or_else(moved_on)
        }

        Outcome::AwaitingApproval {
            resolution,
            timeout_seconds,
        } => {
            let requester = users::get_by_id(deps.pool, requester_user_id)
                .await?
                .ok_or(ApiError::Internal)?;
            if let Err(err) = servcat_approvals::create_for_instance(
                deps.pool,
                deps.notifier,
                instance_id,
                &step_id,
                &requester,
                &resolution,
                timeout_seconds,
            )
            .await
            {
                let settings = servcat_db::repositories::org_settings::get(deps.pool).await?;
                return Err(approval_chain::routing_error(err, &settings, &requester));
            }
            instances::mark_submitted(deps.pool, instance_id, true).await?;

            instances::save_progress(
                deps.pool,
                instance_id,
                &step_id,
                &JsonValue::Object(answers),
                InstanceStatus::AwaitingApproval,
            )
            .await?
            .ok_or_else(moved_on)
        }

        Outcome::ReadyToSubmitTicket => {
            // The service's approval chain (if any) gates the ticket:
            // nothing reaches IT until every step has passed.
            let Some(instance) = instances::save_progress(
                deps.pool,
                instance_id,
                &step_id,
                &JsonValue::Object(answers.clone()),
                InstanceStatus::InProgress,
            )
            .await?
            else {
                return current(deps, instance_id).await;
            };
            let requester = users::get_by_id(deps.pool, requester_user_id)
                .await?
                .ok_or(ApiError::Internal)?;
            let waiting = match approval_chain::gate(deps, &instance, &requester).await? {
                approval_chain::Gate::Proceed => None,
                approval_chain::Gate::Awaiting => Some(InstanceStatus::AwaitingApproval),
                approval_chain::Gate::Rejected => Some(InstanceStatus::Rejected),
            };
            instances::mark_submitted(deps.pool, instance_id, true).await?;
            if let Some(status) = waiting {
                return instances::save_progress(
                    deps.pool,
                    instance_id,
                    &step_id,
                    &JsonValue::Object(answers),
                    status,
                )
                .await?
                .ok_or_else(moved_on);
            }
            child_requests::spawn(deps, &instance, &requester, &answers).await?;
            queue_ticket(deps, definition, instance_id, &step_id, &answers).await
        }

        Outcome::Finished {
            outcome: end_outcome,
        } => {
            let status = end_status(deps, instance_id, end_outcome).await?;
            if status == InstanceStatus::Completed {
                instances::mark_submitted(deps.pool, instance_id, true).await?;
            }
            instances::save_progress(
                deps.pool,
                instance_id,
                &step_id,
                &JsonValue::Object(answers),
                status,
            )
            .await?
            .ok_or_else(moved_on)
        }
    }
}

async fn current(deps: &Deps<'_>, instance_id: Uuid) -> Result<WorkflowInstance, ApiError> {
    instances::get_by_id(deps.pool, instance_id)
        .await?
        .ok_or(ApiError::Internal)
}

/// Queues the request's ticket for `dispatch` to deliver. A ticket that
/// can't be prepared is recorded as failed for an admin to fix, not
/// returned as an error: the person clicking (often an approver) did
/// nothing wrong and can't act on it.
async fn queue_ticket(
    deps: &Deps<'_>,
    definition: &WorkflowDefinition,
    instance_id: Uuid,
    step_id: &str,
    answers: &Map<String, JsonValue>,
) -> Result<WorkflowInstance, ApiError> {
    let prepared = prepare_ticket(deps, definition, instance_id).await?;
    if let Err(error) = &prepared {
        tracing::error!(%instance_id, workflow_definition_id = %definition.id, %error, "ticket could not be prepared");
    }
    let ticket_id = Uuid::new_v4();
    let queued = tickets_repo::queue(
        deps.pool,
        ticket_id,
        instance_id,
        step_id,
        &JsonValue::Object(answers.clone()),
        match &prepared {
            Ok((target, payload)) => Ok((*target, payload)),
            Err(error) => Err(error),
        },
    )
    .await?;
    if queued {
        deps.dispatch_wake.notify_one();
        if let Err(error) = &prepared {
            crate::dispatch::record_outcome(
                deps.pool,
                "ticket.failed",
                ticket_id,
                serde_json::json!({ "request_id": instance_id, "error": error }),
            )
            .await;
        }
    }
    current(deps, instance_id).await
}

/// Moves a request past its `SubmitTicket` step once the ticket is out.
pub async fn resume_after_dispatch(deps: &Deps<'_>, instance_id: Uuid) -> Result<(), ApiError> {
    let instance = current(deps, instance_id).await?;
    if instance.status != InstanceStatus::Submitting {
        return Ok(());
    }
    let definition = workflow_definitions::get_by_id(deps.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let answers = answers_map(&instance.answers_json);
    let (step_id, outcome) = engine::resume_after_ticket_dispatch(
        &definition.graph,
        &instance.current_step_id,
        &answers,
    )?;
    let status = match &outcome {
        Outcome::Finished { outcome } => end_status(deps, instance.id, *outcome).await?,
        _ => InstanceStatus::InProgress,
    };
    let moved = instances::finish_submitting(deps.pool, instance.id, &step_id, status).await?;
    if moved && status == InstanceStatus::InProgress {
        apply_outcome(
            deps,
            &definition,
            instance.id,
            instance.requester_user_id,
            answers,
            step_id,
            outcome,
        )
        .await?;
    }
    Ok(())
}

/// Picks a request back up at the `SubmitTicket` step it stalled on (see
/// `instances::list_ready_without_ticket`).
pub async fn resume_ready(deps: &Deps<'_>, instance: &WorkflowInstance) -> Result<(), ApiError> {
    let definition = workflow_definitions::get_by_id(deps.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    apply_outcome(
        deps,
        &definition,
        instance.id,
        instance.requester_user_id,
        answers_map(&instance.answers_json),
        instance.current_step_id.clone(),
        Outcome::ReadyToSubmitTicket,
    )
    .await?;
    Ok(())
}

/// Where a request stands once its workflow ends. One whose ticket can be
/// followed isn't finished: it's wherever IT has got to.
async fn end_status(
    deps: &Deps<'_>,
    instance_id: Uuid,
    outcome: EndOutcome,
) -> Result<InstanceStatus, ApiError> {
    Ok(match outcome {
        EndOutcome::Completed => tickets_repo::get_by_instance_id(deps.pool, instance_id)
            .await?
            .filter(|t| {
                t.dispatch_status == DispatchStatus::Sent
                    && t.target_system
                        .is_some_and(|target| deps.connectors.follows_status(target))
            })
            .map_or(InstanceStatus::Completed, |t| {
                t.progress
                    .unwrap_or(TicketProgress::Submitted)
                    .instance_status()
            }),
        EndOutcome::Rejected => InstanceStatus::Rejected,
        EndOutcome::Cancelled => InstanceStatus::Cancelled,
    })
}

/// Tera reports only "failed to render" at the top; the useful part (which
/// variable, which line) is in the causes.
fn with_causes(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut cause = err.source();
    while let Some(err) = cause {
        let text = err.to_string();
        if !out.contains(&text) {
            out.push_str(&format!(": {text}"));
        }
        cause = err.source();
    }
    out
}

/// Renders a request's ticket from its saved answers. The inner `Err` is a
/// configuration problem, worded for an admin.
pub async fn prepare_ticket(
    deps: &Deps<'_>,
    definition: &WorkflowDefinition,
    instance_id: Uuid,
) -> Result<Result<(TargetSystem, JsonValue), String>, ApiError> {
    let Some(target_system) = definition.target_system else {
        return Ok(Err(format!(
            "workflow \"{}\" has no target system set",
            definition.name
        )));
    };
    let Some(mapping) = definition.field_mapping.as_ref() else {
        return Ok(Err(format!(
            "workflow \"{}\" has no field mapping set",
            definition.name
        )));
    };
    if deps.connectors.get(target_system).is_none() {
        return Ok(Err(crate::dispatch::no_connector(target_system)));
    }

    let instance = current(deps, instance_id).await?;
    let answers = &answers_map(&instance.answers_json);
    let requester = users::get_by_id(deps.pool, instance.requester_user_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let item = catalog::get_by_id(deps.pool, instance.catalog_item_id)
        .await?
        .ok_or(ApiError::Internal)?;

    let self_help: Option<SelfHelpRecord> = instance
        .self_help_json
        .as_ref()
        .and_then(|json| serde_json::from_value(json.clone()).ok());
    let base_url = deps.app_base_url.unwrap_or("").trim_end_matches('/');
    let timezone = servcat_db::repositories::org_settings::get(deps.pool)
        .await?
        .timezone;
    let trail: Vec<String> = approval_chain::trail(deps.pool, instance_id)
        .await?
        .iter()
        .map(|entry| entry.line(&timezone))
        .collect();
    let children = child_requests::summary_lines(deps.pool, instance_id).await?;
    let text = ticket_text::build(
        &definition.graph,
        answers,
        self_help.as_ref(),
        &trail,
        &children,
        |file| {
            Some(format!(
                "{base_url}/requests/{instance_id}/files/{}",
                file.upload_id
            ))
        },
    );

    // Tera fails a template on an undefined variable, and an optional
    // field left blank (or hidden by its `show_if`) isn't stored at all --
    // so give every field the workflow asks a blank default, rather than
    // failing dispatch over `{{ answers.notes }}`.
    let mut template_answers = answers.clone();
    for field in engine::labels::graph_fields(&definition.graph) {
        template_answers
            .entry(field.field_key)
            .or_insert_with(|| JsonValue::String(String::new()));
    }

    let context = TemplateContext::new(
        &JsonValue::Object(template_answers),
        &requester.email,
        &requester.display_name,
        &instance_id.to_string(),
        &item.name,
    )
    .with_ticket_text(&text.answers_text, &text.self_help_text, &text.body);
    let mut payload = match render_field_mapping(mapping, &context) {
        Ok(payload) => payload,
        Err(err) => return Ok(Err(with_causes(&err))),
    };
    // A mapping that already places the labelled text itself (via
    // `{{ ticket_body }}` etc.) is left exactly as rendered.
    let body_template = mapping.0.get(ticket_body::body_field(target_system));
    if !body_template.is_some_and(|t| references_ticket_text(t)) {
        ticket_body::append_to_payload(
            target_system,
            &mut payload,
            &text.sections,
            text.structured,
        );
    }

    Ok(Ok((target_system, payload)))
}

use std::collections::HashMap;

use askama::Template;
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value as JsonValue};
use servcat_db::repositories::{
    catalog, instances, request_events, tickets as tickets_repo, users, workflow_definitions,
};
use servcat_model::{
    FormField, InputType, InstanceStatus, MAX_INTAKE_UPLOAD_BYTES, RequestEvent, RequestEventKind,
    RequestSummary, StepKind, Ticket, WorkflowDefinition, WorkflowInstance,
};
use servcat_workflow_engine::{
    FieldError, labels::labelled_answers, validate::format_bytes, validate::is_visible,
};
use uuid::Uuid;

use crate::{
    error::ApiError,
    intake_files, orchestrator,
    request_ops::{self, RequestQuery},
    state::AppState,
    timezone::ago,
    web::{
        layout::Layout,
        markdown,
        paging::Pager,
        render::{WebError, html},
        session::WebUser,
    },
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/requests", get(list_mine))
        .route("/requests/{id}", get(show))
        .route(
            "/requests/{id}/answer",
            post(submit_answer).layer(DefaultBodyLimit::max(
                intake_files::MAX_UPLOAD_REQUEST_BYTES,
            )),
        )
        .route("/requests/{id}/files/{upload_id}", get(download_file))
        .route("/requests/{id}/comments", post(comment))
        .route("/requests/{id}/withdraw", post(withdraw))
        .route("/requests/{id}/hold", post(hold))
}

const PAGE_SIZE: i64 = 25;

#[derive(Template)]
#[template(path = "requests_list.html")]
struct RequestsListTemplate {
    layout: Layout,
    rows: Vec<RequestRow>,
    pager: Pager,
    filtered: bool,
    query: RequestQuery,
    states: Vec<Choice>,
}

struct RequestRow {
    request: RequestSummary,
    last_activity: String,
}

#[derive(Deserialize)]
pub struct PageQuery {
    pub page: Option<i64>,
}

/// Set after a redirect back from saving something.
#[derive(Deserialize)]
pub struct SavedQuery {
    pub saved: Option<String>,
}

pub struct Choice {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

impl Choice {
    pub fn new(value: String, label: String, current: &str) -> Self {
        Choice {
            selected: value == current,
            value,
            label,
        }
    }
}

/// The states a list can be filtered by, with `renamed`'s label replaced.
pub fn state_choices(current: &str, renamed: &str, label: &str) -> Vec<Choice> {
    let groups = [
        ("open", "All open"),
        ("finished", "All finished"),
        ("needs_reply", "Waiting on requester"),
    ];
    groups
        .into_iter()
        .chain(InstanceStatus::ALL.iter().map(|s| (s.as_str(), s.label())))
        .map(|(value, usual)| {
            let label = if value == renamed { label } else { usual };
            Choice::new(value.into(), label.into(), current)
        })
        .collect()
}

async fn list_mine(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Query(PageQuery { page }): Query<PageQuery>,
    Query(query): Query<RequestQuery>,
) -> Result<Response, WebError> {
    let layout = Layout::load(&state, &user, "requests").await?;
    let mut filter = query.filter(&layout.timezone)?;
    filter.requester = Some(user.id);
    let filters = query.encode();
    let total = instances::count(&state.pool, &filter).await?;
    let pager = Pager::new("/requests", &filters, page, total, PAGE_SIZE);
    let rows = instances::search(&state.pool, &filter, pager.page - 1, PAGE_SIZE)
        .await?
        .into_iter()
        .map(|request| RequestRow {
            last_activity: ago(&request.last_activity_at),
            request,
        })
        .collect();
    Ok(html(RequestsListTemplate {
        layout,
        rows,
        pager,
        filtered: !filters.is_empty(),
        states: state_choices(&query.state, "needs_reply", "Needs my reply"),
        query,
    }))
}

struct OptionView {
    dom_id: String,
    value: String,
    label: String,
    help: Option<String>,
    checked: bool,
}

/// Everything the template needs to render one input, precomputed here
/// (Askama templates can't call into the engine or look values up in a
/// map by a runtime key without awkward helpers).
struct FieldView {
    key: String,
    dom_id: String,
    label: String,
    /// Which markup to render; see `request_detail.html`.
    widget: &'static str,
    /// Add an "(optional)" hint (not required, and not already in the label).
    show_optional: bool,
    /// The HTML `required` attribute: a browser-side hint only, and left
    /// off a `show_if` follow-up, since without JS it's always shown and
    /// would otherwise block submitting when it doesn't apply.
    native_required: bool,
    help_html: Option<String>,
    options: Vec<OptionView>,
    value: String,
    yes: bool,
    no: bool,
    checked: bool,
    /// A same-step `show_if`: rendered (so it works without JS) with a hint
    /// saying when it applies, and hidden/shown live by
    /// `static/intake_form.js`.
    show_if_field: String,
    show_if_equals: String,
    show_if_hint: String,
    error: Option<String>,
    accept: String,
    file_hint: String,
    existing_upload_id: String,
    existing_upload_name: String,
}

impl FieldView {
    fn is_fieldset(&self) -> bool {
        matches!(self.widget, "yes_no" | "radio" | "choice_group")
    }
}

/// The raw strings submitted for the current step, kept to redisplay them
/// beside any validation errors.
#[derive(Default)]
struct Submitted {
    values: HashMap<String, Vec<String>>,
    /// Field key to (upload id, filename) for files already stored, so a
    /// requester fixing some other field doesn't have to attach it again.
    uploads: HashMap<String, (String, String)>,
}

impl Submitted {
    fn first(&self, key: &str) -> &str {
        self.values
            .get(key)
            .and_then(|v| v.first())
            .map(String::as_str)
            .unwrap_or("")
    }

    fn contains(&self, key: &str, value: &str) -> bool {
        self.values
            .get(key)
            .is_some_and(|v| v.iter().any(|x| x == value))
    }
}

fn widget_for(field: &FormField) -> &'static str {
    match field.input_type {
        InputType::Text => "text",
        InputType::TextArea => "textarea",
        InputType::Number => "number",
        InputType::Date => "date",
        InputType::Boolean | InputType::YesNo => "yes_no",
        InputType::Checkbox => "checkbox",
        InputType::Select => "select",
        InputType::Radio => "radio",
        InputType::CheckboxGroup => "choice_group",
        InputType::MultiSelect if field.options.is_empty() => "text",
        InputType::MultiSelect => "choice_group",
        InputType::File => "file",
    }
}

fn dom_id(key: &str) -> String {
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("f-{safe}")
}

fn build_field_views(
    fields: &[FormField],
    answers: &Map<String, JsonValue>,
    submitted: &Submitted,
    errors: &[FieldError],
) -> Vec<FieldView> {
    let same_step = |key: &str| fields.iter().any(|f| f.field_key == key);
    fields
        .iter()
        // A `show_if` on an earlier step's answer is already decided.
        .filter(|f| match &f.show_if {
            Some(show_if) if !same_step(&show_if.field) => is_visible(f, answers),
            _ => true,
        })
        .map(|field| {
            let key = field.field_key.clone();
            let dom_id = dom_id(&key);
            let options = field
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| OptionView {
                    dom_id: format!("{dom_id}-{i}"),
                    value: o.value.clone(),
                    label: o.label.clone(),
                    help: o.help_text.clone(),
                    checked: submitted.contains(&key, &o.value),
                })
                .collect();
            let (show_if_field, show_if_equals, show_if_hint) = match &field.show_if {
                Some(show_if) if same_step(&show_if.field) => {
                    let trigger = fields.iter().find(|f| f.field_key == show_if.field);
                    let trigger_label = trigger.map(|f| f.label.as_str()).unwrap_or("");
                    let answer = match &show_if.equals {
                        JsonValue::Bool(true) => "Yes".to_string(),
                        JsonValue::Bool(false) => "No".to_string(),
                        JsonValue::String(v) => trigger
                            .and_then(|f| f.options.iter().find(|o| &o.value == v))
                            .map(|o| o.label.clone())
                            .unwrap_or_else(|| v.clone()),
                        other => other.to_string(),
                    };
                    let verb = match trigger.map(|f| f.input_type) {
                        Some(InputType::Checkbox) if show_if.equals == JsonValue::Bool(true) => {
                            format!("Only needed if you checked \"{trigger_label}\".")
                        }
                        _ => format!("Only needed if \"{trigger_label}\" is {answer}."),
                    };
                    (show_if.field.clone(), show_if.equals.to_string(), verb)
                }
                _ => (String::new(), String::new(), String::new()),
            };
            let constraints = field.file.clone().unwrap_or_default();
            let (existing_upload_id, existing_upload_name) =
                submitted.uploads.get(&key).cloned().unwrap_or_default();
            FieldView {
                dom_id,
                label: field.label.clone(),
                widget: widget_for(field),
                show_optional: !field.required
                    && field.input_type != InputType::Checkbox
                    && !super::catalog::mentions_optional(&field.label),
                native_required: field.required
                    && field.input_type != InputType::Checkbox
                    && show_if_field.is_empty(),
                help_html: field
                    .help_text
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .map(markdown::to_html),
                options,
                value: submitted.first(&key).to_string(),
                yes: submitted.first(&key) == "true",
                no: submitted.first(&key) == "false",
                checked: submitted.first(&key) == "true",
                show_if_field,
                show_if_equals,
                show_if_hint,
                error: errors
                    .iter()
                    .find(|e| e.field_key == key)
                    .map(|e| e.message.clone()),
                accept: constraints.accept.join(","),
                file_hint: format!(
                    "{}, up to {}.",
                    constraints
                        .accept
                        .iter()
                        .map(|ct| ct.rsplit('/').next().unwrap_or(ct).to_uppercase())
                        .collect::<Vec<_>>()
                        .join(", "),
                    format_bytes(constraints.max_bytes.min(MAX_INTAKE_UPLOAD_BYTES))
                ),
                existing_upload_id,
                existing_upload_name,
                key,
            }
        })
        .collect()
}

struct CurrentStep {
    step_id: String,
    title: String,
    /// A one-field `Question` uses its label as the page's question, not a
    /// group title over a list.
    is_single: bool,
    fields: Vec<FieldView>,
    errors: Vec<(String, String, String)>,
}

struct AnswerRow {
    label: String,
    value: String,
    file_url: Option<String>,
}

#[derive(Template)]
#[template(path = "request_detail.html")]
struct RequestDetailTemplate {
    layout: Layout,
    instance: WorkflowInstance,
    catalog_item_name: String,
    step: Option<CurrentStep>,
    answers: Vec<AnswerRow>,
    self_help_note: Option<String>,
    /// "Department head (Pat Head)" while the request waits on a chain step.
    pending_approval: Option<String>,
    approval_trail: Vec<String>,
    child_requests: Vec<(Uuid, String)>,
    parent_request: Option<Uuid>,
    ticket: Option<Ticket>,
    /// Only populated for staff (admin/agent) -- a requester sees that
    /// dispatch failed but not the raw connector error, which can contain
    /// internal details (auth failures, target-system URLs, etc).
    ticket_error: Option<String>,
    /// "With IT", once IT has it: the ticket, and when it last changed.
    with_it: Option<WithIt>,
    /// The question an approver is waiting on the requester to answer.
    question: Option<Entry>,
    timeline: Vec<Entry>,
    is_owner: bool,
    can_comment: bool,
    can_withdraw: bool,
    /// What withdrawing will do, before it's done.
    withdraw_hint: &'static str,
    /// When it was cleared under the retention rules.
    purged: Option<String>,
    can_hold: bool,
    /// Shown to staff: why it's exempt from those.
    hold_reason: Option<String>,
}

struct WithIt {
    ticket_id: String,
    ticket_url: Option<String>,
    status: Option<String>,
    updated: String,
}

struct Entry {
    kind: &'static str,
    title: String,
    body: Option<String>,
    when: String,
    /// Shown to staff: it didn't make it onto the ticket.
    push_error: Option<String>,
}

/// What happened, in a line.
pub fn describe(event: &RequestEvent, who: Option<&str>) -> String {
    use RequestEventKind as E;
    let detail = event.detail.as_deref();
    let someone = who.unwrap_or("Someone");
    match event.kind {
        E::Submitted => "Submitted".into(),
        E::StepApproved => format!(
            "{someone} approved the {} step",
            detail.unwrap_or("approval")
        ),
        E::Approved => match who {
            Some(who) => format!("{who} approved it"),
            None => "Fully approved".into(),
        },
        E::Rejected => match (who, detail) {
            (Some(who), Some(step)) => format!("{who} turned it down at the {step} step"),
            (Some(who), None) => format!("{who} turned it down"),
            (None, _) => "Nobody decided in time".into(),
        },
        E::TicketCreated => format!("Sent to IT as ticket {}", detail.unwrap_or_default()),
        E::TicketFailed => "Couldn't be sent to IT; an administrator needs to fix it".into(),
        E::ItStatus => match detail {
            Some(status) => format!("IT moved it to \"{status}\""),
            None => "IT updated it".into(),
        },
        E::Resolved => "IT resolved it".into(),
        E::Closed => "IT closed it".into(),
        E::Reopened => "IT reopened it".into(),
        E::Cancelled => format!("{someone} withdrew it"),
        E::InfoRequested => format!("{someone} asked for more information"),
        E::InfoProvided => format!("{someone} answered"),
        E::Comment => format!("{someone} commented"),
    }
}

async fn show(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebError> {
    render_request(&state, &user, id, &Submitted::default(), &[]).await
}

async fn render_request(
    state: &AppState,
    user: &servcat_model::User,
    id: Uuid,
    submitted: &Submitted,
    errors: &[FieldError],
) -> Result<Response, WebError> {
    let layout = Layout::load(state, user, "requests").await?;
    let instance = request_ops::load(&state.pool, user, id).await?;
    let is_owner = instance.requester_user_id == user.id;
    let is_staff = user.is_staff();

    let item = catalog::get_by_id(&state.pool, instance.catalog_item_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let definition = workflow_definitions::get_by_id(&state.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let answers_map = instance
        .answers_json
        .as_object()
        .cloned()
        .unwrap_or_default();

    let step = (instance.status == InstanceStatus::InProgress && is_owner)
        .then(|| current_step(&definition, &instance, &answers_map, submitted, errors))
        .flatten();

    let answers = labelled_answers(&definition.graph, &answers_map)
        .into_iter()
        .map(|a| AnswerRow {
            file_url: a
                .file
                .as_ref()
                .map(|f| format!("/requests/{}/files/{}", instance.id, f.upload_id)),
            label: a.label,
            value: a.value,
        })
        .collect();

    let self_help_note = instance
        .self_help_json
        .as_ref()
        .and_then(|json| serde_json::from_value::<servcat_model::SelfHelpRecord>(json.clone()).ok())
        .map(|record| match record.bypass {
            Some(bypass) => format!("Self-help steps skipped: {}", bypass.label),
            None => format!(
                "Self-help steps confirmed: {} of {}",
                record.items.iter().filter(|i| i.checked).count(),
                record.items.len()
            ),
        });

    let parent_request = instance.parent_instance_id;
    let trail = crate::approval_chain::trail(&state.pool, instance.id).await?;
    let pending_approval = (instance.status == InstanceStatus::AwaitingApproval)
        .then(|| {
            trail
                .iter()
                .find(|e| e.status == "Waiting on")
                .map(|e| match &e.who {
                    Some(who) => format!("{} ({who})", e.label),
                    None => e.label.clone(),
                })
        })
        .flatten();
    let approval_trail = trail.iter().map(|e| e.line(&layout.timezone)).collect();
    let mut child_requests = Vec::new();
    for child in instances::list_children(&state.pool, instance.id).await? {
        let name = catalog::get_by_id(&state.pool, child.catalog_item_id)
            .await?
            .map(|i| i.name)
            .unwrap_or_default();
        let what = child
            .answers_json
            .get("Item")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        child_requests.push((
            child.id,
            format!("{name} -- {what}: {}", child.status.label()),
        ));
    }

    let ticket = tickets_repo::get_by_instance_id(&state.pool, instance.id).await?;
    let ticket_error = if is_staff {
        ticket.as_ref().and_then(|t| t.last_error.clone())
    } else {
        None
    };

    let events = request_events::list_for_instance(&state.pool, instance.id).await?;
    let mut names: HashMap<Uuid, String> = HashMap::new();
    let mut timeline = Vec::with_capacity(events.len());
    let mut question = None;
    for event in &events {
        if let Some(id) = event.actor_user_id
            && !names.contains_key(&id)
            && let Some(actor) = users::get_by_id(&state.pool, id).await?
        {
            names.insert(id, actor.display_name);
        }
        let who = event
            .actor_user_id
            .and_then(|id| names.get(&id))
            .map(String::as_str);
        let entry = || Entry {
            kind: event.kind.as_str(),
            title: describe(event, who),
            body: event.body.clone(),
            when: layout.format_local(&event.created_at),
            push_error: event.push_error.clone().filter(|_| is_staff),
        };
        if event.kind == RequestEventKind::InfoRequested && instance.info_requested_at.is_some() {
            question = Some(entry());
        }
        timeline.push(entry());
    }

    let with_it = ticket.as_ref().and_then(|t| {
        let ticket_id = t.external_ticket_id.clone()?;
        let updated = events
            .iter()
            .map(|e| e.created_at)
            .chain(t.external_updated_at)
            .max()
            .unwrap_or(t.created_at);
        Some(WithIt {
            ticket_id,
            ticket_url: t.external_ticket_url.clone(),
            status: t.external_status.clone(),
            updated: ago(&updated),
        })
    });
    let can_withdraw = request_ops::may_withdraw(user, &instance)
        && (instance.status.is_open() || instance.status == InstanceStatus::Failed)
        && (with_it.is_none() || request_ops::can_tell_it(state, instance.id).await?);
    let withdraw_hint = if with_it.is_some() {
        "IT will be told on the ticket that this isn't needed any more."
    } else {
        "It won't be sent to IT, and nobody will be asked to approve it."
    };

    // A queued ticket normally goes out within a second or two; reload to
    // show it. Not for one that's being retried, which could take hours.
    let can_comment = instance.submitted_at.is_some() && instance.purged_at.is_none();
    let purged = instance.purged_at.map(|at| layout.format_local(&at));
    let can_hold = user.is_admin() && instance.purged_at.is_none();
    let hold_reason = instance.hold_reason.clone().filter(|_| is_staff);
    let refresh = instance.status == InstanceStatus::Submitting
        && ticket.as_ref().is_some_and(|t| t.last_error.is_none());

    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    let mut response = (
        status,
        html(RequestDetailTemplate {
            layout,
            instance,
            catalog_item_name: item.name,
            step,
            answers,
            self_help_note,
            pending_approval,
            approval_trail,
            child_requests,
            parent_request,
            ticket,
            ticket_error,
            with_it,
            question,
            timeline,
            is_owner,
            can_comment,
            can_withdraw,
            withdraw_hint,
            purged,
            can_hold,
            hold_reason,
        }),
    )
        .into_response();
    if refresh {
        response.headers_mut().insert(
            axum::http::header::REFRESH,
            axum::http::HeaderValue::from_static("5"),
        );
    }
    Ok(response)
}

fn current_step(
    definition: &WorkflowDefinition,
    instance: &WorkflowInstance,
    answers: &Map<String, JsonValue>,
    submitted: &Submitted,
    errors: &[FieldError],
) -> Option<CurrentStep> {
    let step = definition.graph.step(&instance.current_step_id)?;
    let is_single = matches!(step.kind, StepKind::Question { .. });
    let fields = orchestrator::current_fields(definition, &step.id);
    if fields.is_empty() {
        return None;
    }
    let views = build_field_views(&fields, answers, submitted, errors);
    let summary = errors
        .iter()
        .map(|e| {
            let label = fields
                .iter()
                .find(|f| f.field_key == e.field_key)
                .map(|f| f.label.clone())
                .unwrap_or_else(|| e.field_key.clone());
            (dom_id(&e.field_key), label, e.message.clone())
        })
        .collect();
    Some(CurrentStep {
        step_id: step.id.clone(),
        title: step.label.clone(),
        is_single,
        fields: views,
        errors: summary,
    })
}

async fn submit_answer(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<Response, WebError> {
    let mut texts: HashMap<String, Vec<String>> = HashMap::new();
    let mut files: HashMap<String, (String, axum::body::Bytes)> = HashMap::new();
    let bad_form = |_| {
        WebError(ApiError::BadRequest(
            "couldn't read the submitted form".into(),
        ))
    };
    while let Some(part) = multipart.next_field().await.map_err(bad_form)? {
        let Some(name) = part.name().map(str::to_string) else {
            continue;
        };
        if let Some(filename) = part.file_name().map(str::to_string) {
            let bytes = part.bytes().await.map_err(bad_form)?;
            if !bytes.is_empty() {
                files.insert(name, (filename, bytes));
            }
        } else {
            texts
                .entry(name)
                .or_default()
                .push(part.text().await.map_err(bad_form)?);
        }
    }

    let instance = instances::get_by_id(&state.pool, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("request not found".into()))?;
    // A stale tab (or a double submit) posting answers for a step this
    // request has already moved past: just show where it is now.
    let posted_step = texts.get("step_id").and_then(|v| v.first());
    if posted_step != Some(&instance.current_step_id) {
        return Ok(Redirect::to(&format!("/requests/{id}")).into_response());
    }
    let definition = workflow_definitions::get_by_id(&state.pool, instance.workflow_definition_id)
        .await?
        .ok_or(ApiError::Internal)?;
    let fields = orchestrator::current_fields(&definition, &instance.current_step_id);
    let is_single = matches!(
        definition
            .graph
            .step(&instance.current_step_id)
            .map(|s| &s.kind),
        Some(StepKind::Question { .. })
    );

    let mut submitted = Submitted {
        values: texts.clone(),
        uploads: HashMap::new(),
    };
    let mut values = Map::new();
    let mut upload_errors = Vec::new();
    for field in &fields {
        let key = &field.field_key;
        let value = match field.input_type {
            InputType::File => {
                let upload_id = match files.remove(key) {
                    Some((filename, bytes)) => {
                        match intake_files::save(
                            &state.pool,
                            &state.uploads_dir,
                            id,
                            &user,
                            key,
                            &filename,
                            &bytes,
                        )
                        .await
                        {
                            Ok(answer) => {
                                submitted.uploads.insert(
                                    key.clone(),
                                    (answer.upload_id.to_string(), answer.filename),
                                );
                                Some(answer.upload_id.to_string())
                            }
                            Err(ApiError::Unprocessable { field_errors, .. }) => {
                                upload_errors.extend(field_errors);
                                None
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }
                    None => {
                        let previous = submitted.first(&format!("{key}__upload_id")).to_string();
                        let name = submitted.first(&format!("{key}__upload_name")).to_string();
                        (!previous.is_empty()).then(|| {
                            submitted
                                .uploads
                                .insert(key.clone(), (previous.clone(), name));
                            previous
                        })
                    }
                };
                upload_id.map(JsonValue::String)
            }
            InputType::CheckboxGroup | InputType::MultiSelect if !field.options.is_empty() => {
                Some(JsonValue::Array(
                    texts
                        .get(key)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(JsonValue::String)
                        .collect(),
                ))
            }
            _ => texts
                .get(key)
                .and_then(|v| v.first())
                .cloned()
                .map(JsonValue::String),
        };
        if let Some(value) = value {
            values.insert(key.clone(), value);
        }
    }
    if !upload_errors.is_empty() {
        return render_request(&state, &user, id, &submitted, &upload_errors).await;
    }

    let deps = orchestrator::Deps::from_state(&state);
    let result = match (is_single, fields.first()) {
        (true, Some(field)) => {
            let value = values.remove(&field.field_key).unwrap_or(JsonValue::Null);
            orchestrator::submit_answer(&deps, id, &user, &field.field_key, value).await
        }
        _ => orchestrator::submit_group(&deps, id, &user, values).await,
    };
    match result {
        Ok(_) => Ok(Redirect::to(&format!("/requests/{id}")).into_response()),
        Err(ApiError::Unprocessable { field_errors, .. }) if !field_errors.is_empty() => {
            render_request(&state, &user, id, &submitted, &field_errors).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn download_file(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path((id, upload_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, WebError> {
    let (upload, bytes) =
        intake_files::load_for_viewer(&state.pool, &state.uploads_dir, id, upload_id, &user)
            .await?;
    Ok((intake_files::response_headers(&upload), bytes).into_response())
}

#[derive(Deserialize)]
struct CommentForm {
    comment: String,
}

async fn comment(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<CommentForm>,
) -> Result<Response, WebError> {
    request_ops::comment(&state, &user, id, &form.comment).await?;
    Ok(Redirect::to(&format!("/requests/{id}#activity")).into_response())
}

#[derive(Deserialize)]
struct WithdrawForm {
    reason: Option<String>,
}

async fn withdraw(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<WithdrawForm>,
) -> Result<Response, WebError> {
    request_ops::withdraw(&state, &user, id, form.reason.as_deref()).await?;
    Ok(Redirect::to(&format!("/requests/{id}")).into_response())
}

#[derive(Deserialize)]
struct HoldForm {
    /// Missing to release it.
    reason: Option<String>,
}

async fn hold(
    State(state): State<AppState>,
    WebUser(user): WebUser,
    Path(id): Path<Uuid>,
    Form(form): Form<HoldForm>,
) -> Result<Response, WebError> {
    if !user.is_admin() {
        return Err(ApiError::Forbidden.into());
    }
    crate::retention::set_hold(&state, &user, id, form.reason.as_deref()).await?;
    Ok(Redirect::to(&format!("/requests/{id}#hold")).into_response())
}

//! Turning answers and a field mapping into a ticket: for real requests, and
//! with made-up answers so that a mapping can be tried before it's used.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value as JsonValue, json};
use servcat_connectors::{
    TemplateContext, TicketSection, field_mapping::references_ticket_text, render_field_mapping,
    target_fields, ticket_body, title_field,
};
use servcat_model::{
    FieldMapping, FileAnswer, FormField, InputType, NewWorkflowDefinition, TargetSystem, User,
    WorkflowGraph,
};
use servcat_workflow_engine::{Answers, labels::graph_fields};
use uuid::Uuid;

use crate::{
    audit_trail::{self, Entity},
    error::ApiError,
    state::AppState,
    ticket_text::{self, TicketText},
};

/// Short of the router's own limit, so there's always an answer.
const TEST_TIMEOUT: Duration = Duration::from_secs(25);

pub struct About<'a> {
    pub requester: &'a User,
    pub instance_id: &'a str,
    pub item_name: &'a str,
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

/// The ticket as it's sent. The error is worded for an admin.
pub fn render(
    target: TargetSystem,
    mapping: &FieldMapping,
    graph: &WorkflowGraph,
    answers: &Answers,
    about: &About<'_>,
    text: &TicketText,
) -> Result<JsonValue, String> {
    // Tera fails a template on an undefined variable, and an optional
    // field left blank (or hidden by its `show_if`) isn't stored at all --
    // so give every field the workflow asks a blank default, rather than
    // failing dispatch over `{{ answers.notes }}`.
    let mut template_answers = answers.clone();
    for field in graph_fields(graph) {
        template_answers
            .entry(field.field_key)
            .or_insert_with(|| JsonValue::String(String::new()));
    }
    let context = TemplateContext::new(
        &JsonValue::Object(template_answers),
        &about.requester.email,
        &about.requester.display_name,
        about.instance_id,
        about.item_name,
    )
    .with_ticket_text(&text.answers_text, &text.self_help_text, &text.body);
    let mut payload = render_field_mapping(mapping, &context).map_err(|err| with_causes(&err))?;
    // A mapping that already places the labelled text itself (via
    // `{{ ticket_body }}` etc.) is left exactly as rendered.
    let body_template = mapping.0.get(ticket_body::body_field(target));
    if !body_template.is_some_and(|t| references_ticket_text(t)) {
        ticket_body::append_to_payload(
            target,
            &mut payload,
            &text.sections,
            text.structured.clone(),
        );
    }
    Ok(payload)
}

/// Plausible answers to everything a workflow asks.
pub fn sample_answers(graph: &WorkflowGraph) -> Answers {
    graph_fields(graph)
        .into_iter()
        .map(|field| {
            let value = sample(&field);
            (field.field_key, value)
        })
        .collect()
}

fn sample(field: &FormField) -> JsonValue {
    let first = || field.options.first().map(|o| json!(o.value));
    match field.input_type {
        InputType::Text | InputType::TextArea => json!(format!("Sample: {}", field.label)),
        InputType::Number => json!(1),
        InputType::Boolean | InputType::YesNo | InputType::Checkbox => json!(true),
        InputType::Date => json!("2026-01-31"),
        InputType::Select | InputType::Radio => first().unwrap_or(json!("")),
        InputType::MultiSelect | InputType::CheckboxGroup => {
            json!(first().into_iter().collect::<Vec<_>>())
        }
        InputType::File => json!(FileAnswer {
            upload_id: Uuid::nil(),
            filename: "sample.png".into(),
            content_type: "image/png".into(),
            size_bytes: 1024,
        }),
    }
}

#[derive(Serialize)]
pub struct Preview {
    pub payload: JsonValue,
    /// Things the target will probably refuse the ticket over.
    pub warnings: Vec<String>,
    pub answers: Answers,
}

fn is_blank(payload: &JsonValue, field: &str) -> bool {
    let mut value = payload;
    for part in field.split('.') {
        value = &value[part];
    }
    value.as_str().is_none_or(|s| s.trim().is_empty())
}

/// What a draft would send. `answers` replaces some of the sample ones.
pub fn preview(
    draft: &NewWorkflowDefinition,
    answers: Option<Map<String, JsonValue>>,
    requester: &User,
) -> Result<Preview, String> {
    let target = draft
        .target_system
        .ok_or_else(|| "choose where tickets go first".to_string())?;
    let mut sample = sample_answers(&draft.graph);
    sample.extend(answers.unwrap_or_default());
    let text = ticket_text::build(&draft.graph, &sample, None, &[], &[], |_| {
        Some("(a link to the file)".into())
    });
    let mapping = draft.field_mapping.clone().unwrap_or_default();
    let about = About {
        requester,
        instance_id: "00000000-0000-0000-0000-000000000000",
        item_name: &draft.name,
    };
    let payload = render(target, &mapping, &draft.graph, &sample, &about, &text)?;
    let warnings = target_fields(target)
        .iter()
        .filter(|f| f.required && is_blank(&payload, f.name))
        .map(|f| format!("{} is required but blank", f.name))
        .collect();
    Ok(Preview {
        payload,
        warnings,
        answers: sample,
    })
}

#[derive(Serialize)]
pub struct TestTicket {
    pub ticket_id: String,
    pub url: Option<String>,
    pub connection: String,
}

/// Creates a real ticket, marked as a test, from sample answers.
pub async fn send_test(
    state: &AppState,
    actor: &User,
    draft: &NewWorkflowDefinition,
    answers: Option<Map<String, JsonValue>>,
) -> Result<TestTicket, ApiError> {
    let mut payload = preview(draft, answers, actor)
        .map_err(ApiError::BadRequest)?
        .payload;
    let target = draft
        .target_system
        .ok_or_else(|| ApiError::BadRequest("choose where tickets go first".into()))?;
    match title_field(target) {
        Some(title) => {
            let was = payload[title].as_str().unwrap_or_default();
            payload[title] = json!(format!("[ServCat test] {was}").trim_end());
        }
        None => payload["test"] = json!(true),
    }
    ticket_body::append_to_payload(
        target,
        &mut payload,
        &[TicketSection {
            heading: "This is a test".into(),
            lines: vec![format!(
                "Sent by {} from ServCat to try out a workflow. It can be deleted.",
                actor.display_name
            )],
        }],
        json!({ "test": true }),
    );

    let connection = state
        .connectors
        .for_new(target, draft.connector_id)
        .map_err(ApiError::BadRequest)?;
    let connector = connection.connector.map_err(ApiError::BadRequest)?;
    let reference = format!("servcat-test-{}", Uuid::new_v4());
    let sent = tokio::time::timeout(TEST_TIMEOUT, connector.dispatch(&payload, &reference)).await;
    let result = match sent {
        Ok(result) => result.map_err(|err| err.to_string()),
        Err(_) => Err(
            "it took too long to answer. The test ticket may still have been \
                       created"
                .into(),
        ),
    };
    audit_trail::record(
        &state.pool,
        Some(actor.id),
        "workflow_definition.test_ticket",
        Entity {
            kind: "workflow_definition",
            id: None,
            name: &draft.name,
        },
        json!({
            "target_system": target,
            "connection": connection.name,
            "external_id": result.as_ref().ok().map(|r| &r.external_ticket_id),
            "error": result.as_ref().err(),
        }),
    )
    .await?;
    let sent = result.map_err(ApiError::BadRequest)?;
    Ok(TestTicket {
        ticket_id: sent.external_ticket_id,
        url: sent.external_ticket_url,
        connection: connection.name,
    })
}

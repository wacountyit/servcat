//! Turns an instance's raw `answers` map into human-readable "Label: value"
//! lines, in the order the workflow asks them. Used for the outbound
//! ticket body (so IT reads "Needs desk phone: Yes", not a JSON blob) and
//! for the request detail page.

use serde_json::Value as JsonValue;
use servcat_model::{FileAnswer, FormField, InputType, QuestionOption, StepKind, WorkflowGraph};

use crate::{Answers, validate::format_bytes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelledAnswer {
    pub field_key: String,
    pub label: String,
    pub value: String,
    /// `(queue, task)` pairs this answer routes to other teams: the field's
    /// own `queue` when the answer is affirmative, plus the `queue` of each
    /// chosen option (see `FormField::queue`, `QuestionOption::queue`).
    pub tasks: Vec<(String, String)>,
    /// Set for a `File` answer, so a caller can link to the stored upload.
    pub file: Option<FileAnswer>,
}

/// Every answered field in graph order, followed by any answer keys the
/// graph doesn't (or no longer does) describe, labelled by their raw key.
pub fn labelled_answers(graph: &WorkflowGraph, answers: &Answers) -> Vec<LabelledAnswer> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for field in graph_fields(graph) {
        if seen.contains(&field.field_key) {
            continue;
        }
        let Some(value) = answers.get(&field.field_key) else {
            continue;
        };
        seen.push(field.field_key.clone());
        let display_value = display(&field, value);
        out.push(LabelledAnswer {
            field_key: field.field_key.clone(),
            label: field.label.clone(),
            tasks: tasks(&field, value, &display_value),
            value: display_value,
            file: (field.input_type == InputType::File)
                .then(|| serde_json::from_value(value.clone()).ok())
                .flatten(),
        });
    }

    for (key, value) in answers {
        if !seen.contains(key) {
            out.push(LabelledAnswer {
                field_key: key.clone(),
                label: key.clone(),
                value: display_untyped(value, &[]),
                tasks: Vec::new(),
                file: None,
            });
        }
    }
    out
}

/// Every field the graph can ask, in step order, with `Question` steps
/// presented as a one-field group.
pub fn graph_fields(graph: &WorkflowGraph) -> Vec<FormField> {
    graph
        .steps
        .iter()
        .flat_map(|step| match &step.kind {
            StepKind::Question {
                field_key,
                input_type,
                required,
                options,
                ..
            } => vec![question_as_field(
                field_key,
                &step.label,
                *input_type,
                *required,
                options,
            )],
            StepKind::Group { fields, .. } => fields.clone(),
            _ => vec![],
        })
        .collect()
}

/// A `Question` step's single input, in the same shape a `Group` field
/// has, so validation and rendering only need to handle `FormField`.
pub fn question_as_field(
    field_key: &str,
    label: &str,
    input_type: InputType,
    required: bool,
    options: &[QuestionOption],
) -> FormField {
    FormField {
        field_key: field_key.to_string(),
        label: label.to_string(),
        input_type,
        required,
        options: options.to_vec(),
        help_text: None,
        show_if: None,
        file: None,
        queue: None,
        child_service: None,
    }
}

fn tasks(field: &FormField, value: &JsonValue, display_value: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(queue) = &field.queue
        && is_affirmative(value)
    {
        let task = if display_value == "Yes" {
            field.label.clone()
        } else {
            format!("{}: {display_value}", field.label)
        };
        out.push((queue.clone(), task));
    }
    let chosen: Vec<&str> = match value {
        JsonValue::String(s) => vec![s.as_str()],
        JsonValue::Array(items) => items.iter().filter_map(JsonValue::as_str).collect(),
        _ => Vec::new(),
    };
    for option in &field.options {
        if let Some(queue) = &option.queue
            && chosen.contains(&option.value.as_str())
        {
            out.push((queue.clone(), format!("{}: {}", field.label, option.label)));
        }
    }
    out
}

fn is_affirmative(value: &JsonValue) -> bool {
    match value {
        JsonValue::Bool(b) => *b,
        JsonValue::Array(items) => !items.is_empty(),
        JsonValue::String(s) => !s.is_empty(),
        JsonValue::Null => false,
        _ => true,
    }
}

fn display(field: &FormField, value: &JsonValue) -> String {
    if field.input_type == InputType::File
        && let Ok(file) = serde_json::from_value::<FileAnswer>(value.clone())
    {
        return format!(
            "{} ({}, {})",
            file.filename,
            file.content_type,
            format_bytes(file.size_bytes)
        );
    }
    display_untyped(value, &field.options)
}

fn display_untyped(value: &JsonValue, options: &[QuestionOption]) -> String {
    let option_label = |v: &str| {
        options
            .iter()
            .find(|o| o.value == v)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| v.to_string())
    };
    match value {
        JsonValue::Bool(true) => "Yes".to_string(),
        JsonValue::Bool(false) => "No".to_string(),
        JsonValue::String(s) => option_label(s),
        JsonValue::Array(items) if items.is_empty() => "None".to_string(),
        JsonValue::Array(items) => items
            .iter()
            .map(|item| match item {
                JsonValue::String(s) => option_label(s),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        JsonValue::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use servcat_model::{EndOutcome, Step};

    fn graph() -> WorkflowGraph {
        let opt = |value: &str, label: &str| QuestionOption {
            value: value.into(),
            label: label.into(),
            help_text: None,
            queue: (value == "badge").then(|| "Security & Physical Access".to_string()),
        };
        WorkflowGraph {
            entry_step_id: "name".into(),
            steps: vec![
                Step {
                    id: "name".into(),
                    label: "Full name".into(),
                    kind: StepKind::Question {
                        field_key: "name".into(),
                        input_type: InputType::Text,
                        required: true,
                        options: vec![],
                        next: "needs".into(),
                    },
                },
                Step {
                    id: "needs".into(),
                    label: "What does this person need?".into(),
                    kind: StepKind::Group {
                        fields: vec![
                            FormField {
                                queue: Some("Telephone & Mobile".into()),
                                child_service: None,
                                ..question_as_field(
                                    "desk_phone",
                                    "Needs desk phone",
                                    InputType::YesNo,
                                    true,
                                    &[],
                                )
                            },
                            FormField {
                                queue: Some("Workstations & Devices".into()),
                                child_service: None,
                                ..question_as_field(
                                    "laptop",
                                    "Computer, laptop",
                                    InputType::Checkbox,
                                    false,
                                    &[],
                                )
                            },
                            question_as_field(
                                "actions",
                                "Actions",
                                InputType::CheckboxGroup,
                                false,
                                &[
                                    opt("fwd", "Forward email"),
                                    opt("badge", "Deactivate badge"),
                                ],
                            ),
                        ],
                        next: "end".into(),
                    },
                },
                Step {
                    id: "end".into(),
                    label: "Done".into(),
                    kind: StepKind::End {
                        outcome: EndOutcome::Completed,
                    },
                },
            ],
        }
    }

    #[test]
    fn labels_values_in_graph_order_with_option_labels_and_queues() {
        let answers = json!({
            "actions": ["badge", "fwd"],
            "laptop": false,
            "desk_phone": true,
            "name": "Ann Example",
            "legacy_key": 3,
        });
        let lines = labelled_answers(&graph(), answers.as_object().unwrap());
        type Row = (String, String, Vec<(String, String)>);
        let rendered: Vec<Row> = lines
            .into_iter()
            .map(|l| (l.label, l.value, l.tasks))
            .collect();
        let task = |q: &str, t: &str| vec![(q.to_string(), t.to_string())];
        assert_eq!(
            rendered,
            vec![
                ("Full name".into(), "Ann Example".into(), vec![]),
                (
                    "Needs desk phone".into(),
                    "Yes".into(),
                    task("Telephone & Mobile", "Needs desk phone")
                ),
                ("Computer, laptop".into(), "No".into(), vec![]),
                (
                    "Actions".into(),
                    "Deactivate badge, Forward email".into(),
                    task("Security & Physical Access", "Actions: Deactivate badge")
                ),
                ("legacy_key".into(), "3".into(), vec![]),
            ]
        );
    }

    #[test]
    fn file_answers_show_name_type_and_size() {
        let mut g = graph();
        g.steps[0].kind = StepKind::Question {
            field_key: "photo".into(),
            input_type: InputType::File,
            required: true,
            options: vec![],
            next: "needs".into(),
        };
        g.steps[0].label = "ID photo".into();
        let answers = json!({"photo": {
            "upload_id": uuid::Uuid::nil(),
            "filename": "me.jpg",
            "content_type": "image/jpeg",
            "size_bytes": 2048,
        }});
        let lines = labelled_answers(&g, answers.as_object().unwrap());
        assert_eq!(lines[0].value, "me.jpg (image/jpeg, 2 KB)");
        assert!(lines[0].file.is_some());
    }
}

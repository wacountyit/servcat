//! Builds the labelled, human-readable ticket body for an instance: its
//! answers ("Needs desk phone: Yes"), the fulfillment tasks those answers
//! route to other queues, and the self-help attestation it was started
//! with. `servcat_connectors::ticket_body` then writes this into each
//! target system's body field in that system's own format.

use serde_json::{Value as JsonValue, json};
use servcat_connectors::{TicketSection, ticket_body::to_plain_text};
use servcat_model::{FileAnswer, SelfHelpRecord, WorkflowGraph};
use servcat_workflow_engine::{Answers, labels::labelled_answers};

pub const SELF_HELP_HEADING: &str = "Self-help steps confirmed by requester";

pub struct TicketText {
    pub sections: Vec<TicketSection>,
    pub answers_text: String,
    pub self_help_text: String,
    pub body: String,
    /// Machine-readable copy for a webhook payload's `servcat` key.
    pub structured: JsonValue,
}

pub const APPROVAL_TRAIL_HEADING: &str = "Approval trail";

pub fn build(
    graph: &WorkflowGraph,
    answers: &Answers,
    self_help: Option<&SelfHelpRecord>,
    approval_trail: &[String],
    child_requests: &[String],
    file_url: impl Fn(&FileAnswer) -> Option<String>,
) -> TicketText {
    let labelled = labelled_answers(graph, answers);

    let answer_lines: Vec<String> = labelled
        .iter()
        .map(|a| match a.file.as_ref().and_then(&file_url) {
            Some(url) => format!("{}: {} -- {url}", a.label, a.value),
            None => format!("{}: {}", a.label, a.value),
        })
        .collect();

    // Grouped by queue, in the order each queue first appears.
    let mut tasks: Vec<(String, Vec<String>)> = Vec::new();
    for (queue, task) in labelled.iter().flat_map(|a| a.tasks.iter().cloned()) {
        match tasks.iter_mut().find(|(q, _)| *q == queue) {
            Some((_, list)) => list.push(task),
            None => tasks.push((queue, vec![task])),
        }
    }
    let task_lines: Vec<String> = tasks
        .into_iter()
        .map(|(queue, list)| format!("{queue}: {}", list.join("; ")))
        .collect();

    let mut answer_sections = Vec::new();
    if !answer_lines.is_empty() {
        answer_sections.push(TicketSection {
            heading: "Request details".into(),
            lines: answer_lines,
        });
    }
    if !task_lines.is_empty() {
        answer_sections.push(TicketSection {
            heading: "Fulfillment tasks".into(),
            lines: task_lines,
        });
    }

    if !child_requests.is_empty() {
        answer_sections.push(TicketSection {
            heading: "Linked requests (each goes through its own approvals)".into(),
            lines: child_requests.to_vec(),
        });
    }
    if !approval_trail.is_empty() {
        answer_sections.push(TicketSection {
            heading: APPROVAL_TRAIL_HEADING.into(),
            lines: approval_trail.to_vec(),
        });
    }

    let self_help_section = self_help.map(self_help_section);

    let answers_text = to_plain_text(&answer_sections);
    let self_help_text = self_help_section
        .as_ref()
        .map(|s| to_plain_text(std::slice::from_ref(s)))
        .unwrap_or_default();

    let mut sections = answer_sections;
    sections.extend(self_help_section);
    let body = to_plain_text(&sections);

    let structured = json!({
        "answers": labelled.iter().map(|a| json!({
            "field_key": a.field_key,
            "label": a.label,
            "value": a.value,
        })).collect::<Vec<_>>(),
        "self_help": self_help,
    });

    TicketText {
        sections,
        answers_text,
        self_help_text,
        body,
        structured,
    }
}

fn self_help_section(record: &SelfHelpRecord) -> TicketSection {
    let mut lines = Vec::new();
    if let Some(bypass) = &record.bypass {
        lines.push(format!(
            "Skipped the checklist: \"{}\" ({})",
            bypass.label, bypass.reason_code
        ));
    }
    lines.extend(
        record
            .items
            .iter()
            .map(|item| format!("[{}] {}", if item.checked { "x" } else { " " }, item.label)),
    );
    TicketSection {
        heading: format!(
            "{SELF_HELP_HEADING} (checklist version {})",
            record.checklist_version
        ),
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use servcat_model::{
        EndOutcome, FormField, InputType, SelfHelpRecordBypass, SelfHelpRecordItem, Step, StepKind,
    };

    fn field(key: &str, label: &str, input_type: InputType, queue: Option<&str>) -> FormField {
        FormField {
            field_key: key.into(),
            label: label.into(),
            input_type,
            required: true,
            options: vec![],
            help_text: None,
            show_if: None,
            file: None,
            queue: queue.map(str::to_string),
            child_service: None,
        }
    }

    fn graph() -> WorkflowGraph {
        WorkflowGraph {
            entry_step_id: "needs".into(),
            steps: vec![
                Step {
                    id: "needs".into(),
                    label: "Needs".into(),
                    kind: StepKind::Group {
                        fields: vec![
                            field("name", "Name", InputType::Text, None),
                            field(
                                "desk_phone",
                                "Desk phone",
                                InputType::YesNo,
                                Some("Telephone & Mobile"),
                            ),
                            field(
                                "work_cell",
                                "Work cell phone",
                                InputType::YesNo,
                                Some("Telephone & Mobile"),
                            ),
                            field(
                                "laptop",
                                "Computer, laptop",
                                InputType::Checkbox,
                                Some("Workstations & Devices"),
                            ),
                            field(
                                "areas",
                                "Door/camera areas",
                                InputType::Text,
                                Some("Security & Physical Access"),
                            ),
                            field("photo", "ID photo", InputType::File, None),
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

    fn answers() -> Answers {
        json!({
            "name": "Ann",
            "desk_phone": true,
            "work_cell": true,
            "laptop": false,
            "areas": "Annex lobby",
            "photo": {
                "upload_id": uuid::Uuid::nil(),
                "filename": "ann.jpg",
                "content_type": "image/jpeg",
                "size_bytes": 1024,
            },
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn answers_and_fulfillment_tasks_are_labelled_lines() {
        let text = build(&graph(), &answers(), None, &[], &[], |f| {
            Some(format!("https://sc.example/files/{}", f.upload_id))
        });
        assert_eq!(
            text.answers_text,
            "Request details\n\
             - Name: Ann\n\
             - Desk phone: Yes\n\
             - Work cell phone: Yes\n\
             - Computer, laptop: No\n\
             - Door/camera areas: Annex lobby\n\
             - ID photo: ann.jpg (image/jpeg, 1 KB) -- https://sc.example/files/00000000-0000-0000-0000-000000000000\n\n\
             Fulfillment tasks\n\
             - Telephone & Mobile: Desk phone; Work cell phone\n\
             - Security & Physical Access: Door/camera areas: Annex lobby"
        );
        assert!(text.self_help_text.is_empty());
        assert_eq!(text.body, text.answers_text);
    }

    #[test]
    fn approval_trail_and_linked_requests_get_their_own_sections() {
        let text = build(
            &graph(),
            &Answers::new(),
            None,
            &["Manager: Approved by Sam on 2026-10-01 09:00 UTC".to_string()],
            &[
                "New Computer Request -- Computer, laptop: Pending approval (request x)"
                    .to_string(),
            ],
            |_| None,
        );
        assert_eq!(
            text.body,
            "Linked requests (each goes through its own approvals)\n\
             - New Computer Request -- Computer, laptop: Pending approval (request x)\n\n\
             Approval trail\n- Manager: Approved by Sam on 2026-10-01 09:00 UTC"
        );
    }

    #[test]
    fn self_help_section_lists_each_item_or_the_bypass() {
        let record = SelfHelpRecord {
            checklist_version: 3,
            items: vec![
                SelfHelpRecordItem {
                    label: "Restarted".into(),
                    checked: true,
                },
                SelfHelpRecordItem {
                    label: "Optional".into(),
                    checked: false,
                },
            ],
            bypass: None,
        };
        let text = build(&graph(), &Answers::new(), Some(&record), &[], &[], |_| None);
        assert_eq!(
            text.self_help_text,
            "Self-help steps confirmed by requester (checklist version 3)\n- [x] Restarted\n- [ ] Optional"
        );
        assert_eq!(text.body, text.self_help_text);

        let bypassed = SelfHelpRecord {
            bypass: Some(SelfHelpRecordBypass {
                reason_code: "lost_device".into(),
                label: "I lost my phone".into(),
            }),
            ..record
        };
        let text = build(&graph(), &Answers::new(), Some(&bypassed), &[], &[], |_| {
            None
        });
        assert!(
            text.self_help_text
                .contains("- Skipped the checklist: \"I lost my phone\" (lost_device)")
        );
        assert_eq!(
            text.structured["self_help"]["bypass"]["reason_code"],
            "lost_device"
        );
    }
}

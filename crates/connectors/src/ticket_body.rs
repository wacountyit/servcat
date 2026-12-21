//! The human-readable part of an outbound ticket: the requester's labelled
//! answers, any fulfillment tasks they imply, and the self-help steps they
//! attested to. Built as plain `TicketSection`s by the caller, then written
//! into whichever field each target system uses for a ticket's body, in
//! that system's own format (Jira wants an Atlassian Document, GLPI and
//! Freshservice render HTML, a webhook gets plain text plus a structured
//! copy).
//!
//! This is appended to whatever the admin's own field mapping already
//! rendered into that field, so a mapping written before this existed
//! (e.g. a body of just `{{ answers.details }}`) still gets the full
//! picture without being rewritten.

use serde::Serialize;
use serde_json::{Map, Value as JsonValue, json};
use servcat_model::TargetSystem;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TicketSection {
    pub heading: String,
    pub lines: Vec<String>,
}

/// The ticket-body field for each target: Jira's `description` (inside
/// `fields`), GLPI's `content`, Freshservice's `description`, and a
/// webhook's `description` by convention.
pub fn body_field(target: TargetSystem) -> &'static str {
    match target {
        TargetSystem::Glpi => "content",
        TargetSystem::Jira | TargetSystem::Freshservice | TargetSystem::Webhook => "description",
    }
}

pub fn to_plain_text(sections: &[TicketSection]) -> String {
    sections
        .iter()
        .map(|section| {
            let mut out = section.heading.clone();
            for line in &section.lines {
                out.push_str("\n- ");
                out.push_str(line);
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(crate) fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn to_html(sections: &[TicketSection]) -> String {
    sections
        .iter()
        .map(|section| {
            let items: String = section
                .lines
                .iter()
                .map(|line| format!("<li>{}</li>", escape_html(line)))
                .collect();
            format!("<h3>{}</h3><ul>{items}</ul>", escape_html(&section.heading))
        })
        .collect()
}

fn adf_text_paragraph(text: &str) -> JsonValue {
    if text.is_empty() {
        json!({ "type": "paragraph", "content": [] })
    } else {
        json!({ "type": "paragraph", "content": [{ "type": "text", "text": text }] })
    }
}

/// Plain text as an Atlassian Document, a paragraph per line.
pub(crate) fn adf_document(text: &str) -> JsonValue {
    json!({
        "type": "doc",
        "version": 1,
        "content": text.lines().map(adf_text_paragraph).collect::<Vec<_>>(),
    })
}

/// Plain text as HTML, keeping its line breaks.
pub(crate) fn html_text(text: &str) -> String {
    escape_html(text).replace('\n', "<br>")
}

fn adf_nodes(sections: &[TicketSection]) -> Vec<JsonValue> {
    let mut nodes = Vec::new();
    for section in sections {
        nodes.push(json!({
            "type": "heading",
            "attrs": { "level": 3 },
            "content": [{ "type": "text", "text": section.heading }],
        }));
        if !section.lines.is_empty() {
            nodes.push(json!({
                "type": "bulletList",
                "content": section.lines.iter().map(|line| json!({
                    "type": "listItem",
                    "content": [adf_text_paragraph(line)],
                })).collect::<Vec<_>>(),
            }));
        }
    }
    nodes
}

/// Appends `sections` to the body field of an already-rendered `payload`.
/// `structured` is an extra machine-readable copy of the same content,
/// added only to a webhook payload (under `servcat`, unless the mapping
/// already set that key).
pub fn append_to_payload(
    target: TargetSystem,
    payload: &mut JsonValue,
    sections: &[TicketSection],
    structured: JsonValue,
) {
    if sections.is_empty() {
        return;
    }
    let Some(root) = payload.as_object_mut() else {
        return;
    };
    let field = body_field(target);

    match target {
        TargetSystem::Jira => append_adf(root, field, sections),
        TargetSystem::Glpi | TargetSystem::Freshservice => {
            let existing = root.get(field).and_then(JsonValue::as_str).unwrap_or("");
            let existing_html = if existing.is_empty() {
                String::new()
            } else if existing.trim_start().starts_with('<') {
                existing.to_string()
            } else {
                format!("<p>{}</p>", escape_html(existing).replace('\n', "<br>"))
            };
            root.insert(
                field.to_string(),
                JsonValue::String(existing_html + &to_html(sections)),
            );
        }
        TargetSystem::Webhook => {
            let existing = root.get(field).and_then(JsonValue::as_str).unwrap_or("");
            let text = to_plain_text(sections);
            let combined = if existing.is_empty() {
                text
            } else {
                format!("{existing}\n\n{text}")
            };
            root.insert(field.to_string(), JsonValue::String(combined));
            root.entry("servcat").or_insert(structured);
        }
    }
}

/// Jira Cloud's v3 API only accepts an Atlassian Document for
/// `description`; a mapping that rendered a plain string there is
/// converted (one paragraph per line) rather than sent as-is and rejected.
fn append_adf(root: &mut Map<String, JsonValue>, field: &str, sections: &[TicketSection]) {
    let mut content: Vec<JsonValue> = match root.get(field) {
        Some(JsonValue::Object(doc)) if doc.get("type") == Some(&json!("doc")) => doc
            .get("content")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default(),
        Some(JsonValue::String(text)) if !text.is_empty() => {
            text.lines().map(adf_text_paragraph).collect()
        }
        _ => Vec::new(),
    };
    content.extend(adf_nodes(sections));
    root.insert(
        field.to_string(),
        json!({ "type": "doc", "version": 1, "content": content }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections() -> Vec<TicketSection> {
        vec![
            TicketSection {
                heading: "Request details".into(),
                lines: vec!["Needs desk phone: Yes".into(), "Name: A & B".into()],
            },
            TicketSection {
                heading: "Self-help steps confirmed by requester".into(),
                lines: vec!["[x] Restarted the computer".into()],
            },
        ]
    }

    fn structured() -> JsonValue {
        json!({ "answers": [{ "label": "Needs desk phone", "value": "Yes" }] })
    }

    #[test]
    fn plain_text_has_headings_and_bullets() {
        assert_eq!(
            to_plain_text(&sections()),
            "Request details\n- Needs desk phone: Yes\n- Name: A & B\n\n\
             Self-help steps confirmed by requester\n- [x] Restarted the computer"
        );
    }

    #[test]
    fn webhook_appends_plain_text_and_a_structured_copy() {
        let mut payload = json!({ "description": "From the mapping" });
        append_to_payload(
            TargetSystem::Webhook,
            &mut payload,
            &sections(),
            structured(),
        );
        let body = payload["description"].as_str().unwrap();
        assert!(body.starts_with("From the mapping\n\nRequest details\n- Needs desk phone: Yes"));
        assert!(body.contains("[x] Restarted the computer"));
        assert_eq!(payload["servcat"], structured());
    }

    #[test]
    fn glpi_and_freshservice_get_escaped_html_in_their_body_fields() {
        for (target, field) in [
            (TargetSystem::Glpi, "content"),
            (TargetSystem::Freshservice, "description"),
        ] {
            let mut payload = json!({ field: "Line one\nLine <two>" });
            append_to_payload(target, &mut payload, &sections(), structured());
            let body = payload[field].as_str().unwrap();
            assert!(
                body.starts_with("<p>Line one<br>Line &lt;two&gt;</p><h3>Request details</h3>")
            );
            assert!(body.contains("<li>Name: A &amp; B</li>"));
            assert!(body.contains("<li>[x] Restarted the computer</li>"));
            assert!(payload.get("servcat").is_none());
        }
    }

    #[test]
    fn jira_description_becomes_an_atlassian_document() {
        let mut payload = json!({ "summary": "S", "description": "Mapped text" });
        append_to_payload(TargetSystem::Jira, &mut payload, &sections(), structured());
        let doc = &payload["description"];
        assert_eq!(doc["type"], "doc");
        let content = doc["content"].as_array().unwrap();
        assert_eq!(content[0]["content"][0]["text"], "Mapped text");
        assert_eq!(content[1]["type"], "heading");
        assert_eq!(content[1]["content"][0]["text"], "Request details");
        assert_eq!(
            content[2]["content"][0]["content"][0]["content"][0]["text"],
            "Needs desk phone: Yes"
        );
        let text = serde_json::to_string(doc).unwrap();
        assert!(text.contains("Self-help steps confirmed by requester"));
    }

    #[test]
    fn jira_keeps_an_existing_document_and_appends_to_it() {
        let mut payload = json!({ "description": {
            "type": "doc", "version": 1,
            "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "Hi" }] }],
        }});
        append_to_payload(TargetSystem::Jira, &mut payload, &sections(), structured());
        let content = payload["description"]["content"].as_array().unwrap();
        assert_eq!(content[0]["content"][0]["text"], "Hi");
        assert_eq!(content[1]["type"], "heading");
    }

    #[test]
    fn missing_body_field_is_created() {
        let mut payload = json!({ "name": "Ticket" });
        append_to_payload(TargetSystem::Glpi, &mut payload, &sections(), structured());
        assert!(payload["content"].as_str().unwrap().starts_with("<h3>"));
    }
}

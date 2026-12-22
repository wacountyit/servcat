//! What changed between two versions of a workflow, in words.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value as JsonValue;
use servcat_model::{Step, WorkflowDefinition};

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Diff {
    pub steps: Vec<Change>,
    /// Where tickets go, and how their fields are filled in.
    pub ticket: Vec<Detail>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Change {
    pub step: String,
    /// `added`, `removed` or `changed`.
    pub kind: &'static str,
    pub details: Vec<Detail>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Detail {
    pub what: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.ticket.is_empty()
    }
}

pub fn diff(from: &WorkflowDefinition, to: &WorkflowDefinition) -> Diff {
    let mut steps = Vec::new();
    let title = |step: &Step| {
        if step.label.is_empty() {
            step.id.clone()
        } else {
            format!("{} ({})", step.label, step.id)
        }
    };
    if from.graph.entry_step_id != to.graph.entry_step_id {
        steps.push(Change {
            step: "First step".into(),
            kind: "changed",
            details: vec![Detail {
                what: "starts at".into(),
                from: Some(from.graph.entry_step_id.clone()),
                to: Some(to.graph.entry_step_id.clone()),
            }],
        });
    }
    for step in &to.graph.steps {
        let Some(before) = from.graph.step(&step.id) else {
            steps.push(Change {
                step: title(step),
                kind: "added",
                details: vec![],
            });
            continue;
        };
        let details = compare(&flatten_step(before), &flatten_step(step));
        if !details.is_empty() {
            steps.push(Change {
                step: title(step),
                kind: "changed",
                details,
            });
        }
    }
    for step in &from.graph.steps {
        if to.graph.step(&step.id).is_none() {
            steps.push(Change {
                step: title(step),
                kind: "removed",
                details: vec![],
            });
        }
    }

    let ticket = |w: &WorkflowDefinition| {
        let mut all = BTreeMap::new();
        if let Some(target) = w.target_system {
            all.insert("sent to".to_string(), target.to_string());
        }
        if let Some(id) = w.connector_id {
            all.insert("connection".to_string(), id.to_string());
        }
        for (field, template) in w.field_mapping.iter().flat_map(|m| m.iter()) {
            all.insert(format!("field {field}"), template.clone());
        }
        all
    };
    Diff {
        steps,
        ticket: compare(&ticket(from), &ticket(to)),
    }
}

fn compare(from: &BTreeMap<String, String>, to: &BTreeMap<String, String>) -> Vec<Detail> {
    let mut keys: Vec<&String> = from.keys().chain(to.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter(|k| from.get(*k) != to.get(*k))
        .map(|k| Detail {
            what: k.clone(),
            from: from.get(k).cloned(),
            to: to.get(k).cloned(),
        })
        .collect()
}

fn flatten_step(step: &Step) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    out.insert("label".to_string(), step.label.clone());
    let kind = serde_json::to_value(&step.kind).unwrap_or_default();
    flatten("", &kind, &mut out);
    out
}

/// `{"options": [{"value": "a", "label": "A"}]}` as `options a label: A`,
/// going by an entry's own key where it has one, so that adding to the top
/// of a list doesn't make everything below it look changed.
fn flatten(path: &str, value: &JsonValue, out: &mut BTreeMap<String, String>) {
    let join = |key: &str| match path {
        "" => key.replace('_', " "),
        _ => format!("{path} {}", key.replace('_', " ")),
    };
    match value {
        JsonValue::Null => {}
        JsonValue::Object(map) => {
            for (key, value) in map {
                flatten(&join(key), value, out);
            }
        }
        JsonValue::Array(items) => {
            for (n, item) in items.iter().enumerate() {
                let own = ["field_key", "value"]
                    .iter()
                    .find_map(|k| item.get(k)?.as_str())
                    .filter(|_| !path.contains("condition"));
                let name = own.map_or_else(|| (n + 1).to_string(), str::to_string);
                flatten(&format!("{path} {name}"), item, out);
            }
        }
        JsonValue::String(text) if text.is_empty() => {}
        JsonValue::String(text) => {
            out.insert(path.to_string(), text.clone());
        }
        other => {
            out.insert(path.to_string(), other.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn version(steps: JsonValue, mapping: JsonValue) -> WorkflowDefinition {
        serde_json::from_value(json!({
            "id": uuid::Uuid::nil(), "name": "w", "version": 1,
            "graph": { "entry_step_id": "a", "steps": steps },
            "field_mapping": mapping, "target_system": "jira", "is_published": true,
            "revision": 0, "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    fn pick(options: JsonValue, required: bool) -> JsonValue {
        json!({ "id": "a", "label": "Pick", "kind": { "type": "question", "field_key": "k",
            "input_type": "select", "required": required, "options": options, "next": "z" } })
    }

    #[test]
    fn only_real_changes_are_listed() {
        let end =
            json!({ "id": "z", "label": "", "kind": { "type": "end", "outcome": "completed" } });
        let old_end =
            json!({ "id": "y", "label": "Old", "kind": { "type": "end", "outcome": "completed" } });
        let a = json!({ "value": "a", "label": "A" });
        let b = json!({ "value": "b", "label": "B" });
        let from = version(
            json!([pick(json!([a]), true), old_end]),
            json!({ "summary": "x", "gone": "y" }),
        );
        let to = version(
            json!([pick(json!([b, a]), false), end]),
            json!({ "summary": "x2" }),
        );
        assert!(diff(&from, &from).is_empty());
        let found = diff(&from, &to);
        let kinds: Vec<_> = found
            .steps
            .iter()
            .map(|s| (s.step.as_str(), s.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("Pick (a)", "changed"),
                ("z", "added"),
                ("Old (y)", "removed")
            ]
        );
        let what: Vec<_> = found.steps[0]
            .details
            .iter()
            .map(|d| d.what.as_str())
            .collect();
        assert_eq!(what, ["options b label", "options b value", "required"]);
        let what: Vec<_> = found.ticket.iter().map(|d| d.what.as_str()).collect();
        assert_eq!(what, ["field gone", "field summary"]);
    }
}

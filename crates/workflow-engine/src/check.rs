//! What would stop a workflow from working, found before it's published
//! rather than by the person filling it in.

use std::collections::{HashMap, HashSet};

use servcat_model::{Condition, FormField, QuestionOption, StepKind, WorkflowGraph};

use crate::labels::graph_fields;

/// Problems in words, for whoever is editing the workflow. Empty if none.
pub fn check_graph(graph: &WorkflowGraph) -> Vec<String> {
    let mut problems = Vec::new();
    let mut ids = HashSet::new();
    for step in &graph.steps {
        if step.id.trim().is_empty() {
            problems.push("every step needs an id".to_string());
        } else if !ids.insert(step.id.as_str()) {
            problems.push(format!("two steps have the id \"{}\"", step.id));
        }
    }
    if !ids.contains(graph.entry_step_id.as_str()) {
        problems.push("no step is marked as the first one".into());
    }
    let asked: HashSet<String> = graph_fields(graph)
        .into_iter()
        .map(|f| f.field_key)
        .collect();

    for step in &graph.steps {
        let name = if step.label.is_empty() {
            &step.id
        } else {
            &step.label
        };
        for next in leads_to(&step.kind) {
            if next.is_empty() {
                problems.push(format!("\"{name}\" doesn't say which step comes next"));
            } else if !ids.contains(next) {
                problems.push(format!(
                    "\"{name}\" leads to \"{next}\", which doesn't exist"
                ));
            }
        }
        match &step.kind {
            StepKind::Question {
                field_key,
                input_type,
                options,
                ..
            } => check_field(
                &mut problems,
                name,
                field_key,
                input_type.has_options(),
                options,
            ),
            StepKind::Group { fields, .. } => check_group(&mut problems, name, fields),
            StepKind::Branch { condition, .. } => {
                check_condition(&mut problems, name, condition, &asked);
            }
            _ => {}
        }
    }
    if problems.is_empty() {
        check_paths(&mut problems, graph);
    }
    problems
}

pub fn leads_to(kind: &StepKind) -> Vec<&str> {
    match kind {
        StepKind::Question { next, .. }
        | StepKind::Group { next, .. }
        | StepKind::SubmitTicket { next } => vec![next],
        StepKind::Branch {
            on_true, on_false, ..
        } => vec![on_true, on_false],
        StepKind::WaitForApproval {
            on_approve,
            on_reject,
            ..
        } => vec![on_approve, on_reject],
        StepKind::End { .. } => vec![],
    }
}

fn check_field(
    problems: &mut Vec<String>,
    name: &str,
    key: &str,
    choice: bool,
    options: &[QuestionOption],
) {
    if key.trim().is_empty() {
        problems.push(format!("\"{name}\" needs a field key"));
    }
    if choice && options.is_empty() {
        problems.push(format!("\"{name}\" has nothing to choose from"));
    }
    if choice && options.iter().any(|o| o.value.is_empty()) {
        problems.push(format!("an option of \"{name}\" has no value"));
    }
}

fn check_group(problems: &mut Vec<String>, name: &str, fields: &[FormField]) {
    if fields.is_empty() {
        problems.push(format!("\"{name}\" has no fields"));
    }
    let mut keys = HashSet::new();
    for field in fields {
        let label = if field.label.is_empty() {
            &field.field_key
        } else {
            &field.label
        };
        check_field(
            problems,
            label,
            &field.field_key,
            field.input_type.has_options(),
            &field.options,
        );
        if !keys.insert(&field.field_key) {
            problems.push(format!(
                "\"{name}\" has two fields with the key \"{}\"",
                field.field_key
            ));
        }
    }
}

fn check_condition(
    problems: &mut Vec<String>,
    name: &str,
    condition: &Condition,
    asked: &HashSet<String>,
) {
    match condition {
        Condition::Equals { field_key, .. }
        | Condition::NotEquals { field_key, .. }
        | Condition::Exists { field_key }
        | Condition::In { field_key, .. } => {
            if field_key.is_empty() {
                problems.push(format!("\"{name}\" doesn't say which answer to check"));
            } else if !asked.contains(field_key) {
                problems.push(format!(
                    "\"{name}\" checks \"{field_key}\", which no question asks"
                ));
            }
        }
        Condition::And { conditions } | Condition::Or { conditions } => {
            if conditions.is_empty() {
                problems.push(format!("\"{name}\" has an empty group of conditions"));
            }
            for condition in conditions {
                check_condition(problems, name, condition, asked);
            }
        }
        Condition::Not { condition } => check_condition(problems, name, condition, asked),
    }
}

/// That the end can be reached from every step a request can get to. A loop
/// is only a problem if there's no way out of it.
fn check_paths(problems: &mut Vec<String>, graph: &WorkflowGraph) {
    let next: HashMap<&str, Vec<&str>> = graph
        .steps
        .iter()
        .map(|s| (s.id.as_str(), leads_to(&s.kind)))
        .collect();
    let mut reached = HashSet::new();
    let mut todo = vec![graph.entry_step_id.as_str()];
    while let Some(id) = todo.pop() {
        if reached.insert(id) {
            todo.extend(&next[id]);
        }
    }
    let mut finishes: HashSet<&str> = next
        .iter()
        .filter(|(_, n)| n.is_empty())
        .map(|(id, _)| *id)
        .collect();
    loop {
        let before = finishes.len();
        for (id, n) in &next {
            if n.iter().any(|n| finishes.contains(n)) {
                finishes.insert(id);
            }
        }
        if finishes.len() == before {
            break;
        }
    }
    for step in &graph.steps {
        if reached.contains(step.id.as_str()) && !finishes.contains(step.id.as_str()) {
            problems.push(format!(
                "a request could never finish after \"{}\"",
                step.id
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn check(entry: &str, steps: Value) -> Vec<String> {
        let graph = json!({ "entry_step_id": entry, "steps": steps });
        check_graph(&serde_json::from_value(graph).unwrap())
    }

    fn step(id: &str, kind: Value) -> Value {
        json!({ "id": id, "label": "", "kind": kind })
    }

    fn ask(id: &str, key: &str, next: &str) -> Value {
        step(
            id,
            json!({ "type": "question", "field_key": key, "input_type": "text",
                    "required": true, "next": next }),
        )
    }

    fn end() -> Value {
        step("end", json!({ "type": "end", "outcome": "completed" }))
    }

    #[test]
    fn a_working_graph_has_no_problems() {
        assert!(check("a", json!([ask("a", "k", "end"), end()])).is_empty());
    }

    #[test]
    fn each_kind_of_mistake_is_named() {
        let branch = |condition: Value| {
            step(
                "b",
                json!({ "type": "branch", "condition": condition, "on_true": "end", "on_false": "end" }),
            )
        };
        let nested = json!({ "op": "not", "condition":
            { "op": "or", "conditions": [{ "op": "exists", "field_key": "typo" }] } });
        for (entry, steps, expected) in [
            ("x", json!([ask("a", "k", "end"), end()]), "first one"),
            ("a", json!([ask("a", "k", "zz"), end()]), "leads to \"zz\""),
            (
                "a",
                json!([ask("a", "k", ""), end()]),
                "which step comes next",
            ),
            (
                "a",
                json!([ask("a", "", "end"), end()]),
                "needs a field key",
            ),
            (
                "a",
                json!([ask("a", "k", "end"), ask("a", "j", "end"), end()]),
                "two steps",
            ),
            (
                "b",
                json!([branch(nested), end()]),
                "\"typo\", which no question asks",
            ),
            (
                "b",
                json!([branch(json!({ "op": "and", "conditions": [] })), end()]),
                "empty group",
            ),
            (
                "a",
                json!([ask("a", "k", "c"), ask("c", "j", "a"), end()]),
                "never finish",
            ),
        ] {
            let found = check(entry, steps);
            assert!(
                found.iter().any(|p| p.contains(expected)),
                "{expected}: {found:?}"
            );
        }
    }

    #[test]
    fn a_loop_with_a_way_out_is_fine() {
        let branch = step(
            "b",
            json!({ "type": "branch", "condition": { "op": "exists", "field_key": "k" },
                    "on_true": "end", "on_false": "a" }),
        );
        assert!(check("a", json!([ask("a", "k", "b"), branch, end()])).is_empty());
    }
}

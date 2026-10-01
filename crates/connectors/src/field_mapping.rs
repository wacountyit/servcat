use serde_json::{Map, Value as JsonValue};
use servcat_model::FieldMapping;
use tera::{Context, Tera};

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("template for target field '{target_field}' is invalid: {source}")]
    Template {
        target_field: String,
        #[source]
        source: tera::Error,
    },
}

/// Values a field-mapping template may reference: `{{ answers.room_number }}`,
/// `{{ requester.email }}`, `{{ instance.id }}`, etc., plus (once
/// `with_ticket_text` is called) `{{ answers_text }}`, `{{ self_help_text }}`
/// and `{{ ticket_body }}`, the same labelled text `ticket_body` appends to
/// the body field automatically.
pub struct TemplateContext {
    inner: Context,
}

impl TemplateContext {
    pub fn new(
        answers: &JsonValue,
        requester_email: &str,
        requester_display_name: &str,
        instance_id: &str,
        catalog_item_name: &str,
    ) -> Self {
        let mut inner = Context::new();
        inner.insert("answers", answers);
        inner.insert(
            "requester",
            &serde_json::json!({ "email": requester_email, "display_name": requester_display_name }),
        );
        inner.insert(
            "instance",
            &serde_json::json!({ "id": instance_id, "catalog_item_name": catalog_item_name }),
        );
        Self { inner }
    }

    pub fn with_ticket_text(
        mut self,
        answers_text: &str,
        self_help_text: &str,
        ticket_body: &str,
    ) -> Self {
        self.inner.insert("answers_text", answers_text);
        self.inner.insert("self_help_text", self_help_text);
        self.inner.insert("ticket_body", ticket_body);
        self
    }
}

/// Template variables that mean a mapping already places the labelled
/// ticket text itself, in which case it isn't appended a second time.
pub const TICKET_TEXT_VARIABLES: &[&str] = &["ticket_body", "answers_text", "self_help_text"];

/// Whether `template` references any of `TICKET_TEXT_VARIABLES`.
pub fn references_ticket_text(template: &str) -> bool {
    TICKET_TEXT_VARIABLES.iter().any(|v| template.contains(v))
}

/// Renders each `target_field -> template` pair in `mapping` against
/// `context`, then expands dot-separated target field names (e.g.
/// `"project.key"`) into nested JSON objects -- Jira/GLPI-style APIs expect
/// `{"project": {"key": "..."}}` rather than a flat `"project.key"` key.
pub fn render(mapping: &FieldMapping, context: &TemplateContext) -> Result<JsonValue, RenderError> {
    let mut root = Map::new();

    for (target_field, template) in mapping.iter() {
        let rendered = Tera::one_off(template, &context.inner, false).map_err(|source| {
            RenderError::Template {
                target_field: target_field.clone(),
                source,
            }
        })?;
        set_dot_path(&mut root, target_field, JsonValue::String(rendered));
    }

    Ok(JsonValue::Object(root))
}

fn set_dot_path(root: &mut Map<String, JsonValue>, path: &str, value: JsonValue) {
    let mut segments = path.split('.').peekable();
    let mut current = root;

    while let Some(segment) = segments.next() {
        if segments.peek().is_none() {
            current.insert(segment.to_string(), value);
            return;
        }

        let entry = current
            .entry(segment.to_string())
            .or_insert_with(|| JsonValue::Object(Map::new()));
        // A mapping that assigns both e.g. "project" and "project.key" would
        // collide; last write wins by resetting to an empty object.
        if !entry.is_object() {
            *entry = JsonValue::Object(Map::new());
        }
        current = entry.as_object_mut().expect("just ensured object");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn renders_and_nests_dot_paths() {
        let mut fields = HashMap::new();
        fields.insert(
            "summary".to_string(),
            "New request: {{ instance.catalog_item_name }}".to_string(),
        );
        fields.insert("project.key".to_string(), "ITHD".to_string());
        fields.insert("issuetype.name".to_string(), "Task".to_string());
        let mapping = FieldMapping(fields);

        let answers = serde_json::json!({ "room": "204" });
        let ctx = TemplateContext::new(&answers, "a@b.com", "A B", "inst-1", "New Laptop");

        let rendered = render(&mapping, &ctx).unwrap();
        assert_eq!(rendered["summary"], "New request: New Laptop");
        assert_eq!(rendered["project"]["key"], "ITHD");
        assert_eq!(rendered["issuetype"]["name"], "Task");
    }

    #[test]
    fn ticket_text_variables_are_available_to_templates() {
        let mut fields = HashMap::new();
        fields.insert("description".to_string(), "{{ ticket_body }}".to_string());
        let mapping = FieldMapping(fields);
        let ctx = TemplateContext::new(&serde_json::json!({}), "a@b.com", "A", "i", "Item")
            .with_ticket_text("Name: A", "", "Request details\n- Name: A");
        let rendered = render(&mapping, &ctx).unwrap();
        assert_eq!(rendered["description"], "Request details\n- Name: A");
        assert!(references_ticket_text("{{ ticket_body }}"));
        assert!(!references_ticket_text("{{ answers.name }}"));
    }
}

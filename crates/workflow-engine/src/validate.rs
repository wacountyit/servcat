//! Server-side validation of submitted answers against a step's fields.
//! This is the authoritative check: the web UI's `required`/`accept`
//! attributes and its show/hide script are only hints, and the JSON API
//! has no client-side checks at all.
//!
//! Validation also normalizes: a value is coerced to the JSON shape its
//! input type documents (see `servcat_model::InputType`), so a `Branch`
//! condition or a `show_if` comparing against `true` never has to also
//! consider the string `"true"`.

use std::collections::HashMap;

use serde_json::Value as JsonValue;
use servcat_model::{
    FileAnswer, FileConstraints, FormField, InputType, MAX_INTAKE_UPLOAD_BYTES, QuestionOption,
    ShowIf,
};

use crate::Answers;

const MAX_TEXT_CHARS: usize = 1_000;
const MAX_TEXT_AREA_CHARS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field_key: String,
    pub message: String,
}

impl FieldError {
    fn new(field_key: &str, message: impl Into<String>) -> Self {
        Self {
            field_key: field_key.to_string(),
            message: message.into(),
        }
    }
}

/// Validates every field of a group together. `previous` is the instance's
/// answers from earlier steps (a `show_if` may refer to those, or to
/// another field in this same group). Returns only the visible fields'
/// normalized values; a hidden field's submitted value is dropped.
pub fn validate_fields(
    fields: &[FormField],
    previous: &Answers,
    submitted: &Answers,
) -> Result<Answers, Vec<FieldError>> {
    let mut errors = Vec::new();

    for key in submitted.keys() {
        if !fields.iter().any(|f| &f.field_key == key) {
            errors.push(FieldError::new(key, "is not a field on this step"));
        }
    }

    // First pass: normalize every submitted value without applying
    // `required`, so a `show_if` sees e.g. a real `true` rather than "on".
    let mut normalized = Answers::new();
    let mut parse_errors: HashMap<&str, String> = HashMap::new();
    for field in fields {
        match normalize(field, submitted.get(&field.field_key)) {
            Ok(Some(value)) => {
                normalized.insert(field.field_key.clone(), value);
            }
            Ok(None) => {}
            Err(message) => {
                parse_errors.insert(&field.field_key, message);
            }
        }
    }

    let mut accepted = Answers::new();
    for field in fields {
        if let Some(show_if) = &field.show_if
            && !show_if_holds(show_if, previous, &normalized)
        {
            continue;
        }
        if let Some(message) = parse_errors.remove(field.field_key.as_str()) {
            errors.push(FieldError::new(&field.field_key, message));
            continue;
        }
        match normalized.get(&field.field_key) {
            Some(value) => {
                accepted.insert(field.field_key.clone(), value.clone());
            }
            None if field.required && field.input_type != InputType::Checkbox => {
                errors.push(FieldError::new(&field.field_key, missing_message(field)));
            }
            None => {}
        }
    }

    if errors.is_empty() {
        Ok(accepted)
    } else {
        Err(errors)
    }
}

/// Whether `field` is currently shown, given everything answered so far.
pub fn is_visible(field: &FormField, answers: &Answers) -> bool {
    field
        .show_if
        .as_ref()
        .is_none_or(|show_if| show_if_holds(show_if, answers, &Answers::new()))
}

fn show_if_holds(show_if: &ShowIf, previous: &Answers, current: &Answers) -> bool {
    let value = current
        .get(&show_if.field)
        .or_else(|| previous.get(&show_if.field));
    match value {
        Some(JsonValue::Array(items)) => items.contains(&show_if.equals),
        Some(value) => *value == show_if.equals,
        // An unanswered checkbox is unchecked, not unknown.
        None => show_if.equals == JsonValue::Bool(false),
    }
}

fn missing_message(field: &FormField) -> &'static str {
    match field.input_type {
        InputType::Boolean | InputType::YesNo => "Choose Yes or No.",
        InputType::Select | InputType::Radio => "Choose one of the options.",
        InputType::MultiSelect | InputType::CheckboxGroup => "Choose at least one option.",
        InputType::File => "Attach a file.",
        _ => "This field is required.",
    }
}

/// `Ok(None)` means "no answer" (absent, null, or blank), which only
/// matters if the field is required.
fn normalize(field: &FormField, raw: Option<&JsonValue>) -> Result<Option<JsonValue>, String> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(match field.input_type {
            InputType::Checkbox => Some(JsonValue::Bool(false)),
            _ => None,
        });
    };

    match field.input_type {
        InputType::Text | InputType::TextArea => {
            let text = as_text(raw).ok_or("must be text")?;
            let text = text.trim();
            let max = if field.input_type == InputType::Text {
                MAX_TEXT_CHARS
            } else {
                MAX_TEXT_AREA_CHARS
            };
            if text.chars().count() > max {
                return Err(format!("must be {max} characters or fewer"));
            }
            Ok((!text.is_empty()).then(|| JsonValue::String(text.to_string())))
        }
        InputType::Number => match raw {
            JsonValue::Number(_) => Ok(Some(raw.clone())),
            JsonValue::String(s) if s.trim().is_empty() => Ok(None),
            JsonValue::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(|n| Some(JsonValue::Number(n)))
                .ok_or_else(|| "must be a number".to_string()),
            _ => Err("must be a number".to_string()),
        },
        InputType::Date => {
            let text = as_text(raw).ok_or("must be a date")?;
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(|_| Some(JsonValue::String(text.to_string())))
                .map_err(|_| "must be a date (YYYY-MM-DD)".to_string())
        }
        InputType::Boolean | InputType::YesNo | InputType::Checkbox => match raw {
            JsonValue::Bool(b) => Ok(Some(JsonValue::Bool(*b))),
            JsonValue::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "" => Ok(if field.input_type == InputType::Checkbox {
                    Some(JsonValue::Bool(false))
                } else {
                    None
                }),
                "true" | "yes" | "on" | "1" => Ok(Some(JsonValue::Bool(true))),
                "false" | "no" | "off" | "0" => Ok(Some(JsonValue::Bool(false))),
                _ => Err("must be Yes or No".to_string()),
            },
            _ => Err("must be Yes or No".to_string()),
        },
        InputType::Select | InputType::Radio => {
            let text = as_text(raw).ok_or("must be one of the options")?;
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            check_option(&field.options, text)?;
            Ok(Some(JsonValue::String(text.to_string())))
        }
        InputType::MultiSelect | InputType::CheckboxGroup => {
            let values: Vec<String> = match raw {
                JsonValue::Array(items) => items
                    .iter()
                    .map(|v| as_text(v).map(|s| s.trim().to_string()))
                    .collect::<Option<Vec<_>>>()
                    .ok_or("must be a list of options")?,
                JsonValue::String(s) => s.split(',').map(|v| v.trim().to_string()).collect(),
                _ => return Err("must be a list of options".to_string()),
            };
            let mut selected: Vec<String> = Vec::new();
            for value in values.into_iter().filter(|v| !v.is_empty()) {
                check_option(&field.options, &value)?;
                if !selected.contains(&value) {
                    selected.push(value);
                }
            }
            Ok((!selected.is_empty())
                .then(|| JsonValue::Array(selected.into_iter().map(JsonValue::String).collect())))
        }
        InputType::File => {
            let answer: FileAnswer = serde_json::from_value(raw.clone())
                .map_err(|_| "must be an uploaded file".to_string())?;
            check_file(&answer, field.file.as_ref())?;
            Ok(Some(
                serde_json::to_value(answer).expect("FileAnswer always serializes"),
            ))
        }
    }
}

/// Numbers and bools are accepted where text is expected (`42` for a
/// "room number" text field), since the JSON API's callers can't be
/// expected to know which fields a given admin typed as text.
fn as_text(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn check_option(options: &[QuestionOption], value: &str) -> Result<(), String> {
    // A choice field authored without options accepts any value rather
    // than rejecting every answer.
    if options.is_empty() || options.iter().any(|o| o.value == value) {
        Ok(())
    } else {
        Err(format!("'{value}' is not one of the options"))
    }
}

/// Exposed so the server can reject an oversized or wrong-type upload
/// before writing it to disk, using the same rules the stored answer is
/// later validated against.
pub fn check_file(
    answer: &FileAnswer,
    constraints: Option<&FileConstraints>,
) -> Result<(), String> {
    let default = FileConstraints::default();
    let constraints = constraints.unwrap_or(&default);
    if !constraints
        .accept
        .iter()
        .any(|ct| ct.eq_ignore_ascii_case(&answer.content_type))
    {
        return Err(format!(
            "must be one of: {}",
            constraints
                .accept
                .iter()
                .map(|ct| ct.trim_start_matches("image/").to_uppercase())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let max = constraints.max_bytes.min(MAX_INTAKE_UPLOAD_BYTES);
    if answer.size_bytes > max {
        return Err(format!("must be {} or smaller", format_bytes(max)));
    }
    if answer.size_bytes == 0 {
        return Err("is empty".to_string());
    }
    Ok(())
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(key: &str, input_type: InputType) -> FormField {
        FormField {
            field_key: key.into(),
            label: key.into(),
            input_type,
            required: true,
            options: vec![],
            help_text: None,
            show_if: None,
            file: None,
            queue: None,
            child_service: None,
        }
    }

    fn options(values: &[&str]) -> Vec<QuestionOption> {
        values
            .iter()
            .map(|v| QuestionOption {
                value: v.to_string(),
                label: v.to_uppercase(),
                help_text: None,
                queue: None,
            })
            .collect()
    }

    fn submitted(value: JsonValue) -> Answers {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn required_text_rejects_blank_and_trims() {
        let fields = [field("name", InputType::Text)];
        let err = validate_fields(&fields, &Answers::new(), &submitted(json!({"name": "  "})))
            .unwrap_err();
        assert_eq!(err[0].field_key, "name");

        let ok = validate_fields(
            &fields,
            &Answers::new(),
            &submitted(json!({"name": " Ann "})),
        )
        .unwrap();
        assert_eq!(ok["name"], "Ann");
    }

    #[test]
    fn text_over_limit_is_rejected() {
        let fields = [field("name", InputType::Text)];
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({ "name": long }))
            )
            .is_err()
        );
    }

    #[test]
    fn yes_no_is_required_by_default_and_coerces_strings() {
        let fields = [field("email", InputType::YesNo)];
        let err = validate_fields(&fields, &Answers::new(), &Answers::new()).unwrap_err();
        assert_eq!(err[0].message, "Choose Yes or No.");

        let ok =
            validate_fields(&fields, &Answers::new(), &submitted(json!({"email": "no"}))).unwrap();
        assert_eq!(ok["email"], false);
    }

    #[test]
    fn unchecked_checkbox_is_stored_as_false_even_when_required() {
        let fields = [field("laptop", InputType::Checkbox)];
        let ok = validate_fields(&fields, &Answers::new(), &Answers::new()).unwrap();
        assert_eq!(ok["laptop"], false);
    }

    #[test]
    fn date_must_be_iso() {
        let fields = [field("start", InputType::Date)];
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"start": "10/01/2026"}))
            )
            .is_err()
        );
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"start": "2026-10-01"}))
            )
            .is_ok()
        );
    }

    #[test]
    fn select_and_radio_must_match_an_option() {
        let mut f = field("level", InputType::Radio);
        f.options = options(&["read", "write"]);
        let fields = [f];
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"level": "admin"}))
            )
            .is_err()
        );
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"level": "read"}))
            )
            .is_ok()
        );
    }

    #[test]
    fn checkbox_group_requires_at_least_one_valid_option_and_dedupes() {
        let mut f = field("actions", InputType::CheckboxGroup);
        f.options = options(&["forward", "badge"]);
        let fields = [f.clone()];
        let err = validate_fields(&fields, &Answers::new(), &submitted(json!({"actions": []})))
            .unwrap_err();
        assert_eq!(err[0].message, "Choose at least one option.");
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"actions": ["nope"]}))
            )
            .is_err()
        );
        let ok = validate_fields(
            &fields,
            &Answers::new(),
            &submitted(json!({"actions": ["badge", "badge", "forward"]})),
        )
        .unwrap();
        assert_eq!(ok["actions"], json!(["badge", "forward"]));

        f.required = false;
        let ok = validate_fields(&[f], &Answers::new(), &Answers::new()).unwrap();
        assert!(ok.is_empty());
    }

    #[test]
    fn show_if_hides_and_drops_follow_up_fields() {
        let provides = field("provides_mobile", InputType::YesNo);
        let mut number = field("mobile_number", InputType::Text);
        number.show_if = Some(ShowIf {
            field: "provides_mobile".into(),
            equals: json!(true),
        });
        let fields = [provides, number];

        // Hidden: not required, and a stray submitted value is discarded.
        let ok = validate_fields(
            &fields,
            &Answers::new(),
            &submitted(json!({"provides_mobile": "no", "mobile_number": "555"})),
        )
        .unwrap();
        assert!(!ok.contains_key("mobile_number"));

        // Shown: now required.
        let err = validate_fields(
            &fields,
            &Answers::new(),
            &submitted(json!({"provides_mobile": "yes"})),
        )
        .unwrap_err();
        assert_eq!(err[0].field_key, "mobile_number");
    }

    #[test]
    fn show_if_matches_membership_in_an_array_and_earlier_answers() {
        let mut areas = field("areas", InputType::Text);
        areas.show_if = Some(ShowIf {
            field: "access".into(),
            equals: json!("door"),
        });
        let previous = submitted(json!({"access": ["camera", "door"]}));
        let err = validate_fields(&[areas], &previous, &Answers::new()).unwrap_err();
        assert_eq!(err[0].field_key, "areas");
    }

    #[test]
    fn show_if_on_an_unchecked_checkbox_is_false() {
        let door = field("door", InputType::Checkbox);
        let mut areas = field("areas", InputType::Text);
        areas.show_if = Some(ShowIf {
            field: "door".into(),
            equals: json!(true),
        });
        let ok = validate_fields(&[door, areas], &Answers::new(), &Answers::new()).unwrap();
        assert_eq!(ok["door"], false);
        assert!(!ok.contains_key("areas"));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let fields = [field("name", InputType::Text)];
        let err = validate_fields(
            &fields,
            &Answers::new(),
            &submitted(json!({"name": "A", "extra": "B"})),
        )
        .unwrap_err();
        assert_eq!(err[0].field_key, "extra");
    }

    #[test]
    fn file_type_and_size_limits_apply() {
        let mut photo = field("photo", InputType::File);
        photo.file = Some(FileConstraints {
            accept: vec!["image/jpeg".into()],
            max_bytes: 1024,
        });
        let fields = [photo];
        let upload = |content_type: &str, size_bytes: u64| {
            submitted(json!({"photo": {
                "upload_id": uuid_nil(),
                "filename": "me.jpg",
                "content_type": content_type,
                "size_bytes": size_bytes,
            }}))
        };

        assert!(validate_fields(&fields, &Answers::new(), &upload("image/jpeg", 1024)).is_ok());
        assert!(validate_fields(&fields, &Answers::new(), &upload("image/png", 10)).is_err());
        assert!(validate_fields(&fields, &Answers::new(), &upload("image/jpeg", 1025)).is_err());
        assert!(
            validate_fields(
                &fields,
                &Answers::new(),
                &submitted(json!({"photo": "me.jpg"}))
            )
            .is_err()
        );
        assert_eq!(
            validate_fields(&fields, &Answers::new(), &Answers::new()).unwrap_err()[0].message,
            "Attach a file."
        );
    }

    #[test]
    fn a_field_cannot_raise_the_server_wide_upload_ceiling() {
        let answer = FileAnswer {
            upload_id: uuid::Uuid::nil(),
            filename: "big.png".into(),
            content_type: "image/png".into(),
            size_bytes: MAX_INTAKE_UPLOAD_BYTES + 1,
        };
        let constraints = FileConstraints {
            accept: vec!["image/png".into()],
            max_bytes: u64::MAX,
        };
        assert!(check_file(&answer, Some(&constraints)).is_err());
    }

    fn uuid_nil() -> String {
        uuid::Uuid::nil().to_string()
    }
}

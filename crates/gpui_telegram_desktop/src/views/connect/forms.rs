//! Dynamic conditional `FormField` predicate evaluation, validation, and value conversion
//! for 5-method (`oauth | key | external | command | env`) integration connection flows (`OC-F28`).

use std::collections::BTreeMap;

use gpui_telegram_client::{
    IntegrationConnectMethod, IntegrationFormField, IntegrationFormFieldType,
    IntegrationFormPredicate,
};
use serde_json::Value;

/// Returns `true` when a form JSON value is considered present / non-empty.
pub fn form_value_is_present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

/// Evaluates a conditional `when` predicate (`IntegrationFormPredicate`) against current answers.
pub fn evaluate_form_predicate(
    predicate: &IntegrationFormPredicate,
    answers: &BTreeMap<String, Value>,
) -> bool {
    match predicate {
        IntegrationFormPredicate::Equals { field, value } => answers.get(field) == Some(value),
        IntegrationFormPredicate::NotEquals { field, value } => answers.get(field) != Some(value),
        IntegrationFormPredicate::In { field, values } => answers
            .get(field)
            .is_some_and(|actual| values.iter().any(|candidate| candidate == actual)),
        IntegrationFormPredicate::Present { field } => {
            answers.get(field).is_some_and(form_value_is_present)
        }
        IntegrationFormPredicate::All { predicates } => predicates
            .iter()
            .all(|p| evaluate_form_predicate(p, answers)),
        IntegrationFormPredicate::Any { predicates } => predicates
            .iter()
            .any(|p| evaluate_form_predicate(p, answers)),
    }
}

/// Seeds default form answers for every field declaring `default_value`.
pub fn seed_form_defaults(fields: &[IntegrationFormField]) -> BTreeMap<String, Value> {
    let mut answers = BTreeMap::new();
    for field in fields {
        if let Some(ref default_val) = field.default_value {
            answers.insert(field.id.clone(), default_val.clone());
        } else if field.field_type == IntegrationFormFieldType::Boolean {
            answers.insert(field.id.clone(), Value::Bool(false));
        } else if field.field_type == IntegrationFormFieldType::Select {
            if let Some(first_opt) = field.options.first() {
                answers.insert(field.id.clone(), Value::String(first_opt.value.clone()));
            }
        }
    }
    answers
}

/// Returns `true` if `method` has at least one visible (non-hidden) form field requiring
/// the `ConnectState::Form` step prior to initiating the connection attempt.
pub fn method_requires_form(method: &IntegrationConnectMethod) -> bool {
    method.fields.iter().any(|f| !f.hidden)
}

/// Returns the ordered slice of currently visible form fields, hiding `field.hidden == true`
/// and evaluating every conditional `when` predicate against `answers`.
pub fn visible_form_fields<'a>(
    fields: &'a [IntegrationFormField],
    answers: &BTreeMap<String, Value>,
) -> Vec<&'a IntegrationFormField> {
    let mut effective = seed_form_defaults(fields);
    for (k, v) in answers {
        effective.insert(k.clone(), v.clone());
    }

    fields
        .iter()
        .filter(|field| {
            if field.hidden {
                return false;
            }
            field
                .when
                .as_ref()
                .is_none_or(|pred| evaluate_form_predicate(pred, &effective))
        })
        .collect()
}

/// Validates active form fields (respecting conditional `when` predicates, defaults, `required`,
/// `Select` option membership, and `Boolean` typing) and returns the clean JSON payload map.
pub fn validate_dynamic_form(
    fields: &[IntegrationFormField],
    answers: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut effective = answers.clone();
    for field in fields {
        if field.when.is_none()
            && !effective.get(&field.id).is_some_and(form_value_is_present)
            && let Some(ref def) = field.default_value
        {
            effective.insert(field.id.clone(), def.clone());
        }
    }

    let mut validated = BTreeMap::new();
    for field in fields {
        let active = field
            .when
            .as_ref()
            .is_none_or(|pred| evaluate_form_predicate(pred, &effective));
        if !active {
            continue;
        }

        let val = match effective.get(&field.id) {
            Some(v) if form_value_is_present(v) => Some(v.clone()),
            _ => field
                .default_value
                .clone()
                .filter(form_value_is_present),
        };

        let Some(value) = val else {
            if field.required && !field.hidden {
                return Err(format!("Missing required field: {}", field.label));
            }
            continue;
        };

        match field.field_type {
            IntegrationFormFieldType::Text | IntegrationFormFieldType::Secret => {
                let Some(s) = value.as_str() else {
                    return Err(format!("Field '{}' must be text", field.label));
                };
                if field.required && !field.hidden && s.trim().is_empty() {
                    return Err(format!("Missing required field: {}", field.label));
                }
            }
            IntegrationFormFieldType::Boolean => {
                if !value.is_boolean() {
                    return Err(format!("Field '{}' must be a boolean toggle", field.label));
                }
            }
            IntegrationFormFieldType::Select => {
                let Some(s) = value.as_str() else {
                    return Err(format!("Field '{}' must select an option", field.label));
                };
                if !field.options.is_empty() && !field.options.iter().any(|o| o.value == s) {
                    return Err(format!(
                        "Invalid option '{}' for field '{}'",
                        s, field.label
                    ));
                }
            }
        }

        effective.insert(field.id.clone(), value.clone());
        validated.insert(field.id.clone(), value);
    }

    Ok(validated)
}

/// Converts a typed JSON form answer map into the `BTreeMap<String, String>` carried by
/// `opencode_core::ConnectEvent::SubmitForm`.
pub fn string_map_from_form_values(values: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in values {
        let encoded = match v {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            other => other.to_string(),
        };
        out.insert(k.clone(), encoded);
    }
    out
}

/// Reconstructs typed JSON values from `BTreeMap<String, String>` using `fields` definitions.
pub fn form_values_from_string_map(
    fields: &[IntegrationFormField],
    raw: &BTreeMap<String, String>,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (k, s) in raw {
        let field_type = fields
            .iter()
            .find(|f| f.id == *k)
            .map(|f| f.field_type)
            .unwrap_or(IntegrationFormFieldType::Text);
        let val = match field_type {
            IntegrationFormFieldType::Boolean => {
                Value::Bool(matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
            }
            IntegrationFormFieldType::Text
            | IntegrationFormFieldType::Secret
            | IntegrationFormFieldType::Select => Value::String(s.clone()),
        };
        out.insert(k.clone(), val);
    }
    out
}

/// Reads the string representation of a field's current value for single-line text input display.
pub fn form_field_display_string(answers: &BTreeMap<String, Value>, field_id: &str) -> String {
    match answers.get(field_id) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Reads a boolean field value with `false` default.
pub fn form_field_bool(answers: &BTreeMap<String, Value>, field_id: &str) -> bool {
    answers
        .get(field_id)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

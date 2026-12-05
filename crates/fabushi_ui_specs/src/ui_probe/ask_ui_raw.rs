//! Raw `ask_ui` JSON specification validators (`confirm`, `quick_replies`, `choice`, `form`).

use std::collections::HashSet;

use openbot_contracts::limits::{is_bounded_string, is_calendar_date};
use openbot_contracts::ui_blocks::{
    UI_BLOCK_LIMITS, UI_CONFIRM_ACTION_QUESTION_ID, is_ui_block_id,
};

use super::ask_ui::{CONFIRM_HOLD_MAX_MS, CONFIRM_HOLD_MIN_MS, UiBlockValidationError};

const RESERVED_LEGACY_IDS: [&str; 4] = [
    "botId",
    "recipientBotId",
    "recipientBotIds",
    "senderBotId",
];

pub(crate) fn check_ui_id(id: &str, context: &str) -> Result<(), UiBlockValidationError> {
    if id.is_empty() {
        return Err(UiBlockValidationError::new(
            "invalid_id",
            format!("{context} id cannot be empty"),
        ));
    }
    if id.starts_with('_') {
        return Err(UiBlockValidationError::new(
            "reserved_id",
            format!("{context} id '{id}' starting with underscore '_' is reserved and not allowed"),
        ));
    }
    if RESERVED_LEGACY_IDS.contains(&id) {
        return Err(UiBlockValidationError::new(
            "reserved_id",
            format!("{context} id '{id}' is a reserved legacy identifier and not allowed"),
        ));
    }
    if !is_ui_block_id(id) {
        return Err(UiBlockValidationError::new(
            "invalid_id",
            format!(
                "{context} id '{id}' is invalid: must be 1..={} ASCII [A-Za-z0-9_.:-]",
                UI_BLOCK_LIMITS.id
            ),
        ));
    }
    Ok(())
}

pub(crate) fn check_non_blank_str(
    val: Option<&serde_json::Value>,
    max_utf16: usize,
    label: &str,
) -> Result<String, UiBlockValidationError> {
    let raw = val.and_then(serde_json::Value::as_str).ok_or_else(|| {
        UiBlockValidationError::new("invalid_string", format!("{label} must be a string"))
    })?;
    if raw.trim().is_empty() {
        return Err(UiBlockValidationError::new(
            "blank_string",
            format!("{label} cannot be empty or blank"),
        ));
    }
    if !is_bounded_string(raw, max_utf16) {
        return Err(UiBlockValidationError::new(
            "string_limit",
            format!("{label} exceeds maximum length of {max_utf16} UTF-16 code units"),
        ));
    }
    Ok(raw.to_string())
}

fn check_string_options(
    val: Option<&serde_json::Value>,
    max_count: usize,
    context: &str,
) -> Result<Vec<String>, UiBlockValidationError> {
    let arr = val.and_then(serde_json::Value::as_array).ok_or_else(|| {
        UiBlockValidationError::new("invalid_options", format!("{context} options must be an array"))
    })?;
    if arr.is_empty() {
        return Err(UiBlockValidationError::new(
            "empty_options",
            format!("{context} options cannot be empty (at least 1 required, limit {max_count})"),
        ));
    }
    if arr.len() > max_count {
        return Err(UiBlockValidationError::new(
            "options_limit",
            format!(
                "{context} options exceed maximum limit of {max_count} (got {})",
                arr.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen_ci = HashSet::new();
    for (idx, item) in arr.iter().enumerate() {
        let s = check_non_blank_str(
            Some(item),
            UI_BLOCK_LIMITS.label,
            &format!("{context} option[{idx}]"),
        )?;
        if !seen_ci.insert(s.trim().to_lowercase()) {
            return Err(UiBlockValidationError::new(
                "duplicate_option",
                format!("{context} options contain duplicate label '{s}' (case-insensitive)"),
            ));
        }
        out.push(s);
    }
    Ok(out)
}

pub(crate) fn validate_raw_confirm(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<u32>, UiBlockValidationError> {
    check_non_blank_str(obj.get("title"), UI_BLOCK_LIMITS.title, "confirm title")?;

    let confirm_hold = if let Some(raw_hold) = obj.get("confirmHold") {
        let num = raw_hold.as_number().ok_or_else(|| {
            UiBlockValidationError::new(
                "invalid_confirm_hold",
                format!(
                    "confirmHold must be an integer between {CONFIRM_HOLD_MIN_MS} and {CONFIRM_HOLD_MAX_MS} ms"
                ),
            )
        })?;
        let Some(ms_u64) = num.as_u64() else {
            return Err(UiBlockValidationError::new(
                "invalid_confirm_hold",
                format!(
                    "confirmHold must be an integer between {CONFIRM_HOLD_MIN_MS} and {CONFIRM_HOLD_MAX_MS} ms (got non-integer or negative number)"
                ),
            ));
        };
        if ms_u64 < u64::from(CONFIRM_HOLD_MIN_MS) || ms_u64 > u64::from(CONFIRM_HOLD_MAX_MS) {
            return Err(UiBlockValidationError::new(
                "confirm_hold_range",
                format!(
                    "confirmHold {ms_u64} out of range: must be an integer between {CONFIRM_HOLD_MIN_MS} and {CONFIRM_HOLD_MAX_MS} ms"
                ),
            ));
        }
        Some(ms_u64 as u32)
    } else {
        None
    };

    if let Some(prev) = obj.get("preview") {
        check_non_blank_str(Some(prev), UI_BLOCK_LIMITS.preview, "confirm preview")?;
    }

    let actions = obj
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            UiBlockValidationError::new("invalid_actions", "confirm actions must be an array")
        })?;
    if actions.is_empty() {
        return Err(UiBlockValidationError::new(
            "empty_actions",
            "confirm actions cannot be empty (at least 1 required, at most 4 allowed)",
        ));
    }
    if actions.len() > UI_BLOCK_LIMITS.actions {
        return Err(UiBlockValidationError::new(
            "actions_limit",
            format!(
                "confirm actions exceed limit: at most {} actions allowed (got {})",
                UI_BLOCK_LIMITS.actions,
                actions.len()
            ),
        ));
    }
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    for (idx, act) in actions.iter().enumerate() {
        let aobj = act.as_object().ok_or_else(|| {
            UiBlockValidationError::new(
                "invalid_action",
                format!("confirm action[{idx}] must be an object"),
            )
        })?;
        let aid = aobj.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
        check_ui_id(aid, &format!("confirm action[{idx}]"))?;
        if !seen_ids.insert(aid.to_string()) {
            return Err(UiBlockValidationError::new(
                "duplicate_action_id",
                format!("confirm actions contain duplicate id '{aid}'"),
            ));
        }
        let lbl = check_non_blank_str(
            aobj.get("label"),
            UI_BLOCK_LIMITS.label,
            &format!("confirm action[{idx}] label"),
        )?;
        if !seen_labels.insert(lbl.trim().to_lowercase()) {
            return Err(UiBlockValidationError::new(
                "duplicate_action_label",
                format!("confirm actions contain duplicate label '{lbl}' (case-insensitive)"),
            ));
        }
    }

    if let Some(raw_fields) = obj.get("fields") {
        let fields = raw_fields.as_array().ok_or_else(|| {
            UiBlockValidationError::new("invalid_fields", "confirm fields must be an array")
        })?;
        if fields.len() > UI_BLOCK_LIMITS.confirm_fields {
            return Err(UiBlockValidationError::new(
                "confirm_fields_limit",
                format!(
                    "confirm fields exceed maximum limit of {} (got {})",
                    UI_BLOCK_LIMITS.confirm_fields,
                    fields.len()
                ),
            ));
        }
        let mut seen_selects = HashSet::new();
        for (idx, field) in fields.iter().enumerate() {
            let fobj = field.as_object().ok_or_else(|| {
                UiBlockValidationError::new(
                    "invalid_field",
                    format!("confirm field[{idx}] must be an object"),
                )
            })?;
            check_non_blank_str(
                fobj.get("label"),
                UI_BLOCK_LIMITS.label,
                &format!("confirm field[{idx}] label"),
            )?;
            if let Some(sel_val) = fobj.get("select") {
                let sel = sel_val.as_str().ok_or_else(|| {
                    UiBlockValidationError::new(
                        "invalid_select",
                        format!("confirm field[{idx}].select must be a string"),
                    )
                })?;
                if sel == UI_CONFIRM_ACTION_QUESTION_ID {
                    return Err(UiBlockValidationError::new(
                        "reserved_select_id",
                        "confirm field select='action' is reserved and not allowed",
                    ));
                }
                check_ui_id(sel, &format!("confirm field[{idx}].select"))?;
                if !seen_selects.insert(sel.to_string()) {
                    return Err(UiBlockValidationError::new(
                        "duplicate_select_id",
                        format!("confirm fields contain duplicate select id '{sel}'"),
                    ));
                }
                check_string_options(
                    fobj.get("options"),
                    UI_BLOCK_LIMITS.select_options,
                    &format!("confirm select field '{sel}'"),
                )?;
            } else {
                let v = fobj
                    .get("value")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        UiBlockValidationError::new(
                            "invalid_field_value",
                            format!("confirm field[{idx}].value must be a string"),
                        )
                    })?;
                if !is_bounded_string(v, UI_BLOCK_LIMITS.text) {
                    return Err(UiBlockValidationError::new(
                        "field_value_limit",
                        format!(
                            "confirm field[{idx}].value exceeds maximum limit of {}",
                            UI_BLOCK_LIMITS.text
                        ),
                    ));
                }
            }
        }
    }

    Ok(confirm_hold)
}

pub(crate) fn validate_raw_quick_replies(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), UiBlockValidationError> {
    if let Some(title) = obj.get("title") {
        check_non_blank_str(Some(title), UI_BLOCK_LIMITS.title, "quick_replies title")?;
    }
    let options = obj
        .get("options")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            UiBlockValidationError::new("invalid_options", "quick_replies options must be an array")
        })?;
    if options.is_empty() {
        return Err(UiBlockValidationError::new(
            "empty_options",
            format!(
                "quick_replies options cannot be empty (at least 1 required, limit {})",
                UI_BLOCK_LIMITS.quick_replies
            ),
        ));
    }
    if options.len() > UI_BLOCK_LIMITS.quick_replies {
        return Err(UiBlockValidationError::new(
            "options_limit",
            format!(
                "quick_replies options exceed maximum limit of {} (got {})",
                UI_BLOCK_LIMITS.quick_replies,
                options.len()
            ),
        ));
    }
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    for (idx, opt) in options.iter().enumerate() {
        let oobj = opt.as_object().ok_or_else(|| {
            UiBlockValidationError::new(
                "invalid_option",
                format!("quick_replies option[{idx}] must be an object"),
            )
        })?;
        let oid = oobj.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
        check_ui_id(oid, &format!("quick_replies option[{idx}]"))?;
        if !seen_ids.insert(oid.to_string()) {
            return Err(UiBlockValidationError::new(
                "duplicate_option_id",
                format!("quick_replies options contain duplicate id '{oid}'"),
            ));
        }
        let lbl = check_non_blank_str(
            oobj.get("label"),
            UI_BLOCK_LIMITS.label,
            &format!("quick_replies option[{idx}] label"),
        )?;
        if !seen_labels.insert(lbl.trim().to_lowercase()) {
            return Err(UiBlockValidationError::new(
                "duplicate_option_label",
                format!("quick_replies options contain duplicate label '{lbl}' (case-insensitive)"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_raw_choice(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), UiBlockValidationError> {
    check_non_blank_str(obj.get("title"), UI_BLOCK_LIMITS.title, "choice title")?;
    let multiple = obj
        .get("multiple")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let options = obj
        .get("options")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            UiBlockValidationError::new("invalid_options", "choice options must be an array")
        })?;
    if options.is_empty() {
        return Err(UiBlockValidationError::new(
            "empty_options",
            format!(
                "choice options cannot be empty (at least 1 required, limit {})",
                UI_BLOCK_LIMITS.choice_options
            ),
        ));
    }
    if options.len() > UI_BLOCK_LIMITS.choice_options {
        return Err(UiBlockValidationError::new(
            "options_limit",
            format!(
                "choice options exceed maximum limit of {} (got {})",
                UI_BLOCK_LIMITS.choice_options,
                options.len()
            ),
        ));
    }
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    let mut preselected = 0usize;
    for (idx, opt) in options.iter().enumerate() {
        let oobj = opt.as_object().ok_or_else(|| {
            UiBlockValidationError::new(
                "invalid_option",
                format!("choice option[{idx}] must be an object"),
            )
        })?;
        let oid = oobj.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
        check_ui_id(oid, &format!("choice option[{idx}]"))?;
        if !seen_ids.insert(oid.to_string()) {
            return Err(UiBlockValidationError::new(
                "duplicate_option_id",
                format!("choice options contain duplicate id '{oid}'"),
            ));
        }
        let lbl = check_non_blank_str(
            oobj.get("label"),
            UI_BLOCK_LIMITS.label,
            &format!("choice option[{idx}] label"),
        )?;
        if !seen_labels.insert(lbl.trim().to_lowercase()) {
            return Err(UiBlockValidationError::new(
                "duplicate_option_label",
                format!("choice options contain duplicate label '{lbl}' (case-insensitive)"),
            ));
        }
        if let Some(meta) = oobj.get("meta") {
            check_non_blank_str(
                Some(meta),
                UI_BLOCK_LIMITS.meta,
                &format!("choice option[{idx}] meta"),
            )?;
        }
        if oobj.get("selected").and_then(serde_json::Value::as_bool) == Some(true) {
            preselected += 1;
        }
    }
    if !multiple && preselected > 1 {
        return Err(UiBlockValidationError::new(
            "multiple_not_allowed",
            "choice allows at most one selected option when multiple is false",
        ));
    }
    Ok(())
}

pub(crate) fn validate_raw_form(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), UiBlockValidationError> {
    check_non_blank_str(obj.get("title"), UI_BLOCK_LIMITS.title, "form title")?;
    let fields = obj
        .get("fields")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            UiBlockValidationError::new("invalid_fields", "form fields must be an array")
        })?;
    if fields.is_empty() {
        return Err(UiBlockValidationError::new(
            "empty_fields",
            format!(
                "form fields cannot be empty (at least 1 required, limit {})",
                UI_BLOCK_LIMITS.form_fields
            ),
        ));
    }
    if fields.len() > UI_BLOCK_LIMITS.form_fields {
        return Err(UiBlockValidationError::new(
            "fields_limit",
            format!(
                "form fields exceed maximum limit of {} (got {})",
                UI_BLOCK_LIMITS.form_fields,
                fields.len()
            ),
        ));
    }
    let mut seen_ids = HashSet::new();
    for (idx, field) in fields.iter().enumerate() {
        let fobj = field.as_object().ok_or_else(|| {
            UiBlockValidationError::new(
                "invalid_field",
                format!("form field[{idx}] must be an object"),
            )
        })?;
        let fid = fobj.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
        check_ui_id(fid, &format!("form field[{idx}]"))?;
        if !seen_ids.insert(fid.to_string()) {
            return Err(UiBlockValidationError::new(
                "duplicate_field_id",
                format!("form fields contain duplicate id '{fid}'"),
            ));
        }
        let kind = fobj
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                UiBlockValidationError::new(
                    "invalid_field_kind",
                    format!("form field '{fid}' missing kind"),
                )
            })?;
        let is_secret = fobj.get("secret").and_then(serde_json::Value::as_bool) == Some(true);
        match kind {
            "text" => {
                check_non_blank_str(
                    fobj.get("label"),
                    UI_BLOCK_LIMITS.label,
                    &format!("text field '{fid}' label"),
                )?;
                if is_secret && fobj.get("value").is_some_and(|v| !v.is_null()) {
                    return Err(UiBlockValidationError::new(
                        "secret_prefill_forbidden",
                        format!("secret field '{fid}' cannot have a prefill value (not allowed)"),
                    ));
                }
            }
            "textarea" => {
                check_non_blank_str(
                    fobj.get("label"),
                    UI_BLOCK_LIMITS.label,
                    &format!("textarea field '{fid}' label"),
                )?;
                if is_secret {
                    return Err(UiBlockValidationError::new(
                        "secret_textarea_forbidden",
                        format!(
                            "secret is only allowed on single-line text fields, not textarea ('{fid}')"
                        ),
                    ));
                }
            }
            "segmented" => {
                let opts = check_string_options(
                    fobj.get("options"),
                    UI_BLOCK_LIMITS.segmented_options,
                    &format!("segmented field '{fid}'"),
                )?;
                if let Some(val) = fobj.get("value").and_then(serde_json::Value::as_str)
                    && !opts.iter().any(|o| o == val)
                {
                    return Err(UiBlockValidationError::new(
                        "invalid_default",
                        format!("segmented field '{fid}' default value '{val}' is not in options"),
                    ));
                }
            }
            "select" => {
                let opts = check_string_options(
                    fobj.get("options"),
                    UI_BLOCK_LIMITS.select_options,
                    &format!("select field '{fid}'"),
                )?;
                if let Some(val) = fobj.get("value").and_then(serde_json::Value::as_str)
                    && !opts.iter().any(|o| o == val)
                {
                    return Err(UiBlockValidationError::new(
                        "invalid_default",
                        format!("select field '{fid}' default value '{val}' is not in options"),
                    ));
                }
            }
            "date" => {
                check_non_blank_str(
                    fobj.get("label"),
                    UI_BLOCK_LIMITS.label,
                    &format!("date field '{fid}' label"),
                )?;
                if let Some(val) = fobj.get("value").and_then(serde_json::Value::as_str)
                    && !is_calendar_date(val)
                {
                    return Err(UiBlockValidationError::new(
                        "invalid_date",
                        format!(
                            "invalid date '{val}' on field '{fid}': not a valid Gregorian calendar date"
                        ),
                    ));
                }
            }
            other => {
                return Err(UiBlockValidationError::new(
                    "invalid_field_kind",
                    format!("unsupported form field kind '{other}' on field '{fid}'"),
                ));
            }
        }
    }
    Ok(())
}

//! Pure `ask_ui` block validation, secret redaction, and Vault autofill masking (`OB-F15`).

use std::collections::HashSet;
use std::fmt;

use openbot_contracts::limits::{is_calendar_date, utf16_len};
use openbot_contracts::ui_blocks::{
    UI_BLOCK_LIMITS, UI_BLOCK_TEXT_ACTION_ID, UI_BLOCK_VERSION, UI_CHOICE_VALUES_KEY,
    UI_VAULT_SECRET_FIELDS, UiBlockResponse, UiBlockSpec, UiBlockValue, UiBlockVaultRequest,
    UiFormField, ui_block_outcome_text, validate_ui_block_response,
};
use serde::{Deserialize, Serialize};

use super::ask_ui_raw::{
    validate_raw_choice, validate_raw_confirm, validate_raw_form, validate_raw_quick_replies,
};

pub const VAULT_MASKED_FIELDS: [&str; 3] = UI_VAULT_SECRET_FIELDS;
pub const CONFIRM_HOLD_MIN_MS: u32 = UI_BLOCK_LIMITS.hold_min_ms;
pub const CONFIRM_HOLD_MAX_MS: u32 = UI_BLOCK_LIMITS.hold_max_ms;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBlockValidationError {
    pub code: String,
    pub message: String,
}

impl UiBlockValidationError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for UiBlockValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for UiBlockValidationError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiBlockEvaluationResult {
    pub valid: bool,
    pub block_type: String,
    pub hold_accepted: bool,
    pub secret_redacted_in_storage: bool,
    pub vault_masked_fields: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sanitized_response: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_text: Option<String>,
}

pub fn redact_ui_block_response_for_storage(
    spec: &UiBlockSpec,
    response: &UiBlockResponse,
    vault: Option<&UiBlockVaultRequest>,
) -> (UiBlockResponse, bool) {
    let mut secret_ids: HashSet<&str> = HashSet::new();
    if let UiBlockSpec::Form { fields, .. } = spec {
        for f in fields {
            if f.is_secret() {
                secret_ids.insert(f.id());
            }
        }
    }
    if vault.is_some() {
        for masked in VAULT_MASKED_FIELDS {
            secret_ids.insert(masked);
        }
    }
    let mut sanitized = response.clone();
    let mut redacted = false;
    if let Some(vals) = sanitized.values.as_mut() {
        let keys_to_drop: Vec<String> = vals
            .keys()
            .filter(|k| secret_ids.contains(k.as_str()))
            .cloned()
            .collect();
        for key in keys_to_drop {
            vals.remove(&key);
            redacted = true;
        }
    }
    (sanitized, redacted)
}

pub fn validate_and_evaluate_ui_block(
    spec: &serde_json::Value,
    response: Option<&serde_json::Value>,
    hold_duration_ms: Option<u32>,
) -> Result<UiBlockEvaluationResult, UiBlockValidationError> {
    let serialized_spec = serde_json::to_string(spec).map_err(|e| {
        UiBlockValidationError::new("invalid_spec_json", format!("failed to serialize spec: {e}"))
    })?;
    if utf16_len(&serialized_spec) > UI_BLOCK_LIMITS.spec_json {
        return Err(UiBlockValidationError::new(
            "spec_size_limit",
            format!(
                "ui_block spec exceeds maximum JSON length of {} UTF-16 code units",
                UI_BLOCK_LIMITS.spec_json
            ),
        ));
    }
    let obj = spec.as_object().ok_or_else(|| {
        UiBlockValidationError::new("invalid_spec", "ui_block spec must be a JSON object")
    })?;

    if let Some(ver_val) = obj.get("version") {
        let Some(ver_u64) = ver_val.as_u64() else {
            return Err(UiBlockValidationError::new(
                "invalid_version",
                "ui_block version must be integer 1",
            ));
        };
        if ver_u64 != u64::from(UI_BLOCK_VERSION) {
            return Err(UiBlockValidationError::new(
                "unsupported_version",
                format!("unsupported ui_block version {ver_u64}: expected {UI_BLOCK_VERSION}"),
            ));
        }
    }

    let block_type = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            UiBlockValidationError::new(
                "missing_type",
                "ui_block spec requires string 'type' in confirm|quick_replies|choice|form",
            )
        })?;

    let confirm_hold_ms = match block_type {
        "confirm" => validate_raw_confirm(obj)?,
        "quick_replies" => {
            validate_raw_quick_replies(obj)?;
            None
        }
        "choice" => {
            validate_raw_choice(obj)?;
            None
        }
        "form" => {
            validate_raw_form(obj)?;
            None
        }
        other => {
            return Err(UiBlockValidationError::new(
                "invalid_type",
                format!(
                    "unsupported ui_block type '{other}': expected confirm|quick_replies|choice|form"
                ),
            ));
        }
    };

    let parsed_vault: Option<UiBlockVaultRequest> = if let Some(raw_vault) = obj.get("vault") {
        if block_type != "form" {
            return Err(UiBlockValidationError::new(
                "invalid_vault",
                "vault autofill metadata is only allowed on 'form' ui_block specs",
            ));
        }
        let v: UiBlockVaultRequest = serde_json::from_value(raw_vault.clone()).map_err(|e| {
            UiBlockValidationError::new("invalid_vault", format!("invalid vault request: {e}"))
        })?;
        Some(v)
    } else {
        None
    };

    let parsed_spec: UiBlockSpec = serde_json::from_value(spec.clone()).map_err(|e| {
        UiBlockValidationError::new("invalid_spec_schema", format!("invalid ui_block spec: {e}"))
    })?;
    if !parsed_spec.validate() {
        return Err(UiBlockValidationError::new(
            "invalid_spec",
            format!("ui_block spec '{block_type}' failed contract invariant validation"),
        ));
    }
    if let Some(ref vault_req) = parsed_vault
        && !vault_req.is_valid_for(&parsed_spec)
    {
        return Err(UiBlockValidationError::new(
            "invalid_vault",
            "vault autofill metadata failed contract validation",
        ));
    }

    let hold_accepted = match confirm_hold_ms {
        Some(required_ms) => hold_duration_ms.unwrap_or(0) >= required_ms,
        None => true,
    };

    let has_secret_field = matches!(
        &parsed_spec,
        UiBlockSpec::Form { fields, .. } if fields.iter().any(UiFormField::is_secret)
    ) || parsed_vault.is_some();

    let (sanitized_response, secret_redacted_in_storage, outcome_text) =
        if let Some(raw_resp) = response {
            let encoded_resp = serde_json::to_string(raw_resp).map_err(|e| {
                UiBlockValidationError::new(
                    "invalid_response",
                    format!("failed to serialize ui_block response: {e}"),
                )
            })?;
            if utf16_len(&encoded_resp) > UI_BLOCK_LIMITS.response_json {
                return Err(UiBlockValidationError::new(
                    "response_size_limit",
                    format!(
                        "ui_block response exceeds maximum length of {} UTF-16 code units",
                        UI_BLOCK_LIMITS.response_json
                    ),
                ));
            }
            let parsed_resp: UiBlockResponse =
                serde_json::from_value(raw_resp.clone()).map_err(|e| {
                    UiBlockValidationError::new(
                        "invalid_response_schema",
                        format!("invalid ui_block response: {e}"),
                    )
                })?;

            validate_response_details(&parsed_spec, &parsed_resp)?;

            let validated_live =
                validate_ui_block_response(&parsed_spec, &parsed_resp, false).ok_or_else(|| {
                    UiBlockValidationError::new(
                        "invalid_response",
                        format!("ui_block response is invalid for '{block_type}' specification"),
                    )
                })?;

            let (sanitized, redacted_any) = redact_ui_block_response_for_storage(
                &parsed_spec,
                &validated_live,
                parsed_vault.as_ref(),
            );
            let _stored_check =
                validate_ui_block_response(&parsed_spec, &sanitized, true).ok_or_else(|| {
                    UiBlockValidationError::new(
                        "invalid_stored_response",
                        "redacted ui_block response failed storage invariant validation",
                    )
                })?;
            let outcome = ui_block_outcome_text(&parsed_spec, &sanitized);
            let sanitized_json = serde_json::to_value(&sanitized).map_err(|e| {
                UiBlockValidationError::new(
                    "serialize_error",
                    format!("failed to encode sanitized response: {e}"),
                )
            })?;
            (
                Some(sanitized_json),
                redacted_any || has_secret_field,
                Some(outcome),
            )
        } else {
            (None, has_secret_field, None)
        };

    Ok(UiBlockEvaluationResult {
        valid: true,
        block_type: block_type.to_string(),
        hold_accepted,
        secret_redacted_in_storage,
        vault_masked_fields: VAULT_MASKED_FIELDS.iter().map(|s| (*s).to_string()).collect(),
        sanitized_response,
        outcome_text,
    })
}

fn validate_response_details(
    spec: &UiBlockSpec,
    resp: &UiBlockResponse,
) -> Result<(), UiBlockValidationError> {
    if resp.action_id == UI_BLOCK_TEXT_ACTION_ID {
        if let UiBlockSpec::QuickReplies { allow_text, .. } = spec
            && *allow_text == Some(false)
        {
            return Err(UiBlockValidationError::new(
                "text_reply_disallowed",
                "quick_replies has allowText=false; '_text' free-text response is not allowed",
            ));
        }
        let text = resp.text.as_deref().unwrap_or("");
        if text.trim().is_empty() {
            return Err(UiBlockValidationError::new(
                "blank_text_reply",
                "free-text '_text' response requires non-blank text",
            ));
        }
        return Ok(());
    }
    match spec {
        UiBlockSpec::Choice { multiple, .. } => {
            if *multiple != Some(true)
                && let Some(vals) = &resp.values
                && let Some(UiBlockValue::List(selected)) = vals.get(UI_CHOICE_VALUES_KEY)
                && selected.len() > 1
            {
                return Err(UiBlockValidationError::new(
                    "multiple_selection_forbidden",
                    format!(
                        "choice response selected {} options when multiple is false (single option required)",
                        selected.len()
                    ),
                ));
            }
        }
        UiBlockSpec::Form { fields, .. } => {
            if let Some(vals) = &resp.values {
                for field in fields {
                    if let UiFormField::Date { id, .. } = field
                        && let Some(UiBlockValue::Text(date_str)) = vals.get(id)
                        && !date_str.is_empty()
                        && !is_calendar_date(date_str)
                    {
                        return Err(UiBlockValidationError::new(
                            "invalid_date",
                            format!(
                                "invalid date '{date_str}' on calendar field '{id}': not a valid Gregorian calendar date (YYYY-MM-DD)"
                            ),
                        ));
                    }
                }
            }
        }
        UiBlockSpec::Confirm { .. } | UiBlockSpec::QuickReplies { .. } => {}
    }
    Ok(())
}

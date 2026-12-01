//! Strict RFC-9651 `atproto-accept-labelers` header parser, `atproto-content-labelers`
//! formatter, and self-label sanitization (`BSKY-F13`).

use std::collections::HashMap;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::label::{Label, RecordLabels};
use atproto_core::syntax::{Datetime, Did};

use crate::error::{AppViewError, AppViewResult};

/// Maximum number of labelers permitted in a single `atproto-accept-labelers` header.
pub const MAX_ACCEPTED_LABELERS: usize = 20;

/// System-only moderation labels stripped from user-authored `record.labels` (`selfLabels`).
pub const NO_SELF_LABELS: [&str; 4] = ["!takedown", "!hide", "!warn", "!suspend"];

/// Parsed entry from the `atproto-accept-labelers` RFC-9651 structured list header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedLabeler {
    pub did: Did,
    pub redact: bool,
}

/// Parses an optional `atproto-accept-labelers` header strictly per RFC-9651 & ATProto spec:
///
/// - Header omitted (`None`): returns `[default_labeler]` if configured, else empty.
/// - Header present & empty/whitespace (`Some("")`): returns `Ok(Vec::new())` (0 third-party labels).
/// - Duplicate DIDs: deduplicated preserving first-seen order, OR-ing `redact` (`true` wins).
/// - Parameters: `;redact` (`true`), `;redact=?1` (`true`), `;redact=?0` (`false`).
/// - Malformed DID or malformed parameter syntax: returns `Err(AppViewError::InvalidRequest)`.
pub fn parse_accept_labelers_header(
    header: Option<&str>,
    default_labeler: Option<&AcceptedLabeler>,
) -> AppViewResult<Vec<AcceptedLabeler>> {
    let Some(raw) = header else {
        return Ok(default_labeler.cloned().into_iter().collect());
    };

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let mut ordered: Vec<AcceptedLabeler> = Vec::new();
    let mut index_by_did: HashMap<Did, usize> = HashMap::new();

    for raw_item in trimmed.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            return Err(AppViewError::InvalidRequest(
                "atproto-accept-labelers contains empty list entry".to_owned(),
            ));
        }

        let mut segments = item.split(';');
        let did_raw = segments.next().unwrap_or("").trim();
        if did_raw.is_empty() {
            return Err(AppViewError::InvalidRequest(
                "atproto-accept-labelers entry is missing DID".to_owned(),
            ));
        }

        let did = Did::parse(did_raw).map_err(|_| {
            AppViewError::InvalidRequest(format!(
                "invalid DID '{did_raw}' in atproto-accept-labelers"
            ))
        })?;

        let mut redact = false;
        for raw_param in segments {
            let param = raw_param.trim();
            if param.is_empty() {
                return Err(AppViewError::InvalidRequest(
                    "malformed empty parameter in atproto-accept-labelers".to_owned(),
                ));
            }
            if let Some((key_raw, val_raw)) = param.split_once('=') {
                let key = key_raw.trim();
                let val = val_raw.trim();
                if !is_valid_sf_key(key) || val.is_empty() {
                    return Err(AppViewError::InvalidRequest(format!(
                        "malformed RFC-9651 parameter '{param}' in atproto-accept-labelers"
                    )));
                }
                if key == "redact" {
                    match val {
                        "?1" => redact = true,
                        "?0" => redact = false,
                        _ => {
                            return Err(AppViewError::InvalidRequest(format!(
                                "invalid boolean value '{val}' for redact parameter (expected ?1 or ?0)"
                            )));
                        }
                    }
                } else if !is_valid_sf_param_value(val) {
                    return Err(AppViewError::InvalidRequest(format!(
                        "malformed RFC-9651 parameter value '{val}' in atproto-accept-labelers"
                    )));
                }
            } else {
                if !is_valid_sf_key(param) {
                    return Err(AppViewError::InvalidRequest(format!(
                        "malformed RFC-9651 parameter key '{param}' in atproto-accept-labelers"
                    )));
                }
                if param == "redact" {
                    redact = true;
                }
            }
        }

        if let Some(&idx) = index_by_did.get(&did) {
            ordered[idx].redact |= redact;
        } else {
            if ordered.len() >= MAX_ACCEPTED_LABELERS {
                return Err(AppViewError::InvalidRequest(format!(
                    "atproto-accept-labelers exceeds maximum of {MAX_ACCEPTED_LABELERS} labelers"
                )));
            }
            let idx = ordered.len();
            index_by_did.insert(did.clone(), idx);
            ordered.push(AcceptedLabeler { did, redact });
        }
    }

    Ok(ordered)
}

/// Formats accepted labelers into the canonical `atproto-content-labelers` response header.
pub fn format_content_labelers_header(labelers: &[AcceptedLabeler]) -> String {
    labelers
        .iter()
        .map(|entry| {
            if entry.redact {
                format!("{};redact", entry.did)
            } else {
                entry.did.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Returns `true` if a label value is forbidden from appearing in user self-labels.
pub fn is_no_self_label(val: &str) -> bool {
    let lower = val.trim().to_ascii_lowercase();
    NO_SELF_LABELS.contains(&lower.as_str())
}

/// Returns `true` if a label value triggers redaction when issued by a `;redact` labeler.
pub fn is_redacting_label_val(val: &str) -> bool {
    matches!(val, "!takedown" | "!suspend")
}

/// Extracts and sanitizes user self-labels from a record's `labels` union.
///
/// Strips `no-self` system labels (`!takedown`, `!hide`, `!warn`, `!suspend`) so a user
/// can never forge takedown/suspend moderation actions on their own records, while
/// preserving valid self-labels (`porn`, `sexual`, `nudity`, `graphic-media`, `bot`,
/// `!no-unauthenticated`).
pub fn sanitize_self_labels(
    raw: Option<&RecordLabels>,
    src: &Did,
    uri: &str,
    cid: Option<CidV1>,
    cts: Datetime,
) -> Vec<Label> {
    let Some(RecordLabels::SelfLabels(self_labels)) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in &self_labels.values {
        let val = entry.val.trim();
        if val.is_empty() || val.len() > 128 || is_no_self_label(val) {
            continue;
        }
        out.push(Label {
            ver: Some(1),
            src: src.clone(),
            uri: uri.to_owned(),
            cid: cid.clone(),
            val: val.to_owned(),
            neg: None,
            cts: cts.clone(),
            exp: None,
            sig: None,
        });
    }
    out
}

/// Extracts sanitized self-label strings from raw record JSON (`record.labels.values[].val`).
pub fn extract_sanitized_self_label_vals(record: &serde_json::Value) -> Vec<String> {
    let Some(labels_obj) = record.get("labels") else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_value::<RecordLabels>(labels_obj.clone()) else {
        return Vec::new();
    };
    let RecordLabels::SelfLabels(self_labels) = parsed;
    let mut vals = Vec::new();
    for item in self_labels.values {
        let v = item.val.trim();
        if !v.is_empty() && v.len() <= 128 && !is_no_self_label(v) && !vals.iter().any(|x| x == v)
        {
            vals.push(v.to_owned());
        }
    }
    vals
}

fn is_valid_sf_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == b'*') {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'*')
    })
}

fn is_valid_sf_param_value(val: &str) -> bool {
    if val == "?0" || val == "?1" {
        return true;
    }
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        return !val[1..val.len() - 1].contains('"');
    }
    let mut bytes = val.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if first.is_ascii_digit() || first == b'-' {
        return bytes.all(|b| b.is_ascii_digit() || b == b'.');
    }
    if !(first.is_ascii_alphabetic() || first == b'*') {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b':'
                    | b'/'
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_labelers_rfc9651_parsing_and_dedup() {
        let default = AcceptedLabeler {
            did: Did::parse("did:web:ozone.local").unwrap(),
            redact: true,
        };
        // Omitted -> default
        let omitted = parse_accept_labelers_header(None, Some(&default)).unwrap();
        assert_eq!(omitted, vec![default.clone()]);

        // Empty -> zero labelers
        let empty = parse_accept_labelers_header(Some(""), Some(&default)).unwrap();
        assert!(empty.is_empty());

        // Duplicate DIDs union redact (true wins)
        let dup = parse_accept_labelers_header(
            Some("did:plc:aaaa1111bbbb2222cccc3333, did:plc:aaaa1111bbbb2222cccc3333;redact"),
            Some(&default),
        )
        .unwrap();
        assert_eq!(dup.len(), 1);
        assert!(dup[0].redact);
        assert_eq!(
            format_content_labelers_header(&dup),
            "did:plc:aaaa1111bbbb2222cccc3333;redact"
        );

        // Explicit ?0 and ?1
        let explicit = parse_accept_labelers_header(
            Some("did:web:a.example;redact=?0, did:web:b.example;redact=?1"),
            None,
        )
        .unwrap();
        assert!(!explicit[0].redact);
        assert!(explicit[1].redact);

        // Invalid syntax -> 400
        assert!(parse_accept_labelers_header(Some(";;;bad==="), None).is_err());
        assert!(parse_accept_labelers_header(Some("not-a-valid-did;;;===="), None).is_err());
        assert!(parse_accept_labelers_header(Some("did:web:a.example;redact=yes"), None).is_err());
        assert!(parse_accept_labelers_header(Some("did:web:a.example,"), None).is_err());
    }

    #[test]
    fn self_label_sanitization_strips_system_labels() {
        let rec = serde_json::json!({
            "labels": {
                "$type": "com.atproto.label.defs#selfLabels",
                "values": [
                    {"val": "!takedown"},
                    {"val": "!suspend"},
                    {"val": "!hide"},
                    {"val": "!warn"},
                    {"val": "bot"},
                    {"val": "nudity"}
                ]
            }
        });
        let vals = extract_sanitized_self_label_vals(&rec);
        assert_eq!(vals, vec!["bot".to_owned(), "nudity".to_owned()]);
    }
}

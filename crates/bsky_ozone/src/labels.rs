//! Strict ATProto label validation, policy declarations, DRISL-CBOR signing, and active label resolution.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use atproto_core::cid::CidV1;
use atproto_core::crypto::SigningKey;
use atproto_core::label::{LABEL_VERSION_V1, MAX_LABEL_VAL_LEN, SignedLabel, UnsignedLabel};
use atproto_core::lexicon::app_bsky::labeler::LabelerPolicies;
use atproto_core::lexicon::com_atproto::label::{
    KNOWN_GLOBAL_LABELS, Label, LabelValue, LabelValueDefinition, LabelValueDefinitionStrings,
};
use atproto_core::lexicon::com_atproto::moderation::ModerationReasonType;
use atproto_core::syntax::{Datetime, Did, Language};

use crate::error::{OzoneError, OzoneResult};

/// Custom community & AI-bot label values supported in addition to ATProto global labels.
pub const CUSTOM_COMMUNITY_LABELS: &[&str] = &[
    "spam",
    "ai-generated",
    "bot-unverified",
    "bot-verified",
    "creation-approved",
    "creation-pending-review",
];

/// Validates a label value strictly against `^[!]?[a-z0-9-]+$` and `1..=128` UTF-8 bytes.
///
/// Rejects empty strings, strings exceeding 128 bytes, uppercase characters, whitespace,
/// underscores, punctuation other than leading `!` and `-`, and bare `"!"`.
pub fn validate_label_value(val: &str) -> OzoneResult<()> {
    if val.is_empty() || val.len() > MAX_LABEL_VAL_LEN {
        return Err(OzoneError::InvalidLabel(format!(
            "label value length {} must be in 1..={MAX_LABEL_VAL_LEN} bytes",
            val.len()
        )));
    }
    let body = val.strip_prefix('!').unwrap_or(val);
    if body.is_empty() {
        return Err(OzoneError::InvalidLabel(
            "label value must contain at least one character after '!'".to_owned(),
        ));
    }
    if !body
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(OzoneError::InvalidLabel(format!(
            "label value '{val}' contains invalid characters (allowed: ^[!]?[a-z0-9-]+$)"
        )));
    }
    Ok(())
}

/// Validates a `com.atproto.moderation.createReport` reason type against the strict allowlist.
pub fn validate_report_reason_type(reason: &ModerationReasonType) -> OzoneResult<()> {
    match reason {
        ModerationReasonType::ReasonSpam
        | ModerationReasonType::ReasonViolation
        | ModerationReasonType::ReasonMisleading
        | ModerationReasonType::ReasonSexual
        | ModerationReasonType::ReasonRude
        | ModerationReasonType::ReasonOther
        | ModerationReasonType::ReasonAppeal
        | ModerationReasonType::ReasonMisleadingBot => Ok(()),
        ModerationReasonType::Other(raw) => Err(OzoneError::InvalidRequest(format!(
            "unsupported moderation reasonType '{raw}'"
        ))),
    }
}

/// Signs a single ATProto label using canonical DRISL-CBOR preimage (`ver=1`, no `$type`, no `neg: false`).
///
/// Validates `val` strictly before signing so invalid labels are rejected prior to cryptography.
#[allow(clippy::too_many_arguments)]
pub fn sign_label(
    signing_key: &SigningKey,
    src: &Did,
    uri: &str,
    cid: Option<CidV1>,
    val: &str,
    neg: bool,
    cts: Datetime,
    exp: Option<Datetime>,
) -> OzoneResult<SignedLabel> {
    validate_label_value(val)?;
    if uri.trim().is_empty() {
        return Err(OzoneError::InvalidRequest(
            "label subject uri must not be empty".to_owned(),
        ));
    }
    let unsigned = UnsignedLabel {
        ver: LABEL_VERSION_V1,
        src: src.clone(),
        uri: uri.to_owned(),
        cid,
        val: val.to_owned(),
        neg,
        cts,
        exp,
    };
    Ok(unsigned.sign(signing_key)?)
}

/// Matches a subject URI against an ATProto `queryLabels` `uriPattern`.
///
/// Supports `"*"` (match all), trailing wildcard prefix (`"at://did:plc:abc/*"` or `"did:plc:abc*"`),
/// and exact string equality.
pub fn uri_matches_pattern(uri: &str, pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        uri.starts_with(prefix)
    } else {
        uri == pattern
    }
}

/// Resolves active labels from an ascending-`seq` stream of historical label emissions.
///
/// For each `(src, uri, val)` key, the latest sequence entry wins. Negated labels (`neg == Some(true)`)
/// and expired labels (`exp <= now`) are excluded from the active set.
pub fn resolve_active_labels(ordered_labels: Vec<Label>, now: &DateTime<Utc>) -> Vec<Label> {
    let mut latest: BTreeMap<(String, String, String), Label> = BTreeMap::new();
    for label in ordered_labels {
        let key = (
            label.src.as_str().to_owned(),
            label.uri.clone(),
            label.val.clone(),
        );
        latest.insert(key, label);
    }

    latest
        .into_values()
        .filter(|lbl| {
            if lbl.neg == Some(true) {
                return false;
            }
            if let Some(exp) = &lbl.exp
                && exp.to_utc_chrono() <= *now
            {
                return false;
            }
            true
        })
        .collect()
}

/// Builds the full default [`LabelerPolicies`] declaring all ATProto global labels (including `"bot"`)
/// and custom community/AI-bot label definitions for `app.bsky.labeler.service`.
pub fn default_labeler_policies() -> LabelerPolicies {
    let mut label_values: Vec<LabelValue> = KNOWN_GLOBAL_LABELS
        .iter()
        .map(|v| LabelValue::from_val(v))
        .collect();
    for custom in CUSTOM_COMMUNITY_LABELS {
        label_values.push(LabelValue::from_val(custom));
    }

    let en = match Language::parse("en") {
        Ok(lang) => lang,
        Err(_) => unreachable!("'en' is a statically valid BCP-47 tag"),
    };
    let def = |id: &str,
               severity: &str,
               blurs: &str,
               default_setting: &str,
               name: &str,
               desc: &str| {
        LabelValueDefinition {
            identifier: id.to_owned(),
            severity: severity.to_owned(),
            blurs: blurs.to_owned(),
            default_setting: Some(default_setting.to_owned()),
            adult_only: Some(false),
            locales: vec![LabelValueDefinitionStrings {
                lang: en.clone(),
                name: name.to_owned(),
                description: desc.to_owned(),
            }],
        }
    };

    let definitions = vec![
        def(
            "bot",
            "inform",
            "none",
            "warn",
            "Automated Account",
            "First-class automated AI bot account operating on the community.",
        ),
        def(
            "spam",
            "alert",
            "content",
            "hide",
            "Spam",
            "Unsolicited bulk, scam, phishing, or repetitive duplicate content.",
        ),
        def(
            "ai-generated",
            "inform",
            "none",
            "warn",
            "AI Generated",
            "Content authored or synthesized with assistance from an AI model.",
        ),
        def(
            "bot-unverified",
            "inform",
            "none",
            "warn",
            "Unverified Bot",
            "Automated bot account not yet verified by community moderators.",
        ),
        def(
            "bot-verified",
            "inform",
            "none",
            "ignore",
            "Verified Bot",
            "Community-verified first-class AI bot account.",
        ),
        def(
            "creation-approved",
            "inform",
            "none",
            "ignore",
            "Approved Creation",
            "User or AI-bot creation reviewed and approved for public vertical discovery.",
        ),
        def(
            "creation-pending-review",
            "inform",
            "none",
            "warn",
            "Creation Pending Review",
            "User or AI-bot creation awaiting moderator safety review.",
        ),
    ];

    LabelerPolicies {
        label_values,
        label_value_definitions: Some(definitions),
    }
}

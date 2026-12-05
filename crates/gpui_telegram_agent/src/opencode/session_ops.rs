//! Session fork from any message, self-contained JSON export/import with adaptive page
//! shrinking (`200 -> 50 -> 10 -> 1` on a 32 MiB inline budget), and read-only share/unshare
//! snapshots with automatic secret and bearer-token redaction (`OC-F21`).

use crate::hermes::state_db::{
    AppendMessageRequest, CreateSessionRequest, HermesStateStore, MessageRecord, SessionRecord,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use thiserror::Error;

/// Default inline JSON page budget (32 MiB) triggering adaptive page shrinking.
pub const MAX_INLINE_EXPORT_BYTES: usize = 32 * 1024 * 1024;

/// Elevated inline budget used when adaptive export has shrunk down to `page_limit == 1`.
pub const SINGLE_MESSAGE_INLINE_LIMIT: usize = 128 * 1024 * 1024;

/// Adaptive page-size ladder used when exporting large or screenshot-heavy sessions.
pub const EXPORT_PAGE_LIMITS: [usize; 4] = [200, 50, 10, 1];

/// KV namespace inside [`HermesStateStore`] storing published read-only session share snapshots.
pub const SESSION_SHARES_KV_NAMESPACE: &str = "opencode_session_shares";

const LOGICAL_IDS_META_KEY: &str = "opencode_logical_message_ids";

/// Returns the next smaller page size along the `200 -> 50 -> 10 -> 1` adaptive shrink ladder.
pub const fn next_export_page_limit(current: usize) -> Option<usize> {
    if current > 50 {
        Some(50)
    } else if current > 10 {
        Some(10)
    } else if current > 1 {
        Some(1)
    } else {
        None
    }
}

/// Typed errors for session fork, export, import, and share operations.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SessionOpsError {
    #[error("Session '{session_id}' not found")]
    SessionNotFound { session_id: String },

    #[error("Message '{message_id}' not found in session '{session_id}' for fork")]
    MessageNotFound {
        session_id: String,
        message_id: String,
    },

    #[error("Invalid session import payload: {reason}")]
    InvalidImport { reason: String },

    #[error("Single exported message exceeds inline limit ({bytes} > {limit} bytes)")]
    PayloadTooLarge { bytes: usize, limit: usize },

    #[error("Shared session snapshot '{share_id}' not found or revoked")]
    ShareNotFound { share_id: String },

    #[error("Storage error during session operation: {message}")]
    StorageError { message: String },
}

/// Self-contained session header inside an exported `{info, messages}` JSON document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportSessionInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_mode: String,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_from_seq: Option<i64>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub message_count: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub total_cost_usd: f64,
    #[serde(default)]
    pub metadata: Value,
}

/// Self-contained message entry inside an exported `{info, messages}` JSON document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportMessage {
    pub id: String,
    pub seq: i64,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub token_count: i64,
    #[serde(default)]
    pub created_at: i64,
}

/// Telemetry recording adaptive page-shrinking behavior during export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPaginationMeta {
    pub max_inline_bytes: usize,
    pub initial_page_limit: usize,
    pub page_sizes_used: Vec<usize>,
    pub shrink_events: usize,
    pub total_messages: usize,
    pub total_bytes: usize,
    pub inline_media_only: bool,
}

/// Self-contained exported session document (`{info, messages}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportSessionDocument {
    pub schema_version: u32,
    pub info: ExportSessionInfo,
    pub messages: Vec<ExportMessage>,
    pub export_meta: ExportPaginationMeta,
}

/// Request for [`fork_session`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkSessionRequest {
    pub source_session_id: String,
    #[serde(default, alias = "before")]
    pub before_message_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub owner_user_id: Option<String>,
}

/// Result returned by [`fork_session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForkSessionResult {
    pub ok: bool,
    pub session_id: String,
    pub id: String,
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_message_id: Option<String>,
    pub copied_messages: usize,
    pub info: ExportSessionInfo,
}

/// Result returned by [`import_session_value`] / [`import_session_json_str`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportSessionResult {
    pub ok: bool,
    pub session_id: String,
    pub id: String,
    pub imported_messages: usize,
    pub info: ExportSessionInfo,
}

/// Published read-only redacted snapshot served by `GET /api/v1/hermes/shares/{token}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedSessionSnapshot {
    pub share_id: String,
    pub session_id: String,
    pub read_only: bool,
    pub redacted: bool,
    pub redactions_count: usize,
    pub created_at_ms: i64,
    pub info: ExportSessionInfo,
    pub messages: Vec<ExportMessage>,
}

/// Response returned by [`share_session`] (`POST /api/v1/hermes/sessions/{id}/share`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareSessionResult {
    pub ok: bool,
    pub share_id: String,
    pub share_token: String,
    pub id: String,
    pub session_id: String,
    pub url: String,
    pub share_url: String,
    pub shared: bool,
    pub read_only: bool,
    pub redactions_count: usize,
    pub created_at_ms: i64,
}

/// Response returned by [`unshare_session`] (`DELETE /api/v1/hermes/sessions/{id}/share`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnshareSessionResult {
    pub ok: bool,
    pub session_id: String,
    pub shared: bool,
    pub unshared: bool,
    pub revoked_share_ids: Vec<String>,
}

/// Ensures a session record exists in `store` (creating a lightweight session if missing),
/// attaching `owner_user_id` into metadata when supplied.
pub fn ensure_session_record(
    store: &HermesStateStore,
    session_id: &str,
    owner_user_id: Option<&str>,
) -> Result<SessionRecord, SessionOpsError> {
    if let Some(existing) = store
        .get_session(session_id)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
    {
        return Ok(existing);
    }
    let mut meta = Map::new();
    if let Some(uid) = owner_user_id {
        meta.insert("owner_user_id".to_string(), Value::String(uid.to_string()));
    }
    store
        .create_session(CreateSessionRequest {
            id: Some(session_id.to_string()),
            source: Some("opencode".to_string()),
            model: Some("default".to_string()),
            api_mode: Some("local_hermes".to_string()),
            title: Some(format!("Session {session_id}")),
            metadata: Some(Value::Object(meta)),
            ..Default::default()
        })
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })
}

/// Forks `req.source_session_id` into a new independent session containing strictly the
/// messages **before** `req.before_message_id` (or all messages when `before_message_id` is `None`).
/// Returns [`SessionOpsError::MessageNotFound`] if `before_message_id` does not exist in source.
pub fn fork_session(
    store: &HermesStateStore,
    req: &ForkSessionRequest,
) -> Result<ForkSessionResult, SessionOpsError> {
    let source = store
        .get_session(&req.source_session_id)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .ok_or_else(|| SessionOpsError::SessionNotFound {
            session_id: req.source_session_id.clone(),
        })?;

    let all_messages =
        store
            .get_messages(&source.id, None)
            .map_err(|e| SessionOpsError::StorageError {
                message: e.to_string(),
            })?;
    let source_logical_map = parse_logical_id_map(&source.metadata_json);

    let slice_end = match req
        .before_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(target_id) => {
            let pos = all_messages.iter().position(|msg| {
                msg.id == target_id
                    || source_logical_map
                        .get(&msg.id)
                        .is_some_and(|logical| logical == target_id)
            });
            match pos {
                Some(idx) => idx,
                None => {
                    return Err(SessionOpsError::MessageNotFound {
                        session_id: source.id,
                        message_id: target_id.to_string(),
                    });
                }
            }
        }
        None => all_messages.len(),
    };

    let selected = &all_messages[..slice_end];
    let branch_from_seq = selected.last().map(|m| m.seq);
    let fork_id = format!("fork_{}", uuid::Uuid::new_v4().simple());

    let mut fork_meta: Value =
        serde_json::from_str(&source.metadata_json).unwrap_or_else(|_| json!({}));
    if !fork_meta.is_object() {
        fork_meta = json!({});
    }
    let mut new_logical_map = Map::new();
    let mut cloned_reqs = Vec::with_capacity(selected.len());
    for msg in selected {
        let new_db_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        let logical = source_logical_map
            .get(&msg.id)
            .cloned()
            .unwrap_or_else(|| msg.id.clone());
        new_logical_map.insert(new_db_id.clone(), Value::String(logical));
        cloned_reqs.push(AppendMessageRequest {
            id: Some(new_db_id),
            session_id: fork_id.clone(),
            role: msg.role.clone(),
            content: msg.content.clone(),
            reasoning: msg.reasoning.clone(),
            tool_calls_json: msg.tool_calls_json.clone(),
            tool_call_id: msg.tool_call_id.clone(),
            tool_name: msg.tool_name.clone(),
            token_count: msg.token_count,
            created_at: Some(msg.created_at),
        });
    }
    if let Some(obj) = fork_meta.as_object_mut() {
        obj.insert(
            LOGICAL_IDS_META_KEY.to_string(),
            Value::Object(new_logical_map),
        );
        if let Some(uid) = &req.owner_user_id {
            obj.insert("owner_user_id".to_string(), Value::String(uid.clone()));
        }
        obj.insert(
            "forked_from_session_id".to_string(),
            Value::String(source.id.clone()),
        );
    }

    let fork_title = req.title.clone().or_else(|| {
        source
            .title
            .as_ref()
            .map(|t| format!("{t} (fork)"))
            .or_else(|| Some(format!("Fork of {}", source.id)))
    });

    let active_toolsets: Option<Vec<String>> =
        serde_json::from_str(&source.active_toolsets_json).ok();
    let created = store
        .create_session(CreateSessionRequest {
            id: Some(fork_id.clone()),
            chat_id: source.chat_id,
            bot_id: source.bot_id.clone(),
            source: Some(source.source.clone()),
            model: Some(source.model.clone()),
            api_mode: Some(source.api_mode.clone()),
            title: fork_title,
            parent_session_id: Some(source.id.clone()),
            branch_from_seq,
            system_prompt_hash: source.system_prompt_hash.clone(),
            active_toolsets,
            metadata: Some(fork_meta),
        })
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?;

    for msg_req in cloned_reqs {
        store
            .append_message(msg_req)
            .map_err(|e| SessionOpsError::StorageError {
                message: e.to_string(),
            })?;
    }

    let refreshed = store
        .get_session(&created.id)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .unwrap_or(created);
    let info = session_record_to_export_info(&refreshed);

    Ok(ForkSessionResult {
        ok: true,
        session_id: refreshed.id.clone(),
        id: refreshed.id,
        parent_session_id: source.id,
        before_message_id: req.before_message_id.clone(),
        copied_messages: selected.len(),
        info,
    })
}

/// Exports `session_id` into a self-contained `{info, messages}` JSON document using adaptive
/// page shrinking (`200 -> 50 -> 10 -> 1`) on the default 32 MiB inline budget.
pub fn export_session(
    store: &HermesStateStore,
    session_id: &str,
) -> Result<ExportSessionDocument, SessionOpsError> {
    export_session_with_budget(
        store,
        session_id,
        MAX_INLINE_EXPORT_BYTES,
        SINGLE_MESSAGE_INLINE_LIMIT,
    )
}

/// Exports `session_id` with configurable inline page budget (`200 -> 50 -> 10 -> 1` adaptive
/// shrinking whenever a serialized page exceeds `max_inline_bytes`), omitting external
/// `experimental-media-uri` references so the output stays self-contained.
pub fn export_session_with_budget(
    store: &HermesStateStore,
    session_id: &str,
    max_inline_bytes: usize,
    single_message_limit: usize,
) -> Result<ExportSessionDocument, SessionOpsError> {
    let session = store
        .get_session(session_id)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .ok_or_else(|| SessionOpsError::SessionNotFound {
            session_id: session_id.to_string(),
        })?;

    let logical_map = parse_logical_id_map(&session.metadata_json);
    let all_records =
        store
            .get_messages(session_id, None)
            .map_err(|e| SessionOpsError::StorageError {
                message: e.to_string(),
            })?;
    let max_seq = all_records.last().map(|m| m.seq).unwrap_or(0);

    let mut exported_messages: Vec<ExportMessage> = Vec::with_capacity(all_records.len());
    let mut page_sizes_used: Vec<usize> = Vec::new();
    let mut shrink_events = 0usize;
    let mut total_bytes = 0usize;
    let mut page_limit = EXPORT_PAGE_LIMITS[0]; // 200
    let mut cursor_seq = all_records.first().map(|m| m.seq).unwrap_or(1);

    while !all_records.is_empty() && cursor_seq <= max_seq {
        let end_seq = cursor_seq.saturating_add(page_limit as i64).saturating_sub(1);
        let page_records = store
            .get_messages_range(session_id, cursor_seq, end_seq)
            .map_err(|e| SessionOpsError::StorageError {
                message: e.to_string(),
            })?;

        if page_records.is_empty() {
            // Advance across any sequence gap cleanly.
            match all_records.iter().find(|m| m.seq > end_seq) {
                Some(next_rec) => {
                    cursor_seq = next_rec.seq;
                    continue;
                }
                None => break,
            }
        }

        let candidate: Vec<ExportMessage> = page_records
            .iter()
            .map(|r| record_to_export_message(r, &logical_map))
            .collect();
        let serialized_len = serde_json::to_vec(&candidate)
            .map(|buf| buf.len())
            .unwrap_or(usize::MAX);

        if serialized_len > max_inline_bytes {
            if let Some(smaller_limit) = next_export_page_limit(page_limit) {
                page_limit = smaller_limit;
                shrink_events += 1;
                continue;
            }
            if serialized_len > single_message_limit {
                return Err(SessionOpsError::PayloadTooLarge {
                    bytes: serialized_len,
                    limit: single_message_limit,
                });
            }
        }

        let last_seq = page_records
            .last()
            .map(|m| m.seq)
            .unwrap_or(end_seq);
        page_sizes_used.push(page_limit);
        total_bytes = total_bytes.saturating_add(serialized_len);
        exported_messages.extend(candidate);
        cursor_seq = last_seq.saturating_add(1);
    }

    let mut info = session_record_to_export_info(&session);
    info.message_count = exported_messages.len() as i64;
    let total_messages = exported_messages.len();

    Ok(ExportSessionDocument {
        schema_version: 1,
        info,
        messages: exported_messages,
        export_meta: ExportPaginationMeta {
            max_inline_bytes,
            initial_page_limit: EXPORT_PAGE_LIMITS[0],
            page_sizes_used,
            shrink_events,
            total_messages,
            total_bytes,
            inline_media_only: true,
        },
    })
}

/// Parses and imports a raw JSON session document (`{info, messages}`), strictly rejecting
/// malformed JSON or schema violations without mutating existing sessions.
pub fn import_session_json_str(
    store: &HermesStateStore,
    raw_json: &str,
    owner_user_id: Option<&str>,
) -> Result<ImportSessionResult, SessionOpsError> {
    let parsed: Value = serde_json::from_str(raw_json).map_err(|e| {
        SessionOpsError::InvalidImport {
            reason: format!("Malformed session JSON: {e}"),
        }
    })?;
    import_session_value(store, &parsed, owner_user_id)
}

/// Validates and imports a parsed JSON [`Value`] matching `{info: object, messages: array}`.
pub fn import_session_value(
    store: &HermesStateStore,
    payload: &Value,
    owner_user_id: Option<&str>,
) -> Result<ImportSessionResult, SessionOpsError> {
    let root = payload
        .as_object()
        .ok_or_else(|| SessionOpsError::InvalidImport {
            reason: "Top-level session import payload must be a JSON object".to_string(),
        })?;

    let info_obj = root
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(|| SessionOpsError::InvalidImport {
            reason: "Field 'info' must be a JSON object".to_string(),
        })?;

    let messages_arr = root
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| SessionOpsError::InvalidImport {
            reason: "Field 'messages' must be a JSON array".to_string(),
        })?;

    // Pre-validate every message BEFORE writing anything to SQLite so invalid payloads
    // never leave half-imported or corrupted sessions behind.
    let mut validated_msgs = Vec::with_capacity(messages_arr.len());
    for (idx, item) in messages_arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| SessionOpsError::InvalidImport {
                reason: format!("messages[{idx}] must be a JSON object"),
            })?;
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SessionOpsError::InvalidImport {
                reason: format!("messages[{idx}].role must be a non-empty string"),
            })?
            .to_string();
        let content = match obj.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let logical_id = obj
            .get("id")
            .or_else(|| obj.get("message_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let reasoning = obj
            .get("reasoning")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let tool_calls_json = obj.get("tool_calls_json").and_then(Value::as_str).map(ToString::to_string).or_else(|| {
            obj.get("tool_calls")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::to_string(v).ok())
        });
        let tool_call_id = obj
            .get("tool_call_id")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let tool_name = obj
            .get("tool_name")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let token_count = obj
            .get("token_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let created_at = obj.get("created_at").and_then(Value::as_i64);

        validated_msgs.push((
            logical_id,
            role,
            content,
            reasoning,
            tool_calls_json,
            tool_call_id,
            tool_name,
            token_count,
            created_at,
        ));
    }

    let requested_id = info_obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains('/'));
    let session_id = match requested_id {
        Some(cand) => {
            let exists = store
                .get_session(cand)
                .map_err(|e| SessionOpsError::StorageError {
                    message: e.to_string(),
                })?
                .is_some();
            if exists {
                format!("imp_{}", uuid::Uuid::new_v4().simple())
            } else {
                cand.to_string()
            }
        }
        None => format!("imp_{}", uuid::Uuid::new_v4().simple()),
    };

    let mut meta_obj = info_obj
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(uid) = owner_user_id {
        meta_obj.insert("owner_user_id".to_string(), Value::String(uid.to_string()));
    }

    let mut logical_id_map = Map::new();
    let mut append_reqs = Vec::with_capacity(validated_msgs.len());
    for (
        logical_id,
        role,
        content,
        reasoning,
        tool_calls_json,
        tool_call_id,
        tool_name,
        token_count,
        created_at,
    ) in validated_msgs
    {
        let db_msg_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        if let Some(lid) = logical_id {
            logical_id_map.insert(db_msg_id.clone(), Value::String(lid));
        }
        append_reqs.push(AppendMessageRequest {
            id: Some(db_msg_id),
            session_id: session_id.clone(),
            role,
            content,
            reasoning,
            tool_calls_json,
            tool_call_id,
            tool_name,
            token_count,
            created_at,
        });
    }
    meta_obj.insert(
        LOGICAL_IDS_META_KEY.to_string(),
        Value::Object(logical_id_map),
    );

    let title = info_obj
        .get("title")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let model = info_obj
        .get("model")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| "default".to_string());
    let api_mode = info_obj
        .get("api_mode")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| "local_hermes".to_string());
    let source = info_obj
        .get("source")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| "import".to_string());

    let created = store
        .create_session(CreateSessionRequest {
            id: Some(session_id.clone()),
            source: Some(source),
            model: Some(model),
            api_mode: Some(api_mode),
            title,
            metadata: Some(Value::Object(meta_obj)),
            ..Default::default()
        })
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?;

    let imported_count = append_reqs.len();
    for msg_req in append_reqs {
        store
            .append_message(msg_req)
            .map_err(|e| SessionOpsError::StorageError {
                message: e.to_string(),
            })?;
    }

    let refreshed = store
        .get_session(&created.id)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .unwrap_or(created);
    let info = session_record_to_export_info(&refreshed);

    Ok(ImportSessionResult {
        ok: true,
        session_id: refreshed.id.clone(),
        id: refreshed.id,
        imported_messages: imported_count,
        info,
    })
}

/// Automatically redacts `fb_sk_*`, `sk-*`, `sk-proj-*`, `sk-ant-*`, GitHub/Slack/AWS/Google
/// tokens, `Bearer`/`Basic` auth headers, JWTs, PEM private keys, sensitive `key=value` secrets,
/// and any caller-provided `extra_secrets` from arbitrary text.
pub fn redact_secrets_for_share(input: &str, extra_secrets: &[String]) -> (String, usize) {
    let mut text = input.to_string();
    let mut count = 0usize;

    // 1. Caller-supplied exact secrets (e.g. active session bearer token)
    for secret in extra_secrets {
        let trimmed = secret.trim();
        if trimmed.len() >= 6 && text.contains(trimmed) {
            let hits = text.matches(trimmed).count();
            text = text.replace(trimmed, "[REDACTED_TOKEN]");
            count += hits;
        }
    }

    // 2. PEM private key blocks
    let (after_pem, pem_hits) = redact_pem_blocks(&text);
    text = after_pem;
    count += pem_hits;

    // 3. Authorization schemes (case-insensitive `Bearer ` / `Basic `)
    let (after_bearer, bearer_hits) = redact_auth_header_scheme(&text, "bearer ", "[REDACTED_TOKEN]");
    text = after_bearer;
    count += bearer_hits;
    let (after_basic, basic_hits) = redact_auth_header_scheme(&text, "basic ", "[REDACTED_BASIC]");
    text = after_basic;
    count += basic_hits;

    // 4. Prefixed API keys & service tokens (including Fabushi `fb_sk_*` and OpenAI `sk-*`)
    const TOKEN_PREFIXES: &[(&str, usize)] = &[
        ("fb_sk_", 12),
        ("sk-ant-", 14),
        ("sk-proj-", 14),
        ("sk-", 14),
        ("github_pat_", 16),
        ("ghp_", 14),
        ("gho_", 14),
        ("ghu_", 14),
        ("ghs_", 14),
        ("xoxb-", 12),
        ("xoxp-", 12),
        ("xoxa-", 12),
        ("xoxr-", 12),
        ("AKIA", 16),
        ("ASIA", 16),
        ("AIza", 20),
        ("tvly-", 12),
        ("pplx-", 12),
    ];
    for (prefix, min_len) in TOKEN_PREFIXES {
        let (next, hits) = redact_prefixed(&text, prefix, *min_len);
        text = next;
        count += hits;
    }

    // 5. Raw compact JWTs (`eyJ<hdr>.<payload>.<sig>`)
    let (after_jwt, jwt_hits) = redact_raw_jwts(&text);
    text = after_jwt;
    count += jwt_hits;

    // 6. Sensitive `.env` / `key=value` secret assignments
    let (after_kv, kv_hits) = crate::hermes::security::redact_secrets(&text);
    text = after_kv;
    count += kv_hits;

    (text, count)
}

/// Recursively redacts all text fields inside an [`ExportSessionDocument`].
pub fn redact_export_document(
    doc: &ExportSessionDocument,
    extra_secrets: &[String],
) -> (ExportSessionDocument, usize) {
    let mut cloned = doc.clone();
    let mut total = 0usize;

    if let Some(title) = &cloned.info.title {
        let (clean, n) = redact_secrets_for_share(title, extra_secrets);
        cloned.info.title = Some(clean);
        total += n;
    }
    let (clean_meta, n_meta) = redact_json_value(&cloned.info.metadata, extra_secrets);
    cloned.info.metadata = clean_meta;
    total += n_meta;

    for msg in &mut cloned.messages {
        let (clean_content, n_c) = redact_secrets_for_share(&msg.content, extra_secrets);
        msg.content = clean_content;
        total += n_c;
        if let Some(reasoning) = &msg.reasoning {
            let (clean_r, n_r) = redact_secrets_for_share(reasoning, extra_secrets);
            msg.reasoning = Some(clean_r);
            total += n_r;
        }
        if let Some(tc) = &msg.tool_calls_json {
            let (clean_tc, n_tc) = redact_secrets_for_share(tc, extra_secrets);
            msg.tool_calls_json = Some(clean_tc);
            total += n_tc;
        }
    }

    (cloned, total)
}

fn redact_json_value(val: &Value, extra_secrets: &[String]) -> (Value, usize) {
    match val {
        Value::String(s) => {
            let (clean, n) = redact_secrets_for_share(s, extra_secrets);
            (Value::String(clean), n)
        }
        Value::Array(items) => {
            let mut total = 0usize;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let (c, n) = redact_json_value(item, extra_secrets);
                out.push(c);
                total += n;
            }
            (Value::Array(out), total)
        }
        Value::Object(map) => {
            let mut total = 0usize;
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let k_low = k.to_ascii_lowercase();
                if matches!(
                    k_low.as_str(),
                    "api_key" | "secret" | "token" | "access_token" | "refresh_token" | "password" | "authorization"
                ) {
                    out.insert(k.clone(), Value::String("[REDACTED_SECRET]".to_string()));
                    total += 1;
                } else {
                    let (c, n) = redact_json_value(v, extra_secrets);
                    out.insert(k.clone(), c);
                    total += n;
                }
            }
            (Value::Object(out), total)
        }
        other => (other.clone(), 0),
    }
}

/// Publishes a read-only, secret-redacted snapshot of `session_id` into `store` and returns
/// its shareable URL (`/api/v1/hermes/shares/{share_id}`) and token.
pub fn share_session(
    store: &HermesStateStore,
    session_id: &str,
    extra_secrets: &[String],
) -> Result<ShareSessionResult, SessionOpsError> {
    let exported = export_session(store, session_id)?;
    let (redacted_doc, redactions_count) = redact_export_document(&exported, extra_secrets);
    let share_id = format!("shr_{}", uuid::Uuid::new_v4().simple());
    let created_at_ms = Utc::now().timestamp_millis();

    let snapshot = SharedSessionSnapshot {
        share_id: share_id.clone(),
        session_id: session_id.to_string(),
        read_only: true,
        redacted: true,
        redactions_count,
        created_at_ms,
        info: redacted_doc.info,
        messages: redacted_doc.messages,
    };

    let serialized = serde_json::to_string(&snapshot).map_err(|e| SessionOpsError::StorageError {
        message: format!("Failed to serialize shared snapshot: {e}"),
    })?;
    store
        .kv_set(
            SESSION_SHARES_KV_NAMESPACE,
            &format!("token:{share_id}"),
            &serialized,
        )
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?;

    let index_key = format!("session:{session_id}");
    let mut active_tokens: Vec<String> = store
        .kv_get(SESSION_SHARES_KV_NAMESPACE, &index_key)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if !active_tokens.contains(&share_id) {
        active_tokens.push(share_id.clone());
    }
    let idx_json = serde_json::to_string(&active_tokens).unwrap_or_else(|_| "[]".to_string());
    store
        .kv_set(SESSION_SHARES_KV_NAMESPACE, &index_key, &idx_json)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?;

    let url = format!("/api/v1/hermes/shares/{share_id}");
    Ok(ShareSessionResult {
        ok: true,
        share_id: share_id.clone(),
        share_token: share_id.clone(),
        id: share_id,
        session_id: session_id.to_string(),
        url: url.clone(),
        share_url: url,
        shared: true,
        read_only: true,
        redactions_count,
        created_at_ms,
    })
}

/// Fetches a published read-only shared session snapshot by token, returning
/// [`SessionOpsError::ShareNotFound`] (leaking zero content) if missing or revoked.
pub fn get_shared_snapshot(
    store: &HermesStateStore,
    share_token: &str,
) -> Result<SharedSessionSnapshot, SessionOpsError> {
    let raw = store
        .kv_get(SESSION_SHARES_KV_NAMESPACE, &format!("token:{share_token}"))
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .ok_or_else(|| SessionOpsError::ShareNotFound {
            share_id: share_token.to_string(),
        })?;

    serde_json::from_str(&raw).map_err(|e| SessionOpsError::StorageError {
        message: format!("Corrupted share snapshot record: {e}"),
    })
}

/// Revokes all active read-only share snapshots for `session_id` so subsequent fetches return 404.
pub fn unshare_session(
    store: &HermesStateStore,
    session_id: &str,
) -> Result<UnshareSessionResult, SessionOpsError> {
    let index_key = format!("session:{session_id}");
    let active_tokens: Vec<String> = store
        .kv_get(SESSION_SHARES_KV_NAMESPACE, &index_key)
        .map_err(|e| SessionOpsError::StorageError {
            message: e.to_string(),
        })?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    for token in &active_tokens {
        let _ = store.kv_delete(SESSION_SHARES_KV_NAMESPACE, &format!("token:{token}"));
    }
    let _ = store.kv_delete(SESSION_SHARES_KV_NAMESPACE, &index_key);

    Ok(UnshareSessionResult {
        ok: true,
        session_id: session_id.to_string(),
        shared: false,
        unshared: true,
        revoked_share_ids: active_tokens,
    })
}

fn parse_logical_id_map(metadata_json: &str) -> BTreeMap<String, String> {
    let Ok(val) = serde_json::from_str::<Value>(metadata_json) else {
        return BTreeMap::new();
    };
    let Some(obj) = val.get(LOGICAL_IDS_META_KEY).and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

fn record_to_export_message(
    rec: &MessageRecord,
    logical_map: &BTreeMap<String, String>,
) -> ExportMessage {
    let id = logical_map
        .get(&rec.id)
        .cloned()
        .unwrap_or_else(|| rec.id.clone());
    ExportMessage {
        id,
        seq: rec.seq,
        role: rec.role.clone(),
        content: rec.content.clone(),
        reasoning: rec.reasoning.clone(),
        tool_calls_json: rec.tool_calls_json.clone(),
        tool_call_id: rec.tool_call_id.clone(),
        tool_name: rec.tool_name.clone(),
        token_count: rec.token_count,
        created_at: rec.created_at,
    }
}

fn session_record_to_export_info(rec: &SessionRecord) -> ExportSessionInfo {
    let mut metadata: Value =
        serde_json::from_str(&rec.metadata_json).unwrap_or_else(|_| json!({}));
    if let Some(obj) = metadata.as_object_mut() {
        obj.remove(LOGICAL_IDS_META_KEY);
    }
    ExportSessionInfo {
        id: rec.id.clone(),
        title: rec.title.clone(),
        model: rec.model.clone(),
        api_mode: rec.api_mode.clone(),
        source: rec.source.clone(),
        parent_session_id: rec.parent_session_id.clone(),
        branch_from_seq: rec.branch_from_seq,
        started_at: rec.started_at,
        ended_at: rec.ended_at,
        message_count: rec.message_count,
        input_tokens: rec.input_tokens,
        output_tokens: rec.output_tokens,
        total_cost_usd: rec.total_cost_usd,
        metadata,
    }
}

fn is_secret_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=' | '+' | '/')
}

fn redact_pem_blocks(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut hits = 0usize;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if let Some(end_idx) = after.find("-----END ") {
            let tail = &after[end_idx..];
            if let Some(close_idx) = tail[9..].find("-----") {
                let full_end = end_idx + 9 + close_idx + 5;
                out.push_str("[REDACTED_PRIVATE_KEY]");
                hits += 1;
                rest = &after[full_end..];
                continue;
            }
        }
        out.push_str("-----BEGIN ");
        rest = &rest[start + 11..];
    }
    out.push_str(rest);
    (out, hits)
}

fn redact_auth_header_scheme(
    input: &str,
    scheme_lower: &str,
    replacement: &str,
) -> (String, usize) {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let mut hits = 0usize;
    while idx < input.len() {
        let Some(rel) = lower[idx..].find(scheme_lower) else {
            out.push_str(&input[idx..]);
            break;
        };
        let start = idx + rel;
        let tok_start = start + scheme_lower.len();
        let mut end = tok_start;
        while end < input.len() {
            let ch = input[end..].chars().next().unwrap_or('\0');
            if is_secret_token_char(ch) {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        let token = &input[tok_start..end];
        if end.saturating_sub(tok_start) >= 8 && !token.contains("[REDACTED") {
            out.push_str(&input[idx..tok_start]);
            out.push_str(replacement);
            hits += 1;
            idx = end;
        } else {
            out.push_str(&input[idx..tok_start]);
            idx = tok_start;
        }
    }
    (out, hits)
}

fn redact_prefixed(input: &str, prefix: &str, min_total_len: usize) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let mut hits = 0usize;
    let bytes = input.as_bytes();
    while idx < input.len() {
        let Some(rel) = input[idx..].find(prefix) else {
            out.push_str(&input[idx..]);
            break;
        };
        let start = idx + rel;
        let boundary_ok = start == 0
            || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let after_prefix = start + prefix.len();
        let mut end = after_prefix;
        while end < input.len() {
            let ch = input[end..].chars().next().unwrap_or('\0');
            if is_secret_token_char(ch) && ch != '=' {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        if boundary_ok && end.saturating_sub(start) >= min_total_len {
            out.push_str(&input[idx..start]);
            out.push_str("[REDACTED_SECRET]");
            hits += 1;
            idx = end;
        } else {
            out.push_str(&input[idx..after_prefix]);
            idx = after_prefix;
        }
    }
    (out, hits)
}

fn redact_raw_jwts(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let mut hits = 0usize;
    let bytes = input.as_bytes();
    while idx < input.len() {
        let Some(rel) = input[idx..].find("eyJ") else {
            out.push_str(&input[idx..]);
            break;
        };
        let start = idx + rel;
        let boundary_ok = start == 0
            || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let mut end = start;
        while end < input.len() {
            let ch = input[end..].chars().next().unwrap_or('\0');
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        let candidate = &input[start..end];
        let mut parts = candidate.split('.');
        let p1 = parts.next().unwrap_or("");
        let p2 = parts.next().unwrap_or("");
        let p3 = parts.next().unwrap_or("");
        let extra = parts.next();
        if boundary_ok
            && candidate.len() >= 20
            && extra.is_none()
            && p1.len() >= 4
            && p2.len() >= 4
            && p3.len() >= 4
        {
            out.push_str(&input[idx..start]);
            out.push_str("[REDACTED_JWT]");
            hits += 1;
            idx = end;
        } else {
            out.push_str(&input[idx..start + 3]);
            idx = start + 3;
        }
    }
    (out, hits)
}

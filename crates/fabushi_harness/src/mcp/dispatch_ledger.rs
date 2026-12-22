//! At-most-once MCP Dispatch State Machine (`McpDispatchLedger`), strict duplicate-key &
//! bounded-depth JSON validator, local-only JSON Schema `$ref` sanitizer, and RFC 9728
//! protected-resource origin/prefix containment check.
//!
//! Security & consistency invariants:
//! - Every relayed MCP `tools/call` follows `Pending -> Authorized -> Dispatching -> Completed | Unknown`
//!   pinned to `(scope, task_id, call_id, server_id, registration_fingerprint, method, tool_name,
//!   schema_protocol_digest, args_sha256)` with a 4-hour TTL.
//! - Startup crash recovery (`recover_crashed_dispatches`) transitions every leftover `Dispatching`
//!   record to `Unknown` (`mcp_relay_outcome_unknown`) — NEVER auto-rearming or blindly replaying!
//! - Re-claiming a `Completed` call returns its cached outcome idempotently.
//! - Strict JSON parsing rejects duplicate object keys and nesting depth > 128.
//! - Tool `inputSchema` validation rejects any external `$ref`/`$dynamicRef`/`$recursiveRef`
//!   not starting with `#`.
//! - RFC 9728 OAuth protected-resource binding enforces exact origin match and path-prefix
//!   containment (`resource` must contain `endpoint`).

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use url::Url;

use crate::storage::{FabushiStateDb, StorageError};

/// KV prefix in `FabushiStateDb` for durable at-most-once MCP dispatch records.
pub const MCP_DISPATCH_KV_PREFIX: &str = "mcp_dispatch:v1:";
/// Default lifetime of an MCP call dispatch record (4 hours).
pub const MCP_DISPATCH_TTL_MS: i64 = 4 * 60 * 60 * 1000;
/// Maximum allowed JSON nesting depth in strict relay framing.
pub const MAX_STRICT_JSON_DEPTH: usize = 128;

/// At-most-once lifecycle state of a relayed MCP tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallDispatchState {
    Pending,
    Authorized,
    Dispatching,
    Completed,
    Unknown,
}

/// Cryptographic binding of a single MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallBinding {
    pub scope: String,
    pub task_id: String,
    pub call_id: String,
    pub server_id: String,
    pub registration_fingerprint: String,
    pub method: String,
    pub tool_name: String,
    pub schema_protocol_digest: String,
    pub args_sha256: String,
}

/// Durable dispatch ledger record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpDispatchRecord {
    pub binding: McpCallBinding,
    pub state: McpCallDispatchState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_outcome: Option<Value>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Outcome of claiming an authorized MCP call for execution.
#[derive(Debug, Clone, PartialEq)]
pub enum McpClaimOutcome {
    /// Caller owns the sole execution slot (`Dispatching`).
    ClaimedForDispatch,
    /// Call already finished previously; return the cached outcome without re-invoking server.
    CachedCompleted(Value),
}

/// Errors emitted by [`McpDispatchLedger`] and strict JSON/OAuth validators.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum McpDispatchError {
    #[error("relay_approval_changed: call binding mismatch for `{call_id}`")]
    BindingMismatch { call_id: String },
    #[error("mcp_relay_not_authorized: call `{call_id}` is in state `{state:?}`")]
    NotAuthorized {
        call_id: String,
        state: McpCallDispatchState,
    },
    #[error("mcp_relay_outcome_unknown: call `{call_id}` has unknown/in-flight outcome and cannot be replayed")]
    OutcomeUnknown { call_id: String },
    #[error("mcp_relay_expired: authorization for call `{call_id}` expired")]
    Expired { call_id: String },
    #[error("mcp_strict_json_rejected: {reason}")]
    StrictJsonRejected { reason: String },
    #[error("mcp_schema_external_ref_forbidden: `{keyword}` target `{target}` must be local `#...`")]
    ExternalSchemaRef { keyword: String, target: String },
    #[error("mcp_oauth_resource_mismatch: resource `{resource}` does not contain endpoint `{endpoint}`")]
    OAuthResourceMismatch { resource: String, endpoint: String },
    #[error("storage_error: {0}")]
    Storage(String),
}

impl From<StorageError> for McpDispatchError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err.to_string())
    }
}

/// Durable at-most-once MCP dispatch ledger backed by [`FabushiStateDb`].
pub struct McpDispatchLedger {
    state_db: Arc<FabushiStateDb>,
    ttl_ms: i64,
    lock: Mutex<()>,
}

impl McpDispatchLedger {
    pub fn new(state_db: Arc<FabushiStateDb>) -> Self {
        Self::with_ttl(state_db, MCP_DISPATCH_TTL_MS)
    }

    pub fn with_ttl(state_db: Arc<FabushiStateDb>, ttl_ms: i64) -> Self {
        Self {
            state_db,
            ttl_ms: ttl_ms.max(1_000),
            lock: Mutex::new(()),
        }
    }

    fn kv_key(scope: &str, task_id: &str, call_id: &str) -> String {
        format!("{MCP_DISPATCH_KV_PREFIX}{scope}:{task_id}:{call_id}")
    }

    fn load(
        &self,
        scope: &str,
        task_id: &str,
        call_id: &str,
    ) -> Result<Option<McpDispatchRecord>, McpDispatchError> {
        let Some(raw) = self
            .state_db
            .kv_get(&Self::kv_key(scope, task_id, call_id))?
        else {
            return Ok(None);
        };
        let rec = serde_json::from_str(&raw)
            .map_err(|e| McpDispatchError::Storage(e.to_string()))?;
        Ok(Some(rec))
    }

    fn save(&self, rec: &McpDispatchRecord) -> Result<(), McpDispatchError> {
        let raw = serde_json::to_string(rec)
            .map_err(|e| McpDispatchError::Storage(e.to_string()))?;
        let key = Self::kv_key(&rec.binding.scope, &rec.binding.task_id, &rec.binding.call_id);
        self.state_db.kv_set(&key, &raw)?;
        Ok(())
    }

    /// Transitions all leftover `Dispatching` calls to `Unknown` on relay startup/recovery.
    pub fn recover_crashed_dispatches(&self) -> Result<Vec<String>, McpDispatchError> {
        let _guard = self.lock.lock();
        let now = Utc::now().timestamp_millis();
        let rows = self.state_db.kv_list_prefix(MCP_DISPATCH_KV_PREFIX)?;
        let mut recovered = Vec::new();
        for (_, raw) in rows {
            if let Ok(mut rec) = serde_json::from_str::<McpDispatchRecord>(&raw) {
                if rec.state == McpCallDispatchState::Dispatching {
                    rec.state = McpCallDispatchState::Unknown;
                    rec.updated_at_ms = now;
                    self.save(&rec)?;
                    recovered.push(rec.binding.call_id);
                }
            }
        }
        Ok(recovered)
    }

    /// Registers a `Pending` call awaiting approval (or verifies identical binding on repeat).
    pub fn register_pending(
        &self,
        binding: McpCallBinding,
    ) -> Result<McpDispatchRecord, McpDispatchError> {
        let _guard = self.lock.lock();
        if let Some(existing) = self.load(&binding.scope, &binding.task_id, &binding.call_id)? {
            if existing.binding != binding {
                return Err(McpDispatchError::BindingMismatch {
                    call_id: binding.call_id,
                });
            }
            return Ok(existing);
        }
        let now = Utc::now().timestamp_millis();
        let rec = McpDispatchRecord {
            binding,
            state: McpCallDispatchState::Pending,
            cached_outcome: None,
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms: now.saturating_add(self.ttl_ms),
        };
        self.save(&rec)?;
        Ok(rec)
    }

    /// Authorizes a `Pending` call strictly bound to `binding`.
    pub fn authorize(&self, binding: &McpCallBinding) -> Result<McpDispatchRecord, McpDispatchError> {
        let _guard = self.lock.lock();
        let now = Utc::now().timestamp_millis();
        let mut rec = self
            .load(&binding.scope, &binding.task_id, &binding.call_id)?
            .unwrap_or_else(|| McpDispatchRecord {
                binding: binding.clone(),
                state: McpCallDispatchState::Pending,
                cached_outcome: None,
                created_at_ms: now,
                updated_at_ms: now,
                expires_at_ms: now.saturating_add(self.ttl_ms),
            });
        if &rec.binding != binding {
            return Err(McpDispatchError::BindingMismatch {
                call_id: binding.call_id.clone(),
            });
        }
        if now > rec.expires_at_ms {
            return Err(McpDispatchError::Expired {
                call_id: binding.call_id.clone(),
            });
        }
        if rec.state == McpCallDispatchState::Pending {
            rec.state = McpCallDispatchState::Authorized;
            rec.updated_at_ms = now;
            self.save(&rec)?;
        }
        Ok(rec)
    }

    /// Atomically claims an `Authorized` call for single execution (`Authorized -> Dispatching`),
    /// returns `CachedCompleted` on exact retry of a completed call, and fails closed on
    /// `Dispatching` or `Unknown` (`OutcomeUnknown`).
    pub fn claim_for_dispatch(
        &self,
        binding: &McpCallBinding,
    ) -> Result<McpClaimOutcome, McpDispatchError> {
        let _guard = self.lock.lock();
        let now = Utc::now().timestamp_millis();
        let Some(mut rec) = self.load(&binding.scope, &binding.task_id, &binding.call_id)? else {
            return Err(McpDispatchError::NotAuthorized {
                call_id: binding.call_id.clone(),
                state: McpCallDispatchState::Pending,
            });
        };
        if &rec.binding != binding {
            return Err(McpDispatchError::BindingMismatch {
                call_id: binding.call_id.clone(),
            });
        }
        if now > rec.expires_at_ms {
            return Err(McpDispatchError::Expired {
                call_id: binding.call_id.clone(),
            });
        }
        match rec.state {
            McpCallDispatchState::Authorized => {
                rec.state = McpCallDispatchState::Dispatching;
                rec.updated_at_ms = now;
                self.save(&rec)?;
                Ok(McpClaimOutcome::ClaimedForDispatch)
            }
            McpCallDispatchState::Completed => Ok(McpClaimOutcome::CachedCompleted(
                rec.cached_outcome.unwrap_or(Value::Null),
            )),
            McpCallDispatchState::Dispatching | McpCallDispatchState::Unknown => {
                Err(McpDispatchError::OutcomeUnknown {
                    call_id: binding.call_id.clone(),
                })
            }
            McpCallDispatchState::Pending => Err(McpDispatchError::NotAuthorized {
                call_id: binding.call_id.clone(),
                state: rec.state,
            }),
        }
    }

    /// Commits a finished `Dispatching` call as `Completed` with its cached outcome.
    pub fn complete_dispatch(
        &self,
        binding: &McpCallBinding,
        outcome: Value,
    ) -> Result<McpDispatchRecord, McpDispatchError> {
        let _guard = self.lock.lock();
        let Some(mut rec) = self.load(&binding.scope, &binding.task_id, &binding.call_id)? else {
            return Err(McpDispatchError::NotAuthorized {
                call_id: binding.call_id.clone(),
                state: McpCallDispatchState::Pending,
            });
        };
        if &rec.binding != binding {
            return Err(McpDispatchError::BindingMismatch {
                call_id: binding.call_id.clone(),
            });
        }
        rec.state = McpCallDispatchState::Completed;
        rec.cached_outcome = Some(outcome);
        rec.updated_at_ms = Utc::now().timestamp_millis();
        self.save(&rec)?;
        Ok(rec)
    }
}

/// Validates raw JSON bytes strictly: rejects duplicate object keys, nesting depth > `max_depth`,
/// and trailing garbage, then returns the parsed `serde_json::Value`.
pub fn parse_strict_json(raw: &str, max_depth: usize) -> Result<Value, McpDispatchError> {
    let mut parser = StrictJsonScanner::new(raw.as_bytes(), max_depth);
    parser.scan_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(McpDispatchError::StrictJsonRejected {
            reason: "trailing content after JSON value".to_string(),
        });
    }
    serde_json::from_str(raw).map_err(|e| McpDispatchError::StrictJsonRejected {
        reason: e.to_string(),
    })
}

struct StrictJsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
}

impl<'a> StrictJsonScanner<'a> {
    fn new(bytes: &'a [u8], max_depth: usize) -> Self {
        Self {
            bytes,
            pos: 0,
            max_depth,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn scan_value(&mut self, depth: usize) -> Result<(), McpDispatchError> {
        if depth > self.max_depth {
            return Err(McpDispatchError::StrictJsonRejected {
                reason: format!("JSON nesting depth exceeded {}", self.max_depth),
            });
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.scan_object(depth + 1),
            Some(b'[') => self.scan_array(depth + 1),
            Some(b'"') => {
                let _ = self.scan_string()?;
                Ok(())
            }
            Some(b't') => self.expect_lit(b"true"),
            Some(b'f') => self.expect_lit(b"false"),
            Some(b'n') => self.expect_lit(b"null"),
            Some(b'-' | b'0'..=b'9') => self.scan_number(),
            _ => Err(McpDispatchError::StrictJsonRejected {
                reason: "unexpected token in JSON".to_string(),
            }),
        }
    }

    fn scan_object(&mut self, depth: usize) -> Result<(), McpDispatchError> {
        self.pos += 1;
        self.skip_ws();
        let mut keys: HashSet<String> = HashSet::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            let raw_key = self.scan_string()?;
            let key: String = serde_json::from_str(&raw_key).map_err(|e| {
                McpDispatchError::StrictJsonRejected {
                    reason: format!("invalid JSON string key: {e}"),
                }
            })?;
            if !keys.insert(key.clone()) {
                return Err(McpDispatchError::StrictJsonRejected {
                    reason: format!("duplicate JSON object key `{key}`"),
                });
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(McpDispatchError::StrictJsonRejected {
                    reason: "expected `:` after object key".to_string(),
                });
            }
            self.pos += 1;
            self.scan_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => {
                    return Err(McpDispatchError::StrictJsonRejected {
                        reason: "expected `,` or `}` in JSON object".to_string(),
                    });
                }
            }
        }
    }

    fn scan_array(&mut self, depth: usize) -> Result<(), McpDispatchError> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.scan_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => {
                    return Err(McpDispatchError::StrictJsonRejected {
                        reason: "expected `,` or `]` in JSON array".to_string(),
                    });
                }
            }
        }
    }

    fn scan_string(&mut self) -> Result<String, McpDispatchError> {
        if self.peek() != Some(b'"') {
            return Err(McpDispatchError::StrictJsonRejected {
                reason: "expected JSON string".to_string(),
            });
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => self.pos = self.pos.saturating_add(2),
                b'"' => {
                    self.pos += 1;
                    return String::from_utf8(self.bytes[start..self.pos].to_vec()).map_err(|e| {
                        McpDispatchError::StrictJsonRejected {
                            reason: e.to_string(),
                        }
                    });
                }
                _ => self.pos += 1,
            }
        }
        Err(McpDispatchError::StrictJsonRejected {
            reason: "unterminated JSON string".to_string(),
        })
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), McpDispatchError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(McpDispatchError::StrictJsonRejected {
                reason: "invalid JSON literal".to_string(),
            })
        }
    }

    fn scan_number(&mut self) -> Result<(), McpDispatchError> {
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        Ok(())
    }
}

/// Recursively verifies an MCP tool `inputSchema` contains ONLY local (`#...`) JSON pointers
/// in `$ref`, `$dynamicRef`, and `$recursiveRef` keywords (blocking SSRF schema fetches).
pub fn validate_schema_local_refs_only(schema: &Value) -> Result<(), McpDispatchError> {
    validate_schema_rec(schema, 0)
}

fn validate_schema_rec(val: &Value, depth: usize) -> Result<(), McpDispatchError> {
    if depth > MAX_STRICT_JSON_DEPTH {
        return Err(McpDispatchError::StrictJsonRejected {
            reason: "schema nesting exceeded maximum depth".to_string(),
        });
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(k.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef") {
                    if let Some(target) = v.as_str() {
                        if !target.starts_with('#') {
                            return Err(McpDispatchError::ExternalSchemaRef {
                                keyword: k.clone(),
                                target: target.to_string(),
                            });
                        }
                    }
                }
                validate_schema_rec(v, depth + 1)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_schema_rec(item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Validates RFC 9728 OAuth protected-resource containment: `resource_url` MUST share exact
/// `(scheme, host, port)` with `endpoint_url` and `endpoint_url`'s path MUST be contained under
/// `resource_url`'s path prefix.
pub fn validate_rfc9728_resource_containment(
    resource_url: &str,
    endpoint_url: &str,
) -> Result<(), McpDispatchError> {
    let res = Url::parse(resource_url).map_err(|_| McpDispatchError::OAuthResourceMismatch {
        resource: resource_url.to_string(),
        endpoint: endpoint_url.to_string(),
    })?;
    let ep = Url::parse(endpoint_url).map_err(|_| McpDispatchError::OAuthResourceMismatch {
        resource: resource_url.to_string(),
        endpoint: endpoint_url.to_string(),
    })?;
    let same_origin = res.scheme().eq_ignore_ascii_case(ep.scheme())
        && res.host_str().map(str::to_ascii_lowercase)
            == ep.host_str().map(str::to_ascii_lowercase)
        && res.port_or_known_default() == ep.port_or_known_default();
    if !same_origin {
        return Err(McpDispatchError::OAuthResourceMismatch {
            resource: resource_url.to_string(),
            endpoint: endpoint_url.to_string(),
        });
    }
    let r_path = res.path().trim_end_matches('/');
    let e_path = ep.path().trim_end_matches('/');
    let contained = r_path.is_empty()
        || e_path == r_path
        || e_path.starts_with(&format!("{r_path}/"));
    if !contained {
        return Err(McpDispatchError::OAuthResourceMismatch {
            resource: resource_url.to_string(),
            endpoint: endpoint_url.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn dispatch_ledger_recovers_crashed_dispatches_to_unknown_and_caches_completed() {
        let dir = TempDir::new().unwrap();
        let db = Arc::new(FabushiStateDb::open(dir.path().join("mcp.db")).unwrap());
        let ledger = McpDispatchLedger::new(db);

        let b1 = McpCallBinding {
            scope: "s1".into(),
            task_id: "t1".into(),
            call_id: "c1".into(),
            server_id: "github".into(),
            registration_fingerprint: "fp1".into(),
            method: "tools/call".into(),
            tool_name: "create_issue".into(),
            schema_protocol_digest: "sp1".into(),
            args_sha256: "arg1".into(),
        };
        ledger.authorize(&b1).unwrap();
        assert_eq!(
            ledger.claim_for_dispatch(&b1).unwrap(),
            McpClaimOutcome::ClaimedForDispatch
        );

        // Simulate process crash before completion -> recover marks Dispatching -> Unknown.
        let recovered = ledger.recover_crashed_dispatches().unwrap();
        assert_eq!(recovered, vec!["c1".to_string()]);
        assert!(matches!(
            ledger.claim_for_dispatch(&b1),
            Err(McpDispatchError::OutcomeUnknown { .. })
        ));

        // Completed calls return cached result idempotently.
        let mut b2 = b1.clone();
        b2.call_id = "c2".into();
        ledger.authorize(&b2).unwrap();
        assert_eq!(
            ledger.claim_for_dispatch(&b2).unwrap(),
            McpClaimOutcome::ClaimedForDispatch
        );
        ledger.complete_dispatch(&b2, json!({"issue": 42})).unwrap();
        assert_eq!(
            ledger.claim_for_dispatch(&b2).unwrap(),
            McpClaimOutcome::CachedCompleted(json!({"issue": 42}))
        );
    }

    #[test]
    fn strict_json_schema_ref_and_rfc9728_validators() {
        assert!(parse_strict_json(r#"{"a":1,"a":2}"#, 128).is_err());
        assert!(parse_strict_json(r#"{"a":1,"b":2}"#, 128).is_ok());
        assert!(parse_strict_json("[[[[1]]]]", 2).is_err());

        assert!(validate_schema_local_refs_only(&json!({"$ref": "#/$defs/Foo"})).is_ok());
        assert!(
            validate_schema_local_refs_only(&json!({"$ref": "https://evil.example/s.json"}))
                .is_err()
        );

        assert!(validate_rfc9728_resource_containment(
            "https://mcp.example.com/api",
            "https://mcp.example.com/api/v1/tools"
        )
        .is_ok());
        assert!(validate_rfc9728_resource_containment(
            "https://mcp.example.com/api",
            "https://other.example.com/api/v1/tools"
        )
        .is_err());
    }
}

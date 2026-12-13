use crate::auth::passkey_service::{PasskeyChallenge, PasskeyService, PasskeyVerifyRequest};
use crate::auth::{AuthBearer, verify_password};
use crate::db::auth_store::PasskeyCredentialRecord;
use crate::routes::{err_resp, issue_persistent_session, map_telegram_err, user_record_to_profile};
use crate::server::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::contracts::{QrPairAcceptRequest, QrPairInitResponse};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Deserialize, Default)]
pub struct PasskeyChallengeReq {
    pub user_id: Option<UserId>,
    pub username: Option<String>,
}

pub async fn passkey_challenge(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PasskeyChallengeReq>,
) -> Json<PasskeyChallenge> {
    let uid = req.user_id.or_else(|| {
        req.username.as_deref().and_then(|u| {
            state
                .db
                .get_user_by_username(u.trim())
                .ok()
                .flatten()
                .map(|r| r.user_id)
        })
    });
    let challenge = PasskeyService::generate_challenge_for_rp(uid, &state.config.webauthn_rp_id);
    let now_ms = Utc::now().timestamp_millis();
    let _ = state
        .db
        .save_passkey_challenge(&challenge.challenge, uid, "auth", now_ms + 300_000);
    state
        .passkey_challenges
        .write()
        .insert(challenge.challenge.clone(), now_ms);
    Json(challenge)
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRegisterReq {
    pub credential_id: String,
    pub public_key: String,
    pub device_name: Option<String>,
}

pub async fn passkey_register(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<PasskeyRegisterReq>,
) -> Response {
    let cid = req.credential_id.trim();
    let pk = req.public_key.trim();
    if cid.is_empty() || pk.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_passkey",
            "credential_id and public_key required",
        );
    }
    if let Err(e) = PasskeyService::parse_public_key(pk) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_public_key",
            &format!("Unsupported or malformed passkey public_key: {e}"),
        );
    }
    match state.db.get_passkey_credential(cid) {
        Ok(Some(existing)) if existing.user_id != auth.user_id => {
            return err_resp(
                StatusCode::CONFLICT,
                "credential_already_registered",
                "Passkey credential_id is already registered to another account",
            );
        }
        Err(e) => return map_telegram_err(e),
        _ => {}
    }
    let now_ms = Utc::now().timestamp_millis();
    let clean_device_name = req
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let rec = PasskeyCredentialRecord {
        credential_id: cid.to_string(),
        user_id: auth.user_id,
        public_key: pk.to_string(),
        sign_count: 0,
        device_name: clean_device_name,
        created_at_ms: now_ms,
        last_used_at_ms: 0,
    };
    if let Err(e) = state.db.save_passkey_credential(&rec) {
        return map_telegram_err(e);
    }
    (StatusCode::CREATED, Json(rec)).into_response()
}

pub async fn passkey_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_user_passkeys(auth.user_id) {
        Ok(list) => (
            StatusCode::OK,
            Json(json!({ "passkeys": list, "total": list.len() })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRenameReq {
    pub device_name: String,
}

pub async fn passkey_rename(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(credential_id): Path<String>,
    Json(req): Json<PasskeyRenameReq>,
) -> Response {
    let cid = credential_id.trim();
    let name: String = req.device_name.trim().chars().take(64).collect();
    if cid.is_empty() || name.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_passkey_name",
            "credential_id and non-empty device_name are required",
        );
    }
    match state.db.rename_passkey_credential(auth.user_id, cid, &name) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "renamed": true, "credential_id": cid, "device_name": name })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "passkey_not_found",
            "Passkey credential not found for current user",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn passkey_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(credential_id): Path<String>,
) -> Response {
    let cid = credential_id.trim();
    if cid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_credential_id",
            "credential_id is required",
        );
    }
    match state.db.delete_passkey_credential(auth.user_id, cid) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "credential_id": cid })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "passkey_not_found",
            "Passkey credential not found for current user",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn passkey_verify(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PasskeyVerifyRequest>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let _mem_hit = state.passkey_challenges.write().remove(&req.challenge);
    let bound_uid = match state.db.consume_passkey_challenge(&req.challenge) {
        Ok(Some((uid, _kind, exp))) => {
            if now_ms > exp {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "expired_challenge",
                    "Passkey challenge has expired",
                );
            }
            uid
        }
        Ok(None) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_challenge",
                "Unknown or already-consumed passkey challenge",
            );
        }
        Err(e) => return map_telegram_err(e),
    };

    let cred = match state.db.get_passkey_credential(req.credential_id.trim()) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "unknown_credential",
                "Passkey credential is not registered",
            );
        }
        Err(e) => return map_telegram_err(e),
    };

    if let Some(expected_uid) = bound_uid {
        if cred.user_id != expected_uid {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "credential_user_mismatch",
                "Passkey credential does not belong to challenged account",
            );
        }
    }

    let verified = match PasskeyService::verify_assertion_crypto(
        &req,
        &cred.public_key,
        cred.sign_count.max(0) as u32,
        &req.challenge,
        &state.config.webauthn_rp_id,
        Some(&state.config.webauthn_origin),
    ) {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "verification_failed",
                &e.to_string(),
            );
        }
    };

    if !verified.user_verified {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "user_verification_required",
            "Passkey sign-in requires User Verification (UV flag must be set)",
        );
    }

    if let Err(e) =
        state
            .db
            .update_passkey_usage(&cred.credential_id, verified.new_sign_count as i64, now_ms)
    {
        return map_telegram_err(e);
    }

    let Some(user) = state.db.get_user(cred.user_id).ok().flatten() else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "user_not_found",
            "Passkey owner account not found",
        );
    };
    let dev = cred
        .device_name
        .as_deref()
        .unwrap_or("Passkey Authenticator");
    (
        StatusCode::OK,
        Json(issue_persistent_session(&state, &user, dev)),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
pub struct PairInitReq {
    pub device_name: Option<String>,
}

pub async fn pair_init(
    State(state): State<Arc<AppState>>,
    req: Option<Json<PairInitReq>>,
) -> Response {
    let req = req.map(|Json(r)| r).unwrap_or_default();
    let pair_token = format!("pair_{}", Uuid::new_v4().simple());
    let expires_at_ms = Utc::now().timestamp_millis() + 300_000;
    if let Err(e) = state.db.create_qr_session(&pair_token, expires_at_ms) {
        return map_telegram_err(e);
    }
    let qr_url = format!("tg://login?token={}", pair_token);
    let _dto = QrPairInitResponse {
        pair_token: pair_token.clone(),
        qr_url: qr_url.clone(),
        expires_at_ms,
    };
    Json(json!({
        "pair_token": pair_token,
        "qr_url": qr_url,
        "qr_payload": qr_url,
        "device_name": req.device_name.unwrap_or_else(|| "GPUI Companion".into()),
        "expires_at_ms": expires_at_ms,
    }))
    .into_response()
}

pub async fn pair_accept(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<QrPairAcceptRequest>,
) -> Response {
    if state.db.get_user(auth.user_id).ok().flatten().is_none() {
        return err_resp(StatusCode::NOT_FOUND, "user_not_found", "User not found");
    }
    match state
        .db
        .accept_qr_session(&req.pair_token, auth.user_id, None)
    {
        Ok(true) => {
            let requires_2fa = state
                .db
                .get_two_factor_hash(auth.user_id)
                .ok()
                .flatten()
                .is_some();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "status": "confirmed",
                    "pair_token": req.pair_token,
                    "requires_2fa": requires_2fa,
                })),
            )
                .into_response()
        }
        Ok(false) => err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_or_expired_pair_token",
            "QR token invalid, expired, or already used",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn pair_poll(
    State(state): State<Arc<AppState>>,
    Path(pair_token): Path<String>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let row = match state.db.get_qr_session_row(&pair_token) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "pair_token_not_found",
                "QR login session not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    let (status, uid_opt, sess_json_opt, exp_ms) = row;
    if status == "verified" {
        return (
            StatusCode::OK,
            Json(json!({ "status": "verified", "pair_token": pair_token, })),
        )
            .into_response();
    }
    if exp_ms <= now_ms {
        return (
            StatusCode::OK,
            Json(json!({ "status": "expired", "pair_token": pair_token, })),
        )
            .into_response();
    }
    if status != "confirmed" {
        return (
            StatusCode::OK,
            Json(json!({ "status": status, "pair_token": pair_token, })),
        )
            .into_response();
    }
    let Some(uid) = uid_opt else {
        return (
            StatusCode::OK,
            Json(json!({ "status": "pending", "pair_token": pair_token, })),
        )
            .into_response();
    };
    let has_2fa = state.db.get_two_factor_hash(uid).ok().flatten().is_some();
    if has_2fa {
        // Never mint or expose a live Bearer token while Cloud 2FA verification is pending.
        let hint = state
            .db
            .get_two_factor_status(uid)
            .ok()
            .and_then(|st| st.hint);
        return (
            StatusCode::OK,
            Json(json!({ "status": "confirmed", "pair_token": pair_token, "requires_2fa": true, "hint": hint, })),
        ).into_response();
    }
    // Non-2FA account: reuse or lazily mint a single persistent session (reused on pair/verify without duplication).
    let auth_opt: Option<gpui_telegram_proto::contracts::AuthResponse> =
        if let Some(raw) = sess_json_opt {
            serde_json::from_str(&raw).ok()
        } else if let Some(user) = state.db.get_user(uid).ok().flatten() {
            let minted = issue_persistent_session(&state, &user, "QR Paired Device");
            if let Ok(serialized) = serde_json::to_string(&minted) {
                if state
                    .db
                    .attach_qr_session_json_if_empty(&pair_token, &serialized)
                    .unwrap_or(false)
                {
                    Some(minted)
                } else {
                    // Concurrent poller already attached a session; revoke our unused duplicate and reload.
                    state.session_manager.revoke_session(&minted.session_id);
                    let _ = state
                        .session_store
                        .revoke_session(&minted.session_id, "qr_poll_dedup");
                    state
                        .db
                        .get_qr_session_row(&pair_token)
                        .ok()
                        .flatten()
                        .and_then(|(_, _, sj, _)| sj)
                        .and_then(|s| serde_json::from_str(&s).ok())
                }
            } else {
                Some(minted)
            }
        } else {
            None
        };
    let user_dto = state
        .db
        .get_user(uid)
        .ok()
        .flatten()
        .map(|u| user_record_to_profile(&state, &u));
    let tok = auth_opt.as_ref().map(|a| a.token.clone());
    (
        StatusCode::OK,
        Json(json!({
            "status": "confirmed",
            "pair_token": pair_token,
            "requires_2fa": false,
            "session": auth_opt,
            "token": tok,
            "user": user_dto,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct PairVerifyReq {
    pub pair_token: String,
    pub cloud_password: Option<String>,
}

pub async fn pair_verify(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PairVerifyReq>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let (status, uid_opt, sess_json_opt, exp_ms) =
        match state.db.get_qr_session_row(&req.pair_token) {
            Ok(Some(r)) => r,
            _ => {
                return err_resp(
                    StatusCode::UNAUTHORIZED,
                    "invalid_pair_token",
                    "Pair token not found or expired",
                );
            }
        };
    if status == "verified" {
        return err_resp(
            StatusCode::GONE,
            "pair_token_already_used",
            "QR pair token has already been used",
        );
    }
    if exp_ms <= now_ms {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_pair_token",
            "Pair token not found or expired",
        );
    }
    if status != "confirmed" {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "pair_not_confirmed",
            "QR token has not been confirmed by an authenticated device",
        );
    }
    let Some(uid) = uid_opt else {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "pair_not_confirmed",
            "QR token has not been confirmed by an authenticated device",
        );
    };
    let two_factor_hash = state.db.get_two_factor_hash(uid).ok().flatten();
    if let Some(ref hash) = two_factor_hash {
        let pw = req.cloud_password.as_deref().unwrap_or("");
        if !verify_password(pw, hash) {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "two_factor_required",
                "Valid 2FA cloud password required",
            );
        }
    }
    let Some(user) = state.db.get_user(uid).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "user_not_found", "User not found");
    };
    match state.db.consume_qr_session(&req.pair_token) {
        Ok(true) => {}
        Ok(false) => {
            return err_resp(
                StatusCode::GONE,
                "pair_token_already_used",
                "QR pair token expired or already used",
            );
        }
        Err(e) => return map_telegram_err(e),
    }
    let sess = if two_factor_hash.is_none() {
        sess_json_opt
            .and_then(|raw| {
                serde_json::from_str::<gpui_telegram_proto::contracts::AuthResponse>(&raw).ok()
            })
            .unwrap_or_else(|| issue_persistent_session(&state, &user, "QR Paired Device"))
    } else {
        issue_persistent_session(&state, &user, "QR Paired Device")
    };
    (
        StatusCode::OK,
        Json(json!({
            "status": "verified", "verified": true, "pair_token": req.pair_token,
            "user_id": sess.user_id, "session_id": sess.session_id,
            "token": sess.token, "expires_at": sess.expires_at, "session": sess
        })),
    )
        .into_response()
}

pub async fn auth_sessions_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state
        .session_store
        .list_active_sessions_for_user(auth.user_id.raw())
    {
        Ok(records) => {
            let mut sessions: Vec<gpui_telegram_proto::contracts::SessionDto> = records
                .into_iter()
                .map(|r| gpui_telegram_proto::contracts::SessionDto {
                    is_current: r.session_id == auth.session.session_id,
                    session_id: r.session_id,
                    device_name: r.device_id,
                    platform: Some(r.client_type),
                    ip_address: r.ip_address,
                    created_at_ms: r.created_at_ms,
                    last_active_ms: r.last_active_ms,
                })
                .collect();
            let mut seen: std::collections::HashSet<String> =
                sessions.iter().map(|s| s.session_id.clone()).collect();
            for s in state.session_manager.list_user_sessions(auth.user_id) {
                if seen.insert(s.session_id.clone()) {
                    let ts_ms = s.created_at.timestamp_millis();
                    sessions.push(gpui_telegram_proto::contracts::SessionDto {
                        is_current: s.session_id == auth.session.session_id,
                        session_id: s.session_id,
                        device_name: s.device_name,
                        platform: None,
                        ip_address: None,
                        created_at_ms: ts_ms,
                        last_active_ms: ts_ms,
                    });
                }
            }
            (
                StatusCode::OK,
                Json(json!({ "user_id": auth.user_id.raw(), "sessions": sessions })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn auth_revoke_other_sessions(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state
        .session_store
        .revoke_other_sessions_async(
            auth.user_id.raw(),
            &auth.session.session_id,
            "Other sessions revoked by user",
        )
        .await
    {
        Ok(revoked_ids) => {
            let db_count = revoked_ids.len() as u64;
            for sid in &revoked_ids {
                state.session_manager.revoke_session(sid);
                state.gateway_hub.disconnect_session(auth.user_id, sid);
            }
            let mut mem_count: u64 = 0;
            for s in state.session_manager.list_user_sessions(auth.user_id) {
                if s.session_id != auth.session.session_id
                    && state
                        .session_manager
                        .revoke_session(&s.session_id)
                        .is_some()
                {
                    state
                        .gateway_hub
                        .disconnect_session(auth.user_id, &s.session_id);
                    mem_count += 1;
                }
            }
            (
                StatusCode::OK,
                Json(json!({ "revoked_count": db_count.max(mem_count) })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn auth_delete_session(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Response {
    match state
        .session_store
        .revoke_user_session_async(auth.user_id.raw(), &session_id, "Session revoked by user")
        .await
    {
        Ok(db_revoked) => {
            let mem_revoked = match state.session_manager.get(&session_id) {
                Some(tok) if tok.user_id == auth.user_id => {
                    state.session_manager.revoke_session(&session_id).is_some()
                }
                _ => false,
            };
            if db_revoked || mem_revoked {
                state
                    .gateway_hub
                    .disconnect_session(auth.user_id, &session_id);
                let fence = state.session_manager.get_or_create_fence(auth.user_id);
                (StatusCode::OK, Json(json!({ "revoked": true, "session_id": session_id, "account_generation": fence.current() }))).into_response()
            } else {
                err_resp(
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    "Session not found for current user",
                )
            }
        }
        Err(e) => map_telegram_err(e),
    }
}

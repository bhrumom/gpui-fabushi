//! Effect translation and HTTP response decoding for the WASM host boundary.

use fabushi_miniapp::state::{HttpActionEffect, HttpResponsePayload};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WasmEffect {
    Http {
        method: &'static str,
        url: String,
        body: Option<serde_json::Value>,
        response_type: &'static str,
    },
    CloudStorageSet {
        key: String,
        value: String,
    },
    SendData {
        data: String,
    },
}

pub fn translate_effect(eff: HttpActionEffect) -> WasmEffect {
    match eff {
        HttpActionEffect::Bootstrap => WasmEffect::Http {
            method: "GET",
            url: "/api/v1/fabushi-miniapp/bootstrap".to_string(),
            body: None,
            response_type: "bootstrap",
        },
        HttpActionEffect::RecordTransfer {
            content_title,
            content_kind,
            target_countries,
            bytes_sent,
            beam_count,
            notify_receipt,
            receipt_only,
            session_bytes,
            session_beams,
        } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/transfer".to_string(),
            body: Some(serde_json::json!({
                "content_title": content_title,
                "content_kind": content_kind,
                "target_countries": target_countries,
                "bytes_sent": bytes_sent,
                "beam_count": beam_count,
                "notify_receipt": notify_receipt,
                "receipt_only": receipt_only,
                "session_bytes": session_bytes,
                "session_beams": session_beams,
            })),
            response_type: "transfer_recorded",
        },
        HttpActionEffect::SavePracticeSession {
            sutra,
            duration_minutes,
            chant_count,
            start_time_ms,
            end_time_ms,
            notes,
        } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/practice/session".to_string(),
            body: Some(serde_json::json!({
                "sutra": sutra,
                "duration_minutes": duration_minutes,
                "chant_count": chant_count,
                "start_time_ms": start_time_ms,
                "end_time_ms": end_time_ms,
                "notes": notes,
            })),
            response_type: "practice_session_saved",
        },
        HttpActionEffect::CreatePracticeRecord {
            sutra_name,
            chant_count,
            duration_minutes,
            record_date,
            local_time,
            notes,
        } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/practice/record".to_string(),
            body: Some(serde_json::json!({
                "sutra_name": sutra_name,
                "chant_count": chant_count,
                "duration_minutes": duration_minutes,
                "record_date": record_date,
                "local_time": local_time,
                "notes": notes,
            })),
            response_type: "practice_records_refreshed",
        },
        HttpActionEffect::UpdatePracticeRecord {
            id,
            sutra_name,
            chant_count,
            duration_minutes,
            record_date,
            local_time,
            notes,
        } => WasmEffect::Http {
            method: "PUT",
            url: format!("/api/v1/fabushi-miniapp/practice/record/{id}"),
            body: Some(serde_json::json!({
                "sutra_name": sutra_name,
                "chant_count": chant_count,
                "duration_minutes": duration_minutes,
                "record_date": record_date,
                "local_time": local_time,
                "notes": notes,
            })),
            response_type: "practice_records_refreshed",
        },
        HttpActionEffect::DeletePracticeRecord { id } => WasmEffect::Http {
            method: "DELETE",
            url: format!("/api/v1/fabushi-miniapp/practice/record/{id}"),
            body: None,
            response_type: "practice_records_refreshed",
        },
        HttpActionEffect::UpdateProfile {
            display_name,
            bio,
            locked_practice,
            locale,
        } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/profile".to_string(),
            body: Some(serde_json::json!({
                "display_name": display_name,
                "bio": bio,
                "locked_practice": locked_practice,
                "locale": locale,
            })),
            response_type: "profile_updated",
        },
        HttpActionEffect::ActivateMembership { plan } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/membership".to_string(),
            body: Some(serde_json::json!({ "plan": plan })),
            response_type: "membership_activated",
        },
        HttpActionEffect::ToggleFollow { target_username } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/follow".to_string(),
            body: Some(serde_json::json!({ "target_username": target_username })),
            response_type: "follow_toggled",
        },
        HttpActionEffect::FetchLeaderboard { kind } => {
            let clean_kind = if kind == "practice" {
                "practice"
            } else {
                "global"
            };
            WasmEffect::Http {
                method: "GET",
                url: format!("/api/v1/fabushi-miniapp/leaderboard?kind={clean_kind}"),
                body: None,
                response_type: "leaderboard_fetched",
            }
        }
        HttpActionEffect::Heartbeat { activity_type } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/heartbeat".to_string(),
            body: Some(serde_json::json!({ "activity_type": activity_type })),
            response_type: "heartbeat_ack",
        },
        HttpActionEffect::SendAiChat { message, history } => WasmEffect::Http {
            method: "POST",
            url: "/api/v1/fabushi-miniapp/ai-chat".to_string(),
            body: Some(serde_json::json!({ "message": message, "history": history })),
            response_type: "ai_chat_reply",
        },
        HttpActionEffect::SyncCloudStorage { key, value } => {
            WasmEffect::CloudStorageSet { key, value }
        }
        HttpActionEffect::EmitWebAppData { data } => WasmEffect::SendData { data },
    }
}

pub fn decode_http_payload(raw: &str) -> Result<HttpResponsePayload, String> {
    if let Ok(direct) = serde_json::from_str::<HttpResponsePayload>(raw) {
        return Ok(direct);
    }

    let env: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid HTTP payload JSON: {e}"))?;

    if env.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let msg = env
            .get("error")
            .and_then(|v| v.as_str())
            .or_else(|| {
                env.get("payload")
                    .and_then(|p| p.get("message").or_else(|| p.get("error")))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("request failed")
            .to_string();
        return Ok(HttpResponsePayload::Error { message: msg });
    }

    let rtype = env
        .get("response_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut payload_val = env.get("payload").cloned().unwrap_or(env);
    if let Some(obj) = payload_val.as_object_mut() {
        if !obj.contains_key("type") && !rtype.is_empty() {
            obj.insert("type".to_string(), serde_json::json!(rtype));
        }
        if obj.get("type").and_then(|v| v.as_str()) == Some("membership_activated")
            && !obj.contains_key("profile")
            && obj.contains_key("user_id")
        {
            let prof = serde_json::Value::Object(obj.clone());
            obj.clear();
            obj.insert(
                "type".to_string(),
                serde_json::json!("membership_activated"),
            );
            obj.insert("profile".to_string(), prof);
        }
    }

    serde_json::from_value::<HttpResponsePayload>(payload_val)
        .map_err(|e| format!("incompatible HTTP payload shape: {e}"))
}

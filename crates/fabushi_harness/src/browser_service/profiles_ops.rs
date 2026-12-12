//! Proxy lifecycle, exit-IP auditing, space/bot binding, E2EE metadata hooks, parameter parsers,
//! and strict credential-redacted JSON serialization for [`BrowserProfilesRuntime`].

use std::time::Duration;

use bot_browser::{
    BotBrowserError, FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION, FingerprintProfileManager,
    FingerprintProfileRecord, UpdateFingerprintProfilePatch, probe_exit_geo,
    proxy_credential_ref_for_profile,
};
use browser_policy::{
    ExitGeoHint, FingerprintAuditReport, NoiseMode, OsFamily, ProxyProfileSpec, ProxyProtocol,
    WebRtcPolicyMode, validate_account_proxy_spec,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::profiles::BrowserProfilesRuntime;
use super::rpc::{opt_bool, opt_trimmed_str, parse_space_id_str};
use super::spaces::SpaceRegistry;
use super::types::{BrowserRpcContext, BrowserRpcError};

pub(super) const DEFAULT_PROXY_PROBE_TIMEOUT_MS: u64 = 10_000;
const MIN_PROXY_PROBE_TIMEOUT_MS: u64 = 2_000;
const MAX_PROXY_PROBE_TIMEOUT_MS: u64 = 30_000;

impl BrowserProfilesRuntime {
    pub(super) async fn handle_set_proxy(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let existing = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &existing)?;

        let (maybe_proxy, proxy_user, proxy_pass) = parse_optional_proxy_input(params)?;
        let mut proxy_spec = maybe_proxy.ok_or_else(|| {
            BrowserRpcError::InvalidArgument(
                "browser.profiles action 'set_proxy' requires 'protocol' (or a 'proxy' object)"
                    .to_string(),
            )
        })?;
        let has_creds = proxy_user.is_some() || proxy_pass.is_some();
        if proxy_spec.is_proxied() && has_creds {
            proxy_spec.has_credentials = true;
            proxy_spec.credential_ref = Some(proxy_credential_ref_for_profile(pid));
        } else if !proxy_spec.is_proxied() {
            proxy_spec.has_credentials = false;
            proxy_spec.credential_ref = None;
        }
        validate_account_proxy_spec(&proxy_spec).map_err(|e| {
            BrowserRpcError::PermissionDenied(format!(
                "proxy validation failed ({}): {e}",
                e.code()
            ))
        })?;

        let record = mgr
            .set_proxy_with_credentials(
                pid,
                proxy_spec,
                proxy_user.as_deref().map(String::as_str),
                proxy_pass.as_deref().map(String::as_str),
            )
            .map_err(map_profile_err)?;

        let start_bridge = opt_bool(params, &["start_bridge", "startBridge"])?.unwrap_or(false);
        let bridge_live = self
            .sync_live_proxy_bridge(&mgr, &record, start_bridge)
            .await?;
        let audit = mgr
            .audit_profile(pid, None, None)
            .map_err(map_profile_err)?;
        Ok(json!({
            "ok": true,
            "action": "set_proxy",
            "bridge_active": bridge_live,
            "profile": redacted_profile_json(&record, bridge_live),
            "audit": audit_report_json(&audit, record.last_exit_geo.as_ref()),
        }))
    }

    pub(super) async fn handle_test_proxy(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let record = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;

        let auto_align = opt_bool(params, &["auto_align_geo", "autoAlignGeo"])?
            .unwrap_or(record.spec.locale_geo.auto_from_proxy);
        let timeout_ms = params
            .get("timeout_ms")
            .or_else(|| params.get("timeoutMs"))
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_PROXY_PROBE_TIMEOUT_MS)
            .clamp(MIN_PROXY_PROBE_TIMEOUT_MS, MAX_PROXY_PROBE_TIMEOUT_MS);

        let creds = if record.spec.proxy.is_proxied() {
            mgr.resolve_proxy_credentials(pid).map_err(map_profile_err)?
        } else {
            None
        };
        let probe = probe_exit_geo(
            &record.spec.proxy,
            creds.as_deref(),
            Duration::from_millis(timeout_ms),
        )
        .await
        .map_err(map_profile_err)?;

        let (updated, audit) = mgr
            .record_exit_geo_and_audit(
                pid,
                Some(probe.exit_geo.clone()),
                Some(probe.latency_ms),
                auto_align,
            )
            .map_err(map_profile_err)?;

        if auto_align {
            if let Some(pool) = self.host_pool() {
                pool.update_profile_fingerprint(pid, &updated.spec);
            }
        }
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": "test_proxy",
            "profile_id": pid,
            "proxy_display": updated.spec.proxy.display_redacted(),
            "exit_geo": probe.exit_geo,
            "latency_ms": probe.latency_ms,
            "provider": probe.provider,
            "auto_aligned": auto_align,
            "audit": audit_report_json(&audit, updated.last_exit_geo.as_ref()),
            "profile": redacted_profile_json(&updated, bridge_live),
        }))
    }

    pub(super) async fn handle_audit(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let mut record = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;

        let probe_exit = opt_bool(params, &["probe_exit_ip", "probeExitIp"])?.unwrap_or(false);
        let auto_align = opt_bool(params, &["auto_align_geo", "autoAlignGeo"])?.unwrap_or(false);

        let report = if probe_exit {
            let creds = if record.spec.proxy.is_proxied() {
                mgr.resolve_proxy_credentials(pid).map_err(map_profile_err)?
            } else {
                None
            };
            let probe = probe_exit_geo(
                &record.spec.proxy,
                creds.as_deref(),
                Duration::from_millis(DEFAULT_PROXY_PROBE_TIMEOUT_MS),
            )
            .await
            .map_err(map_profile_err)?;
            let (updated, fresh) = mgr
                .record_exit_geo_and_audit(
                    pid,
                    Some(probe.exit_geo),
                    Some(probe.latency_ms),
                    auto_align,
                )
                .map_err(map_profile_err)?;
            record = updated;
            fresh
        } else {
            let r = mgr.audit_profile(pid, None, None).map_err(map_profile_err)?;
            record = mgr.get_profile(pid).map_err(map_profile_err)?;
            r
        };

        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": "audit",
            "profile_id": pid,
            "score": report.score,
            "grade": report.grade,
            "is_clean": report.is_clean(),
            "has_blocking_issues": report.has_blocking_issues(),
            "exit_geo": record.last_exit_geo,
            "findings": report.findings,
            "profile": redacted_profile_json(&record, bridge_live),
        }))
    }

    pub(super) fn handle_bind_space(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
        spaces: &SpaceRegistry,
        bind: bool,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let space_id = opt_trimmed_str(params, &["space_id", "spaceId"]).ok_or_else(|| {
            BrowserRpcError::InvalidArgument(
                "browser.profiles space binding requires non-empty 'space_id'".to_string(),
            )
        })?;
        let mgr = self.manager()?;
        let existing = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &existing)?;

        let record = if bind {
            mgr.bind_space(pid, space_id).map_err(map_profile_err)?
        } else {
            mgr.unbind_space(pid, space_id).map_err(map_profile_err)?
        };
        if let Ok(num_id) = parse_space_id_str(space_id) {
            let _ =
                spaces.set_space_profile(num_id, if bind { Some(pid.to_string()) } else { None });
        }
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": if bind { "bind_space" } else { "unbind_space" },
            "profile_id": pid,
            "space_id": space_id,
            "profile": redacted_profile_json(&record, bridge_live),
        }))
    }

    pub(super) fn handle_bind_bot(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
        bind: bool,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let bot_id = opt_trimmed_str(params, &["bot_id", "botId"]).ok_or_else(|| {
            BrowserRpcError::InvalidArgument(
                "browser.profiles bot binding requires non-empty 'bot_id'".to_string(),
            )
        })?;
        let mgr = self.manager()?;
        let existing = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &existing)?;

        let record = if bind {
            mgr.bind_bot(pid, bot_id).map_err(map_profile_err)?
        } else {
            mgr.unbind_bot(pid, bot_id).map_err(map_profile_err)?
        };
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": if bind { "bind_bot" } else { "unbind_bot" },
            "profile_id": pid,
            "bot_id": bot_id,
            "profile": redacted_profile_json(&record, bridge_live),
        }))
    }

    pub(super) fn handle_export_e2ee(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let record = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;
        Ok(json!({
            "ok": true,
            "action": "export_e2ee",
            "profile_id": record.spec.profile_id,
            "category": "fingerprint_profile",
            "schema_version": FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION,
            "e2ee_synced": record.e2ee_synced,
            "has_proxy_credentials": record.spec.proxy.has_credentials,
            "updated_at_ms": record.updated_at_ms,
            "redacted": true,
            "note": "E2EE payload blobs containing vaulted proxy credentials are sealed in-process with UnlockedUserVaultKey and never serialized in plaintext over RPC."
        }))
    }

    pub(super) fn handle_import_e2ee(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let pid = require_profile_id(params)?;
        let mgr = self.manager()?;
        let record = mgr.get_profile(pid).map_err(map_profile_err)?;
        enforce_caller_profile_access(ctx, &record)?;
        let mark_synced = opt_bool(params, &["e2ee_synced", "e2eeSynced"])?.unwrap_or(true);
        let updated = mgr
            .update_profile(
                pid,
                UpdateFingerprintProfilePatch {
                    e2ee_synced: Some(mark_synced),
                    ..Default::default()
                },
            )
            .map_err(map_profile_err)?;
        let bridge_live = self.proxy_bridges().get_remote_proxy_config(pid).is_some();
        Ok(json!({
            "ok": true,
            "action": "import_e2ee",
            "profile_id": updated.spec.profile_id,
            "e2ee_synced": updated.e2ee_synced,
            "profile": redacted_profile_json(&updated, bridge_live),
            "note": "Encrypted E2EE vault blobs are decrypted strictly in-process via FingerprintProfileManager::import_profile_from_e2ee_blob."
        }))
    }

    pub(super) async fn sync_live_proxy_bridge(
        &self,
        mgr: &FingerprintProfileManager,
        record: &FingerprintProfileRecord,
        force_start: bool,
    ) -> Result<bool, BrowserRpcError> {
        let pid = &record.spec.profile_id;
        let bridges = self.proxy_bridges();
        if !record.spec.proxy.is_proxied() {
            bridges.stop_bridge(pid);
            if let Some(pool) = self.host_pool() {
                pool.shutdown_profile(pid);
            }
            return Ok(false);
        }
        let host_active = self.host_pool().is_some_and(|p| p.get_host(pid).is_some());
        let bridge_was_active = bridges.get_remote_proxy_config(pid).is_some();
        if !force_start && !host_active && !bridge_was_active {
            return Ok(false);
        }
        let creds = mgr.resolve_proxy_credentials(pid).map_err(map_profile_err)?;
        match bridges
            .ensure_bridge(pid, &record.spec.proxy, creds.as_deref())
            .await
        {
            Ok(remote_cfg) => {
                if let Some(pool) = self.host_pool() {
                    pool.set_profile_proxy(pid, remote_cfg);
                }
                Ok(true)
            }
            Err(err) => {
                if let Some(pool) = self.host_pool() {
                    pool.set_profile_proxy(pid, None);
                }
                Err(map_profile_err(err))
            }
        }
    }
}

pub(super) fn is_bot_caller(ctx: &BrowserRpcContext) -> bool {
    matches!(
        ctx.caller_scope.trim().to_ascii_lowercase().as_str(),
        "bot" | "agent" | "subagent" | "hermes"
    )
}

pub(super) fn enforce_caller_profile_access(
    ctx: &BrowserRpcContext,
    record: &FingerprintProfileRecord,
) -> Result<(), BrowserRpcError> {
    if is_bot_caller(ctx) && !record.spec.bot_accessible {
        return Err(BrowserRpcError::PermissionDenied(format!(
            "fingerprint profile '{}' has bot_accessible=false and cannot be accessed by bots",
            record.spec.profile_id
        )));
    }
    Ok(())
}

pub(super) fn require_profile_id<'a>(params: &'a Value) -> Result<&'a str, BrowserRpcError> {
    opt_trimmed_str(params, &["profile_id", "profileId", "id"]).ok_or_else(|| {
        BrowserRpcError::InvalidArgument(
            "browser.profiles requires non-empty 'profile_id'".to_string(),
        )
    })
}

pub(super) fn parse_optional_os_family(params: &Value) -> Result<Option<OsFamily>, BrowserRpcError> {
    let Some(raw) = opt_trimmed_str(params, &["os_family", "osFamily", "os"]) else {
        return Ok(None);
    };
    OsFamily::parse_loose(raw).map(Some).ok_or_else(|| {
        BrowserRpcError::InvalidArgument(format!(
            "invalid os_family '{raw}'; expected macos|windows|linux|android|ios"
        ))
    })
}

pub(super) fn parse_optional_webrtc_mode(
    params: &Value,
) -> Result<Option<WebRtcPolicyMode>, BrowserRpcError> {
    let Some(raw) = opt_trimmed_str(params, &["webrtc_mode", "webrtcMode", "webrtc"]) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().replace('-', "_").as_str() {
        "disable_non_proxied_udp" | "proxied_only" | "default" => {
            Ok(Some(WebRtcPolicyMode::DisableNonProxiedUdp))
        }
        "replace_public_ip" | "replace_ip" => Ok(Some(WebRtcPolicyMode::ReplacePublicIp)),
        "disabled" | "off" => Ok(Some(WebRtcPolicyMode::Disabled)),
        other => Err(BrowserRpcError::InvalidArgument(format!(
            "invalid webrtc_mode '{other}'; expected disable_non_proxied_udp|replace_public_ip|disabled"
        ))),
    }
}

pub(super) fn parse_optional_noise_mode(
    params: &Value,
    keys: &[&str],
) -> Result<Option<NoiseMode>, BrowserRpcError> {
    let Some(raw) = opt_trimmed_str(params, keys) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().replace('-', "_").as_str() {
        "off" | "disabled" | "none" => Ok(Some(NoiseMode::Off)),
        "consistent_noise" | "consistent" | "on" | "enabled" => {
            Ok(Some(NoiseMode::ConsistentNoise))
        }
        other => Err(BrowserRpcError::InvalidArgument(format!(
            "invalid noise mode '{other}'; expected consistent_noise|off"
        ))),
    }
}

fn parse_proxy_protocol(raw: &str) -> Result<ProxyProtocol, BrowserRpcError> {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "direct" | "none" => Ok(ProxyProtocol::Direct),
        "http" => Ok(ProxyProtocol::Http),
        "https" => Ok(ProxyProtocol::Https),
        "socks5" | "socks5h" => Ok(ProxyProtocol::Socks5),
        "loopback_tunnel" | "loopback" => Ok(ProxyProtocol::LoopbackTunnel),
        other => Err(BrowserRpcError::InvalidArgument(format!(
            "invalid proxy protocol '{other}'; expected direct|http|https|socks5|loopback_tunnel"
        ))),
    }
}

pub(super) fn parse_optional_proxy_input(
    params: &Value,
) -> Result<
    (
        Option<ProxyProfileSpec>,
        Option<Zeroizing<String>>,
        Option<Zeroizing<String>>,
    ),
    BrowserRpcError,
> {
    let proxy_obj = params.get("proxy").filter(|v| !v.is_null());
    let src = match proxy_obj {
        Some(v) if v.is_object() => v,
        Some(_) => {
            return Err(BrowserRpcError::InvalidArgument(
                "'proxy' must be a JSON object with protocol/host/port".to_string(),
            ));
        }
        None => params,
    };

    let username = opt_trimmed_str(src, &["username", "proxy_username", "proxyUsername"])
        .or_else(|| opt_trimmed_str(params, &["proxy_username", "proxyUsername"]))
        .map(|s| Zeroizing::new(s.to_string()));
    let password = opt_trimmed_str(src, &["password", "proxy_password", "proxyPassword"])
        .or_else(|| opt_trimmed_str(params, &["proxy_password", "proxyPassword"]))
        .map(|s| Zeroizing::new(s.to_string()));

    let proto_raw = opt_trimmed_str(src, &["protocol", "proxy_protocol", "proxyProtocol"]);
    if proxy_obj.is_none() && proto_raw.is_none() {
        return Ok((None, username, password));
    }
    let protocol = match proto_raw {
        Some(p) => parse_proxy_protocol(p)?,
        None => ProxyProtocol::Direct,
    };
    if protocol == ProxyProtocol::Direct {
        return Ok((Some(ProxyProfileSpec::direct()), None, None));
    }

    let host = opt_trimmed_str(src, &["host", "proxy_host", "proxyHost"])
        .unwrap_or("")
        .to_string();
    let port = parse_optional_u16(src, &["port", "proxy_port", "proxyPort"])?.unwrap_or(0);
    let remote_dns = opt_bool(src, &["remote_dns", "remoteDns"])?.unwrap_or(true);
    let fail_closed = opt_bool(src, &["fail_closed", "failClosed"])?.unwrap_or(true);
    let bypass_list = parse_optional_string_vec(src, "bypass_list")?.unwrap_or_default();
    let has_credentials = username.is_some() || password.is_some();

    let spec = ProxyProfileSpec {
        protocol,
        host,
        port,
        credential_ref: None,
        has_credentials,
        bypass_list,
        remote_dns,
        fail_closed,
    };
    Ok((Some(spec), username, password))
}

pub(super) fn parse_optional_u16(
    params: &Value,
    keys: &[&str],
) -> Result<Option<u16>, BrowserRpcError> {
    for key in keys {
        if let Some(val) = params.get(*key) {
            if val.is_null() {
                continue;
            }
            let n = val.as_u64().ok_or_else(|| {
                BrowserRpcError::InvalidArgument(format!("'{key}' must be an integer 0..=65535"))
            })?;
            let clamped = u16::try_from(n).map_err(|_| {
                BrowserRpcError::InvalidArgument(format!("'{key}' value {n} exceeds 65535"))
            })?;
            return Ok(Some(clamped));
        }
    }
    Ok(None)
}

pub(super) fn parse_optional_string_vec(
    params: &Value,
    key: &str,
) -> Result<Option<Vec<String>>, BrowserRpcError> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val.as_array().ok_or_else(|| {
        BrowserRpcError::InvalidArgument(format!("'{key}' must be an array of strings"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            BrowserRpcError::InvalidArgument(format!("every element in '{key}' must be a string"))
        })?;
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Ok(Some(out))
}

pub(super) fn parse_optional_typed<T: serde::de::DeserializeOwned>(
    params: &Value,
    key: &str,
) -> Result<Option<T>, BrowserRpcError> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    serde_json::from_value(val.clone())
        .map(Some)
        .map_err(|e| BrowserRpcError::InvalidArgument(format!("invalid '{key}' payload: {e}")))
}

/// Strictly redacted JSON projection of [`FingerprintProfileRecord`] — NEVER emits raw proxy creds.
pub fn redacted_profile_json(record: &FingerprintProfileRecord, bridge_active: bool) -> Value {
    let spec = &record.spec;
    let seed_preview: String = spec.noise_seed_hex.chars().take(12).collect();
    json!({
        "profile_id": spec.profile_id,
        "name": spec.name,
        "template_id": spec.template_id,
        "os_family": spec.os_family,
        "chromium_major": spec.chromium_major,
        "noise_seed_preview": seed_preview,
        "noise_seed_hex": spec.noise_seed_hex,
        "user_agent": spec.user_agent,
        "platform": spec.platform,
        "proxy": {
            "protocol": spec.proxy.protocol,
            "host": spec.proxy.host,
            "port": spec.proxy.port,
            "display_redacted": spec.proxy.display_redacted(),
            "is_proxied": spec.proxy.is_proxied(),
            "has_credentials": spec.proxy.has_credentials,
            "credential_ref": spec.proxy.credential_ref,
            "remote_dns": spec.proxy.remote_dns,
            "fail_closed": spec.proxy.fail_closed,
            "bypass_list": spec.proxy.bypass_list,
            "bridge_active": bridge_active,
        },
        "locale_geo": spec.locale_geo,
        "webrtc_mode": spec.webrtc_mode,
        "screen": spec.screen,
        "hardware": spec.hardware,
        "webgl": spec.webgl,
        "canvas_mode": spec.canvas_mode,
        "audio_mode": spec.audio_mode,
        "client_rects_mode": spec.client_rects_mode,
        "fonts": spec.fonts,
        "media_devices": spec.media_devices,
        "color_hue": record.color_hue,
        "notes": record.notes,
        "tags": spec.tags,
        "bot_accessible": spec.bot_accessible,
        "bound_space_ids": record.bound_space_ids,
        "bound_bot_ids": record.bound_bot_ids,
        "last_exit_geo": record.last_exit_geo,
        "last_proxy_latency_ms": record.last_proxy_latency_ms,
        "last_audit_score": record.last_audit_score,
        "last_audit_grade": record.last_audit_grade,
        "e2ee_synced": record.e2ee_synced,
        "created_at_ms": record.created_at_ms,
        "updated_at_ms": record.updated_at_ms,
        "last_used_at_ms": record.last_used_at_ms,
    })
}

pub fn audit_report_json(report: &FingerprintAuditReport, exit_geo: Option<&ExitGeoHint>) -> Value {
    json!({
        "score": report.score,
        "grade": report.grade,
        "is_clean": report.is_clean(),
        "has_blocking_issues": report.has_blocking_issues(),
        "exit_geo": exit_geo,
        "findings": report.findings,
    })
}

pub(super) fn map_profile_err(err: BotBrowserError) -> BrowserRpcError {
    match err {
        BotBrowserError::PermissionDenied(msg) => BrowserRpcError::PermissionDenied(msg),
        BotBrowserError::CredentialNotFound(msg) => BrowserRpcError::NotFound(msg),
        BotBrowserError::Unavailable(msg) => BrowserRpcError::unavailable(
            msg,
            "Verify proxy connectivity and local OS Keyring / 0600 vault availability.",
        ),
        BotBrowserError::Storage(msg) if msg.to_ascii_lowercase().contains("not found") => {
            BrowserRpcError::NotFound(msg)
        }
        BotBrowserError::Storage(msg)
            if msg.to_ascii_lowercase().contains("unknown")
                || msg.to_ascii_lowercase().contains("invalid")
                || msg.to_ascii_lowercase().contains("cannot be empty") =>
        {
            BrowserRpcError::InvalidArgument(msg)
        }
        other => BrowserRpcError::Internal(other.to_string()),
    }
}

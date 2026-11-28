//! Live provider quota / rate-limit poller for left-sidebar usage rings (1:1 OpenBot).
//!
//! Queries real upstream quota endpoints for locally connected providers that report live limits:
//! - ChatGPT / Codex: `GET https://chatgpt.com/backend-api/wham/usage`
//!   (`Authorization: Bearer <access_token>`, `ChatGPT-Account-ID`, `originator: codex_cli_rs`)
//! - Claude: `GET https://api.anthropic.com/api/oauth/usage`
//!   (`Authorization: Bearer <oauth_token>`, `anthropic-beta: oauth-2025-04-20`)
//! - Kimi: `GET https://api.kimi.com/coding/v1/usages`
//! - OpenCode Go: `GET https://opencode.ai/zen/go/v1/usage`
//!
//! Never fabricates or substitutes context/cache ratios when a provider does not report live limits.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use magpie_gateway::{
    build_proxy_aware_http_client, extract_jwt_exp_ms, ClientSubscriptionSyncItem,
    CodexTokenManager, SubscriptionKind, DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS,
};
use openbot_contracts::providers::AgentProviderId;
use serde_json::Value;

use crate::views::openbot::shell_state::{UsageRingMetric, UsageRingWindow};

pub const CODEX_WHAM_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const CLAUDE_OAUTH_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const KIMI_CODING_USAGE_URL: &str = "https://api.kimi.com/coding/v1/usages";
pub const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";

/// Default minimum cache freshness interval (4 minutes, matching OpenBot's 4m gate / 5m poll).
pub const USAGE_POLL_CACHE_TTL_MS: i64 = 4 * 60 * 1000;
/// Periodic background polling cadence (5 minutes).
pub const USAGE_POLL_INTERVAL_SECS: u64 = 5 * 60;

/// Maps window duration in minutes to OpenBot's Chinese & English labels (`5 小时` / `每周`).
pub fn window_labels_for_duration(duration_mins: Option<u32>, fallback_index: usize) -> (String, String) {
    match duration_mins {
        Some(m) if m >= 9_000 => ("每周".to_string(), "Weekly".to_string()),
        Some(m) if m >= 1_440 => {
            let days = (m as f32 / 1440.0).round().max(1.0) as u32;
            (format!("{days} 天"), format!("{days}-day"))
        }
        Some(m) if m >= 60 => {
            let hrs = (m as f32 / 60.0).round().max(1.0) as u32;
            (format!("{hrs} 小时"), format!("{hrs}-hour"))
        }
        Some(m) if m > 0 => (format!("{m} 分钟"), format!("{m}m")),
        _ => {
            if fallback_index == 0 {
                ("5 小时".to_string(), "5-hour".to_string())
            } else {
                ("每周".to_string(), "Weekly".to_string())
            }
        }
    }
}

fn parse_iso_or_unix_timestamp(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        if n > 10_000_000_000 {
            return Some(n / 1000);
        }
        return (n > 0).then_some(n);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f > 0.0 {
            let n = f as i64;
            return Some(if n > 10_000_000_000 { n / 1000 } else { n });
        }
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.timestamp());
        }
        if let Ok(n) = trimmed.parse::<i64>() {
            return Some(if n > 10_000_000_000 { n / 1000 } else { n });
        }
    }
    None
}

/// Parses ChatGPT/Codex `GET /backend-api/wham/usage` JSON payload into OpenBot windows.
pub fn parse_codex_wham_usage_json(body: &Value) -> Vec<UsageRingWindow> {
    let mut windows = Vec::new();
    let rl = body.get("rate_limit").unwrap_or(body);

    for (idx, key) in ["primary_window", "secondary_window"].iter().enumerate() {
        let Some(win) = rl.get(*key).and_then(|v| v.as_object()) else {
            continue;
        };
        let used = win
            .get("used_percent")
            .and_then(|v| v.as_f64())
            .map(|v| v as f32);
        let Some(used_pct) = used else {
            continue;
        };
        let dur_mins = win
            .get("limit_window_seconds")
            .and_then(|v| v.as_u64())
            .map(|s| ((s as f64) / 60.0).round().max(1.0) as u32)
            .or_else(|| {
                win.get("window_minutes")
                    .and_then(|v| v.as_u64())
                    .map(|m| m as u32)
            })
            .or_else(|| Some(if idx == 0 { 300 } else { 10_080 }));
        let resets_at = win
            .get("reset_at")
            .and_then(parse_iso_or_unix_timestamp)
            .or_else(|| {
                win.get("reset_after_seconds")
                    .and_then(|v| v.as_i64())
                    .filter(|&s| s > 0)
                    .map(|s| Utc::now().timestamp() + s)
            });
        let (zh, en) = window_labels_for_duration(dur_mins, idx);
        windows.push(UsageRingWindow::new(zh, en, used_pct, dur_mins, resets_at));
    }

    windows.sort_by_key(|w| w.duration_mins.unwrap_or(u32::MAX));
    windows
}

/// Parses Claude `GET /api/oauth/usage` JSON payload into OpenBot windows.
pub fn parse_claude_oauth_usage_json(body: &Value) -> Vec<UsageRingWindow> {
    let mut windows = Vec::new();
    let specs: &[(&str, u32, usize)] = &[
        ("five_hour", 300, 0),
        ("seven_day", 10_080, 1),
    ];
    for &(field, default_mins, idx) in specs {
        let Some(win) = body.get(field).and_then(|v| v.as_object()) else {
            continue;
        };
        let used = win
            .get("utilization")
            .or_else(|| win.get("used_percent"))
            .and_then(|v| v.as_f64())
            .map(|v| v as f32);
        let Some(used_pct) = used else {
            continue;
        };
        let resets_at = win
            .get("resets_at")
            .or_else(|| win.get("reset_at"))
            .and_then(parse_iso_or_unix_timestamp);
        let (zh, en) = window_labels_for_duration(Some(default_mins), idx);
        windows.push(UsageRingWindow::new(
            zh,
            en,
            used_pct,
            Some(default_mins),
            resets_at,
        ));
    }
    windows.sort_by_key(|w| w.duration_mins.unwrap_or(u32::MAX));
    windows
}

/// Parses Kimi `GET /coding/v1/usages` JSON payload into OpenBot windows.
pub fn parse_kimi_usage_json(body: &Value) -> Vec<UsageRingWindow> {
    let mut windows = Vec::new();
    if let Some(limits) = body.get("limits").and_then(|v| v.as_array()) {
        for (idx, item) in limits.iter().enumerate() {
            let detail = item.get("detail").unwrap_or(item);
            let limit = detail.get("limit").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let used = detail.get("used").and_then(|v| v.as_f64());
            let remaining = detail.get("remaining").and_then(|v| v.as_f64());
            let used_pct = if limit > 0.0 {
                if let Some(u) = used {
                    Some(((u / limit) * 100.0) as f32)
                } else {
                    remaining.map(|r| (((limit - r) / limit) * 100.0) as f32)
                }
            } else {
                None
            };
            let Some(pct) = used_pct else {
                continue;
            };
            let dur_mins = item
                .get("window")
                .and_then(|w| {
                    let dur = w.get("duration").and_then(|v| v.as_u64())?;
                    let unit = w.get("timeUnit").and_then(|v| v.as_str()).unwrap_or("");
                    if unit.contains("HOUR") {
                        Some((dur * 60) as u32)
                    } else if unit.contains("DAY") {
                        Some((dur * 1440) as u32)
                    } else if unit.contains("MINUTE") {
                        Some(dur as u32)
                    } else {
                        None
                    }
                });
            let resets_at = detail
                .get("resetTime")
                .and_then(parse_iso_or_unix_timestamp);
            let (zh, en) = window_labels_for_duration(dur_mins, idx);
            windows.push(UsageRingWindow::new(zh, en, pct, dur_mins, resets_at));
        }
    }
    if let Some(usage) = body.get("usage").and_then(|v| v.as_object()) {
        let limit = usage.get("limit").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let used = usage.get("used").and_then(|v| v.as_f64());
        if limit > 0.0 {
            if let Some(u) = used {
                let pct = ((u / limit) * 100.0) as f32;
                let resets_at = usage.get("resetTime").and_then(parse_iso_or_unix_timestamp);
                windows.push(UsageRingWindow::new(
                    "每周",
                    "Weekly",
                    pct,
                    Some(10_080),
                    resets_at,
                ));
            }
        }
    }
    windows.sort_by_key(|w| w.duration_mins.unwrap_or(u32::MAX));
    windows.truncate(2);
    windows
}

/// Parses OpenCode Go `GET /zen/go/v1/usage` JSON payload into OpenBot windows.
pub fn parse_opencode_go_usage_json(body: &Value) -> Vec<UsageRingWindow> {
    let mut windows = Vec::new();
    let specs: &[(&str, u32, usize)] = &[
        ("rollingUsage", 300, 0),
        ("weeklyUsage", 10_080, 1),
    ];
    for &(field, default_mins, idx) in specs {
        let Some(win) = body.get(field).and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(pct) = win
            .get("usagePercent")
            .or_else(|| win.get("usedPercent"))
            .and_then(|v| v.as_f64())
            .map(|v| v as f32)
        else {
            continue;
        };
        let resets_at = win
            .get("resetInSec")
            .and_then(|v| v.as_i64())
            .filter(|&s| s > 0)
            .map(|s| Utc::now().timestamp() + s)
            .or_else(|| win.get("resetAt").and_then(parse_iso_or_unix_timestamp));
        let (zh, en) = window_labels_for_duration(Some(default_mins), idx);
        windows.push(UsageRingWindow::new(
            zh,
            en,
            pct,
            Some(default_mins),
            resets_at,
        ));
    }
    windows.sort_by_key(|w| w.duration_mins.unwrap_or(u32::MAX));
    windows
}

async fn resolve_codex_bearer(
    http: &reqwest::Client,
    item: &ClientSubscriptionSyncItem,
) -> Option<String> {
    let now_ms = Utc::now().timestamp_millis();
    if let Some(tok) = item
        .access_token
        .as_deref()
        .or(item.account.access_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let fresh = extract_jwt_exp_ms(tok)
            .is_none_or(|exp| exp > now_ms.saturating_add(DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS));
        if fresh {
            return Some(tok.to_string());
        }
    }
    if let Some(ref oauth) = item.codex_oauth {
        if !oauth.refresh_token.trim().is_empty() {
            let mut mgr = CodexTokenManager::new(oauth.refresh_token.clone());
            if let Some(ref cid) = oauth.client_id {
                if !cid.trim().is_empty() {
                    mgr = mgr.with_client_id(cid.clone());
                }
            }
            if let Some(ref url) = oauth.token_url {
                if !url.trim().is_empty() {
                    mgr = mgr.with_token_url(url.clone());
                }
            }
            if item.account.source_path.ends_with("auth.json") {
                mgr = mgr.with_persist_path(std::path::PathBuf::from(&item.account.source_path));
            }
            if let Ok(Ok(fresh)) = tokio::time::timeout(
                Duration::from_secs(8),
                mgr.get_or_refresh_token(http, now_ms),
            )
            .await
            {
                return Some(fresh);
            }
        }
    }
    item.access_token
        .clone()
        .or_else(|| item.account.access_token.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn fetch_codex_live_usage(
    http: &reqwest::Client,
    item: &ClientSubscriptionSyncItem,
    endpoint_url: &str,
) -> UsageRingMetric {
    let acct_label = item
        .account
        .email
        .clone()
        .or_else(|| item.account.account_id.clone());
    let Some(token) = resolve_codex_bearer(http, item).await else {
        return UsageRingMetric::from_live_windows(
            AgentProviderId::Codex,
            "ChatGPT",
            "codex",
            acct_label,
            Vec::new(),
            true,
        );
    };

    let mut req = http
        .get(endpoint_url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(reqwest::header::ACCEPT, "application/json")
        .header("originator", "codex_cli_rs")
        .header(reqwest::header::USER_AGENT, "codex_cli_rs/0.170.0");
    if let Some(acct_id) = item
        .account
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.header("ChatGPT-Account-ID", acct_id);
    }

    match tokio::time::timeout(Duration::from_secs(8), req.send()).await {
        Ok(Ok(resp)) if resp.status().is_success() => {
            if let Ok(json) = resp.json::<Value>().await {
                let windows = parse_codex_wham_usage_json(&json);
                return UsageRingMetric::from_live_windows(
                    AgentProviderId::Codex,
                    "ChatGPT",
                    "codex",
                    acct_label,
                    windows.clone(),
                    windows.is_empty(),
                );
            }
            UsageRingMetric::from_live_windows(
                AgentProviderId::Codex,
                "ChatGPT",
                "codex",
                acct_label,
                Vec::new(),
                true,
            )
        }
        _ => UsageRingMetric::from_live_windows(
            AgentProviderId::Codex,
            "ChatGPT",
            "codex",
            acct_label,
            Vec::new(),
            true,
        ),
    }
}

async fn fetch_claude_live_usage(
    http: &reqwest::Client,
    item: &ClientSubscriptionSyncItem,
    endpoint_url: &str,
) -> Option<UsageRingMetric> {
    let token = item
        .access_token
        .as_deref()
        .or(item.account.access_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    // Only Claude OAuth subscription tokens (`sk-ant-oat*`) report live plan limits; API keys do not.
    if !token.starts_with("sk-ant-oat") {
        return None;
    }
    let acct_label = item.account.email.clone();
    let req = http
        .get(endpoint_url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(reqwest::header::ACCEPT, "application/json");
    match tokio::time::timeout(Duration::from_secs(8), req.send()).await {
        Ok(Ok(resp)) if resp.status().is_success() => {
            if let Ok(json) = resp.json::<Value>().await {
                let windows = parse_claude_oauth_usage_json(&json);
                return Some(UsageRingMetric::from_live_windows(
                    AgentProviderId::Claude,
                    "Claude",
                    "claude",
                    acct_label,
                    windows.clone(),
                    windows.is_empty(),
                ));
            }
            Some(UsageRingMetric::from_live_windows(
                AgentProviderId::Claude,
                "Claude",
                "claude",
                acct_label,
                Vec::new(),
                true,
            ))
        }
        _ => Some(UsageRingMetric::from_live_windows(
            AgentProviderId::Claude,
            "Claude",
            "claude",
            acct_label,
            Vec::new(),
            true,
        )),
    }
}

async fn fetch_kimi_live_usage_from_home(
    http: &reqwest::Client,
    home: &Path,
    endpoint_url: &str,
) -> Option<UsageRingMetric> {
    let cred_path = home.join(".kimi").join("credentials").join("kimi-code.json");
    let raw = std::fs::read_to_string(&cred_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let req = http
        .get(endpoint_url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(reqwest::header::ACCEPT, "application/json");
    match tokio::time::timeout(Duration::from_secs(8), req.send()).await {
        Ok(Ok(resp)) if resp.status().is_success() => {
            let json = resp.json::<Value>().await.ok()?;
            let windows = parse_kimi_usage_json(&json);
            if windows.is_empty() {
                None
            } else {
                Some(UsageRingMetric::from_live_windows(
                    AgentProviderId::Kimi,
                    "Kimi",
                    "kimi",
                    None,
                    windows,
                    false,
                ))
            }
        }
        _ => None,
    }
}

/// Polls real live rate-limit quotas for all connected local providers that support usage reporting.
/// Returns at most ONE ring per provider family (using the primary connected account), strictly
/// matching OpenBot's `PageRail` sidebar rings (no fake or placeholder rings!).
pub async fn poll_live_provider_usage_rings(
    local_items: &[ClientSubscriptionSyncItem],
    home_dir: Option<&Path>,
) -> Vec<UsageRingMetric> {
    if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Vec::new();
    }

    let http = build_proxy_aware_http_client(Some(Duration::from_secs(6)), Some(Duration::from_secs(10)));
    let mut rings: Vec<UsageRingMetric> = Vec::new();

    // 1. ChatGPT / Codex (first connected active account)
    if let Some(codex_item) = local_items
        .iter()
        .find(|i| i.account.kind == SubscriptionKind::CodexChatGpt && i.account.active)
    {
        rings.push(fetch_codex_live_usage(&http, codex_item, CODEX_WHAM_USAGE_URL).await);
    }

    // 2. Claude (first connected active OAuth subscription account)
    if let Some(claude_item) = local_items
        .iter()
        .find(|i| i.account.kind == SubscriptionKind::ClaudeCode && i.account.active)
    {
        if let Some(metric) = fetch_claude_live_usage(&http, claude_item, CLAUDE_OAUTH_USAGE_URL).await {
            rings.push(metric);
        }
    }

    // 3. Kimi (when `~/.kimi/credentials/kimi-code.json` exists)
    if let Some(home) = home_dir {
        if let Some(metric) = fetch_kimi_live_usage_from_home(&http, home, KIMI_CODING_USAGE_URL).await {
            rings.push(metric);
        }
    }

    rings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::openbot::shell_state::{format_usage_reset_in, UsageTone};

    #[test]
    fn parses_codex_wham_usage_and_orders_outer_weekly_inner_five_hour() {
        let now = Utc::now().timestamp();
        let payload = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 0.0,
                    "limit_window_seconds": 18000,
                    "reset_at": now + 18000
                },
                "secondary_window": {
                    "used_percent": 1.0,
                    "limit_window_seconds": 604800,
                    "reset_at": now + 5 * 86400 + 15 * 3600
                }
            }
        });
        let windows = parse_codex_wham_usage_json(&payload);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label_zh, "5 小时");
        assert_eq!(windows[0].remaining_percent, 100.0);
        assert_eq!(windows[1].label_zh, "每周");
        assert_eq!(windows[1].remaining_percent, 99.0);

        let metric = UsageRingMetric::from_live_windows(
            AgentProviderId::Codex,
            "ChatGPT",
            "codex",
            Some("bhrumom@gmail.com".to_string()),
            windows,
            false,
        );
        // Outer ring = Weekly (99%), Inner ring = 5-hour (100%)
        assert!((metric.primary_ratio.unwrap() - 0.99).abs() < 0.001);
        assert!((metric.secondary_ratio.unwrap() - 1.0).abs() < 0.001);
        assert!(!metric.unavailable);
        let layers = metric.ring_windows_outer_first();
        assert_eq!(layers[0].label_zh, "每周");
        assert_eq!(layers[1].label_zh, "5 小时");
    }

    #[test]
    fn parses_claude_and_kimi_and_opencode_go_usage() {
        let claude = serde_json::json!({
            "five_hour": { "utilization": 75.0, "resets_at": "2026-11-28T23:00:00Z" },
            "seven_day": { "utilization": 92.0, "resets_at": "2026-12-03T10:00:00Z" }
        });
        let cw = parse_claude_oauth_usage_json(&claude);
        assert_eq!(cw.len(), 2);
        assert_eq!(cw[0].remaining_percent, 25.0);
        assert_eq!(cw[0].tone(), UsageTone::Warning);
        assert_eq!(cw[1].remaining_percent, 8.0);
        assert_eq!(cw[1].tone(), UsageTone::Critical);

        let kimi = serde_json::json!({
            "limits": [
                {
                    "window": { "duration": 5, "timeUnit": "TIME_UNIT_HOUR" },
                    "detail": { "limit": 100, "used": 20, "resetTime": 1900000000 }
                }
            ]
        });
        let kw = parse_kimi_usage_json(&kimi);
        assert_eq!(kw.len(), 1);
        assert_eq!(kw[0].remaining_percent, 80.0);

        let oc = serde_json::json!({
            "rollingUsage": { "usagePercent": 40.0, "resetInSec": 7200 },
            "weeklyUsage": { "usagePercent": 15.0, "resetInSec": 400000 }
        });
        let ow = parse_opencode_go_usage_json(&oc);
        assert_eq!(ow.len(), 2);
        assert_eq!(ow[0].remaining_percent, 60.0);
        assert_eq!(ow[1].remaining_percent, 85.0);
    }

    #[test]
    fn countdown_and_pace_tick_match_openbot_format() {
        let now = 1_700_000_000i64;
        assert_eq!(
            format_usage_reset_in(now + 5 * 3600, now, true).as_deref(),
            Some("5 小时 0 分")
        );
        assert_eq!(
            format_usage_reset_in(now + 5 * 86400 + 15 * 3600, now, true).as_deref(),
            Some("5 天 15 小时")
        );
        let w = UsageRingWindow::new("每周", "Weekly", 1.0, Some(10_080), Some(now + 5 * 86400));
        let pace = w.pace_remaining_ratio(now).expect("pace");
        assert!((pace - (5.0 / 7.0)).abs() < 0.01);
    }
}

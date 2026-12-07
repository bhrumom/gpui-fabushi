//! `fabushi.host.v1` tool execution, headless WASM parity, slash commands,
//! L1 declarative UI projection, and Local-First storage serialization for
//! Global Dharma & Zen Room (`com.fabushi.global-dharma`).

use std::collections::{BTreeMap, BTreeSet};

use crate::fabushi_host_ffi::{
    HOST_ERR_INVALID_ARGS, HOST_ERR_QUOTA_EXCEEDED, LOCAL_STORAGE_MAX_VALUE_BYTES,
    STORAGE_NS_LOCAL, STORAGE_NS_SYNC, SYNC_STORAGE_MAX_VALUE_BYTES, host_emit_event,
    host_file_meta, host_file_read, host_storage_delete, host_storage_get, host_storage_set,
};
use fabushi_miniapp::achievements::AchievementSystem;
use fabushi_miniapp::countries::country_name_zh_fast;
use fabushi_miniapp::manifest::{
    find_dharma_package_fuzzy, find_sutra_fuzzy, resolve_country_targets,
};
use fabushi_miniapp::state::{
    AppTab, FabushiClientState, HttpActionEffect, HttpResponsePayload, LockedPractice,
    PracticeRecordDto, PracticeStatsDto, SubjectStatsDto, UiCommand, UserProfileDto,
    ViewModelSnapshot,
};
use fabushi_miniapp::sutras::{all_dharma_packages, all_sutras, format_leaderboard_bytes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const APP_ID: &str = "com.fabushi.global-dharma";
pub const HOST_PROTOCOL_V1: &str = "fabushi.host.v1";
pub const LOCAL_STATE_KEY: &str = "fabushi:global-dharma:state:v1";

#[derive(Debug, Deserialize)]
pub struct ToolInvocationRequest {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Deserialize)]
pub struct SlashCommandRequest {
    pub command: String,
    #[serde(default)]
    pub args: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct UiSchemaRequest {
    #[serde(default)]
    pub surface: String,
}

#[derive(Debug, Clone)]
pub enum ToolExecutionOutcome {
    Ok(Value),
    RequiresUi { tool: String, reason: String },
    Error(String),
}

fn default_schema_version() -> u32 {
    1
}

fn default_country_list() -> Vec<String> {
    vec!["ALL".to_string()]
}

fn default_next_record_id() -> i64 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedActiveTransfer {
    pub transfer_id: String,
    pub active: bool,
    pub content_title: String,
    pub content_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sutra: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dharma_package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_text: Option<String>,
    #[serde(default)]
    pub target_countries: Vec<String>,
    #[serde(default)]
    pub is_looping: bool,
    #[serde(default)]
    pub max_rounds: u32,
    #[serde(default)]
    pub interval_secs: u32,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default)]
    pub credited_initial_round: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfflineStorageSnapshot {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub profile: UserProfileDto,
    #[serde(default)]
    pub locked_practice: Option<LockedPractice>,
    #[serde(default)]
    pub practice_records: Vec<PracticeRecordDto>,
    #[serde(default)]
    pub practice_stats: PracticeStatsDto,
    #[serde(default = "default_country_list")]
    pub country_list: Vec<String>,
    #[serde(default)]
    pub is_looping: bool,
    #[serde(default)]
    pub is_field_energy_mode: bool,
    #[serde(default)]
    pub is_local_loopback_enabled: bool,
    #[serde(default)]
    pub unlocked_achievement_ids: Vec<String>,
    #[serde(default = "default_next_record_id")]
    pub next_record_id: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub chant_count: u32,
    #[serde(default)]
    pub is_in_session: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_transfer: Option<PersistedActiveTransfer>,
}

fn format_utc_date_time(epoch_ms: i64, tz_offset_minutes: i32) -> (String, String) {
    let local_secs = epoch_ms.div_euclid(1000) + i64::from(tz_offset_minutes) * 60;
    let days = local_secs.div_euclid(86_400);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        format!("{year:04}-{m:02}-{d:02}"),
        format!("{hour:02}:{minute:02}"),
    )
}

fn next_updated_at_ms(state: &FabushiClientState, args: &Value, prev_updated_at_ms: i64) -> i64 {
    let arg_ts = args
        .get("timestamp_ms")
        .or_else(|| args.get("timestampMs"))
        .or_else(|| args.get("now_ms"))
        .or_else(|| args.get("nowMs"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let state_ts = if state.now_ms.is_finite() && state.now_ms > 0.0 {
        state.now_ms as i64
    } else {
        0
    };
    let candidate = arg_ts.max(state_ts);
    if candidate > prev_updated_at_ms {
        candidate
    } else {
        prev_updated_at_ms.saturating_add(1)
    }
}

fn compute_practice_stats(records: &[PracticeRecordDto], today: &str) -> PracticeStatsDto {
    let mut today_sutra: Option<String> = None;
    let mut today_count: u64 = 0;
    let mut today_duration_minutes: u64 = 0;
    let mut total_count: u64 = 0;
    let mut total_duration_minutes: u64 = 0;
    let mut days: BTreeSet<String> = BTreeSet::new();
    let mut by_sub: BTreeMap<String, (u64, u64, BTreeSet<String>)> = BTreeMap::new();

    for rec in records {
        let chants = u64::from(rec.chant_count);
        let mins = u64::from(rec.duration_minutes);
        total_count = total_count.saturating_add(chants);
        total_duration_minutes = total_duration_minutes.saturating_add(mins);
        if !rec.record_date.is_empty() {
            days.insert(rec.record_date.clone());
        }
        if !today.is_empty() && rec.record_date == today {
            today_count = today_count.saturating_add(chants);
            today_duration_minutes = today_duration_minutes.saturating_add(mins);
            if today_sutra.is_none() {
                today_sutra = Some(rec.sutra_name.clone());
            }
        }
        let entry = by_sub
            .entry(rec.sutra_name.clone())
            .or_insert_with(|| (0, 0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(chants);
        entry.1 = entry.1.saturating_add(mins);
        if !rec.record_date.is_empty() {
            entry.2.insert(rec.record_date.clone());
        }
    }

    let by_subject = by_sub
        .into_iter()
        .map(|(sutra_name, (count, duration_minutes, sub_days))| SubjectStatsDto {
            sutra_name,
            count,
            duration_minutes,
            days: sub_days.len() as u64,
        })
        .collect();

    let total_days = days.len() as u64;
    PracticeStatsDto {
        today_sutra,
        today_count,
        today_duration_minutes,
        total_records: records.len() as u64,
        total_count,
        total_duration_minutes,
        total_days,
        consecutive_days: total_days,
        by_subject,
    }
}

fn hydrate_from_host_storage(state: &mut FabushiClientState) -> Option<OfflineStorageSnapshot> {
    let local_res = host_storage_get(STORAGE_NS_LOCAL, LOCAL_STATE_KEY);
    let sync_res = host_storage_get(STORAGE_NS_SYNC, LOCAL_STATE_KEY);

    if matches!(local_res, Err(HOST_ERR_INVALID_ARGS))
        && matches!(sync_res, Err(HOST_ERR_INVALID_ARGS))
    {
        return None;
    }

    let local_snap = local_res
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<OfflineStorageSnapshot>(&raw).ok());
    let sync_snap = sync_res
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<OfflineStorageSnapshot>(&raw).ok());

    let mut chosen = match (local_snap, sync_snap) {
        (Some(loc), Some(syn)) => {
            if syn.updated_at_ms > loc.updated_at_ms {
                syn
            } else {
                loc
            }
        }
        (Some(loc), None) => loc,
        (None, Some(syn)) => syn,
        (None, None) => return None,
    };

    if !chosen.practice_records.is_empty()
        && chosen.practice_stats.total_records as usize != chosen.practice_records.len()
    {
        let ref_date = chosen
            .practice_records
            .first()
            .map(|r| r.record_date.as_str())
            .unwrap_or("");
        chosen.practice_stats = compute_practice_stats(&chosen.practice_records, ref_date);
    }

    let _ = hydrate_storage_state_logic_only(state, chosen.clone());
    Some(chosen)
}

fn persist_to_host_storage(
    state: &FabushiClientState,
    updated_at_ms: i64,
    next_record_id: i64,
    active_transfer: Option<PersistedActiveTransfer>,
    tool_name: &str,
) -> bool {
    let mut snap = export_storage_state(state);
    snap.updated_at_ms = updated_at_ms;
    snap.next_record_id = next_record_id.max(1);
    snap.active_transfer = active_transfer;

    let mut serialized = match serde_json::to_string(&snap) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if serialized.len() > LOCAL_STORAGE_MAX_VALUE_BYTES {
        if let Some(ref mut at) = snap.active_transfer {
            if let Some(ref prev) = at.preview_text {
                at.preview_text = Some(truncate_utf8_bytes(prev, 1024));
            }
        }
        while snap.practice_records.len() > 32 {
            snap.practice_records.pop();
        }
        serialized = match serde_json::to_string(&snap) {
            Ok(s) => s,
            Err(_) => return false,
        };
    }

    match host_storage_set(STORAGE_NS_LOCAL, LOCAL_STATE_KEY, &serialized) {
        Ok(()) => {
            if serialized.len() <= SYNC_STORAGE_MAX_VALUE_BYTES {
                if let Err(HOST_ERR_QUOTA_EXCEEDED) =
                    host_storage_set(STORAGE_NS_SYNC, LOCAL_STATE_KEY, &serialized)
                {
                    let _ = host_storage_delete(STORAGE_NS_SYNC, LOCAL_STATE_KEY);
                }
            } else {
                let _ = host_storage_delete(STORAGE_NS_SYNC, LOCAL_STATE_KEY);
            }
            let invalidated_payload = json!({
                "appId": APP_ID,
                "tool": tool_name,
                "mutatedKeys": [LOCAL_STATE_KEY],
                "updatedAtMs": updated_at_ms
            });
            let _ = host_emit_event("state_invalidated", &invalidated_payload.to_string());
            let summary = build_offering_summary_from_state(state);
            let _ = host_emit_event("ai.state", &summary.to_string());
            true
        }
        Err(_) => false,
    }
}

pub fn build_offering_summary_from_state(state: &FabushiClientState) -> Value {
    let global_data_sent_formatted = format_leaderboard_bytes(state.global_data_sent_bytes);
    let region_summary = state.region_summary();
    let status_text = if state.is_transferring {
        let loop_suffix = if state.is_looping {
            format!(" · 循环第 {} 轮", state.loop_count.max(1))
        } else {
            String::new()
        };
        format!(
            "发送中: 《{}》 → {}{} · 已传 {}",
            if state.current_sending_scripture.is_empty() {
                "经典"
            } else {
                &state.current_sending_scripture
            },
            if state.current_sending_country.is_empty() {
                "ALL"
            } else {
                &state.current_sending_country
            },
            loop_suffix,
            global_data_sent_formatted
        )
    } else if state.is_in_session {
        format!("禅室共修进行中 · 念诵 {} 遍", state.chant_count)
    } else if state.global_sent_count > 0 {
        format!(
            "已累计传经: {} · 触达 {} 国",
            global_data_sent_formatted, state.global_sent_count
        )
    } else {
        "全球法布施 / 禅房已就绪（离线优先）".to_string()
    };

    let tab_str = match state.active_tab {
        AppTab::Home => "home",
        AppTab::ZenRoom => "zen_room",
        AppTab::Profile => "profile",
    };

    json!({
        "appId": APP_ID,
        "protocol": HOST_PROTOCOL_V1,
        "activeTab": tab_str,
        "active_tab": tab_str,
        "isTransferring": state.is_transferring,
        "is_transferring": state.is_transferring,
        "currentSendingScripture": state.current_sending_scripture,
        "current_sending_scripture": state.current_sending_scripture,
        "currentSendingCountry": state.current_sending_country,
        "current_sending_country": state.current_sending_country,
        "globalSentCount": state.global_sent_count,
        "global_sent_count": state.global_sent_count,
        "globalDataSentFormatted": global_data_sent_formatted,
        "global_data_sent_formatted": global_data_sent_formatted,
        "regionSummary": region_summary,
        "region_summary": region_summary,
        "countryList": state.country_list,
        "country_list": state.country_list,
        "isLooping": state.is_looping,
        "is_looping": state.is_looping,
        "loopCount": state.loop_count,
        "loop_count": state.loop_count,
        "isInSession": state.is_in_session,
        "is_in_session": state.is_in_session,
        "chantCount": state.chant_count,
        "chant_count": state.chant_count,
        "todayChants": state.practice_stats.today_count,
        "totalChants": state.practice_stats.total_count,
        "consecutiveDays": state.practice_stats.consecutive_days,
        "lockedPractice": state.locked_practice.as_ref().map(|p| p.title.clone()),
        "locked_practice": state.locked_practice,
        "total_transfer_bytes": state.profile.total_transfer_bytes,
        "total_transfer_count": state.profile.total_transfer_count,
        "total_practice_sessions": state.profile.total_practice_sessions,
        "total_practice_chants": state.profile.total_practice_chants,
        "unlockedAchievements": state.achievement_system.unlocked_count(),
        "totalAchievements": AchievementSystem::catalog_len(),
        "statusText": status_text,
        "status_text": status_text
    })
}

pub fn build_offering_summary(vm: &ViewModelSnapshot) -> Value {
    let status_text = if vm.is_transferring {
        let loop_suffix = if vm.is_looping {
            format!(" · 循环第 {} 轮", vm.loop_count.max(1))
        } else {
            String::new()
        };
        format!(
            "发送中: 《{}》 → {}{} · 已传 {}",
            if vm.current_sending_scripture.is_empty() {
                "经典"
            } else {
                &vm.current_sending_scripture
            },
            if vm.current_sending_country.is_empty() {
                "ALL"
            } else {
                &vm.current_sending_country
            },
            loop_suffix,
            vm.global_data_sent_formatted
        )
    } else if vm.is_in_session {
        format!("禅室共修进行中 · 念诵 {} 遍", vm.chant_count)
    } else if vm.global_sent_count > 0 {
        format!(
            "已累计传经: {} · 触达 {} 国",
            vm.global_data_sent_formatted, vm.global_sent_count
        )
    } else {
        "全球法布施 / 禅房已就绪（离线优先）".to_string()
    };

    let tab_str = match vm.active_tab {
        AppTab::Home => "home",
        AppTab::ZenRoom => "zen_room",
        AppTab::Profile => "profile",
    };

    json!({
        "appId": APP_ID,
        "protocol": HOST_PROTOCOL_V1,
        "activeTab": tab_str,
        "active_tab": tab_str,
        "isTransferring": vm.is_transferring,
        "is_transferring": vm.is_transferring,
        "currentSendingScripture": vm.current_sending_scripture,
        "current_sending_scripture": vm.current_sending_scripture,
        "currentSendingCountry": vm.current_sending_country,
        "current_sending_country": vm.current_sending_country,
        "globalSentCount": vm.global_sent_count,
        "global_sent_count": vm.global_sent_count,
        "globalDataSentFormatted": vm.global_data_sent_formatted,
        "global_data_sent_formatted": vm.global_data_sent_formatted,
        "regionSummary": vm.region_summary,
        "region_summary": vm.region_summary,
        "countryList": vm.country_list,
        "country_list": vm.country_list,
        "isLooping": vm.is_looping,
        "is_looping": vm.is_looping,
        "loopCount": vm.loop_count,
        "loop_count": vm.loop_count,
        "isInSession": vm.is_in_session,
        "is_in_session": vm.is_in_session,
        "chantCount": vm.chant_count,
        "chant_count": vm.chant_count,
        "todayChants": vm.practice_stats.today_count,
        "totalChants": vm.practice_stats.total_count,
        "consecutiveDays": vm.practice_stats.consecutive_days,
        "lockedPractice": vm.locked_practice.as_ref().map(|p| p.title.clone()),
        "locked_practice": vm.locked_practice,
        "total_transfer_bytes": vm.profile.total_transfer_bytes,
        "total_transfer_count": vm.profile.total_transfer_count,
        "total_practice_sessions": vm.profile.total_practice_sessions,
        "total_practice_chants": vm.profile.total_practice_chants,
        "unlockedAchievements": vm.achievements.iter().filter(|a| a.unlocked).count(),
        "totalAchievements": vm.achievements.len(),
        "statusText": status_text,
        "status_text": status_text
    })
}

pub fn list_flagship_tools_json() -> Value {
    json!({
        "appId": APP_ID,
        "protocol": HOST_PROTOCOL_V1,
        "tools": [
            {
                "name": "dedicate_merit",
                "description": "向全球或指定国家/地区节点发起经典、法宝包、本机/自定义文件（filePath/fileName+fileText/fileBase64，支持零拷贝大文件流式句柄）或任意自定义经文的法布施与持续循环回向",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "stop_dharma",
                "description": "停止当前正在进行的全球法布施单轮或循环发送任务并结算功德回执",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "select_country",
                "description": "在 249+ 全球国家与地区节点中选择目标国家代码或 ALL",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "open_zen_room",
                "description": "切换至净心禅室，可选开启共修计时、绕佛或念诵计数",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "get_offering_summary",
                "description": "读取今日法布施累计字节、覆盖国家数、循环轮次、禅室念诵遍数与成就",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            }
        ]
    })
}

fn clean_sutra_name(raw: &str) -> String {
    raw.replace(['《', '》', ' '], "").trim().to_string()
}

fn resolve_sutra_title(raw: &str) -> String {
    let cleaned = clean_sutra_name(raw);
    if cleaned.is_empty() {
        return "心经".to_string();
    }
    for s in all_sutras() {
        if s.title == cleaned || s.title.contains(&cleaned) || cleaned.contains(&s.title) {
            return s.title.clone();
        }
    }
    cleaned
}

fn resolve_package_key(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = clean_sutra_name(trimmed).to_ascii_lowercase();
    all_dharma_packages()
        .iter()
        .find(|p| {
            p.key == trimmed
                || p.display_name == trimmed
                || clean_sutra_name(&p.display_name).to_ascii_lowercase() == cleaned
                || clean_sutra_name(&p.display_name)
                    .to_ascii_lowercase()
                    .contains(&cleaned)
        })
        .map(|p| (p.key.clone(), p.display_name.clone()))
}

fn derive_custom_title(explicit: Option<&str>, sutra_hint: Option<&str>, text: &str) -> String {
    if let Some(t) = explicit.map(clean_sutra_name).filter(|s| !s.is_empty()) {
        return t;
    }
    if let Some(s) = sutra_hint.map(clean_sutra_name).filter(|s| !s.is_empty()) {
        return s;
    }
    let trimmed = text.trim();
    if let (Some(start), Some(end)) = (trimmed.find('《'), trimmed.find('》')) {
        if end > start + '《'.len_utf8() {
            let inner = clean_sutra_name(&trimmed[start + '《'.len_utf8()..end]);
            if !inner.is_empty() {
                return inner;
            }
        }
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(24).collect();
    if head.is_empty() {
        "自定义经文".to_string()
    } else if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn cap_preview_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}

const MAX_FILE_PREVIEW_BYTES: usize = 65_536;
const FILE_STREAM_CHUNK_BYTES: usize = 16 * 1024;
const BINARY_PROBE_BYTES: usize = 4096;

#[derive(Debug, Clone)]
struct BridgeFilePayload {
    file_name: String,
    mime_type: String,
    size_bytes: u64,
    sha256: Option<String>,
    preview_text: Option<String>,
    streaming_handle: bool,
    bytes_read_from_handle: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct HostFileMetaDto {
    #[serde(default)]
    handle_id: i32,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    text_preview: Option<String>,
}

fn stream_host_file_handle(
    handle_id: i32,
    att: &Value,
    top_file_name: Option<&str>,
    top_file_mime: Option<&str>,
) -> Result<BridgeFilePayload, String> {
    let raw_meta = host_file_meta(handle_id)
        .map_err(|code| format!("无法读取宿主文件句柄 #{handle_id} 元数据 (code={code})"))?;
    let meta: HostFileMetaDto = serde_json::from_str(&raw_meta)
        .map_err(|e| format!("宿主文件句柄 #{handle_id} 元数据解析失败: {e}"))?;
    if meta.handle_id != 0 && meta.handle_id != handle_id {
        return Err(format!(
            "宿主文件句柄标识不匹配: expected={handle_id}, got={}",
            meta.handle_id
        ));
    }

    let raw_name = if !meta.file_name.trim().is_empty() {
        meta.file_name.as_str()
    } else {
        json_str(att, &["file_name", "fileName", "name"])
            .or(top_file_name)
            .unwrap_or("未命名文件")
    };
    let file_name = {
        let s = sanitize_bridge_file_name(raw_name);
        if s.is_empty() {
            "未命名文件".to_string()
        } else {
            s
        }
    };
    let explicit_mime = if !meta.mime_type.trim().is_empty() {
        Some(meta.mime_type.as_str())
    } else {
        json_str(att, &["mime_type", "mimeType"]).or(top_file_mime)
    };
    let meta_preview = meta
        .text_preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mime_type = infer_bridge_mime_type(&file_name, explicit_mime, meta_preview.is_some());
    let size_bytes = if meta.size_bytes > 0 {
        meta.size_bytes
    } else {
        json_u64(att, &["size_bytes", "sizeBytes", "size"]).unwrap_or(0)
    };
    let sha256 = meta
        .sha256
        .filter(|s| !s.trim().is_empty())
        .or_else(|| json_str(att, &["sha256"]).map(ToString::to_string));

    let text_like = is_text_like_file(&file_name, &mime_type);
    let mut bytes_read_from_handle: u64 = 0;
    let preview_text = if text_like {
        let mut collected = Vec::new();
        let target = (size_bytes as usize).min(MAX_FILE_PREVIEW_BYTES);
        let mut offset: i64 = 0;
        let mut chunk = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        while collected.len() < target {
            let want = (target - collected.len()).min(FILE_STREAM_CHUNK_BYTES);
            let n = host_file_read(handle_id, offset, &mut chunk[..want])
                .map_err(|code| format!("流式读取宿主文件句柄 #{handle_id} 失败 (code={code})"))?;
            if n == 0 {
                break;
            }
            collected.extend_from_slice(&chunk[..n]);
            offset = offset.saturating_add(n as i64);
            bytes_read_from_handle = bytes_read_from_handle.saturating_add(n as u64);
        }
        if !collected.is_empty() {
            preview_from_bytes(&file_name, &mime_type, &collected)
        } else {
            meta_preview.map(|p| truncate_utf8_bytes(p, MAX_FILE_PREVIEW_BYTES))
        }
    } else {
        if size_bytes > 0 {
            let probe_len = (size_bytes as usize).min(BINARY_PROBE_BYTES);
            let mut probe = vec![0u8; probe_len];
            let n = host_file_read(handle_id, 0, &mut probe)
                .map_err(|code| format!("流式校验宿主文件句柄 #{handle_id} 失败 (code={code})"))?;
            bytes_read_from_handle = bytes_read_from_handle.saturating_add(n as u64);
        }
        None
    };

    Ok(BridgeFilePayload {
        file_name,
        mime_type,
        size_bytes,
        sha256,
        preview_text,
        streaming_handle: true,
        bytes_read_from_handle,
    })
}

fn json_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_u64(obj: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        obj.get(*k).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
    })
}

fn sanitize_bridge_file_name(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed
        .split(['/', '\\'])
        .rfind(|seg| !seg.trim().is_empty())
        .unwrap_or(trimmed)
        .trim();
    base.chars().take(255).collect()
}

fn infer_bridge_mime_type(
    file_name: &str,
    explicit: Option<&str>,
    has_text_fallback: bool,
) -> String {
    if let Some(m) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return m.to_string();
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "text/markdown; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if lower.ends_with(".xml") {
        "application/xml"
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if has_text_fallback {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
    .to_string()
}

fn is_binary_file(file_name: &str, mime_type: &str) -> bool {
    let base_mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !base_mime.is_empty() && base_mime != "image/svg+xml" {
        if base_mime.starts_with("image/")
            || base_mime.starts_with("audio/")
            || base_mime.starts_with("video/")
            || matches!(
                base_mime.as_str(),
                "application/pdf"
                    | "application/zip"
                    | "application/x-zip-compressed"
                    | "application/gzip"
                    | "application/x-tar"
                    | "application/x-7z-compressed"
                    | "application/wasm"
                    | "application/octet-stream"
            )
        {
            return true;
        }
    }
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    lower.contains('.')
        && matches!(
            ext,
            "pdf"
                | "zip"
                | "gz"
                | "tgz"
                | "tar"
                | "7z"
                | "rar"
                | "bz2"
                | "xz"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "ico"
                | "tif"
                | "tiff"
                | "avif"
                | "mp3"
                | "wav"
                | "flac"
                | "ogg"
                | "m4a"
                | "aac"
                | "opus"
                | "mp4"
                | "mov"
                | "avi"
                | "mkv"
                | "webm"
                | "wasm"
                | "exe"
                | "dll"
                | "so"
                | "dylib"
                | "dmg"
                | "pkg"
                | "apk"
                | "ipa"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "epub"
                | "bin"
                | "dat"
        )
}

fn is_text_like_file(file_name: &str, mime_type: &str) -> bool {
    if is_binary_file(file_name, mime_type) {
        return false;
    }
    let base_mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base_mime.starts_with("text/")
        || matches!(
            base_mime.as_str(),
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-yaml"
                | "application/toml"
                | "image/svg+xml"
        )
        || base_mime.ends_with("+json")
        || base_mime.ends_with("+xml")
    {
        return true;
    }
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    lower.contains('.')
        && matches!(
            ext,
            "txt"
                | "md"
                | "markdown"
                | "json"
                | "csv"
                | "tsv"
                | "xml"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "log"
                | "html"
                | "htm"
                | "css"
                | "js"
                | "ts"
                | "rs"
                | "py"
                | "sh"
                | "sql"
                | "srt"
                | "vtt"
                | "lrc"
        )
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn decode_base64_strict(raw: &str) -> Result<Vec<u8>, String> {
    let cleaned: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return Err("无效的 Base64 文件内容编码（长度必须为 4 的倍数）".to_string());
    }
    let decode_val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let total_chunks = cleaned.len() / 4;
    for (idx, chunk) in cleaned.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == total_chunks;
        let v0 = decode_val(chunk[0]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
        let v1 = decode_val(chunk[1]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if (pad2 || pad3) && !is_last {
            return Err("无效的 Base64 填充位置".to_string());
        }
        if pad2 && !pad3 {
            return Err("无效的 Base64 末尾填充格式".to_string());
        }
        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            let v2 =
                decode_val(chunk[2]).ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
            out.push((v1 << 4) | (v2 >> 2));
            if !pad3 {
                let v3 = decode_val(chunk[3])
                    .ok_or_else(|| "无效的 Base64 文件内容编码".to_string())?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

fn preview_from_bytes(file_name: &str, mime_type: &str, bytes: &[u8]) -> Option<String> {
    if !is_text_like_file(file_name, mime_type) || bytes.is_empty() {
        return None;
    }
    let check_len = bytes.len().min(8192);
    if bytes[..check_len].contains(&0) {
        return None;
    }
    let slice_len = bytes.len().min(MAX_FILE_PREVIEW_BYTES);
    let lossy = String::from_utf8_lossy(&bytes[..slice_len]);
    Some(truncate_utf8_bytes(&lossy, MAX_FILE_PREVIEW_BYTES))
}

fn resolve_bridge_file_payload(args: &Value) -> Result<Option<BridgeFilePayload>, String> {
    let top_file_name = json_str(args, &["fileName", "file_name"]);
    let top_file_mime = json_str(
        args,
        &["fileMimeType", "file_mime_type", "mimeType", "mime_type"],
    );

    let att_opt = args
        .get("_fabushi_files")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .filter(|v| v.is_object())
        .or_else(|| {
            args.get("files")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .filter(|v| v.is_object())
        })
        .or_else(|| args.get("file").filter(|v| v.is_object()));

    if let Some(att) = att_opt {
        if let Some(handle_id) = att
            .get("handle_id")
            .or_else(|| att.get("handleId"))
            .and_then(|v| v.as_i64())
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&id| id > 0)
        {
            return stream_host_file_handle(handle_id, att, top_file_name, top_file_mime).map(Some);
        }

        let raw_name = json_str(att, &["file_name", "fileName", "name"])
            .or(top_file_name)
            .unwrap_or("未命名文件");
        let file_name = {
            let s = sanitize_bridge_file_name(raw_name);
            if s.is_empty() {
                "未命名文件".to_string()
            } else {
                s
            }
        };
        let att_preview = att
            .get("text_preview")
            .or_else(|| att.get("textPreview"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let decoded_opt = match json_str(att, &["content_base64", "contentBase64"]) {
            Some(b64) => Some(decode_base64_strict(b64)?),
            None => None,
        };
        let mime_type = infer_bridge_mime_type(
            &file_name,
            json_str(att, &["mime_type", "mimeType"]).or(top_file_mime),
            att_preview.is_some(),
        );
        let size_bytes = json_u64(att, &["size_bytes", "sizeBytes", "size"])
            .or_else(|| decoded_opt.as_ref().map(|b| b.len() as u64))
            .or_else(|| att_preview.map(|p| p.len() as u64))
            .unwrap_or(0);
        let sha256 = json_str(att, &["sha256"]).map(ToString::to_string);
        let preview_text = if is_text_like_file(&file_name, &mime_type) {
            if let Some(p) = att_preview {
                Some(truncate_utf8_bytes(p, MAX_FILE_PREVIEW_BYTES))
            } else if let Some(ref bytes) = decoded_opt {
                preview_from_bytes(&file_name, &mime_type, bytes)
            } else {
                None
            }
        } else {
            None
        };
        return Ok(Some(BridgeFilePayload {
            file_name,
            mime_type,
            size_bytes,
            sha256,
            preview_text,
            streaming_handle: false,
            bytes_read_from_handle: 0,
        }));
    }

    let inline_b64 = json_str(args, &["fileBase64", "file_base64"]);
    let inline_text = args
        .get("fileText")
        .or_else(|| args.get("file_text"))
        .and_then(Value::as_str);
    let inline_size = json_u64(args, &["fileSizeBytes", "file_size_bytes"]);
    let fallback_title = json_str(args, &["customTitle", "custom_title", "title"]);

    if top_file_name.is_some()
        || inline_b64.is_some()
        || inline_text.is_some()
        || inline_size.is_some()
    {
        if let Some(b64) = inline_b64 {
            let decoded = decode_base64_strict(b64)?;
            let raw_name = top_file_name.or(fallback_title).unwrap_or("attachment.bin");
            let file_name = {
                let s = sanitize_bridge_file_name(raw_name);
                if s.is_empty() {
                    "attachment.bin".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_bridge_mime_type(&file_name, top_file_mime, false);
            let size_bytes = decoded.len() as u64;
            let preview_text = preview_from_bytes(&file_name, &mime_type, &decoded);
            return Ok(Some(BridgeFilePayload {
                file_name,
                mime_type,
                size_bytes,
                sha256: None,
                preview_text,
                streaming_handle: false,
                bytes_read_from_handle: 0,
            }));
        }

        let effective_text = inline_text.or_else(|| {
            if top_file_name.is_some() && inline_size.is_none() {
                args.get("customText")
                    .or_else(|| args.get("custom_text"))
                    .or_else(|| args.get("text"))
                    .and_then(Value::as_str)
            } else {
                None
            }
        });

        if let Some(txt) = effective_text {
            let raw_name = top_file_name.or(fallback_title).unwrap_or("custom_file.txt");
            let file_name = {
                let s = sanitize_bridge_file_name(raw_name);
                if s.is_empty() {
                    "custom_file.txt".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_bridge_mime_type(&file_name, top_file_mime, true);
            let size_bytes = txt.len() as u64;
            let preview_text = if is_text_like_file(&file_name, &mime_type) {
                Some(truncate_utf8_bytes(txt, MAX_FILE_PREVIEW_BYTES))
            } else {
                None
            };
            return Ok(Some(BridgeFilePayload {
                file_name,
                mime_type,
                size_bytes,
                sha256: None,
                preview_text,
                streaming_handle: false,
                bytes_read_from_handle: 0,
            }));
        }

        if let Some(sz) = inline_size {
            let raw_name = top_file_name.or(fallback_title).unwrap_or("local_file");
            let file_name = {
                let s = sanitize_bridge_file_name(raw_name);
                if s.is_empty() {
                    "local_file".to_string()
                } else {
                    s
                }
            };
            let mime_type = infer_bridge_mime_type(&file_name, top_file_mime, false);
            return Ok(Some(BridgeFilePayload {
                file_name,
                mime_type,
                size_bytes: sz,
                sha256: None,
                preview_text: None,
                streaming_handle: false,
                bytes_read_from_handle: 0,
            }));
        }

        return Err(
            "已提供 fileName/file_name 但缺少文件内容，请传入 fileText、fileBase64 或 fileSizeBytes，或通过宿主 WebMCP 注入 _fabushi_files。".to_string(),
        );
    }

    if json_str(args, &["filePath", "file_path"]).is_some() {
        return Err(
            "未收到宿主解析后的文件附件（_fabushi_files）；WASM 沙箱无法直接读取本机路径，请通过宿主 WebMCP 传入 file_path 或提供 fileName + fileText/fileBase64。".to_string(),
        );
    }

    Ok(None)
}

fn select_country_codes(state: &mut FabushiClientState, raw_code: &str) -> Result<Vec<String>, String> {
    let codes = resolve_country_targets(raw_code)?;
    if codes.iter().any(|c| c == "ALL") {
        state.dispatch_logic_only(UiCommand::ToggleRegionAll { selected: true });
        Ok(vec!["ALL".to_string()])
    } else {
        state.dispatch_logic_only(UiCommand::ApplyRegionSelection {
            country_codes: codes.clone(),
            field_energy: state.is_field_energy_mode,
            local_loopback: state.is_local_loopback_enabled,
        });
        Ok(codes)
    }
}

pub fn invoke_tool_outcome(
    state: &mut FabushiClientState,
    req: ToolInvocationRequest,
) -> ToolExecutionOutcome {
    let args = req.args;
    let tool = req.tool;

    // UI-only tools always request WebMCP WebView fallback without mutating storage.
    match tool.as_str() {
        "fabushi_start_zen_practice" | "fabushi_switch_tab" | "fabushi_open_sheet" => {
            return ToolExecutionOutcome::RequiresUi {
                reason: format!("工具 '{tool}' 需要前台小程序交互界面，将自动回退至 WebMCP 窗口执行"),
                tool,
            };
        }
        _ => {}
    }

    match tool.as_str() {
        "get_offering_summary" | "fabushi_get_status" => {
            let prev = hydrate_from_host_storage(state);
            let mut summary = build_offering_summary_from_state(state);
            if let Some(obj) = summary.as_object_mut() {
                if let Some(active) = prev.as_ref().and_then(|s| s.active_transfer.as_ref()) {
                    if let Ok(val) = serde_json::to_value(active) {
                        obj.insert("active_transfer".to_string(), val);
                    }
                }
            }
            ToolExecutionOutcome::Ok(summary)
        }
        "fabushi_list_sutras" => {
            let _ = hydrate_from_host_storage(state);
            let sutras: Vec<Value> = all_sutras()
                .iter()
                .map(|s| {
                    json!({
                        "id": s.id,
                        "title": s.title,
                        "category": s.category,
                        "char_count": s.content.chars().count(),
                    })
                })
                .collect();
            let dharma_packages: Vec<Value> = all_dharma_packages()
                .iter()
                .map(|p| {
                    json!({
                        "key": p.key,
                        "display_name": p.display_name,
                        "size_bytes": p.size_bytes,
                        "uploaded": p.uploaded,
                    })
                })
                .collect();
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "sutras": sutras,
                "dharma_packages": dharma_packages,
                "total_sutras": sutras.len(),
                "total_packages": dharma_packages.len(),
                "state_summary": build_offering_summary_from_state(state),
            }))
        }
        "fabushi_read_sutra" => {
            let open_reader = args
                .get("open_reader")
                .or_else(|| args.get("openReader"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if open_reader {
                return ToolExecutionOutcome::RequiresUi {
                    tool,
                    reason: "open_reader=true 需要打开藏经阁阅读界面，将回退至 WebMCP 窗口".to_string(),
                };
            }
            let _ = hydrate_from_host_storage(state);
            let query = args
                .get("sutra")
                .or_else(|| args.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let Some(matched) = find_sutra_fuzzy(query) else {
                let available: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
                return ToolExecutionOutcome::Error(format!(
                    "未找到规范佛经「{query}」，内置 8 部经典：{}",
                    available.join("、")
                ));
            };
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "id": matched.id,
                "title": matched.title,
                "category": matched.category,
                "content": matched.content,
                "char_count": matched.content.chars().count(),
                "state_summary": build_offering_summary_from_state(state),
            }))
        }
        "select_country" => {
            let prev = hydrate_from_host_storage(state);
            let raw = args
                .get("countryCode")
                .or_else(|| args.get("country_code"))
                .or_else(|| args.get("code"))
                .and_then(|v| v.as_str())
                .unwrap_or("ALL");
            let codes = match select_country_codes(state, raw) {
                Ok(c) => c,
                Err(e) => return ToolExecutionOutcome::Error(e),
            };
            let selected = codes.join(",");
            if let Some(fe) = args
                .get("fieldEnergy")
                .or_else(|| args.get("field_energy"))
                .and_then(|v| v.as_bool())
            {
                state.dispatch_logic_only(UiCommand::SetFieldEnergyMode { enabled: fe });
            }
            if let Some(lb) = args
                .get("localLoopback")
                .or_else(|| args.get("local_loopback"))
                .and_then(|v| v.as_bool())
            {
                state.dispatch_logic_only(UiCommand::SetLocalLoopbackEnabled { enabled: lb });
            }
            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
            let prev_transfer = prev.and_then(|s| s.active_transfer);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let _ = persist_to_host_storage(
                state,
                updated_at_ms,
                next_rec_id,
                prev_transfer,
                &tool,
            );
            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "selectedCode": selected,
                "regionSummary": state.region_summary(),
                "countryList": state.country_list,
                "summary": summary,
                "state_summary": summary
            }))
        }
        "dedicate_merit" | "fabushi_send_dharma" => {
            let prev = hydrate_from_host_storage(state);
            let file_payload = match resolve_bridge_file_payload(&args) {
                Ok(f) => f,
                Err(e) => return ToolExecutionOutcome::Error(e),
            };

            state.dispatch_logic_only(UiCommand::SelectTab { tab: AppTab::Home });
            state.dispatch_logic_only(UiCommand::ActivateDharmaMode);
            state.dispatch_logic_only(UiCommand::SetComposerText {
                text: String::new(),
            });
            state.dispatch_logic_only(UiCommand::ClearSelectedContent);

            let pkg_raw = args
                .get("dharmaPackage")
                .or_else(|| args.get("dharma_package"))
                .or_else(|| args.get("package"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let custom_text_raw = args
                .get("customText")
                .or_else(|| args.get("custom_text"))
                .or_else(|| args.get("text"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let custom_title_raw = args
                .get("customTitle")
                .or_else(|| args.get("custom_title"))
                .or_else(|| args.get("title"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let sutra_raw = args
                .get("sutra")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let mut matched_sutra_title: Option<String> = None;
            let mut matched_pkg_key: Option<String> = None;
            let mut persisted_preview: Option<String> = None;

            let (content_label, content_kind, bytes_size): (String, &'static str, u64) =
                if let Some(ref file) = file_payload {
                    state.dispatch_logic_only(UiCommand::AttachCustomFile {
                        name: file.file_name.clone(),
                        size_bytes: file.size_bytes,
                        preview_text: file.preview_text.clone(),
                    });
                    persisted_preview = file
                        .preview_text
                        .as_deref()
                        .map(|p| truncate_utf8_bytes(p, 4096));
                    (file.file_name.clone(), "本机文件", file.size_bytes)
                } else if let Some(pkg_q) = pkg_raw {
                    let resolved_pkg = find_dharma_package_fuzzy(pkg_q)
                        .map(|p| (p.key.clone(), p.display_name.clone()))
                        .or_else(|| resolve_package_key(pkg_q));
                    let Some((key, display_name)) = resolved_pkg else {
                        return ToolExecutionOutcome::Error(format!(
                            "未找到 R2 法宝包「{pkg_q}」"
                        ));
                    };
                    matched_pkg_key = Some(key.clone());
                    state.dispatch_logic_only(UiCommand::SelectDharmaPackage { key });
                    let sz = state
                        .selected_content
                        .as_ref()
                        .map(|c| c.size_bytes)
                        .unwrap_or(0);
                    (display_name, "素材文件", sz)
                } else if let Some(custom_text) = custom_text_raw {
                    let title = derive_custom_title(custom_title_raw, sutra_raw, custom_text);
                    let byte_len = custom_text.len() as u64;
                    let capped = cap_preview_chars(custom_text, 4096);
                    persisted_preview = Some(truncate_utf8_bytes(&capped, 4096));
                    state.dispatch_logic_only(UiCommand::AttachCustomFile {
                        name: title.clone(),
                        size_bytes: byte_len,
                        preview_text: Some(capped),
                    });
                    (title, "佛典经文", byte_len)
                } else {
                    let query = sutra_raw.unwrap_or("心经");
                    let sutra = find_sutra_fuzzy(query)
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| resolve_sutra_title(query));
                    state.dispatch_logic_only(UiCommand::SelectDharmaSutra {
                        title: sutra.clone(),
                    });
                    if state.selected_content.is_none() {
                        return ToolExecutionOutcome::Error(format!(
                            "未找到内置经典「{sutra}」，请改用 customText + customTitle 发送自定义经文或通过 filePath/fileName 发送文件"
                        ));
                    }
                    matched_sutra_title = Some(sutra.clone());
                    let sz = state
                        .selected_content
                        .as_ref()
                        .map(|c| c.size_bytes)
                        .unwrap_or(0);
                    (sutra, "佛典经文", sz)
                };

            let target_codes = if let Some(code) = args
                .get("targetCountry")
                .or_else(|| args.get("target_country"))
                .and_then(|v| v.as_str())
            {
                match select_country_codes(state, code) {
                    Ok(c) => c,
                    Err(e) => return ToolExecutionOutcome::Error(e),
                }
            } else if state.country_list.is_empty() {
                match select_country_codes(state, "ALL") {
                    Ok(c) => c,
                    Err(e) => return ToolExecutionOutcome::Error(e),
                }
            } else {
                state.country_list.clone()
            };
            let target_code = target_codes.join(",");

            if let Some(looping) = args.get("looping").and_then(|v| v.as_bool()) {
                if state.is_looping != looping {
                    state.dispatch_logic_only(UiCommand::ToggleLooping);
                }
            }
            if file_payload.is_none() && custom_text_raw.is_none() {
                if let Some(note) = args.get("note").and_then(|v| v.as_str()) {
                    if !note.trim().is_empty() && state.selected_content.is_none() {
                        state.dispatch_logic_only(UiCommand::SetComposerText {
                            text: note.trim().to_string(),
                        });
                    }
                }
            }
            let max_rounds = args
                .get("max_rounds")
                .or_else(|| args.get("maxRounds"))
                .and_then(Value::as_u64)
                .map(|v| v.min(100_000) as u32)
                .unwrap_or(0);
            let interval_secs = args
                .get("interval_secs")
                .or_else(|| args.get("intervalSecs"))
                .and_then(Value::as_u64)
                .map(|v| v.clamp(5, 86_400) as u32)
                .unwrap_or(if state.is_looping { 60 } else { 0 });

            state.start_headless_dharma_transfer();

            // Credit immediate headless round into durable profile totals and global counters.
            let round_bytes = bytes_size.max(256);
            let round_beams: u64 = if target_codes.iter().any(|c| c == "ALL") {
                249
            } else {
                target_codes.len().max(1) as u64
            };
            if state.is_transferring {
                state.profile.total_transfer_bytes =
                    state.profile.total_transfer_bytes.saturating_add(round_bytes);
                state.profile.total_transfer_count =
                    state.profile.total_transfer_count.saturating_add(round_beams);
                state.global_data_sent_bytes = state.profile.total_transfer_bytes;
                state.global_sent_count = state.profile.total_transfer_count;
            }

            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let active_transfer = Some(PersistedActiveTransfer {
                transfer_id: format!("tx_{updated_at_ms}_{}", state.profile.total_transfer_count),
                active: state.is_transferring,
                content_title: content_label.clone(),
                content_kind: content_kind.to_string(),
                sutra: matched_sutra_title,
                dharma_package: matched_pkg_key,
                file_name: file_payload.as_ref().map(|f| f.file_name.clone()),
                file_mime_type: file_payload.as_ref().map(|f| f.mime_type.clone()),
                file_size_bytes: file_payload.as_ref().map(|f| f.size_bytes),
                file_sha256: file_payload.as_ref().and_then(|f| f.sha256.clone()),
                preview_text: persisted_preview,
                target_countries: target_codes,
                is_looping: state.is_looping,
                max_rounds,
                interval_secs,
                started_at_ms: updated_at_ms,
                credited_initial_round: state.is_transferring,
            });
            let _ = persist_to_host_storage(
                state,
                updated_at_ms,
                next_rec_id,
                active_transfer,
                &tool,
            );

            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "dispatched": state.is_transferring,
                "sutra": content_label,
                "contentKind": content_kind,
                "content_kind": content_kind,
                "fileName": file_payload.as_ref().map(|f| f.file_name.as_str()),
                "file_name": file_payload.as_ref().map(|f| f.file_name.as_str()),
                "fileMimeType": file_payload.as_ref().map(|f| f.mime_type.as_str()),
                "file_mime_type": file_payload.as_ref().map(|f| f.mime_type.as_str()),
                "fileSizeBytes": file_payload.as_ref().map(|f| f.size_bytes),
                "file_size_bytes": file_payload.as_ref().map(|f| f.size_bytes),
                "fileSha256": file_payload.as_ref().and_then(|f| f.sha256.as_deref()),
                "file_sha256": file_payload.as_ref().and_then(|f| f.sha256.as_deref()),
                "streamingHandle": file_payload.as_ref().is_some_and(|f| f.streaming_handle),
                "bytesReadFromHandle": file_payload.as_ref().map(|f| f.bytes_read_from_handle).unwrap_or(0),
                "bytesSize": bytes_size,
                "bytes_size": bytes_size,
                "targetCountry": target_code,
                "target_country": target_code,
                "looping": state.is_looping,
                "maxRounds": max_rounds,
                "intervalSecs": interval_secs,
                "globalSentCount": state.global_sent_count,
                "statusText": summary["statusText"],
                "summary": summary,
                "state_summary": summary
            }))
        }
        "stop_dharma" | "fabushi_stop_dharma" => {
            let prev = hydrate_from_host_storage(state);
            let was_transferring = state.is_transferring
                || prev
                    .as_ref()
                    .and_then(|s| s.active_transfer.as_ref())
                    .is_some_and(|t| t.active);
            let completed_rounds = state.loop_count;
            state.dispatch_logic_only(UiCommand::StopTransfer);

            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let cleared_transfer = Some(match prev.and_then(|s| s.active_transfer) {
                Some(mut existing) => {
                    existing.active = false;
                    existing.preview_text = None;
                    existing.credited_initial_round = false;
                    existing.transfer_id = format!("stop_{updated_at_ms}");
                    existing
                }
                None => PersistedActiveTransfer {
                    transfer_id: format!("stop_{updated_at_ms}"),
                    active: false,
                    content_title: String::new(),
                    content_kind: String::new(),
                    sutra: None,
                    dharma_package: None,
                    file_name: None,
                    file_mime_type: None,
                    file_size_bytes: None,
                    file_sha256: None,
                    preview_text: None,
                    target_countries: state.country_list.clone(),
                    is_looping: false,
                    max_rounds: 0,
                    interval_secs: 0,
                    started_at_ms: updated_at_ms,
                    credited_initial_round: false,
                },
            });
            let _ = persist_to_host_storage(
                state,
                updated_at_ms,
                next_rec_id,
                cleared_transfer,
                &tool,
            );

            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "stopped": was_transferring,
                "completedRounds": completed_rounds,
                "completed_rounds": completed_rounds,
                "statusText": summary["statusText"],
                "summary": summary,
                "state_summary": summary
            }))
        }
        "open_zen_room" => {
            let chant_inc = args
                .get("chantIncrement")
                .or_else(|| args.get("chant_increment"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let start_session = args
                .get("startSession")
                .or_else(|| args.get("start_session"))
                .and_then(Value::as_bool);
            let headless = args
                .get("headless")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let run_headless = chant_inc > 0 || start_session == Some(false) || headless;
            if !run_headless {
                return ToolExecutionOutcome::RequiresUi {
                    tool,
                    reason: "open_zen_room 需要打开净心禅室实时交互界面，将自动回退至 WebMCP 窗口".to_string(),
                };
            }

            let prev = hydrate_from_host_storage(state);
            state.dispatch_logic_only(UiCommand::SelectTab {
                tab: AppTab::ZenRoom,
            });
            if let Some(sutra_raw) = args.get("sutra").and_then(|v| v.as_str()) {
                let sutra = find_sutra_fuzzy(sutra_raw)
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| resolve_sutra_title(sutra_raw));
                if state.locked_practice.is_none() {
                    state.dispatch_logic_only(UiCommand::SelectAndLockPractice {
                        title: sutra.clone(),
                    });
                } else {
                    state.dispatch_logic_only(UiCommand::OpenSutraReader {
                        open: true,
                        title: Some(sutra),
                    });
                }
            }
            if start_session == Some(true) && !state.is_in_session {
                if state.locked_practice.is_none() {
                    state.dispatch_logic_only(UiCommand::SelectAndLockPractice {
                        title: "心经".to_string(),
                    });
                }
                state.dispatch_logic_only(UiCommand::StartPracticeSession);
            }
            if let Some(circ) = args.get("circumambulate").and_then(|v| v.as_bool()) {
                if state.is_circumambulating != circ {
                    state.dispatch_logic_only(UiCommand::ToggleCircumambulation);
                }
            }
            let steps = chant_inc.min(1080);
            if steps > 0 {
                if !state.is_in_session {
                    if state.locked_practice.is_none() {
                        state.dispatch_logic_only(UiCommand::SelectAndLockPractice {
                            title: "心经".to_string(),
                        });
                    }
                    state.dispatch_logic_only(UiCommand::StartPracticeSession);
                }
                for _ in 0..steps {
                    state.dispatch_logic_only(UiCommand::IncrementChant);
                }
            }

            let mutated = steps > 0
                || args.get("sutra").is_some()
                || start_session == Some(true)
                || args.get("circumambulate").is_some();
            if mutated {
                let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
                let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
                let prev_transfer = prev.and_then(|s| s.active_transfer);
                let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
                let _ = persist_to_host_storage(
                    state,
                    updated_at_ms,
                    next_rec_id,
                    prev_transfer,
                    &tool,
                );
            }

            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "activeTab": "zen_room",
                "isInSession": state.is_in_session,
                "chantCount": state.chant_count,
                "lockedPractice": state.locked_practice.as_ref().map(|p| p.title.clone()),
                "summary": summary,
                "state_summary": summary
            }))
        }
        "fabushi_record_practice" => {
            let prev = hydrate_from_host_storage(state);
            let sutra = args
                .get("sutra")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    find_sutra_fuzzy(s)
                        .map(|matched| matched.title.clone())
                        .unwrap_or_else(|| resolve_sutra_title(s))
                })
                .or_else(|| state.locked_practice.as_ref().map(|p| p.title.clone()))
                .unwrap_or_else(|| "心经".to_string());
            let chant_count = args
                .get("chant_count")
                .or_else(|| args.get("chantCount"))
                .and_then(|v| v.as_u64())
                .unwrap_or(108)
                .clamp(1, 100_000) as u32;
            let duration_minutes = args
                .get("duration_minutes")
                .or_else(|| args.get("durationMinutes"))
                .and_then(|v| v.as_u64())
                .unwrap_or(15)
                .min(1440) as u32;
            let note = args
                .get("note")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("AI 法布施共修记录")
                .to_string();

            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let (derived_date, derived_time) = if updated_at_ms >= 1_000_000_000_000 {
                format_utc_date_time(updated_at_ms, state.tz_offset_minutes)
            } else {
                ("1970-01-01".to_string(), "08:00".to_string())
            };
            let record_date = args
                .get("record_date")
                .or_else(|| args.get("recordDate"))
                .or_else(|| args.get("date"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or(derived_date);
            let local_time = args
                .get("local_time")
                .or_else(|| args.get("localTime"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or(derived_time);

            let prev_rec_id = prev
                .as_ref()
                .map(|s| s.next_record_id.max(1))
                .unwrap_or_else(|| (state.practice_records.len() as i64) + 1);
            let new_rec = PracticeRecordDto {
                id: prev_rec_id,
                sutra_name: sutra.clone(),
                sutra_source: "manual".to_string(),
                duration_minutes,
                chant_count,
                record_date: record_date.clone(),
                local_time: local_time.clone(),
                is_manual: true,
                notes: Some(note.clone()),
                start_time: None,
                end_time: None,
                created_at: format!("{record_date}T{local_time}:00Z"),
            };
            state.practice_records.insert(0, new_rec.clone());
            state.practice_stats = compute_practice_stats(&state.practice_records, &record_date);
            state.profile.total_practice_sessions =
                state.profile.total_practice_sessions.saturating_add(1);
            state.profile.total_practice_minutes = state
                .profile
                .total_practice_minutes
                .saturating_add(u64::from(duration_minutes));
            state.profile.total_practice_chants = state
                .profile
                .total_practice_chants
                .saturating_add(u64::from(chant_count));
            state.profile.consecutive_days = state.practice_stats.consecutive_days;

            state.dispatch_logic_only(UiCommand::AddPracticeRecord {
                sutra_name: sutra,
                chant_count,
                duration_minutes,
                record_date,
                local_time,
                notes: Some(note),
            });

            let prev_transfer = prev.and_then(|s| s.active_transfer);
            let _ = persist_to_host_storage(
                state,
                updated_at_ms,
                prev_rec_id.saturating_add(1),
                prev_transfer,
                &tool,
            );

            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "recorded": true,
                "record": new_rec,
                "practice_stats": state.practice_stats,
                "summary": summary,
                "state_summary": summary
            }))
        }
        other => ToolExecutionOutcome::Error(format!("unknown tool '{other}'")),
    }
}

pub fn invoke_tool(
    state: &mut FabushiClientState,
    req: ToolInvocationRequest,
) -> Result<Value, String> {
    match invoke_tool_outcome(state, req) {
        ToolExecutionOutcome::Ok(v) => Ok(v),
        ToolExecutionOutcome::RequiresUi { reason, .. } => Err(reason),
        ToolExecutionOutcome::Error(e) => Err(e),
    }
}

pub fn read_flagship_resource(
    state: &mut FabushiClientState,
    uri: &str,
) -> Result<Value, String> {
    let clean = uri.trim();
    match clean {
        "miniapp://fabushi/sutras" => {
            let sutras: Vec<Value> = all_sutras()
                .iter()
                .map(|s| {
                    json!({
                        "id": s.id,
                        "title": s.title,
                        "category": s.category,
                        "content": s.content,
                        "char_count": s.content.chars().count(),
                    })
                })
                .collect();
            Ok(json!({
                "uri": clean,
                "mime_type": "application/json",
                "total": sutras.len(),
                "sutras": sutras,
            }))
        }
        "miniapp://fabushi/packages" => {
            let packages: Vec<Value> = all_dharma_packages()
                .iter()
                .map(|p| {
                    json!({
                        "key": p.key,
                        "display_name": p.display_name,
                        "size_bytes": p.size_bytes,
                        "uploaded": p.uploaded,
                    })
                })
                .collect();
            Ok(json!({
                "uri": clean,
                "mime_type": "application/json",
                "total": packages.len(),
                "dharma_packages": packages,
            }))
        }
        "miniapp://fabushi/state" => {
            let prev = hydrate_from_host_storage(state);
            let mut summary = build_offering_summary_from_state(state);
            if let Some(obj) = summary.as_object_mut() {
                if let Some(active) = prev.as_ref().and_then(|s| s.active_transfer.as_ref()) {
                    if let Ok(val) = serde_json::to_value(active) {
                        obj.insert("active_transfer".to_string(), val);
                    }
                }
            }
            Ok(json!({
                "uri": clean,
                "mime_type": "application/json",
                "state": summary,
            }))
        }
        other => Err(format!("unknown resource URI '{other}'")),
    }
}

pub fn dispatch_app_invoke(state: &mut FabushiClientState, raw_json: &str) -> (bool, Value) {
    let val: Value = match serde_json::from_str(raw_json) {
        Ok(v) => v,
        Err(e) => {
            return (
                false,
                json!({
                    "ok": false,
                    "appId": APP_ID,
                    "error": format!("invalid invoke JSON: {e}")
                }),
            );
        }
    };
    if let Some(now_ms) = val
        .get("now_ms")
        .or_else(|| val.get("nowMs"))
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
        .filter(|ts| ts.is_finite() && *ts > 0.0)
    {
        state.now_ms = now_ms;
    }
    let op = val
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    match op.as_str() {
        "ai_tool" | "tool" => {
            let tool = val
                .get("tool")
                .or_else(|| val.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = val
                .get("args")
                .or_else(|| val.get("params"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            match invoke_tool_outcome(state, ToolInvocationRequest { tool, args }) {
                ToolExecutionOutcome::Ok(result) => (
                    true,
                    json!({ "ok": true, "appId": APP_ID, "result": result }),
                ),
                ToolExecutionOutcome::RequiresUi { tool, reason } => (
                    false,
                    json!({
                        "ok": false,
                        "appId": APP_ID,
                        "requiresUi": true,
                        "code": "REQUIRES_UI",
                        "tool": tool,
                        "error": reason
                    }),
                ),
                ToolExecutionOutcome::Error(err) => (
                    false,
                    json!({ "ok": false, "appId": APP_ID, "error": err }),
                ),
            }
        }
        "read_resource" | "resource" => {
            let uri = val
                .get("uri")
                .or_else(|| val.get("resource"))
                .or_else(|| val.get("resource_uri"))
                .or_else(|| val.get("args").and_then(|a| a.get("uri")))
                .and_then(Value::as_str)
                .unwrap_or("");
            match read_flagship_resource(state, uri) {
                Ok(result) => (
                    false,
                    json!({ "ok": true, "appId": APP_ID, "result": result }),
                ),
                Err(err) => (
                    false,
                    json!({ "ok": false, "appId": APP_ID, "error": err }),
                ),
            }
        }
        "list_tools" => (
            false,
            json!({
                "ok": true,
                "appId": APP_ID,
                "result": list_flagship_tools_json()
            }),
        ),
        "slash_command" | "slash" => {
            let command = val
                .get("command")
                .or_else(|| val.get("tool"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = val
                .get("args")
                .and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("args").and_then(Value::as_str))
                        .or_else(|| v.get("raw").and_then(Value::as_str))
                })
                .unwrap_or("")
                .to_string();
            match handle_slash_command(state, SlashCommandRequest { command, args }) {
                Ok(result) => (
                    true,
                    json!({ "ok": true, "appId": APP_ID, "result": result }),
                ),
                Err(err) => (
                    false,
                    json!({ "ok": false, "appId": APP_ID, "error": err }),
                ),
            }
        }
        "render_ui" | "ui_schema" => {
            let _ = hydrate_from_host_storage(state);
            let surface = val
                .get("surface")
                .or_else(|| val.get("args").and_then(|a| a.get("surface")))
                .and_then(Value::as_str)
                .unwrap_or("full");
            let schema = export_ui_schema(&state.snapshot(), surface);
            (
                false,
                json!({ "ok": true, "appId": APP_ID, "result": schema }),
            )
        }
        other => (
            false,
            json!({
                "ok": false,
                "appId": APP_ID,
                "error": format!("unsupported invoke op '{other}'")
            }),
        ),
    }
}

pub fn handle_slash_command(
    state: &mut FabushiClientState,
    req: SlashCommandRequest,
) -> Result<Value, String> {
    let cmd = req.command.trim().trim_start_matches('/').to_ascii_lowercase();
    let parts: Vec<&str> = req.args.split_whitespace().collect();
    match cmd.as_str() {
        "dharma" => {
            let sutra = parts.first().copied().unwrap_or("心经");
            let target = parts.get(1).copied().unwrap_or("ALL");
            let result = invoke_tool(
                state,
                ToolInvocationRequest {
                    tool: "dedicate_merit".to_string(),
                    args: json!({ "sutra": sutra, "targetCountry": target }),
                },
            )?;
            let card = export_ui_schema(&state.snapshot(), "message_card");
            Ok(json!({
                "command": "/dharma",
                "result": result,
                "messageCard": card
            }))
        }
        "zen" => {
            let sub = parts.first().copied().unwrap_or("start").to_ascii_lowercase();
            let args = match sub.as_str() {
                "count" | "+1" => {
                    let n = parts
                        .get(1)
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(1);
                    json!({ "startSession": true, "chantIncrement": n, "headless": true })
                }
                "summary" | "stats" => json!({ "startSession": false, "headless": true }),
                _ => json!({ "startSession": true, "headless": true }),
            };
            let result = invoke_tool(
                state,
                ToolInvocationRequest {
                    tool: "open_zen_room".to_string(),
                    args,
                },
            )?;
            let inspector = export_ui_schema(&state.snapshot(), "context_inspector");
            Ok(json!({
                "command": "/zen",
                "result": result,
                "contextInspector": inspector
            }))
        }
        other => Err(format!("unsupported slash command '/{other}'")),
    }
}

pub fn export_ui_schema(vm: &ViewModelSnapshot, surface: &str) -> Value {
    let theme = json!({
        "bg_color": "#0B0E14",
        "secondary_bg_color": "#1B263B",
        "text_color": "#E8EAF6",
        "hint_color": "#9FA8DA",
        "button_color": "#D4AF37",
        "button_text_color": "#0B0E14"
    });
    let active_sutra = if !vm.current_sending_scripture.is_empty() {
        vm.current_sending_scripture.clone()
    } else if let Some(ref lp) = vm.locked_practice {
        lp.title.clone()
    } else {
        "心经".to_string()
    };

    match surface {
        "message_card" => json!({
            "title": "🪷 全球法布施功德回向卡",
            "subtitle": "愿以此功德，普及于一切，我等与众生，皆共成佛道",
            "theme": theme,
            "widgets": [
                {
                    "id": "card_badge",
                    "kind": "Badge",
                    "label": "实时回向",
                    "value": if vm.is_transferring { "正在普渡传经" } else { "回向已记录" },
                    "variant": "gold"
                },
                {
                    "id": "metric_sutra",
                    "kind": "MetricCard",
                    "label": "法布施经典",
                    "value": format!("《{active_sutra}》"),
                    "subtitle": format!("目标地区：{}", vm.region_summary)
                },
                {
                    "id": "metric_coverage",
                    "kind": "MetricCard",
                    "label": "全球节点进度",
                    "value": format!("{} 国 · {}", vm.global_sent_count, vm.global_data_sent_formatted),
                    "subtitle": format!("今日禅室念诵 {} 遍", vm.practice_stats.today_count)
                }
            ],
            "main_button": {
                "text": "打开全球法布施 / 禅房",
                "color": "#D4AF37",
                "text_color": "#0B0E14",
                "is_visible": true,
                "is_active": true,
                "action_id": "open_app",
                "sends_data": false
            }
        }),
        "context_inspector" => json!({
            "title": "今日法布施与共修统计",
            "subtitle": "Context Inspector · Local-First 实时功德看板",
            "theme": theme,
            "widgets": [
                {
                    "id": "today_chants",
                    "kind": "MetricCard",
                    "label": "今日诵持",
                    "value": format!("{} 遍", vm.practice_stats.today_count + u64::from(vm.chant_count)),
                    "subtitle": format!("累计 {} 遍", vm.practice_stats.total_count + u64::from(vm.chant_count))
                },
                {
                    "id": "global_sent",
                    "kind": "MetricCard",
                    "label": "全球法布施",
                    "value": format!("{} 国 · {}", vm.global_sent_count, vm.global_data_sent_formatted),
                    "subtitle": format!("目标地区：{}", vm.region_summary)
                },
                {
                    "id": "streak_days",
                    "kind": "MetricCard",
                    "label": "连续精进",
                    "value": format!("{} 天", vm.practice_stats.consecutive_days),
                    "subtitle": format!("主修功课：{}", vm.locked_practice.as_ref().map(|p| p.title.as_str()).unwrap_or("未锁定"))
                }
            ],
            "main_button": {
                "text": "发起《心经》法布施",
                "color": "#D4AF37",
                "text_color": "#0B0E14",
                "is_visible": true,
                "is_active": true,
                "action_id": "dedicate_merit",
                "sends_data": false
            }
        }),
        _ => json!({
            "title": vm.strings.app_title,
            "subtitle": "com.fabushi.global-dharma · 离线优先",
            "theme": theme,
            "widgets": [
                {
                    "id": "summary",
                    "kind": "Text",
                    "label": "当前状态",
                    "value": build_offering_summary(vm)["statusText"],
                    "variant": "callout"
                },
                {
                    "id": "sutra",
                    "kind": "Select",
                    "label": "法宝经典",
                    "value": active_sutra,
                    "options": ["心经", "金刚经", "法华经", "华严经", "楞严经", "圆觉经", "维摩诘经", "地藏经"]
                },
                {
                    "id": "chant_count",
                    "kind": "Counter",
                    "label": "禅室诵持遍数",
                    "count": i64::from(vm.chant_count.max(1)),
                    "min": 1,
                    "max": 10000
                }
            ],
            "main_button": {
                "text": "发起全球法布施",
                "color": "#D4AF37",
                "text_color": "#0B0E14",
                "is_visible": true,
                "is_active": true,
                "action_id": "dedicate_merit",
                "sends_data": false
            }
        }),
    }
}

pub fn export_storage_state(state: &FabushiClientState) -> OfflineStorageSnapshot {
    let unlocked = state.achievement_system.unlocked_list();
    let updated_at_ms = if state.now_ms.is_finite() && state.now_ms > 0.0 {
        state.now_ms as i64
    } else {
        0
    };
    let next_record_id = state
        .practice_records
        .iter()
        .map(|r| r.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    OfflineStorageSnapshot {
        schema_version: 1,
        profile: state.profile.clone(),
        locked_practice: state.locked_practice.clone(),
        practice_records: state.practice_records.clone(),
        practice_stats: state.practice_stats.clone(),
        country_list: state.country_list.clone(),
        is_looping: state.is_looping,
        is_field_energy_mode: state.is_field_energy_mode,
        is_local_loopback_enabled: state.is_local_loopback_enabled,
        unlocked_achievement_ids: unlocked,
        next_record_id,
        updated_at_ms,
        chant_count: state.chant_count,
        is_in_session: state.is_in_session,
        active_transfer: None,
    }
}

pub fn hydrate_storage_state_logic_only(
    state: &mut FabushiClientState,
    snap: OfflineStorageSnapshot,
) -> Vec<HttpActionEffect> {
    state.clear_transfer_session_counters();
    state.country_list = if snap.country_list.is_empty() {
        vec!["ALL".to_string()]
    } else {
        snap.country_list
    };
    state.is_global_send_enabled = !state.country_list.is_empty();
    state.is_looping = snap.is_looping;
    state.is_field_energy_mode = snap.is_field_energy_mode;
    state.is_local_loopback_enabled = snap.is_local_loopback_enabled;
    state.chant_count = snap.chant_count;
    state.is_in_session = snap.is_in_session;

    let total_bytes = snap.profile.total_transfer_bytes;
    let total_count = snap.profile.total_transfer_count;
    let active_transfer = snap.active_transfer;

    let effects = state.apply_http_effect_logic_only(HttpResponsePayload::Bootstrap {
        profile: snap.profile,
        locked_practice: snap.locked_practice,
        leaderboard: Vec::new(),
        practice_leaderboard: Vec::new(),
        practice_records: snap.practice_records,
        practice_stats: snap.practice_stats,
        unlocked_achievement_ids: snap.unlocked_achievement_ids,
        online_global_sending_count: 1,
        online_zen_room_count: 1,
    });

    if state.global_data_sent_bytes == 0 && total_bytes > 0 {
        state.global_data_sent_bytes = total_bytes;
    }
    if state.global_sent_count == 0 && total_count > 0 {
        state.global_sent_count = total_count;
    }

    if let Some(active) = active_transfer {
        if active.active {
            state.is_transferring = true;
            state.current_sending_scripture = active.content_title;
            state.current_sending_country =
                if active.target_countries.is_empty()
                    || active.target_countries.iter().any(|c| c == "ALL")
                {
                    "全球".to_string()
                } else {
                    active
                        .target_countries
                        .first()
                        .and_then(|c| country_name_zh_fast(c).map(ToString::to_string))
                        .unwrap_or_else(|| active.target_countries.join(","))
                };
            state.is_looping = active.is_looping;
            state.loop_count = if active.is_looping { 1 } else { 0 };
        }
    }

    effects
}

pub fn hydrate_storage_state(
    state: &mut FabushiClientState,
    snap: OfflineStorageSnapshot,
) -> fabushi_miniapp::state::DispatchResult {
    let effects = hydrate_storage_state_logic_only(state, snap);
    state.render_result(effects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedicate_merit_supports_custom_sutra_loop_and_stop_dharma() {
        let mut st = FabushiClientState::new(10_000.0);
        let res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "customTitle": "《僧伽吒经》",
                    "customText": "如是我闻。一时婆伽婆住王舍城灵鹫山中，共大比丘众六万二千人俱。",
                    "targetCountry": "CN",
                    "looping": true
                }),
            },
        )
        .expect("custom sutra loop invoke");
        assert_eq!(res["dispatched"], true);
        assert_eq!(res["sutra"], "僧伽吒经");
        assert_eq!(res["looping"], true);
        assert!(st.is_transferring);
        assert_eq!(st.current_sending_scripture, "僧伽吒经");

        let stopped = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "stop_dharma".to_string(),
                args: json!({}),
            },
        )
        .expect("stop_dharma");
        assert_eq!(stopped["stopped"], true);
        assert!(!st.is_transferring);

        let listed = list_flagship_tools_json();
        assert_eq!(listed["tools"].as_array().unwrap().len(), 5);
        let ui = export_ui_schema(&st.snapshot(), "main");
        assert!(!ui.to_string().contains("药师经"));
        assert!(ui.to_string().contains("维摩诘经"));
    }

    #[test]
    fn dedicate_merit_supports_fabushi_files_and_inline_files() {
        let mut st = FabushiClientState::new(20_000.0);

        // 1. Host-injected `_fabushi_files` binary metadata-only PDF (preview_text must be None -> 本机文件)
        let pdf_sha = "1111111111111111111111111111111111111111111111111111111111111111";
        let pdf_res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "_fabushi_files": [{
                        "file_name": "法华经注疏.pdf",
                        "mime_type": "application/pdf",
                        "size_bytes": 10_485_760u64,
                        "sha256": pdf_sha,
                        "encoding": "metadata_only",
                        "content_base64": null,
                        "text_preview": null,
                        "inline_content_available": false
                    }],
                    "targetCountry": "JP",
                    "looping": true
                }),
            },
        )
        .expect("binary _fabushi_files invoke");
        assert_eq!(pdf_res["dispatched"], true);
        assert_eq!(pdf_res["sutra"], "法华经注疏.pdf");
        assert_eq!(pdf_res["contentKind"], "本机文件");
        assert_eq!(pdf_res["fileName"], "法华经注疏.pdf");
        assert_eq!(pdf_res["fileMimeType"], "application/pdf");
        assert_eq!(pdf_res["fileSizeBytes"], 10_485_760u64);
        assert_eq!(pdf_res["fileSha256"], pdf_sha);
        assert_eq!(pdf_res["bytesSize"], 10_485_760u64);
        assert_eq!(pdf_res["looping"], true);
        assert!(st.is_transferring);
        assert_eq!(st.current_sending_scripture, "法华经注疏.pdf");
        assert_eq!(
            st.selected_content.as_ref().map(|c| c.kind.as_str()),
            Some("本机文件")
        );

        // 2. Inline `fileName` + `fileText` UTF-8 text file
        let txt = "观自在菩萨，行深般若波罗蜜多时。";
        let txt_res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "fabushi_send_dharma".to_string(),
                args: json!({
                    "fileName": "心经摘录.txt",
                    "fileText": txt,
                    "target_country": "CN",
                    "looping": false
                }),
            },
        )
        .expect("inline fileName + fileText invoke");
        assert_eq!(txt_res["dispatched"], true);
        assert_eq!(txt_res["file_name"], "心经摘录.txt");
        assert_eq!(txt_res["content_kind"], "本机文件");
        assert_eq!(txt_res["file_size_bytes"], txt.len() as u64);
        assert_eq!(txt_res["looping"], false);
        assert!(st
            .selected_content
            .as_ref()
            .unwrap()
            .preview_text
            .contains("观自在菩萨"));

        // 3. Inline `fileName` + `fileBase64` binary `.zip` -> preview suppressed (本机文件)
        let b64_res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "fileName": "dharma_pack.zip",
                    "fileBase64": "SGVsbG8gRGhhcm1hIQ==",
                    "targetCountry": "ALL"
                }),
            },
        )
        .expect("inline fileBase64 zip invoke");
        assert_eq!(b64_res["dispatched"], true);
        assert_eq!(b64_res["fileSizeBytes"], 13);
        assert_eq!(b64_res["fileMimeType"], "application/zip");
        assert_eq!(
            st.selected_content.as_ref().map(|c| c.kind.as_str()),
            Some("本机文件")
        );

        // 4. Inline `fileName` + `fileSizeBytes` metadata-only
        let sz_res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "fileName": "audio_chant.mp3",
                    "fileSizeBytes": 4_194_304u64
                }),
            },
        )
        .expect("inline fileSizeBytes invoke");
        assert_eq!(sz_res["dispatched"], true);
        assert_eq!(sz_res["fileSizeBytes"], 4_194_304u64);
        assert_eq!(sz_res["fileMimeType"], "audio/mpeg");

        // 5. Invalid base64 & unresolved bare `filePath` return honest errors
        let bad_b64 = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "fileName": "bad.bin",
                    "fileBase64": "@@invalid@@"
                }),
            },
        );
        assert!(bad_b64.is_err());

        let raw_path = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({ "filePath": "/etc/hosts" }),
            },
        );
        assert!(raw_path.is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn headless_streaming_file_handle_over_4mib_and_sqlite_roundtrip() {
        use crate::fabushi_host_ffi::{MockFileEntry, MockHostGuard};

        let host = MockHostGuard::new();
        host.put_sync(
            LOCAL_STATE_KEY,
            r#"{"schema_version":1,"country_list":["US"],"updated_at_ms":1}"#,
        );

        // 1. Register a 5 MiB UTF-8 text file via host handle (exceeds 4 MiB base64 cap!).
        let header = "如是我闻。一时佛在舍卫国祇树给孤独园。\n";
        let mut big_text = Vec::with_capacity(5 * 1024 * 1024);
        big_text.extend_from_slice(header.as_bytes());
        big_text.resize(5 * 1024 * 1024, b'A');
        let text_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        host.register_file(
            1,
            MockFileEntry {
                file_name: "大藏经节选.txt".to_string(),
                mime_type: "text/plain; charset=utf-8".to_string(),
                size_bytes: big_text.len() as u64,
                sha256: text_sha.to_string(),
                text_preview: None,
                bytes: big_text,
            },
        );

        let mut st1 = FabushiClientState::new(1_796_550_000_000.0);
        let (_, inv1) = dispatch_app_invoke(
            &mut st1,
            &json!({
                "op": "ai_tool",
                "tool": "dedicate_merit",
                "args": {
                    "_fabushi_files": [{
                        "handle_id": 1,
                        "file_name": "大藏经节选.txt",
                        "mime_type": "text/plain; charset=utf-8",
                        "size_bytes": 5 * 1024 * 1024,
                        "sha256": text_sha,
                        "encoding": "host_handle",
                        "streaming_handle_available": true
                    }],
                    "targetCountry": "JP",
                    "looping": true,
                    "maxRounds": 12
                }
            })
            .to_string(),
        );
        assert_eq!(inv1["ok"], true);
        assert_eq!(inv1["result"]["dispatched"], true);
        assert_eq!(inv1["result"]["streamingHandle"], true);
        assert_eq!(inv1["result"]["fileSizeBytes"], 5 * 1024 * 1024);
        assert_eq!(inv1["result"]["bytesReadFromHandle"], 65_536);
        assert_eq!(host.bytes_read_total(), 65_536);
        assert!(st1
            .selected_content
            .as_ref()
            .unwrap()
            .preview_text
            .starts_with("如是我闻"));

        // Verify local SQLite received state, and oversized (>4096B) state evicted sync!
        let persisted_local = host
            .get_local(LOCAL_STATE_KEY)
            .expect("local state persisted");
        assert!(persisted_local.len() > SYNC_STORAGE_MAX_VALUE_BYTES);
        let persisted_json: Value = serde_json::from_str(&persisted_local).expect("valid json");
        assert_eq!(
            persisted_json["active_transfer"]["credited_initial_round"],
            true,
            "headless dedicate_merit must mark credited_initial_round=true to prevent WebView double-counting"
        );
        assert!(
            host.get_sync(LOCAL_STATE_KEY).is_none(),
            "oversized state must delete stale sync copy"
        );
        assert!(host
            .events()
            .iter()
            .any(|(kind, _)| kind == "state_invalidated"));

        // 2. Fresh instance (now_ms=0.0) receives now_ms via Contract #6 envelope and hydrates persisted active_transfer & totals.
        let mut st2 = FabushiClientState::new(0.0);
        let (_, summary_res) = dispatch_app_invoke(
            &mut st2,
            &json!({
                "op": "ai_tool",
                "tool": "get_offering_summary",
                "args": {},
                "now_ms": 1_796_550_001_000i64
            })
            .to_string(),
        );
        assert_eq!(st2.now_ms, 1_796_550_001_000.0);
        assert_eq!(summary_res["ok"], true);
        assert_eq!(summary_res["result"]["isTransferring"], true);
        assert_eq!(
            summary_res["result"]["active_transfer"]["credited_initial_round"],
            true
        );
        assert_eq!(summary_res["result"]["isLooping"], true);
        assert_eq!(summary_res["result"]["currentSendingScripture"], "大藏经节选.txt");
        assert_eq!(
            summary_res["result"]["total_transfer_bytes"],
            5 * 1024 * 1024
        );
        assert_eq!(summary_res["result"]["countryList"][0], "JP");

        // 3. Another fresh instance stops the active transfer and clears active_transfer.active.
        host.clear_events();
        let mut st3 = FabushiClientState::new(1_796_550_002_000.0);
        let (_, stop_res) = dispatch_app_invoke(
            &mut st3,
            &json!({ "op": "ai_tool", "tool": "stop_dharma", "args": {} }).to_string(),
        );
        assert_eq!(stop_res["ok"], true);
        assert_eq!(stop_res["result"]["stopped"], true);
        assert!(host
            .events()
            .iter()
            .any(|(kind, _)| kind == "state_invalidated"));

        let mut st4 = FabushiClientState::new(1_796_550_003_000.0);
        let (_, after_stop) = dispatch_app_invoke(
            &mut st4,
            &json!({ "op": "ai_tool", "tool": "fabushi_get_status", "args": {} }).to_string(),
        );
        assert_eq!(after_stop["result"]["isTransferring"], false);
        assert_eq!(after_stop["result"]["total_transfer_bytes"], 5 * 1024 * 1024);

        // 4. Register a 6 MiB binary PDF handle and confirm probe read + zero preview.
        let mut big_pdf = vec![0u8; 6 * 1024 * 1024];
        big_pdf[..5].copy_from_slice(b"%PDF-");
        host.register_file(
            2,
            MockFileEntry {
                file_name: "金刚经古本.pdf".to_string(),
                mime_type: "application/pdf".to_string(),
                size_bytes: big_pdf.len() as u64,
                sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                text_preview: None,
                bytes: big_pdf,
            },
        );
        let mut st5 = FabushiClientState::new(1_796_550_004_000.0);
        let (_, pdf_inv) = dispatch_app_invoke(
            &mut st5,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_send_dharma",
                "args": {
                    "_fabushi_files": [{ "handle_id": 2 }],
                    "target_country": "CN"
                }
            })
            .to_string(),
        );
        assert_eq!(pdf_inv["ok"], true);
        assert_eq!(pdf_inv["result"]["fileSizeBytes"], 6 * 1024 * 1024);
        assert_eq!(pdf_inv["result"]["bytesReadFromHandle"], 4096);
        assert_eq!(
            st5.selected_content.as_ref().map(|c| c.kind.as_str()),
            Some("本机文件")
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn headless_storage_precedence_picks_higher_updated_at_ms_and_tiebreaks_local() {
        use crate::fabushi_host_ffi::MockHostGuard;

        let host = MockHostGuard::new();
        let older_sync = json!({
            "schema_version": 1,
            "country_list": ["US"],
            "updated_at_ms": 1000
        })
        .to_string();
        let newer_local = json!({
            "schema_version": 1,
            "country_list": ["JP"],
            "updated_at_ms": 2000
        })
        .to_string();
        host.put_sync(LOCAL_STATE_KEY, &older_sync);
        host.put_local(LOCAL_STATE_KEY, &newer_local);

        let mut st = FabushiClientState::new(3_000.0);
        let (_, res) = dispatch_app_invoke(
            &mut st,
            &json!({ "op": "ai_tool", "tool": "get_offering_summary", "args": {} }).to_string(),
        );
        assert_eq!(res["result"]["countryList"][0], "JP");

        // Tie-break on equal updated_at_ms must favor local.
        let tied_sync = json!({
            "schema_version": 1,
            "country_list": ["US"],
            "updated_at_ms": 2000
        })
        .to_string();
        host.put_sync(LOCAL_STATE_KEY, &tied_sync);
        let mut st_tie = FabushiClientState::new(3_000.0);
        let (_, res_tie) = dispatch_app_invoke(
            &mut st_tie,
            &json!({ "op": "ai_tool", "tool": "get_offering_summary", "args": {} }).to_string(),
        );
        assert_eq!(res_tie["result"]["countryList"][0], "JP");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn headless_sutras_practice_requires_ui_and_resources_work() {
        use crate::fabushi_host_ffi::MockHostGuard;

        let host = MockHostGuard::new();
        // 2026-12-07T00:00:00Z = 1796601600000 ms (+8h Beijing = 2026-12-07 08:00)
        let now_ms = 1_796_601_600_000.0;
        let mut st = FabushiClientState::new(now_ms);
        st.tz_offset_minutes = 480;

        // 1. fabushi_list_sutras
        let (_, list_res) = dispatch_app_invoke(
            &mut st,
            &json!({ "op": "ai_tool", "tool": "fabushi_list_sutras", "args": {} }).to_string(),
        );
        assert_eq!(list_res["ok"], true);
        assert_eq!(list_res["result"]["total_sutras"], 8);
        assert_eq!(list_res["result"]["total_packages"], 12);

        // 2. fabushi_read_sutra: headless when open_reader=false, REQUIRES_UI when open_reader=true
        let (_, read_ok) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_read_sutra",
                "args": { "sutra": "金刚经", "open_reader": false }
            })
            .to_string(),
        );
        assert_eq!(read_ok["ok"], true);
        assert_eq!(read_ok["result"]["id"], "diamond_sutra");
        assert!(read_ok["result"]["content"].as_str().unwrap().contains("须菩提"));

        let (_, read_ui) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_read_sutra",
                "args": { "sutra": "金刚经", "open_reader": true }
            })
            .to_string(),
        );
        assert_eq!(read_ui["ok"], false);
        assert_eq!(read_ui["requiresUi"], true);
        assert_eq!(read_ui["code"], "REQUIRES_UI");

        // 3. fabushi_record_practice uses real derived date (not hardcoded 2026-12-06) & persists
        let (_, rec_res) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_record_practice",
                "args": { "sutra": "心经", "chant_count": 108, "duration_minutes": 20 }
            })
            .to_string(),
        );
        assert_eq!(rec_res["ok"], true);
        assert_eq!(rec_res["result"]["recorded"], true);
        assert_eq!(rec_res["result"]["record"]["record_date"], "2026-12-07");
        assert_eq!(rec_res["result"]["record"]["local_time"], "08:00");
        assert_eq!(rec_res["result"]["practice_stats"]["total_count"], 108);
        assert_eq!(rec_res["result"]["summary"]["total_practice_chants"], 108);
        assert!(host.get_sync(LOCAL_STATE_KEY).is_some(), "small state mirrors to sync");

        // 4. open_zen_room: headless with chantIncrement > 0, REQUIRES_UI when startSession=true & chantIncrement=0
        let (_, zen_headless) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "open_zen_room",
                "args": { "sutra": "金刚经", "chantIncrement": 3 }
            })
            .to_string(),
        );
        assert_eq!(zen_headless["ok"], true);
        assert_eq!(zen_headless["result"]["chantCount"], 3);

        let (_, zen_ui) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "open_zen_room",
                "args": { "startSession": true }
            })
            .to_string(),
        );
        assert_eq!(zen_ui["ok"], false);
        assert_eq!(zen_ui["requiresUi"], true);
        assert_eq!(zen_ui["code"], "REQUIRES_UI");

        // 5. UI-only tools return REQUIRES_UI
        for ui_tool in ["fabushi_start_zen_practice", "fabushi_switch_tab", "fabushi_open_sheet"] {
            let (_, r) = dispatch_app_invoke(
                &mut st,
                &json!({ "op": "ai_tool", "tool": ui_tool, "args": {} }).to_string(),
            );
            assert_eq!(r["ok"], false);
            assert_eq!(r["requiresUi"], true);
            assert_eq!(r["code"], "REQUIRES_UI");
        }

        // 6. read_resource for miniapp://fabushi/{sutras,packages,state}
        let (_, r_sutras) = dispatch_app_invoke(
            &mut st,
            &json!({ "op": "read_resource", "uri": "miniapp://fabushi/sutras" }).to_string(),
        );
        assert_eq!(r_sutras["ok"], true);
        assert_eq!(r_sutras["result"]["total"], 8);

        let (_, r_pkgs) = dispatch_app_invoke(
            &mut st,
            &json!({ "op": "read_resource", "uri": "miniapp://fabushi/packages" }).to_string(),
        );
        assert_eq!(r_pkgs["ok"], true);
        assert_eq!(r_pkgs["result"]["total"], 12);

        let mut st_fresh = FabushiClientState::new(now_ms + 5_000.0);
        let (_, r_state) = dispatch_app_invoke(
            &mut st_fresh,
            &json!({ "op": "read_resource", "uri": "miniapp://fabushi/state" }).to_string(),
        );
        assert_eq!(r_state["ok"], true);
        assert_eq!(r_state["result"]["state"]["total_practice_chants"], 108);
    }
}

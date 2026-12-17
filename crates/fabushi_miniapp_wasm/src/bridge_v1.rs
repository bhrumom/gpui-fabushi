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
use fabushi_miniapp::manifest::{find_sutra_fuzzy, resolve_country_targets};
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
    #[serde(default)]
    pub status: String,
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
    pub verified_local_bytes: u64,
    #[serde(default)]
    pub transmitted_bytes: u64,
    #[serde(default)]
    pub requires_network_upload: bool,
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

/// Pure-Rust, zero-dependency FIPS 180-4 incremental SHA-256 hasher (O(1) RAM)
/// used to stream and verify arbitrarily large host file handles in `wasmi` / `wasm32`.
struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256Hasher {
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
        0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
        0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
        0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
        0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
        0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
        0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress_block(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block[..64].chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress_block(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            Self::compress_block(&mut self.state, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            Self::compress_block(&mut self.state, &self.buf);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress_block(&mut self.state, &self.buf);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize_hex()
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

fn parse_ymd_to_epoch_days(raw: &str) -> Option<i64> {
    let mut parts = raw.trim().split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let is_leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap { 29 } else { 28 },
        _ => return None,
    };
    if d > max_d {
        return None;
    }
    // Howard Hinnant civil-from-days inverse (exact days since 1970-01-01).
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

fn compute_contiguous_streak(days: &BTreeSet<String>, today: &str) -> u64 {
    let day_nums: BTreeSet<i64> = days
        .iter()
        .filter_map(|s| parse_ymd_to_epoch_days(s))
        .collect();
    if day_nums.is_empty() {
        return 0;
    }
    let mut cursor = if let Some(today_num) = parse_ymd_to_epoch_days(today) {
        if day_nums.contains(&today_num) {
            today_num
        } else if day_nums.contains(&(today_num - 1)) {
            today_num - 1
        } else {
            return 0;
        }
    } else {
        match day_nums.iter().next_back() {
            Some(&latest) => latest,
            None => return 0,
        }
    };
    let mut streak = 0u64;
    while day_nums.contains(&cursor) {
        streak = streak.saturating_add(1);
        cursor -= 1;
    }
    streak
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
    let consecutive_days = compute_contiguous_streak(&days, today);
    PracticeStatsDto {
        today_sutra,
        today_count,
        today_duration_minutes,
        total_records: records.len() as u64,
        total_count,
        total_duration_minutes,
        total_days,
        consecutive_days,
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
        format!(
            "真实传输中: 《{}》 · 已确认 {}",
            if state.current_sending_scripture.is_empty() {
                "文件"
            } else {
                &state.current_sending_scripture
            },
            global_data_sent_formatted
        )
    } else if state.is_preparing_send {
        format!(
            "已本地暂存待上传: 《{}》",
            if state.current_sending_scripture.is_empty() {
                "文件"
            } else {
                &state.current_sending_scripture
            }
        )
    } else if state.is_in_session {
        format!("禅室共修进行中 · 念诵 {} 遍", state.chant_count)
    } else if state.profile.total_transfer_bytes > 0 {
        format!(
            "已验证累计传输: {}",
            format_leaderboard_bytes(state.profile.total_transfer_bytes)
        )
    } else {
        "全球法布施 / 禅房已就绪".to_string()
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
                "description": "对内置经典、自定义经文或本机文件（filePath/fileName+fileText/fileBase64，支持大文件全量流式 SHA-256 校验句柄）暂存待上传清单或发起真实分片法布施传输",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "stop_dharma",
                "description": "取消当前正在进行或已暂存的法布施传输任务",
                "riskLevel": "low",
                "requiresApproval": false,
                "requiresUi": false,
                "executionMode": "auto"
            },
            {
                "name": "select_country",
                "description": "在 249+ 全球国家与地区节点中选择回向目标国家代码或 ALL",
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
                "description": "读取服务器已验证的法布施累计字节、禅室念诵遍数与成就",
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
        return String::new();
    }
    for s in all_sutras() {
        if s.title == cleaned || s.title.contains(&cleaned) || cleaned.contains(&s.title) {
            return s.title.clone();
        }
    }
    cleaned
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
const HOST_STREAM_CHUNK_BYTES: usize = 1024 * 1024;
const MAX_IN_WASM_SHA256_BYTES: u64 = 1024 * 1024;
const FULL_STREAM_VERIFY_THRESHOLD_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
struct BridgeFilePayload {
    file_name: String,
    mime_type: String,
    size_bytes: u64,
    verified_local_bytes: u64,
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
    let declared_size = if meta.size_bytes > 0 {
        meta.size_bytes
    } else {
        json_u64(att, &["size_bytes", "sizeBytes", "size"]).unwrap_or(0)
    };
    let declared_sha256 = meta
        .sha256
        .filter(|s| !s.trim().is_empty())
        .or_else(|| json_str(att, &["sha256"]).map(ToString::to_string));

    let valid_host_sha256: Option<String> = match declared_sha256.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Some(s.to_ascii_lowercase())
        }
        Some(bad) => {
            return Err(format!(
                "宿主文件句柄 #{handle_id} 声明了格式无效的 SHA-256: {bad}"
            ));
        }
    };

    // For files > 1 MiB, rely on the native host-computed SHA-256 from `file_attachment.rs`.
    // Up to 256 MiB we stream every chunk sequentially; above 256 MiB we verify head + tail + EOF
    // via `host_file_read` so arbitrary multi-GB/TB files stay within `wasmi`'s fuel budget.
    let text_like = is_text_like_file(&file_name, &mime_type);
    let mut preview_buf: Vec<u8> = Vec::new();
    let (verified_size_bytes, bytes_read_from_handle, in_wasm_hasher) =
        if declared_size > FULL_STREAM_VERIFY_THRESHOLD_BYTES {
            if valid_host_sha256.is_none() {
                return Err(format!(
                    "宿主文件句柄 #{handle_id} 超过 256 MiB 且缺少宿主原生 SHA-256 摘要，无法校验完整性"
                ));
            }
            let head_len = MAX_FILE_PREVIEW_BYTES.min(HOST_STREAM_CHUNK_BYTES);
            let mut head_buf = vec![0u8; head_len];
            let head_read = host_file_read(handle_id, 0, &mut head_buf)
                .map_err(|code| format!("读取超大宿主文件句柄 #{handle_id} 头部失败 (code={code})"))?;
            if head_read == 0 {
                return Err(format!("宿主文件句柄 #{handle_id} 头部读取为空，与声明大小不符"));
            }
            if text_like {
                preview_buf.extend_from_slice(&head_buf[..head_read.min(MAX_FILE_PREVIEW_BYTES)]);
            }
            let tail_offset = i64::try_from(declared_size.saturating_sub(1))
                .map_err(|_| format!("宿主文件句柄 #{handle_id} 大小超出 64 位偏移范围"))?;
            let mut tail_byte = [0u8; 1];
            let tail_read = host_file_read(handle_id, tail_offset, &mut tail_byte)
                .map_err(|code| format!("校验超大宿主文件句柄 #{handle_id} 尾字节失败 (code={code})"))?;
            if tail_read != 1 {
                return Err(format!(
                    "宿主文件句柄 #{handle_id} 字节数校验不匹配: 无法读取声明尾偏移 {tail_offset}"
                ));
            }
            let eof_offset = i64::try_from(declared_size)
                .map_err(|_| format!("宿主文件句柄 #{handle_id} 大小超出 64 位偏移范围"))?;
            let eof_read = host_file_read(handle_id, eof_offset, &mut tail_byte)
                .map_err(|code| format!("校验超大宿主文件句柄 #{handle_id} EOF 失败 (code={code})"))?;
            if eof_read != 0 {
                return Err(format!(
                    "宿主文件句柄 #{handle_id} 实际长度超出声明值 {declared_size}"
                ));
            }
            (
                declared_size,
                (head_read as u64).saturating_add(tail_read as u64),
                None,
            )
        } else {
            let mut hasher = if declared_size > MAX_IN_WASM_SHA256_BYTES {
                if valid_host_sha256.is_none() {
                    return Err(format!(
                        "宿主文件句柄 #{handle_id} 超过 1 MiB 且缺少宿主原生 SHA-256 摘要，无法校验完整性"
                    ));
                }
                None
            } else {
                Some(Sha256Hasher::new())
            };

            let mut chunk = vec![0u8; HOST_STREAM_CHUNK_BYTES];
            let mut offset: i64 = 0;
            let mut read_total: u64 = 0;

            loop {
                let n = host_file_read(handle_id, offset, &mut chunk)
                    .map_err(|code| format!("流式读取宿主文件句柄 #{handle_id} 失败 (code={code})"))?;
                if n == 0 {
                    break;
                }
                let next_total = read_total.saturating_add(n as u64);
                if next_total > MAX_IN_WASM_SHA256_BYTES && hasher.is_some() {
                    if valid_host_sha256.is_none() {
                        return Err(format!(
                            "宿主文件句柄 #{handle_id} 实际字节数超过 1 MiB 且缺少宿主原生 SHA-256 摘要"
                        ));
                    }
                    hasher = None;
                }
                if let Some(ref mut h) = hasher {
                    h.update(&chunk[..n]);
                }
                if text_like && preview_buf.len() < MAX_FILE_PREVIEW_BYTES {
                    let take = (MAX_FILE_PREVIEW_BYTES - preview_buf.len()).min(n);
                    preview_buf.extend_from_slice(&chunk[..take]);
                }
                offset = offset.saturating_add(n as i64);
                read_total = next_total;
            }

            if declared_size > 0 && declared_size != read_total {
                return Err(format!(
                    "宿主文件句柄 #{handle_id} 字节数校验不匹配: declared={declared_size}, actual={read_total}"
                ));
            }
            (read_total, read_total, hasher)
        };

    let final_sha256 = if let Some(hasher) = in_wasm_hasher {
        let computed = hasher.finalize_hex();
        if let Some(ref expected) = valid_host_sha256 {
            if !expected.eq_ignore_ascii_case(&computed) {
                return Err(format!(
                    "宿主文件句柄 #{handle_id} SHA-256 校验不匹配: expected={expected}, actual={computed}"
                ));
            }
        }
        Some(computed)
    } else {
        valid_host_sha256
    };

    let preview_text = if text_like {
        if !preview_buf.is_empty() {
            preview_from_bytes(&file_name, &mime_type, &preview_buf)
        } else {
            meta_preview.map(|p| truncate_utf8_bytes(p, MAX_FILE_PREVIEW_BYTES))
        }
    } else {
        None
    };

    Ok(BridgeFilePayload {
        file_name,
        mime_type,
        size_bytes: verified_size_bytes,
        verified_local_bytes: verified_size_bytes,
        sha256: final_sha256,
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
        let size_bytes = decoded_opt
            .as_ref()
            .map(|b| b.len() as u64)
            .or_else(|| json_u64(att, &["size_bytes", "sizeBytes", "size"]))
            .or_else(|| att_preview.map(|p| p.len() as u64))
            .unwrap_or(0);
        let verified_local_bytes = decoded_opt.as_ref().map(|b| b.len() as u64).unwrap_or(0);
        let sha256 = decoded_opt
            .as_ref()
            .map(|b| sha256_hex(b))
            .or_else(|| json_str(att, &["sha256"]).map(ToString::to_string));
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
            verified_local_bytes,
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
            let digest = sha256_hex(&decoded);
            let preview_text = preview_from_bytes(&file_name, &mime_type, &decoded);
            return Ok(Some(BridgeFilePayload {
                file_name,
                mime_type,
                size_bytes,
                verified_local_bytes: size_bytes,
                sha256: Some(digest),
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
            let digest = sha256_hex(txt.as_bytes());
            let preview_text = if is_text_like_file(&file_name, &mime_type) {
                Some(truncate_utf8_bytes(txt, MAX_FILE_PREVIEW_BYTES))
            } else {
                None
            };
            return Ok(Some(BridgeFilePayload {
                file_name,
                mime_type,
                size_bytes,
                verified_local_bytes: size_bytes,
                sha256: Some(digest),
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
                verified_local_bytes: 0,
                sha256: None,
                preview_text: None,
                streaming_handle: false,
                bytes_read_from_handle: 0,
            }));
        }

        return Err(
            "已提供 fileName/file_name 但缺少文件内容，请传入 fileText 或 fileBase64，或通过宿主 WebMCP 注入 _fabushi_files。".to_string(),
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
        "dedicate_merit" | "fabushi_send_dharma" | "dharma.start_broadcast" => {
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
            let mut persisted_preview: Option<String> = None;

            let (content_label, content_kind, bytes_size, verified_local_bytes, computed_sha256): (
                String,
                &'static str,
                u64,
                u64,
                Option<String>,
            ) = if let Some(ref file) = file_payload {
                state.dispatch_logic_only(UiCommand::AttachCustomFile {
                    name: file.file_name.clone(),
                    size_bytes: file.size_bytes,
                    preview_text: file.preview_text.clone(),
                });
                persisted_preview = file
                    .preview_text
                    .as_deref()
                    .map(|p| truncate_utf8_bytes(p, 4096));
                (
                    file.file_name.clone(),
                    "本机文件",
                    file.size_bytes,
                    file.verified_local_bytes,
                    file.sha256.clone(),
                )
            } else if pkg_raw.is_some() {
                return ToolExecutionOutcome::Error(
                    "静态 R2 法宝包无真实可校验字节，无法在无源字节情况下暂存或发起布施；请传入内置经典（sutra）、自定义经文（customText）或本机文件".to_string(),
                );
            } else if let Some(custom_text) = custom_text_raw {
                let title = derive_custom_title(custom_title_raw, sutra_raw, custom_text);
                let byte_len = custom_text.len() as u64;
                let digest = sha256_hex(custom_text.as_bytes());
                let capped = cap_preview_chars(custom_text, 4096);
                persisted_preview = Some(truncate_utf8_bytes(&capped, 4096));
                state.dispatch_logic_only(UiCommand::AttachCustomFile {
                    name: title.clone(),
                    size_bytes: byte_len,
                    preview_text: Some(capped),
                });
                (title, "佛典经文", byte_len, byte_len, Some(digest))
            } else if let Some(query) = sutra_raw {
                let sutra = find_sutra_fuzzy(query)
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| resolve_sutra_title(query));
                if sutra.is_empty() {
                    return ToolExecutionOutcome::Error(
                        "请指定要布施的内置经典名称（如 金刚经、心经）".to_string(),
                    );
                }
                state.dispatch_logic_only(UiCommand::SelectDharmaSutra {
                    title: sutra.clone(),
                });
                if state.selected_content.is_none() {
                    return ToolExecutionOutcome::Error(format!(
                        "未找到内置经典「{sutra}」，请改用 customText + customTitle 发送自定义经文或通过 filePath/fileName 发送文件"
                    ));
                }
                let canonical_content = all_sutras()
                    .iter()
                    .find(|s| s.title == sutra)
                    .map(|s| s.content.as_bytes())
                    .unwrap_or(&[]);
                let byte_len = canonical_content.len() as u64;
                let digest = if canonical_content.is_empty() {
                    None
                } else {
                    Some(sha256_hex(canonical_content))
                };
                matched_sutra_title = Some(sutra.clone());
                (sutra, "佛典经文", byte_len, byte_len, digest)
            } else {
                return ToolExecutionOutcome::Error(
                    "请指定要布施的经典（sutra）、自定义经文（customText）或文件（_fabushi_files / fileName）".to_string(),
                );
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

            // Headless WASM has no outbound network access: mark preparing/staged ONLY,
            // NEVER credit unverified bytes or fake beams into profile totals!
            state.start_headless_dharma_transfer();

            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let transfer_id = format!("staged_{updated_at_ms}");
            let staged_manifest = Some(PersistedActiveTransfer {
                transfer_id: transfer_id.clone(),
                active: false,
                status: "staged_for_upload".to_string(),
                content_title: content_label.clone(),
                content_kind: content_kind.to_string(),
                sutra: matched_sutra_title,
                dharma_package: None,
                file_name: file_payload.as_ref().map(|f| f.file_name.clone()),
                file_mime_type: file_payload.as_ref().map(|f| f.mime_type.clone()),
                file_size_bytes: file_payload.as_ref().map(|f| f.size_bytes),
                file_sha256: computed_sha256.clone(),
                preview_text: persisted_preview,
                target_countries: target_codes,
                is_looping: state.is_looping,
                max_rounds,
                interval_secs,
                started_at_ms: updated_at_ms,
                verified_local_bytes,
                transmitted_bytes: 0,
                requires_network_upload: true,
                credited_initial_round: false,
            });
            let _ = persist_to_host_storage(
                state,
                updated_at_ms,
                next_rec_id,
                staged_manifest,
                &tool,
            );

            let stage_status_text = format!(
                "已本地校验并暂存待上传清单《{content_label}》（已校验 {}，已传输 0 B，需联网上传至服务器后才计入功德）",
                format_leaderboard_bytes(verified_local_bytes)
            );
            let summary = build_offering_summary_from_state(state);
            ToolExecutionOutcome::Ok(json!({
                "ok": true,
                "status": "staged_for_upload",
                "staged": true,
                "dispatched": false,
                "transferId": transfer_id,
                "transfer_id": transfer_id,
                "requires_network_upload": true,
                "requiresNetworkUpload": true,
                "verified_local_bytes": verified_local_bytes,
                "verifiedLocalBytes": verified_local_bytes,
                "transmitted_bytes": 0u64,
                "transmittedBytes": 0u64,
                "sha256": computed_sha256,
                "fileSha256": computed_sha256,
                "file_sha256": computed_sha256,
                "sutra": content_label,
                "contentKind": content_kind,
                "content_kind": content_kind,
                "fileName": file_payload.as_ref().map(|f| f.file_name.as_str()),
                "file_name": file_payload.as_ref().map(|f| f.file_name.as_str()),
                "fileMimeType": file_payload.as_ref().map(|f| f.mime_type.as_str()),
                "file_mime_type": file_payload.as_ref().map(|f| f.mime_type.as_str()),
                "fileSizeBytes": file_payload.as_ref().map(|f| f.size_bytes),
                "file_size_bytes": file_payload.as_ref().map(|f| f.size_bytes),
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
                "statusText": stage_status_text,
                "summary": summary,
                "state_summary": summary
            }))
        }
        "stop_dharma" | "fabushi_stop_dharma" => {
            let prev = hydrate_from_host_storage(state);
            let was_active_or_staged = state.is_transferring
                || state.is_preparing_send
                || prev
                    .as_ref()
                    .and_then(|s| s.active_transfer.as_ref())
                    .is_some_and(|t| t.active || t.status == "staged_for_upload");
            let completed_rounds = state.loop_count;
            state.dispatch_logic_only(UiCommand::StopTransfer);

            let prev_ts = prev.as_ref().map(|s| s.updated_at_ms).unwrap_or(0);
            let next_rec_id = prev.as_ref().map(|s| s.next_record_id).unwrap_or(1);
            let updated_at_ms = next_updated_at_ms(state, &args, prev_ts);
            let cleared_transfer = Some(match prev.and_then(|s| s.active_transfer) {
                Some(mut existing) => {
                    existing.active = false;
                    existing.status = "cancelled".to_string();
                    existing.preview_text = None;
                    existing.requires_network_upload = false;
                    existing.credited_initial_round = false;
                    existing.transfer_id = format!("stop_{updated_at_ms}");
                    existing
                }
                None => PersistedActiveTransfer {
                    transfer_id: format!("stop_{updated_at_ms}"),
                    active: false,
                    status: "cancelled".to_string(),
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
                    verified_local_bytes: 0,
                    transmitted_bytes: 0,
                    requires_network_upload: false,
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
                "stopped": was_active_or_staged,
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
                if !sutra.is_empty() {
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
            }
            let steps = chant_inc.min(1080);
            if (start_session == Some(true) || steps > 0) && state.locked_practice.is_none() {
                return ToolExecutionOutcome::Error(
                    "首次进入禅室需先选定一门深入主修功课，请传入 sutra 参数（如 金刚经、心经）".to_string(),
                );
            }
            if start_session == Some(true) && !state.is_in_session {
                state.dispatch_logic_only(UiCommand::StartPracticeSession);
            }
            if let Some(circ) = args.get("circumambulate").and_then(|v| v.as_bool()) {
                if state.is_circumambulating != circ {
                    state.dispatch_logic_only(UiCommand::ToggleCircumambulation);
                }
            }
            if steps > 0 {
                if !state.is_in_session {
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
            let Some(sutra) = args
                .get("sutra")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    find_sutra_fuzzy(s)
                        .map(|matched| matched.title.clone())
                        .unwrap_or_else(|| resolve_sutra_title(s))
                })
                .filter(|s| !s.is_empty())
                .or_else(|| state.locked_practice.as_ref().map(|p| p.title.clone()))
            else {
                return ToolExecutionOutcome::Error(
                    "请先选定主修功课或传入 sutra 参数后再补录修行记录".to_string(),
                );
            };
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
            let arg_clock_ms = args
                .get("timestamp_ms")
                .or_else(|| args.get("timestampMs"))
                .or_else(|| args.get("now_ms"))
                .or_else(|| args.get("nowMs"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let state_clock_ms = if state.now_ms.is_finite() && state.now_ms > 0.0 {
                state.now_ms as i64
            } else {
                0
            };
            let current_clock_ms = arg_clock_ms.max(state_clock_ms);
            let derived_dt = if current_clock_ms >= 1_000_000_000_000 {
                Some(format_utc_date_time(current_clock_ms, state.tz_offset_minutes))
            } else {
                None
            };
            let Some(record_date) = args
                .get("record_date")
                .or_else(|| args.get("recordDate"))
                .or_else(|| args.get("date"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| derived_dt.as_ref().map(|(d, _)| d.clone()))
            else {
                return ToolExecutionOutcome::Error(
                    "无法确定当前本地日期，请传入有效 timestamp_ms 或 record_date (YYYY-MM-DD)".to_string(),
                );
            };
            let local_time = args
                .get("local_time")
                .or_else(|| args.get("localTime"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| derived_dt.map(|(_, t)| t))
                .unwrap_or_default();

            let prev_rec_id = prev
                .as_ref()
                .map(|s| s.next_record_id.max(1))
                .unwrap_or_else(|| (state.practice_records.len() as i64) + 1);
            let created_at = if local_time.is_empty() {
                record_date.clone()
            } else {
                format!("{record_date}T{local_time}:00Z")
            };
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
                created_at,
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
            let sutra = parts
                .first()
                .copied()
                .map(ToString::to_string)
                .or_else(|| state.locked_practice.as_ref().map(|p| p.title.clone()))
                .ok_or_else(|| "请指定要布施的经典名称，例如：/dharma 金刚经 ALL".to_string())?;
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
                    let mut obj = json!({ "startSession": true, "chantIncrement": n, "headless": true });
                    if let Some(sutra_arg) = parts.get(2).copied() {
                        obj["sutra"] = json!(sutra_arg);
                    }
                    obj
                }
                "summary" | "stats" => json!({ "startSession": false, "headless": true }),
                _ => {
                    let mut obj = json!({ "startSession": true, "headless": true });
                    if let Some(sutra_arg) = parts.get(1).copied() {
                        obj["sutra"] = json!(sutra_arg);
                    }
                    obj
                }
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
    let active_sutra: Option<String> = if !vm.current_sending_scripture.is_empty() {
        Some(vm.current_sending_scripture.clone())
    } else if let Some(ref lp) = vm.locked_practice {
        Some(lp.title.clone())
    } else {
        None
    };
    let active_sutra_label = active_sutra
        .as_deref()
        .map(|s| format!("《{s}》"))
        .unwrap_or_else(|| "未选择".to_string());
    let main_btn_label = active_sutra
        .as_deref()
        .map(|s| format!("发起《{s}》法布施"))
        .unwrap_or_else(|| "发起全球法布施".to_string());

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
                    "value": if vm.is_transferring { "正在真实传输" } else if vm.is_preparing_send { "已暂存待上传" } else { "回向已记录" },
                    "variant": "gold"
                },
                {
                    "id": "metric_sutra",
                    "kind": "MetricCard",
                    "label": "法布施内容",
                    "value": active_sutra_label,
                    "subtitle": format!("目标地区：{}", vm.region_summary)
                },
                {
                    "id": "metric_coverage",
                    "kind": "MetricCard",
                    "label": "已验证累计传输",
                    "value": format_leaderboard_bytes(vm.profile.total_transfer_bytes),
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
            "subtitle": "Context Inspector · 真实功德看板",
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
                    "label": "已验证法布施",
                    "value": format_leaderboard_bytes(vm.profile.total_transfer_bytes),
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
                "text": main_btn_label,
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
            "subtitle": "com.fabushi.global-dharma",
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
                    "value": active_sutra.as_deref().unwrap_or(""),
                    "options": ["心经", "金刚经", "法华经", "华严经", "楞严经", "圆觉经", "维摩诘经", "地藏经"]
                },
                {
                    "id": "chant_count",
                    "kind": "Counter",
                    "label": "禅室诵持遍数",
                    "count": i64::from(vm.chant_count),
                    "min": 0,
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
    state.is_field_energy_mode = snap.is_field_energy_mode;
    state.is_local_loopback_enabled = snap.is_local_loopback_enabled;
    state.country_list = if snap.country_list.is_empty()
        && !state.is_field_energy_mode
        && !state.is_local_loopback_enabled
    {
        vec!["ALL".to_string()]
    } else {
        snap.country_list
    };
    state.is_global_send_enabled = !state.country_list.is_empty();
    state.is_looping = snap.is_looping;
    state.chant_count = snap.chant_count;
    state.is_in_session = snap.is_in_session;

    let authenticated = snap.profile.authenticated;
    let total_bytes = snap.profile.total_transfer_bytes;
    let total_count = snap.profile.total_transfer_count;
    let staged_transfer = snap.active_transfer;

    let effects = state.apply_http_effect_logic_only(HttpResponsePayload::Bootstrap {
        authenticated,
        profile: snap.profile,
        locked_practice: snap.locked_practice,
        leaderboard: Vec::new(),
        practice_leaderboard: Vec::new(),
        practice_records: snap.practice_records,
        practice_stats: snap.practice_stats,
        unlocked_achievement_ids: snap.unlocked_achievement_ids,
        online_global_sending_count: 0,
        online_zen_room_count: 0,
        nodes: Vec::new(),
        payment_plans: Vec::new(),
    });

    if state.global_data_sent_bytes == 0 && total_bytes > 0 {
        state.global_data_sent_bytes = total_bytes;
    }
    if state.global_sent_count == 0 && total_count > 0 {
        state.global_sent_count = total_count;
    }

    if let Some(staged) = staged_transfer {
        if staged.status == "staged_for_upload" {
            state.is_preparing_send = true;
            state.is_transferring = false;
            state.current_sending_scripture = staged.content_title;
        }
    }

    effects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hasher_matches_fips_180_4_vectors_and_streaming_chunks() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        let big: Vec<u8> = (0..(1536 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let whole = sha256_hex(&big);
        let mut streamed = Sha256Hasher::new();
        for chunk in big.chunks(4099) {
            streamed.update(chunk);
        }
        assert_eq!(streamed.finalize_hex(), whole);
    }

    #[test]
    fn consecutive_days_computes_true_contiguous_calendar_day_streak() {
        let make_rec = |id: i64, date: &str| PracticeRecordDto {
            id,
            sutra_name: "金刚经".to_string(),
            sutra_source: "manual".to_string(),
            duration_minutes: 15,
            chant_count: 10,
            record_date: date.to_string(),
            local_time: "09:30".to_string(),
            is_manual: true,
            notes: None,
            start_time: None,
            end_time: None,
            created_at: format!("{date}T09:30:00Z"),
        };

        // Non-contiguous gap between Dec 01 and Dec 06 -> total_days=3, consecutive_days=2
        let gap_recs = vec![
            make_rec(1, "2026-12-01"),
            make_rec(2, "2026-12-06"),
            make_rec(3, "2026-12-07"),
        ];
        let stats_gap = compute_practice_stats(&gap_recs, "2026-12-07");
        assert_eq!(stats_gap.total_days, 3);
        assert_eq!(stats_gap.consecutive_days, 2);

        // Stale streak (latest record >1 day before today) -> consecutive_days=0
        let stale_recs = vec![make_rec(1, "2026-12-01"), make_rec(2, "2026-12-02")];
        let stats_stale = compute_practice_stats(&stale_recs, "2026-12-07");
        assert_eq!(stats_stale.total_days, 2);
        assert_eq!(stats_stale.consecutive_days, 0);

        // Active through yesterday (Dec 05 + Dec 06 with today Dec 07) -> consecutive_days=2
        let yest_recs = vec![make_rec(1, "2026-12-05"), make_rec(2, "2026-12-06")];
        let stats_yest = compute_practice_stats(&yest_recs, "2026-12-07");
        assert_eq!(stats_yest.consecutive_days, 2);

        // Leap year boundary 2024-02-28 -> 2024-02-29 -> 2024-03-01 -> consecutive_days=3
        let leap_recs = vec![
            make_rec(1, "2024-02-28"),
            make_rec(2, "2024-02-29"),
            make_rec(3, "2024-03-01"),
        ];
        let stats_leap = compute_practice_stats(&leap_recs, "2024-03-01");
        assert_eq!(stats_leap.consecutive_days, 3);
    }

    #[test]
    fn dedicate_merit_stages_custom_sutra_without_fake_credit_and_supports_stop_dharma() {
        let mut st = FabushiClientState::new(10_000.0);
        let text = "如是我闻。一时婆伽婆住王舍城灵鹫山中，共大比丘众六万二千人俱。";
        let res = invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({
                    "customTitle": "《僧伽吒经》",
                    "customText": text,
                    "targetCountry": "CN",
                    "looping": true
                }),
            },
        )
        .expect("custom sutra stage invoke");
        assert_eq!(res["status"], "staged_for_upload");
        assert_eq!(res["staged"], true);
        assert_eq!(res["dispatched"], false);
        assert_eq!(res["requires_network_upload"], true);
        assert_eq!(res["verified_local_bytes"], text.len() as u64);
        assert_eq!(res["transmitted_bytes"], 0);
        assert_eq!(res["sha256"], sha256_hex(text.as_bytes()));
        assert_eq!(res["sutra"], "僧伽吒经");
        assert!(!st.is_transferring);
        assert!(st.is_preparing_send);
        assert_eq!(st.profile.total_transfer_bytes, 0);
        assert_eq!(st.profile.total_transfer_count, 0);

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
        assert!(!st.is_preparing_send);

        let listed = list_flagship_tools_json();
        assert_eq!(listed["tools"].as_array().unwrap().len(), 5);
        let ui = export_ui_schema(&st.snapshot(), "main");
        assert!(!ui.to_string().contains("药师经"));
        assert!(ui.to_string().contains("维摩诘经"));

        let fresh = FabushiClientState::new(10_000.0);
        let inspector = export_ui_schema(&fresh.snapshot(), "context_inspector");
        assert_eq!(inspector["main_button"]["text"], "发起全球法布施");
    }

    #[test]
    fn dedicate_merit_supports_fabushi_files_and_inline_files() {
        let mut st = FabushiClientState::new(20_000.0);

        // 1. Host-injected `_fabushi_files` binary metadata-only PDF -> staged with 0 verified_local_bytes & 0 fake credit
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
        assert_eq!(pdf_res["status"], "staged_for_upload");
        assert_eq!(pdf_res["dispatched"], false);
        assert_eq!(pdf_res["verified_local_bytes"], 0);
        assert_eq!(pdf_res["transmitted_bytes"], 0);
        assert_eq!(pdf_res["sutra"], "法华经注疏.pdf");
        assert_eq!(pdf_res["contentKind"], "本机文件");
        assert_eq!(pdf_res["fileName"], "法华经注疏.pdf");
        assert_eq!(pdf_res["fileMimeType"], "application/pdf");
        assert_eq!(pdf_res["fileSizeBytes"], 10_485_760u64);
        assert_eq!(pdf_res["fileSha256"], pdf_sha);
        assert!(!st.is_transferring);
        assert_eq!(st.profile.total_transfer_bytes, 0);
        assert_eq!(
            st.selected_content.as_ref().map(|c| c.kind.as_str()),
            Some("本机文件")
        );

        // 2. Inline `fileName` + `fileText` UTF-8 text file -> exact SHA-256 & verified_local_bytes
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
        assert_eq!(txt_res["status"], "staged_for_upload");
        assert_eq!(txt_res["dispatched"], false);
        assert_eq!(txt_res["verified_local_bytes"], txt.len() as u64);
        assert_eq!(txt_res["sha256"], sha256_hex(txt.as_bytes()));
        assert_eq!(txt_res["file_name"], "心经摘录.txt");
        assert_eq!(txt_res["content_kind"], "本机文件");
        assert_eq!(txt_res["file_size_bytes"], txt.len() as u64);
        assert_eq!(st.profile.total_transfer_bytes, 0);
        assert!(st
            .selected_content
            .as_ref()
            .unwrap()
            .preview_text
            .contains("观自在菩萨"));

        // 3. Inline `fileName` + `fileBase64` binary `.zip` -> preview suppressed & real SHA-256 computed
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
        assert_eq!(b64_res["status"], "staged_for_upload");
        assert_eq!(b64_res["verified_local_bytes"], 13);
        assert_eq!(b64_res["sha256"], sha256_hex(b"Hello Dharma!"));
        assert_eq!(b64_res["fileSizeBytes"], 13);
        assert_eq!(b64_res["fileMimeType"], "application/zip");
        assert_eq!(st.profile.total_transfer_bytes, 0);

        // 4. Inline `fileName` + `fileSizeBytes` metadata-only -> verified_local_bytes == 0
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
        assert_eq!(sz_res["status"], "staged_for_upload");
        assert_eq!(sz_res["verified_local_bytes"], 0);
        assert_eq!(sz_res["fileSizeBytes"], 4_194_304u64);
        assert_eq!(sz_res["fileMimeType"], "audio/mpeg");

        // 5. Invalid base64, unresolved bare `filePath`, static R2 package, and empty args return honest errors
        assert!(invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({ "fileName": "bad.bin", "fileBase64": "@@invalid@@" }),
            },
        )
        .is_err());
        assert!(invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({ "filePath": "/etc/hosts" }),
            },
        )
        .is_err());
        assert!(invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({ "dharmaPackage": "金刚经" }),
            },
        )
        .is_err());
        assert!(invoke_tool(
            &mut st,
            ToolInvocationRequest {
                tool: "dedicate_merit".to_string(),
                args: json!({}),
            },
        )
        .is_err());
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
        let text_sha = sha256_hex(&big_text);
        host.register_file(
            1,
            MockFileEntry {
                file_name: "大藏经节选.txt".to_string(),
                mime_type: "text/plain; charset=utf-8".to_string(),
                size_bytes: big_text.len() as u64,
                sha256: text_sha.clone(),
                text_preview: None,
                bytes: big_text,
            },
        );

        let mut st1 = FabushiClientState::new(1_796_550_000_000.0);
        let (_, inv1) = dispatch_app_invoke(
            &mut st1,
            &json!({
                "op": "ai_tool",
                "tool": "dharma.start_broadcast",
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
        assert_eq!(inv1["result"]["status"], "staged_for_upload");
        assert_eq!(inv1["result"]["dispatched"], false);
        assert_eq!(inv1["result"]["requires_network_upload"], true);
        assert_eq!(inv1["result"]["streamingHandle"], true);
        assert_eq!(inv1["result"]["fileSizeBytes"], 5 * 1024 * 1024);
        assert_eq!(inv1["result"]["verified_local_bytes"], 5 * 1024 * 1024);
        assert_eq!(inv1["result"]["transmitted_bytes"], 0);
        assert_eq!(inv1["result"]["sha256"], text_sha);
        assert_eq!(inv1["result"]["bytesReadFromHandle"], 5 * 1024 * 1024);
        assert_eq!(host.bytes_read_total(), 5 * 1024 * 1024);
        assert_eq!(st1.profile.total_transfer_bytes, 0);
        assert_eq!(st1.profile.total_transfer_count, 0);
        assert!(st1
            .selected_content
            .as_ref()
            .unwrap()
            .preview_text
            .starts_with("如是我闻"));

        // Verify local SQLite received staged manifest with zero fake credit, and oversized (>4096B) state evicted sync!
        let persisted_local = host
            .get_local(LOCAL_STATE_KEY)
            .expect("local state persisted");
        assert!(persisted_local.len() > SYNC_STORAGE_MAX_VALUE_BYTES);
        let persisted_json: Value = serde_json::from_str(&persisted_local).expect("valid json");
        assert_eq!(persisted_json["active_transfer"]["status"], "staged_for_upload");
        assert_eq!(persisted_json["active_transfer"]["active"], false);
        assert_eq!(
            persisted_json["active_transfer"]["verified_local_bytes"],
            5 * 1024 * 1024
        );
        assert_eq!(persisted_json["active_transfer"]["transmitted_bytes"], 0);
        assert_eq!(
            persisted_json["active_transfer"]["requires_network_upload"],
            true
        );
        assert_eq!(
            persisted_json["active_transfer"]["credited_initial_round"],
            false
        );
        assert!(
            host.get_sync(LOCAL_STATE_KEY).is_none(),
            "oversized state must delete stale sync copy"
        );
        assert!(host
            .events()
            .iter()
            .any(|(kind, _)| kind == "state_invalidated"));

        // 2. Fresh instance receives now_ms via Contract #6 envelope and hydrates staged manifest HONESTLY (not transferring, 0 bytes credited).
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
        assert_eq!(summary_res["result"]["isTransferring"], false);
        assert_eq!(
            summary_res["result"]["active_transfer"]["status"],
            "staged_for_upload"
        );
        assert_eq!(summary_res["result"]["currentSendingScripture"], "大藏经节选.txt");
        assert_eq!(summary_res["result"]["total_transfer_bytes"], 0);
        assert_eq!(summary_res["result"]["countryList"][0], "JP");

        // 3. Another fresh instance cancels the staged upload manifest cleanly.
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
        assert_eq!(after_stop["result"]["total_transfer_bytes"], 0);

        // 4. Register a 6 MiB binary PDF handle and confirm FULL 6 MiB streaming + real SHA-256 + zero preview.
        let mut big_pdf = vec![0u8; 6 * 1024 * 1024];
        big_pdf[..5].copy_from_slice(b"%PDF-");
        big_pdf[6 * 1024 * 1024 - 4..].copy_from_slice(b"EOF\n");
        let pdf_sha = sha256_hex(&big_pdf);
        host.register_file(
            2,
            MockFileEntry {
                file_name: "金刚经古本.pdf".to_string(),
                mime_type: "application/pdf".to_string(),
                size_bytes: big_pdf.len() as u64,
                sha256: pdf_sha.clone(),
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
        assert_eq!(pdf_inv["result"]["status"], "staged_for_upload");
        assert_eq!(pdf_inv["result"]["fileSizeBytes"], 6 * 1024 * 1024);
        assert_eq!(pdf_inv["result"]["verified_local_bytes"], 6 * 1024 * 1024);
        assert_eq!(pdf_inv["result"]["bytesReadFromHandle"], 6 * 1024 * 1024);
        assert_eq!(pdf_inv["result"]["sha256"], pdf_sha);
        assert_eq!(pdf_inv["result"]["transmitted_bytes"], 0);
        assert_eq!(st5.profile.total_transfer_bytes, 0);
        assert_eq!(
            st5.selected_content.as_ref().map(|c| c.kind.as_str()),
            Some("本机文件")
        );

        // 5. Tampered declared SHA-256 on host handle MUST fail closed.
        host.register_file(
            3,
            MockFileEntry {
                file_name: "tampered.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: 16,
                sha256: "0000000000000000000000000000000000000000000000000000000000000000"
                    .to_string(),
                text_preview: None,
                bytes: b"0123456789abcdef".to_vec(),
            },
        );
        let mut st6 = FabushiClientState::new(1_796_550_005_000.0);
        let (ok_tamper, tamper_inv) = dispatch_app_invoke(
            &mut st6,
            &json!({
                "op": "ai_tool",
                "tool": "dedicate_merit",
                "args": { "_fabushi_files": [{ "handle_id": 3 }] }
            })
            .to_string(),
        );
        assert!(!ok_tamper);
        assert!(tamper_inv["error"]
            .as_str()
            .unwrap_or("")
            .contains("SHA-256"));

        // 6. Large (>1 MiB) host handle with missing or malformed SHA-256 MUST fail closed.
        host.register_file(
            4,
            MockFileEntry {
                file_name: "large_no_sha.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: 2 * 1024 * 1024,
                sha256: String::new(),
                text_preview: None,
                bytes: vec![0x5Au8; 2 * 1024 * 1024],
            },
        );
        let mut st7 = FabushiClientState::new(1_796_550_006_000.0);
        let (ok_missing_sha, missing_inv) = dispatch_app_invoke(
            &mut st7,
            &json!({
                "op": "ai_tool",
                "tool": "dedicate_merit",
                "args": { "_fabushi_files": [{ "handle_id": 4 }] }
            })
            .to_string(),
        );
        assert!(!ok_missing_sha);
        assert!(missing_inv["error"]
            .as_str()
            .unwrap_or("")
            .contains("SHA-256"));

        host.register_file(
            5,
            MockFileEntry {
                file_name: "large_bad_sha.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: 2 * 1024 * 1024,
                sha256: "not-a-valid-hex-digest".to_string(),
                text_preview: None,
                bytes: vec![0xA5u8; 2 * 1024 * 1024],
            },
        );
        let mut st8 = FabushiClientState::new(1_796_550_007_000.0);
        let (ok_bad_sha, bad_inv) = dispatch_app_invoke(
            &mut st8,
            &json!({
                "op": "ai_tool",
                "tool": "dedicate_merit",
                "args": { "_fabushi_files": [{ "handle_id": 5 }] }
            })
            .to_string(),
        );
        assert!(!ok_bad_sha);
        assert!(bad_inv["error"]
            .as_str()
            .unwrap_or("")
            .contains("SHA-256"));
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
        assert_eq!(st.online_global_sending_count, 0);
        assert_eq!(st.online_zen_room_count, 0);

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
        // 2026-12-07T01:25:00Z = 1796606700000 ms (+8h Beijing = 2026-12-07 09:25)
        let now_ms = 1_796_606_700_000.0;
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

        // 3. fabushi_record_practice derives real local date & time (09:25, zero hardcoded 08:00) & persists
        let (_, rec_res) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_record_practice",
                "args": { "sutra": "金刚经", "chant_count": 108, "duration_minutes": 20 }
            })
            .to_string(),
        );
        assert_eq!(rec_res["ok"], true);
        assert_eq!(rec_res["result"]["recorded"], true);
        assert_eq!(rec_res["result"]["record"]["record_date"], "2026-12-07");
        assert_eq!(rec_res["result"]["record"]["local_time"], "09:25");
        assert_eq!(rec_res["result"]["practice_stats"]["total_count"], 108);
        assert_eq!(rec_res["result"]["practice_stats"]["consecutive_days"], 1);
        assert_eq!(rec_res["result"]["summary"]["total_practice_chants"], 108);
        assert!(host.get_sync(LOCAL_STATE_KEY).is_some(), "small state mirrors to sync");

        // Fail-closed when neither now_ms nor record_date is available
        let mut st_no_clock = FabushiClientState::new(0.0);
        let (ok_no_clock, _) = dispatch_app_invoke(
            &mut st_no_clock,
            &json!({
                "op": "ai_tool",
                "tool": "fabushi_record_practice",
                "args": { "sutra": "金刚经", "chant_count": 10 }
            })
            .to_string(),
        );
        assert!(!ok_no_clock);

        // 4. open_zen_room: headless with explicit sutra & chantIncrement > 0, REQUIRES_UI when startSession=true & chantIncrement=0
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

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn headless_streaming_unlimited_file_over_256mib_head_tail_eof_verification() {
        use crate::fabushi_host_ffi::{MockFileEntry, MockHostGuard};

        let host = MockHostGuard::new();
        let ten_gb: u64 = 10 * 1024 * 1024 * 1024;
        let valid_sha = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

        // 1. Valid 10 GiB audio archive with native SHA-256 succeeds in O(1) host reads.
        host.register_sparse_file(
            10,
            MockFileEntry {
                file_name: "法音全集_10GB.mp3".to_string(),
                mime_type: "audio/mpeg".to_string(),
                size_bytes: ten_gb,
                sha256: valid_sha.to_string(),
                text_preview: None,
                bytes: b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec(),
            },
            ten_gb,
        );
        let mut st = FabushiClientState::new(1_796_600_000_000.0);
        let (ok_10gb, inv_10gb) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "dharma.start_broadcast",
                "args": {
                    "_fabushi_files": [{
                        "handle_id": 10,
                        "file_name": "法音全集_10GB.mp3",
                        "mime_type": "audio/mpeg",
                        "size_bytes": ten_gb,
                        "sha256": valid_sha,
                        "encoding": "host_handle",
                        "streaming_handle_available": true
                    }],
                    "targetCountry": "CN"
                }
            })
            .to_string(),
        );
        assert!(ok_10gb, "10 GiB host file handle must succeed: {inv_10gb}");
        assert_eq!(inv_10gb["ok"], true);
        assert_eq!(inv_10gb["result"]["file_size_bytes"], ten_gb);
        assert_eq!(inv_10gb["result"]["verified_local_bytes"], ten_gb);
        assert!(
            host.bytes_read_total() <= 256 * 1024,
            "10 GiB probe must stay O(1) in fuel/bytes, read {}",
            host.bytes_read_total()
        );

        // 2. Truncated >256 MiB file (actual < declared) MUST fail closed on tail probe.
        host.register_sparse_file(
            11,
            MockFileEntry {
                file_name: "truncated.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: ten_gb,
                sha256: valid_sha.to_string(),
                text_preview: None,
                bytes: vec![0x42; 64],
            },
            ten_gb - 1,
        );
        let (ok_trunc, _) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "dharma.start_broadcast",
                "args": {
                    "_fabushi_files": [{
                        "handle_id": 11,
                        "file_name": "truncated.bin",
                        "mime_type": "application/octet-stream",
                        "size_bytes": ten_gb,
                        "sha256": valid_sha,
                        "encoding": "host_handle",
                        "streaming_handle_available": true
                    }],
                    "targetCountry": "CN"
                }
            })
            .to_string(),
        );
        assert!(!ok_trunc, "truncated >256 MiB handle must fail closed");

        // 3. Grown >256 MiB file (actual > declared) MUST fail closed on EOF probe.
        host.register_sparse_file(
            12,
            MockFileEntry {
                file_name: "grown.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: ten_gb,
                sha256: valid_sha.to_string(),
                text_preview: None,
                bytes: vec![0x42; 64],
            },
            ten_gb + 1,
        );
        let (ok_grown, _) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "dharma.start_broadcast",
                "args": {
                    "_fabushi_files": [{
                        "handle_id": 12,
                        "file_name": "grown.bin",
                        "mime_type": "application/octet-stream",
                        "size_bytes": ten_gb,
                        "sha256": valid_sha,
                        "encoding": "host_handle",
                        "streaming_handle_available": true
                    }],
                    "targetCountry": "CN"
                }
            })
            .to_string(),
        );
        assert!(!ok_grown, "grown >256 MiB handle must fail closed");

        // 4. Missing SHA-256 on >256 MiB file MUST fail closed.
        host.register_sparse_file(
            13,
            MockFileEntry {
                file_name: "nosha.bin".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size_bytes: ten_gb,
                sha256: String::new(),
                text_preview: None,
                bytes: vec![0x42; 64],
            },
            ten_gb,
        );
        let (ok_nosha, _) = dispatch_app_invoke(
            &mut st,
            &json!({
                "op": "ai_tool",
                "tool": "dharma.start_broadcast",
                "args": {
                    "_fabushi_files": [{
                        "handle_id": 13,
                        "file_name": "nosha.bin",
                        "mime_type": "application/octet-stream",
                        "size_bytes": ten_gb,
                        "sha256": "",
                        "encoding": "host_handle",
                        "streaming_handle_available": true
                    }],
                    "targetCountry": "CN"
                }
            })
            .to_string(),
        );
        assert!(!ok_nosha, ">256 MiB handle without SHA-256 must fail closed");
    }
}

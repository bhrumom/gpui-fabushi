//! `fabushi.host.v1` tool execution, slash commands, L1 declarative UI projection,
//! and Local-First storage serialization for Global Dharma & Zen Room (`com.fabushi.global-dharma`).

use fabushi_miniapp::state::{
    AppTab, FabushiClientState, HttpResponsePayload, LockedPractice, PracticeRecordDto,
    PracticeStatsDto, UiCommand, UserProfileDto, ViewModelSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const APP_ID: &str = "com.fabushi.global-dharma";
pub const HOST_PROTOCOL_V1: &str = "fabushi.host.v1";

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfflineStorageSnapshot {
    pub schema_version: u32,
    pub profile: UserProfileDto,
    pub locked_practice: Option<LockedPractice>,
    pub practice_records: Vec<PracticeRecordDto>,
    pub practice_stats: PracticeStatsDto,
    pub country_list: Vec<String>,
    pub is_looping: bool,
    pub is_field_energy_mode: bool,
    pub is_local_loopback_enabled: bool,
    pub unlocked_achievement_ids: Vec<String>,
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
        "isTransferring": vm.is_transferring,
        "currentSendingScripture": vm.current_sending_scripture,
        "currentSendingCountry": vm.current_sending_country,
        "globalSentCount": vm.global_sent_count,
        "globalDataSentFormatted": vm.global_data_sent_formatted,
        "regionSummary": vm.region_summary,
        "countryList": vm.country_list,
        "isLooping": vm.is_looping,
        "loopCount": vm.loop_count,
        "isInSession": vm.is_in_session,
        "chantCount": vm.chant_count,
        "todayChants": vm.practice_stats.today_count,
        "totalChants": vm.practice_stats.total_count,
        "consecutiveDays": vm.practice_stats.consecutive_days,
        "lockedPractice": vm.locked_practice.as_ref().map(|p| p.title.clone()),
        "unlockedAchievements": vm.achievements.iter().filter(|a| a.unlocked).count(),
        "totalAchievements": vm.achievements.len(),
        "statusText": status_text
    })
}

pub fn list_flagship_tools_json() -> Value {
    json!({
        "appId": APP_ID,
        "protocol": HOST_PROTOCOL_V1,
        "tools": [
            {
                "name": "dedicate_merit",
                "description": "向全球或指定国家/地区节点发起经典、法宝包或任意自定义经文的法布施与持续循环回向",
                "riskLevel": "low",
                "requiresApproval": false
            },
            {
                "name": "stop_dharma",
                "description": "停止当前正在进行的全球法布施单轮或循环发送任务并结算功德回执",
                "riskLevel": "low",
                "requiresApproval": false
            },
            {
                "name": "select_country",
                "description": "在 249+ 全球国家与地区节点中选择目标国家代码或 ALL",
                "riskLevel": "low",
                "requiresApproval": false
            },
            {
                "name": "open_zen_room",
                "description": "切换至净心禅室，可选开启共修计时、绕佛或念诵计数",
                "riskLevel": "low",
                "requiresApproval": false
            },
            {
                "name": "get_offering_summary",
                "description": "读取今日法布施累计字节、覆盖国家数、循环轮次、禅室念诵遍数与成就",
                "riskLevel": "low",
                "requiresApproval": false
            }
        ]
    })
}

fn clean_sutra_name(raw: &str) -> String {
    raw.replace(['《', '》', ' '], "").trim().to_string()
}

fn resolve_sutra_title(state: &FabushiClientState, raw: &str) -> String {
    let cleaned = clean_sutra_name(raw);
    if cleaned.is_empty() {
        return "心经".to_string();
    }
    let vm = state.snapshot();
    for s in &vm.sutras {
        if s.title == cleaned || s.title.contains(&cleaned) || cleaned.contains(&s.title) {
            return s.title.clone();
        }
    }
    cleaned
}

fn resolve_package_key(state: &FabushiClientState, raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = clean_sutra_name(trimmed).to_ascii_lowercase();
    let vm = state.snapshot();
    vm.dharma_packages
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

fn select_country_code(state: &mut FabushiClientState, raw_code: &str) -> String {
    let code = raw_code.trim().to_ascii_uppercase();
    if code.is_empty() || code == "ALL" || code == "GLOBAL" {
        state.dispatch(UiCommand::ToggleRegionAll { selected: true });
        "ALL".to_string()
    } else {
        state.dispatch(UiCommand::ApplyRegionSelection {
            country_codes: vec![code.clone()],
            field_energy: state.is_field_energy_mode,
            local_loopback: state.is_local_loopback_enabled,
        });
        code
    }
}

pub fn invoke_tool(
    state: &mut FabushiClientState,
    req: ToolInvocationRequest,
) -> Result<Value, String> {
    let args = req.args;
    match req.tool.as_str() {
        "get_offering_summary" | "fabushi_get_status" => Ok(build_offering_summary(&state.snapshot())),
        "select_country" => {
            let raw = args
                .get("countryCode")
                .or_else(|| args.get("country_code"))
                .or_else(|| args.get("code"))
                .and_then(|v| v.as_str())
                .unwrap_or("ALL");
            let selected = select_country_code(state, raw);
            if let Some(fe) = args
                .get("fieldEnergy")
                .or_else(|| args.get("field_energy"))
                .and_then(|v| v.as_bool())
            {
                state.dispatch(UiCommand::SetFieldEnergyMode { enabled: fe });
            }
            if let Some(lb) = args
                .get("localLoopback")
                .or_else(|| args.get("local_loopback"))
                .and_then(|v| v.as_bool())
            {
                state.dispatch(UiCommand::SetLocalLoopbackEnabled { enabled: lb });
            }
            let vm = state.snapshot();
            Ok(json!({
                "selectedCode": selected,
                "regionSummary": vm.region_summary,
                "countryList": vm.country_list,
                "summary": build_offering_summary(&vm)
            }))
        }
        "dedicate_merit" | "fabushi_send_dharma" => {
            state.dispatch(UiCommand::SelectTab { tab: AppTab::Home });
            state.dispatch(UiCommand::ActivateDharmaMode);
            state.dispatch(UiCommand::SetComposerText {
                text: String::new(),
            });
            state.dispatch(UiCommand::ClearSelectedContent);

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

            let content_label = if let Some(pkg_q) = pkg_raw {
                let (key, display_name) = resolve_package_key(state, pkg_q)
                    .ok_or_else(|| format!("未找到 R2 法宝包「{pkg_q}」"))?;
                state.dispatch(UiCommand::SelectDharmaPackage { key });
                display_name
            } else if let Some(custom_text) = custom_text_raw {
                let title = derive_custom_title(custom_title_raw, sutra_raw, custom_text);
                let byte_len = custom_text.len() as u64;
                state.dispatch(UiCommand::AttachCustomFile {
                    name: title.clone(),
                    size_bytes: byte_len,
                    preview_text: Some(cap_preview_chars(custom_text, 4096)),
                });
                title
            } else {
                let sutra = resolve_sutra_title(state, sutra_raw.unwrap_or("心经"));
                state.dispatch(UiCommand::SelectDharmaSutra {
                    title: sutra.clone(),
                });
                if state.selected_content.is_none() {
                    return Err(format!("未找到内置经典「{sutra}」，请改用 customText + customTitle 发送自定义经文"));
                }
                sutra
            };

            let target_code = if let Some(code) = args
                .get("targetCountry")
                .or_else(|| args.get("target_country"))
                .and_then(|v| v.as_str())
            {
                select_country_code(state, code)
            } else if state.country_list.is_empty() {
                select_country_code(state, "ALL")
            } else {
                state.country_list.join(",")
            };
            if let Some(looping) = args.get("looping").and_then(|v| v.as_bool()) {
                if state.is_looping != looping {
                    state.dispatch(UiCommand::ToggleLooping);
                }
            }
            if custom_text_raw.is_none() {
                if let Some(note) = args.get("note").and_then(|v| v.as_str()) {
                    if !note.trim().is_empty() && state.selected_content.is_none() {
                        state.dispatch(UiCommand::SetComposerText {
                            text: note.trim().to_string(),
                        });
                    }
                }
            }
            state.dispatch(UiCommand::SubmitComposer);
            let vm = state.snapshot();
            let summary = build_offering_summary(&vm);
            Ok(json!({
                "dispatched": vm.is_transferring,
                "sutra": content_label,
                "targetCountry": target_code,
                "looping": vm.is_looping,
                "globalSentCount": vm.global_sent_count,
                "statusText": summary["statusText"],
                "summary": summary
            }))
        }
        "stop_dharma" | "fabushi_stop_dharma" => {
            let was_transferring = state.is_transferring;
            let completed_rounds = state.loop_count;
            state.dispatch(UiCommand::StopTransfer);
            let vm = state.snapshot();
            let summary = build_offering_summary(&vm);
            Ok(json!({
                "stopped": was_transferring,
                "completedRounds": completed_rounds,
                "statusText": summary["statusText"],
                "summary": summary
            }))
        }
        "open_zen_room" => {
            state.dispatch(UiCommand::SelectTab {
                tab: AppTab::ZenRoom,
            });
            if let Some(sutra_raw) = args.get("sutra").and_then(|v| v.as_str()) {
                let sutra = resolve_sutra_title(state, sutra_raw);
                if state.locked_practice.is_none() {
                    state.dispatch(UiCommand::SelectAndLockPractice {
                        title: sutra.clone(),
                    });
                } else {
                    state.dispatch(UiCommand::OpenSutraReader {
                        open: true,
                        title: Some(sutra),
                    });
                }
            }
            if args
                .get("startSession")
                .or_else(|| args.get("start_session"))
                .and_then(|v| v.as_bool())
                == Some(true)
                && !state.is_in_session
            {
                if state.locked_practice.is_none() {
                    state.dispatch(UiCommand::SelectAndLockPractice {
                        title: "心经".to_string(),
                    });
                }
                state.dispatch(UiCommand::StartPracticeSession);
            }
            if let Some(circ) = args.get("circumambulate").and_then(|v| v.as_bool()) {
                if state.is_circumambulating != circ {
                    state.dispatch(UiCommand::ToggleCircumambulation);
                }
            }
            if let Some(inc) = args
                .get("chantIncrement")
                .or_else(|| args.get("chant_increment"))
                .and_then(|v| v.as_u64())
            {
                let steps = inc.min(1080);
                if steps > 0 && !state.is_in_session {
                    if state.locked_practice.is_none() {
                        state.dispatch(UiCommand::SelectAndLockPractice {
                            title: "心经".to_string(),
                        });
                    }
                    state.dispatch(UiCommand::StartPracticeSession);
                }
                for _ in 0..steps {
                    state.dispatch(UiCommand::IncrementChant);
                }
            }
            let vm = state.snapshot();
            Ok(json!({
                "activeTab": "zen_room",
                "isInSession": vm.is_in_session,
                "chantCount": vm.chant_count,
                "lockedPractice": vm.locked_practice.as_ref().map(|p| p.title.clone()),
                "summary": build_offering_summary(&vm)
            }))
        }
        "fabushi_switch_tab" => {
            let tab = match args
                .get("tab")
                .and_then(|v| v.as_str())
                .unwrap_or("home")
                .to_ascii_lowercase()
                .as_str()
            {
                "zen_room" | "zen" | "practice" => AppTab::ZenRoom,
                "profile" | "me" | "discover" => AppTab::Profile,
                _ => AppTab::Home,
            };
            state.dispatch(UiCommand::SelectTab { tab });
            Ok(build_offering_summary(&state.snapshot()))
        }
        "fabushi_record_practice" => {
            let sutra = args
                .get("sutra")
                .and_then(|v| v.as_str())
                .map(|s| resolve_sutra_title(state, s))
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
                .unwrap_or("AI WebMCP 共修记录")
                .to_string();
            state.dispatch(UiCommand::AddPracticeRecord {
                sutra_name: sutra,
                chant_count,
                duration_minutes,
                record_date: "2026-12-06".to_string(),
                local_time: "08:00".to_string(),
                notes: Some(note),
            });
            Ok(build_offering_summary(&state.snapshot()))
        }
        other => Err(format!("unknown tool '{other}'")),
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
                    json!({ "startSession": true, "chantIncrement": n })
                }
                "summary" | "stats" => json!({ "startSession": false }),
                _ => json!({ "startSession": true }),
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
    }
}

pub fn hydrate_storage_state(
    state: &mut FabushiClientState,
    snap: OfflineStorageSnapshot,
) -> fabushi_miniapp::state::DispatchResult {
    state.country_list = if snap.country_list.is_empty() {
        vec!["ALL".to_string()]
    } else {
        snap.country_list
    };
    state.is_looping = snap.is_looping;
    state.is_field_energy_mode = snap.is_field_energy_mode;
    state.is_local_loopback_enabled = snap.is_local_loopback_enabled;
    state.apply_http_effect(HttpResponsePayload::Bootstrap {
        profile: snap.profile,
        locked_practice: snap.locked_practice,
        leaderboard: Vec::new(),
        practice_leaderboard: Vec::new(),
        practice_records: snap.practice_records,
        practice_stats: snap.practice_stats,
        unlocked_achievement_ids: snap.unlocked_achievement_ids,
        online_global_sending_count: 1,
        online_zen_room_count: 1,
    })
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
}

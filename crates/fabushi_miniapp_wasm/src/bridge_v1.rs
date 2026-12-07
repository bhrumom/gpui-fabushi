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
                "description": "向全球或指定国家/地区节点发起经典、法宝包、本机/自定义文件（filePath/fileName+fileText/fileBase64）或任意自定义经文的法布施与持续循环回向",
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

const MAX_FILE_PREVIEW_BYTES: usize = 65_536;

#[derive(Debug, Clone)]
struct BridgeFilePayload {
    file_name: String,
    mime_type: String,
    size_bytes: u64,
    sha256: Option<String>,
    preview_text: Option<String>,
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
            let file_payload = resolve_bridge_file_payload(&args)?;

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

            let (content_label, content_kind, bytes_size): (String, &'static str, u64) =
                if let Some(ref file) = file_payload {
                    state.dispatch(UiCommand::AttachCustomFile {
                        name: file.file_name.clone(),
                        size_bytes: file.size_bytes,
                        preview_text: file.preview_text.clone(),
                    });
                    (file.file_name.clone(), "本机文件", file.size_bytes)
                } else if let Some(pkg_q) = pkg_raw {
                    let (key, display_name) = resolve_package_key(state, pkg_q)
                        .ok_or_else(|| format!("未找到 R2 法宝包「{pkg_q}」"))?;
                    state.dispatch(UiCommand::SelectDharmaPackage { key });
                    let sz = state
                        .selected_content
                        .as_ref()
                        .map(|c| c.size_bytes)
                        .unwrap_or(0);
                    (display_name, "素材文件", sz)
                } else if let Some(custom_text) = custom_text_raw {
                    let title = derive_custom_title(custom_title_raw, sutra_raw, custom_text);
                    let byte_len = custom_text.len() as u64;
                    state.dispatch(UiCommand::AttachCustomFile {
                        name: title.clone(),
                        size_bytes: byte_len,
                        preview_text: Some(cap_preview_chars(custom_text, 4096)),
                    });
                    (title, "佛典经文", byte_len)
                } else {
                    let sutra = resolve_sutra_title(state, sutra_raw.unwrap_or("心经"));
                    state.dispatch(UiCommand::SelectDharmaSutra {
                        title: sutra.clone(),
                    });
                    if state.selected_content.is_none() {
                        return Err(format!(
                            "未找到内置经典「{sutra}」，请改用 customText + customTitle 发送自定义经文或通过 filePath/fileName 发送文件"
                        ));
                    }
                    let sz = state
                        .selected_content
                        .as_ref()
                        .map(|c| c.size_bytes)
                        .unwrap_or(0);
                    (sutra, "佛典经文", sz)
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
            if file_payload.is_none() && custom_text_raw.is_none() {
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
                "bytesSize": bytes_size,
                "bytes_size": bytes_size,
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
}

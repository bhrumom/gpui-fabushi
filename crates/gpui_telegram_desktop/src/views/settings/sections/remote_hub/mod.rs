//! Modular Fabushi Remote Hub UI components and pure formatting/layout helpers.

pub(crate) mod ai_mcp_hub;
pub(crate) mod cloud_form;
pub(crate) mod device_acl;
pub(crate) mod device_cards_offline;
pub(crate) mod device_cards_online;
pub(crate) mod device_detail;
pub(crate) mod devices_grid;
pub(crate) mod embedded_settings;
pub(crate) mod header;
pub(crate) mod input_state;
pub(crate) mod remote_assist;
pub(crate) mod sidebar;
pub(crate) mod this_device_strip;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::{
    ComputerNodeDto, ComputerNodeKind, ComputerRunPolicy, TailnetPeerLiveState,
};

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

/// Filter tabs for the My Devices hub view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteDeviceFilter {
    #[default]
    All,
    Online,
    Cloud,
}

/// Computes the responsive multi-column card count for the Remote Hub content pane
/// so cards fill 100% of available width with zero right-side dead void.
pub fn compute_grid_columns(available_content_width_px: f32) -> usize {
    if !available_content_width_px.is_finite() || available_content_width_px < 660.0 {
        1
    } else if available_content_width_px < 1080.0 {
        2
    } else {
        3
    }
}

/// Returns an accurate localized description for the currently active `ComputerRunPolicy`.
pub fn policy_description(policy: ComputerRunPolicy, lang: &str) -> &'static str {
    match policy {
        ComputerRunPolicy::AskEveryTime => tr_str(
            lang,
            "每次执行敏感命令、远程控制或修改文件前，本机都会弹出审批通知征求你的同意。",
            "Prompts for explicit one-time approval on this computer before running commands or edits.",
        ),
        ComputerRunPolicy::AllowReadOnly => tr_str(
            lang,
            "允许已授权设备与 AI 直接读取屏幕、目录和文件，写入或执行命令仍需每次审批。",
            "Allows authorized devices and AI read-only screen/file inspection; writes and commands still ask.",
        ),
        ComputerRunPolicy::AlwaysAllowAuthorized => tr_str(
            lang,
            "已授权的同账号设备与 AI Bot 可直接无人值守连接并执行操作（随时可一键断开）。",
            "Authorized account devices and AI Bots can connect and execute unattended (disconnect anytime).",
        ),
        ComputerRunPolicy::Disabled => tr_str(
            lang,
            "已暂停此设备的远程控制与 AI 自动化访问，拒绝所有传入请求。",
            "Remote control and AI automation are disabled on this computer; all incoming requests are blocked.",
        ),
    }
}

/// Smartly extracts `(9-digit assist_id, optional access_code)` from pasted invite strings such as:
/// - `"Fabushi 远程协助设备码: 482 910 375  验证码: 123456"`
/// - `"Fabushi Remote Assist ID: 482 910 375\nCode: Xy99Ab12"`
/// - `"482 910 375"`
pub fn parse_assist_invite_paste(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Look for a 9-digit sequence (optionally separated by spaces or dashes like "482 910 375").
    let chars: Vec<char> = trimmed.chars().collect();
    let mut best_id: Option<(String, usize)> = None;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let mut digits = String::with_capacity(12);
            let mut j = i;
            let mut end_idx = i;
            while j < chars.len() && digits.len() < 10 {
                let c = chars[j];
                if c.is_ascii_digit() {
                    digits.push(c);
                    end_idx = j + 1;
                    j += 1;
                } else if (c == ' ' || c == '-') && !digits.is_empty() && digits.len() < 9 {
                    j += 1;
                } else {
                    break;
                }
            }
            if digits.len() == 9 {
                // Ensure it is not immediately preceded by another digit.
                let preceded_by_digit = i > 0 && chars[i - 1].is_ascii_digit();
                let followed_by_digit = end_idx < chars.len() && chars[end_idx].is_ascii_digit();
                if !preceded_by_digit && !followed_by_digit {
                    best_id = Some((digits, end_idx));
                    break;
                }
            }
            i = end_idx.max(i + 1);
        } else {
            i += 1;
        }
    }

    let (assist_id, id_end_char_idx) = best_id?;
    let rest: String = chars[id_end_char_idx..].iter().collect();

    // Try explicit labeled code markers first ("验证码:", "Code:", "密码:", "PIN:").
    let mut extracted_code: Option<String> = None;
    let rest_lower = rest.to_ascii_lowercase();
    for marker in ["验证码", "access code", "code", "密码", "pin"] {
        if let Some(pos) = rest_lower.find(marker) {
            let after = &rest[pos + marker.len()..];
            let token: String = after
                .trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '：' || c == '=')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if token.len() >= 4 && token.len() <= 16 {
                extracted_code = Some(token);
                break;
            }
        }
    }

    // Fallback: if remaining text has a standalone 6-16 char alphanumeric token, capture it.
    if extracted_code.is_none() {
        for word in rest.split_whitespace() {
            let clean = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if (6..=16).contains(&clean.len())
                && clean.bytes().all(|b| b.is_ascii_alphanumeric())
                && clean != assist_id
            {
                extracted_code = Some(clean.to_string());
                break;
            }
        }
    }

    Some((assist_id, extracted_code))
}

/// Formats a live expiry countdown for a temporary Remote Assist code.
pub fn format_assist_expiry_countdown(expires_at_ms: i64, now_ms: i64, lang: &str) -> String {
    let remaining_ms = expires_at_ms.saturating_sub(now_ms);
    if remaining_ms <= 0 {
        return tr_str(lang, "已过期，请刷新", "Expired — refresh").to_string();
    }
    let total_secs = remaining_ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        if lang.starts_with("zh") {
            format!("有效 {hours}:{mins:02}:{secs:02}")
        } else {
            format!("Valid {hours}:{mins:02}:{secs:02}")
        }
    } else if lang.starts_with("zh") {
        format!("有效 {mins:02}:{secs:02}")
    } else {
        format!("Valid {mins:02}:{secs:02}")
    }
}

/// Formats a human-readable relative "Last seen" badge for offline devices.
pub fn format_last_seen_relative(last_seen_ms: i64, now_ms: i64, lang: &str) -> String {
    if last_seen_ms <= 0 || now_ms <= last_seen_ms {
        return tr_str(lang, "离线", "Offline").to_string();
    }
    let elapsed_secs = (now_ms - last_seen_ms) / 1000;
    if elapsed_secs < 90 {
        return tr_str(lang, "离线 · 刚刚", "Offline · just now").to_string();
    }
    let mins = elapsed_secs / 60;
    if mins < 60 {
        return if lang.starts_with("zh") {
            format!("离线 · {mins} 分钟前")
        } else {
            format!("Offline · {mins}m ago")
        };
    }
    let hours = mins / 60;
    if hours < 24 {
        return if lang.starts_with("zh") {
            format!("离线 · {hours} 小时前")
        } else {
            format!("Offline · {hours}h ago")
        };
    }
    let days = hours / 24;
    if lang.starts_with("zh") {
        format!("离线 · {days} 天前")
    } else {
        format!("Offline · {days}d ago")
    }
}

/// Resolves the best displayable Tailnet IP for a computer node.
pub fn resolve_node_tailnet_ip(
    node: &ComputerNodeDto,
    peer: Option<&TailnetPeerLiveState>,
) -> Option<String> {
    if let Some(p) = peer {
        let ip = p.tailnet_ip.trim();
        if !ip.is_empty() {
            return Some(ip.to_string());
        }
    }
    if let Some(ip) = node
        .tailnet_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(ip.to_string());
    }
    node.host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.starts_with("100."))
        .map(str::to_string)
}

/// Resolves compact OS short label for card pills and host strips.
pub fn node_os_short_label(node: &ComputerNodeDto, is_local: bool, lang: &str) -> &'static str {
    let os_lower = node.os_name.to_ascii_lowercase();
    if node.kind == ComputerNodeKind::LocalVm {
        if os_lower.contains("mac") || os_lower.contains("darwin") {
            "macOS VM"
        } else if os_lower.contains("win") {
            "Windows VM"
        } else if os_lower.contains("ubuntu")
            || os_lower.contains("debian")
            || os_lower.contains("linux")
        {
            "Linux VM"
        } else {
            tr_str(lang, "本地 VM", "Local VM")
        }
    } else if !is_local {
        if os_lower.contains("ubuntu") || os_lower.contains("debian") || os_lower.contains("linux") {
            "Linux Cloud"
        } else if os_lower.contains("win") {
            "Windows Cloud"
        } else if os_lower.contains("mac") || os_lower.contains("darwin") {
            "macOS Cloud"
        } else {
            tr_str(lang, "云电脑", "Cloud PC")
        }
    } else if os_lower.contains("mac") || os_lower.contains("darwin") {
        "macOS"
    } else if os_lower.contains("win") {
        "Windows"
    } else if os_lower.contains("linux") {
        "Linux"
    } else {
        "Desktop"
    }
}

/// Renders a crisp semantic pill toggle switch respecting Dark & Light palettes.
pub fn render_toggle_pill(active: bool, pal: TdesktopThemePalette) -> Div {
    let off_bg = if pal.mode.is_dark() {
        0x3A3F4B
    } else {
        0xCBD5E1
    };
    div()
        .w(px(34.0))
        .h(px(19.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(if active { pal.success } else { off_bg }))
        .p(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .when(active, |el| el.justify_end())
        .child(
            div()
                .w(px(15.0))
                .h(px(15.0))
                .rounded_full()
                .bg(rgb(0xFFFFFF)),
        )
}

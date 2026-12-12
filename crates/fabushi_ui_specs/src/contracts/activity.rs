//! Pure-Rust two-level Activity UI contracts (topic summary list -> chronological step timeline).
//!
//! Zero GPUI dependency so Desktop, CLI, and automated tests share identical filtering,
//! status semantics, icon classification, timestamp formatting, and clipboard export rules.

/// Interactive filter category for the Activity topic list header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ActivityFilterKind {
    #[default]
    All,
    Active,
    NeedsInput,
    Completed,
    Failed,
}

impl ActivityFilterKind {
    pub const ALL_VARIANTS: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::NeedsInput,
        Self::Completed,
        Self::Failed,
    ];

    pub const fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::All, true) => "全部",
            (Self::All, false) => "All",
            (Self::Active, true) => "进行中",
            (Self::Active, false) => "Active",
            (Self::NeedsInput, true) => "需要输入",
            (Self::NeedsInput, false) => "Needs input",
            (Self::Completed, true) => "已完成",
            (Self::Completed, false) => "Completed",
            (Self::Failed, true) => "失败",
            (Self::Failed, false) => "Failed",
        }
    }

    pub fn matches_status(self, raw_status: &str) -> bool {
        let tone = classify_activity_status_tone(raw_status);
        match self {
            Self::All => true,
            Self::Active => tone == ActivityStatusTone::Active,
            Self::NeedsInput => tone == ActivityStatusTone::NeedsInput,
            Self::Completed => tone == ActivityStatusTone::Completed,
            Self::Failed => tone == ActivityStatusTone::Failed,
        }
    }
}

/// Visual tone for an activity topic or step status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityStatusTone {
    Completed,
    Active,
    NeedsInput,
    Failed,
}

/// Semantic icon category for an activity topic thumbnail card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityTopicIconKind {
    Browser,
    Terminal,
    Workflow,
    Routine,
    Memory,
    Skill,
    Checkpoint,
    Computer,
    Document,
    General,
}

/// Normalizes raw activity status text into a canonical visual tone.
pub fn classify_activity_status_tone(raw_status: &str) -> ActivityStatusTone {
    let status = raw_status.trim().to_ascii_lowercase();
    if matches!(
        status.as_str(),
        "failed" | "error" | "unavailable" | "rejected" | "timeout" | "timed_out"
    ) || status.contains("fail")
        || status.contains("error")
        || status.contains("unavailable")
        || status.contains("reject")
    {
        return ActivityStatusTone::Failed;
    }

    if matches!(
        status.as_str(),
        "paused" | "paused_for_approval" | "paused_for_takeover" | "approval" | "needs_input"
    ) || status.contains("paused")
        || status.contains("approval")
        || status.contains("takeover")
        || status.contains("input")
    {
        return ActivityStatusTone::NeedsInput;
    }

    if matches!(
        status.as_str(),
        "running" | "queued" | "in_progress" | "pending" | "tracking" | "sleeping" | "waiting"
    ) || status.contains("running")
        || status.contains("progress")
        || status.contains("track")
        || status.contains("queue")
    {
        return ActivityStatusTone::Active;
    }

    ActivityStatusTone::Completed
}

/// Returns `(tone, localized_label)` for an activity topic status prefix (e.g. `已完成`, `正在跟踪`, `需要输入`, `失败`).
pub fn classify_activity_topic_status(
    raw_status: &str,
    is_zh: bool,
    multi_step_active: bool,
) -> (ActivityStatusTone, &'static str) {
    let tone = classify_activity_status_tone(raw_status);
    let label = match (tone, is_zh) {
        (ActivityStatusTone::NeedsInput, true) => "需要输入",
        (ActivityStatusTone::NeedsInput, false) => "Needs input",
        (ActivityStatusTone::Active, true) => {
            if multi_step_active {
                "正在跟踪"
            } else {
                "进行中"
            }
        }
        (ActivityStatusTone::Active, false) => {
            if multi_step_active {
                "Tracking"
            } else {
                "In progress"
            }
        }
        (ActivityStatusTone::Failed, true) => "失败",
        (ActivityStatusTone::Failed, false) => "Failed",
        (ActivityStatusTone::Completed, true) => "已完成",
        (ActivityStatusTone::Completed, false) => "Completed",
    };
    (tone, label)
}

/// Classifies the best rounded-square thumbnail icon for an activity topic based on its kind, title, summary, and step cues.
pub fn classify_activity_topic_icon(
    kind: &str,
    title: &str,
    summary: &str,
    source_ref: Option<&str>,
) -> ActivityTopicIconKind {
    let kind_low = kind.trim().to_ascii_lowercase();
    match kind_low.as_str() {
        "workflow" => return ActivityTopicIconKind::Workflow,
        "routine" => return ActivityTopicIconKind::Routine,
        "memory" => return ActivityTopicIconKind::Memory,
        "skill" => return ActivityTopicIconKind::Skill,
        "checkpoint" => return ActivityTopicIconKind::Checkpoint,
        _ => {}
    }

    let combined = format!(
        "{} {} {}",
        title.to_ascii_lowercase(),
        summary.to_ascii_lowercase(),
        source_ref.unwrap_or("").to_ascii_lowercase()
    );
    if combined.contains("browser")
        || combined.contains("http")
        || combined.contains("web")
        || combined.contains("chrome")
        || combined.contains("url")
        || combined.contains("网页")
        || combined.contains("浏览器")
        || combined.contains("搜索")
    {
        ActivityTopicIconKind::Browser
    } else if combined.contains("computer")
        || combined.contains("window")
        || combined.contains("screen")
        || combined.contains("osascript")
        || combined.contains("desktop")
        || combined.contains("桌面")
        || combined.contains("窗口")
        || combined.contains("实机")
    {
        ActivityTopicIconKind::Computer
    } else if combined.contains("bash")
        || combined.contains("shell")
        || combined.contains("terminal")
        || combined.contains("git")
        || combined.contains("github")
        || combined.contains("cargo")
        || combined.contains("code")
        || combined.contains("脚本")
        || combined.contains("终端")
        || combined.contains("命令")
    {
        ActivityTopicIconKind::Terminal
    } else if combined.contains("file")
        || combined.contains("read_")
        || combined.contains("write_")
        || combined.contains("doc")
        || combined.contains("pdf")
        || combined.contains("文章")
        || combined.contains("文档")
        || combined.contains("经文")
    {
        ActivityTopicIconKind::Document
    } else {
        ActivityTopicIconKind::General
    }
}

const EN_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn month_abbrev(month: u32) -> &'static str {
    month
        .checked_sub(1)
        .and_then(|idx| EN_MONTHS.get(idx as usize))
        .copied()
        .unwrap_or("Jan")
}

/// Formats a local `(year, month, day)` bucket label (`今天` / `昨天` / `12月10日`).
pub fn format_activity_day_bucket_ymd(
    dt_ymd: (i32, u32, u32),
    today_ymd: (i32, u32, u32),
    yesterday_ymd: Option<(i32, u32, u32)>,
    is_zh: bool,
) -> String {
    if dt_ymd == today_ymd {
        return if is_zh { "今天" } else { "Today" }.to_string();
    }
    if yesterday_ymd == Some(dt_ymd) {
        return if is_zh { "昨天" } else { "Yesterday" }.to_string();
    }
    if is_zh {
        format!("{}月{}日", dt_ymd.1, dt_ymd.2)
    } else {
        format!("{} {}", month_abbrev(dt_ymd.1), dt_ymd.2)
    }
}

/// Formats a chronological timeline step timestamp: includes the date on the first step
/// or whenever the calendar date changes (`12月12日 18:35`), and compact `HH:MM` (`18:42`)
/// for subsequent steps on the same day.
pub fn format_activity_step_timestamp_parts(
    ymd: (i32, u32, u32),
    hour: u32,
    minute: u32,
    prev_ymd: Option<(i32, u32, u32)>,
    is_zh: bool,
) -> String {
    if prev_ymd == Some(ymd) {
        format!("{hour:02}:{minute:02}")
    } else if is_zh {
        format!("{}月{}日 {:02}:{:02}", ymd.1, ymd.2, hour, minute)
    } else {
        format!("{} {}, {:02}:{:02}", month_abbrev(ymd.1), ymd.2, hour, minute)
    }
}

/// Truncates a summary line cleanly to at most `max_chars` Unicode scalar values, appending `…` if cut.
pub fn truncate_activity_preview(raw: &str, max_chars: usize) -> String {
    let cleaned = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut chars = cleaned.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", prefix.trim_end())
    } else {
        prefix
    }
}

/// Formats an activity topic and its chronological progress timeline into clean copyable text.
pub fn format_activity_topic_clipboard_text(
    title: &str,
    status_label: &str,
    summary: &str,
    steps: &[(String, String, String, String)],
    is_zh: bool,
) -> String {
    let mut out = String::new();
    out.push_str(title.trim());
    if !status_label.trim().is_empty() {
        out.push_str(" [");
        out.push_str(status_label.trim());
        out.push(']');
    }
    if !summary.trim().is_empty() {
        out.push('\n');
        out.push_str(summary.trim());
    }
    if !steps.is_empty() {
        out.push_str(if is_zh { "\n\n进度：\n" } else { "\n\nProgress:\n" });
        for (step_status, step_title, step_detail, step_time) in steps {
            let marker = match classify_activity_status_tone(step_status) {
                ActivityStatusTone::Completed => "✓",
                ActivityStatusTone::Active => "○",
                ActivityStatusTone::NeedsInput => "⏸",
                ActivityStatusTone::Failed => "✕",
            };
            out.push_str(&format!("- {marker} {}", step_title.trim()));
            if !step_time.trim().is_empty() {
                out.push_str(&format!(" ({})", step_time.trim()));
            }
            if !step_detail.trim().is_empty() {
                out.push_str(&format!("\n  {}", step_detail.trim()));
            }
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_kinds_match_canonical_status_tones() {
        assert!(ActivityFilterKind::All.matches_status("completed"));
        assert!(ActivityFilterKind::All.matches_status("failed"));
        assert!(ActivityFilterKind::NeedsInput.matches_status("paused"));
        assert!(ActivityFilterKind::NeedsInput.matches_status("paused_for_approval"));
        assert!(!ActivityFilterKind::NeedsInput.matches_status("completed"));
        assert!(ActivityFilterKind::Active.matches_status("running"));
        assert!(ActivityFilterKind::Active.matches_status("tracking"));
        assert!(ActivityFilterKind::Failed.matches_status("error"));
        assert!(ActivityFilterKind::Completed.matches_status("done"));
    }

    #[test]
    fn status_labels_match_zh_and_en_reference_copy() {
        assert_eq!(
            classify_activity_topic_status("paused", true, false),
            (ActivityStatusTone::NeedsInput, "需要输入")
        );
        assert_eq!(
            classify_activity_topic_status("running", true, true),
            (ActivityStatusTone::Active, "正在跟踪")
        );
        assert_eq!(
            classify_activity_topic_status("running", true, false),
            (ActivityStatusTone::Active, "进行中")
        );
        assert_eq!(
            classify_activity_topic_status("completed", true, false),
            (ActivityStatusTone::Completed, "已完成")
        );
        assert_eq!(
            classify_activity_topic_status("failed", false, false),
            (ActivityStatusTone::Failed, "Failed")
        );
    }

    #[test]
    fn step_timestamps_include_date_only_on_first_step_or_day_change() {
        let day1 = (2026, 12, 12);
        let day2 = (2026, 12, 13);
        assert_eq!(
            format_activity_step_timestamp_parts(day1, 18, 35, None, true),
            "12月12日 18:35"
        );
        assert_eq!(
            format_activity_step_timestamp_parts(day1, 18, 42, Some(day1), true),
            "18:42"
        );
        assert_eq!(
            format_activity_step_timestamp_parts(day2, 9, 5, Some(day1), true),
            "12月13日 09:05"
        );
        assert_eq!(
            format_activity_step_timestamp_parts(day1, 18, 35, None, false),
            "Dec 12, 18:35"
        );
        assert_eq!(
            format_activity_step_timestamp_parts(day1, 19, 16, Some(day1), false),
            "19:16"
        );
    }

    #[test]
    fn day_bucket_and_icon_classification_are_accurate() {
        assert_eq!(
            format_activity_day_bucket_ymd((2026, 12, 12), (2026, 12, 12), Some((2026, 12, 11)), true),
            "今天"
        );
        assert_eq!(
            format_activity_day_bucket_ymd((2026, 12, 11), (2026, 12, 12), Some((2026, 12, 11)), true),
            "昨天"
        );
        assert_eq!(
            format_activity_day_bucket_ymd((2026, 12, 8), (2026, 12, 12), Some((2026, 12, 11)), true),
            "12月8日"
        );
        assert_eq!(
            classify_activity_topic_icon("routine", "每日简报", "", None),
            ActivityTopicIconKind::Routine
        );
        assert_eq!(
            classify_activity_topic_icon("chat", "打开网页并检查草稿", "", Some("browser_navigate")),
            ActivityTopicIconKind::Browser
        );
        assert_eq!(
            classify_activity_topic_icon("chat", "运行 osascript 检查窗口", "", None),
            ActivityTopicIconKind::Computer
        );
    }

    #[test]
    fn clipboard_formatter_outputs_readable_timeline() {
        let txt = format_activity_topic_clipboard_text(
            "制作与验收《极乐世界》3D 游戏",
            "正在跟踪",
            "持续重做造像与环境。",
            &[
                (
                    "completed".to_string(),
                    "任务已发起".to_string(),
                    String::new(),
                    "12月12日 18:35".to_string(),
                ),
                (
                    "running".to_string(),
                    "Godot 实机验收".to_string(),
                    "六项检查通过".to_string(),
                    "19:50".to_string(),
                ),
            ],
            true,
        );
        assert!(txt.contains("制作与验收《极乐世界》3D 游戏 [正在跟踪]"));
        assert!(txt.contains("- ✓ 任务已发起 (12月12日 18:35)"));
        assert!(txt.contains("- ○ Godot 实机验收 (19:50)\n  六项检查通过"));
    }
}

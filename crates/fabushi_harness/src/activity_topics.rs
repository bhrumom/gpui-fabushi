//! Summarized two-level Activity Topic models, text humanizers, and legacy event clustering.
//!
//! Turns raw low-level execution steps (tool calls, workflows, routines, checkpoints, chat turns)
//! into concise topic summary cards with chronological drill-down step timelines.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::activity::{BotActivityKind, BotActivityRecord, BotActivityStatus};

pub(crate) const MAX_TOPIC_TITLE_CHARS: usize = 160;
pub(crate) const MAX_TOPIC_SUMMARY_CHARS: usize = 400;
const LEGACY_CLUSTER_WINDOW_MS: i64 = 5 * 60 * 1_000;
const LEGACY_WORKFLOW_WINDOW_MS: i64 = 30 * 60 * 1_000;
const LEGACY_MAX_STEPS_PER_CLUSTER: usize = 24;

/// Persisted high-level activity topic stored in `bot_activity_topics` (schema v11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotActivityTopicRecord {
    pub topic_id: String,
    pub bot_id: String,
    pub kind: BotActivityKind,
    pub title: String,
    pub summary: String,
    pub status: BotActivityStatus,
    #[serde(default)]
    pub is_scheduled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Input payload for [`crate::activity::BotActivityStore::upsert_topic`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertBotActivityTopicInput {
    pub topic_id: String,
    pub bot_id: String,
    pub kind: BotActivityKind,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub status: BotActivityStatus,
    #[serde(default)]
    pub is_scheduled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Complete two-level activity thread: one summarized topic card + its chronological step timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotActivityTopicThread {
    pub topic: BotActivityTopicRecord,
    /// `true` when synthesized from legacy ungrouped `bot_activity_events` rows (`topic_id IS NULL`).
    #[serde(default)]
    pub is_synthetic: bool,
    /// Steps belonging to this topic, ordered chronologically (oldest -> newest).
    pub steps: Vec<BotActivityRecord>,
}

/// Returns `true` when a tool name or step title refers to internal tool-catalog discovery noise
/// (`tool_search`, `tool_describe`, etc.) that should not dominate a topic title.
pub fn is_meta_discovery_tool(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    low == "tool_search"
        || low == "tool_describe"
        || low == "tool_list"
        || low == "list_tools"
        || low.ends_with("tool_search")
        || low.ends_with("tool_describe")
        || low.contains("tool_search")
        || low.contains("tool_describe")
}

/// Turns raw tool execution labels (such as `执行 tool_describe`, `执行 tool_search`,
/// `运行 osascript`, `执行 computer_window_state`) into readable progress step titles.
pub fn humanize_tool_activity_title(
    raw_title: &str,
    source_ref: Option<&str>,
    is_zh: bool,
) -> String {
    let trimmed = raw_title.trim();
    let probe = format!(
        "{} {}",
        trimmed.to_ascii_lowercase(),
        source_ref.unwrap_or("").trim().to_ascii_lowercase()
    );

    let mapped = if probe.contains("tool_search") {
        Some(if is_zh { "检索可用工具" } else { "Search available tools" })
    } else if probe.contains("tool_describe") {
        Some(if is_zh { "查看工具参数" } else { "Inspect tool parameters" })
    } else if probe.contains("computer_window_state") || probe.contains("computer_windows") {
        Some(if is_zh { "获取桌面窗口状态" } else { "Inspect desktop windows" })
    } else if probe.contains("computer_screenshot") || probe.contains("screen_capture") {
        Some(if is_zh { "截取当前屏幕" } else { "Capture screen" })
    } else if probe.contains("computer_click") || probe.contains("computer_type") {
        Some(if is_zh { "执行桌面交互操作" } else { "Interact with desktop UI" })
    } else if probe.contains("osascript") {
        Some(if is_zh { "运行桌面自动化脚本" } else { "Run desktop AppleScript" })
    } else if probe.contains("browser_navigate") {
        Some(if is_zh { "打开目标网页" } else { "Navigate to web page" })
    } else if probe.contains("browser_snapshot") || probe.contains("browser_read") {
        Some(if is_zh { "读取网页内容" } else { "Read web page content" })
    } else if probe.contains("browser_click") || probe.contains("browser_type") {
        Some(if is_zh { "操作网页元素" } else { "Interact with web page" })
    } else if probe.contains("browser_tabs") {
        Some(if is_zh { "查看浏览器标签页" } else { "Inspect browser tabs" })
    } else if probe.contains("web_search") {
        Some(if is_zh { "联网检索资料" } else { "Search the web" })
    } else if probe.contains("web_fetch") {
        Some(if is_zh { "抓取网页正文" } else { "Fetch web page" })
    } else if probe.contains("read_file") {
        Some(if is_zh { "读取文件内容" } else { "Read file" })
    } else if probe.contains("write_file") || probe.contains("edit_file") || probe.contains("patch")
    {
        Some(if is_zh { "编辑工作区文件" } else { "Update workspace file" })
    } else if probe.contains("workflow_manage") {
        Some(if is_zh { "更新自动化任务" } else { "Update automation task" })
    } else if probe.contains("cronjob_manage") {
        Some(if is_zh { "管理定时任务" } else { "Manage scheduled task" })
    } else if probe.contains("sleep_and_watch") {
        Some(if is_zh { "进入后台监听" } else { "Enter background watch" })
    } else if probe.contains("watch_list") {
        Some(if is_zh { "查看后台监听任务" } else { "List background watches" })
    } else if probe.contains("watch_cancel") {
        Some(if is_zh { "取消后台监听" } else { "Cancel background watch" })
    } else if trimmed.eq_ignore_ascii_case("tool_call")
        || trimmed == "已执行 tool_call"
        || trimmed == "执行 tool_call"
        || trimmed.eq_ignore_ascii_case("ran tool_call")
    {
        Some(if is_zh { "调用扩展工具" } else { "Invoke tool" })
    } else {
        None
    };

    if let Some(human) = mapped {
        return human.to_string();
    }

    if trimmed.is_empty() {
        return source_ref
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if is_zh { "执行步骤" } else { "Step" })
            .to_string();
    }

    trimmed.to_string()
}

/// Collapses markdown/control boilerplate into a clean single-line summary capped at `max_chars`.
pub fn summarize_activity_text(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut cleaned_lines: Vec<String> = Vec::new();
    let mut in_code_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('<') && trimmed.ends_with('>') {
            continue;
        }
        let stripped = trimmed
            .trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*' | '•' | ' '))
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        let compact = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
        if !compact.is_empty() {
            cleaned_lines.push(compact);
            if cleaned_lines.len() >= 2 {
                break;
            }
        }
    }
    let joined = cleaned_lines.join(" ");
    cap_with_ellipsis(&joined, max_chars)
}

/// Derives a concise, human-readable activity topic title from a user prompt.
pub fn derive_topic_title_from_prompt(prompt: &str, is_zh: bool) -> String {
    let trimmed_prompt = prompt.trim_start();
    if trimmed_prompt
        .to_ascii_uppercase()
        .starts_with("[REACTIVE_WAKEUP]")
    {
        let mut task_val: Option<&str> = None;
        let mut goal_val: Option<&str> = None;
        for line in trimmed_prompt.lines().skip(1) {
            let l = line.trim();
            if task_val.is_none() {
                if let Some(rest) = l.strip_prefix("task:") {
                    let v = rest.trim();
                    if !v.is_empty() {
                        task_val = Some(v);
                    }
                }
            }
            if goal_val.is_none() {
                if let Some(rest) = l.strip_prefix("resume_goal:") {
                    let v = rest.trim();
                    if !v.is_empty() {
                        goal_val = Some(v);
                    }
                }
            }
            if task_val.is_some() {
                break;
            }
        }
        let chosen = task_val.or(goal_val).unwrap_or(if is_zh {
            "后台任务跟进"
        } else {
            "Background task follow-up"
        });
        let first_sentence = chosen
            .split(['。', '！', '？', '\n'])
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(chosen);
        let max_chars = if contains_cjk(first_sentence) { 30 } else { 54 };
        return cap_with_ellipsis(first_sentence, max_chars);
    }

    let mut candidate = String::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if trimmed.is_empty()
            || trimmed.starts_with("```")
            || (trimmed.starts_with('<') && trimmed.ends_with('>'))
            || trimmed.starts_with("[System")
            || upper.starts_with("[REACTIVE_WAKEUP]")
            || upper.starts_with("[PROACTIVE_")
        {
            continue;
        }
        let mut tokens = trimmed.split_whitespace().peekable();
        while let Some(tok) = tokens.peek() {
            if tok.starts_with('@') && tok.len() > 1 {
                tokens.next();
            } else {
                break;
            }
        }
        let rest = tokens.collect::<Vec<_>>().join(" ");
        let stripped = rest
            .trim_start_matches(|c: char| matches!(c, '#' | '>' | '-' | '*' | '•' | ' '))
            .replace("**", "")
            .replace('`', "");
        if !stripped.trim().is_empty() {
            candidate = stripped.trim().to_string();
            break;
        }
    }

    if candidate.is_empty() {
        return if is_zh {
            "助手任务".to_string()
        } else {
            "Assistant task".to_string()
        };
    }

    // Prefer first sentence when the prompt is long.
    let first_sentence = candidate
        .split(['。', '！', '？', '\n'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(candidate.as_str());

    let max_chars = if contains_cjk(first_sentence) { 30 } else { 54 };
    cap_with_ellipsis(first_sentence, max_chars)
}

/// Groups legacy/ungrouped `bot_activity_events` (`topic_id IS NULL`) into summarized topic threads
/// so historical flat tool calls appear cleanly as clickable topics -> chronological flows.
pub fn group_ungrouped_events_into_topics(
    bot_id: &str,
    mut events: Vec<BotActivityRecord>,
    is_zh: bool,
) -> Vec<BotActivityTopicThread> {
    if events.is_empty() {
        return Vec::new();
    }

    // Process chronologically oldest -> newest so clusters build forward in time.
    events.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });

    let mut clusters: Vec<Vec<BotActivityRecord>> = Vec::new();
    for ev in events {
        let can_merge = clusters.last().is_some_and(|cluster| {
            cluster.len() < LEGACY_MAX_STEPS_PER_CLUSTER
                && cluster.last().is_some_and(|prev| can_cluster_legacy_events(prev, &ev))
        });
        if can_merge {
            if let Some(last) = clusters.last_mut() {
                last.push(ev);
            }
        } else {
            clusters.push(vec![ev]);
        }
    }

    clusters
        .into_iter()
        .map(|cluster| synthesize_legacy_topic_thread(bot_id, cluster, is_zh))
        .collect()
}

/// Merges explicit `bot_activity_topics` rows with linked events and auto-clustered legacy events,
/// returning up to `limit` topics sorted newest-first by `updated_at_ms`.
pub fn merge_explicit_and_legacy_topics(
    bot_id: &str,
    explicit_topics: Vec<BotActivityTopicRecord>,
    all_events: Vec<BotActivityRecord>,
    limit: usize,
    is_zh: bool,
) -> Vec<BotActivityTopicThread> {
    if limit == 0 {
        return Vec::new();
    }

    let explicit_ids: HashMap<String, usize> = explicit_topics
        .iter()
        .enumerate()
        .map(|(idx, t)| (t.topic_id.clone(), idx))
        .collect();

    let mut grouped_steps: Vec<Vec<BotActivityRecord>> = vec![Vec::new(); explicit_topics.len()];
    let mut ungrouped: Vec<BotActivityRecord> = Vec::new();

    for ev in all_events {
        if let Some(tid) = ev.topic_id.as_deref() {
            if let Some(&idx) = explicit_ids.get(tid) {
                grouped_steps[idx].push(ev);
                continue;
            }
        }
        ungrouped.push(ev);
    }

    let mut threads: Vec<BotActivityTopicThread> = Vec::with_capacity(explicit_topics.len() + 8);
    for (topic, mut steps) in explicit_topics.into_iter().zip(grouped_steps.into_iter()) {
        steps.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        threads.push(BotActivityTopicThread {
            topic,
            is_synthetic: false,
            steps,
        });
    }

    threads.extend(group_ungrouped_events_into_topics(bot_id, ungrouped, is_zh));

    threads.sort_by(|a, b| {
        b.topic
            .updated_at_ms
            .cmp(&a.topic.updated_at_ms)
            .then_with(|| b.topic.created_at_ms.cmp(&a.topic.created_at_ms))
            .then_with(|| b.topic.topic_id.cmp(&a.topic.topic_id))
    });
    threads.truncate(limit);
    threads
}

fn can_cluster_legacy_events(prev: &BotActivityRecord, next: &BotActivityRecord) -> bool {
    let delta_ms = next.created_at_ms.saturating_sub(prev.created_at_ms);
    if delta_ms < 0 {
        return false;
    }

    // Same workflow / routine source ref clusters cleanly over a longer window.
    if let (Some(a), Some(b)) = (
        normalized_workflow_ref(prev.source_ref.as_deref()),
        normalized_workflow_ref(next.source_ref.as_deref()),
    ) {
        if a == b && delta_ms <= LEGACY_WORKFLOW_WINDOW_MS {
            return true;
        }
    }

    // Separate distinct standalone workflow / routine / memory / skill runs unless linked by ref.
    let standalone = |kind: BotActivityKind| {
        matches!(
            kind,
            BotActivityKind::Workflow | BotActivityKind::Routine | BotActivityKind::Memory | BotActivityKind::Skill
        )
    };
    if standalone(prev.kind) || standalone(next.kind) {
        return false;
    }

    delta_ms <= LEGACY_CLUSTER_WINDOW_MS
}

fn normalized_workflow_ref(raw: Option<&str>) -> Option<&str> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("workflow:") {
        let trimmed = rest.trim();
        return (!trimmed.is_empty()).then_some(trimmed);
    }
    if s.starts_with("wf_") || s.starts_with("routine:") {
        return Some(s);
    }
    None
}

fn synthesize_legacy_topic_thread(
    bot_id: &str,
    cluster: Vec<BotActivityRecord>,
    is_zh: bool,
) -> BotActivityTopicThread {
    let topic_id = format!("legacy:{}", cluster[0].event_id);
    let first_kind = cluster[0].kind;
    let created_at_ms = cluster[0].created_at_ms;
    let last_idx = cluster.len() - 1;
    let last_status = cluster[last_idx].status;
    let updated_at_ms = cluster[last_idx].created_at_ms;
    let last_source_ref = cluster[last_idx].source_ref.clone();

    let is_scheduled = cluster
        .iter()
        .any(|e| matches!(e.kind, BotActivityKind::Workflow | BotActivityKind::Routine));

    // Derive topic status: latest status wins, with Paused/Running/Failed surfaced faithfully.
    let status = if cluster.iter().any(|e| e.status == BotActivityStatus::Paused)
        && last_status == BotActivityStatus::Paused
    {
        BotActivityStatus::Paused
    } else if last_status == BotActivityStatus::Running {
        BotActivityStatus::Running
    } else if last_status == BotActivityStatus::Failed {
        BotActivityStatus::Failed
    } else {
        BotActivityStatus::Completed
    };

    // Derive kind preferring Workflow / Routine / Checkpoint / Skill / Memory over generic Tool.
    let kind = cluster
        .iter()
        .rev()
        .find(|e| e.kind != BotActivityKind::Tool)
        .map(|e| e.kind)
        .unwrap_or(first_kind);

    let title = pick_legacy_cluster_title(&cluster, is_zh);
    let summary = build_legacy_cluster_summary(&cluster, status, is_zh);
    let source_ref = cluster
        .iter()
        .rev()
        .find_map(|e| {
            e.source_ref
                .as_deref()
                .filter(|r| !is_meta_discovery_tool(r))
                .map(ToString::to_string)
        })
        .or(last_source_ref);

    let steps = cluster
        .into_iter()
        .map(|mut ev| {
            if ev.kind == BotActivityKind::Tool {
                ev.title = humanize_tool_activity_title(&ev.title, ev.source_ref.as_deref(), is_zh);
            }
            ev
        })
        .collect();

    BotActivityTopicThread {
        topic: BotActivityTopicRecord {
            topic_id,
            bot_id: bot_id.to_string(),
            kind,
            title: cap_with_ellipsis(&title, MAX_TOPIC_TITLE_CHARS),
            summary: cap_with_ellipsis(&summary, MAX_TOPIC_SUMMARY_CHARS),
            status,
            is_scheduled,
            source_ref,
            created_at_ms,
            updated_at_ms,
        },
        is_synthetic: true,
        steps,
    }
}

fn pick_legacy_cluster_title(cluster: &[BotActivityRecord], is_zh: bool) -> String {
    // 1. Prefer workflow, routine, checkpoint, memory, or skill record title.
    if let Some(rec) = cluster.iter().rev().find(|e| {
        matches!(
            e.kind,
            BotActivityKind::Workflow
                | BotActivityKind::Routine
                | BotActivityKind::Checkpoint
                | BotActivityKind::Memory
                | BotActivityKind::Skill
                | BotActivityKind::Chat
        )
    }) {
        if !rec.title.trim().is_empty() {
            return rec.title.trim().to_string();
        }
    }

    // 2. Prefer the most substantive non-meta tool action in the cluster.
    let substantive = cluster
        .iter()
        .rev()
        .find(|e| {
            !is_meta_discovery_tool(&e.title)
                && !e
                    .source_ref
                    .as_deref()
                    .is_some_and(is_meta_discovery_tool)
        });
    if let Some(rec) = substantive {
        let domain_hint = infer_tool_domain_topic_title(
            &rec.title,
            rec.source_ref.as_deref(),
            &rec.detail,
            cluster.len(),
            is_zh,
        );
        if let Some(clean) = domain_hint {
            return clean;
        }
        return humanize_tool_activity_title(&rec.title, rec.source_ref.as_deref(), is_zh);
    }

    // 3. Even if all events in the cluster were tool_search / tool_describe (e.g. searching browser_navigate),
    // inspect their detail to infer a meaningful topic title instead of dumping "执行 tool_describe"!
    for rec in cluster.iter().rev() {
        if let Some(clean) = infer_tool_domain_topic_title(
            &rec.detail,
            Some(&rec.detail),
            &rec.detail,
            cluster.len(),
            is_zh,
        ) {
            return clean;
        }
    }

    if is_zh {
        format!("工具检索与准备（{} 步）", cluster.len())
    } else {
        format!("Tool discovery ({} steps)", cluster.len())
    }
}

fn infer_tool_domain_topic_title(
    title: &str,
    source_ref: Option<&str>,
    detail: &str,
    step_count: usize,
    is_zh: bool,
) -> Option<String> {
    let probe = format!(
        "{} {} {}",
        title.to_ascii_lowercase(),
        source_ref.unwrap_or("").to_ascii_lowercase(),
        detail.to_ascii_lowercase()
    );
    if probe.contains("browser_") || probe.contains("browser") || probe.contains("网页") {
        return Some(if is_zh {
            if step_count > 1 {
                "网页浏览与操作任务".to_string()
            } else {
                "网页浏览操作".to_string()
            }
        } else {
            "Browser automation task".to_string()
        });
    }
    if probe.contains("osascript")
        || probe.contains("computer_")
        || probe.contains("window_state")
        || probe.contains("applescript")
    {
        return Some(if is_zh {
            "桌面应用与窗口自动化".to_string()
        } else {
            "Desktop automation task".to_string()
        });
    }
    if probe.contains("bash") || probe.contains("terminal") || probe.contains("shell") {
        return Some(if is_zh {
            "终端命令执行任务".to_string()
        } else {
            "Terminal command execution".to_string()
        });
    }
    if probe.contains("gmail") || probe.contains("mail") || probe.contains("邮件") {
        return Some(if is_zh {
            "邮件处理任务".to_string()
        } else {
            "Email processing task".to_string()
        });
    }
    None
}

fn build_legacy_cluster_summary(
    cluster: &[BotActivityRecord],
    status: BotActivityStatus,
    is_zh: bool,
) -> String {
    let count = cluster.len();
    let best_detail = cluster
        .iter()
        .rev()
        .find_map(|e| {
            let d = summarize_activity_text(&e.detail, 140);
            (!d.is_empty()).then_some(d)
        })
        .unwrap_or_default();

    if count == 1 {
        if !best_detail.is_empty() {
            return best_detail;
        }
        let step_name = humanize_tool_activity_title(&cluster[0].title, cluster[0].source_ref.as_deref(), is_zh);
        return match (status, is_zh) {
            (BotActivityStatus::Failed, true) => format!("{step_name} 执行失败"),
            (BotActivityStatus::Paused, true) => format!("{step_name} 等待确认或输入"),
            (_, true) => format!("已执行 {step_name}"),
            (BotActivityStatus::Failed, false) => format!("{step_name} failed"),
            (BotActivityStatus::Paused, false) => format!("{step_name} waiting for input"),
            (_, false) => format!("Executed {step_name}"),
        };
    }

    let step_names: Vec<String> = cluster
        .iter()
        .map(|e| humanize_tool_activity_title(&e.title, e.source_ref.as_deref(), is_zh))
        .fold(Vec::new(), |mut acc, name| {
            if acc.last().map(String::as_str) != Some(name.as_str()) {
                acc.push(name);
            }
            acc
        });

    if !best_detail.is_empty() {
        if is_zh {
            format!("共 {count} 个步骤 · {best_detail}")
        } else {
            format!("{count} steps · {best_detail}")
        }
    } else if !step_names.is_empty() {
        let preview = step_names.into_iter().take(3).collect::<Vec<_>>().join(" → ");
        if is_zh {
            format!("共 {count} 个步骤：{preview}")
        } else {
            format!("{count} steps: {preview}")
        }
    } else if is_zh {
        format!("共记录 {count} 个执行步骤")
    } else {
        format!("{count} execution steps recorded")
    }
}

pub(crate) fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

pub(crate) fn cap_with_ellipsis(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", prefix.trim_end())
    } else {
        prefix
    }
}

#[cfg(test)]
#[path = "activity_topics_tests.rs"]
mod tests;

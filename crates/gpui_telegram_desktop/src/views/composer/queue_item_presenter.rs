//! Antigravity-style harness presenter & single-line sanitizer for queued prompts
//! and workflow/routine deliveries rendered above the chat composer and side panels.
//!
//! Why this module exists:
//! 1. In GPUI, `.whitespace_nowrap()` / `.truncate()` does **not** flatten explicit
//!    newline characters (`\n`, `\r`, `\u{2028}`, `\u{2029}`). Rendering raw multi-line
//!    queue payloads inside compact rows causes severe vertical text bleed/overlap onto
//!    adjacent rows and headers.
//! 2. Workflow engine deliveries carry structured harness framing
//!    (`The workflow "<title>" gives you one step.\n\n<task>\n\n--- input ---\n<input>`).
//!    Surfacing that raw boilerplate directly in the composer queue hides what the item
//!    actually is. This module extracts structured metadata (origin badge, workflow title,
//!    clean single-line task summary, localized trigger hint, and expandable full body)
//!    while preserving the underlying raw payload for execution.

use crate::views::drawer::inspector_tabs::{BotFusionQueueItem, BotFusionQueueSenderKind};

/// High-level semantic origin of a queued delivery shown in the harness queue tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueItemOriginKind {
    User,
    Workflow,
    Routine,
    Agent,
}

/// Normalized lifecycle status of a queued delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueItemStatusKind {
    Queued,
    Starting,
    Running,
}

/// Structured, GPUI-safe presentation model for a single queued item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedQueueItem {
    pub origin: QueueItemOriginKind,
    pub status: QueueItemStatusKind,
    pub steered: bool,
    /// Optional compact semantic pill label (e.g. `工作流`/`Workflow`, `定时`/`Routine`,
    /// `子代理`/`Agent`, `运行中`/`Running`, `引导`/`Steer`). `None` for plain idle user
    /// follow-ups so user queues stay calm and uncluttered.
    pub badge_label: Option<String>,
    /// Strictly single-line primary summary guaranteed to contain zero newline/tab chars.
    pub primary_line: String,
    /// Optional strictly single-line secondary metadata line (workflow title · trigger,
    /// routine name, `@agent`, or multi-line hint).
    pub subtitle_line: Option<String>,
    /// Optional structured source title for the expanded detail card header.
    pub source_title: Option<String>,
    /// Clean human-readable body displayed when the user expands the row for inspection.
    pub detail_body: String,
    /// Optional workflow/routine input payload shown in a muted block inside the detail card.
    pub detail_input: Option<String>,
    /// Clean text loaded into the composer when the user clicks Edit (`✎`).
    pub editable_text: String,
    /// Number of non-empty lines in the raw payload.
    pub line_count: usize,
    /// Whether clicking the row reveals meaningful additional detail.
    pub expandable: bool,
}

/// Collapses all line breaks (`\r`, `\n`, `\u{2028}`, `\u{2029}`), tabs, and runs of
/// whitespace into single ASCII spaces so GPUI single-line text elements can never bleed
/// vertically across rows.
pub fn collapse_single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(256));
    let mut prev_space = true;
    for ch in raw.chars() {
        let is_break_or_ws = matches!(ch, '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}')
            || ch.is_whitespace();
        if is_break_or_ws {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Parses a `BotFusionQueueItem` into a structured, single-line-safe [`PresentedQueueItem`].
pub fn present_bot_fusion_queue_item(
    item: &BotFusionQueueItem,
    is_zh: bool,
) -> PresentedQueueItem {
    let status = parse_status_kind(&item.status);
    present_queue_payload(
        &item.text,
        item.sender_kind,
        item.source_name.as_deref(),
        status,
        item.steered,
        is_zh,
    )
}

/// Parses raw queue payload text + optional sender metadata into a [`PresentedQueueItem`].
pub fn present_queue_payload(
    raw_text: &str,
    sender_kind: BotFusionQueueSenderKind,
    source_name: Option<&str>,
    status: QueueItemStatusKind,
    steered: bool,
    is_zh: bool,
) -> PresentedQueueItem {
    let trimmed = raw_text.trim();
    let line_count = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        .max(usize::from(!trimmed.is_empty()));

    if let Some(wf) = parse_workflow_step_envelope(trimmed) {
        let title = wf
            .workflow_title
            .filter(|t| !t.is_empty())
            .or_else(|| {
                source_name
                    .map(collapse_single_line)
                    .filter(|s| !s.is_empty())
            });
        let detail_body = if wf.instruction.trim().is_empty() {
            if is_zh {
                "执行当前工作流步骤".to_string()
            } else {
                "Execute this workflow step".to_string()
            }
        } else {
            wf.instruction.trim().to_string()
        };
        let primary_line = collapse_single_line(&detail_body);
        let trigger_hint = wf
            .input
            .as_deref()
            .and_then(|inp| format_workflow_trigger_hint(inp, is_zh));
        let subtitle_line = match (&title, &trigger_hint) {
            (Some(t), Some(h)) => Some(collapse_single_line(&format!("{t} · {h}"))),
            (Some(t), None) => Some(collapse_single_line(t)),
            (None, Some(h)) => Some(collapse_single_line(h)),
            (None, None) => None,
        };
        let badge_label = Some(match status {
            QueueItemStatusKind::Running | QueueItemStatusKind::Starting => {
                if is_zh { "工作流 · 运行中" } else { "Workflow · Running" }.to_string()
            }
            QueueItemStatusKind::Queued => {
                if is_zh { "工作流" } else { "Workflow" }.to_string()
            }
        });
        let editable_text = if wf.instruction.trim().is_empty() {
            trimmed.to_string()
        } else {
            wf.instruction.trim().to_string()
        };
        return PresentedQueueItem {
            origin: QueueItemOriginKind::Workflow,
            status,
            steered,
            badge_label,
            primary_line,
            subtitle_line,
            source_title: title,
            detail_body,
            detail_input: wf.input.filter(|s| !s.trim().is_empty()),
            editable_text,
            line_count,
            expandable: true,
        };
    }

    let clean_source = source_name
        .map(collapse_single_line)
        .filter(|s| !s.is_empty());
    let primary_line = collapse_single_line(trimmed);
    let primary_chars = primary_line.chars().count();

    match sender_kind {
        BotFusionQueueSenderKind::Workflow => {
            let badge_label = Some(
                if is_zh { "工作流" } else { "Workflow" }.to_string(),
            );
            PresentedQueueItem {
                origin: QueueItemOriginKind::Workflow,
                status,
                steered,
                badge_label,
                primary_line,
                subtitle_line: clean_source.clone(),
                source_title: clean_source,
                detail_body: trimmed.to_string(),
                detail_input: None,
                editable_text: trimmed.to_string(),
                line_count,
                expandable: true,
            }
        }
        BotFusionQueueSenderKind::Routine => {
            let badge_label = Some(
                if is_zh { "定时任务" } else { "Routine" }.to_string(),
            );
            let subtitle_line = match (&clean_source, line_count > 1) {
                (Some(src), true) => Some(if is_zh {
                    format!("{src} · {line_count} 行")
                } else {
                    format!("{src} · {line_count} lines")
                }),
                (Some(src), false) => Some(src.clone()),
                (None, true) => Some(if is_zh {
                    format!("{line_count} 行")
                } else {
                    format!("{line_count} lines")
                }),
                (None, false) => None,
            };
            PresentedQueueItem {
                origin: QueueItemOriginKind::Routine,
                status,
                steered,
                badge_label,
                primary_line,
                subtitle_line,
                source_title: clean_source,
                detail_body: trimmed.to_string(),
                detail_input: None,
                editable_text: trimmed.to_string(),
                line_count,
                expandable: line_count > 1 || primary_chars > 56 || source_name.is_some(),
            }
        }
        BotFusionQueueSenderKind::Agent => {
            let badge_label = Some(
                if is_zh { "子代理" } else { "Agent" }.to_string(),
            );
            PresentedQueueItem {
                origin: QueueItemOriginKind::Agent,
                status,
                steered,
                badge_label,
                primary_line,
                subtitle_line: clean_source.clone(),
                source_title: clean_source,
                detail_body: trimmed.to_string(),
                detail_input: None,
                editable_text: trimmed.to_string(),
                line_count,
                expandable: line_count > 1 || primary_chars > 56,
            }
        }
        BotFusionQueueSenderKind::User => {
            let badge_label = match status {
                QueueItemStatusKind::Running | QueueItemStatusKind::Starting => {
                    Some(if is_zh { "运行中" } else { "Running" }.to_string())
                }
                QueueItemStatusKind::Queued if steered => {
                    Some(if is_zh { "引导" } else { "Steer" }.to_string())
                }
                QueueItemStatusKind::Queued => None,
            };
            let subtitle_line = if line_count > 1 {
                Some(if is_zh {
                    format!("{line_count} 行内容 · 点击展开")
                } else {
                    format!("{line_count} lines · Click to inspect")
                })
            } else {
                None
            };
            PresentedQueueItem {
                origin: QueueItemOriginKind::User,
                status,
                steered,
                badge_label,
                primary_line,
                subtitle_line,
                source_title: None,
                detail_body: trimmed.to_string(),
                detail_input: None,
                editable_text: trimmed.to_string(),
                line_count,
                expandable: line_count > 1 || primary_chars > 64,
            }
        }
    }
}

/// Produces a concise, single-line human-readable preview for compact bars
/// (collapsed composer queue bar, browser dock summary pill, `PromptQueueBar` rows).
pub fn format_compact_queue_preview(raw_text: &str, is_zh: bool) -> String {
    let presented = present_queue_payload(
        raw_text,
        BotFusionQueueSenderKind::User,
        None,
        QueueItemStatusKind::Queued,
        false,
        is_zh,
    );
    if presented.origin == QueueItemOriginKind::Workflow {
        if let Some(title) = presented.source_title {
            return collapse_single_line(&format!("[{title}] {}", presented.primary_line));
        }
    }
    presented.primary_line
}

fn parse_status_kind(status: &str) -> QueueItemStatusKind {
    if status.eq_ignore_ascii_case("running") {
        QueueItemStatusKind::Running
    } else if status.eq_ignore_ascii_case("starting") {
        QueueItemStatusKind::Starting
    } else {
        QueueItemStatusKind::Queued
    }
}

struct ParsedWorkflowEnvelope {
    workflow_title: Option<String>,
    instruction: String,
    input: Option<String>,
}

fn parse_workflow_step_envelope(raw: &str) -> Option<ParsedWorkflowEnvelope> {
    let mut lines = raw.lines();
    let first_line = lines.next()?.trim();
    let rest_after_first = lines.collect::<Vec<_>>().join("\n");

    let workflow_title = extract_workflow_title_from_header(first_line)?;
    let (instruction_raw, input_raw) = split_workflow_input_section(&rest_after_first);

    Some(ParsedWorkflowEnvelope {
        workflow_title,
        instruction: instruction_raw.trim().to_string(),
        input: input_raw
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    })
}

fn extract_workflow_title_from_header(first_line: &str) -> Option<Option<String>> {
    let prefix = "The workflow ";
    let suffix = " gives you one step.";
    let rest = first_line.strip_prefix(prefix)?;
    let quoted = rest.strip_suffix(suffix)?.trim();
    if quoted.len() >= 2
        && ((quoted.starts_with('"') && quoted.ends_with('"'))
            || (quoted.starts_with('\'') && quoted.ends_with('\'')))
    {
        let inner = collapse_single_line(&quoted[1..quoted.len() - 1]);
        return Some((!inner.is_empty()).then_some(inner));
    }
    let clean = collapse_single_line(quoted);
    Some((!clean.is_empty()).then_some(clean))
}

fn split_workflow_input_section(body: &str) -> (String, Option<String>) {
    let lines: Vec<&str> = body.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let is_separator = trimmed.eq_ignore_ascii_case("--- input ---")
            || trimmed.eq_ignore_ascii_case("input:")
            || (trimmed.starts_with("Input ")
                && trimmed.ends_with(':')
                && trimmed[6..trimmed.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit()));
        if is_separator {
            let before = lines[..idx].join("\n");
            let after = lines[idx + 1..].join("\n");
            return (before, Some(after));
        }
    }
    (body.to_string(), None)
}

fn format_workflow_trigger_hint(input: &str, is_zh: bool) -> Option<String> {
    let clean = collapse_single_line(input);
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    if lower == "manual run from workflow canvas" || lower == "manual run from workflows canvas" {
        return Some(
            if is_zh {
                "画布手动运行"
            } else {
                "Manual canvas run"
            }
            .to_string(),
        );
    }
    if let Some(step_id) = clean.strip_prefix("Run from step ") {
        let step_id = step_id.trim();
        if !step_id.is_empty() {
            return Some(if is_zh {
                format!("从节点 {step_id} 运行")
            } else {
                format!("From step {step_id}")
            });
        }
    }
    if lower.starts_with("triggered from ") && lower.ends_with(" chat") {
        return Some(
            if is_zh {
                "对话触发"
            } else {
                "Triggered from chat"
            }
            .to_string(),
        );
    }
    let truncated: String = clean.chars().take(42).collect();
    if clean.chars().count() > 42 {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_single_line_eliminates_all_linebreaks_and_collapses_whitespace() {
        let raw = "  Line 1\r\n\n  Line 2\t\tLine 3\u{2028}Line 4\u{2029}Line 5  ";
        let out = collapse_single_line(raw);
        assert_eq!(out, "Line 1 Line 2 Line 3 Line 4 Line 5");
        assert!(!out.contains('\n'));
        assert!(!out.contains('\r'));
        assert!(!out.contains('\t'));
        assert!(!out.contains('\u{2028}'));
        assert!(!out.contains('\u{2029}'));
    }

    #[test]
    fn workflow_step_envelope_with_dashes_extracts_clean_chinese_metadata() {
        let raw = "The workflow \"广西谛曦 · 月度报税核查与审批申报\" gives you one step.\n\n只办理广西谛曦人工智能应用软件有限公司，纳税人识别号 91450981MAEW9NT597。\n先通过 skill_view 加载 guangxi-monthly-tax-check。\n\n--- input ---\nManual run from Workflows canvas";
        let item = BotFusionQueueItem {
            delivery_id: "del-1".to_string(),
            text: raw.to_string(),
            status: "Queued".to_string(),
            sender_kind: BotFusionQueueSenderKind::Routine,
            source_name: Some("广西谛曦 · 月度报税核查与审批申报".to_string()),
            position: 1,
            steered: false,
            created_at: "2026-12-05T13:30:00Z".to_string(),
        };
        let p = present_bot_fusion_queue_item(&item, true);
        assert_eq!(p.origin, QueueItemOriginKind::Workflow);
        assert_eq!(p.badge_label.as_deref(), Some("工作流"));
        assert_eq!(
            p.source_title.as_deref(),
            Some("广西谛曦 · 月度报税核查与审批申报")
        );
        assert_eq!(
            p.primary_line,
            "只办理广西谛曦人工智能应用软件有限公司，纳税人识别号 91450981MAEW9NT597。 先通过 skill_view 加载 guangxi-monthly-tax-check。"
        );
        assert!(!p.primary_line.contains('\n'));
        assert!(!p.primary_line.contains("gives you one step"));
        assert_eq!(
            p.subtitle_line.as_deref(),
            Some("广西谛曦 · 月度报税核查与审批申报 · 画布手动运行")
        );
        assert_eq!(
            p.detail_input.as_deref(),
            Some("Manual run from Workflows canvas")
        );
        assert!(!p.editable_text.contains("gives you one step"));
        assert!(p.editable_text.contains("skill_view"));
        assert!(p.expandable);
    }

    #[test]
    fn workflow_step_envelope_with_legacy_input_colon_parses_cleanly() {
        let raw = "The workflow \"Monthly Tax\" gives you one step.\n\nCheck VAT totals\n\nInput:\nManual run from workflow canvas";
        let p = present_queue_payload(
            raw,
            BotFusionQueueSenderKind::Routine,
            None,
            QueueItemStatusKind::Queued,
            false,
            false,
        );
        assert_eq!(p.origin, QueueItemOriginKind::Workflow);
        assert_eq!(p.badge_label.as_deref(), Some("Workflow"));
        assert_eq!(p.primary_line, "Check VAT totals");
        assert_eq!(
            p.subtitle_line.as_deref(),
            Some("Monthly Tax · Manual canvas run")
        );
        assert_eq!(
            p.detail_input.as_deref(),
            Some("Manual run from workflow canvas")
        );
    }

    #[test]
    fn multiline_user_prompt_is_flattened_and_marked_expandable() {
        let raw = "First line of request\nSecond line with details\nThird line";
        let p = present_queue_payload(
            raw,
            BotFusionQueueSenderKind::User,
            None,
            QueueItemStatusKind::Queued,
            false,
            true,
        );
        assert_eq!(p.origin, QueueItemOriginKind::User);
        assert_eq!(p.badge_label, None);
        assert_eq!(
            p.primary_line,
            "First line of request Second line with details Third line"
        );
        assert!(!p.primary_line.contains('\n'));
        assert_eq!(p.subtitle_line.as_deref(), Some("3 行内容 · 点击展开"));
        assert_eq!(p.editable_text, raw);
        assert!(p.expandable);
    }

    #[test]
    fn plain_short_user_prompt_stays_minimal_and_clean() {
        let p = present_queue_payload(
            "检查今日 PR 进展",
            BotFusionQueueSenderKind::User,
            None,
            QueueItemStatusKind::Queued,
            false,
            true,
        );
        assert_eq!(p.origin, QueueItemOriginKind::User);
        assert_eq!(p.badge_label, None);
        assert_eq!(p.primary_line, "检查今日 PR 进展");
        assert_eq!(p.subtitle_line, None);
        assert!(!p.expandable);
    }

    #[test]
    fn compact_queue_preview_strips_workflow_boilerplate() {
        let raw = "The workflow \"报税核查\" gives you one step.\n\n核对发票明细\n\n--- input ---\nManual run from Workflows canvas";
        let preview = format_compact_queue_preview(raw, true);
        assert_eq!(preview, "[报税核查] 核对发票明细");
        assert!(!preview.contains('\n'));
    }
}

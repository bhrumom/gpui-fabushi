//! OpenBot-aligned staged progress, narration filtering, task plan extraction,
//! and human-readable tool step labeling for Hermes turns.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

const QUOTE_LIMIT: usize = 48;
const COMMAND_PREVIEW_LIMIT: usize = 120;

/// Status of an individual step in a live agent task checklist (`todo_write` / `plan_create`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HermesPlanStepStatus {
    Pending,
    InProgress,
    Completed,
}

impl HermesPlanStepStatus {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "completed" | "done" => Self::Completed,
            "in_progress" | "inprogress" | "active" | "running" => Self::InProgress,
            _ => Self::Pending,
        }
    }
}

/// Single step in an agent's structured task list card (`任务 done/total`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesPlanStep {
    pub id: String,
    pub text: String,
    pub status: HermesPlanStepStatus,
}

/// Exact OpenBot `showsNarration` filter (`packages/contracts/src/conversation-narration.ts`):
/// normalizes whitespace, requires at least 2 Unicode alphanumeric characters, and deduplicates
/// within a turn so empty/punctuation-only or repeated commentary never spawns noise bubbles.
pub fn is_meaningful_narration(text: &str, seen: &mut HashSet<String>) -> bool {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let content_chars = normalized
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .take(2)
        .count();
    if content_chars < 2 {
        return false;
    }
    seen.insert(normalized)
}

/// Exact OpenBot `thoughtTitle` extractor (`turn-steps.ts:31-37`):
/// takes the first non-empty line of a reasoning summary, strips markdown headings (`#`)
/// and bold markers (`**`), and caps it to 120 chars.
pub fn extract_thought_title(text: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned = first_line.trim_start_matches('#').trim().replace("**", "");
    truncate_chars(cleaned.trim(), 120)
}

/// Parses structured plan steps from `todo_write` or `plan_create` tool results / arguments.
pub fn parse_plan_steps_from_tool_result(
    tool_name: &str,
    arguments: &Value,
    structured: Option<&Value>,
) -> Option<(Option<String>, Vec<HermesPlanStep>)> {
    if tool_name != "todo_write" && tool_name != "plan_create" {
        return None;
    }
    let title = arguments
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut steps = Vec::new();

    if let Some(arr) = structured
        .and_then(|v| v.get("todos"))
        .and_then(Value::as_array)
        .or_else(|| arguments.get("todos").and_then(Value::as_array))
    {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let text = obj
                .get("content")
                .or_else(|| obj.get("step"))
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() {
                continue;
            }
            let raw_status = obj
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            if raw_status.eq_ignore_ascii_case("cancelled")
                || raw_status.eq_ignore_ascii_case("deleted")
            {
                continue;
            }
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("step-{}", idx + 1));
            steps.push(HermesPlanStep {
                id,
                text: truncate_chars(text, 200),
                status: HermesPlanStepStatus::parse(raw_status),
            });
        }
    } else if tool_name == "plan_create" {
        if let Some(arr) = arguments.get("steps").and_then(Value::as_array) {
            for (idx, item) in arr.iter().enumerate() {
                let text = item
                    .as_str()
                    .or_else(|| {
                        item.as_object().and_then(|o| {
                            o.get("step")
                                .or_else(|| o.get("content"))
                                .or_else(|| o.get("title"))
                                .and_then(Value::as_str)
                        })
                    })
                    .map(str::trim)
                    .unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let status = item
                    .as_object()
                    .and_then(|o| o.get("status").and_then(Value::as_str))
                    .map(HermesPlanStepStatus::parse)
                    .unwrap_or(if idx == 0 {
                        HermesPlanStepStatus::InProgress
                    } else {
                        HermesPlanStepStatus::Pending
                    });
                steps.push(HermesPlanStep {
                    id: format!("plan-{}", idx + 1),
                    text: truncate_chars(text, 200),
                    status,
                });
            }
        }
    }

    if steps.len() < 2 {
        None
    } else {
        Some((title, steps))
    }
}

/// Extracts a safe, single-line command preview for Trace waterfall labels
/// (aligned with OpenBot's `turn-traces.ts` + `step-labels.ts`).
pub fn extract_command_preview(tool_name: &str, arguments: &Value) -> Option<String> {
    let lower = tool_name.to_ascii_lowercase();
    if !matches!(
        lower.as_str(),
        "terminal" | "shell_exec" | "computer_exec" | "process_exec" | "execute_code"
    ) {
        return None;
    }
    let raw = arguments
        .get("command")
        .or_else(|| arguments.get("cmd"))
        .or_else(|| arguments.get("script"))
        .and_then(|v| {
            v.as_str().map(ToString::to_string).or_else(|| {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            })
        })?;
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim();
    if first_line.is_empty() {
        return None;
    }
    Some(truncate_chars(
        &redact_inline_secrets(first_line),
        COMMAND_PREVIEW_LIMIT,
    ))
}

fn unwrap_meta_tool_call<'a>(tool_name: &'a str, arguments: &'a Value) -> Option<(&'a str, &'a Value)> {
    if !tool_name.eq_ignore_ascii_case("tool_call") {
        return None;
    }
    let inner_name = arguments
        .get("name")
        .or_else(|| arguments.get("tool_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("tool_call"))?;
    let inner_args = arguments
        .get("arguments")
        .or_else(|| arguments.get("args"))
        .unwrap_or(&Value::Null);
    Some((inner_name, inner_args))
}

/// Extracts a concise, redacted single-line detail subtitle for step lists across shell,
/// desktop CUA, and browser tools so users can always see what target/parameters a step touched.
pub fn extract_step_detail(tool_name: &str, arguments: &Value) -> Option<String> {
    if let Some((inner_name, inner_args)) = unwrap_meta_tool_call(tool_name, arguments) {
        return extract_step_detail(inner_name, inner_args);
    }
    if let Some(cmd) = extract_command_preview(tool_name, arguments) {
        return Some(cmd);
    }
    let lower = tool_name.to_ascii_lowercase();
    match lower.as_str() {
        "computer_launch_app" => {
            let target = arguments
                .get("target")
                .or_else(|| arguments.get("bundle_id"))
                .or_else(|| arguments.get("app"))
                .or_else(|| arguments.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let first_url = arguments
                .get("urls")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (target, first_url) {
                (Some(t), Some(u)) => Some(truncate_chars(
                    &redact_inline_secrets(&format!("{t} · {u}")),
                    COMMAND_PREVIEW_LIMIT,
                )),
                (Some(t), None) => Some(truncate_chars(t, COMMAND_PREVIEW_LIMIT)),
                (None, Some(u)) => Some(truncate_chars(
                    &redact_inline_secrets(u),
                    COMMAND_PREVIEW_LIMIT,
                )),
                (None, None) => None,
            }
        }
        "computer_windows" => arguments
            .get("pid")
            .and_then(Value::as_u64)
            .map(|pid| format!("PID {pid}")),
        "computer_window_state" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(pid) = arguments.get("pid").and_then(Value::as_u64) {
                parts.push(format!("PID {pid}"));
            }
            if let Some(wid) = arguments
                .get("window_id")
                .and_then(Value::as_u64)
                .filter(|&w| w > 0)
            {
                parts.push(format!("#{wid}"));
            }
            if let Some(mode) = arguments
                .get("capture_mode")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(mode.to_string());
            } else if arguments
                .get("include_accessibility_tree")
                .and_then(Value::as_bool)
                == Some(false)
            {
                parts.push("vision".to_string());
            }
            if let Some(q) = arguments
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(format!("query={}", quote_token(q)));
            }
            (!parts.is_empty()).then(|| truncate_chars(&parts.join(" · "), COMMAND_PREVIEW_LIMIT))
        }
        "computer_use" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(act) = arguments
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(act.to_string());
            }
            if let Some(som) = arguments.get("som_id").and_then(Value::as_u64) {
                parts.push(format!("[#{som}]"));
            } else if let (Some(x), Some(y)) = (
                arguments.get("x").and_then(Value::as_i64),
                arguments.get("y").and_then(Value::as_i64),
            ) {
                parts.push(format!("({x}, {y})"));
            }
            if let Some(key) = arguments
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(key.to_string());
            }
            (!parts.is_empty()).then(|| truncate_chars(&parts.join(" · "), COMMAND_PREVIEW_LIMIT))
        }
        "computer_run_steps" => {
            let steps = arguments.get("steps").and_then(Value::as_array)?;
            let summary = steps
                .iter()
                .take(4)
                .filter_map(|s| s.get("action").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" → ");
            if summary.is_empty() {
                None
            } else if steps.len() > 4 {
                Some(truncate_chars(
                    &format!("{summary} … ({} steps)", steps.len()),
                    COMMAND_PREVIEW_LIMIT,
                ))
            } else {
                Some(truncate_chars(&summary, COMMAND_PREVIEW_LIMIT))
            }
        }
        "computer_window_manage" => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(op) = arguments
                .get("op")
                .or_else(|| arguments.get("action"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(op.to_string());
            }
            if let Some(wid) = arguments
                .get("window_id")
                .and_then(Value::as_u64)
                .filter(|&w| w > 0)
            {
                parts.push(format!("#{wid}"));
            }
            (!parts.is_empty()).then(|| truncate_chars(&parts.join(" · "), COMMAND_PREVIEW_LIMIT))
        }
        "computer_invoke_menu" => arguments
            .get("path")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" › ")
            })
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(&s, COMMAND_PREVIEW_LIMIT)),
        "browser_navigate" | "browser_tabs" => arguments
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| truncate_chars(&redact_inline_secrets(u), COMMAND_PREVIEW_LIMIT))
            .or_else(|| {
                arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            }),
        "browser_click" | "browser_hover" | "browser_type" | "browser_select_option" => {
            let target = arguments
                .get("text_anchor")
                .or_else(|| arguments.get("aria_label"))
                .or_else(|| arguments.get("selector"))
                .or_else(|| arguments.get("ref_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            Some(truncate_chars(target, COMMAND_PREVIEW_LIMIT))
        }
        "browser_request_takeover" | "human_assist_qr" => arguments
            .get("reason")
            .or_else(|| arguments.get("message"))
            .or_else(|| arguments.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(&redact_inline_secrets(s), COMMAND_PREVIEW_LIMIT)),
        "sleep_and_watch" => arguments
            .get("label")
            .or_else(|| arguments.get("title"))
            .or_else(|| arguments.get("resume_goal"))
            .or_else(|| arguments.get("goal"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, COMMAND_PREVIEW_LIMIT)),
        _ => None,
    }
}

/// Converts a tool invocation into a human-friendly OpenBot-style live activity label and
/// avatar activity tag (`"searching" | "reading" | "editing" | "browsing" | "running" | "delegating" | "thinking"`).
pub fn human_step_label(tool_name: &str, arguments: &Value, is_zh: bool) -> (String, &'static str) {
    if let Some((inner_name, inner_args)) = unwrap_meta_tool_call(tool_name, arguments) {
        return human_step_label(inner_name, inner_args, is_zh);
    }
    let lower = tool_name.to_ascii_lowercase();

    if lower == "sleep_and_watch" {
        if let Some(lbl) = arguments
            .get("label")
            .or_else(|| arguments.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let short = truncate_chars(lbl, 40);
            return (
                if is_zh {
                    format!("正在启动后台监听 · {short}")
                } else {
                    format!("Starting background watch · {short}")
                },
                "running",
            );
        }
        return (
            if is_zh {
                "正在启动后台监听".to_string()
            } else {
                "Starting background watch".to_string()
            },
            "running",
        );
    }
    if lower == "watch_list" {
        return (
            if is_zh {
                "正在查看后台监听任务".to_string()
            } else {
                "Listing background watches".to_string()
            },
            "reading",
        );
    }
    if lower == "watch_cancel" {
        return (
            if is_zh {
                "正在取消后台监听".to_string()
            } else {
                "Cancelling background watch".to_string()
            },
            "running",
        );
    }

    // 1. Shell / Computer terminal execution: inspect the underlying program (OpenBot step-labels.ts)
    if matches!(
        lower.as_str(),
        "terminal" | "shell_exec" | "computer_exec" | "process_exec"
    ) {
        if let Some(cmd) = extract_raw_command(arguments) {
            if let Some(labeled) = classify_shell_command(&cmd, is_zh) {
                return labeled;
            }
        }
        return (
            if is_zh {
                "正在执行命令".to_string()
            } else {
                "Running command".to_string()
            },
            "running",
        );
    }

    // 2. Task planning & checklist tools
    if matches!(lower.as_str(), "todo_write" | "plan_create" | "todo_read") {
        return (
            if is_zh {
                "正在更新任务清单".to_string()
            } else {
                "Updating task list".to_string()
            },
            "thinking",
        );
    }

    // 3. Web search & fetch
    if lower == "web_search" || lower.contains("search_web") {
        if let Some(q) = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let quoted = quote_token(q);
            return (
                if is_zh {
                    format!("正在搜索“{quoted}”")
                } else {
                    format!("Searching for \"{quoted}\"")
                },
                "searching",
            );
        }
        return (
            if is_zh {
                "正在搜索网页".to_string()
            } else {
                "Searching the web".to_string()
            },
            "searching",
        );
    }
    if lower == "web_extract" || lower == "web_fetch" {
        if let Some(host) = arguments
            .get("url")
            .and_then(Value::as_str)
            .and_then(extract_url_host)
        {
            return (
                if is_zh {
                    format!("正在读取 {host}")
                } else {
                    format!("Reading {host}")
                },
                "browsing",
            );
        }
        return (
            if is_zh {
                "正在获取网页内容".to_string()
            } else {
                "Fetching web page".to_string()
            },
            "browsing",
        );
    }

    // 4. Built-in browser automation
    if lower.starts_with("browser_") {
        let label = match lower.as_str() {
            "browser_navigate" => {
                if let Some(host) = arguments
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(extract_url_host)
                {
                    if is_zh {
                        format!("正在打开 {host}")
                    } else {
                        format!("Opening {host}")
                    }
                } else if is_zh {
                    "正在打开网页".to_string()
                } else {
                    "Opening web page".to_string()
                }
            }
            "browser_download" => {
                let target = arguments
                    .get("filename")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| {
                        arguments
                            .get("url")
                            .and_then(Value::as_str)
                            .and_then(extract_url_host)
                    });
                if let Some(t) = target {
                    if is_zh {
                        format!("正在下载 {t}")
                    } else {
                        format!("Downloading {t}")
                    }
                } else if is_zh {
                    "正在下载网页文件".to_string()
                } else {
                    "Downloading web file".to_string()
                }
            }
            "browser_snapshot" | "browser_extract_text" | "browser_screenshot" => {
                if is_zh {
                    "正在查看网页内容".to_string()
                } else {
                    "Reading web page".to_string()
                }
            }
            "browser_click" => {
                if is_zh {
                    "正在点击网页元素".to_string()
                } else {
                    "Clicking on page".to_string()
                }
            }
            "browser_hover" => {
                if is_zh {
                    "正在悬停网页元素".to_string()
                } else {
                    "Hovering on page".to_string()
                }
            }
            "browser_type" | "browser_press_key" | "vault_fill" => {
                if is_zh {
                    "正在填写网页表单".to_string()
                } else {
                    "Typing on page".to_string()
                }
            }
            "browser_select_option" | "browser_select" => {
                if is_zh {
                    "正在选择下拉选项".to_string()
                } else {
                    "Selecting dropdown option".to_string()
                }
            }
            "browser_batch" => {
                if is_zh {
                    "正在批量执行网页操作".to_string()
                } else {
                    "Running batch browser actions".to_string()
                }
            }
            "browser_evaluate" => {
                if is_zh {
                    "正在读取网页状态".to_string()
                } else {
                    "Inspecting page state".to_string()
                }
            }
            "browser_wait_for" | "browser_wait" => {
                if is_zh {
                    "正在等待网页响应".to_string()
                } else {
                    "Waiting for page update".to_string()
                }
            }
            "browser_tabs" => {
                let action = arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("list")
                    .trim()
                    .to_ascii_lowercase();
                match action.as_str() {
                    "create" => {
                        if let Some(host) = arguments
                            .get("url")
                            .and_then(Value::as_str)
                            .and_then(extract_url_host)
                        {
                            if is_zh {
                                format!("正在新建标签页打开 {host}")
                            } else {
                                format!("Opening {host} in new tab")
                            }
                        } else if is_zh {
                            "正在新建浏览器标签页".to_string()
                        } else {
                            "Opening new browser tab".to_string()
                        }
                    }
                    "switch" => {
                        if is_zh {
                            "正在切换浏览器标签页".to_string()
                        } else {
                            "Switching browser tab".to_string()
                        }
                    }
                    "close" => {
                        if is_zh {
                            "正在关闭浏览器标签页".to_string()
                        } else {
                            "Closing browser tab".to_string()
                        }
                    }
                    _ => {
                        if is_zh {
                            "正在查看浏览器标签页".to_string()
                        } else {
                            "Listing browser tabs".to_string()
                        }
                    }
                }
            }
            "browser_request_takeover" => {
                if is_zh {
                    "等待你在浏览器中确认".to_string()
                } else {
                    "Waiting for browser takeover".to_string()
                }
            }
            _ => {
                if is_zh {
                    "正在操作内置浏览器".to_string()
                } else {
                    "Using browser".to_string()
                }
            }
        };
        return (label, "browsing");
    }

    // 5. File read / write / search / patch
    if lower == "read_file" || lower == "computer_file" {
        if let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let fname = file_basename(path);
            let is_write = arguments
                .get("action")
                .and_then(Value::as_str)
                .is_some_and(|a| matches!(a, "write" | "delete" | "edit"));
            if is_write {
                return (
                    if is_zh {
                        format!("正在修改 {fname}")
                    } else {
                        format!("Editing {fname}")
                    },
                    "editing",
                );
            }
            return (
                if is_zh {
                    format!("正在读取 {fname}")
                } else {
                    format!("Reading {fname}")
                },
                "reading",
            );
        }
        return (
            if is_zh {
                "正在读取文件".to_string()
            } else {
                "Reading files".to_string()
            },
            "reading",
        );
    }
    if matches!(lower.as_str(), "write_file" | "patch" | "edit_file") {
        if let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let fname = file_basename(path);
            return (
                if is_zh {
                    format!("正在修改 {fname}")
                } else {
                    format!("Editing {fname}")
                },
                "editing",
            );
        }
        return (
            if is_zh {
                "正在修改文件".to_string()
            } else {
                "Making changes".to_string()
            },
            "editing",
        );
    }
    if matches!(lower.as_str(), "search_files" | "grep" | "glob") {
        if let Some(q) = arguments
            .get("pattern")
            .or_else(|| arguments.get("query"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let quoted = quote_token(q);
            return (
                if is_zh {
                    format!("正在搜索“{quoted}”")
                } else {
                    format!("Searching for \"{quoted}\"")
                },
                "searching",
            );
        }
        return (
            if is_zh {
                "正在搜索文件".to_string()
            } else {
                "Searching files".to_string()
            },
            "searching",
        );
    }

    // 6. Computer screen / GUI control
    if lower == "computer_launch_app" {
        let is_kill = arguments
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| a.eq_ignore_ascii_case("kill"));
        let target = arguments
            .get("target")
            .or_else(|| arguments.get("bundle_id"))
            .or_else(|| arguments.get("app"))
            .or_else(|| arguments.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let label = match (is_kill, target) {
            (true, Some(t)) if is_zh => format!("正在关闭应用 {}", quote_token(t)),
            (true, Some(t)) => format!("Closing {}", quote_token(t)),
            (true, None) if is_zh => "正在关闭桌面应用".to_string(),
            (true, None) => "Closing desktop app".to_string(),
            (false, Some(t)) if is_zh => format!("正在打开应用 {}", quote_token(t)),
            (false, Some(t)) => format!("Launching {}", quote_token(t)),
            (false, None) if is_zh => "正在打开桌面应用".to_string(),
            (false, None) => "Launching desktop app".to_string(),
        };
        return (label, "running");
    }
    if lower == "computer_windows" {
        let label = if let Some(pid) = arguments.get("pid").and_then(Value::as_u64) {
            if is_zh {
                format!("正在查看桌面窗口列表 (PID {pid})")
            } else {
                format!("Listing desktop windows (PID {pid})")
            }
        } else if is_zh {
            "正在查看桌面窗口列表".to_string()
        } else {
            "Listing desktop windows".to_string()
        };
        return (label, "reading");
    }
    if lower == "computer_window_state" {
        let label = if let Some(q) = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let shown = quote_token(q);
            if is_zh {
                format!("正在查找窗口元素“{shown}”")
            } else {
                format!("Inspecting window for \"{shown}\"")
            }
        } else if arguments
            .get("capture_mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("vision"))
            || arguments
                .get("include_accessibility_tree")
                .and_then(Value::as_bool)
                == Some(false)
        {
            if is_zh {
                "正在截取窗口画面".to_string()
            } else {
                "Capturing window view".to_string()
            }
        } else if is_zh {
            "正在读取窗口界面状态".to_string()
        } else {
            "Inspecting window UI".to_string()
        };
        return (label, "reading");
    }
    if lower == "computer_run_steps" {
        let count = arguments
            .get("steps")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let label = if count > 0 {
            if is_zh {
                format!("正在批量执行桌面操作 ({count} 步)")
            } else {
                format!("Running desktop sequence ({count} steps)")
            }
        } else if is_zh {
            "正在批量执行桌面操作".to_string()
        } else {
            "Running desktop sequence".to_string()
        };
        return (label, "running");
    }
    if lower == "computer_window_manage" {
        let op = arguments
            .get("op")
            .or_else(|| arguments.get("action"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let label = match op {
            Some(o) if is_zh => format!("正在调整桌面窗口 ({o})"),
            Some(o) => format!("Managing window ({o})"),
            None if is_zh => "正在调整桌面窗口".to_string(),
            None => "Managing desktop window".to_string(),
        };
        return (label, "running");
    }
    if lower == "computer_invoke_menu" {
        let path_str = arguments
            .get("path")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" › ")
            })
            .filter(|s| !s.is_empty());
        let label = match path_str {
            Some(p) if is_zh => format!("正在点击应用菜单 {}", quote_token(&p)),
            Some(p) => format!("Invoking menu {}", quote_token(&p)),
            None if is_zh => "正在点击应用菜单".to_string(),
            None => "Invoking app menu".to_string(),
        };
        return (label, "running");
    }
    if lower == "computer_clipboard" {
        let is_write = arguments
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|o| o.eq_ignore_ascii_case("write"));
        let label = match (is_write, is_zh) {
            (true, true) => "正在写入剪贴板".to_string(),
            (true, false) => "Writing clipboard".to_string(),
            (false, true) => "正在读取剪贴板".to_string(),
            (false, false) => "Reading clipboard".to_string(),
        };
        return (label, if is_write { "editing" } else { "reading" });
    }
    if lower == "computer_verify_state" {
        return (
            if is_zh {
                "正在验证窗口状态".to_string()
            } else {
                "Verifying window state".to_string()
            },
            "reading",
        );
    }
    if lower == "computer_screen" || lower == "computer_use" {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let label = match action {
            Some(a) if is_zh => format!("正在操作桌面界面 ({a})"),
            Some(a) => format!("Operating desktop UI ({a})"),
            None if is_zh => "正在查看并操作电脑屏幕".to_string(),
            None => "Working on desktop screen".to_string(),
        };
        return (label, "running");
    }
    if matches!(
        lower.as_str(),
        "computer_list" | "computer_status" | "computer_capabilities"
    ) {
        return (
            if is_zh {
                "正在检查电脑连接状态".to_string()
            } else {
                "Checking computer status".to_string()
            },
            "reading",
        );
    }
    if lower.starts_with("computer_") {
        return (
            if is_zh {
                "正在操作本机桌面".to_string()
            } else {
                "Operating local desktop".to_string()
            },
            "running",
        );
    }

    // 7. Memory & skills
    if lower.starts_with("memory") || lower == "session_search" {
        return (
            if is_zh {
                "正在检索记忆".to_string()
            } else {
                "Checking memory".to_string()
            },
            "searching",
        );
    }
    if lower.starts_with("skill_") {
        return (
            if is_zh {
                "正在加载技能".to_string()
            } else {
                "Loading skill".to_string()
            },
            "reading",
        );
    }

    // 8. Subagents / teammate handoffs
    if lower.contains("delegate") || lower.contains("subagent") || lower == "send_to_agent" {
        return (
            if is_zh {
                "正在协调子助手处理".to_string()
            } else {
                "Coordinating with teammate".to_string()
            },
            "delegating",
        );
    }

    // 9. MiniApp / WebMCP (including first-class projected `miniapp__<short>__<tool>` tools)
    if let Some(rest) = tool_name.strip_prefix(fabushi_harness::miniapp::PROJECTED_TOOL_PREFIX) {
        let (fallback_short, fallback_raw) = rest
            .split_once("__")
            .unwrap_or(("miniapp", rest));
        let app_label = arguments
            .get("miniapp_title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_short);
        let raw_tool = arguments
            .get("raw_tool_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_raw);
        let clean_app = quote_token(app_label);
        let clean_tool = quote_token(raw_tool);
        return (
            if is_zh {
                format!("正在操作 {clean_app} · {clean_tool}")
            } else {
                format!("Using {clean_app} · {clean_tool}")
            },
            "browsing",
        );
    }
    if lower == "webmcp_read_resource" {
        if let Some(uri) = arguments
            .get("resource_uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let shown = quote_token(uri);
            return (
                if is_zh {
                    format!("正在读取小程序资源 {shown}")
                } else {
                    format!("Reading Mini App resource {shown}")
                },
                "reading",
            );
        }
        return (
            if is_zh {
                "正在读取小程序资源".to_string()
            } else {
                "Reading Mini App resource".to_string()
            },
            "reading",
        );
    }
    if lower == "webmcp_call_tool" {
        if let Some(sub) = arguments
            .get("tool_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let shown = quote_token(sub);
            return (
                if is_zh {
                    format!("正在调用小程序工具 {shown}")
                } else {
                    format!("Calling Mini App tool {shown}")
                },
                "browsing",
            );
        }
    }
    if lower == "webmcp_tabs" {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("list");
        let label = match action {
            "focus" | "switch" | "select" => {
                if is_zh {
                    "正在切换工作区标签页"
                } else {
                    "Switching workspace tab"
                }
            }
            "close" => {
                if is_zh {
                    "正在关闭工作区标签页"
                } else {
                    "Closing workspace tab"
                }
            }
            _ => {
                if is_zh {
                    "正在查看已打开的标签页"
                } else {
                    "Listing open workspace tabs"
                }
            }
        };
        return (label.to_string(), "browsing");
    }
    if lower == "launch_miniapp" {
        let is_plugin = arguments
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k.eq_ignore_ascii_case("plugin"))
            || arguments.get("offline").and_then(Value::as_bool) == Some(true)
            || arguments
                .get("mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("offline"));
        let label = if is_plugin {
            if is_zh { "正在打开插件" } else { "Opening Plugin" }
        } else if is_zh {
            "正在打开小程序"
        } else {
            "Opening Mini App"
        };
        return (label.to_string(), "browsing");
    }
    if lower == "miniapp_request_takeover" {
        return (
            if is_zh {
                "等待你在小程序/插件中操作".to_string()
            } else {
                "Waiting for Mini App / Plugin takeover".to_string()
            },
            "browsing",
        );
    }
    if lower.starts_with("webmcp_") || lower.contains("miniapp") {
        return (
            if is_zh {
                "正在操作小程序/插件".to_string()
            } else {
                "Operating Mini App / Plugin".to_string()
            },
            "browsing",
        );
    }

    // Fallback
    (
        if is_zh {
            format!("正在执行 {tool_name}")
        } else {
            format!("Running {tool_name}")
        },
        "running",
    )
}

/// OpenBot-style post-tool transition status shown while the LLM digests tool output.
pub fn tool_review_label(tool_name: &str, is_zh: bool) -> String {
    let lower = tool_name.to_ascii_lowercase();
    if lower.starts_with("browser_") {
        return if is_zh {
            "正在查看页面结果…".to_string()
        } else {
            "Reviewing page…".to_string()
        };
    }
    if lower.starts_with("webmcp_")
        || lower.starts_with(fabushi_harness::miniapp::PROJECTED_TOOL_PREFIX)
        || lower.contains("miniapp")
    {
        return if is_zh {
            "正在查看小程序返回结果…".to_string()
        } else {
            "Reviewing Mini App result…".to_string()
        };
    }
    if lower == "web_search" || lower == "web_extract" {
        return if is_zh {
            "正在整理搜索结果…".to_string()
        } else {
            "Reviewing sources…".to_string()
        };
    }
    if is_zh {
        "正在查看执行结果…".to_string()
    } else {
        "Reviewing results…".to_string()
    }
}

/// Converts a live in-progress step label into a truthful completed/failed label once
/// `HermesEvent::ToolResult` arrives, enriching desktop window observations with the real
/// window title / app name or window count returned by the tool.
pub fn completed_step_label(
    in_progress_label: &str,
    tool_name: &str,
    output: &str,
    success: bool,
    is_zh: bool,
) -> String {
    let lower = tool_name.to_ascii_lowercase();
    if !success {
        let base = strip_in_progress_prefix(in_progress_label, is_zh);
        return if is_zh {
            format!("执行失败 · {base}")
        } else {
            format!("Failed · {base}")
        };
    }

    if lower == "computer_window_state" {
        if let Some(title) = extract_window_state_label_from_output(output) {
            return if is_zh {
                format!("已读取窗口 · {}", quote_token(&title))
            } else {
                format!("Inspected window · {}", quote_token(&title))
            };
        }
    } else if lower == "computer_windows" {
        if let Some(count) = extract_windows_count_from_output(output) {
            return if is_zh {
                format!("已查看桌面窗口列表 ({count} 个窗口)")
            } else {
                format!("Listed {count} desktop windows")
            };
        }
    }

    if is_zh {
        if let Some(rest) = in_progress_label.strip_prefix("正在") {
            return format!("已{rest}");
        }
        if let Some(rest) = in_progress_label.strip_prefix("等待") {
            return format!("已完成{rest}");
        }
        return in_progress_label.to_string();
    }

    const EN_REPLACEMENTS: &[(&str, &str)] = &[
        ("Running ", "Ran "),
        ("Opening ", "Opened "),
        ("Launching ", "Launched "),
        ("Closing ", "Closed "),
        ("Inspecting ", "Inspected "),
        ("Listing ", "Listed "),
        ("Checking ", "Checked "),
        ("Searching ", "Searched "),
        ("Looking ", "Looked "),
        ("Reading ", "Read "),
        ("Editing ", "Edited "),
        ("Writing ", "Wrote "),
        ("Capturing ", "Captured "),
        ("Controlling ", "Controlled "),
        ("Clicking ", "Clicked "),
        ("Hovering ", "Hovered "),
        ("Typing ", "Typed "),
        ("Selecting ", "Selected "),
        ("Fetching ", "Fetched "),
        ("Downloading ", "Downloaded "),
        ("Managing ", "Managed "),
        ("Invoking ", "Invoked "),
        ("Verifying ", "Verified "),
        ("Operating ", "Operated "),
        ("Working ", "Worked "),
        ("Updating ", "Updated "),
        ("Loading ", "Loaded "),
        ("Cleaning ", "Cleaned "),
        ("Measuring ", "Measured "),
        ("Using ", "Used "),
        ("Calling ", "Called "),
        ("Switching ", "Switched "),
        ("Coordinating ", "Coordinated "),
        ("Waiting ", "Completed waiting "),
    ];
    for (prefix, replacement) in EN_REPLACEMENTS {
        if let Some(rest) = in_progress_label.strip_prefix(prefix) {
            return format!("{replacement}{rest}");
        }
    }
    in_progress_label.to_string()
}

/// Optionally refines a completed step's detail subtitle with verified metadata from `output`
/// (e.g., actual window title/app name or failure snippet) when no richer detail was present.
pub fn enrich_completed_step_detail(
    existing_detail: Option<&str>,
    tool_name: &str,
    output: &str,
    success: bool,
) -> Option<String> {
    let existing_clean = existing_detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if !success {
        return existing_clean;
    }
    let lower = tool_name.to_ascii_lowercase();
    if lower == "computer_window_state" {
        if let Some(title) = extract_window_state_label_from_output(output) {
            return match existing_clean {
                Some(prev) if !prev.contains(&title) => Some(truncate_chars(
                    &format!("{title} · {prev}"),
                    COMMAND_PREVIEW_LIMIT,
                )),
                Some(prev) => Some(prev),
                None => Some(truncate_chars(&title, COMMAND_PREVIEW_LIMIT)),
            };
        }
    }
    existing_clean
}

fn strip_in_progress_prefix<'a>(label: &'a str, is_zh: bool) -> &'a str {
    if is_zh {
        label
            .strip_prefix("正在执行 ")
            .or_else(|| label.strip_prefix("正在运行 "))
            .or_else(|| label.strip_prefix("正在"))
            .unwrap_or(label)
    } else {
        label
            .strip_prefix("Running ")
            .unwrap_or(label)
    }
}

fn extract_window_state_label_from_output(output: &str) -> Option<String> {
    let val: Value = serde_json::from_str(output.trim()).ok()?;
    let snap = val.get("snapshot").unwrap_or(&val);
    let app = snap
        .get("app_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = snap
        .get("title")
        .or_else(|| snap.get("window_title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (app, title) {
        (Some(a), Some(t)) if !t.eq_ignore_ascii_case(a) => Some(format!("{a} — {t}")),
        (_, Some(t)) => Some(t.to_string()),
        (Some(a), None) => Some(a.to_string()),
        (None, None) => None,
    }
}

fn extract_windows_count_from_output(output: &str) -> Option<usize> {
    let val: Value = serde_json::from_str(output.trim()).ok()?;
    val.get("windows")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .or_else(|| val.as_array().map(|a| a.len()))
}

fn extract_raw_command(arguments: &Value) -> Option<String> {
    arguments
        .get("command")
        .or_else(|| arguments.get("cmd"))
        .and_then(|v| {
            v.as_str().map(ToString::to_string).or_else(|| {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            })
        })
}

fn classify_shell_command(raw: &str, is_zh: bool) -> Option<(String, &'static str)> {
    let stripped = strip_shell_wrapper(raw.trim());
    for segment in split_shell_segments(stripped) {
        let pipe_head = segment.split('|').next().unwrap_or("").trim();
        let mut words = split_shell_words(pipe_head);
        while let Some(first) = words.first() {
            let is_prefix = matches!(
                first.as_str(),
                "sudo" | "time" | "nice" | "command" | "exec" | "env" | "nohup" | "timeout" | "&"
            );
            let is_env_assign = is_shell_env_assignment(first);
            if is_prefix || is_env_assign {
                words.remove(0);
            } else {
                break;
            }
        }
        let Some(first) = words.first() else {
            continue;
        };
        if first.starts_with('$') || first.starts_with('{') {
            continue;
        }
        let clean_first = first.trim_matches(|c| c == '\'' || c == '"');
        let prog = Path::new(clean_first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(clean_first);
        if prog.is_empty() {
            continue;
        }
        let prog_lower = prog.to_ascii_lowercase();
        if matches!(
            prog_lower.as_str(),
            "cd" | "export" | "set" | "source" | "pushd" | "set-location" | "sl" | "push-location"
        ) {
            continue;
        }
        let args = &words[1..];
        return Some(program_label(prog, &prog_lower, args, is_zh));
    }
    None
}

fn program_label(
    prog: &str,
    prog_lower: &str,
    args: &[String],
    is_zh: bool,
) -> (String, &'static str) {
    match prog_lower {
        "du" => (
            if is_zh {
                "正在统计文件夹大小".to_string()
            } else {
                "Measuring folder sizes".to_string()
            },
            "reading",
        ),
        "df" => (
            if is_zh {
                "正在检查磁盘空间".to_string()
            } else {
                "Checking disk space".to_string()
            },
            "reading",
        ),
        "ps" | "top" | "htop" | "lsof" | "pgrep" | "vm_stat" | "iostat" | "uptime" | "pmset"
        | "sysctl" | "memory_pressure" => (
            if is_zh {
                "正在检查进程与内存".to_string()
            } else {
                "Checking processes and memory".to_string()
            },
            "reading",
        ),
        "rg" | "grep" | "ag" | "ack" | "git-grep" => (
            if is_zh {
                "正在搜索文件内容".to_string()
            } else {
                "Searching file contents".to_string()
            },
            "searching",
        ),
        "ls" | "find" | "fd" | "tree" | "mdfind" | "locate" => {
            let path_arg = args.iter().find(|a| !a.starts_with('-'));
            if let Some(p) = path_arg.filter(|_| prog_lower != "find") {
                let shown = quote_token(p.trim_matches(|c| c == '\'' || c == '"'));
                (
                    if is_zh {
                        format!("正在查看目录 {shown}")
                    } else {
                        format!("Listing {shown}")
                    },
                    "reading",
                )
            } else {
                (
                    if is_zh {
                        "正在查找文件".to_string()
                    } else {
                        "Looking through files".to_string()
                    },
                    "searching",
                )
            }
        }
        "cat" | "head" | "tail" | "less" | "more" | "bat" | "sed" | "awk" | "jq" | "wc"
        | "file" | "stat" => {
            let file_arg = args
                .iter()
                .rev()
                .find(|a| !a.starts_with('-') && (a.contains('.') || a.contains('/')));
            if let Some(p) = file_arg {
                let fname = file_basename(p);
                (
                    if is_zh {
                        format!("正在读取 {fname}")
                    } else {
                        format!("Reading {fname}")
                    },
                    "reading",
                )
            } else {
                (
                    if is_zh {
                        "正在读取文件内容".to_string()
                    } else {
                        "Reading files".to_string()
                    },
                    "reading",
                )
            }
        }
        "rm" | "rmdir" | "mv" | "cp" | "trash" => (
            if is_zh {
                "正在清理或整理文件".to_string()
            } else {
                "Cleaning or organizing files".to_string()
            },
            "editing",
        ),
        "git" => {
            let sub = args
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(String::as_str);
            if matches!(
                sub,
                Some("status" | "log" | "diff" | "show" | "blame" | "branch")
            ) {
                (
                    if is_zh {
                        "正在检查 Git 状态".to_string()
                    } else {
                        "Checking Git status".to_string()
                    },
                    "reading",
                )
            } else {
                (
                    if is_zh {
                        "正在运行 git".to_string()
                    } else {
                        "Running git".to_string()
                    },
                    "running",
                )
            }
        }
        "curl" | "wget" => {
            if let Some(host) = args.iter().find_map(|a| extract_url_host(a)) {
                (
                    if is_zh {
                        format!("正在请求 {host}")
                    } else {
                        format!("Fetching {host}")
                    },
                    "browsing",
                )
            } else {
                (
                    if is_zh {
                        format!("正在运行 {prog}")
                    } else {
                        format!("Running {prog}")
                    },
                    "running",
                )
            }
        }
        "osascript" => {
            let joined = args.join(" ");
            let target_app = extract_applescript_app_target(&joined);
            let label = match target_app {
                Some(app) if is_zh => format!("正在通过 AppleScript 操作 {}", quote_token(&app)),
                Some(app) => format!("Controlling {} via AppleScript", quote_token(&app)),
                None if is_zh => "正在运行 AppleScript 脚本".to_string(),
                None => "Running AppleScript".to_string(),
            };
            (label, "running")
        }
        "open" => {
            let target = args
                .iter()
                .rev()
                .find(|a| !a.starts_with('-'))
                .map(|s| s.trim_matches(|c| c == '\'' || c == '"'))
                .filter(|s| !s.is_empty());
            if let Some(t) = target {
                if let Some(host) = extract_url_host(t) {
                    (
                        if is_zh {
                            format!("正在打开 {host}")
                        } else {
                            format!("Opening {host}")
                        },
                        "browsing",
                    )
                } else {
                    (
                        if is_zh {
                            format!("正在打开 {}", quote_token(t))
                        } else {
                            format!("Opening {}", quote_token(t))
                        },
                        "running",
                    )
                }
            } else {
                (
                    if is_zh {
                        "正在打开系统项目".to_string()
                    } else {
                        "Opening system item".to_string()
                    },
                    "running",
                )
            }
        }
        _ => {
            let q = quote_token(prog);
            (
                if is_zh {
                    format!("正在运行 {q}")
                } else {
                    format!("Running {q}")
                },
                "running",
            )
        }
    }
}

fn extract_applescript_app_target(script: &str) -> Option<String> {
    let lower = script.to_ascii_lowercase();
    for marker in ["application \"", "application '", "process \"", "process '"] {
        if let Some(idx) = lower.find(marker) {
            let start = idx + marker.len();
            let quote = marker.as_bytes()[marker.len() - 1] as char;
            if let Some(rest) = script.get(start..) {
                if let Some(end) = rest.find(quote) {
                    let candidate = rest[..end].trim();
                    if !candidate.is_empty() {
                        return Some(candidate.to_string());
                    }
                }
            }
        }
    }
    None
}

fn strip_shell_wrapper(cmd: &str) -> &str {
    for prefix in [
        "/bin/zsh -lc ",
        "/bin/zsh -c ",
        "zsh -lc ",
        "zsh -c ",
        "/bin/bash -lc ",
        "/bin/bash -c ",
        "bash -lc ",
        "bash -c ",
        "/bin/sh -lc ",
        "/bin/sh -c ",
        "sh -lc ",
        "sh -c ",
    ] {
        if let Some(rest) = cmd.strip_prefix(prefix) {
            return rest.trim_matches(|c| c == '\'' || c == '"');
        }
    }
    cmd
}

fn split_shell_segments(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b';' | b'\n' if !in_single && !in_double => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            b'&' if !in_single && !in_double && i + 1 < bytes.len() && bytes[i + 1] == b'&' => {
                out.push(&s[start..i]);
                i += 1;
                start = i + 1;
            }
            b'|' if !in_single && !in_double && i + 1 < bytes.len() && bytes[i + 1] == b'|' => {
                out.push(&s[start..i]);
                i += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn split_shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    for ch in s.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(ch);
            }
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_shell_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn extract_url_host(raw: &str) -> Option<String> {
    let cleaned = raw.trim().trim_matches(|c| c == '\'' || c == '"');
    let rest = cleaned
        .strip_prefix("https://")
        .or_else(|| cleaned.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some(truncate_chars(host, QUOTE_LIMIT))
}

fn file_basename(raw: &str) -> String {
    let cleaned = raw.trim().trim_matches(|c| c == '\'' || c == '"');
    let base = Path::new(cleaned)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cleaned);
    quote_token(base)
}

fn quote_token(raw: &str) -> String {
    truncate_chars(&redact_inline_secrets(raw.trim()), QUOTE_LIMIT)
}

fn redact_inline_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in ["sk-", "ghp_", "gho_", "xoxb-", "AIza"] {
        while let Some(pos) = out.find(prefix) {
            let end = out[pos..]
                .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '&'))
                .map(|off| pos + off)
                .unwrap_or(out.len());
            if end.saturating_sub(pos) >= 12 {
                out.replace_range(pos..end, "[REDACTED]");
            } else {
                break;
            }
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cua_and_osascript_steps_produce_human_labels_and_details() {
        let (launch_zh, _) = human_step_label(
            "computer_launch_app",
            &json!({"target": "Google Chrome"}),
            true,
        );
        assert_eq!(launch_zh, "正在打开应用 Google Chrome");
        assert_eq!(
            extract_step_detail(
                "computer_launch_app",
                &json!({"target": "Google Chrome", "urls": ["https://mp.weixin.qq.com/"]})
            )
            .as_deref(),
            Some("Google Chrome · https://mp.weixin.qq.com/")
        );

        let (ws_zh, _) = human_step_label(
            "computer_window_state",
            &json!({"pid": 1234, "window_id": 567, "capture_mode": "som"}),
            true,
        );
        assert_eq!(ws_zh, "正在读取窗口界面状态");
        assert_eq!(
            extract_step_detail(
                "computer_window_state",
                &json!({"pid": 1234, "window_id": 567, "capture_mode": "som"})
            )
            .as_deref(),
            Some("PID 1234 · #567 · som")
        );

        let (osa_zh, _) = human_step_label(
            "terminal",
            &json!({"command": "osascript -e 'tell application \"Google Chrome\" to get URL of active tab of front window'"}),
            true,
        );
        assert_eq!(osa_zh, "正在通过 AppleScript 操作 Google Chrome");

        let (tabs_zh, _) = human_step_label(
            "browser_tabs",
            &json!({"action": "create", "url": "https://gemini.google.com/app"}),
            true,
        );
        assert_eq!(tabs_zh, "正在新建标签页打开 gemini.google.com");
        assert_eq!(
            extract_step_detail(
                "browser_tabs",
                &json!({"action": "create", "url": "https://gemini.google.com/app"})
            )
            .as_deref(),
            Some("https://gemini.google.com/app")
        );
    }

    #[test]
    fn completed_step_labels_transition_and_enrich_window_titles() {
        let done_ws = completed_step_label(
            "正在读取窗口界面状态",
            "computer_window_state",
            r#"{"snapshot":{"app_name":"Google Chrome","title":"微信公众平台"}}"#,
            true,
            true,
        );
        assert_eq!(done_ws, "已读取窗口 · Google Chrome — 微信公众平台");
        assert_eq!(
            enrich_completed_step_detail(
                Some("PID 1234 · #567"),
                "computer_window_state",
                r#"{"snapshot":{"app_name":"Google Chrome","title":"微信公众平台"}}"#,
                true,
            )
            .as_deref(),
            Some("Google Chrome — 微信公众平台 · PID 1234 · #567")
        );

        let done_wins = completed_step_label(
            "正在查看桌面窗口列表",
            "computer_windows",
            r#"{"windows":[{"window_id":1},{"window_id":2},{"window_id":3}]}"#,
            true,
            true,
        );
        assert_eq!(done_wins, "已查看桌面窗口列表 (3 个窗口)");

        assert_eq!(
            completed_step_label(
                "正在通过 AppleScript 操作 Google Chrome",
                "terminal",
                "",
                true,
                true,
            ),
            "已通过 AppleScript 操作 Google Chrome"
        );
        assert_eq!(
            completed_step_label("Opening gemini.google.com", "browser_navigate", "", true, false),
            "Opened gemini.google.com"
        );
        assert_eq!(
            completed_step_label(
                "正在读取窗口界面状态",
                "computer_window_state",
                "timeout",
                false,
                true,
            ),
            "执行失败 · 读取窗口界面状态"
        );
    }

    #[test]
    fn meta_tool_call_unwraps_inner_tool_label_and_detail() {
        let args = json!({
            "name": "browser_navigate",
            "arguments": { "url": "https://gemini.google.com/app/5abc" }
        });
        let (lbl_zh, kind) = human_step_label("tool_call", &args, true);
        assert_eq!(lbl_zh, "正在打开 gemini.google.com");
        assert_eq!(kind, "browsing");
        assert_eq!(
            extract_step_detail("tool_call", &args).as_deref(),
            Some("https://gemini.google.com/app/5abc")
        );
        assert_eq!(
            completed_step_label(&lbl_zh, "tool_call", "", true, true),
            "已打开 gemini.google.com"
        );

        let (watch_zh, _) = human_step_label(
            "sleep_and_watch",
            &json!({ "label": "等待《金刚经》开场动画渲染" }),
            true,
        );
        assert_eq!(watch_zh, "正在启动后台监听 · 等待《金刚经》开场动画渲染");
        assert_eq!(
            extract_step_detail(
                "sleep_and_watch",
                &json!({ "label": "等待《金刚经》开场动画渲染" })
            )
            .as_deref(),
            Some("等待《金刚经》开场动画渲染")
        );
    }
}

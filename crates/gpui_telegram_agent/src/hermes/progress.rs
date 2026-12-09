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

/// Converts a tool invocation into a human-friendly OpenBot-style live activity label and
/// avatar activity tag (`"searching" | "reading" | "editing" | "browsing" | "running" | "delegating" | "thinking"`).
pub fn human_step_label(tool_name: &str, arguments: &Value, is_zh: bool) -> (String, &'static str) {
    let lower = tool_name.to_ascii_lowercase();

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
    if lower == "computer_screen" || lower == "computer_use" {
        return (
            if is_zh {
                "正在查看并操作电脑屏幕".to_string()
            } else {
                "Working on desktop screen".to_string()
            },
            "running",
        );
    }
    if lower == "computer_list" || lower == "computer_status" {
        return (
            if is_zh {
                "正在检查电脑连接状态".to_string()
            } else {
                "Checking computer status".to_string()
            },
            "reading",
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

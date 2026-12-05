//! Autonomous turn continuation, premature-stop detection (OpenBot + Codex parity),
//! parallel read-only tool classification, and Codex-style head+tail middle truncation.

use super::toolsets::HermesToolSpec;

/// Default maximum automatic in-turn continuations before letting the turn converge.
pub const DEFAULT_MAX_CONTINUATIONS: usize = 12;

/// Maximum consecutive idle continuation rounds (no tool calls and no plan progress)
/// before stopping automatically (matches OpenBot `IDLE_TURN_LIMIT = 2`).
pub const IDLE_TURN_LIMIT: usize = 2;

/// Maximum consecutive commentary-only / partial-answer continuations without tool calls.
pub const MAX_COMMENTARY_ONLY_CONTINUATIONS: usize = 4;

/// Maximum automatic retries after an upstream `content_filter` incomplete response.
pub const MAX_CONTENT_FILTER_RETRIES: usize = 1;

/// Maximum character length of a single tool output sent into LLM context before
/// applying lossless spill-to-disk compaction and line-aligned head+tail truncation
/// (matches OpenBot `MCP_RESULT_TEXT_LIMIT = 40_000`).
pub const MAX_TOOL_OUTPUT_CHARS: usize = super::tool_output::DEFAULT_INLINE_TOOL_OUTPUT_CHARS;

/// Maximum character length considered for short next-step announcement heuristics.
const NEXT_STEP_ANSWER_MAX_CHARS: usize = 520;

/// Maximum character length considered when the turn already executed tools and ended
/// with a progress-only Chinese/English handoff.
const TOOL_PROGRESS_HANDOFF_MAX_CHARS: usize = 900;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationKind {
    /// Upstream Responses API signaled `end_turn: false` or `incomplete(interrupted)`.
    CodexEndTurnFalse,
    /// Upstream Responses API signaled `incomplete(content_filter)` — retry with guidance.
    CodexContentFilter,
    /// Upstream Responses API emitted only `commentary` / `partial_answer` without a `final_answer`.
    CodexCommentaryOnly,
    /// Active session plan / `todo_write` checklist still has pending or in-progress steps.
    OpenPlanSteps,
    /// Model announced next steps or asked "shall I continue?" mid-task instead of executing.
    PrematureStopHeuristic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinuationDecision {
    Finish,
    Continue {
        kind: ContinuationKind,
        nudge_prompt: String,
        promote_to_commentary: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ContinuationInput<'a> {
    pub answer: &'a str,
    pub end_turn: Option<bool>,
    pub commentary_only: bool,
    pub incomplete_reason: Option<&'a str>,
    pub open_plan_steps: &'a [String],
    pub tool_calls_count: usize,
    pub turn_awaits_user: bool,
    pub allow_heuristic_guard: bool,
}

/// Stateful per-turn autonomous continuation guard combining Codex's protocol-level
/// `end_turn` / `phase` / `incomplete_details` continuation with OpenBot's
/// `PlanContinuation` (open checklist tracking + premature-stop heuristics + idle-turn bound).
#[derive(Debug, Clone)]
pub struct AutonomousContinuationGuard {
    max_continuations: usize,
    continuations: usize,
    idle_turns: usize,
    commentary_continuations: usize,
    content_filter_retries: usize,
    prev_tool_calls_count: usize,
    prev_open_steps_sig: String,
    prev_answer: String,
}

impl Default for AutonomousContinuationGuard {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONTINUATIONS)
    }
}

impl AutonomousContinuationGuard {
    pub fn new(max_continuations: usize) -> Self {
        Self {
            max_continuations,
            continuations: 0,
            idle_turns: 0,
            commentary_continuations: 0,
            content_filter_retries: 0,
            prev_tool_calls_count: 0,
            prev_open_steps_sig: String::new(),
            prev_answer: String::new(),
        }
    }

    pub fn continuations(&self) -> usize {
        self.continuations
    }

    pub fn evaluate(&mut self, input: &ContinuationInput<'_>) -> ContinuationDecision {
        if input.turn_awaits_user {
            return ContinuationDecision::Finish;
        }

        let trimmed = input.answer.trim();
        let open_sig = input.open_plan_steps.join("\u{0000}");
        let progressed = if self.continuations == 0 {
            true
        } else {
            let tools_progressed = input.tool_calls_count > self.prev_tool_calls_count;
            let plan_progressed = open_sig != self.prev_open_steps_sig;
            let answer_changed = !trimmed.is_empty() && trimmed != self.prev_answer;
            plan_progressed || (tools_progressed && (answer_changed || trimmed.is_empty()))
        };

        if self.continuations > 0 {
            if progressed {
                self.idle_turns = 0;
            } else {
                self.idle_turns = self.idle_turns.saturating_add(1);
            }
        }

        // 1. Codex `incomplete(content_filter)` recovery (bounded retry with safe framing).
        if input
            .incomplete_reason
            .is_some_and(|r| r.eq_ignore_ascii_case("content_filter"))
        {
            if self.content_filter_retries < MAX_CONTENT_FILTER_RETRIES
                && self.continuations < self.max_continuations
            {
                self.content_filter_retries += 1;
                self.record_continuation(input.tool_calls_count, open_sig, trimmed);
                return ContinuationDecision::Continue {
                    kind: ContinuationKind::CodexContentFilter,
                    nudge_prompt: "[System Continuation] The previous response was interrupted by an upstream content filter. Re-approach the user's request cleanly using verified tool calls or provide a concise, safe, factual final answer."
                        .to_string(),
                    promote_to_commentary: false,
                };
            }
            return ContinuationDecision::Finish;
        }

        // Global convergence guards (never infinite-loop).
        if self.continuations >= self.max_continuations || self.idle_turns > IDLE_TURN_LIMIT {
            return ContinuationDecision::Finish;
        }

        // 2. Codex Responses protocol explicitly indicated the turn has NOT ended.
        let interrupted = input
            .incomplete_reason
            .is_some_and(|r| r.eq_ignore_ascii_case("interrupted"));
        if input.end_turn == Some(false) || interrupted {
            self.record_continuation(input.tool_calls_count, open_sig, trimmed);
            let nudge = if interrupted {
                "[System Continuation] The upstream stream was interrupted before finishing. Resume from the latest verified state and complete the user's request."
                    .to_string()
            } else {
                "[System Continuation] Continue executing the remaining work until the user's request is fully completed and verified, then deliver the final answer."
                    .to_string()
            };
            return ContinuationDecision::Continue {
                kind: ContinuationKind::CodexEndTurnFalse,
                nudge_prompt: nudge,
                promote_to_commentary: !trimmed.is_empty(),
            };
        }

        // 3. Codex Responses emitted only `commentary` / `partial_answer` without `final_answer`.
        if input.commentary_only {
            if self.commentary_continuations < MAX_COMMENTARY_ONLY_CONTINUATIONS {
                self.commentary_continuations += 1;
                self.record_continuation(input.tool_calls_count, open_sig, trimmed);
                return ContinuationDecision::Continue {
                    kind: ContinuationKind::CodexCommentaryOnly,
                    nudge_prompt: "[System Continuation] Your previous message was an interim commentary update, not a final answer. Continue executing the required tool calls to complete the task, or if everything is already verified done, deliver the final answer now."
                        .to_string(),
                    promote_to_commentary: true,
                };
            }
            return ContinuationDecision::Finish;
        }

        if !input.allow_heuristic_guard {
            return ContinuationDecision::Finish;
        }

        // Respect genuine user questions, sign-in/QR/2FA waits, and explicit approval prompts.
        if waits_for_user(trimmed) {
            return ContinuationDecision::Finish;
        }

        // 4. Open plan / checklist steps created or updated in this turn remain unfinished.
        if !input.open_plan_steps.is_empty() {
            // If we already nudged once on the same open steps with zero progress, don't nag forever.
            if self.continuations > 0 && !progressed && self.idle_turns >= 1 {
                return ContinuationDecision::Finish;
            }
            let remaining = input
                .open_plan_steps
                .iter()
                .take(6)
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n");
            let is_handoff = stopped_before_next_step(trimmed, input.tool_calls_count);
            self.record_continuation(input.tool_calls_count, open_sig, trimmed);
            return ContinuationDecision::Continue {
                kind: ContinuationKind::OpenPlanSteps,
                nudge_prompt: format!(
                    "[System Continuation] Your task checklist still has unfinished steps:\n{remaining}\n\n\
                     Continue executing the remaining steps now using tools, verify the real outcome, update your checklist (`todo_write`) as you complete them, and only stop once the full request is done or genuinely requires user action."
                ),
                promote_to_commentary: !trimmed.is_empty() && is_handoff,
            };
        }

        // 5. Bilingual (EN + ZH) premature-stop / next-step handoff heuristic (OpenBot parity).
        if stopped_before_next_step(trimmed, input.tool_calls_count) {
            self.record_continuation(input.tool_calls_count, open_sig, trimmed);
            return ContinuationDecision::Continue {
                kind: ContinuationKind::PrematureStopHeuristic,
                nudge_prompt: "[System Continuation] Do not stop mid-task to announce next steps or ask whether to continue work the user already requested. Immediately execute the next concrete tool call, verify the real end state (e.g. confirm the editor/page actually opened, action succeeded, or check passed), and finish the full request before replying."
                    .to_string(),
                promote_to_commentary: !trimmed.is_empty(),
            };
        }

        ContinuationDecision::Finish
    }

    fn record_continuation(
        &mut self,
        tool_calls_count: usize,
        open_sig: String,
        trimmed_answer: &str,
    ) {
        self.continuations += 1;
        self.prev_tool_calls_count = tool_calls_count;
        self.prev_open_steps_sig = open_sig;
        self.prev_answer = trimmed_answer.to_string();
    }
}

/// Returns `true` if the named tool intentionally yields control to the user or enters active sleep.
pub fn is_user_wait_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "clarify"
            | "browser_request_takeover"
            | "human_assist_qr"
            | "miniapp_request_takeover"
            | "sleep_and_watch"
    )
}

/// Returns `true` if the tool call actually yielded control to the user and expects the current
/// turn to pause/finish waiting for user input. When a blocking takeover/QR/vault checkpoint has
/// already been completed by the user (`resumed == true` / `qr_login_succeeded`), this returns
/// `false` so autonomous continuation remains active for the rest of the turn.
pub fn tool_yielded_to_user(
    tool_name: &str,
    success: bool,
    structured: Option<&serde_json::Value>,
) -> bool {
    match tool_name {
        "clarify" | "sleep_and_watch" => true,
        "browser_request_takeover" | "miniapp_request_takeover" => {
            if !success {
                return true;
            }
            structured
                .and_then(|v| v.get("resumed"))
                .and_then(serde_json::Value::as_bool)
                != Some(true)
        }
        "human_assist_qr" => {
            if !success {
                return true;
            }
            structured
                .and_then(|v| v.get("status"))
                .and_then(serde_json::Value::as_str)
                != Some("qr_login_succeeded")
        }
        "vault_request_card" => {
            if !success {
                return false;
            }
            matches!(
                structured
                    .and_then(|v| v.get("status"))
                    .and_then(serde_json::Value::as_str),
                Some("awaiting_user" | "awaiting_user_takeover")
            )
        }
        _ => false,
    }
}

/// Returns `true` if a tool call is strictly read-only and safe to execute concurrently with
/// other adjacent read-only calls (Codex `tools/parallel.rs` pattern).
pub fn is_parallel_safe_tool(tool_name: &str, active_specs: &[HermesToolSpec]) -> bool {
    if is_user_wait_tool(tool_name) || tool_name.starts_with("browser_") {
        return false;
    }
    if let Some(spec) = active_specs.iter().find(|s| s.name == tool_name) {
        return spec.read_only && spec.parallel_safe;
    }
    // MCP / marketplace connector read-only inspection conventions.
    let lower = tool_name.to_ascii_lowercase();
    lower.starts_with("github_get_")
        || lower.starts_with("github_list_")
        || lower.starts_with("github_search_")
        || lower.starts_with("slack_list_")
        || lower.starts_with("slack_get_")
        || lower.starts_with("discord_list_")
        || lower.starts_with("discord_get_")
        || lower.ends_with("_read")
        || lower.ends_with("_list")
        || lower.ends_with("_search")
}

/// Codex-style line-boundary-aligned head+tail middle truncation for oversized tool outputs.
/// Keeps both opening context (~62%) and tail errors/exit summaries (~30%),
/// annotating exact omitted character and line counts in the middle.
pub fn truncate_tool_output_middle(text: &str, max_chars: usize) -> String {
    super::tool_output::truncate_line_aligned(
        text,
        max_chars,
        super::tool_output::OutputDirection::HeadWeighted,
        |omitted_chars, omitted_lines, total_chars, total_lines| {
            format!(
                "[... middle truncated: {omitted_chars} chars (~{omitted_lines} lines) omitted out of {total_chars} chars ({total_lines} lines). Use targeted read/search/offset if you need the omitted middle section. ...]"
            )
        },
    )
}

fn strip_markdown_inline(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '>' | '#'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn last_non_empty_line(answer: &str) -> String {
    answer
        .trim_end()
        .lines()
        .rev()
        .map(strip_markdown_inline)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// Returns `true` when the assistant's closing line merely asks the user whether to continue
/// work that was already requested (EN + ZH).
pub fn asks_to_continue(answer: &str) -> bool {
    let line = last_non_empty_line(answer);
    if line.is_empty() {
        return false;
    }
    let lower = line.to_ascii_lowercase();

    // Chinese "shall I continue?" patterns
    const ZH_ASK_CONTINUE: &[&str] = &[
        "是否继续",
        "要继续吗",
        "还要继续吗",
        "要不要继续",
        "要不要我继续",
        "需要我继续",
        "需要继续吗",
        "要我接着",
        "是否接着",
        "可以继续吗",
        "让我继续吗",
        "回复“继续”",
        "回复\"继续\"",
        "回复继续",
    ];
    if ZH_ASK_CONTINUE.iter().any(|p| line.contains(p)) {
        return true;
    }

    // English OpenBot `ASKS_TO_CONTINUE` equivalent
    if line.ends_with('?') || line.ends_with('？') {
        const EN_CONTINUE_PHRASES: &[&str] = &[
            "shall i continue",
            "should i continue",
            "can i continue",
            "may i continue",
            "want me to continue",
            "would you like me to continue",
            "shall i keep going",
            "should i keep going",
            "want me to keep going",
            "would you like me to keep going",
            "shall i go on",
            "should i go on",
            "want me to go on",
            "shall i proceed",
            "should i proceed",
            "want me to proceed",
            "would you like me to proceed",
            "shall i move on",
            "should i move on",
            "ok if i continue",
            "okay if i continue",
            "ok to continue",
            "okay to continue",
        ];
        if EN_CONTINUE_PHRASES.iter().any(|p| lower.contains(p)) {
            return true;
        }
    }

    false
}

/// Returns `true` if the assistant is genuinely waiting on user input, login/QR/2FA,
/// approval, or answering a real question (and therefore must NOT be auto-continued).
pub fn waits_for_user(answer: &str) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return false;
    }
    if asks_to_continue(trimmed) {
        return false;
    }
    let line = last_non_empty_line(trimmed);
    let lower_line = line.to_ascii_lowercase();
    let lower_all = trimmed.to_ascii_lowercase();

    // Genuine closing question that is not "shall I continue?"
    if line.contains('?') || line.contains('？') {
        return true;
    }

    // Explicit English waiting phrases (OpenBot `WAITS_FOR_USER` + sign-in/approval waits)
    const EN_WAIT_PATTERNS: &[&str] = &[
        "i'll wait",
        "i’ll wait",
        "i will wait",
        "i'm going to wait",
        "let me wait",
        "waiting for you",
        "waiting for your",
        "waiting on you",
        "waiting on your",
        "once you confirm",
        "once you approve",
        "once you sign in",
        "once you log in",
        "after you confirm",
        "after you approve",
        "after you sign in",
        "after you log in",
        "please scan",
        "please log in",
        "please sign in",
        "please confirm",
        "please approve",
        "please provide",
        "please choose",
        "please select",
        "let me know which",
        "let me know how you",
        "let me know if you want",
        "let me know if you'd like",
        "let me know when you",
        "your approval",
        "your confirmation",
    ];
    if EN_WAIT_PATTERNS
        .iter()
        .any(|p| lower_line.contains(p) || lower_all.contains(p))
    {
        return true;
    }

    // Explicit Chinese waiting / takeover / approval phrases
    const ZH_WAIT_PATTERNS: &[&str] = &[
        "请扫码",
        "请扫描",
        "请登录",
        "请先登录",
        "请完成登录",
        "请完成验证",
        "请验证",
        "请确认",
        "请你确认",
        "请您确认",
        "请授权",
        "请批准",
        "请提供",
        "请告诉我",
        "请选择",
        "请先选择",
        "请接管",
        "人工接管",
        "等待你",
        "等待您",
        "等你确认",
        "等您确认",
        "等你完成",
        "等您完成",
        "待你确认",
        "待您确认",
        "需要你手动",
        "需要您手动",
        "需要你确认",
        "需要您确认",
        "需要你登录",
        "需要您登录",
        "需要你扫码",
        "需要您扫码",
        "需要你提供",
        "需要您提供",
        "由你决定",
        "由您决定",
        "如果你需要",
        "如果您需要",
        "如需我",
        "如有需要",
        "随时告诉我",
    ];
    if ZH_WAIT_PATTERNS.iter().any(|p| trimmed.contains(p)) {
        return true;
    }

    false
}

fn contains_not_waiting_condition(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CONDITIONAL_PHRASES: &[&str] = &[
        "if you ",
        "when you ",
        "once you ",
        "after you ",
        "unless you ",
        "until you ",
        "once approved",
        "your approval",
        "your confirmation",
        "later.",
        "tomorrow",
        "next week",
        "next month",
        "如果你",
        "如果您",
        "若你",
        "若您",
        "如需",
        "等你",
        "等您",
        "待你",
        "待您",
        "之后再",
        "下次再",
        "明天再",
        "无需下一步",
        "不需要下一步",
    ];
    CONDITIONAL_PHRASES
        .iter()
        .any(|p| lower.contains(p) || text.contains(p))
}

/// Returns `true` when the assistant stopped prematurely by announcing what it will do next,
/// reporting an unconfirmed intermediate click/check and handing off next steps, or asking
/// whether to continue work already requested (bilingual EN + ZH).
pub fn stopped_before_next_step(answer: &str, tool_calls_count: usize) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return false;
    }
    if asks_to_continue(trimmed) {
        return true;
    }
    if waits_for_user(trimmed) {
        return false;
    }

    let char_len = trimmed.chars().count();
    let max_len = if tool_calls_count > 0 {
        TOOL_PROGRESS_HANDOFF_MAX_CHARS
    } else {
        NEXT_STEP_ANSWER_MAX_CHARS
    };
    if char_len > max_len {
        return false;
    }

    let plain = strip_markdown_inline(trimmed);
    if contains_not_waiting_condition(&plain) {
        return false;
    }

    // Inspect the last ~240 characters (last 1-2 sentences) where premature next-step handoffs appear.
    let tail: String = plain
        .chars()
        .rev()
        .take(240)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let tail_lower = tail.to_ascii_lowercase();

    // English `NAMES_NEXT_STEP` / `ANNOUNCES_WORK` / `STATES_WORK` (OpenBot parity)
    const EN_NEXT_STEP_MARKERS: &[&str] = &[
        "let me now ",
        "now let me ",
        "i'll now ",
        "i’ll now ",
        "i will now ",
        "now i'll ",
        "now i’ll ",
        "now i will ",
        "next, i'll ",
        "next, i’ll ",
        "next i'll ",
        "next i will ",
        "next, i will ",
        "i'm going to ",
        "i am going to ",
        "let me check ",
        "let me run ",
        "let me inspect ",
        "let me open ",
        "let me verify ",
        "let me fix ",
        "let me test ",
        "let me update ",
        "let me try ",
        "i'll check ",
        "i'll run ",
        "i'll inspect ",
        "i'll open ",
        "i'll verify ",
        "i'll fix ",
        "i'll test ",
        "i'll continue ",
        "i will check ",
        "i will run ",
        "i will inspect ",
        "i will open ",
        "i will verify ",
        "i will fix ",
        "i will continue ",
        "i'm checking ",
        "i'm running ",
        "i'm inspecting ",
        "i'm verifying ",
        "i am checking ",
        "i am running ",
    ];
    if EN_NEXT_STEP_MARKERS.iter().any(|m| tail_lower.contains(m)) {
        return true;
    }

    // Chinese premature next-step / unconfirmed mid-workflow handoff markers
    // (explicitly catches `image.png` pattern: "已核对...点击了...但还没确认...下一步可直接...")
    const ZH_NEXT_STEP_MARKERS: &[&str] = &[
        "下一步可直接",
        "下一步可以直接",
        "下一步可以",
        "下一步我将",
        "下一步我会",
        "下一步将",
        "下一步准备",
        "下一步打算",
        "下一步开始",
        "接下来我将",
        "接下来我会",
        "接下来我继续",
        "接下来继续",
        "我现在继续",
        "接下来将",
        "接下来直接",
        "接下来可以",
        "接下来开始",
        "接下来去",
        "下面我将",
        "下面我会",
        "下面开始",
        "现在我将",
        "现在我去",
        "现在开始",
        "我先去",
        "我先查看",
        "我先检查",
        "我先打开",
        "我先确认",
        "我这就去",
        "马上为您",
        "马上帮你",
        "稍后继续",
    ];
    if ZH_NEXT_STEP_MARKERS.iter().any(|m| tail.contains(m)) {
        return true;
    }

    // When tools already ran in this turn and the model admits it hasn't confirmed the action yet
    // without naming any user-side blocker (e.g. "点击了入口，但还没确认编辑器是否打开").
    if tool_calls_count > 0 {
        const ZH_UNCONFIRMED_MIDSTEP: &[&str] = &[
            "还没确认",
            "尚未确认",
            "还没有确认",
            "还没来得及",
            "尚未打开",
            "还没看到编辑器",
            "还未确认",
        ];
        if ZH_UNCONFIRMED_MIDSTEP.iter().any(|m| plain.contains(m)) {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_wechat_screenshot_premature_stop_zh() {
        let answer = "已核对公众号后台当前账号为「莲华藏世界」，并点击了「文章」入口，但还没确认编辑器是否打开。下一步可直接用现有图文排版、上传封面并发表，不必重新生成。";
        assert!(!waits_for_user(answer));
        assert!(stopped_before_next_step(answer, 12));
    }

    #[test]
    fn detects_en_and_zh_asks_to_continue() {
        assert!(asks_to_continue("Finished batch 1. Shall I continue with the rest?"));
        assert!(asks_to_continue("第一批已处理完，是否继续处理剩余内容？"));
        assert!(asks_to_continue("要不要我继续执行下一步？"));
        assert!(!waits_for_user("Shall I continue with the next steps?"));
        assert!(!waits_for_user("已完成前半部分，是否继续？"));
    }

    #[test]
    fn respects_genuine_user_questions_and_takeover_waits() {
        assert!(waits_for_user("请扫描页面上的二维码完成微信公众平台登录。"));
        assert!(waits_for_user("Which repository should I push this PR to?"));
        assert!(waits_for_user("是否要删除 production 数据库中的历史记录？请确认。"));
        assert!(waits_for_user("Please confirm before I publish this post publicly."));
        assert!(!stopped_before_next_step(
            "全部任务已完成并验证通过，无需下一步操作。",
            8
        ));
        assert!(!stopped_before_next_step(
            "Done! All tests pass. Let me know if you'd like me to deploy.",
            5
        ));
    }

    #[test]
    fn guard_continues_on_codex_end_turn_false_and_converges_on_idle_turns() {
        let mut guard = AutonomousContinuationGuard::new(6);
        let d1 = guard.evaluate(&ContinuationInput {
            answer: "Checking the editor tab now...",
            end_turn: Some(false),
            commentary_only: false,
            incomplete_reason: None,
            open_plan_steps: &[],
            tool_calls_count: 1,
            turn_awaits_user: false,
            allow_heuristic_guard: true,
        });
        assert!(matches!(
            d1,
            ContinuationDecision::Continue {
                kind: ContinuationKind::CodexEndTurnFalse,
                promote_to_commentary: true,
                ..
            }
        ));

        // 3 consecutive idle responses without tool progress -> converges cleanly to Finish.
        let idle_input = ContinuationInput {
            answer: "Checking the editor tab now...",
            end_turn: Some(false),
            commentary_only: false,
            incomplete_reason: None,
            open_plan_steps: &[],
            tool_calls_count: 1,
            turn_awaits_user: false,
            allow_heuristic_guard: true,
        };
        let _ = guard.evaluate(&idle_input);
        let _ = guard.evaluate(&idle_input);
        let d4 = guard.evaluate(&idle_input);
        assert_eq!(d4, ContinuationDecision::Finish);
    }

    #[test]
    fn guard_continues_on_open_plan_steps_and_respects_turn_awaits_user() {
        let mut guard = AutonomousContinuationGuard::default();
        let steps = vec!["[in_progress] Upload cover image".to_string()];

        let d_wait = guard.evaluate(&ContinuationInput {
            answer: "Opened login page.",
            end_turn: None,
            commentary_only: false,
            incomplete_reason: None,
            open_plan_steps: &steps,
            tool_calls_count: 2,
            turn_awaits_user: true,
            allow_heuristic_guard: true,
        });
        assert_eq!(d_wait, ContinuationDecision::Finish);

        let d_plan = guard.evaluate(&ContinuationInput {
            answer: "Clicked the article button.",
            end_turn: None,
            commentary_only: false,
            incomplete_reason: None,
            open_plan_steps: &steps,
            tool_calls_count: 2,
            turn_awaits_user: false,
            allow_heuristic_guard: true,
        });
        assert!(matches!(
            d_plan,
            ContinuationDecision::Continue {
                kind: ContinuationKind::OpenPlanSteps,
                ..
            }
        ));
    }

    #[test]
    fn middle_truncation_preserves_head_and_tail_with_counts() {
        let mut big = String::new();
        for i in 0..400 {
            big.push_str(&format!("line-{i:04}: payload-data-abcdefg\n"));
        }
        let truncated = truncate_tool_output_middle(&big, 1000);
        assert!(truncated.contains("line-0000:"));
        assert!(truncated.contains("line-0399:"));
        assert!(truncated.contains("middle truncated:"));
        assert!(truncated.chars().count() < 1400);
    }
}

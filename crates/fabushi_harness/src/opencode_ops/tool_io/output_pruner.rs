use super::*;

/// Outcome of bounding and optionally spilling a tool output to `<data>/tool-output/tool_<id>.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputResult {
    /// Bounded preview string (never exceeds `max_lines` / `max_bytes`, and has no trailing newline
    /// when truncated).
    pub preview: String,
    /// Complete model-facing text (equals `preview` when inline; includes spill pointer footer when
    /// spilled to disk).
    pub text_for_model: String,
    pub truncated: bool,
    pub original_lines: usize,
    pub original_bytes: usize,
    pub spill_path: Option<PathBuf>,
    pub spill_error: Option<String>,
}

/// Summary returned by [`sweep_expired_tool_outputs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutputSweepReport {
    pub scanned: usize,
    pub removed: usize,
    pub bytes_freed: u64,
}

/// Truncates `text` to at most `max_lines` lines and `max_bytes` UTF-8 bytes (whichever hits first).
///
/// - When `text` already satisfies both limits, returns `(text.to_string(), false)` unmodified.
/// - When truncated, preserves valid UTF-8 boundaries and strips any trailing `\r`/`\n` so the
///   truncated preview never ends with a trailing newline.
pub fn truncate_tool_output(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    let max_lines = max_lines.max(1);
    let max_bytes = max_bytes.max(1);

    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines && text.len() <= max_bytes {
        return (text.to_string(), false);
    }

    let mut out_lines: Vec<&str> = Vec::with_capacity(lines.len().min(max_lines));
    let mut used_bytes = 0usize;

    for (idx, line) in lines.iter().enumerate() {
        if idx >= max_lines {
            break;
        }
        let sep_bytes = usize::from(!out_lines.is_empty());
        let line_bytes = line.len();
        if used_bytes + sep_bytes + line_bytes > max_bytes {
            if out_lines.is_empty() {
                let cut = utf8_floor_boundary(line, max_bytes);
                out_lines.push(&line[..cut]);
            }
            break;
        }
        out_lines.push(line);
        used_bytes += sep_bytes + line_bytes;
    }

    let mut preview = out_lines.join("\n");
    while preview.ends_with('\n') || preview.ends_with('\r') {
        preview.pop();
    }
    (preview, true)
}

fn utf8_floor_boundary(s: &str, max_bytes: usize) -> usize {
    let mut cut = max_bytes.min(s.len());
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

fn sanitize_tool_id(tool_id: &str) -> String {
    let cleaned: String = tool_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        cleaned
    }
}

/// Manages 2,000-line / 50 KiB inline bounding, lossless disk spilling to `<data>/tool-output/`,
/// and 7-day retention cleanup.
#[derive(Debug, Clone)]
pub struct ToolOutputSpiller {
    pub data_dir: PathBuf,
    pub max_lines: usize,
    pub max_bytes: usize,
    pub retention: Duration,
}

impl ToolOutputSpiller {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            max_lines: MAX_TOOL_OUTPUT_LINES,
            max_bytes: MAX_TOOL_OUTPUT_BYTES,
            retention: Duration::from_secs(TOOL_OUTPUT_RETENTION_SECS),
        }
    }

    pub fn with_limits(mut self, max_lines: usize, max_bytes: usize) -> Self {
        self.max_lines = max_lines.max(1);
        self.max_bytes = max_bytes.max(1);
        self
    }

    pub fn with_retention(mut self, retention: Duration) -> Self {
        self.retention = retention;
        self
    }

    pub fn spill_dir(&self) -> PathBuf {
        self.data_dir.join(TOOL_OUTPUT_SUBDIR)
    }

    /// Bounds `raw_output` inline or spills the full payload to `<data>/tool-output/tool_<id>.txt`.
    ///
    /// If disk persistence fails (read-only dir, ENOSPC, permissions), logs a warning and returns
    /// the bounded preview cleanly without failing the tool turn.
    pub fn process(&self, tool_id: &str, raw_output: &str) -> ToolOutputResult {
        let original_lines = raw_output.lines().count();
        let original_bytes = raw_output.len();
        let (preview, truncated) = truncate_tool_output(raw_output, self.max_lines, self.max_bytes);

        if !truncated {
            return ToolOutputResult {
                text_for_model: preview.clone(),
                preview,
                truncated: false,
                original_lines,
                original_bytes,
                spill_path: None,
                spill_error: None,
            };
        }

        let spill_dir = self.spill_dir();
        let file_name = format!("tool_{}.txt", sanitize_tool_id(tool_id));
        let target_path = spill_dir.join(file_name);

        match fs::create_dir_all(&spill_dir).and_then(|_| fs::write(&target_path, raw_output.as_bytes())) {
            Ok(()) => {
                let text_for_model = format!(
                    "{preview}\n\n[Tool output truncated at {} lines / {} bytes; full output ({original_lines} lines, {original_bytes} bytes) spilled to {}]",
                    self.max_lines,
                    self.max_bytes,
                    target_path.display()
                );
                ToolOutputResult {
                    preview,
                    text_for_model,
                    truncated: true,
                    original_lines,
                    original_bytes,
                    spill_path: Some(target_path),
                    spill_error: None,
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %target_path.display(),
                    error = %err,
                    "ToolOutput spill write failed; returning bounded preview only"
                );
                let text_for_model = format!(
                    "{preview}\n\n[Tool output truncated at {} lines / {} bytes ({original_lines} lines, {original_bytes} bytes total); disk spill unavailable: {err}]",
                    self.max_lines, self.max_bytes
                );
                ToolOutputResult {
                    preview,
                    text_for_model,
                    truncated: true,
                    original_lines,
                    original_bytes,
                    spill_path: None,
                    spill_error: Some(err.to_string()),
                }
            }
        }
    }

    /// Removes `<data>/tool-output/tool_*` spill files older than `self.retention` (7 days default).
    pub fn sweep_expired(&self, now: SystemTime) -> ToolOutputSweepReport {
        sweep_expired_tool_outputs(&self.data_dir, now, self.retention)
    }
}

/// Sweeps `<data_dir>/tool-output/tool_*` files older than `retention` relative to `now`.
pub fn sweep_expired_tool_outputs(
    data_dir: &Path,
    now: SystemTime,
    retention: Duration,
) -> ToolOutputSweepReport {
    let dir = data_dir.join(TOOL_OUTPUT_SUBDIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return ToolOutputSweepReport::default();
    };

    let mut report = ToolOutputSweepReport::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.starts_with("tool_") {
            continue;
        }
        report.scanned += 1;
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age >= retention {
            let len = meta.len();
            if fs::remove_file(&path).is_ok() {
                report.removed += 1;
                report.bytes_freed += len;
            }
        }
    }
    report
}

// ============================================================================
// 3. Two-Stage Stale Tool-Output Context Pruner (Ahead of Full Compaction)
// ============================================================================

/// Lightweight message representation for 2-stage stale tool-output context pruning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunableMessage {
    pub id: String,
    pub role: String,
    pub tool_name: Option<String>,
    pub content: String,
    pub already_pruned: bool,
}

/// Configuration for [`ContextPruner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPrunerConfig {
    /// Target estimated token ceiling after Stage 1 pruning before escalating to full compaction.
    pub compaction_trigger_tokens: usize,
    /// Number of most-recent tool-output messages always kept intact.
    pub protect_recent_tool_outputs: usize,
    /// Minimum byte size for a stale tool output to be cleared during Stage 1.
    pub min_prune_bytes: usize,
}

impl Default for ContextPrunerConfig {
    fn default() -> Self {
        Self {
            compaction_trigger_tokens: 96_000,
            protect_recent_tool_outputs: DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS,
            min_prune_bytes: DEFAULT_MIN_PRUNE_BYTES,
        }
    }
}

/// Report describing Stage 1 stale tool-output pruning and whether Stage 2 full compaction is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPruneReport {
    pub stage1_pruned_count: usize,
    pub bytes_reclaimed: usize,
    pub estimated_tokens_before: usize,
    pub estimated_tokens_after: usize,
    /// `true` iff estimated tokens still exceed `compaction_trigger_tokens` after Stage 1 pruning.
    pub needs_full_compaction: bool,
}

/// Two-stage context pruner:
/// - **Stage 1**: Clears stale bulky tool outputs (`role == "tool"`) oldest-first while preserving
///   every `user`/`system` message and the most recent `protect_recent_tool_outputs` tool results.
/// - **Stage 2**: Signals `needs_full_compaction = true` only when Stage 1 alone did not bring
///   context back below `compaction_trigger_tokens`.
#[derive(Debug, Clone)]
pub struct ContextPruner {
    pub config: ContextPrunerConfig,
}

impl ContextPruner {
    pub fn new(config: ContextPrunerConfig) -> Self {
        Self { config }
    }

    pub fn estimate_tokens(messages: &[PrunableMessage]) -> usize {
        messages
            .iter()
            .map(|m| m.content.len().div_ceil(4).max(1) + 4)
            .sum()
    }

    /// Runs Stage 1 stale tool-output pruning in-place and returns the Stage 2 compaction decision.
    pub fn prune_stale_tool_outputs(&self, messages: &mut [PrunableMessage]) -> ContextPruneReport {
        let estimated_tokens_before = Self::estimate_tokens(messages);
        if estimated_tokens_before <= self.config.compaction_trigger_tokens {
            return ContextPruneReport {
                stage1_pruned_count: 0,
                bytes_reclaimed: 0,
                estimated_tokens_before,
                estimated_tokens_after: estimated_tokens_before,
                needs_full_compaction: false,
            };
        }

        let tool_indices: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role.eq_ignore_ascii_case("tool"))
            .map(|(i, _)| i)
            .collect();

        let keep_recent = self.config.protect_recent_tool_outputs;
        let prunable_cutoff = tool_indices.len().saturating_sub(keep_recent);

        let mut pruned_count = 0usize;
        let mut bytes_reclaimed = 0usize;
        let mut current_tokens = estimated_tokens_before;

        for &idx in tool_indices.iter().take(prunable_cutoff) {
            if current_tokens <= self.config.compaction_trigger_tokens {
                break;
            }
            let msg = &mut messages[idx];
            if msg.already_pruned || msg.content.len() < self.config.min_prune_bytes {
                continue;
            }
            // Never prune user/system/assistant messages (defense-in-depth).
            if !msg.role.eq_ignore_ascii_case("tool") {
                continue;
            }
            let old_len = msg.content.len();
            let tool_label = msg.tool_name.as_deref().unwrap_or("tool");
            let replacement = format!(
                "[Old tool output cleared by context pruner: tool={tool_label}, {old_len} bytes omitted]"
            );
            if replacement.len() >= old_len {
                continue;
            }
            let saved_bytes = old_len - replacement.len();
            msg.content = replacement;
            msg.already_pruned = true;
            pruned_count += 1;
            bytes_reclaimed += saved_bytes;
            current_tokens = Self::estimate_tokens(messages);
        }

        ContextPruneReport {
            stage1_pruned_count: pruned_count,
            bytes_reclaimed,
            estimated_tokens_before,
            estimated_tokens_after: current_tokens,
            needs_full_compaction: current_tokens > self.config.compaction_trigger_tokens,
        }
    }
}

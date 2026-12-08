//! Pure-Rust bounded LCS / unified line diff engine, Permission Diff Gate integration,
//! and auto-drafted release notes for [`super::repo::MiniAppRevisionTree`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::manifest::{PermissionDiffReport, compute_permission_diff};
use super::package::sha256_hex;
use super::repo::{MiniAppRevisionTree, is_likely_binary};
use crate::atomic_io::truncate_utf8_bytes;

/// Maximum DP table cells (`mid_old.len() * mid_new.len()`) allowed for exact LCS diffing.
const MAX_LCS_CELLS: usize = 360_000;
/// Context lines included before and after each unified diff change hunk.
const UNIFIED_DIFF_CONTEXT: usize = 3;
/// Maximum byte length of a single file's rendered unified diff string.
const MAX_UNIFIED_DIFF_BYTES: usize = 32 * 1024;
/// Maximum lines emitted per side when falling back from LCS on very large files.
const FALLBACK_DIFF_MAX_LINES: usize = 200;

/// Kind of change applied to a single file between two revision trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MiniAppFileChangeKind {
    Added,
    Modified,
    Removed,
}

/// File-level diff entry computed between two [`MiniAppRevisionTree`] snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppFileDiff {
    pub path: String,
    pub kind: MiniAppFileChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_sha256: Option<String>,
    pub is_binary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
    pub lines_added: u32,
    pub lines_removed: u32,
}

/// Complete upgrade diff summary combining file diffs, line counts, Permission Diff Gate output,
/// and auto-drafted release notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniAppUpgradeDiffReport {
    pub old_tree_sha256: String,
    pub new_tree_sha256: String,
    pub files: Vec<MiniAppFileDiff>,
    pub added_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub total_lines_added: u32,
    pub total_lines_removed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_diff: Option<PermissionDiffReport>,
    pub suggested_release_notes: String,
}

/// Computes a deterministic file-level, line-level, and permission diff between two revision trees.
pub fn compute_tree_diff(
    old_tree: &MiniAppRevisionTree,
    new_tree: &MiniAppRevisionTree,
) -> MiniAppUpgradeDiffReport {
    let all_paths: BTreeSet<&String> = old_tree.files.keys().chain(new_tree.files.keys()).collect();
    let mut files = Vec::new();
    let mut added_files = Vec::new();
    let mut modified_files = Vec::new();
    let mut removed_files = Vec::new();
    let mut total_lines_added = 0u32;
    let mut total_lines_removed = 0u32;

    for path in all_paths {
        match (old_tree.files.get(path), new_tree.files.get(path)) {
            (None, Some(new_bytes)) => {
                let new_sha = sha256_hex(new_bytes);
                let binary = is_likely_binary(path, new_bytes);
                let (unified, added) = if binary {
                    (None, 0)
                } else {
                    let text = std::str::from_utf8(new_bytes).unwrap_or_default();
                    let lines: Vec<&str> = text.lines().collect();
                    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
                    (Some(render_added_file_diff(path, &lines)), count)
                };
                total_lines_added = total_lines_added.saturating_add(added);
                added_files.push(path.clone());
                files.push(MiniAppFileDiff {
                    path: path.clone(),
                    kind: MiniAppFileChangeKind::Added,
                    old_sha256: None,
                    new_sha256: Some(new_sha),
                    is_binary: binary,
                    unified_diff: unified,
                    lines_added: added,
                    lines_removed: 0,
                });
            }
            (Some(old_bytes), None) => {
                let old_sha = sha256_hex(old_bytes);
                let binary = is_likely_binary(path, old_bytes);
                let (unified, removed) = if binary {
                    (None, 0)
                } else {
                    let text = std::str::from_utf8(old_bytes).unwrap_or_default();
                    let lines: Vec<&str> = text.lines().collect();
                    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
                    (Some(render_removed_file_diff(path, &lines)), count)
                };
                total_lines_removed = total_lines_removed.saturating_add(removed);
                removed_files.push(path.clone());
                files.push(MiniAppFileDiff {
                    path: path.clone(),
                    kind: MiniAppFileChangeKind::Removed,
                    old_sha256: Some(old_sha),
                    new_sha256: None,
                    is_binary: binary,
                    unified_diff: unified,
                    lines_added: 0,
                    lines_removed: removed,
                });
            }
            (Some(old_bytes), Some(new_bytes)) if old_bytes != new_bytes => {
                let old_sha = sha256_hex(old_bytes);
                let new_sha = sha256_hex(new_bytes);
                let binary =
                    is_likely_binary(path, old_bytes) || is_likely_binary(path, new_bytes);
                let (unified, added, removed) = if binary {
                    (None, 0, 0)
                } else {
                    let old_text = std::str::from_utf8(old_bytes).unwrap_or_default();
                    let new_text = std::str::from_utf8(new_bytes).unwrap_or_default();
                    let (diff_str, a, r) = compute_unified_line_diff(path, old_text, new_text);
                    (Some(diff_str), a, r)
                };
                total_lines_added = total_lines_added.saturating_add(added);
                total_lines_removed = total_lines_removed.saturating_add(removed);
                modified_files.push(path.clone());
                files.push(MiniAppFileDiff {
                    path: path.clone(),
                    kind: MiniAppFileChangeKind::Modified,
                    old_sha256: Some(old_sha),
                    new_sha256: Some(new_sha),
                    is_binary: binary,
                    unified_diff: unified,
                    lines_added: added,
                    lines_removed: removed,
                });
            }
            _ => {}
        }
    }

    let permission_diff = match (old_tree.manifest(), new_tree.manifest()) {
        (Ok(old_m), Ok(new_m)) => Some(compute_permission_diff(&old_m, &new_m)),
        _ => None,
    };

    let mut report = MiniAppUpgradeDiffReport {
        old_tree_sha256: old_tree.tree_sha256(),
        new_tree_sha256: new_tree.tree_sha256(),
        files,
        added_files,
        modified_files,
        removed_files,
        total_lines_added,
        total_lines_removed,
        permission_diff,
        suggested_release_notes: String::new(),
    };
    report.suggested_release_notes = draft_release_notes(&report);
    report
}

/// Generates concise, human-readable release notes summarizing a [`MiniAppUpgradeDiffReport`].
pub fn draft_release_notes(report: &MiniAppUpgradeDiffReport) -> String {
    if report.files.is_empty() {
        return "No file changes detected.".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    let fmt_list = |items: &[String]| -> String {
        let preview: Vec<&str> = items.iter().take(4).map(String::as_str).collect();
        if items.len() > 4 {
            format!("{} (+{} more)", preview.join(", "), items.len() - 4)
        } else {
            preview.join(", ")
        }
    };
    if !report.added_files.is_empty() {
        parts.push(format!(
            "Added {} file(s): {}",
            report.added_files.len(),
            fmt_list(&report.added_files)
        ));
    }
    if !report.modified_files.is_empty() {
        parts.push(format!(
            "Updated {} file(s): {}",
            report.modified_files.len(),
            fmt_list(&report.modified_files)
        ));
    }
    if !report.removed_files.is_empty() {
        parts.push(format!(
            "Removed {} file(s): {}",
            report.removed_files.len(),
            fmt_list(&report.removed_files)
        ));
    }
    parts.push(format!(
        "Line delta: +{} / -{}",
        report.total_lines_added, report.total_lines_removed
    ));
    if let Some(perm) = &report.permission_diff {
        let mut perm_notes = Vec::new();
        if !perm.added_required.is_empty() {
            perm_notes.push(format!(
                "added required capabilities [{}]",
                perm.added_required.join(", ")
            ));
        }
        if !perm.added_optional.is_empty() {
            perm_notes.push(format!(
                "added optional capabilities [{}]",
                perm.added_optional.join(", ")
            ));
        }
        if !perm.added_hosts.is_empty() {
            perm_notes.push(format!(
                "added network hosts [{}]",
                perm.added_hosts.join(", ")
            ));
        }
        if !perm.removed_capabilities.is_empty() {
            perm_notes.push(format!(
                "removed capabilities [{}]",
                perm.removed_capabilities.join(", ")
            ));
        }
        if !perm_notes.is_empty() {
            parts.push(format!("Permissions: {}", perm_notes.join("; ")));
        }
    }
    parts.join(". ") + "."
}

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

fn render_added_file_diff(path: &str, lines: &[&str]) -> String {
    let mut out = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in lines {
        if out.len() >= MAX_UNIFIED_DIFF_BYTES {
            out.push_str("... [diff truncated]\n");
            break;
        }
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    cap_diff_string(out)
}

fn render_removed_file_diff(path: &str, lines: &[&str]) -> String {
    let mut out = format!("--- a/{path}\n+++ /dev/null\n@@ -1,{} +0,0 @@\n", lines.len());
    for line in lines {
        if out.len() >= MAX_UNIFIED_DIFF_BYTES {
            out.push_str("... [diff truncated]\n");
            break;
        }
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    cap_diff_string(out)
}

fn compute_unified_line_diff(path: &str, old_text: &str, new_text: &str) -> (String, u32, u32) {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_old = &old_lines[prefix..old_lines.len() - suffix];
    let mid_new = &new_lines[prefix..new_lines.len() - suffix];

    let mut ops: Vec<DiffOp<'_>> = Vec::with_capacity(old_lines.len() + new_lines.len());
    for line in &old_lines[..prefix] {
        ops.push(DiffOp::Equal(line));
    }

    let (added, removed) = if mid_old.len().saturating_mul(mid_new.len()) <= MAX_LCS_CELLS {
        push_lcs_diff_ops(mid_old, mid_new, &mut ops)
    } else {
        for line in mid_old.iter().take(FALLBACK_DIFF_MAX_LINES) {
            ops.push(DiffOp::Delete(line));
        }
        for line in mid_new.iter().take(FALLBACK_DIFF_MAX_LINES) {
            ops.push(DiffOp::Insert(line));
        }
        (
            u32::try_from(mid_new.len()).unwrap_or(u32::MAX),
            u32::try_from(mid_old.len()).unwrap_or(u32::MAX),
        )
    };

    for line in &old_lines[old_lines.len() - suffix..] {
        ops.push(DiffOp::Equal(line));
    }

    let rendered = render_unified_hunks(path, &ops);
    (rendered, added, removed)
}

fn push_lcs_diff_ops<'a>(
    a: &[&'a str],
    b: &[&'a str],
    ops: &mut Vec<DiffOp<'a>>,
) -> (u32, u32) {
    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let (mut i, mut j) = (0usize, 0usize);
    let (mut added, mut removed) = (0u32, 0u32);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(DiffOp::Equal(a[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            ops.push(DiffOp::Delete(a[i]));
            removed = removed.saturating_add(1);
            i += 1;
        } else {
            ops.push(DiffOp::Insert(b[j]));
            added = added.saturating_add(1);
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Delete(a[i]));
        removed = removed.saturating_add(1);
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Insert(b[j]));
        added = added.saturating_add(1);
        j += 1;
    }
    (added, removed)
}

fn render_unified_hunks(path: &str, ops: &[DiffOp<'_>]) -> String {
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, DiffOp::Equal(_))).then_some(idx))
        .collect();
    if change_indices.is_empty() {
        return String::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let start = idx.saturating_sub(UNIFIED_DIFF_CONTEXT);
        let end = (idx + UNIFIED_DIFF_CONTEXT + 1).min(ops.len());
        if let Some(last) = ranges.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        ranges.push((start, end));
    }

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for (start, end) in ranges {
        if out.len() >= MAX_UNIFIED_DIFF_BYTES {
            out.push_str("... [diff truncated]\n");
            break;
        }
        let mut old_start = 1usize;
        let mut new_start = 1usize;
        for op in &ops[..start] {
            match op {
                DiffOp::Equal(_) => {
                    old_start += 1;
                    new_start += 1;
                }
                DiffOp::Delete(_) => old_start += 1,
                DiffOp::Insert(_) => new_start += 1,
            }
        }
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for op in &ops[start..end] {
            match op {
                DiffOp::Equal(_) => {
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Delete(_) => old_count += 1,
                DiffOp::Insert(_) => new_count += 1,
            }
        }
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            if out.len() >= MAX_UNIFIED_DIFF_BYTES {
                out.push_str("... [diff truncated]\n");
                break;
            }
            match op {
                DiffOp::Equal(line) => {
                    out.push(' ');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Delete(line) => {
                    out.push('-');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Insert(line) => {
                    out.push('+');
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    cap_diff_string(out)
}

fn cap_diff_string(s: String) -> String {
    if s.len() <= MAX_UNIFIED_DIFF_BYTES {
        s
    } else {
        let mut truncated = truncate_utf8_bytes(&s, MAX_UNIFIED_DIFF_BYTES).to_string();
        truncated.push_str("\n... [diff truncated]\n");
        truncated
    }
}

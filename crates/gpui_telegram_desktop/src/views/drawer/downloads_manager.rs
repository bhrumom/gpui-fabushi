//! Resumable Downloads & Uploads Manager Drawer (`TD-F38`, `TD-F60`).
//! Tracks chunked downloads/uploads, pause/resume/cancel/retry, JSON history persistence,
//! and safe non-clobbering disk destination allocation.

use gpui::prelude::FluentBuilder;
use gpui::*;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use super::downloads::info_downloads_inner_widget::{DownloadTaskItem, DownloadTaskStatus};
use super::downloads::info_downloads_provider::InfoDownloadsProviderDownloads;
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::stage::rich_meta::format_file_size;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    Download,
    Upload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManagedTransferStatus {
    Queued,
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadsFilterTab {
    All,
    Active,
    Completed,
    Uploads,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedTransferItem {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub file_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub status: ManagedTransferStatus,
    pub local_path: Option<PathBuf>,
    pub chat_id: Option<u64>,
    pub message_id: Option<u64>,
    pub error: Option<String>,
    pub updated_at_ms: i64,
}

impl ManagedTransferItem {
    pub fn progress_fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.transferred_bytes as f32 / self.total_bytes as f32).clamp(0.0, 1.0)
        } else if self.status == ManagedTransferStatus::Completed {
            1.0
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadsManagerAction {
    Pause(String),
    Resume(String),
    Cancel(String),
    Retry(String),
    OpenFile(PathBuf),
    RevealInFolder(PathBuf),
    ClearCompleted,
    Close,
}

/// Resolves the user's `Downloads/` folder, falling back to `fallback_root/downloads`.
pub fn resolve_default_downloads_dir(fallback_root: &Path) -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(h) = home {
        let downloads = h.join("Downloads");
        if downloads.is_dir() || std::fs::create_dir_all(&downloads).is_ok() {
            return downloads;
        }
    }
    let fallback = fallback_root.join("downloads");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// Strips directory traversal (`..`, `/`, `\`), NUL/control bytes, and illegal filename characters.
pub fn sanitize_download_filename(raw_name: &str) -> String {
    let leaf = raw_name
        .rsplit(['/', '\\'])
        .find(|seg| !seg.trim().is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("");
    let cleaned: String = leaf
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        let stripped = trimmed.replace("..", "");
        let final_clean = stripped.trim().trim_matches('.');
        if final_clean.is_empty() {
            "download.bin".to_string()
        } else {
            final_clean.chars().take(180).collect()
        }
    } else {
        trimmed.chars().take(180).collect()
    }
}

/// Allocates a non-clobbering path inside `dir`, appending ` (1)`, ` (2)`, etc. before extension.
pub fn allocate_unique_download_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_download_filename(filename);
    let initial = dir.join(&safe);
    if !initial.exists() {
        return initial;
    }
    let p = Path::new(&safe);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("download");
    let ext = p.extension().and_then(|e| e.to_str());
    for idx in 1..=10_000u32 {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({idx}).{e}"),
            _ => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    let stamp = chrono::Utc::now().timestamp_millis();
    dir.join(format!("{stem}_{stamp}"))
}

pub struct DownloadsManagerView {
    pub is_open: bool,
    pub filter_tab: DownloadsFilterTab,
    pub items: Vec<ManagedTransferItem>,
    pub provider: InfoDownloadsProviderDownloads,
    pub palette: TdesktopThemePalette,
    pub lang_id: String,
    pub pending_action: Option<DownloadsManagerAction>,
    pub history_path: Option<PathBuf>,
    pub protected_chat_ids: std::collections::HashSet<u64>,
}

impl Default for DownloadsManagerView {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadsManagerView {
    pub fn new() -> Self {
        Self {
            is_open: false,
            filter_tab: DownloadsFilterTab::All,
            items: Vec::new(),
            provider: InfoDownloadsProviderDownloads::new(),
            palette: TdesktopThemePalette::default(),
            lang_id: "en".to_string(),
            pending_action: None,
            history_path: None,
            protected_chat_ids: std::collections::HashSet::new(),
        }
    }

    /// Marks or clears a chat as NoForwards / protected_content and purges any protected downloads.
    pub fn set_chat_no_forwards(&mut self, chat_id: u64, no_forwards: bool) {
        if no_forwards {
            self.protected_chat_ids.insert(chat_id);
            let before = self.items.len();
            self.items.retain(|it| {
                !(it.direction == TransferDirection::Download && it.chat_id == Some(chat_id))
            });
            if self.items.len() != before {
                self.sync_provider();
                let _ = self.save_history();
            }
        } else {
            self.protected_chat_ids.remove(&chat_id);
        }
    }

    /// Returns true if the specified chat has NoForwards / protected_content enabled.
    pub fn is_chat_protected(&self, chat_id: Option<u64>) -> bool {
        chat_id.is_some_and(|cid| self.protected_chat_ids.contains(&cid))
    }

    /// Resets all in-memory transfer state and history path across account boundaries.
    pub fn reset_for_account_boundary(&mut self) {
        self.is_open = false;
        self.filter_tab = DownloadsFilterTab::All;
        self.items.clear();
        self.protected_chat_ids.clear();
        self.pending_action = None;
        self.history_path = None;
        self.sync_provider();
    }

    pub fn load_history(&mut self, path: PathBuf) {
        self.history_path = Some(path.clone());
        self.items.clear();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(mut loaded) = serde_json::from_str::<Vec<ManagedTransferItem>>(&raw) {
                for item in &mut loaded {
                    if matches!(
                        item.status,
                        ManagedTransferStatus::Active | ManagedTransferStatus::Queued
                    ) {
                        item.status = ManagedTransferStatus::Paused;
                        item.speed_bytes_per_sec = 0;
                    }
                }
                loaded.retain(|it| {
                    !(it.direction == TransferDirection::Download
                        && self.is_chat_protected(it.chat_id))
                });
                self.items = loaded;
            }
        }
        self.sync_provider();
    }

    pub fn save_history(&self) -> std::io::Result<()> {
        let Some(ref path) = self.history_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&self.items)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        std::fs::write(path, json)
    }

    pub fn upsert_transfer(&mut self, item: ManagedTransferItem) {
        if item.direction == TransferDirection::Download && self.is_chat_protected(item.chat_id) {
            self.items.retain(|i| i.transfer_id != item.transfer_id);
            self.sync_provider();
            return;
        }
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|i| i.transfer_id == item.transfer_id)
        {
            *existing = item;
        } else {
            self.items.insert(0, item);
        }
        if self.items.len() > 200 {
            self.items.truncate(200);
        }
        self.sync_provider();
        let _ = self.save_history();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_progress(
        &mut self,
        transfer_id: &str,
        transferred: u64,
        total: u64,
        speed: u64,
        status: ManagedTransferStatus,
        local_path: Option<PathBuf>,
        error: Option<String>,
    ) {
        if let Some(item) = self.items.iter_mut().find(|i| i.transfer_id == transfer_id) {
            item.transferred_bytes = transferred;
            if total > 0 {
                item.total_bytes = total;
            }
            item.speed_bytes_per_sec = if status == ManagedTransferStatus::Active {
                speed
            } else {
                0
            };
            item.status = status;
            if local_path.is_some() {
                item.local_path = local_path;
            }
            item.error = error;
            item.updated_at_ms = chrono::Utc::now().timestamp_millis();
        }
        self.sync_provider();
        if matches!(
            status,
            ManagedTransferStatus::Completed
                | ManagedTransferStatus::Failed
                | ManagedTransferStatus::Cancelled
                | ManagedTransferStatus::Paused
        ) {
            let _ = self.save_history();
        }
    }

    pub fn active_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| {
                matches!(
                    i.status,
                    ManagedTransferStatus::Active | ManagedTransferStatus::Queued
                )
            })
            .count()
    }

    pub fn total_speed_bytes_per_sec(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.status == ManagedTransferStatus::Active)
            .map(|i| i.speed_bytes_per_sec)
            .sum()
    }

    pub fn clear_completed(&mut self) {
        self.items.retain(|i| {
            !matches!(
                i.status,
                ManagedTransferStatus::Completed | ManagedTransferStatus::Cancelled
            )
        });
        self.sync_provider();
        let _ = self.save_history();
    }

    pub fn take_action(&mut self) -> Option<DownloadsManagerAction> {
        self.pending_action.take()
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.lang_id = lang_id.into();
    }

    fn sync_provider(&mut self) {
        self.provider.tasks = self
            .items
            .iter()
            .map(|item| {
                let mut h = DefaultHasher::new();
                item.transfer_id.hash(&mut h);
                let status = match item.status {
                    ManagedTransferStatus::Active | ManagedTransferStatus::Queued => {
                        DownloadTaskStatus::Active
                    }
                    ManagedTransferStatus::Paused => DownloadTaskStatus::Paused,
                    ManagedTransferStatus::Completed => DownloadTaskStatus::Completed,
                    ManagedTransferStatus::Failed | ManagedTransferStatus::Cancelled => {
                        DownloadTaskStatus::Failed
                    }
                };
                DownloadTaskItem {
                    file_id: h.finish(),
                    filename: item.file_name.clone(),
                    total_bytes: item.total_bytes,
                    downloaded_bytes: item.transferred_bytes,
                    speed_bytes_per_sec: item.speed_bytes_per_sec,
                    status,
                }
            })
            .collect();
        self.provider.recalculate_speed();
    }
}

impl Render for DownloadsManagerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = self.lang_id.clone();
        let active_cnt = self.active_count();
        let total_speed = self.total_speed_bytes_per_sec();
        let tab = self.filter_tab;
        let filtered: Vec<ManagedTransferItem> = self
            .items
            .iter()
            .filter(|it| {
                !(it.direction == TransferDirection::Download
                    && self.is_chat_protected(it.chat_id))
            })
            .filter(|it| match tab {
                DownloadsFilterTab::All => true,
                DownloadsFilterTab::Active => matches!(
                    it.status,
                    ManagedTransferStatus::Active
                        | ManagedTransferStatus::Queued
                        | ManagedTransferStatus::Paused
                ),
                DownloadsFilterTab::Completed => it.status == ManagedTransferStatus::Completed,
                DownloadsFilterTab::Uploads => it.direction == TransferDirection::Upload,
            })
            .cloned()
            .collect();

        let tabs: [(DownloadsFilterTab, &str, &str); 4] = [
            (DownloadsFilterTab::All, "dl-tab-all", tr_str(&lang, "全部", "All")),
            (DownloadsFilterTab::Active, "dl-tab-active", tr_str(&lang, "进行中", "Active")),
            (DownloadsFilterTab::Completed, "dl-tab-done", tr_str(&lang, "已完成", "Completed")),
            (DownloadsFilterTab::Uploads, "dl-tab-up", tr_str(&lang, "上传", "Uploads")),
        ];

        div()
            .id("downloads-manager-panel")
            .size_full()
            .bg(rgb(pal.modal_bg))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(pal.separator_rgba())
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(&lang, "下载与传输管理", "Downloads & Transfers")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(if active_cnt > 0 {
                                        format!(
                                            "{} {} • {}/s",
                                            active_cnt,
                                            tr_str(&lang, "项进行中", "active"),
                                            format_file_size(total_speed)
                                        )
                                    } else {
                                        format!(
                                            "{} {}",
                                            self.items.len(),
                                            tr_str(&lang, "条记录", "items")
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("dl-clear-completed")
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.input_bg))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_completed();
                                        this.pending_action =
                                            Some(DownloadsManagerAction::ClearCompleted);
                                        cx.notify();
                                    }))
                                    .child(tr_str(&lang, "清理已完成", "Clear Done")),
                            )
                            .child(
                                div()
                                    .id("dl-close-btn")
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .hover(move |s| s.bg(rgb(pal.hover_bg)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.is_open = false;
                                        this.pending_action = Some(DownloadsManagerAction::Close);
                                        cx.notify();
                                    }))
                                    .child(tg_icon(IconName::Close, 15.0, pal.text_secondary)),
                            ),
                    ),
            )
            .child(
                div()
                    .px(px(16.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(pal.separator_rgba())
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .children(tabs.into_iter().map(|(t, id, lbl)| {
                        let selected = tab == t;
                        div()
                            .id(id)
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded_full()
                            .cursor_pointer()
                            .bg(if selected {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.input_bg)
                            })
                            .text_size(px(12.0))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if selected {
                                rgb(0xFFFFFF)
                            } else {
                                rgb(pal.text_primary)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.filter_tab = t;
                                cx.notify();
                            }))
                            .child(lbl.to_string())
                    })),
            )
            .child(
                div()
                    .id("dl-items-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .when(filtered.is_empty(), |el| {
                        el.items_center().justify_center().child(
                            div()
                                .py(px(48.0))
                                .text_size(px(13.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(tr_str(&lang, "暂无下载或上传记录", "No transfers yet")),
                        )
                    })
                    .children(filtered.into_iter().map(|item| {
                        let tid = item.transfer_id.clone();
                        let pct = (item.progress_fraction() * 100.0).round() as u32;
                        let dir_tag = match item.direction {
                            TransferDirection::Download => tr_str(&lang, "下载", "DL"),
                            TransferDirection::Upload => tr_str(&lang, "上传", "UP"),
                        };
                        let status_text = match item.status {
                            ManagedTransferStatus::Queued => tr_str(&lang, "等待中", "Queued").to_string(),
                            ManagedTransferStatus::Active => format!(
                                "{} / {} • {}/s",
                                format_file_size(item.transferred_bytes),
                                format_file_size(item.total_bytes.max(item.transferred_bytes)),
                                format_file_size(item.speed_bytes_per_sec)
                            ),
                            ManagedTransferStatus::Paused => {
                                format!("{} ({pct}%)", tr_str(&lang, "已暂停", "Paused"))
                            }
                            ManagedTransferStatus::Completed => format!(
                                "{} • {}",
                                tr_str(&lang, "已完成", "Completed"),
                                format_file_size(item.total_bytes.max(item.transferred_bytes))
                            ),
                            ManagedTransferStatus::Failed => item
                                .error
                                .clone()
                                .unwrap_or_else(|| tr_str(&lang, "失败", "Failed").to_string()),
                            ManagedTransferStatus::Cancelled => {
                                tr_str(&lang, "已取消", "Cancelled").to_string()
                            }
                        };
                        let open_path = item.local_path.clone();
                        let reveal_path = item.local_path.clone();
                        let tid_pause = tid.clone();
                        let tid_resume = tid.clone();
                        let tid_cancel = tid.clone();
                        let tid_retry = tid.clone();

                        div()
                            .id(SharedString::from(format!("dl-row-{tid}")))
                            .p(px(10.0))
                            .rounded(px(10.0))
                            .bg(rgb(pal.window_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .overflow_hidden()
                                            .child(tg_icon(IconName::FileDoc, 18.0, pal.accent))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(pal.text_primary))
                                                            .truncate()
                                                            .child(format!(
                                                                "[{dir_tag}] {}",
                                                                item.file_name
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(pal.text_secondary))
                                                            .child(status_text),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .when(item.status == ManagedTransferStatus::Active, |el| {
                                                el.child(dl_action_pill(
                                                    format!("dl-pause-{tid_pause}"),
                                                    tr_str(&lang, "暂停", "Pause"),
                                                    pal,
                                                    cx,
                                                    move |this, cx| {
                                                        this.pending_action = Some(
                                                            DownloadsManagerAction::Pause(
                                                                tid_pause.clone(),
                                                            ),
                                                        );
                                                        cx.notify();
                                                    },
                                                ))
                                            })
                                            .when(item.status == ManagedTransferStatus::Paused, |el| {
                                                el.child(dl_action_pill(
                                                    format!("dl-resume-{tid_resume}"),
                                                    tr_str(&lang, "继续", "Resume"),
                                                    pal,
                                                    cx,
                                                    move |this, cx| {
                                                        this.pending_action = Some(
                                                            DownloadsManagerAction::Resume(
                                                                tid_resume.clone(),
                                                            ),
                                                        );
                                                        cx.notify();
                                                    },
                                                ))
                                            })
                                            .when(
                                                matches!(
                                                    item.status,
                                                    ManagedTransferStatus::Active
                                                        | ManagedTransferStatus::Queued
                                                        | ManagedTransferStatus::Paused
                                                ),
                                                |el| {
                                                    el.child(dl_action_pill(
                                                        format!("dl-cancel-{tid_cancel}"),
                                                        tr_str(&lang, "取消", "Cancel"),
                                                        pal,
                                                        cx,
                                                        move |this, cx| {
                                                            this.pending_action = Some(
                                                                DownloadsManagerAction::Cancel(
                                                                    tid_cancel.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    ))
                                                },
                                            )
                                            .when(
                                                matches!(
                                                    item.status,
                                                    ManagedTransferStatus::Failed
                                                        | ManagedTransferStatus::Cancelled
                                                ),
                                                |el| {
                                                    el.child(dl_action_pill(
                                                        format!("dl-retry-{tid_retry}"),
                                                        tr_str(&lang, "重试", "Retry"),
                                                        pal,
                                                        cx,
                                                        move |this, cx| {
                                                            this.pending_action = Some(
                                                                DownloadsManagerAction::Retry(
                                                                    tid_retry.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    ))
                                                },
                                            )
                                            .when_some(
                                                (item.status == ManagedTransferStatus::Completed)
                                                    .then_some(open_path)
                                                    .flatten(),
                                                |el, p| {
                                                    let reveal_p = reveal_path.clone().unwrap_or_else(|| p.clone());
                                                    el.child(dl_action_pill(
                                                        format!("dl-open-{tid}"),
                                                        tr_str(&lang, "打开", "Open"),
                                                        pal,
                                                        cx,
                                                        move |this, cx| {
                                                            this.pending_action = Some(
                                                                DownloadsManagerAction::OpenFile(
                                                                    p.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    ))
                                                    .child(dl_action_pill(
                                                        format!("dl-reveal-{tid}"),
                                                        tr_str(&lang, "文件夹", "Folder"),
                                                        pal,
                                                        cx,
                                                        move |this, cx| {
                                                            this.pending_action = Some(
                                                                DownloadsManagerAction::RevealInFolder(
                                                                    reveal_p.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    ))
                                                },
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(rgb(pal.input_bg))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(item.progress_fraction()))
                                            .bg(if item.status == ManagedTransferStatus::Failed {
                                                rgb(pal.danger)
                                            } else if item.status == ManagedTransferStatus::Completed
                                            {
                                                rgb(pal.success)
                                            } else {
                                                rgb(pal.accent)
                                            }),
                                    ),
                            )
                    })),
            )
    }
}

fn dl_action_pill(
    id: String,
    label: &str,
    pal: TdesktopThemePalette,
    cx: &mut Context<DownloadsManagerView>,
    on_click: impl Fn(&mut DownloadsManagerView, &mut Context<DownloadsManagerView>) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .bg(rgb(pal.input_bg))
        .hover(move |s| s.bg(rgb(pal.hover_bg)))
        .cursor_pointer()
        .text_size(px(11.0))
        .text_color(rgb(pal.text_primary))
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        .child(label.to_string())
        .into_any_element()
}

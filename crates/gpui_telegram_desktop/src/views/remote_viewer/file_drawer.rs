//! Localized File Transfer Drawer & Remote File Browser pane with upload/download/pause/resume/cancel.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::{
    FileConflictPolicy, FileTransferDirection, FileTransferStatus,
};

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::{
    ComputerWorkbench, WorkbenchCommand, join_remote_path, parent_path,
};
use crate::views::computer_workbench::remote_viewer::hud_bar::hud_chip_dynamic;
use crate::views::computer_workbench::remote_viewer::telemetry::format_transfer_progress;

pub(crate) fn render_transfer_list(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> Div {
    let is_zh = lang.starts_with("zh");
    let mut list = div().flex().flex_col().gap(px(6.0));
    if wb.file_transfers.is_empty() {
        return list.child(
            div()
                .py(px(16.0))
                .text_xs()
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(
                    lang,
                    "暂无文件传输任务，点击「上传文件」或点击远程文件旁的「下载」开始传输。",
                    "No active transfers. Click Upload or Download on any remote file to start.",
                )),
        );
    }

    for (idx, t) in wb.file_transfers.iter().enumerate() {
        let pct = if t.total_bytes == 0 {
            if t.status == FileTransferStatus::Completed {
                100u64
            } else {
                0u64
            }
        } else {
            (t.transferred_bytes.saturating_mul(100) / t.total_bytes).min(100)
        };
        let speed_bps = wb.transfer_speeds_bps.get(&t.transfer_id).copied().unwrap_or(0);
        let progress_line = format_transfer_progress(
            t.transferred_bytes,
            t.total_bytes,
            speed_bps,
            t.status,
            is_zh,
        );
        let tid_toggle = t.transfer_id.clone();
        let tid_cancel = t.transfer_id.clone();
        let dir_tag = match t.direction {
            FileTransferDirection::Upload => tr_str(lang, "↑ 上传", "↑ UP"),
            FileTransferDirection::Download => tr_str(lang, "↓ 下载", "↓ DOWN"),
        };
        let is_paused = matches!(
            t.status,
            FileTransferStatus::Paused | FileTransferStatus::Failed
        );
        let is_terminal = matches!(
            t.status,
            FileTransferStatus::Completed | FileTransferStatus::Cancelled
        );
        let bar_color = match t.status {
            FileTransferStatus::Completed => 0x22C55E,
            FileTransferStatus::Failed | FileTransferStatus::Cancelled => pal.danger,
            FileTransferStatus::Paused => 0xF59E0B,
            _ => pal.accent,
        };
        let file_label = t
            .remote_path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&t.remote_path)
            .to_string();

        list = list.child(
            div()
                .p(px(8.0))
                .rounded(px(8.0))
                .bg(rgb(pal.window_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .truncate()
                                .child(format!("{dir_tag} {file_label}")),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(bar_color))
                                .child(format!("{pct}%")),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(rgb(pal.input_bg))
                        .child(
                            div()
                                .h_full()
                                .w(relative(pct as f32 / 100.0))
                                .rounded(px(2.0))
                                .bg(rgb(bar_color)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(pal.text_secondary))
                                .truncate()
                                .child(progress_line),
                        )
                        .when(!is_terminal, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(("wb-xfer-toggle", idx))
                                            .cursor_pointer()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(rgb(pal.hover_bg))
                                            .text_size(px(10.5))
                                            .text_color(rgb(pal.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if is_paused {
                                                        this.resume_file_transfer(&tid_toggle);
                                                    } else {
                                                        this.pause_file_transfer(&tid_toggle);
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                            .child(if is_paused {
                                                tr_str(lang, "续传", "Resume")
                                            } else {
                                                tr_str(lang, "暂停", "Pause")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(("wb-xfer-cancel", idx))
                                            .cursor_pointer()
                                            .px(px(5.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pal.danger, 0.16,
                                            ))
                                            .text_size(px(10.5))
                                            .text_color(rgb(pal.danger))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.cancel_file_transfer(&tid_cancel);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "取消", "Cancel")),
                                    ),
                            )
                        }),
                ),
        );
    }
    list
}

pub(crate) fn render_file_transfer_drawer(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> AnyElement {
    let list = render_transfer_list(wb, pal, lang, cx);
    div()
        .id("wb-file-transfer-drawer")
        .w(px(330.0))
        .max_h(px(400.0))
        .rounded(px(12.0))
        .bg(rgb(pal.card_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .shadow_xl()
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "文件传输队列", "File Transfers")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(hud_chip_dynamic(
                            "wb-drawer-upload-btn",
                            tr_str(lang, "↑ 上传文件", "↑ Upload"),
                            true,
                            pal.accent,
                            cx.listener(|this, _, _, cx| {
                                let dir = this.remote_cwd.clone();
                                this.enqueue_command(WorkbenchCommand::UploadLocalFile {
                                    remote_dir: dir,
                                });
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .id("wb-file-drawer-close")
                                .cursor_pointer()
                                .px(px(4.0))
                                .text_xs()
                                .text_color(rgb(pal.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.file_drawer_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child("×"),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "冲突策略:", "Conflict:")),
                )
                .child(hud_chip_dynamic(
                    "wb-conflict-overwrite",
                    tr_str(lang, "覆盖", "Overwrite"),
                    wb.file_conflict_policy == FileConflictPolicy::Overwrite,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.set_file_conflict_policy(FileConflictPolicy::Overwrite);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-conflict-rename",
                    tr_str(lang, "重命名", "Rename"),
                    wb.file_conflict_policy == FileConflictPolicy::Rename,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.set_file_conflict_policy(FileConflictPolicy::Rename);
                        cx.notify();
                    }),
                ))
                .child(hud_chip_dynamic(
                    "wb-conflict-skip",
                    tr_str(lang, "跳过", "Skip"),
                    wb.file_conflict_policy == FileConflictPolicy::Skip,
                    pal.accent,
                    cx.listener(|this, _, _, cx| {
                        this.set_file_conflict_policy(FileConflictPolicy::Skip);
                        cx.notify();
                    }),
                )),
        )
        .child(
            div()
                .id("wb-file-drawer-scroll")
                .flex_1()
                .overflow_y_scroll()
                .child(list),
        )
        .into_any_element()
}

pub(crate) fn render_remote_files_column(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> Div {
    let mut files_col = div().flex().flex_col().gap(px(3.0));
    files_col = files_col.child(
        div()
            .id("wb-parent-dir")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(pal.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let next = parent_path(&this.remote_cwd);
                    this.enqueue_command(WorkbenchCommand::ListFiles { path: next });
                    cx.notify();
                }),
            )
            .child(tr_str(lang, ".. (上级目录)", ".. (Parent)")),
    );
    if wb.remote_files.is_empty() {
        files_col = files_col.child(
            div()
                .px(px(8.0))
                .py(px(12.0))
                .text_xs()
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(
                    lang,
                    "点击「刷新」加载远程目录列表",
                    "Click Refresh to load remote directory",
                )),
        );
    } else {
        for (idx, item) in wb.remote_files.iter().enumerate() {
            let item_name = item.clone();
            let item_dl = item.clone();
            let is_dir = item_name.ends_with('/');
            files_col = files_col.child(
                div()
                    .id(("wb-file-item", idx))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(rgb(pal.dialogs_hover_bg)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let clean = item_name.trim_end_matches('/');
                            let joined = join_remote_path(&this.remote_cwd, clean);
                            if is_dir {
                                this.enqueue_command(WorkbenchCommand::ListFiles { path: joined });
                            } else {
                                this.enqueue_command(WorkbenchCommand::ReadRemoteFile {
                                    path: joined,
                                });
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(
                                if is_dir {
                                    IconName::FolderAll
                                } else {
                                    IconName::FileDoc
                                },
                                13.0,
                                if is_dir { pal.accent } else { pal.icon_fg },
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(item.clone()),
                            ),
                    )
                    .when(!is_dir, |row| {
                        row.child(
                            div()
                                .id(("wb-file-dl", idx))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(rgb(pal.input_bg))
                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                .text_size(px(10.0))
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let joined = join_remote_path(
                                            &this.remote_cwd,
                                            item_dl.trim_end_matches('/'),
                                        );
                                        this.enqueue_command(
                                            WorkbenchCommand::DownloadRemoteFile {
                                                remote_path: joined,
                                            },
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "下载", "Download")),
                        )
                    }),
            );
        }
    }
    files_col
}

pub(crate) fn render_files_workspace_pane(
    wb: &ComputerWorkbench,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ComputerWorkbench>,
) -> AnyElement {
    let files_col = render_remote_files_column(wb, pal, lang, cx);
    let transfer_list = render_transfer_list(wb, pal, lang, cx);

    div()
        .flex_1()
        .min_h(px(0.0))
        .p(px(12.0))
        .flex()
        .flex_row()
        .gap(px(12.0))
        // Left: Remote directory browser + preview
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .rounded(px(12.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(9.0))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .truncate()
                                .child(format!(
                                    "{}: {}",
                                    tr_str(lang, "远程目录", "Remote Directory"),
                                    wb.remote_cwd
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(hud_chip_dynamic(
                                    "wb-files-upload-btn",
                                    tr_str(lang, "↑ 上传文件", "↑ Upload File"),
                                    true,
                                    pal.accent,
                                    cx.listener(|this, _, _, cx| {
                                        let dir = this.remote_cwd.clone();
                                        this.enqueue_command(WorkbenchCommand::UploadLocalFile {
                                            remote_dir: dir,
                                        });
                                        cx.notify();
                                    }),
                                ))
                                .child(hud_chip_dynamic(
                                    "wb-refresh-files-btn",
                                    tr_str(lang, "刷新", "Refresh"),
                                    false,
                                    pal.accent,
                                    cx.listener(|this, _, _, cx| {
                                        let path = this.remote_cwd.clone();
                                        this.enqueue_command(WorkbenchCommand::ListFiles { path });
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .id("wb-files-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .p(px(8.0))
                        .child(files_col),
                )
                .when_some(wb.file_preview.as_ref(), |panel, (fname, content)| {
                    panel.child(
                        div()
                            .max_h(px(180.0))
                            .border_t_1()
                            .border_color(rgb(pal.border_fg))
                            .p(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.accent))
                                    .truncate()
                                    .child(fname.clone()),
                            )
                            .child(
                                div()
                                    .id("wb-file-preview-scroll")
                                    .flex_1()
                                    .overflow_y_scroll()
                                    .font_family("monospace")
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(content.clone()),
                            ),
                    )
                }),
        )
        // Right: Active & Completed File Transfer Queue
        .child(
            div()
                .w(px(340.0))
                .flex_shrink_0()
                .h_full()
                .rounded(px(12.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(lang, "传输任务", "Transfer Queue")),
                )
                .child(
                    div()
                        .id("wb-files-transfers-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .child(transfer_list),
                ),
        )
        .into_any_element()
}

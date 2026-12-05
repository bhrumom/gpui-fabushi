//! WindowConnectingWidget: Top status bar showing connection progress, retry backoff,
//! last error detail, offline outbox queue count, and interactive manual reconnect trigger.
//! Upstream: Telegram/SourceFiles/window/window_connecting_widget.h, window_connecting_widget.cpp

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::*;
use serde::{Deserialize, Serialize};

/// Telegram Desktop `kIgnoreStartTimeout`: avoid flashing a "Connecting..." indicator during
/// normal fast (<1.2s) startup or brief WebSocket handshakes.
pub const CONNECTING_BANNER_GRACE_MS: u64 = 1200;

const MAX_ERROR_DETAIL_CHARS: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionStatus {
    Connected,
    Connecting,
    Updating,
    WaitingForNetwork,
    ProxyConnecting,
}

#[derive(Clone)]
pub struct WindowConnectingWidget {
    pub status: ConnectionStatus,
    pub is_visible: bool,
    pub proxy_host: Option<String>,
    pub status_changed_at: Instant,
    pub retry_attempt: u32,
    pub next_retry_in_secs: Option<u64>,
    pub last_error: Option<String>,
    pub pending_outbox_count: usize,
    pub reconnect_requested: bool,
    on_reconnect: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
}

impl fmt::Debug for WindowConnectingWidget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowConnectingWidget")
            .field("status", &self.status)
            .field("is_visible", &self.is_visible)
            .field("proxy_host", &self.proxy_host)
            .field("status_changed_at", &self.status_changed_at)
            .field("retry_attempt", &self.retry_attempt)
            .field("next_retry_in_secs", &self.next_retry_in_secs)
            .field("last_error", &self.last_error)
            .field("pending_outbox_count", &self.pending_outbox_count)
            .field("reconnect_requested", &self.reconnect_requested)
            .field("has_on_reconnect", &self.on_reconnect.is_some())
            .finish()
    }
}

fn truncate_error_detail(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let kept: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{kept}…")
    }
}

impl WindowConnectingWidget {
    pub fn new() -> Self {
        Self {
            status: ConnectionStatus::Connected,
            is_visible: false,
            proxy_host: None,
            status_changed_at: Instant::now(),
            retry_attempt: 0,
            next_retry_in_secs: None,
            last_error: None,
            pending_outbox_count: 0,
            reconnect_requested: false,
            on_reconnect: None,
        }
    }

    pub fn set_status(&mut self, status: ConnectionStatus) {
        if self.status != status {
            self.status = status;
            self.status_changed_at = Instant::now();
        }
        self.is_visible = status != ConnectionStatus::Connected;
        if status == ConnectionStatus::Connected {
            self.retry_attempt = 0;
            self.next_retry_in_secs = None;
            self.last_error = None;
            self.reconnect_requested = false;
        }
    }

    pub fn set_proxy_host(&mut self, host: Option<String>) {
        self.proxy_host = host;
    }

    pub fn set_retry_state(&mut self, attempt: u32, next_retry_in_secs: Option<u64>) {
        self.retry_attempt = attempt;
        self.next_retry_in_secs = next_retry_in_secs;
    }

    pub fn set_last_error(&mut self, err: Option<String>) {
        self.last_error = err
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty());
    }

    pub fn set_pending_outbox_count(&mut self, count: usize) {
        self.pending_outbox_count = count;
    }

    pub fn with_on_reconnect(
        mut self,
        cb: impl Fn(&mut Window, &mut App) + Send + Sync + 'static,
    ) -> Self {
        self.on_reconnect = Some(Arc::new(cb));
        self
    }

    pub fn request_reconnect(&mut self) {
        self.reconnect_requested = true;
    }

    pub fn take_reconnect_requested(&mut self) -> bool {
        std::mem::replace(&mut self.reconnect_requested, false)
    }

    /// Returns a compact localized summary of retry attempt, backoff countdown, and last error.
    pub fn detail_summary(&self, lang_id: &str) -> String {
        let is_zh = lang_id.starts_with("zh");
        let mut parts: Vec<String> = Vec::new();

        match (self.retry_attempt, self.next_retry_in_secs) {
            (attempt, Some(secs)) if attempt > 0 => {
                if is_zh {
                    parts.push(format!("第 {attempt} 次重试 · {secs}秒后重试"));
                } else {
                    parts.push(format!("Attempt #{attempt} · retry in {secs}s"));
                }
            }
            (attempt, None) if attempt > 0 => {
                if is_zh {
                    parts.push(format!("第 {attempt} 次重试"));
                } else {
                    parts.push(format!("Attempt #{attempt}"));
                }
            }
            (0, Some(secs)) => {
                if is_zh {
                    parts.push(format!("{secs}秒后重试"));
                } else {
                    parts.push(format!("Retry in {secs}s"));
                }
            }
            _ => {}
        }

        if let Some(ref err) = self.last_error {
            let brief = truncate_error_detail(err, MAX_ERROR_DETAIL_CHARS);
            if !brief.is_empty() {
                parts.push(brief);
            }
        }

        parts.join(" · ")
    }

    /// Returns a localized compact badge label when there are queued offline messages.
    pub fn pending_outbox_badge_text(&self, lang_id: &str) -> Option<String> {
        if self.pending_outbox_count == 0 {
            return None;
        }
        if lang_id.starts_with("zh") {
            Some(format!("{} 条待发送", self.pending_outbox_count))
        } else {
            Some(format!("{} queued", self.pending_outbox_count))
        }
    }

    /// Returns `true` when the connecting indicator should actually be painted on screen.
    /// `WaitingForNetwork` appears immediately; transient `Connecting`/`Updating` waits for the
    /// Telegram-style grace delay so fast handshakes never cause visual flicker.
    pub fn should_show_banner(&self) -> bool {
        if !self.is_visible {
            return false;
        }
        match self.status {
            ConnectionStatus::Connected => false,
            ConnectionStatus::WaitingForNetwork => true,
            ConnectionStatus::Connecting
            | ConnectionStatus::Updating
            | ConnectionStatus::ProxyConnecting => {
                self.status_changed_at.elapsed() >= Duration::from_millis(CONNECTING_BANNER_GRACE_MS)
            }
        }
    }

    pub fn status_text(&self) -> &'static str {
        match self.status {
            ConnectionStatus::Connected => "Connected",
            ConnectionStatus::Connecting => "Connecting...",
            ConnectionStatus::Updating => "Updating...",
            ConnectionStatus::WaitingForNetwork => "Waiting for network...",
            ConnectionStatus::ProxyConnecting => "Connecting through proxy...",
        }
    }

    pub fn localized_status_text(&self, lang_id: &str) -> &'static str {
        if lang_id.starts_with("zh") {
            match self.status {
                ConnectionStatus::Connected => "已连接",
                ConnectionStatus::Connecting => "连接中…",
                ConnectionStatus::Updating => "正在同步…",
                ConnectionStatus::WaitingForNetwork => "等待网络…",
                ConnectionStatus::ProxyConnecting => "正在通过代理连接…",
            }
        } else {
            self.status_text()
        }
    }
}

impl Default for WindowConnectingWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for WindowConnectingWidget {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_visible {
            return div().into_any_element();
        }
        let detail = self.detail_summary("en");
        let outbox_badge = self.pending_outbox_badge_text("en");
        div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .px(px(12.0))
            .h(px(28.0))
            .w_full()
            .bg(rgb(0x2B5278))
            .text_color(rgb(0xFFFFFF))
            .text_xs()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.status_text()),
            )
            .when(!detail.is_empty(), |el| {
                el.child(
                    div()
                        .max_w(px(360.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgba(0xFFFFFFCC))
                        .child(detail),
                )
            })
            .when_some(outbox_badge, |el, badge| {
                el.child(
                    div()
                        .id("connecting-widget-outbox-badge")
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(999.0))
                        .bg(rgba(0xFFFFFF26))
                        .text_color(rgb(0xFFFFFF))
                        .child(badge),
                )
            })
            .child(
                div()
                    .id("connecting-widget-reconnect-btn")
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .bg(rgba(0xFFFFFF22))
                    .hover(|s| s.bg(rgba(0xFFFFFF38)))
                    .border_1()
                    .border_color(rgba(0xFFFFFF44))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.request_reconnect();
                            if let Some(cb) = this.on_reconnect.clone() {
                                cb(window, cx);
                            }
                            cx.notify();
                        }),
                    )
                    .child("Reconnect now"),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn retry_state_and_error_detail_summary_formats_cleanly() {
        let mut w = WindowConnectingWidget::new();
        w.set_status(ConnectionStatus::Updating);
        w.set_retry_state(2, Some(4));
        assert_eq!(w.detail_summary("en"), "Attempt #2 · retry in 4s");
        assert_eq!(w.detail_summary("zh-CN"), "第 2 次重试 · 4秒后重试");

        w.set_last_error(Some("TLS handshake timed out".to_string()));
        assert_eq!(
            w.detail_summary("en"),
            "Attempt #2 · retry in 4s · TLS handshake timed out"
        );
        assert_eq!(
            w.detail_summary("zh-CN"),
            "第 2 次重试 · 4秒后重试 · TLS handshake timed out"
        );

        let long_err = "x".repeat(120);
        w.set_retry_state(0, None);
        w.set_last_error(Some(long_err));
        let truncated = w.detail_summary("en");
        assert_eq!(truncated.chars().count(), MAX_ERROR_DETAIL_CHARS);
        assert!(truncated.ends_with('…'));
    }

    #[std::prelude::v1::test]
    fn connected_status_clears_retry_error_and_reconnect_flag() {
        let mut w = WindowConnectingWidget::new();
        w.set_status(ConnectionStatus::WaitingForNetwork);
        w.set_retry_state(3, Some(8));
        w.set_last_error(Some("Network unreachable".to_string()));
        w.set_pending_outbox_count(4);
        w.request_reconnect();

        assert!(w.is_visible);
        assert!(w.reconnect_requested);
        assert_eq!(w.retry_attempt, 3);
        assert_eq!(w.next_retry_in_secs, Some(8));
        assert_eq!(w.last_error.as_deref(), Some("Network unreachable"));

        w.set_status(ConnectionStatus::Connected);
        assert!(!w.is_visible);
        assert_eq!(w.retry_attempt, 0);
        assert_eq!(w.next_retry_in_secs, None);
        assert_eq!(w.last_error, None);
        assert!(!w.reconnect_requested);
        // Outbox count is managed independently until messages actually drain.
        assert_eq!(w.pending_outbox_count, 4);
    }

    #[std::prelude::v1::test]
    fn pending_outbox_badge_and_reconnect_request_take_semantics() {
        let mut w = WindowConnectingWidget::new();
        assert_eq!(w.pending_outbox_badge_text("en"), None);
        assert_eq!(w.pending_outbox_badge_text("zh-CN"), None);

        w.set_pending_outbox_count(3);
        assert_eq!(w.pending_outbox_badge_text("en").as_deref(), Some("3 queued"));
        assert_eq!(
            w.pending_outbox_badge_text("zh-CN").as_deref(),
            Some("3 条待发送")
        );

        assert!(!w.take_reconnect_requested());
        w.request_reconnect();
        assert!(w.reconnect_requested);
        assert!(w.take_reconnect_requested());
        assert!(!w.reconnect_requested);
        assert!(!w.take_reconnect_requested());
    }
}

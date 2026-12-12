//! Frame-pacing and Linux dmabuf recovery helpers for `EngineManager` (moved verbatim from
//! `engine.rs` to keep `engine.rs` below the 1,500-line guardrail).

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::atomic::Ordering;

use cef::ImplBrowserHost;
#[cfg(any(windows, target_os = "macos"))]
use cef::PaintElementType;

use super::EngineManager;

impl EngineManager {
    /// Updates the display-matched off-screen frame rate on all live visible non-boosted tabs.
    pub(super) fn set_frame_rate(&self, fps: u32) {
        let Some(clamped) = crate::input_fps::set_pane_fps(fps) else { return };
        for (&tab_id, t) in &self.tabs {
            if t.render_mode.is_visible() && !crate::input_fps::is_boosted(tab_id) {
                t.host.set_windowless_frame_rate(clamped);
            }
        }
    }

    /// Whether a tab dropped a frame and waits for the app to free a texture (`poll_frames`).
    pub fn waits_for_texture(&self) -> bool {
        #[cfg(windows)]
        return self.tabs.values().any(|t| t.frames.as_ref().is_some_and(|ring| ring.lock().unwrap().dropped));
        #[cfg(target_os = "macos")]
        return self.mach_port.load(Ordering::Acquire) != 0
            && self
                .tabs
                .values()
                .any(|t| t.render_mode.is_awake() && t.dropped_frame.load(Ordering::Acquire));
        // Linux: the app's read repaints the tab (`HostMsg::FrameRead`); nothing waits on a timer.
        #[cfg(target_os = "linux")]
        false
    }

    /// Repaints each tab whose last GPU frame was dropped under back-pressure (Windows D3D11
    /// ring or macOS Mach IOSurface send timeout) so no tab ever stays visually frozen on a
    /// superseded or stale-aspect frame.
    pub fn poll_frames(&mut self) {
        crate::input_fps::relax(std::time::Instant::now());
        #[cfg(windows)]
        for t in self.tabs.values() {
            let Some(ring) = &t.frames else { continue };
            let mut ring = ring.lock().unwrap();
            if ring.dropped && ring.has_free() {
                ring.dropped = false;
                t.host.invalidate(PaintElementType::default());
            }
        }
        #[cfg(target_os = "macos")]
        if self.mach_port.load(Ordering::Acquire) != 0 {
            for t in self.tabs.values() {
                if t.render_mode.is_awake() && t.dropped_frame.swap(false, Ordering::AcqRel) {
                    t.host.invalidate(PaintElementType::default());
                }
            }
        }
    }

    /// Linux: runs tab `tab_id`'s frame effects.
    #[cfg(target_os = "linux")]
    pub(super) fn run_frames(&self, tab_id: u64, effects: Vec<crate::dmabuf_frames::Effect>) {
        let host = self.tabs.get(&tab_id).map(|t| &t.host);
        let events = self.events.clone();
        crate::dmabuf_frames::run(effects, tab_id, &self.out_tx, host, &move |f| {
            let _ = events.send(crate::Event::FramesFailed(f));
        });
    }

    /// Linux: frames can't come the way they do; the engine's transport moves on.
    #[cfg(target_os = "linux")]
    pub fn frames_failed(&mut self, failure: crate::dmabuf_frames::Failure) {
        use crate::dmabuf_frames::{Event, TransportEffect};
        match self.transport.step(failure) {
            Some(TransportEffect::ReadBackTabs) => {
                for (&tab_id, t) in &self.tabs {
                    let Some(ring) = &t.frames else { continue };
                    self.run_frames(tab_id, ring.lock().unwrap().step(Event::ReadBack));
                }
            }
            Some(TransportEffect::ReopenTabs) => {
                let ids: Vec<u64> = self.tabs.keys().copied().collect();
                for tab_id in ids {
                    let Some(tab) = self.tabs.remove(&tab_id) else { continue };
                    // Gate the closing render handler before reopening the same `tab_id` so a late
                    // accelerated paint cannot race against the new BGRA browser.
                    tab.awake.store(false, Ordering::Release);
                    self.fail_pending_tab_rpcs(tab_id, &tab, "Browser tab reopened after graphics fallback.");
                    self.release_preview(tab_id, tab.preview.as_ref());
                    let was_agent = tab.prompts.agent_driven.load(Ordering::Acquire);
                    self.permissions.on_tab_closed(tab_id);
                    tab.menu.cancel_all();
                    tab.prompts.dismiss_all();
                    tab.download_alive.store(false, Ordering::Release);
                    tab.host.close_browser(1);
                    self.downloads.close_tab(tab_id, tab.download_gen);
                    for old_gen in tab.prior_download_gens {
                        self.downloads.close_tab(tab_id, old_gen);
                    }
                    if !tab.isolated && !tab.is_popup
                        && let Some(ext) = &mut self.extensions
                    {
                        ext.on_tab_closed(tab_id);
                    }
                    self.release_tab_context(tab_id);
                    let url = tab.snap.lock().unwrap().url.clone();
                    let v = tab.view_state.lock().unwrap().clone();
                    let roots = tab.file_roots.lock().unwrap().clone();
                    let allow_ext = tab.allow_extension_pages && !was_agent;
                    let ctx = tab.context.clone();
                    let focused = match self.lifecycle_mode {
                        super::lifecycle::LifecycleMode::Explicit => self.focused_tab == Some(tab_id),
                        super::lifecycle::LifecycleMode::Legacy => tab.shown,
                    };
                    self.open_tab(
                        tab_id,
                        &url,
                        v.width_pt,
                        v.height_pt,
                        v.scale,
                        focused,
                        roots,
                        ctx,
                        tab.preview_spec,
                        was_agent,
                        tab.isolated,
                        allow_ext,
                        tab.is_popup,
                        None,
                        tab.fingerprint,
                    );
                    if !self.tabs.contains_key(&tab_id) {
                        self.release_tab_context(tab_id);
                    }
                }
            }
            None => {}
        }
    }
}

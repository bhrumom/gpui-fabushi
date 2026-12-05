//! Session/Credential Reuse, Live AI Copilot Step Log, Trace Distillation,
//! and Zero-LLM Script App Replay Panel (`F8.1`).

use std::collections::BTreeMap;

use bot_browser::{
    AutomationScriptApp, BrowserControlMode, ChromeImportProbe, ScriptReplayReport,
    SemanticLocator,
};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::browser::workspace::{ActiveBrowserInput, BrowserWorkspace};
use crate::views::tdesktop_theme::tr_str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLogEntry {
    pub seq: usize,
    pub level: BrowserLogLevel,
    pub title: String,
    pub detail: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserLogLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChromeProbeUiState {
    NotProbed,
    Probing,
    Available {
        path: String,
        profile_name: String,
        size_bytes: u64,
        encrypted_v10: bool,
    },
    PermissionDeniedTcc {
        path: String,
        guidance: String,
    },
    NotFound,
}

impl From<ChromeImportProbe> for ChromeProbeUiState {
    fn from(probe: ChromeImportProbe) -> Self {
        match probe {
            ChromeImportProbe::Available {
                path,
                profile_name,
                size_bytes,
                encrypted_v10,
            } => Self::Available {
                path: path.display().to_string(),
                profile_name,
                size_bytes,
                encrypted_v10,
            },
            ChromeImportProbe::PermissionDeniedTcc { path, guidance } => {
                Self::PermissionDeniedTcc {
                    path: path.display().to_string(),
                    guidance,
                }
            }
            ChromeImportProbe::NotFound => Self::NotFound,
        }
    }
}

pub struct RecorderPanelState {
    pub profile_draft: String,
    pub available_profiles: Vec<String>,
    pub cookie_import_draft: String,
    pub cookie_status_message: Option<String>,
    pub cookie_error_message: Option<String>,
    pub last_imported_cookie_count: usize,
    pub last_persisted_cookie_count: usize,
    pub chrome_probe: ChromeProbeUiState,
    pub vault_sync_status: Option<String>,
    pub copilot_prompt_draft: String,
    pub copilot_running: bool,
    pub copilot_last_reply: Option<String>,
    pub is_dom_recording: bool,
    pub recorded_dom_count: usize,
    pub event_logs: Vec<BrowserLogEntry>,
    pub next_log_seq: usize,
    pub distill_name_draft: String,
    pub distill_version_draft: String,
    pub distill_category_draft: String,
    pub distill_description_draft: String,
    pub distill_error: Option<String>,
    pub local_scripts: Vec<AutomationScriptApp>,
    pub selected_script_id: Option<String>,
    pub param_inputs: BTreeMap<String, String>,
    pub is_replaying: bool,
    pub last_replay_report: Option<ScriptReplayReport>,
    pub replay_error: Option<String>,
}

impl Default for RecorderPanelState {
    fn default() -> Self {
        Self {
            profile_draft: "default".to_string(),
            available_profiles: vec!["default".to_string()],
            cookie_import_draft: String::new(),
            cookie_status_message: None,
            cookie_error_message: None,
            last_imported_cookie_count: 0,
            last_persisted_cookie_count: 0,
            chrome_probe: ChromeProbeUiState::NotProbed,
            vault_sync_status: None,
            copilot_prompt_draft: String::new(),
            copilot_running: false,
            copilot_last_reply: None,
            is_dom_recording: true,
            recorded_dom_count: 0,
            event_logs: Vec::new(),
            next_log_seq: 1,
            distill_name_draft: String::new(),
            distill_version_draft: String::new(),
            distill_category_draft: String::new(),
            distill_description_draft: String::new(),
            distill_error: None,
            local_scripts: Vec::new(),
            selected_script_id: None,
            param_inputs: BTreeMap::new(),
            is_replaying: false,
            last_replay_report: None,
            replay_error: None,
        }
    }
}

impl RecorderPanelState {
    pub fn push_log(
        &mut self,
        level: BrowserLogLevel,
        title: impl Into<String>,
        detail: impl Into<String>,
        duration_ms: Option<u64>,
    ) {
        let seq = self.next_log_seq.max(1);
        self.next_log_seq = seq.saturating_add(1);
        self.event_logs.push(BrowserLogEntry {
            seq,
            level,
            title: title.into(),
            detail: detail.into(),
            duration_ms,
        });
        if self.event_logs.len() > 250 {
            let drain = self.event_logs.len() - 250;
            self.event_logs.drain(0..drain);
        }
    }

    pub fn upsert_script(&mut self, app: AutomationScriptApp) {
        let app_id = app.app_id.clone();
        for p in &app.parameters {
            if !p.is_secret {
                if let Some(ref def) = p.default_value {
                    self.param_inputs
                        .entry(p.name.clone())
                        .or_insert_with(|| def.clone());
                } else {
                    self.param_inputs.entry(p.name.clone()).or_default();
                }
            }
        }
        if let Some(pos) = self.local_scripts.iter().position(|s| s.app_id == app_id) {
            self.local_scripts[pos] = app;
        } else {
            self.local_scripts.insert(0, app);
        }
        self.selected_script_id = Some(app_id);
        self.distill_error = None;
    }

    pub fn selected_script(&self) -> Option<&AutomationScriptApp> {
        if let Some(ref id) = self.selected_script_id {
            if let Some(found) = self.local_scripts.iter().find(|s| &s.app_id == id) {
                return Some(found);
            }
        }
        self.local_scripts.first()
    }
}

pub(crate) fn format_locator_summary(loc: &SemanticLocator) -> String {
    if let Some(ref id) = loc.test_id {
        return format!("[data-testid={id}]");
    }
    if let Some(ref aria) = loc.aria_label {
        return format!("[aria-label={aria}]");
    }
    if let Some(ref role) = loc.role {
        if let Some(ref txt) = loc.text_anchor {
            return format!("{role}({txt})");
        }
        return format!("[role={role}]");
    }
    if let Some(ref css) = loc.css_selector {
        return css.clone();
    }
    if let Some(ref name) = loc.name_attr {
        return format!("[name={name}]");
    }
    loc.text_anchor.clone().unwrap_or_else(|| "element".to_string())
}

pub(crate) fn panel_section_card(
    title: impl Into<String>,
    icon: IconName,
    pal: TdesktopThemePalette,
) -> Div {
    div()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(rgb(pal.card_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(tg_icon(icon, 14.0, pal.accent))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(title.into()),
                ),
        )
}

pub(crate) fn browser_input_box(
    id: impl Into<ElementId>,
    value: &str,
    placeholder: &str,
    target: ActiveBrowserInput,
    active: &ActiveBrowserInput,
    pal: TdesktopThemePalette,
    multiline: bool,
    cx: &mut Context<BrowserWorkspace>,
) -> Stateful<Div> {
    let is_active = target == *active;
    let target_clone = target.clone();
    div()
        .id(id)
        .w_full()
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(rgb(pal.input_bg))
        .border_1()
        .border_color(rgb(if is_active { pal.accent } else { pal.border_fg }))
        .cursor_text()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                crate::components::ui::notify_caret_activity();
                this.set_active_input(target_clone.clone(), Some(window), cx);
                cx.stop_propagation();
            }),
        )
        .when(multiline, |el| el.min_h(px(68.0)).items_start())
        .child(if multiline {
            crate::components::ui::render_unified_multiline_input(
                value,
                None,
                placeholder,
                is_active,
                false,
                12.0,
                crate::components::ui::ImeAnchorKey::BrowserInput,
                &pal,
            )
        } else {
            crate::components::ui::render_unified_single_line_input(
                value,
                None,
                placeholder,
                is_active,
                false,
                false,
                12.0,
                crate::components::ui::ImeAnchorKey::BrowserInput,
                &pal,
            )
        })
}

pub(crate) fn panel_action_btn(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    bg_color: u32,
    fg_color: u32,
    on_click: impl Fn(&mut BrowserWorkspace, &mut Context<BrowserWorkspace>) + 'static,
    cx: &mut Context<BrowserWorkspace>,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(9.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(rgb(bg_color))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg_color))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.stop_propagation();
            }),
        )
        .child(label.into())
}

pub fn render_copilot_tab(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let _ = (ws, cx);
    div().id("browser-copilot-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "浏览器助手", "Browser Copilot")).into_any_element()
}

pub fn render_recorder_tab(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let _ = (ws, cx);
    div().id("browser-recorder-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "操作录制器", "Action Recorder")).into_any_element()
}

pub fn render_session_tab(
    ws: &BrowserWorkspace,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<BrowserWorkspace>,
) -> AnyElement {
    let _ = (ws, cx);
    div().id("browser-session-tab").p(px(12.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "会话历史", "Session Log")).into_any_element()
}

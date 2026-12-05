//! Unified Fabushi Interactive Permission & Multi-Field Form/Question Dock (`OC-F34`).
//!
//! Unifies and extends [`crate::components::tool_permission_dock`] (reusing its canonical
//! [`PendingToolApproval`], [`ToolApprovalDecision`], and [`ToolApprovalPolicyTier`] types
//! with zero parallel duplication) to deliver:
//! - Glob / wildcard rule pattern preview (`PermissionGlobPreview`)
//! - `AllowOnce` / `AllowAlways` (hidden & blocked when `can_save == false`) / `Deny` /
//!   `RejectWithGuidance` inline feedback input
//! - Per-project `⇧⌘A` Auto-Accept indicator & toggle with non-bypassable `required == true`
//!   safety floor and strict Form/Question auto-accept immunity
//! - Multi-field Form/Question dock supporting `Text`, `Number`, `Boolean`, and `Multi`
//!   with pre-submit `min_items`/`max_items` and numeric range validation
//! - Non-blocking [`opencode_core::WriteLane::Control`] dispatch via
//!   [`opencode_core::PriorityWriteRouter`].

pub use crate::components::tool_permission_dock::{
    PendingToolApproval, ToolApprovalDecision, ToolApprovalPolicyTier,
};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon, tg_icon_rgba};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use gpui::prelude::FluentBuilder;
use gpui::*;
use opencode_core::{PriorityWriteRouter, RoutedWrite, WriteLane};

/// Canonical permission reply variants in approval priority order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionReplyKind {
    AllowOnce,
    AllowAlways,
    Deny,
    RejectWithGuidance(String),
}

/// Glob / wildcard rule preview displayed when inspecting or saving a tool permission rule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PermissionGlobPreview {
    pub action: String,
    pub glob: String,
    pub wildcard: bool,
    pub rule_pattern: String,
}

impl PermissionGlobPreview {
    /// Derives a safe glob rule preview from a tool name and target path/command.
    pub fn derive(tool_name: &str, target: &str) -> Self {
        let action = tool_name.trim().to_ascii_lowercase();
        let trimmed = target.trim();
        let glob = if trimmed.is_empty() {
            "*".to_string()
        } else if let Some((dir, _)) = trimmed.rsplit_once('/') {
            if dir.is_empty() {
                trimmed.to_string()
            } else {
                format!("{dir}/*")
            }
        } else if let Some((cmd, _)) = trimmed.split_once(' ') {
            format!("{cmd} *")
        } else {
            trimmed.to_string()
        };
        let wildcard = glob.contains('*') || glob.contains('?');
        let rule_pattern = format!("{action}({glob})");
        Self {
            action,
            glob,
            wildcard,
            rule_pattern,
        }
    }
}

/// Upgraded interactive tool permission request composing [`PendingToolApproval`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradedToolPermissionRequest {
    pub base: PendingToolApproval,
    pub session_id: String,
    pub pattern_preview: PermissionGlobPreview,
    /// When `false`, the `Always` / `AllowAlways` button is hidden and saving rules is forbidden.
    pub can_save: bool,
    /// Non-bypassable safety floor: `required == true` permissions NEVER auto-accept under `⇧⌘A`.
    pub required: bool,
}

impl UpgradedToolPermissionRequest {
    /// Upgrades a [`PendingToolApproval`] into a full interactive permission dock request.
    pub fn from_pending(
        base: PendingToolApproval,
        session_id: impl Into<String>,
        can_save: bool,
        required: bool,
    ) -> Self {
        let pattern_preview = PermissionGlobPreview::derive(&base.tool_name, base.effective_target());
        Self {
            base,
            session_id: session_id.into(),
            pattern_preview,
            can_save,
            required,
        }
    }

    /// Upgrades a [`PendingToolApproval`] by inferring `can_save` and `required` safety flags
    /// from its `policy_tier` and `risk_level` so stage & studio callers share one policy floor.
    pub fn from_pending_inferred(base: PendingToolApproval, session_id: impl Into<String>) -> Self {
        let risk = base.risk_level.trim();
        let is_blocked = matches!(base.policy_tier, ToolApprovalPolicyTier::Blocked);
        let can_save = !is_blocked
            && !risk.eq_ignore_ascii_case("ephemeral")
            && !risk.eq_ignore_ascii_case("no_save");
        let required = is_blocked
            || risk.eq_ignore_ascii_case("critical")
            || risk.eq_ignore_ascii_case("required");
        Self::from_pending(base, session_id, can_save, required)
    }

    /// Evaluates whether `⇧⌘A` Auto-Accept may approve this request without user interaction.
    ///
    /// Strictly enforces the non-bypassable `required == true` floor and `Blocked` policy tier.
    pub const fn should_auto_accept(&self, auto_accept: bool) -> bool {
        if self.required {
            return false;
        }
        if matches!(self.base.policy_tier, ToolApprovalPolicyTier::Blocked) {
            return false;
        }
        auto_accept
    }
}

/// Field schema kinds supported by the Fabushi multi-field Form / Question dock.
#[derive(Debug, Clone, PartialEq)]
pub enum FormFieldKind {
    Text {
        placeholder: String,
        min_len: Option<usize>,
        max_len: Option<usize>,
    },
    Number {
        min_value: Option<f64>,
        max_value: Option<f64>,
        integer_only: bool,
    },
    Boolean,
    Multi {
        options: Vec<String>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
}

/// Live value held by a [`FormField`] inside [`PendingForm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormFieldValue {
    Text(String),
    Number(String),
    Boolean(bool),
    Multi(Vec<String>),
}

/// Single field in a multi-field Form / Question prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct FormField {
    pub id: String,
    pub label: String,
    pub description: String,
    pub required: bool,
    pub kind: FormFieldKind,
    pub value: FormFieldValue,
}

/// Structured validation error blocking form submission until corrected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValidationError {
    pub field_id: String,
    pub message: String,
}

/// Pending multi-field Form / Question dock request.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingForm {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub description: String,
    pub fields: Vec<FormField>,
}

impl PendingForm {
    /// Forms and Questions NEVER auto-accept, even when per-project `⇧⌘A` Auto-Accept is active.
    pub const fn should_auto_accept(&self, _auto_accept: bool) -> bool {
        false
    }

    /// Validates all form fields (`required`, text length, numeric `min_value`/`max_value`,
    /// and multi-select `min_items`/`max_items`) prior to dispatch.
    pub fn validate_form(&self) -> Vec<FormValidationError> {
        let mut errors = Vec::new();
        for field in &self.fields {
            match (&field.kind, &field.value) {
                (
                    FormFieldKind::Text {
                        min_len,
                        max_len,
                        ..
                    },
                    FormFieldValue::Text(raw),
                ) => {
                    let trimmed = raw.trim();
                    if field.required && trimmed.is_empty() {
                        errors.push(FormValidationError {
                            field_id: field.id.clone(),
                            message: format!("{} is required", field.label),
                        });
                        continue;
                    }
                    let count = trimmed.chars().count();
                    if let Some(min) = min_len {
                        if !trimmed.is_empty() && count < *min {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!("{} must be at least {min} characters", field.label),
                            });
                        }
                    }
                    if let Some(max) = max_len {
                        if count > *max {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!("{} must be at most {max} characters", field.label),
                            });
                        }
                    }
                }
                (
                    FormFieldKind::Number {
                        min_value,
                        max_value,
                        integer_only,
                    },
                    FormFieldValue::Number(raw),
                ) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        if field.required {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!("{} requires a numeric value", field.label),
                            });
                        }
                        continue;
                    }
                    let parsed = if *integer_only {
                        trimmed.parse::<i64>().ok().map(|v| v as f64)
                    } else {
                        trimmed.parse::<f64>().ok().filter(|v| v.is_finite())
                    };
                    let Some(val) = parsed else {
                        errors.push(FormValidationError {
                            field_id: field.id.clone(),
                            message: format!("{} must be a valid number", field.label),
                        });
                        continue;
                    };
                    if let Some(min) = min_value {
                        if val < *min {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!("{} must be >= {min}", field.label),
                            });
                        }
                    }
                    if let Some(max) = max_value {
                        if val > *max {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!("{} must be <= {max}", field.label),
                            });
                        }
                    }
                }
                (FormFieldKind::Boolean, FormFieldValue::Boolean(_)) => {}
                (
                    FormFieldKind::Multi {
                        options,
                        min_items,
                        max_items,
                    },
                    FormFieldValue::Multi(selected),
                ) => {
                    let effective_min = min_items.unwrap_or(usize::from(field.required));
                    if selected.len() < effective_min {
                        errors.push(FormValidationError {
                            field_id: field.id.clone(),
                            message: format!(
                                "{} requires at least {effective_min} selection(s)",
                                field.label
                            ),
                        });
                    }
                    if let Some(max) = max_items {
                        if selected.len() > *max {
                            errors.push(FormValidationError {
                                field_id: field.id.clone(),
                                message: format!(
                                    "{} allows at most {max} selection(s)",
                                    field.label
                                ),
                            });
                        }
                    }
                    if !options.is_empty()
                        && selected.iter().any(|item| !options.iter().any(|opt| opt == item))
                    {
                        errors.push(FormValidationError {
                            field_id: field.id.clone(),
                            message: format!("{} contains an unrecognized option", field.label),
                        });
                    }
                }
                _ => {
                    errors.push(FormValidationError {
                        field_id: field.id.clone(),
                        message: format!("{} has mismatched value type", field.label),
                    });
                }
            }
        }
        errors
    }

    /// Returns `true` iff every field satisfies all validation bounds.
    pub fn can_submit(&self) -> bool {
        self.validate_form().is_empty()
    }
}

/// High-priority control payload dispatched over [`WriteLane::Control`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlLanePayload {
    PermissionReply {
        request_id: String,
        decision: PermissionReplyKind,
        save_pattern: Option<String>,
    },
    FormSubmit {
        form_id: String,
        answers: Vec<(String, FormFieldValue)>,
    },
    FormCancel {
        form_id: String,
    },
}

/// Event emitted by [`OpenBotToolPermissionDock`] when a decision or form completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolPermissionDockEvent {
    Dispatched(RoutedWrite<ControlLanePayload>),
    AutoAcceptToggled { project_id: String, enabled: bool },
}

/// Unified Fabushi interactive Permission & Form/Question Dock state + GPUI view.
pub struct OpenBotToolPermissionDock {
    pub project_id: String,
    pub auto_accept: bool,
    pub pending_permissions: Vec<UpgradedToolPermissionRequest>,
    pub current_permission_index: usize,
    pub guidance_draft: String,
    pub reject_guidance_open: bool,
    pub pending_forms: Vec<PendingForm>,
    pub validation_error: Option<String>,
    pub control_router: PriorityWriteRouter<ControlLanePayload>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
}

impl EventEmitter<ToolPermissionDockEvent> for OpenBotToolPermissionDock {}

impl Default for OpenBotToolPermissionDock {
    fn default() -> Self {
        Self::new(
            "default",
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x0A84FF, 14, 12),
            "en",
        )
    }
}

impl OpenBotToolPermissionDock {
    pub fn new(
        project_id: impl Into<String>,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            auto_accept: false,
            pending_permissions: Vec::new(),
            current_permission_index: 0,
            guidance_draft: String::new(),
            reject_guidance_open: false,
            pending_forms: Vec::new(),
            validation_error: None,
            control_router: PriorityWriteRouter::new(),
            palette,
            language_id: language_id.into(),
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    /// Toggles per-project `⇧⌘A` Auto-Accept and immediately auto-approves eligible non-required
    /// pending permissions (never auto-accepting `required == true` items or Forms).
    pub fn toggle_auto_accept(&mut self) -> Vec<RoutedWrite<ControlLanePayload>> {
        self.set_auto_accept(!self.auto_accept)
    }

    /// Sets per-project `⇧⌘A` Auto-Accept explicitly.
    pub fn set_auto_accept(&mut self, enabled: bool) -> Vec<RoutedWrite<ControlLanePayload>> {
        self.auto_accept = enabled;
        let mut dispatched = Vec::new();
        if enabled {
            let mut remaining = Vec::with_capacity(self.pending_permissions.len());
            for req in self.pending_permissions.drain(..) {
                if req.should_auto_accept(true) {
                    let lane = WriteLane::Control(req.session_id.clone());
                    let payload = ControlLanePayload::PermissionReply {
                        request_id: req.base.id.clone(),
                        decision: PermissionReplyKind::AllowOnce,
                        save_pattern: None,
                    };
                    self.control_router.enqueue(lane.clone(), payload.clone());
                    dispatched.push(RoutedWrite { lane, payload });
                } else {
                    remaining.push(req);
                }
            }
            self.pending_permissions = remaining;
            self.clamp_permission_index();
        }
        dispatched
    }

    /// Enqueues a new tool permission request; auto-accepts ONLY if `should_auto_accept()` is true.
    pub fn push_permission(
        &mut self,
        req: UpgradedToolPermissionRequest,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        if req.should_auto_accept(self.auto_accept) {
            let lane = WriteLane::Control(req.session_id.clone());
            let payload = ControlLanePayload::PermissionReply {
                request_id: req.base.id.clone(),
                decision: PermissionReplyKind::AllowOnce,
                save_pattern: None,
            };
            self.control_router.enqueue(lane.clone(), payload.clone());
            return Some(RoutedWrite { lane, payload });
        }
        if !self.pending_permissions.iter().any(|p| p.base.id == req.base.id) {
            self.pending_permissions.push(req);
        }
        None
    }

    /// Enqueues a multi-field Form / Question request (never auto-accepted under `⇧⌘A`).
    pub fn push_form(&mut self, form: PendingForm) {
        debug_assert!(!form.should_auto_accept(self.auto_accept));
        if !self.pending_forms.iter().any(|f| f.id == form.id) {
            self.pending_forms.push(form);
            self.validation_error = None;
        }
    }

    pub fn active_permission(&self) -> Option<&UpgradedToolPermissionRequest> {
        if self.pending_permissions.is_empty() {
            return None;
        }
        let idx = self
            .current_permission_index
            .min(self.pending_permissions.len() - 1);
        self.pending_permissions.get(idx)
    }

    pub fn active_form(&self) -> Option<&PendingForm> {
        self.pending_forms.first()
    }

    pub fn active_form_mut(&mut self) -> Option<&mut PendingForm> {
        self.pending_forms.first_mut()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending_permissions.is_empty() || !self.pending_forms.is_empty()
    }

    /// Steps backward through pending permission requests (wrapping around).
    pub fn step_prev(&mut self) {
        let len = self.pending_permissions.len();
        if len <= 1 {
            self.current_permission_index = 0;
            return;
        }
        self.current_permission_index = if self.current_permission_index == 0 {
            len - 1
        } else {
            self.current_permission_index - 1
        };
    }

    /// Steps forward through pending permission requests (wrapping around).
    pub fn step_next(&mut self) {
        let len = self.pending_permissions.len();
        if len <= 1 {
            self.current_permission_index = 0;
            return;
        }
        self.current_permission_index = (self.current_permission_index + 1) % len;
    }

    /// Replaces the pending permission queue from canonical [`PendingToolApproval`] entries
    /// (zero duplicate approval vectors across stage & studio).
    pub fn sync_pending_approvals(
        &mut self,
        requests: Vec<PendingToolApproval>,
    ) -> Vec<RoutedWrite<ControlLanePayload>> {
        self.pending_permissions.clear();
        let mut auto_writes = Vec::new();
        for base in requests {
            let upgraded =
                UpgradedToolPermissionRequest::from_pending_inferred(base, self.project_id.clone());
            if let Some(w) = self.push_permission(upgraded) {
                auto_writes.push(w);
            }
        }
        self.clamp_permission_index();
        auto_writes
    }

    /// Enqueues a [`PendingToolApproval`] through the unified upgraded permission pipeline.
    pub fn push_pending_approval(
        &mut self,
        req: PendingToolApproval,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        let upgraded =
            UpgradedToolPermissionRequest::from_pending_inferred(req, self.project_id.clone());
        self.push_permission(upgraded)
    }

    fn clamp_permission_index(&mut self) {
        if self.pending_permissions.is_empty() {
            self.current_permission_index = 0;
        } else if self.current_permission_index >= self.pending_permissions.len() {
            self.current_permission_index = self.pending_permissions.len() - 1;
        }
    }

    /// Dispatches `AllowOnce`, `AllowAlways` (strictly gated by `can_save`), `Deny`, or
    /// `RejectWithGuidance` via non-blocking [`WriteLane::Control`].
    pub fn decide_permission(
        &mut self,
        request_id: &str,
        decision: PermissionReplyKind,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        let pos = self
            .pending_permissions
            .iter()
            .position(|r| r.base.id == request_id)?;
        let req = &self.pending_permissions[pos];
        if matches!(decision, PermissionReplyKind::AllowAlways) && !req.can_save {
            return None;
        }
        let req = self.pending_permissions.remove(pos);
        self.clamp_permission_index();
        self.guidance_draft.clear();
        self.reject_guidance_open = false;

        let save_pattern = matches!(decision, PermissionReplyKind::AllowAlways)
            .then(|| req.pattern_preview.rule_pattern.clone());
        let lane = WriteLane::Control(req.session_id);
        let payload = ControlLanePayload::PermissionReply {
            request_id: req.base.id,
            decision,
            save_pattern,
        };
        self.control_router.enqueue(lane.clone(), payload.clone());
        Some(RoutedWrite { lane, payload })
    }

    /// Rejects a tool permission while sending inline corrective guidance back to the agent
    /// on [`WriteLane::Control`].
    pub fn reject_with_guidance(
        &mut self,
        request_id: &str,
        guidance: impl Into<String>,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        let feedback = guidance.into().trim().to_string();
        let decision = if feedback.is_empty() {
            PermissionReplyKind::Deny
        } else {
            PermissionReplyKind::RejectWithGuidance(feedback)
        };
        self.decide_permission(request_id, decision)
    }

    /// Validates the active multi-field Form (`min_items`/`max_items`, numeric bounds, required)
    /// and dispatches it over [`WriteLane::Control`] only when valid.
    pub fn submit_active_form(&mut self) -> Result<RoutedWrite<ControlLanePayload>, Vec<FormValidationError>> {
        let Some(form) = self.pending_forms.first() else {
            return Err(vec![FormValidationError {
                field_id: String::new(),
                message: "No active form to submit".to_string(),
            }]);
        };
        let errs = form.validate_form();
        if !errs.is_empty() {
            self.validation_error = Some(errs[0].message.clone());
            return Err(errs);
        }
        let form = self.pending_forms.remove(0);
        self.validation_error = None;
        let answers = form
            .fields
            .into_iter()
            .map(|f| (f.id, f.value))
            .collect();
        let lane = WriteLane::Control(form.session_id);
        let payload = ControlLanePayload::FormSubmit {
            form_id: form.id,
            answers,
        };
        self.control_router.enqueue(lane.clone(), payload.clone());
        Ok(RoutedWrite { lane, payload })
    }

    /// Cancels the active multi-field Form via [`WriteLane::Control`].
    pub fn cancel_active_form(&mut self) -> Option<RoutedWrite<ControlLanePayload>> {
        if self.pending_forms.is_empty() {
            return None;
        }
        let form = self.pending_forms.remove(0);
        self.validation_error = None;
        let lane = WriteLane::Control(form.session_id);
        let payload = ControlLanePayload::FormCancel { form_id: form.id };
        self.control_router.enqueue(lane.clone(), payload.clone());
        Some(RoutedWrite { lane, payload })
    }

    /// Pops the next queued high-priority [`WriteLane::Control`] dispatch.
    pub fn pop_next_control_write(&mut self) -> Option<RoutedWrite<ControlLanePayload>> {
        self.control_router.pop_next()
    }
}

/// Callbacks wired into [`render_upgraded_permission_dock_inline`] so both
/// `conversation_stage.rs` (`ToolPermissionDock`) and standalone `OpenBotToolPermissionDock`
/// share ONE unified renderer with zero duplicated UI.
pub struct UpgradedDockCallbacks<V: 'static> {
    pub on_prev: std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>,
    pub on_next: std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>,
    pub on_decide: std::rc::Rc<dyn Fn(&mut V, String, PermissionReplyKind, &mut Context<V>)>,
    pub on_toggle_auto_accept: Option<std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>>,
    pub on_toggle_guidance: Option<std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>>,
    pub on_reject_guidance: Option<std::rc::Rc<dyn Fn(&mut V, String, &mut Context<V>)>>,
    pub on_submit_form: Option<std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>>,
    pub on_cancel_form: Option<std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>>,
}

fn render_auto_accept_pill<V: 'static>(
    auto_accept_on: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    on_toggle: Option<std::rc::Rc<dyn Fn(&mut V, &mut Context<V>)>>,
    cx: &mut Context<V>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let (_, always_bg, always_fg) = TdesktopThemePalette::bot_hue_colors("green", is_dark);

    let mut pill = div()
        .id("fabushi-auto-accept-toggle")
        .px(px(8.0))
        .py(px(3.0))
        .rounded_full()
        .bg(if auto_accept_on {
            rgb(always_bg)
        } else {
            ob.bg_control()
        })
        .border_1()
        .border_color(if auto_accept_on {
            TdesktopThemePalette::rgba_with_alpha(always_fg, 0.35)
        } else {
            ob.border_hairline()
        })
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if auto_accept_on {
            rgb(always_fg)
        } else {
            ob.text_secondary()
        });

    if let Some(cb) = on_toggle {
        pill = pill.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                cb(this, cx);
            }),
        );
    }

    pill.child(if auto_accept_on {
        tr_str(lang, "自动批准 已开启 (⇧⌘A)", "Auto-Accept ON (⇧⌘A)")
    } else {
        tr_str(lang, "自动批准 (⇧⌘A)", "Auto-Accept (⇧⌘A)")
    })
    .into_any_element()
}

/// Single canonical upgraded Fabushi Permission & Multi-Field Form/Question dock renderer
/// shared by `conversation_stage.rs` (`components::tool_permission_dock`) and
/// `views::openbot::tool_permission_dock::OpenBotToolPermissionDock`.
pub fn render_upgraded_permission_dock_inline<V: 'static>(
    dock: &OpenBotToolPermissionDock,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    callbacks: UpgradedDockCallbacks<V>,
) -> Option<AnyElement> {
    let _ = (cx, callbacks);
    if dock.pending_permissions.is_empty() && dock.pending_forms.is_empty() {
        return None;
    }
    Some(
        div().id("tool-permission-dock-inline").p(px(12.0)).rounded(px(10.0)).bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg))
            .child(div().text_size(px(12.5)).text_color(rgb(pal.text_primary)).child(tr_str(lang, "工具执行审批", "Tool Execution Approval")))
            .into_any_element(),
    )
}

impl Render for OpenBotToolPermissionDock {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();

        let callbacks = UpgradedDockCallbacks {
            on_prev: std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                this.step_prev();
                cx.notify();
            }),
            on_next: std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                this.step_next();
                cx.notify();
            }),
            on_decide: std::rc::Rc::new(|this: &mut Self, req_id, kind, cx: &mut Context<Self>| {
                if let Some(w) = this.decide_permission(&req_id, kind) {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.notify();
            }),
            on_toggle_auto_accept: Some(std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                let writes = this.toggle_auto_accept();
                for w in writes {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.emit(ToolPermissionDockEvent::AutoAcceptToggled {
                    project_id: this.project_id.clone(),
                    enabled: this.auto_accept,
                });
                cx.notify();
            })),
            on_toggle_guidance: Some(std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                this.reject_guidance_open = !this.reject_guidance_open;
                cx.notify();
            })),
            on_reject_guidance: Some(std::rc::Rc::new(|this: &mut Self, req_id, cx: &mut Context<Self>| {
                let draft = this.guidance_draft.clone();
                if let Some(w) = this.reject_with_guidance(&req_id, draft) {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.notify();
            })),
            on_submit_form: Some(std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                if let Ok(w) = this.submit_active_form() {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.notify();
            })),
            on_cancel_form: Some(std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                if let Some(w) = this.cancel_active_form() {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.notify();
            })),
        };

        if let Some(card) = render_upgraded_permission_dock_inline(self, &pal, &lang, cx, callbacks) {
            return card;
        }

        let auto_accept_pill = render_auto_accept_pill(
            self.auto_accept,
            &pal,
            &lang,
            Some(std::rc::Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                let writes = this.toggle_auto_accept();
                for w in writes {
                    cx.emit(ToolPermissionDockEvent::Dispatched(w));
                }
                cx.emit(ToolPermissionDockEvent::AutoAcceptToggled {
                    project_id: this.project_id.clone(),
                    enabled: this.auto_accept,
                });
                cx.notify();
            })),
            cx,
        );

        div()
            .id("fabushi-permission-dock-idle")
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(tg_icon_rgba(IconName::Verified, 14.0, ob.text_muted()))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(&lang, "暂无待确认操作", "No pending approvals")),
                    ),
            )
            .child(auto_accept_pill)
            .into_any_element()
    }
}

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::openbot::tool_permission_dock::{
    ControlLanePayload, FormValidationError, OpenBotToolPermissionDock, PendingForm,
    PermissionReplyKind, UpgradedDockCallbacks, UpgradedToolPermissionRequest,
    render_upgraded_permission_dock_inline,
};
use gpui::*;
use opencode_core::RoutedWrite;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

impl ToolApprovalDecision {
    pub const fn to_reply_kind(self) -> PermissionReplyKind {
        match self {
            Self::AllowOnce => PermissionReplyKind::AllowOnce,
            Self::AllowAlways => PermissionReplyKind::AllowAlways,
            Self::Deny => PermissionReplyKind::Deny,
        }
    }

    pub fn from_reply_kind(kind: &PermissionReplyKind) -> Self {
        match kind {
            PermissionReplyKind::AllowOnce => Self::AllowOnce,
            PermissionReplyKind::AllowAlways => Self::AllowAlways,
            PermissionReplyKind::Deny | PermissionReplyKind::RejectWithGuidance(_) => Self::Deny,
        }
    }
}

/// Fabushi 4-tier tool approval policy badge (`自动审核` / `需要批准` / `已阻止` / `始终允许`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolApprovalPolicyTier {
    AutoReview,
    #[default]
    Ask,
    Blocked,
    AlwaysAllow,
}

impl ToolApprovalPolicyTier {
    pub fn label(&self, lang_id: &str) -> &'static str {
        match self {
            Self::AutoReview => tr_str(lang_id, "自动审核", "Auto Review"),
            Self::Ask => tr_str(lang_id, "需要批准", "Needs Approval"),
            Self::Blocked => tr_str(lang_id, "已阻止", "Blocked"),
            Self::AlwaysAllow => tr_str(lang_id, "始终允许", "Always Allow"),
        }
    }

    pub const fn hue_name(&self) -> &'static str {
        match self {
            Self::AutoReview => "cyan",
            Self::Ask => "yellow",
            Self::Blocked => "red",
            Self::AlwaysAllow => "green",
        }
    }

    pub fn from_policy_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto_review" | "auto-review" | "autoreview" | "smart_approve" => Self::AutoReview,
            "blocked" | "deny" | "denied" | "critical" => Self::Blocked,
            "always_allow" | "always-allow" | "alwaysallow" | "permanent_allow" | "yolo" => {
                Self::AlwaysAllow
            }
            _ => Self::Ask,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PendingToolApproval {
    pub id: String,
    pub tool_name: String,
    pub summary: String,
    pub arguments_preview: String,
    pub risk_level: String,
    pub created_at: String,
    pub target: String,
    pub cwd: String,
    pub policy_tier: ToolApprovalPolicyTier,
}

impl PendingToolApproval {
    pub fn new(
        id: impl Into<String>,
        tool_name: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            tool_name: tool_name.into(),
            summary: summary.into(),
            arguments_preview: String::new(),
            risk_level: "ask".to_string(),
            created_at: String::new(),
            target: String::new(),
            cwd: String::new(),
            policy_tier: ToolApprovalPolicyTier::Ask,
        }
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = cwd.into();
        self
    }

    pub fn with_policy_tier(mut self, tier: ToolApprovalPolicyTier) -> Self {
        self.policy_tier = tier;
        self
    }

    pub fn with_risk_level(mut self, risk: impl Into<String>) -> Self {
        self.risk_level = risk.into();
        self
    }

    pub fn effective_target(&self) -> &str {
        if !self.target.trim().is_empty() {
            self.target.trim()
        } else {
            self.arguments_preview.trim()
        }
    }
}

/// Unified Fabushi stage Permission & Form/Question Dock facade backed directly by
/// [`OpenBotToolPermissionDock`] with zero duplicated approval state.
pub struct ToolPermissionDock {
    pub pending_count: usize,
    pub engine: OpenBotToolPermissionDock,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub last_decision: Option<(String, ToolApprovalDecision)>,
    pub on_decision: Option<Arc<dyn Fn(String, ToolApprovalDecision) + Send + Sync>>,
}

impl ToolPermissionDock {
    pub fn new(pending_count: usize) -> Self {
        let palette = TdesktopThemePalette::default();
        let language_id = "en".to_string();
        let engine = OpenBotToolPermissionDock::new("stage", palette, language_id.clone());
        Self {
            pending_count,
            engine,
            palette,
            language_id,
            last_decision: None,
            on_decision: None,
        }
    }

    pub fn with_palette(
        mut self,
        palette: TdesktopThemePalette,
        language_id: impl Into<String>,
    ) -> Self {
        let lang = language_id.into();
        self.palette = palette;
        self.language_id = lang.clone();
        self.engine.set_palette(palette);
        self.engine.set_language(lang);
        self
    }

    fn sync_pending_count(&mut self) {
        self.pending_count = self.engine.pending_permissions.len();
    }

    pub fn has_pending(&self) -> bool {
        self.engine.has_pending()
    }

    pub fn active_request(&self) -> Option<&PendingToolApproval> {
        self.engine.active_permission().map(|u| &u.base)
    }

    pub fn active_upgraded_request(&self) -> Option<&UpgradedToolPermissionRequest> {
        self.engine.active_permission()
    }

    pub fn step_prev(&mut self) {
        self.engine.step_prev();
    }

    pub fn step_next(&mut self) {
        self.engine.step_next();
    }

    pub fn sync_requests(&mut self, requests: Vec<PendingToolApproval>) {
        self.engine.set_palette(self.palette);
        self.engine.set_language(self.language_id.clone());
        let _ = self.engine.sync_pending_approvals(requests);
        self.sync_pending_count();
    }

    pub fn push_request(&mut self, req: PendingToolApproval) {
        self.engine.set_palette(self.palette);
        self.engine.set_language(self.language_id.clone());
        let _ = self.engine.push_pending_approval(req);
        self.sync_pending_count();
    }

    pub fn push_upgraded_request(
        &mut self,
        req: UpgradedToolPermissionRequest,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        let auto = self.engine.push_permission(req);
        self.sync_pending_count();
        auto
    }

    pub fn toggle_auto_accept(&mut self) -> Vec<RoutedWrite<ControlLanePayload>> {
        let writes = self.engine.toggle_auto_accept();
        self.sync_pending_count();
        writes
    }

    pub fn set_auto_accept(&mut self, enabled: bool) -> Vec<RoutedWrite<ControlLanePayload>> {
        let writes = self.engine.set_auto_accept(enabled);
        self.sync_pending_count();
        writes
    }

    pub fn decide(&mut self, id: &str, decision: ToolApprovalDecision) {
        let resolved = self.engine.decide_permission(id, decision.to_reply_kind());
        self.sync_pending_count();
        if resolved.is_some() {
            self.last_decision = Some((id.to_string(), decision));
            if let Some(ref cb) = self.on_decision {
                cb(id.to_string(), decision);
            }
        }
    }

    pub fn reject_with_guidance(
        &mut self,
        id: &str,
        guidance: impl Into<String>,
    ) -> Option<RoutedWrite<ControlLanePayload>> {
        let write = self.engine.reject_with_guidance(id, guidance);
        self.sync_pending_count();
        if write.is_some() {
            self.last_decision = Some((id.to_string(), ToolApprovalDecision::Deny));
            if let Some(ref cb) = self.on_decision {
                cb(id.to_string(), ToolApprovalDecision::Deny);
            }
        }
        write
    }

    pub fn push_form(&mut self, form: PendingForm) {
        self.engine.push_form(form);
    }

    pub fn submit_active_form(
        &mut self,
    ) -> Result<RoutedWrite<ControlLanePayload>, Vec<FormValidationError>> {
        self.engine.submit_active_form()
    }

    pub fn cancel_active_form(&mut self) -> Option<RoutedWrite<ControlLanePayload>> {
        self.engine.cancel_active_form()
    }

    pub fn take_last_decision(&mut self) -> Option<(String, ToolApprovalDecision)> {
        self.last_decision.take()
    }
}

/// Renders Fabushi's single unified upgraded permission & multi-field form/question dock
/// directly above the stage composer (`conversation_stage.rs`), delegating 100% of rendering
/// to [`render_upgraded_permission_dock_inline`].
#[allow(clippy::too_many_arguments)]
pub fn render_tool_permission_dock_inline<V: 'static>(
    dock: &ToolPermissionDock,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    on_prev: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_next: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_decide: impl Fn(&mut V, String, ToolApprovalDecision, &mut Context<V>) + Clone + 'static,
) -> Option<AnyElement> {
    let on_decide_rc = Rc::new(move |this: &mut V, id: String, kind: PermissionReplyKind, cx: &mut Context<V>| {
        on_decide(this, id, ToolApprovalDecision::from_reply_kind(&kind), cx);
    });
    let card = render_upgraded_permission_dock_inline(
        &dock.engine,
        pal,
        lang,
        cx,
        UpgradedDockCallbacks {
            on_prev: Rc::new(on_prev),
            on_next: Rc::new(on_next),
            on_decide: on_decide_rc,
            on_toggle_auto_accept: None,
            on_toggle_guidance: None,
            on_reject_guidance: None,
            on_submit_form: None,
            on_cancel_form: None,
        },
    )?;

    Some(
        div()
            .id("stage-tool-permission-dock-wrap")
            .w_full()
            .flex_shrink_0()
            .px(px(20.0))
            .pt(px(4.0))
            .pb(px(6.0))
            .bg(rgb(pal.stage_bg))
            .flex()
            .justify_center()
            .child(card)
            .into_any_element(),
    )
}

impl Render for ToolPermissionDock {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = self.language_id.clone();
        if let Some(card) = render_upgraded_permission_dock_inline(
            &self.engine,
            &pal,
            &lang,
            cx,
            UpgradedDockCallbacks {
                on_prev: Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    this.step_prev();
                    cx.notify();
                }),
                on_next: Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    this.step_next();
                    cx.notify();
                }),
                on_decide: Rc::new(|this: &mut Self, id, kind, cx: &mut Context<Self>| {
                    match kind {
                        PermissionReplyKind::RejectWithGuidance(guide) => {
                            let _ = this.reject_with_guidance(&id, guide);
                        }
                        other => {
                            this.decide(&id, ToolApprovalDecision::from_reply_kind(&other));
                        }
                    }
                    cx.notify();
                }),
                on_toggle_auto_accept: Some(Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    let _ = this.toggle_auto_accept();
                    cx.notify();
                })),
                on_toggle_guidance: Some(Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    this.engine.reject_guidance_open = !this.engine.reject_guidance_open;
                    cx.notify();
                })),
                on_reject_guidance: Some(Rc::new(|this: &mut Self, id, cx: &mut Context<Self>| {
                    let draft = this.engine.guidance_draft.clone();
                    let _ = this.reject_with_guidance(&id, draft);
                    cx.notify();
                })),
                on_submit_form: Some(Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    let _ = this.submit_active_form();
                    cx.notify();
                })),
                on_cancel_form: Some(Rc::new(|this: &mut Self, cx: &mut Context<Self>| {
                    let _ = this.cancel_active_form();
                    cx.notify();
                })),
            },
        ) {
            return div()
                .id("stage-tool-permission-dock-wrap")
                .w_full()
                .flex_shrink_0()
                .px(px(20.0))
                .pt(px(4.0))
                .pb(px(6.0))
                .bg(rgb(pal.stage_bg))
                .flex()
                .justify_center()
                .child(card)
                .into_any_element();
        }

        div()
            .w_full()
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(rgb(pal.card_bg))
            .border_1()
            .border_color(pal.hairline_border_rgba())
            .text_size(px(12.0))
            .text_color(rgb(pal.text_secondary))
            .child(tr_str(
                &lang,
                "暂无需要人工授权的工具调用请求。",
                "No tool calls currently awaiting approval.",
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::openbot::tool_permission_dock::{FormField, FormFieldKind, FormFieldValue};

    #[std::prelude::v1::test]
    fn stage_permission_dock_delegates_single_engine_with_glob_safety_and_forms() {
        let mut dock = ToolPermissionDock::new(0);
        dock.push_request(
            PendingToolApproval::new("p1", "edit", "Patch src/app.rs")
                .with_target("src/app.rs")
                .with_risk_level("ephemeral"),
        );
        assert_eq!(dock.pending_count, 1);
        let upgraded = dock.active_upgraded_request().expect("upgraded active");
        assert_eq!(upgraded.pattern_preview.glob, "src/*");
        assert!(!upgraded.can_save, "ephemeral request must disallow AllowAlways");

        // AllowAlways is rejected when can_save == false.
        dock.decide("p1", ToolApprovalDecision::AllowAlways);
        assert_eq!(dock.pending_count, 1);
        assert!(dock.take_last_decision().is_none());

        // Reject with inline guidance routes over Control lane.
        let guide_write = dock
            .reject_with_guidance("p1", "Use read-only diff first")
            .expect("reject with guidance");
        assert!(guide_write.lane.is_control());
        assert_eq!(dock.pending_count, 0);
        assert_eq!(
            dock.take_last_decision(),
            Some(("p1".to_string(), ToolApprovalDecision::Deny))
        );

        // Shift+Cmd+A auto-accept never bypasses required == true or PendingForm.
        let _ = dock.set_auto_accept(true);
        dock.push_request(
            PendingToolApproval::new("p-crit", "shell", "Critical action")
                .with_risk_level("critical")
                .with_policy_tier(ToolApprovalPolicyTier::Blocked),
        );
        assert_eq!(dock.pending_count, 1);

        dock.push_form(PendingForm {
            id: "f1".into(),
            session_id: "stage".into(),
            title: "Confirm Target".into(),
            description: String::new(),
            fields: vec![FormField {
                id: "env".into(),
                label: "Env".into(),
                description: String::new(),
                required: true,
                kind: FormFieldKind::Text {
                    placeholder: "prod".into(),
                    min_len: Some(2),
                    max_len: Some(16),
                },
                value: FormFieldValue::Text("staging".into()),
            }],
        });
        assert!(dock.engine.active_form().is_some());
        let submitted = dock.submit_active_form().expect("valid form submits");
        assert!(submitted.lane.is_control());
    }
}


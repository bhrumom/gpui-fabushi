#![forbid(unsafe_code)]

//! Interactive desktop UI state for Personal Web Shortcuts, Domain Ownership Verification,
//! My Submissions, and the role-gated Admin Review Queue.

use fabushi_proto::miniapp_submission_contracts::{AdminReviewQueueItemDto, DomainChallengeDto, VerifiedDomainDto};

use crate::views::content_hub::ReviewerAccessState;
use crate::views::content_hub::apple_primitives::EditableFieldState;

/// Interactive desktop UI state for Personal Web Shortcuts, Domain Ownership Verification,
/// "我的发布" (My Submissions), and the role-gated Admin Review Queue.
#[derive(Debug, Clone)]
pub struct MiniAppGovernanceState {
    // 1. Personal Web Shortcut quick-add bar
    pub shortcut_bar_open: bool,
    pub shortcut_url: EditableFieldState,
    pub shortcut_title: EditableFieldState,
    pub shortcut_saving: bool,
    pub shortcut_error: Option<String>,
    pub shortcut_notice: Option<String>,

    // 2. My Submissions + Domain Ownership Verification inline panel
    pub my_submissions_open: bool,
    pub domain_host_input: EditableFieldState,
    pub active_challenge: Option<DomainChallengeDto>,
    pub selected_verify_method: String,
    pub is_creating_challenge: bool,
    pub is_verifying_domain: bool,
    pub domain_verify_error: Option<String>,
    pub domain_verify_notice: Option<String>,
    pub verified_domains: Vec<VerifiedDomainDto>,
    pub is_loading_domains: bool,

    // 3. Role-gated Admin Review Queue panel
    pub admin_queue_open: bool,
    pub admin_access: ReviewerAccessState,
    pub admin_status_filter: String,
    pub admin_queue_items: Vec<AdminReviewQueueItemDto>,
    pub is_loading_admin_queue: bool,
    pub admin_queue_error: Option<String>,
    pub admin_busy_app_id: Option<String>,
    pub admin_selected_reason_code: String,
    pub admin_review_notes: EditableFieldState,
}

impl Default for MiniAppGovernanceState {
    fn default() -> Self {
        Self {
            shortcut_bar_open: false,
            shortcut_url: EditableFieldState::default(),
            shortcut_title: EditableFieldState::default(),
            shortcut_saving: false,
            shortcut_error: None,
            shortcut_notice: None,
            my_submissions_open: false,
            domain_host_input: EditableFieldState::default(),
            active_challenge: None,
            selected_verify_method: "well_known_file".to_string(),
            is_creating_challenge: false,
            is_verifying_domain: false,
            domain_verify_error: None,
            domain_verify_notice: None,
            verified_domains: Vec::new(),
            is_loading_domains: false,
            admin_queue_open: false,
            admin_access: ReviewerAccessState::Unknown,
            admin_status_filter: "published".to_string(),
            admin_queue_items: Vec::new(),
            is_loading_admin_queue: false,
            admin_queue_error: None,
            admin_busy_app_id: None,
            admin_selected_reason_code: "domain_unverified".to_string(),
            admin_review_notes: EditableFieldState::default(),
        }
    }
}

impl MiniAppGovernanceState {
    pub fn has_any_preedit(&self) -> bool {
        self.shortcut_url.ime_preedit.is_some()
            || self.shortcut_title.ime_preedit.is_some()
            || self.domain_host_input.ime_preedit.is_some()
            || self.admin_review_notes.ime_preedit.is_some()
    }

    pub fn clear_all_preedits(&mut self) {
        self.shortcut_url.set_ime_preedit(None);
        self.shortcut_title.set_ime_preedit(None);
        self.domain_host_input.set_ime_preedit(None);
        self.admin_review_notes.set_ime_preedit(None);
    }

    pub fn reset_for_logout_or_account_switch(&mut self) {
        *self = Self::default();
    }
}

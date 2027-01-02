//! Submodule: crates/fabushi_desktop/src/views/auth
pub mod auth_wizard_actions;
pub mod auth_wizard_advanced_actions;
pub mod auth_wizard_state;
pub mod auth_wizard_tabs_render;
pub mod auth_wizard_view;
pub mod local_passkey_store;
pub use auth_wizard_state::{
    extract_qr_pair_token, AuthWizardEvent, AuthWizardTab, LoginInputField, LoginWizardStep,
    PendingAuthVaultBootstrap,
};
pub use auth_wizard_view::AuthWizardView;
pub mod cable;
pub use cable::Cable;
pub mod intro_chrome;
pub use intro_chrome::IntroAction;

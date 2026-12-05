//! Active OpenBot Platform Subsystems retained during Wave 2 (connectors, marketplace, routines, workflows).

use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openbot_storage::OpenBotDatabase;

use crate::error::RuntimeResult;

pub mod connector_driver;
pub mod marketplace;
pub mod routines;
pub mod workflows;

pub use connector_driver::{
    DEFAULT_GITHUB_APP_SLUG, DEFAULT_GITHUB_DEVICE_CLIENT_ID, DEFAULT_SELF_HOSTED_BOT_API_BASE,
    DISCORD_BOT_PERMISSIONS, GITHUB_ACCESS_TOKEN_URL, GITHUB_DEVICE_CODE_URL,
    GITHUB_OAUTH_AUTHORIZE_URL, GitHubDeviceCode, GitHubDeviceTokenSet, GitHubRepoSummary,
    NativeConnectorVerified, SLACK_BOT_SCOPES, VaultCliProbeStatus,
    build_discord_oauth_authorize_url, build_github_oauth_authorize_url,
    build_github_oauth_authorize_url_at, build_self_hosted_bot_link_url,
    build_slack_app_manifest_url, build_slack_oauth_authorize_url, build_telegram_link_url,
    exchange_github_oauth_code, exchange_github_oauth_code_at, execute_native_connector_tool,
    fetch_github_repositories, fetch_github_repositories_from_base, github_app_install_url,
    github_app_revoke_url, native_connector_real_endpoint, native_connector_tools,
    poll_github_device_token, poll_github_device_token_at, probe_vault_cli_status,
    refresh_github_user_token, refresh_github_user_token_at, request_github_device_code,
    request_github_device_code_at, resolve_github_app_config, resolve_github_client_secret,
    run_proton_pass_browser_login, verify_native_connector,
};
pub use marketplace::{
    ConnectedAppRecord, MarketplaceItem, MarketplaceSearchOutcome, MarketplaceSearchRequest,
    MarketplaceService, MarketplaceTab,
};
pub use routines::{
    RoutineEngine, RoutineExecutionInput, RoutineExecutionOutcome, RoutineExecutor,
    RoutineRunOutcome, RoutineRunRequest, RoutineSaveOutcome, RoutineSaveRequest, RoutineTimer,
    WebhookPostOutcome, WebhookPostRequest,
};
pub use workflows::{
    WorkflowAgentStepInput, WorkflowEngine, WorkflowImageStepInput, WorkflowLlmStepInput,
    WorkflowNodeExecutor, WorkflowRunOutcome, WorkflowRunRequest, WorkflowSaveOutcome,
    WorkflowSaveRequest, WorkflowStepExecutionOutcome, WorkflowStepReport,
};

/// Constant-time byte-slice equality check without early-exit on content mismatch.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    let mut diff = if len_diff == 0 { 0u8 } else { 1u8 };
    for idx in 0..max_len {
        let lhs = if idx < a.len() { a[idx] } else { 0 };
        let rhs = if idx < b.len() { b[idx] } else { 0 };
        diff |= lhs ^ rhs;
    }
    std::hint::black_box(diff) == 0 && std::hint::black_box(len_diff) == 0
}

/// Generates a 256-bit cryptographically random token encoded as unpadded `base64url`.
pub fn generate_base64url_token_32() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable via getrandom");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Aggregate container owning active legacy platform services (`routines`, `workflows`, `marketplace`).
#[derive(Clone)]
pub struct PlatformServices {
    pub routines: Arc<RoutineEngine>,
    pub workflows: Arc<WorkflowEngine>,
    pub marketplace: Arc<MarketplaceService>,
}

impl PlatformServices {
    /// Initializes active platform services backed by `database` and `data_dir`.
    pub fn open(
        database: OpenBotDatabase,
        data_dir: impl AsRef<Path>,
    ) -> RuntimeResult<Arc<Self>> {
        let dir = data_dir.as_ref();
        let routines = RoutineEngine::new(database.clone());
        let workflows = WorkflowEngine::new(database);
        let marketplace = MarketplaceService::open(dir)?;

        Ok(Arc::new(Self {
            routines,
            workflows,
            marketplace,
        }))
    }
}

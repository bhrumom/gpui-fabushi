use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::computer_contracts::{ActionTarget, InputDeliveryMode, StatePredicateDto};
use serde::{Deserialize, Serialize};

pub use mahayana_host_protocol::{
    ComputerAction, ComputerActionKind, ComputerMouseButton, ComputerPoint, ComputerActionResult,
};
pub use mahayana_node_agent_coordinator::gateway::box_vnc_proxy::{
    VncProxyDescriptor, FORK_NOVNC_PORT, PRIMARY_NOVNC_PORT, proxify_box_vnc_url,
};

use super::cloud_bridge::{
    AgentComputerExecInput, AgentComputerExecOutput, AgentComputerNodeSummary,
    ComputerCloudProvider,
};
use super::lease::ComputerControlLease;

/// Honest error returned when CUA actions are invoked without a bound remote computer backend.
pub const CUA_BACKEND_UNAVAILABLE_ERR: &str =
    "Computer control backend unavailable: ensure local desktop computer control is enabled or bind an online computer via computer_bind";

/// Structured Computer-Use 2.0 targeted action payload routed via
/// [`CuaExecutor::execute_targeted_action_via_provider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetedCuaRequest {
    pub session_id: String,
    pub target: ActionTarget,
    #[serde(default)]
    pub delivery: InputDeliveryMode,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_frame_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action_type", rename_all = "snake_case")]
pub enum CuaAction {
    Click { x: i32, y: i32, button: String },
    MoveCursor { x: i32, y: i32 },
    KeyPress { key: String },
    TypeString { text: String },
    TakeScreenshot,
    Wait { wait_ms: u32 },
}

pub struct CuaExecutor;

impl CuaExecutor {
    /// Selects the default controllable computer node when an explicit `node_id` is omitted.
    ///
    /// Priority order:
    /// 1. Online node explicitly bound to this bot.
    /// 2. Online current desktop device running Fabushi locally (`is_current_device`).
    /// 3. Unique online `local_device` (so server/mobile turns auto-target the user's sole online desktop even when a free `cloud_sandbox` is also online).
    /// 4. Unique online node overall.
    /// 5. Unique explicitly bound node (even if offline, so callers receive an accurate offline diagnostic).
    pub fn select_default_node<'a>(
        nodes: &'a [AgentComputerNodeSummary],
    ) -> Option<&'a AgentComputerNodeSummary> {
        if let Some(bound_online) = nodes.iter().find(|n| n.online && n.bound_to_this_bot) {
            return Some(bound_online);
        }
        if let Some(current_online) = nodes.iter().find(|n| n.online && n.is_current_device) {
            return Some(current_online);
        }
        let online_local: Vec<_> = nodes
            .iter()
            .filter(|n| n.online && n.kind.eq_ignore_ascii_case("local_device"))
            .collect();
        if online_local.len() == 1 {
            return Some(online_local[0]);
        }
        let online: Vec<_> = nodes.iter().filter(|n| n.online).collect();
        if online.len() == 1 {
            return Some(online[0]);
        }
        let bound: Vec<_> = nodes.iter().filter(|n| n.bound_to_this_bot).collect();
        if bound.len() == 1 {
            return Some(bound[0]);
        }
        None
    }

    fn normalize_non_placeholder_node(raw: Option<String>) -> Option<String> {
        raw.map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && n != "local" && n != "local_desktop")
    }

    async fn resolve_bound_node_or_unavailable(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        lease: Option<&ComputerControlLease>,
    ) -> Result<String> {
        if let Some(explicit) = Self::normalize_non_placeholder_node(node_id) {
            return Ok(explicit);
        }
        if let Some(lease_node) =
            lease.and_then(|l| Self::normalize_non_placeholder_node(Some(l.target_device_id.clone())))
        {
            return Ok(lease_node);
        }
        let nodes = provider.list_computers(user_id, bot_id).await?;
        Self::select_default_node(&nodes)
            .map(|n| n.node_id.clone())
            .ok_or_else(|| TelegramError::Internal(CUA_BACKEND_UNAVAILABLE_ERR.into()))
    }

    /// Validates that a control lease is active and matches the broker's current generation fence.
    pub fn validate_fenced_lease(
        lease: &ComputerControlLease,
        current_broker_gen: u64,
    ) -> Result<()> {
        if lease.generation != current_broker_gen || !lease.is_valid() {
            return Err(TelegramError::AuthFailed(
                "Stale lease generation or preempted by human takeover".into(),
            ));
        }
        Ok(())
    }

    /// Executes a CUA action when no remote computer backend is attached.
    ///
    /// Enforces lease validity first, then honestly returns an unavailable-backend error
    /// instead of fabricating a fake `"Executed ..."` response.
    pub fn execute_action(_action: &CuaAction, lease_valid: bool) -> Result<String> {
        if !lease_valid {
            return Err(TelegramError::AuthFailed(
                "Cannot execute CUA action without active control lease".into(),
            ));
        }
        Err(TelegramError::Internal(
            CUA_BACKEND_UNAVAILABLE_ERR.into(),
        ))
    }

    /// Generation-fenced execution path when no remote computer backend is attached.
    pub fn execute_action_fenced(
        action: &CuaAction,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
    ) -> Result<String> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;
        Self::execute_action(action, true)
    }

    /// Routes a generation-fenced [`CuaAction`] to a real [`ComputerCloudProvider`] backend.
    pub async fn execute_action_via_provider(
        action: &CuaAction,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;

        let effective_node = node_id
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty() && n != "local" && n != "local_desktop")
            .or_else(|| {
                let d = lease.target_device_id.trim();
                (!d.is_empty() && d != "local" && d != "local_desktop").then(|| d.to_string())
            });

        if let CuaAction::Wait { wait_ms } = action {
            let clamped = (*wait_ms).min(30_000);
            tokio::time::sleep(std::time::Duration::from_millis(clamped as u64)).await;
            return Ok(AgentComputerExecOutput {
                node_id: effective_node.unwrap_or_else(|| lease.target_device_id.clone()),
                ok: true,
                exit_code: 0,
                stdout: format!("Waited {clamped}ms"),
                stderr: String::new(),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: "cua_wait".to_string(),
            });
        }

        let req = match action {
            CuaAction::Click { x, y, .. } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "click".to_string(),
                x: Some(*x),
                y: Some(*y),
                ..Default::default()
            },
            CuaAction::MoveCursor { x, y } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "move".to_string(),
                x: Some(*x),
                y: Some(*y),
                ..Default::default()
            },
            CuaAction::KeyPress { key } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "key".to_string(),
                key: Some(key.clone()),
                ..Default::default()
            },
            CuaAction::TypeString { text } => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "type".to_string(),
                text: Some(text.clone()),
                ..Default::default()
            },
            CuaAction::TakeScreenshot => AgentComputerExecInput {
                node_id: effective_node,
                caller_bot_id: bot_id,
                op: "capture_screen".to_string(),
                ..Default::default()
            },
            CuaAction::Wait { .. } => unreachable!(),
        };

        provider.execute_on_computer(user_id, req).await
    }

    /// Queries self-describing host capabilities (`HostCapabilitiesDto`) on a bound computer.
    pub async fn get_capabilities_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "get_capabilities".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists running GUI applications (`Vec<AppInfoDto>`) on a bound computer.
    pub async fn list_apps_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_apps".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists top-level windows (`Vec<WindowInfoDto>`) on a bound computer, optionally filtered by `pid`.
    pub async fn list_windows_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        pid: Option<u32>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_windows".to_string(),
            pid,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Captures a session-scoped window snapshot (`WindowStateSnapshotDto`) with anti-stale element tokens.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_window_state_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: Option<u64>,
        max_depth: Option<u32>,
        include_screenshot: Option<bool>,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation(
                "pid must be a positive process ID".into(),
            ));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "get_window_state".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id,
            max_depth: max_depth.map(|d| d.clamp(1, 24)),
            include_screenshot,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Executes a generation-fenced CUA 2.0 targeted action (Window/Desktop, Background/Foreground/Auto,
    /// anti-stale `element_token`, and optional `expected_frame_id` drift check).
    pub async fn execute_targeted_action_via_provider(
        request: &TargetedCuaRequest,
        lease: &ComputerControlLease,
        current_broker_gen: u64,
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        Self::validate_fenced_lease(lease, current_broker_gen)?;
        let action_trimmed = request.action.trim();
        if action_trimmed.is_empty() {
            return Err(TelegramError::Validation(
                "Targeted CUA action must not be empty".into(),
            ));
        }

        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, Some(lease))
                .await?;

        let (target_kind, pid, window_id, display_id) = match &request.target {
            ActionTarget::Window { pid, window_id } => {
                if *pid == 0 {
                    return Err(TelegramError::Validation(
                        "Window target requires a positive pid".into(),
                    ));
                }
                ("window".to_string(), Some(*pid), Some(*window_id), None)
            }
            ActionTarget::Desktop { display_id } => (
                "desktop".to_string(),
                None,
                None,
                Some(if display_id.trim().is_empty() {
                    "primary".to_string()
                } else {
                    display_id.trim().to_string()
                }),
            ),
        };

        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "targeted_action".to_string(),
            session_id: Some(request.session_id.clone()),
            target_kind: Some(target_kind),
            pid,
            window_id,
            display_id,
            delivery_mode: Some(request.delivery.as_str().to_string()),
            action: Some(action_trimmed.to_string()),
            element_token: request.element_token.clone(),
            x: request.x,
            y: request.y,
            text: request.text.clone(),
            key: request.key.clone(),
            modifiers: request.modifiers.clone(),
            expected_frame_id: request.expected_frame_id,
            ..Default::default()
        };

        provider.execute_on_computer(user_id, req).await
    }

    /// Evaluates 1..=8 ANDed semantic postcondition predicates with stable polling on a bound computer.
    #[allow(clippy::too_many_arguments)]
    pub async fn verify_state_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
        session_id: String,
        pid: u32,
        window_id: u64,
        predicates: &[StatePredicateDto],
        timeout_ms: Option<u64>,
        stable_samples: Option<u8>,
        include_screenshot: Option<bool>,
    ) -> Result<AgentComputerExecOutput> {
        if pid == 0 {
            return Err(TelegramError::Validation(
                "pid must be a positive process ID".into(),
            ));
        }
        if predicates.is_empty() || predicates.len() > 8 {
            return Err(TelegramError::Validation(format!(
                "verify_state requires between 1 and 8 predicates, got {}",
                predicates.len()
            )));
        }
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let predicates_json = serde_json::to_string(predicates).map_err(|e| {
            TelegramError::Validation(format!("Failed to serialize verify_state predicates: {e}"))
        })?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "verify_state".to_string(),
            session_id: Some(session_id),
            pid: Some(pid),
            window_id: Some(window_id),
            predicates_json: Some(predicates_json),
            timeout_ms: timeout_ms.map(|ms| ms.min(30_000)),
            stable_samples: stable_samples.map(|s| s.clamp(1, 5)),
            include_screenshot,
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Lists active multiplayer human & AI agent cursors (`Vec<AgentCursorPresenceDto>`) on a bound computer.
    pub async fn list_presence_via_provider(
        provider: &dyn ComputerCloudProvider,
        user_id: u64,
        bot_id: Option<u64>,
        node_id: Option<String>,
    ) -> Result<AgentComputerExecOutput> {
        let resolved_node =
            Self::resolve_bound_node_or_unavailable(provider, user_id, bot_id, node_id, None)
                .await?;
        let req = AgentComputerExecInput {
            node_id: Some(resolved_node),
            caller_bot_id: bot_id,
            op: "list_presence".to_string(),
            ..Default::default()
        };
        provider.execute_on_computer(user_id, req).await
    }

    /// Converts CuaAction to inherited host protocol ComputerAction
    pub fn action_to_protocol(action: &CuaAction) -> ComputerAction {
        match action {
            CuaAction::Click { x, y, button } => {
                let mouse_button = match button.to_lowercase().as_str() {
                    "right" => Some(ComputerMouseButton::Right),
                    "middle" => Some(ComputerMouseButton::Middle),
                    _ => Some(ComputerMouseButton::Left),
                };
                ComputerAction {
                    action: ComputerActionKind::Click,
                    x: Some(*x as i32),
                    y: Some(*y as i32),
                    x2: None,
                    y2: None,
                    path: None,
                    button: mouse_button,
                    click_count: Some(1),
                    text: None,
                    key: None,
                    wait_ms: None,
                    direction: None,
                    amount: None,
                    description: None,
                }
            }
            CuaAction::MoveCursor { x, y } => ComputerAction {
                action: ComputerActionKind::Move,
                x: Some(*x as i32),
                y: Some(*y as i32),
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::KeyPress { key } => ComputerAction {
                action: ComputerActionKind::Key,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: Some(key.clone()),
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::TypeString { text } => ComputerAction {
                action: ComputerActionKind::Type,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: Some(text.clone()),
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::TakeScreenshot => ComputerAction {
                action: ComputerActionKind::Screenshot,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: None,
                direction: None,
                amount: None,
                description: None,
            },
            CuaAction::Wait { wait_ms } => ComputerAction {
                action: ComputerActionKind::Wait,
                x: None,
                y: None,
                x2: None,
                y2: None,
                path: None,
                button: None,
                click_count: None,
                text: None,
                key: None,
                wait_ms: Some(*wait_ms as u64),
                direction: None,
                amount: None,
                description: None,
            },
        }
    }

    /// RFB standard PointerEvent (message type 5, 6 bytes):
    /// [0] = 5
    /// [1] = button-mask (bit 0: left, bit 1: middle, bit 2: right)
    /// [2..4] = x-position (u16 BE)
    /// [4..6] = y-position (u16 BE)
    pub fn to_rfb_pointer_event(x: i32, y: i32, button_mask: u8) -> [u8; 6] {
        let x_u16 = (x.max(0) as u16).to_be_bytes();
        let y_u16 = (y.max(0) as u16).to_be_bytes();
        [5, button_mask, x_u16[0], x_u16[1], y_u16[0], y_u16[1]]
    }

    /// RFB standard KeyEvent (message type 4, 8 bytes):
    /// [0] = 4
    /// [1] = down-flag (1 = down, 0 = up)
    /// [2..4] = padding (0)
    /// [4..8] = key (keysym u32 BE)
    pub fn to_rfb_key_event(down_flag: bool, key_code: u32) -> [u8; 8] {
        let key_bytes = key_code.to_be_bytes();
        [
            4,
            if down_flag { 1 } else { 0 },
            0,
            0,
            key_bytes[0],
            key_bytes[1],
            key_bytes[2],
            key_bytes[3],
        ]
    }

    /// Builds fork URL from VNC proxy descriptor
    pub fn build_vnc_fork_url(descriptor: &VncProxyDescriptor, token: Option<&str>) -> String {
        let base = descriptor.fork_base_url.trim_end_matches('/');
        let token_part = token
            .filter(|t| !t.is_empty())
            .map(|t| format!("token={}&", t))
            .unwrap_or_default();
        format!(
            "{}/vnc.html?{}network_token={}",
            base, token_part, descriptor.network_token
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::cloud_bridge::{
        AgentCloudServerConfigInput, AgentComputerNodeSummary, BoxFuture,
    };
    use crate::computer::lease::ComputerLeaseBroker;
    use gpui_telegram_proto::computer_contracts::StatePredicateKind;
    use std::sync::Mutex;

    struct StubProvider {
        nodes: Vec<AgentComputerNodeSummary>,
        calls: Mutex<Vec<AgentComputerExecInput>>,
    }

    impl StubProvider {
        fn new(nodes: Vec<AgentComputerNodeSummary>) -> Self {
            Self {
                nodes,
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl ComputerCloudProvider for StubProvider {
        fn list_computers<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
        ) -> BoxFuture<'a, Result<Vec<AgentComputerNodeSummary>>> {
            let nodes = self.nodes.clone();
            Box::pin(async move { Ok(nodes) })
        }

        fn bind_bot_computer<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: u64,
            _node_id: Option<String>,
        ) -> BoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(TelegramError::Internal("unused".into())) })
        }

        fn configure_cloud_server<'a>(
            &'a self,
            _user_id: u64,
            _bot_id: Option<u64>,
            _cfg: AgentCloudServerConfigInput,
        ) -> BoxFuture<'a, Result<AgentComputerNodeSummary>> {
            Box::pin(async move { Err(TelegramError::Internal("unused".into())) })
        }

        fn execute_on_computer<'a>(
            &'a self,
            _user_id: u64,
            req: AgentComputerExecInput,
        ) -> BoxFuture<'a, Result<AgentComputerExecOutput>> {
            self.calls.lock().unwrap().push(req.clone());
            Box::pin(async move {
                Ok(AgentComputerExecOutput {
                    node_id: req.node_id.unwrap_or_default(),
                    ok: true,
                    exit_code: 0,
                    stdout: "{}".to_string(),
                    stderr: String::new(),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: "stub".to_string(),
                })
            })
        }
    }

    fn online_node() -> AgentComputerNodeSummary {
        AgentComputerNodeSummary {
            node_id: "local:mac-1".to_string(),
            kind: "local_device".to_string(),
            display_name: "Mac".to_string(),
            ip_address: "127.0.0.1".to_string(),
            host: None,
            os_name: "macOS".to_string(),
            online: true,
            is_current_device: true,
            bound_to_this_bot: true,
            run_policy: "always_allow_authorized".to_string(),
            tier_badge: "本地".to_string(),
        }
    }

    #[tokio::test]
    async fn cua_v2_methods_return_unavailable_when_unbound() {
        let empty = StubProvider::new(Vec::new());
        let err = CuaExecutor::get_capabilities_via_provider(&empty, 1, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(CUA_BACKEND_UNAVAILABLE_ERR));

        let err2 = CuaExecutor::list_windows_via_provider(&empty, 1, None, None, None)
            .await
            .unwrap_err();
        assert!(err2.to_string().contains(CUA_BACKEND_UNAVAILABLE_ERR));
    }

    #[tokio::test]
    async fn targeted_action_enforces_fenced_lease_and_dispatches_fields() {
        let provider = StubProvider::new(vec![online_node()]);
        let mut broker = ComputerLeaseBroker::new();
        let lease = broker.acquire_lease("sess-1", "local:mac-1").expect("lease");
        let broker_gen = broker.current_generation();

        let req = TargetedCuaRequest {
            session_id: "sess-1".to_string(),
            target: ActionTarget::Window {
                pid: 4242,
                window_id: 99,
            },
            delivery: InputDeliveryMode::Background,
            action: "press".to_string(),
            element_token: Some("s00000001:3".to_string()),
            x: None,
            y: None,
            text: None,
            key: None,
            modifiers: Vec::new(),
            expected_frame_id: Some(7),
        };

        let ok = CuaExecutor::execute_targeted_action_via_provider(
            &req,
            &lease,
            broker_gen,
            &provider,
            10,
            Some(99),
            None,
        )
        .await
        .expect("targeted action ok");
        assert!(ok.ok);
        let recorded = provider.calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].op, "targeted_action");
        assert_eq!(recorded[0].delivery_mode.as_deref(), Some("background"));
        assert_eq!(recorded[0].element_token.as_deref(), Some("s00000001:3"));
        assert_eq!(recorded[0].expected_frame_id, Some(7));
        drop(recorded);

        // Preemption invalidates the lease immediately before touching provider.
        let new_gen = broker.emergency_takeover();
        let blocked = CuaExecutor::execute_targeted_action_via_provider(
            &req,
            &lease,
            new_gen,
            &provider,
            10,
            Some(99),
            None,
        )
        .await
        .unwrap_err();
        assert!(blocked.to_string().contains("Stale lease generation"));
        assert_eq!(provider.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn verify_state_enforces_predicate_bounds() {
        let provider = StubProvider::new(vec![online_node()]);
        assert!(
            CuaExecutor::verify_state_via_provider(
                &provider,
                1,
                None,
                None,
                "sess-1".into(),
                100,
                1,
                &[],
                None,
                None,
                None,
            )
            .await
            .is_err()
        );

        let too_many: Vec<StatePredicateDto> = (0..9)
            .map(|_| StatePredicateDto {
                kind: StatePredicateKind::WindowExists,
                ..Default::default()
            })
            .collect();
        assert!(
            CuaExecutor::verify_state_via_provider(
                &provider,
                1,
                None,
                None,
                "sess-1".into(),
                100,
                1,
                &too_many,
                None,
                None,
                None,
            )
            .await
            .is_err()
        );

        let valid = vec![StatePredicateDto {
            kind: StatePredicateKind::ElementExists,
            element_token: Some("s00000001:0".into()),
            ..Default::default()
        }];
        let res = CuaExecutor::verify_state_via_provider(
            &provider,
            1,
            None,
            None,
            "sess-1".into(),
            100,
            1,
            &valid,
            Some(90_000),
            Some(12),
            Some(false),
        )
        .await
        .expect("verify ok");
        assert!(res.ok);
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls[0].timeout_ms, Some(30_000));
        assert_eq!(calls[0].stable_samples, Some(5));
    }

    #[test]
    fn select_default_node_prioritizes_bound_then_current_device_then_unique_local_device() {
        let mk = |id: &str, kind: &str, online: bool, current: bool, bound: bool| {
            AgentComputerNodeSummary {
                node_id: id.into(),
                kind: kind.into(),
                display_name: id.into(),
                online,
                is_current_device: current,
                bound_to_this_bot: bound,
                ..Default::default()
            }
        };

        // 1. Desktop user with local Mac + online free CloudSandbox (unbound): MUST select current Mac!
        let nodes = vec![
            mk("sandbox:free", "cloud_sandbox", true, false, false),
            mk("local:mac-1", "local_device", true, true, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-1")
        );

        // 2. Explicit online bot binding overrides current device.
        let nodes = vec![
            mk("local:mac-1", "local_device", true, true, false),
            mk("cloud:prod", "cloud_server", true, false, true),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("cloud:prod")
        );

        // 3. Server/mobile turn (is_current_device=false on all): unique online local_device beats CloudSandbox.
        let nodes = vec![
            mk("sandbox:free", "cloud_sandbox", true, false, false),
            mk("local:mac-home", "local_device", true, false, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-home")
        );

        // 4. Two online local devices with neither current nor bound: stays ambiguous (None).
        let nodes = vec![
            mk("local:mac-a", "local_device", true, false, false),
            mk("local:mac-b", "local_device", true, false, false),
        ];
        assert!(CuaExecutor::select_default_node(&nodes).is_none());

        // 5. Only free CloudSandbox online -> picks CloudSandbox.
        let nodes = vec![mk("sandbox:free", "cloud_sandbox", true, false, false)];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("sandbox:free")
        );

        // 6. All offline, single bound node -> returns bound node for accurate offline diagnostic.
        let nodes = vec![
            mk("local:mac-1", "local_device", false, false, true),
            mk("sandbox:free", "cloud_sandbox", false, false, false),
        ];
        assert_eq!(
            CuaExecutor::select_default_node(&nodes).map(|n| n.node_id.as_str()),
            Some("local:mac-1")
        );
    }
}

use crate::action_bus::{
    ActionCategory, ActionContext, ActionError, ActionRiskLevel, TypedPlatformAction,
};
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, OnceLock, RwLock};

/// Asynchronous dispatch hook that binds `remote_actions` to a real Fabushi
/// remote-control client, daemon, or server runtime.
///
/// When no dispatcher is registered, every remote action validates its inputs
/// and approval policy and then fails closed with an explicit `"unavailable: ..."`
/// error rather than returning fabricated success values.
pub trait RemoteActionDispatcher: Send + Sync + 'static {
    fn dispatch<'a>(
        &'a self,
        action_name: &'static str,
        ctx: ActionContext,
        input: Value,
    ) -> BoxFuture<'a, Result<Value, ActionError>>;
}

fn dispatcher_slot() -> &'static RwLock<Option<Arc<dyn RemoteActionDispatcher>>> {
    static DISPATCHER: OnceLock<RwLock<Option<Arc<dyn RemoteActionDispatcher>>>> = OnceLock::new();
    DISPATCHER.get_or_init(|| RwLock::new(None))
}

/// Attaches (or clears when `None`) the process-wide `RemoteActionDispatcher`.
pub fn set_remote_action_dispatcher(dispatcher: Option<Arc<dyn RemoteActionDispatcher>>) {
    if let Ok(mut guard) = dispatcher_slot().write() {
        *guard = dispatcher;
    }
}

/// Returns the currently attached `RemoteActionDispatcher`, if any.
pub fn current_remote_action_dispatcher() -> Option<Arc<dyn RemoteActionDispatcher>> {
    dispatcher_slot()
        .read()
        .ok()
        .and_then(|guard| guard.clone())
}

async fn dispatch_remote_action<I, O>(
    action_name: &'static str,
    ctx: ActionContext,
    input: I,
) -> Result<O, ActionError>
where
    I: Serialize,
    O: serde::de::DeserializeOwned,
{
    let Some(dispatcher) = current_remote_action_dispatcher() else {
        return Err(ActionError::ExecutionFailed(format!(
            "unavailable: action '{action_name}' requires an attached Fabushi remote runtime dispatcher"
        )));
    };
    let payload = serde_json::to_value(input)
        .map_err(|err| ActionError::Serialization(format!("Failed to encode '{action_name}' input: {err}")))?;
    let raw_output = dispatcher.dispatch(action_name, ctx, payload).await?;
    serde_json::from_value(raw_output)
        .map_err(|err| ActionError::Serialization(format!("Failed to decode '{action_name}' output: {err}")))
}

macro_rules! remote_action {
    (
        $struct_name:ident,
        $input_name:ident,
        $output_name:ident,
        $action_name:expr,
        $category:expr,
        $description:expr,
        $risk:expr,
        { $( $in_field:ident : $in_ty:ty $( = $default_fn:expr )? ),* $(,)? },
        { $( $out_field:ident : $out_ty:ty ),* $(,)? },
        $validate:expr
    ) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $input_name {
            $(
                $( #[serde(default = $default_fn)] )?
                pub $in_field: $in_ty,
            )*
        }

        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        pub struct $output_name {
            $( pub $out_field: $out_ty, )*
        }

        #[derive(Debug, Clone, Default)]
        pub struct $struct_name;

        impl TypedPlatformAction for $struct_name {
            type Input = $input_name;
            type Output = $output_name;

            fn name(&self) -> &'static str {
                $action_name
            }

            fn category(&self) -> ActionCategory {
                $category
            }

            fn description(&self) -> &'static str {
                $description
            }

            fn risk_level(&self) -> ActionRiskLevel {
                $risk
            }

            fn execute<'a>(
                &'a self,
                ctx: ActionContext,
                input: Self::Input,
            ) -> BoxFuture<'a, Result<Self::Output, ActionError>> {
                Box::pin(async move {
                    if self.risk_level().requires_explicit_confirmation() && !ctx.approved {
                        return Err(ActionError::Forbidden(format!(
                            "Action '{}' requires explicit approval confirmation",
                            self.name()
                        )));
                    }
                    ($validate)(&input)?;
                    dispatch_remote_action($action_name, ctx, input).await
                })
            }
        }
    };
}

// --- Device ---
remote_action!(
    DeviceListAction,
    DeviceListInput,
    DeviceListOutput,
    "device_list",
    ActionCategory::Device,
    "List online and offline devices registered under the current account",
    ActionRiskLevel::ReadOnly,
    { online_only: Option<bool> },
    { count: u32 },
    |_input: &DeviceListInput| Ok(())
);

remote_action!(
    DeviceInfoAction,
    DeviceInfoInput,
    DeviceInfoOutput,
    "device_info",
    ActionCategory::Device,
    "Inspect detailed hardware, OS, resolution, and transport status of a device",
    ActionRiskLevel::ReadOnly,
    { node_id: String },
    { node_id: String, online: bool },
    |input: &DeviceInfoInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        Ok(())
    }
);

remote_action!(
    DeviceConnectAction,
    DeviceConnectInput,
    DeviceConnectOutput,
    "device_connect",
    ActionCategory::Device,
    "Initiate a remote control session to a device",
    ActionRiskLevel::Low,
    { node_id: String, mode: Option<String> },
    { node_id: String, connected: bool },
    |input: &DeviceConnectInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        Ok(())
    }
);

remote_action!(
    DevicePowerAction,
    DevicePowerInput,
    DevicePowerOutput,
    "device_power_action",
    ActionCategory::Device,
    "Execute lock, sleep, reboot, shutdown, or Wake-on-LAN on a target device",
    ActionRiskLevel::High,
    { node_id: String, action: String, mac_address: Option<String>, delay_minutes: Option<u32> },
    { node_id: String, action: String, dispatched: bool },
    |input: &DevicePowerInput| {
        if input.node_id.trim().is_empty() || input.action.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "node_id and action are required".into(),
            ));
        }
        Ok(())
    }
);

// --- Remote (Desktop, Screen, Input, Clipboard, Files, Sessions) ---
remote_action!(
    RemoteCaptureScreenAction,
    RemoteCaptureScreenInput,
    RemoteCaptureScreenOutput,
    "remote_capture_screen",
    ActionCategory::Remote,
    "Capture the current screen of a device",
    ActionRiskLevel::ReadOnly,
    { node_id: String, display_index: Option<u32> },
    { node_id: String, width: u32, height: u32 },
    |input: &RemoteCaptureScreenInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        Ok(())
    }
);

remote_action!(
    RemoteMouseAction,
    RemoteMouseInput,
    RemoteMouseOutput,
    "remote_mouse_action",
    ActionCategory::Remote,
    "Send mouse move, click, drag, or scroll input to a remote desktop",
    ActionRiskLevel::Medium,
    { node_id: String, action: String, x: Option<i32>, y: Option<i32>, button: Option<String> },
    { ok: bool },
    |input: &RemoteMouseInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        if input.action.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "mouse action cannot be empty".into(),
            ));
        }
        Ok(())
    }
);

remote_action!(
    RemoteKeyboardAction,
    RemoteKeyboardInput,
    RemoteKeyboardOutput,
    "remote_keyboard_action",
    ActionCategory::Remote,
    "Send text typing or keyboard hotkey input to a remote desktop",
    ActionRiskLevel::Medium,
    { node_id: String, action: String, text: Option<String>, key: Option<String> },
    { ok: bool },
    |input: &RemoteKeyboardInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        if input.action.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "keyboard action cannot be empty".into(),
            ));
        }
        Ok(())
    }
);

remote_action!(
    RemoteSessionsListAction,
    RemoteSessionsListInput,
    RemoteSessionsListOutput,
    "remote_sessions_list",
    ActionCategory::Remote,
    "List active remote desktop, assist, CLI, and AI MCP sessions controlling this computer",
    ActionRiskLevel::ReadOnly,
    {},
    { active_count: u32 },
    |_input: &RemoteSessionsListInput| Ok(())
);

remote_action!(
    RemoteDisconnectAllAction,
    RemoteDisconnectAllInput,
    RemoteDisconnectAllOutput,
    "remote_disconnect_all",
    ActionCategory::Remote,
    "Immediately terminate all active remote-control and AI MCP sessions on this device",
    ActionRiskLevel::Low,
    {},
    { disconnected: u32 },
    |_input: &RemoteDisconnectAllInput| Ok(())
);

// --- Terminal ---
remote_action!(
    TerminalListAction,
    TerminalListInput,
    TerminalListOutput,
    "terminal_list",
    ActionCategory::Terminal,
    "List persistent PTY multiplexer sessions",
    ActionRiskLevel::ReadOnly,
    { node_id: Option<String> },
    { count: u32 },
    |_input: &TerminalListInput| Ok(())
);

remote_action!(
    TerminalExecAction,
    TerminalExecInput,
    TerminalExecOutput,
    "terminal_exec",
    ActionCategory::Terminal,
    "Execute a command inside a persistent PTY session and return exit code and output",
    ActionRiskLevel::Medium,
    { session_name: String, command: String, timeout_ms: Option<u64> },
    { session_name: String, exit_code: i32, output: String },
    |input: &TerminalExecInput| {
        if input.session_name.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "session_name cannot be empty".into(),
            ));
        }
        if input.command.trim().is_empty() {
            return Err(ActionError::InvalidInput("command cannot be empty".into()));
        }
        Ok(())
    }
);

// --- Assist ---
remote_action!(
    AssistInfoAction,
    AssistInfoInput,
    AssistInfoOutput,
    "assist_info",
    ActionCategory::Assist,
    "Fetch permanent 9-digit Remote Assist ID, allow state, and current code policy",
    ActionRiskLevel::ReadOnly,
    {},
    { assist_id: String, allow_assist: bool },
    |_input: &AssistInfoInput| Ok(())
);

remote_action!(
    AssistStartAction,
    AssistStartInput,
    AssistStartOutput,
    "assist_start",
    ActionCategory::Assist,
    "Connect to a remote peer using its 9-digit Assist ID and verification code",
    ActionRiskLevel::High,
    { assist_id: String, access_code: String },
    { session_id: String, accepted: bool },
    |input: &AssistStartInput| {
        let digits: String = input
            .assist_id
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if digits.len() != 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ActionError::InvalidInput(
                "assist_id must be 9 digits".into(),
            ));
        }
        if input.access_code.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "access_code cannot be empty".into(),
            ));
        }
        Ok(())
    }
);

// --- CloudPc ---
remote_action!(
    CloudPcListAction,
    CloudPcListInput,
    CloudPcListOutput,
    "cloudpc_list",
    ActionCategory::CloudPc,
    "List managed cloud servers and cloud sandbox instances",
    ActionRiskLevel::ReadOnly,
    {},
    { count: u32 },
    |_input: &CloudPcListInput| Ok(())
);

remote_action!(
    CloudPcShutdownAction,
    CloudPcShutdownInput,
    CloudPcShutdownOutput,
    "cloudpc_shutdown",
    ActionCategory::CloudPc,
    "Shut down a running cloud PC instance",
    ActionRiskLevel::High,
    { node_id: String },
    { node_id: String, stopped: bool },
    |input: &CloudPcShutdownInput| {
        if input.node_id.trim().is_empty() {
            return Err(ActionError::InvalidInput("node_id cannot be empty".into()));
        }
        Ok(())
    }
);

// --- Mcp ---
remote_action!(
    McpStatusAction,
    McpStatusInput,
    McpStatusOutput,
    "mcp_status",
    ActionCategory::Mcp,
    "Inspect official Streamable HTTP MCP server endpoint and OAuth configuration",
    ActionRiskLevel::ReadOnly,
    {},
    { enabled: bool, protocol_version: String },
    |_input: &McpStatusInput| Ok(())
);

remote_action!(
    McpRevokeGrantAction,
    McpRevokeGrantInput,
    McpRevokeGrantOutput,
    "mcp_revoke_grant",
    ActionCategory::Mcp,
    "Revoke an OAuth 2.1 AI MCP client token family grant",
    ActionRiskLevel::High,
    { family_id: String },
    { family_id: String, revoked: bool },
    |input: &McpRevokeGrantInput| {
        if input.family_id.trim().is_empty() {
            return Err(ActionError::InvalidInput(
                "family_id cannot be empty".into(),
            ));
        }
        Ok(())
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn test_dispatcher_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    struct StubDispatcher;

    impl RemoteActionDispatcher for StubDispatcher {
        fn dispatch<'a>(
            &'a self,
            action_name: &'static str,
            _ctx: ActionContext,
            input: Value,
        ) -> BoxFuture<'a, Result<Value, ActionError>> {
            Box::pin(async move {
                match action_name {
                    "device_list" => Ok(serde_json::json!({ "count": 3 })),
                    "device_connect" => Ok(serde_json::json!({
                        "node_id": input["node_id"].as_str().unwrap_or_default(),
                        "connected": true,
                    })),
                    other => Err(ActionError::ExecutionFailed(format!(
                        "unavailable: dispatcher does not implement '{other}'"
                    ))),
                }
            })
        }
    }

    #[tokio::test]
    async fn remote_actions_fail_closed_when_unwired() {
        let _guard = test_dispatcher_lock();
        set_remote_action_dispatcher(None);

        let ctx = ActionContext::new().with_user(42).with_approval(true);
        let err = DeviceListAction
            .execute(ctx.clone(), DeviceListInput { online_only: Some(true) })
            .await
            .expect_err("unwired device_list must not fake success");
        match err {
            ActionError::ExecutionFailed(msg) => {
                assert!(msg.contains("unavailable:"), "unexpected message: {msg}");
            }
            other => panic!("expected ExecutionFailed(unavailable), got {other:?}"),
        }

        let err2 = RemoteMouseAction
            .execute(
                ctx.clone(),
                RemoteMouseInput {
                    node_id: "local:1:dev".into(),
                    action: "click".into(),
                    x: Some(10),
                    y: Some(20),
                    button: Some("left".into()),
                },
            )
            .await
            .expect_err("unwired remote_mouse_action must not fake success");
        assert!(matches!(err2, ActionError::ExecutionFailed(ref m) if m.contains("unavailable:")));

        // High-risk action without approval still returns Forbidden before dispatch.
        let unapproved = ActionContext::new().with_user(42);
        let err3 = AssistStartAction
            .execute(
                unapproved,
                AssistStartInput {
                    assist_id: "123456789".into(),
                    access_code: "secret1234".into(),
                },
            )
            .await
            .expect_err("unapproved high-risk action must return Forbidden");
        assert!(matches!(err3, ActionError::Forbidden(_)));

        // Invalid input still returns InvalidInput before dispatch.
        let err4 = AssistStartAction
            .execute(
                ctx,
                AssistStartInput {
                    assist_id: "12345".into(),
                    access_code: "secret1234".into(),
                },
            )
            .await
            .expect_err("short assist_id must fail validation");
        assert!(matches!(err4, ActionError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn remote_actions_dispatch_when_runtime_attached() {
        let _guard = test_dispatcher_lock();
        set_remote_action_dispatcher(Some(Arc::new(StubDispatcher)));

        let ctx = ActionContext::new().with_user(7);
        let list_out = DeviceListAction
            .execute(ctx.clone(), DeviceListInput { online_only: None })
            .await
            .expect("wired device_list should succeed");
        assert_eq!(list_out.count, 3);

        let conn_out = DeviceConnectAction
            .execute(
                ctx,
                DeviceConnectInput {
                    node_id: "local:7:mac".into(),
                    mode: Some("desktop".into()),
                },
            )
            .await
            .expect("wired device_connect should succeed");
        assert_eq!(conn_out.node_id, "local:7:mac");
        assert!(conn_out.connected);

        set_remote_action_dispatcher(None);
    }
}

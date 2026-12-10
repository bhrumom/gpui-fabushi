//! Cross-platform accessibility tree inspection, window/application discovery,
//! session-scoped token minting, and focus-guarded semantic action execution.

use crate::ax_platform::{PlatformAppRecord, PlatformAxNode, PlatformWindowRecord};
use crate::error::{EngineResult, RemoteEngineError};
use crate::focus_guard::{FocusGuard, FocusRestoreOutcome, PerPidMutationLock};
use crate::is_headless_test_env;
use crate::snapshot_store::{
    SnapshotElementInput, SnapshotElementRecord, SnapshotInsertRequest, SnapshotStore,
};
use gpui_telegram_proto::{
    AccessibilityNodeDto, AppInfoDto, WindowInfoDto, WindowStateSnapshotDto,
};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Result of executing a token-addressed semantic accessibility action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenActionOutcome {
    pub record: SnapshotElementRecord,
    pub focus_outcome: FocusRestoreOutcome,
}

#[derive(Debug, Default)]
pub struct AccessibilityEngine;

/// Splits raw accessibility action names into normalized standard actions and app-defined custom actions.
pub fn classify_ax_actions(raw_actions: &[String]) -> (Vec<String>, Vec<String>) {
    let mut standard = Vec::new();
    let mut custom = Vec::new();
    for raw in raw_actions {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mapped = match trimmed {
            "AXPress" | "press" => Some("press"),
            "AXConfirm" | "confirm" => Some("confirm"),
            "AXCancel" | "cancel" => Some("cancel"),
            "AXRaise" | "raise" => Some("raise"),
            "AXPick" | "pick" => Some("pick"),
            "AXIncrement" | "increment" => Some("increment"),
            "AXDecrement" | "decrement" => Some("decrement"),
            "focus" => Some("focus"),
            "set_value" => Some("set_value"),
            _ => None,
        };
        if let Some(std_act) = mapped {
            if !standard.iter().any(|existing| existing == std_act) {
                standard.push(std_act.to_string());
            }
        } else if !custom.iter().any(|existing| existing == trimmed) {
            custom.push(trimmed.to_string());
        }
    }
    (standard, custom)
}

#[derive(Debug, Clone, Default)]
struct HeadlessNodeOverride {
    value: Option<String>,
    selected: Option<bool>,
    focused: Option<bool>,
}

fn headless_overrides() -> &'static RwLock<HashMap<(u32, u64, String), HeadlessNodeOverride>> {
    static OVERRIDES: OnceLock<RwLock<HashMap<(u32, u64, String), HeadlessNodeOverride>>> =
        OnceLock::new();
    OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Clears per-process headless fixture mutations (no-op outside headless test environments).
pub fn reset_headless_fixture_state() {
    if is_headless_test_env() {
        headless_overrides().write().clear();
    }
}

fn apply_headless_overrides(pid: u32, window_id: u64, node: &mut PlatformAxNode) {
    if !is_headless_test_env() {
        return;
    }
    let map = headless_overrides().read();
    apply_headless_overrides_inner(pid, window_id, node, &map);
}

fn apply_headless_overrides_inner(
    pid: u32,
    window_id: u64,
    node: &mut PlatformAxNode,
    map: &HashMap<(u32, u64, String), HeadlessNodeOverride>,
) {
    if let Some(ov) = map.get(&(pid, window_id, node.ax_path.clone())) {
        if let Some(ref v) = ov.value {
            node.value = Some(v.clone());
        }
        if let Some(sel) = ov.selected {
            node.selected = Some(sel);
        }
        if let Some(foc) = ov.focused {
            node.focused = Some(foc);
        }
    }
    for child in &mut node.children {
        apply_headless_overrides_inner(pid, window_id, child, map);
    }
}

fn flatten_platform_tree(node: &PlatformAxNode, out: &mut Vec<SnapshotElementInput>) {
    out.push(SnapshotElementInput {
        element_id: node.element_id.clone(),
        ax_path: node.ax_path.clone(),
        role: node.role.clone(),
        name: node.name.clone(),
        value: node.value.clone(),
        enabled: node.enabled,
        selected: node.selected,
        focused: node.focused,
        bounds: node.bounds,
        actions: node.actions.clone(),
        custom_actions: node.custom_actions.clone(),
    });
    for child in &node.children {
        flatten_platform_tree(child, out);
    }
}

fn rebuild_minted_dto_tree(
    node: &PlatformAxNode,
    tokens: &[String],
    cursor: &mut usize,
) -> AccessibilityNodeDto {
    let token = tokens.get(*cursor).cloned();
    *cursor += 1;
    let children = node
        .children
        .iter()
        .map(|child| rebuild_minted_dto_tree(child, tokens, cursor))
        .collect();
    AccessibilityNodeDto {
        element_id: node.element_id.clone(),
        role: node.role.clone(),
        name: node.name.clone(),
        value: node.value.clone(),
        bounds: node.bounds,
        actions: node.actions.clone(),
        children,
        element_token: token,
        enabled: node.enabled,
        selected: node.selected,
        focused: node.focused,
        custom_actions: node.custom_actions.clone(),
    }
}

#[cfg(target_os = "macos")]
fn headless_macos_windows(pid_filter: Option<u32>) -> Vec<PlatformWindowRecord> {
    let mut list = vec![
        PlatformWindowRecord {
            window_id: 100_101,
            pid: 1001,
            app_name: "Fabushi".to_string(),
            title: "Fabushi Workbench".to_string(),
            bounds: [0, 0, 1280, 720],
            display_id: Some(0),
            scale_factor_x100: 200,
            is_focused: true,
            is_minimized: false,
            is_visible: true,
        },
        PlatformWindowRecord {
            window_id: 100_201,
            pid: 1002,
            app_name: "Notes".to_string(),
            title: "Scratchpad".to_string(),
            bounds: [120, 80, 960, 640],
            display_id: Some(0),
            scale_factor_x100: 200,
            is_focused: false,
            is_minimized: false,
            is_visible: true,
        },
    ];
    if let Some(pid) = pid_filter {
        list.retain(|w| w.pid == pid);
    }
    list
}

fn platform_list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
    #[cfg(target_os = "macos")]
    {
        if is_headless_test_env() {
            return Ok(headless_macos_windows(pid_filter));
        }
        crate::ax_platform::macos::list_windows(pid_filter)
    }
    #[cfg(target_os = "linux")]
    {
        crate::ax_platform::linux::list_windows(pid_filter)
    }
    #[cfg(target_os = "windows")]
    {
        crate::ax_platform::windows::list_windows(pid_filter)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = pid_filter;
        Err(RemoteEngineError::Unavailable(
            "window discovery is not supported on this host OS".to_string(),
        ))
    }
}

fn platform_list_apps() -> EngineResult<Vec<PlatformAppRecord>> {
    #[cfg(target_os = "macos")]
    {
        if is_headless_test_env() {
            let wins = headless_macos_windows(None);
            return Ok(wins
                .into_iter()
                .map(|w| PlatformAppRecord {
                    pid: w.pid,
                    name: w.app_name,
                    bundle_id: Some(format!("com.fabushi.test.pid{}", w.pid)),
                    executable_path: None,
                    is_frontmost: w.is_focused,
                    window_count: 1,
                })
                .collect());
        }
        crate::ax_platform::macos::list_apps()
    }
    #[cfg(target_os = "linux")]
    {
        crate::ax_platform::linux::list_apps()
    }
    #[cfg(target_os = "windows")]
    {
        crate::ax_platform::windows::list_apps()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(RemoteEngineError::Unavailable(
            "application discovery is not supported on this host OS".to_string(),
        ))
    }
}

fn platform_capture_window_ax(
    win: &PlatformWindowRecord,
    max_depth: u32,
) -> EngineResult<PlatformAxNode> {
    #[cfg(target_os = "macos")]
    let mut tree = if is_headless_test_env() {
        crate::ax_platform::linux::capture_window_ax_tree(win.pid, win.window_id, max_depth)?
    } else {
        crate::ax_platform::capture_window_ax_tree_for_window(win, max_depth)?
    };
    #[cfg(not(target_os = "macos"))]
    let mut tree = crate::ax_platform::capture_window_ax_tree_for_window(win, max_depth)?;

    apply_headless_overrides(win.pid, win.window_id, &mut tree);
    Ok(tree)
}

fn execute_headless_token_action(
    record: &SnapshotElementRecord,
    action: &str,
    value: Option<&str>,
) -> EngineResult<()> {
    let norm = action.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "semantic action must not be empty".to_string(),
        ));
    }
    let known = matches!(
        norm.as_str(),
        "press" | "click" | "focus" | "set_value" | "confirm" | "cancel" | "toggle" | "select"
    ) || record
        .actions
        .iter()
        .any(|a| a.eq_ignore_ascii_case(action.trim()))
        || record
            .custom_actions
            .iter()
            .any(|a| a.eq_ignore_ascii_case(action.trim()));
    if !known {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "unsupported semantic action '{action}' for element '{}'",
            record.token
        )));
    }
    let mut map = headless_overrides().write();
    let entry = map
        .entry((record.pid, record.window_id, record.ax_path.clone()))
        .or_default();
    match norm.as_str() {
        "set_value" => {
            entry.value = Some(value.unwrap_or("").to_string());
        }
        "focus" => {
            entry.focused = Some(true);
        }
        "select" => {
            entry.selected = Some(true);
        }
        "toggle" => {
            let cur = entry.selected.or(record.selected).unwrap_or(false);
            entry.selected = Some(!cur);
        }
        _ => {}
    }
    Ok(())
}

impl AccessibilityEngine {
    /// Captures the currently focused window's accessibility tree (legacy v1 API).
    pub fn capture_tree(&self, max_depth: Option<u32>) -> EngineResult<AccessibilityNodeDto> {
        if is_headless_test_env() {
            return Ok(AccessibilityNodeDto {
                element_id: "headless-root".to_string(),
                role: "AXApplication".to_string(),
                name: Some("Fabushi".to_string()),
                value: None,
                bounds: Some([0, 0, 1920, 1080]),
                actions: vec!["press".to_string(), "focus".to_string()],
                children: Vec::new(),
                element_token: None,
                enabled: Some(true),
                selected: Some(false),
                focused: Some(true),
                custom_actions: Vec::new(),
            });
        }
        #[cfg(target_os = "macos")]
        {
            crate::ax_platform::macos::capture_tree(max_depth)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = max_depth;
            Err(RemoteEngineError::Unavailable(
                "native accessibility tree inspection is only supported on macOS hosts".to_string(),
            ))
        }
    }

    /// Executes a legacy `element_id`-addressed semantic accessibility action (v1 API).
    pub fn perform_semantic_action(
        &self,
        element_id: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        if is_headless_test_env() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            crate::ax_platform::macos::perform_semantic_action(element_id, action, value)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (element_id, action, value);
            Err(RemoteEngineError::Unavailable(
                "native semantic accessibility actions are only supported on macOS hosts"
                    .to_string(),
            ))
        }
    }

    /// Lists running GUI applications on the host.
    pub fn list_apps(&self) -> EngineResult<Vec<AppInfoDto>> {
        Ok(platform_list_apps()?
            .into_iter()
            .map(|a| a.to_dto())
            .collect())
    }

    /// Lists top-level GUI windows on the host, optionally filtered to a single PID.
    pub fn list_windows(&self, pid_filter: Option<u32>) -> EngineResult<Vec<WindowInfoDto>> {
        Ok(platform_list_windows(pid_filter)?
            .into_iter()
            .map(|w| w.to_dto())
            .collect())
    }

    /// Resolves a specific `(pid, window_id)` (or the focused/first window for `pid`).
    pub fn find_window_record(
        &self,
        pid: u32,
        window_id: Option<u64>,
    ) -> EngineResult<PlatformWindowRecord> {
        let windows = platform_list_windows(Some(pid))?;
        match window_id {
            Some(wid) => windows
                .into_iter()
                .find(|w| w.window_id == wid)
                .ok_or_else(|| {
                    RemoteEngineError::NotFound(format!("window {wid} for pid {pid} not found"))
                }),
            None => windows
                .iter()
                .find(|w| w.is_focused)
                .or_else(|| windows.first())
                .cloned()
                .ok_or_else(|| {
                    RemoteEngineError::NotFound(format!("no accessible window found for pid {pid}"))
                }),
        }
    }

    /// Captures window metadata and registers a fresh session frame without walking the AX tree
    /// (used for `WindowCaptureMode::Vision` screenshot-only inspection).
    pub fn capture_window_metadata_snapshot(
        &self,
        session_id: &str,
        pid: u32,
        window_id: Option<u64>,
        store: &SnapshotStore,
    ) -> EngineResult<WindowStateSnapshotDto> {
        let win = self.find_window_record(pid, window_id)?;
        let stored = store.insert_snapshot(SnapshotInsertRequest {
            session_id: session_id.to_string(),
            pid: win.pid,
            window_id: win.window_id,
            frame_id: None,
            scale_factor_x100: win.scale_factor_x100,
            bounds: win.bounds,
            elements: Vec::new(),
        })?;
        Ok(WindowStateSnapshotDto {
            snapshot_id: stored.snapshot_id,
            frame_id: stored.frame_id,
            session_id: stored.session_id,
            pid: win.pid,
            window_id: win.window_id,
            title: win.title,
            bounds: win.bounds,
            scale_factor_x100: win.scale_factor_x100,
            logical_width: win.bounds[2].max(0) as u32,
            logical_height: win.bounds[3].max(0) as u32,
            focused: win.is_focused,
            minimized: win.is_minimized,
            tree: None,
            frame_data_url: None,
            captured_at_ms: stored.captured_at_ms,
            scale_factor: Some(f32::from(win.scale_factor_x100.max(100) as u16) / 100.0),
            ..WindowStateSnapshotDto::default()
        })
    }

    /// Captures a session-scoped window state snapshot, minting `s<hex8>:<idx>` element tokens
    /// on every accessibility node and storing them in `store` without touching other sessions.
    pub fn capture_window_state(
        &self,
        session_id: &str,
        pid: u32,
        window_id: Option<u64>,
        max_depth: Option<u32>,
        store: &SnapshotStore,
    ) -> EngineResult<WindowStateSnapshotDto> {
        let win = self.find_window_record(pid, window_id)?;

        let raw_tree = platform_capture_window_ax(&win, max_depth.unwrap_or(6).clamp(1, 16))?;
        let mut flat_elements = Vec::new();
        flatten_platform_tree(&raw_tree, &mut flat_elements);

        let stored = store.insert_snapshot(SnapshotInsertRequest {
            session_id: session_id.to_string(),
            pid: win.pid,
            window_id: win.window_id,
            frame_id: None,
            scale_factor_x100: win.scale_factor_x100,
            bounds: win.bounds,
            elements: flat_elements,
        })?;

        let tokens: Vec<String> = stored.elements.iter().map(|e| e.token.clone()).collect();
        let mut cursor = 0usize;
        let minted_tree = rebuild_minted_dto_tree(&raw_tree, &tokens, &mut cursor);

        Ok(WindowStateSnapshotDto {
            snapshot_id: stored.snapshot_id,
            frame_id: stored.frame_id,
            session_id: stored.session_id,
            pid: win.pid,
            window_id: win.window_id,
            title: win.title,
            bounds: win.bounds,
            scale_factor_x100: win.scale_factor_x100,
            logical_width: win.bounds[2].max(0) as u32,
            logical_height: win.bounds[3].max(0) as u32,
            focused: win.is_focused,
            minimized: win.is_minimized,
            tree: Some(minted_tree),
            frame_data_url: None,
            captured_at_ms: stored.captured_at_ms,
            scale_factor: Some(f32::from(win.scale_factor_x100.max(100) as u16) / 100.0),
            ..WindowStateSnapshotDto::default()
        })
    }

    /// Resolves a session-scoped element token and executes a semantic accessibility action
    /// targeting the token's exact `(pid, window_id)`, serialized by [`PerPidMutationLock`] and
    /// protected by [`FocusGuard`].
    pub async fn perform_token_action(
        &self,
        session_id: &str,
        token: &str,
        action: &str,
        value: Option<&str>,
        store: &SnapshotStore,
        pid_lock: &PerPidMutationLock,
        focus_guard: &FocusGuard,
    ) -> EngineResult<TokenActionOutcome> {
        let record = store.resolve_token(session_id, token)?;
        let action_owned = action.trim().to_string();
        if action_owned.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "action must not be empty".to_string(),
            ));
        }
        let value_owned = value.map(ToString::to_string);
        let record_clone = record.clone();

        let (result, focus_outcome) = pid_lock
            .run_serialized(record.pid, || async {
                focus_guard
                    .guard_async(record_clone.pid, || async {
                        if is_headless_test_env() {
                            return execute_headless_token_action(
                                &record_clone,
                                &action_owned,
                                value_owned.as_deref(),
                            );
                        }
                        crate::ax_platform::perform_ax_path_action_for_window(
                            record_clone.pid,
                            Some(record_clone.window_id),
                            &record_clone.ax_path,
                            &action_owned,
                            value_owned.as_deref(),
                        )
                    })
                    .await
            })
            .await;

        result?;
        Ok(TokenActionOutcome {
            record,
            focus_outcome,
        })
    }

    /// Attempts a non-intrusive PX->AX/UIA/AT-SPI background hit-test at screen-absolute
    /// `(screen_x, screen_y)` inside `(pid, window_id)` and performs the semantic action when an
    /// actionable node sits at that coordinate.
    ///
    /// Returns `Ok((true, focus_outcome))` when handled semantically in the background, or
    /// `Ok((false, focus_outcome))` when no actionable node matched so callers can fall through
    /// to native window-targeted background input.
    #[allow(clippy::too_many_arguments)]
    pub async fn hit_test_and_perform_background(
        &self,
        pid: u32,
        window_id: u64,
        screen_x: i32,
        screen_y: i32,
        action: &str,
        value: Option<&str>,
        pid_lock: &PerPidMutationLock,
        focus_guard: &FocusGuard,
    ) -> EngineResult<(bool, FocusRestoreOutcome)> {
        if is_headless_test_env() {
            return Ok((false, FocusRestoreOutcome::default()));
        }
        let action_owned = action.trim().to_string();
        if action_owned.is_empty() {
            return Ok((false, FocusRestoreOutcome::default()));
        }
        let value_owned = value.map(ToString::to_string);
        let (result, focus_outcome) = pid_lock
            .run_serialized(pid, || async {
                focus_guard
                    .guard_async(pid, || async {
                        crate::ax_platform::hit_test_and_perform_background(
                            pid,
                            window_id,
                            screen_x,
                            screen_y,
                            &action_owned,
                            value_owned.as_deref(),
                        )
                    })
                    .await
            })
            .await;
        Ok((result?, focus_outcome))
    }
}

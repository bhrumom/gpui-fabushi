#![cfg(target_os = "linux")]

//! Linux native background window input delivery & X11 focus/cursor restoration (CUA 2.0 parity).
//!
//! - On pure Wayland (no X11 `DISPLAY`): refuses unfocused raw background input honestly with
//!   `background_unavailable` (`recommended_escalation: Some("foreground")`). Semantic AT-SPI2
//!   actions in `ax_platform::linux` still operate in background on both X11 and Wayland!
//! - On X11: inspects `/proc/<pid>/{exe,maps}` for toolkits that silently reject `XSendEvent`
//!   (`send_event=true`: GTK3, GTK4, Chromium, Electron, WebKitGTK) and refuses honestly with
//!   `background_unavailable`; for compatible X11 toolkits (Xt, Tk, Qt5 core, SDL, Xlib) sends
//!   `XSendEvent` (`ButtonPress`/`ButtonRelease`/`MotionNotify`/`KeyPress`/`KeyRelease`)
//!   directly to the target window without stealing focus or warping the user's pointer.
//! - EWMH `_NET_ACTIVE_WINDOW` activation obtains a real X server timestamp via a 1×1 probe
//!   window `PropertyNotify` round-trip (never `CurrentTime = 0`, which loses to WM
//!   focus-stealing prevention).

use crate::error::{EngineResult, RemoteEngineError};
use crate::input::{
    BackgroundInputOutcome, BackgroundRefusal, HumanTakeoverInputKind, WindowBackgroundRequest,
    WindowHumanFastInputRequest,
};
use std::io::Read;
use std::thread::sleep;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ButtonPressEvent, ButtonReleaseEvent,
    ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask,
    GetKeyboardMappingReply, InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask,
    KeyPressEvent, MOTION_NOTIFY_EVENT, MapState, Motion, MotionNotifyEvent, PropMode, StackMode,
    Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

const XBUTTON_LEFT: u8 = 1;
const XBUTTON_MIDDLE: u8 = 2;
const XBUTTON_RIGHT: u8 = 3;
const XBUTTON_SCROLL_UP: u8 = 4;
const XBUTTON_SCROLL_DOWN: u8 = 5;
const XBUTTON_SCROLL_LEFT: u8 = 6;
const XBUTTON_SCROLL_RIGHT: u8 = 7;

const XK_BACKSPACE: u32 = 0xff08;
const XK_TAB: u32 = 0xff09;
const XK_RETURN: u32 = 0xff0d;
const XK_ESCAPE: u32 = 0xff1b;
const XK_DELETE: u32 = 0xffff;
const XK_HOME: u32 = 0xff50;
const XK_LEFT: u32 = 0xff51;
const XK_UP: u32 = 0xff52;
const XK_RIGHT: u32 = 0xff53;
const XK_DOWN: u32 = 0xff54;
const XK_PAGE_UP: u32 = 0xff55;
const XK_PAGE_DOWN: u32 = 0xff56;
const XK_END: u32 = 0xff57;
const XK_INSERT: u32 = 0xff63;
const XK_SPACE: u32 = 0x0020;
const XK_CAPS_LOCK: u32 = 0xffe5;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_SUPER_L: u32 = 0xffeb;
const XK_F1: u32 = 0xffbe;

const CLICK_HOLD_MS: u64 = 30;
const KEY_HOLD_MS: u64 = 8;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_pure_wayland() -> bool {
    let has_x11 = non_empty_env("DISPLAY").is_some();
    if has_x11 {
        return false;
    }
    non_empty_env("WAYLAND_DISPLAY").is_some()
        || non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || non_empty_env("XDG_SESSION_TYPE")
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
}

/// Returns `true` when an X11 display is active for targeted `XSendEvent` background input.
pub fn supports_background_window_input() -> bool {
    non_empty_env("DISPLAY").is_some()
}

/// Returns the currently active X11 window (`_NET_ACTIVE_WINDOW` or `XGetInputFocus`), if any.
pub fn current_active_window_x11() -> Option<u64> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    active_window(&conn, root).map(u64::from)
}

/// Activates an X11 window via EWMH `_NET_ACTIVE_WINDOW` using a real X server timestamp
/// obtained from a 1×1 probe window `PropertyNotify` round-trip (never `0`).
pub fn activate_window_x11(window_id: u64) -> EngineResult<()> {
    let xid = u32::try_from(window_id).map_err(|_| {
        RemoteEngineError::InvalidArgument(format!("X11 window_id 0x{window_id:x} out of u32 range"))
    })?;
    if xid == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "X11 window_id 0 is invalid".to_string(),
        ));
    }
    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| {
        RemoteEngineError::Unavailable(format!("cannot connect to X11 server: {e}"))
    })?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| RemoteEngineError::Unavailable("missing X11 default screen".to_string()))?
        .root;
    activate_window_on_conn(&conn, root, xid)
}

/// Reads the live X11 pointer root coordinates `(x, y)`.
pub fn current_cursor_position() -> Option<(i32, i32)> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let reply = conn.query_pointer(root).ok()?.reply().ok()?;
    Some((i32::from(reply.root_x), i32::from(reply.root_y)))
}

/// Restores the X11 pointer position to root coordinates `(x, y)`.
pub fn restore_cursor_position(x: i32, y: i32) -> EngineResult<()> {
    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| {
        RemoteEngineError::Unavailable(format!("cannot connect to X11 server: {e}"))
    })?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| RemoteEngineError::Unavailable("missing X11 default screen".to_string()))?
        .root;
    let dst_x = x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let dst_y = y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    conn.warp_pointer(NONE, root, 0, 0, 0, 0, dst_x, dst_y)
        .map_err(|e| RemoteEngineError::Unavailable(format!("X11 warp_pointer failed: {e}")))?
        .check()
        .map_err(|e| RemoteEngineError::Unavailable(format!("X11 warp_pointer rejected: {e}")))?;
    let _ = conn.flush();
    Ok(())
}

/// Executes a targeted window action in the background on Linux without stealing focus
/// or moving the user's pointer.
pub fn execute_window_background(
    req: &WindowBackgroundRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    if is_pure_wayland() {
        return Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: "Wayland security model blocks unfocused background pointer/keyboard injection; \
                     use AT-SPI2 semantic element_token actions or retry with delivery='foreground'"
                .to_string(),
            recommended_escalation: Some("foreground".to_string()),
        });
    }
    let has_wayland = non_empty_env("WAYLAND_DISPLAY").is_some()
        || non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some();

    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("cannot connect to X11 server for background input: {e}"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: "missing X11 default screen".to_string(),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .root;

    let xid = match u32::try_from(req.window_id) {
        Ok(id) if id > 0 => id,
        _ if has_wayland => {
            return Err(BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!(
                    "window 0x{:x} is a native Wayland window; raw background input is blocked by Wayland (use AT-SPI2 element_token or delivery='foreground')",
                    req.window_id
                ),
                recommended_escalation: Some("foreground".to_string()),
            });
        }
        _ => {
            return Err(BackgroundRefusal {
                code: "window_not_found".to_string(),
                reason: format!("invalid X11 window_id 0x{:x}", req.window_id),
                recommended_escalation: None,
            });
        }
    };

    let attrs = conn
        .get_window_attributes(xid)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or_else(|| {
            if has_wayland {
                BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!(
                        "window 0x{xid:x} is not an X11 window (native Wayland windows block raw background input)"
                    ),
                    recommended_escalation: Some("foreground".to_string()),
                }
            } else {
                BackgroundRefusal {
                    code: "window_not_found".to_string(),
                    reason: format!("X11 window 0x{xid:x} does not exist"),
                    recommended_escalation: None,
                }
            }
        })?;
    if attrs.map_state != MapState::VIEWABLE {
        return Err(BackgroundRefusal {
            code: "minimized_or_hidden_window".to_string(),
            reason: format!(
                "X11 window 0x{xid:x} is not viewable (map_state={:?}); raw background input requires a mapped window",
                attrs.map_state
            ),
            recommended_escalation: Some("foreground".to_string()),
        });
    }

    let owner_pid = window_owner_pid(&conn, xid);
    if req.pid != 0 {
        if let Some(pid) = owner_pid {
            if pid != req.pid {
                return Err(BackgroundRefusal {
                    code: "owner_pid_mismatch".to_string(),
                    reason: format!(
                        "X11 window 0x{xid:x} belongs to pid {pid}, not requested pid {}",
                        req.pid
                    ),
                    recommended_escalation: None,
                });
            }
        }
    }

    let effective_pid = owner_pid.unwrap_or(req.pid);
    if effective_pid != 0 {
        if let Some(toolkit) = synthetic_input_ignored_by(effective_pid) {
            return Err(BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!(
                    "X11 target pid {effective_pid} uses {toolkit}, which silently drops XSendEvent \
                     (send_event=true) input; prefer AT-SPI2 element_token semantic actions or \
                     retry with delivery='foreground'"
                ),
                recommended_escalation: Some("foreground".to_string()),
            });
        }
    }

    let before_active = active_window(&conn, root);
    let action = req.action.trim().to_ascii_lowercase();
    let has_key = req.key.as_deref().is_some_and(|k| !k.trim().is_empty());

    let (cursor_pos, detail) = match action.as_str() {
        "click" | "left_click" | "right_click" | "middle_click" | "double_click"
        | "triple_click" => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.x, req.y)?;
            let (button, count) = match action.as_str() {
                "right_click" => (XBUTTON_RIGHT, 1usize),
                "middle_click" => (XBUTTON_MIDDLE, 1usize),
                "double_click" => (XBUTTON_LEFT, 2usize),
                "triple_click" => (XBUTTON_LEFT, 3usize),
                _ => (XBUTTON_LEFT, 1usize),
            };
            send_x11_click(&conn, root, xid, lx, ly, rx, ry, button, count, &req.modifiers)?;
            (
                Some((rx, ry)),
                format!("sent X11 XSendEvent button {button} click x{count} to window 0x{xid:x}"),
            )
        }
        "move" | "hover" | "mouse_move" | "move_cursor" => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.x, req.y)?;
            send_x11_motion(&conn, root, xid, lx, ly, rx, ry, None)?;
            (
                Some((rx, ry)),
                format!("sent X11 XSendEvent motion ({lx}, {ly}) to window 0x{xid:x}"),
            )
        }
        "drag" => {
            let (lx0, ly0, rx0, ry0) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.x, req.y)?;
            let (lx1, ly1, rx1, ry1) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.end_x, req.end_y)?;
            send_x11_drag(&conn, root, xid, (lx0, ly0, rx0, ry0), (lx1, ly1, rx1, ry1))?;
            (
                Some((rx1, ry1)),
                format!(
                    "sent X11 XSendEvent drag ({lx0},{ly0})->({lx1},{ly1}) to window 0x{xid:x}"
                ),
            )
        }
        "scroll" | "wheel" | "scroll_wheel" => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.x, req.y)
                    .or_else(|_| window_center_x11(&conn, root, xid))?;
            let dx = req.scroll_x.unwrap_or(0);
            let dy = if req.scroll_x.is_none() && req.scroll_y.is_none() {
                req.text
                    .as_deref()
                    .and_then(|t| t.trim().parse::<i32>().ok())
                    .unwrap_or(-3)
            } else {
                req.scroll_y.unwrap_or(0)
            };
            if dy != 0 {
                let btn = if dy < 0 {
                    XBUTTON_SCROLL_UP
                } else {
                    XBUTTON_SCROLL_DOWN
                };
                send_x11_click(
                    &conn,
                    root,
                    xid,
                    lx,
                    ly,
                    rx,
                    ry,
                    btn,
                    dy.unsigned_abs().clamp(1, 20) as usize,
                    &[],
                )?;
            }
            if dx != 0 {
                let btn = if dx < 0 {
                    XBUTTON_SCROLL_LEFT
                } else {
                    XBUTTON_SCROLL_RIGHT
                };
                send_x11_click(
                    &conn,
                    root,
                    xid,
                    lx,
                    ly,
                    rx,
                    ry,
                    btn,
                    dx.unsigned_abs().clamp(1, 20) as usize,
                    &[],
                )?;
            }
            (
                Some((rx, ry)),
                format!("sent X11 XSendEvent scroll dx={dx} dy={dy} to window 0x{xid:x}"),
            )
        }
        "type" | "type_text" | "type_string" | "text" | "insert_text" => {
            let text = req.text.as_deref().unwrap_or("");
            if crate::input_pacing::needs_clipboard_paste(text) {
                return Err(BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "non-ASCII/CJK/multi-line text cannot be reliably sent via X11 XSendEvent keycodes; escalate to foreground clipboard-guarded paste (FocusGuard auto-restores focus)".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                });
            }
            let sent = send_x11_type_text(&conn, root, xid, text)?;
            (
                None,
                format!("sent {sent} X11 XSendEvent keystroke(s) to window 0x{xid:x}"),
            )
        }
        "press" if !has_key => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, req.x, req.y)?;
            send_x11_click(&conn, root, xid, lx, ly, rx, ry, XBUTTON_LEFT, 1, &req.modifiers)?;
            (
                Some((rx, ry)),
                format!("sent X11 XSendEvent button 1 click x1 to window 0x{xid:x}"),
            )
        }
        "key" | "press_key" | "key_press" | "hotkey" | "press" => {
            let key = req
                .key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("action '{action}' requires a non-empty 'key'"),
                    recommended_escalation: None,
                })?;
            send_x11_key(&conn, root, xid, key, &req.modifiers)?;
            (
                None,
                format!(
                    "sent X11 XSendEvent key '{key}' (modifiers={:?}) to window 0x{xid:x}",
                    req.modifiers
                ),
            )
        }
        other => {
            return Err(BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("unsupported Linux background window action '{other}'"),
                recommended_escalation: Some("foreground".to_string()),
            });
        }
    };

    // Round-trip sync so events have been processed by the X server before returning.
    let _ = conn.get_input_focus().ok().and_then(|c| c.reply().ok());

    // Restore prior active window if the target self-activated during the synthetic event.
    let mut focus_restored = false;
    if let Some(prev) = before_active {
        if prev != xid && active_window(&conn, root) == Some(xid) {
            if activate_window_on_conn(&conn, root, prev).is_ok() {
                focus_restored = true;
            }
        }
    }

    Ok(BackgroundInputOutcome {
        cursor_pos,
        focus_restored,
        route: "x11_send_event".to_string(),
        detail,
    })
}

/// Zero-sleep single-window human takeover input delivery for Linux X11 (`XSendEvent` direct).
pub fn execute_window_background_human_fast(
    req: &WindowHumanFastInputRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    if is_pure_wayland() {
        return Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: "Wayland security model blocks unfocused background pointer/keyboard injection"
                .to_string(),
            recommended_escalation: Some("foreground".to_string()),
        });
    }
    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("cannot connect to X11 server for fast background input: {e}"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    let root = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: "missing X11 default screen".to_string(),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .root;
    let xid = u32::try_from(req.window_id)
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("invalid X11 window_id 0x{:x}", req.window_id),
            recommended_escalation: None,
        })?;
    let attrs = conn
        .get_window_attributes(xid)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or_else(|| BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("X11 window 0x{xid:x} does not exist"),
            recommended_escalation: None,
        })?;
    if attrs.map_state != MapState::VIEWABLE {
        return Err(BackgroundRefusal {
            code: "minimized_or_hidden_window".to_string(),
            reason: format!("X11 window 0x{xid:x} is not viewable"),
            recommended_escalation: Some("foreground".to_string()),
        });
    }

    let parse_xbtn = |b: &str| match b.trim().to_ascii_lowercase().as_str() {
        "right" => XBUTTON_RIGHT,
        "middle" | "center" => XBUTTON_MIDDLE,
        _ => XBUTTON_LEFT,
    };

    match &req.kind {
        HumanTakeoverInputKind::MouseMove {
            x,
            y,
            pressed_button,
            ..
        } => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, Some(*x), Some(*y))?;
            let held = pressed_button
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(parse_xbtn);
            send_x11_motion(&conn, root, xid, lx, ly, rx, ry, held)?;
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((rx, ry)),
                focus_restored: false,
                route: if held.is_some() {
                    "x11_human_fast_drag".to_string()
                } else {
                    "x11_human_fast_move".to_string()
                },
                detail: format!("sent fast X11 motion ({lx}, {ly}) to window 0x{xid:x}"),
            })
        }
        HumanTakeoverInputKind::MouseDown {
            x,
            y,
            button,
            modifiers,
            ..
        } => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, Some(*x), Some(*y))?;
            let xbtn = parse_xbtn(button);
            let press = ButtonPressEvent {
                response_type: BUTTON_PRESS_EVENT,
                detail: xbtn,
                sequence: 0,
                time: CURRENT_TIME,
                root,
                event: xid,
                child: NONE,
                root_x: rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                root_y: ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                event_x: lx,
                event_y: ly,
                state: modifiers_state_mask(modifiers),
                same_screen: true,
            };
            conn.send_event(false, xid, EventMask::BUTTON_PRESS, press)
                .map_err(|e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("X11 fast ButtonPress failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            let _ = conn.flush();
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((rx, ry)),
                focus_restored: false,
                route: "x11_human_fast_mouse_down".to_string(),
                detail: format!("sent fast X11 button {xbtn} press to window 0x{xid:x}"),
            })
        }
        HumanTakeoverInputKind::MouseUp {
            x,
            y,
            button,
            modifiers,
            ..
        } => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, Some(*x), Some(*y))?;
            let xbtn = parse_xbtn(button);
            let mod_mask = modifiers_state_mask(modifiers);
            let release = ButtonReleaseEvent {
                response_type: BUTTON_RELEASE_EVENT,
                detail: xbtn,
                sequence: 0,
                time: CURRENT_TIME,
                root,
                event: xid,
                child: NONE,
                root_x: rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                root_y: ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                event_x: lx,
                event_y: ly,
                state: KeyButMask::from(u16::from(mod_mask) | u16::from(button_state_mask(xbtn))),
                same_screen: true,
            };
            conn.send_event(
                false,
                xid,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                release,
            )
            .map_err(|e| BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("X11 fast ButtonRelease failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            })?;
            let _ = conn.flush();
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((rx, ry)),
                focus_restored: false,
                route: "x11_human_fast_mouse_up".to_string(),
                detail: format!("sent fast X11 button {xbtn} release to window 0x{xid:x}"),
            })
        }
        HumanTakeoverInputKind::Scroll { x, y, dx, dy, .. } => {
            let (lx, ly, rx, ry) =
                resolve_x11_coords(&conn, root, xid, req.window_bounds, Some(*x), Some(*y))
                    .or_else(|_| window_center_x11(&conn, root, xid))?;
            if *dy != 0 {
                let btn = if *dy < 0 {
                    XBUTTON_SCROLL_UP
                } else {
                    XBUTTON_SCROLL_DOWN
                };
                send_x11_click(
                    &conn,
                    root,
                    xid,
                    lx,
                    ly,
                    rx,
                    ry,
                    btn,
                    dy.unsigned_abs().clamp(1, 20) as usize,
                    &[],
                )?;
            }
            if *dx != 0 {
                let btn = if *dx < 0 {
                    XBUTTON_SCROLL_LEFT
                } else {
                    XBUTTON_SCROLL_RIGHT
                };
                send_x11_click(
                    &conn,
                    root,
                    xid,
                    lx,
                    ly,
                    rx,
                    ry,
                    btn,
                    dx.unsigned_abs().clamp(1, 20) as usize,
                    &[],
                )?;
            }
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((rx, ry)),
                focus_restored: false,
                route: "x11_human_fast_scroll".to_string(),
                detail: format!("sent fast X11 scroll dx={dx} dy={dy} to window 0x{xid:x}"),
            })
        }
        HumanTakeoverInputKind::Key {
            action,
            key,
            text,
            modifiers,
        } => {
            let act = action.trim().to_ascii_lowercase();
            if matches!(act.as_str(), "type" | "type_string" | "text")
                || (act.is_empty() && key.is_none() && text.is_some())
            {
                let txt = text.as_deref().unwrap_or("");
                let sent = send_x11_type_text(&conn, root, xid, txt)?;
                Ok(BackgroundInputOutcome {
                    cursor_pos: None,
                    focus_restored: false,
                    route: "x11_human_fast_key".to_string(),
                    detail: format!("sent {sent} fast X11 text keystroke(s) to window 0x{xid:x}"),
                })
            } else if let Some(k) = key.as_deref().filter(|s| !s.trim().is_empty()) {
                send_x11_key(&conn, root, xid, k, modifiers)?;
                Ok(BackgroundInputOutcome {
                    cursor_pos: None,
                    focus_restored: false,
                    route: "x11_human_fast_key".to_string(),
                    detail: format!("sent fast X11 key '{k}' to window 0x{xid:x}"),
                })
            } else if let Some(t) = text.as_deref().filter(|s| !s.is_empty()) {
                let sent = send_x11_type_text(&conn, root, xid, t)?;
                Ok(BackgroundInputOutcome {
                    cursor_pos: None,
                    focus_restored: false,
                    route: "x11_human_fast_key".to_string(),
                    detail: format!("sent {sent} fast X11 text keystroke(s) to window 0x{xid:x}"),
                })
            } else {
                Err(BackgroundRefusal {
                    code: "invalid_argument".to_string(),
                    reason: "human fast key input requires 'key' or 'text'".to_string(),
                    recommended_escalation: None,
                })
            }
        }
    }
}

/// Detects Linux toolkits whose X11 backends reject synthetic `XSendEvent` (`send_event=true`)
/// pointer/keyboard events by inspecting `/proc/<pid>/exe` and `/proc/<pid>/maps`.
pub(crate) fn synthetic_input_ignored_by(pid: u32) -> Option<&'static str> {
    const MAX_MAPS_BYTES: u64 = 8 * 1024 * 1024;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default();
    if matches!(
        exe.as_str(),
        "chrome" | "chromium" | "chromium-browser" | "electron" | "code" | "brave" | "msedge"
    ) {
        return Some("Chromium/Electron");
    }
    let mut maps = String::new();
    std::fs::File::open(format!("/proc/{pid}/maps"))
        .ok()?
        .take(MAX_MAPS_BYTES)
        .read_to_string(&mut maps)
        .ok()?;
    if maps.contains("libgtk-4.so") {
        Some("GTK4")
    } else if maps.contains("libgtk-3.so") {
        Some("GTK3")
    } else if maps.contains("libwebkit2gtk") || maps.contains("libwebkitgtk") {
        Some("WebKitGTK")
    } else if maps.contains("libcef.so") || maps.contains("libelectron") {
        Some("Chromium/Electron")
    } else {
        None
    }
}

fn intern_atom(conn: &RustConnection, name: &str) -> Option<u32> {
    conn.intern_atom(false, name.as_bytes())
        .ok()?
        .reply()
        .ok()
        .map(|r| r.atom)
        .filter(|&a| a != 0)
}

fn active_window(conn: &RustConnection, root: Window) -> Option<Window> {
    if let Some(atom) = intern_atom(conn, "_NET_ACTIVE_WINDOW") {
        if let Some(w) = conn
            .get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next())
            .filter(|&w| w != NONE)
        {
            return Some(w);
        }
    }
    conn.get_input_focus()
        .ok()?
        .reply()
        .ok()
        .map(|r| r.focus)
        .filter(|&w| w > 1 && w != root)
}

fn window_owner_pid(conn: &RustConnection, window: Window) -> Option<u32> {
    if let Some(atom) = intern_atom(conn, "_NET_WM_PID") {
        if let Some(pid) = conn
            .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next())
            .filter(|&p| p > 0)
        {
            return Some(pid);
        }
    }
    let spec = ClientIdSpec {
        client: window,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    conn.res_query_client_ids(&[spec])
        .ok()?
        .reply()
        .ok()?
        .ids
        .into_iter()
        .find_map(|id| id.value.first().copied().filter(|&p| p > 0))
}

/// Obtains a genuine X11 server timestamp by changing a property on a 1×1 probe window
/// and awaiting its `PropertyNotify` event (bounded at 300ms). Never returns `0`.
fn x11_server_timestamp(conn: &RustConnection, root: Window) -> u32 {
    let Ok(probe) = conn.generate_id() else {
        return 1;
    };
    let Some(prop_atom) = intern_atom(conn, "_FABUSHI_TIMESTAMP_PROBE") else {
        return 1;
    };
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    if conn
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            probe,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )
        .is_err()
    {
        return 1;
    }
    let _ = conn.change_property(
        PropMode::REPLACE,
        probe,
        prop_atom,
        AtomEnum::STRING,
        8,
        1,
        &[0u8],
    );
    let _ = conn.flush();

    let deadline = Instant::now() + Duration::from_millis(300);
    let mut timestamp = 0u32;
    while Instant::now() < deadline {
        match conn.poll_for_event() {
            Ok(Some(Event::PropertyNotify(ev))) if ev.window == probe => {
                timestamp = ev.time;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    let _ = conn.destroy_window(probe);
    let _ = conn.flush();
    if timestamp == 0 { 1 } else { timestamp }
}

fn activate_window_on_conn(conn: &RustConnection, root: Window, target: Window) -> EngineResult<()> {
    let _ = conn.map_window(target);
    let server_time = x11_server_timestamp(conn, root);
    let current = active_window(conn, root).unwrap_or(0);
    if let Some(net_active) = intern_atom(conn, "_NET_ACTIVE_WINDOW") {
        let event = ClientMessageEvent::new(32, target, net_active, [2, server_time, current, 0, 0]);
        conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(|e| RemoteEngineError::Unavailable(format!("X11 _NET_ACTIVE_WINDOW send: {e}")))?
        .check()
        .map_err(|e| {
            RemoteEngineError::Unavailable(format!("X11 _NET_ACTIVE_WINDOW rejected: {e}"))
        })?;
    }
    let _ = conn.configure_window(
        target,
        &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
    );
    let _ = conn.set_input_focus(InputFocus::PARENT, target, server_time);
    let _ = conn.flush();
    let _ = conn.get_input_focus().ok().and_then(|c| c.reply().ok());
    Ok(())
}

fn resolve_x11_coords(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    window_bounds: Option<[i32; 4]>,
    local_x: Option<i32>,
    local_y: Option<i32>,
) -> Result<(i16, i16, i32, i32), BackgroundRefusal> {
    let lx = local_x.ok_or_else(|| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: "pointer action requires x coordinate".to_string(),
        recommended_escalation: None,
    })?;
    let ly = local_y.ok_or_else(|| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: "pointer action requires y coordinate".to_string(),
        recommended_escalation: None,
    })?;

    let (ox, oy) = if let Some([bx, by, bw, bh]) = window_bounds {
        if bw > 0 && bh > 0 {
            (bx, by)
        } else {
            x11_window_origin(conn, root, xid)?
        }
    } else {
        x11_window_origin(conn, root, xid)?
    };
    let rx = ox.saturating_add(lx);
    let ry = oy.saturating_add(ly);
    let lx_i16 = lx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ly_i16 = ly.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    Ok((lx_i16, ly_i16, rx, ry))
}

fn x11_window_origin(
    conn: &RustConnection,
    root: Window,
    xid: Window,
) -> Result<(i32, i32), BackgroundRefusal> {
    let trans = conn
        .translate_coordinates(xid, root, 0, 0)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 translate_coordinates failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .reply()
        .map_err(|_| BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("X11 window 0x{xid:x} disappeared"),
            recommended_escalation: None,
        })?;
    Ok((i32::from(trans.dst_x), i32::from(trans.dst_y)))
}

fn window_center_x11(
    conn: &RustConnection,
    root: Window,
    xid: Window,
) -> Result<(i16, i16, i32, i32), BackgroundRefusal> {
    let geom = conn
        .get_geometry(xid)
        .ok()
        .and_then(|c| c.reply().ok())
        .ok_or_else(|| BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("X11 window 0x{xid:x} geometry unavailable"),
            recommended_escalation: None,
        })?;
    let (ox, oy) = x11_window_origin(conn, root, xid)?;
    let lx = (i32::from(geom.width) / 2) as i16;
    let ly = (i32::from(geom.height) / 2) as i16;
    Ok((lx, ly, ox + i32::from(lx), oy + i32::from(ly)))
}

fn button_state_mask(button: u8) -> KeyButMask {
    match button {
        XBUTTON_LEFT => KeyButMask::BUTTON1,
        XBUTTON_MIDDLE => KeyButMask::BUTTON2,
        XBUTTON_RIGHT => KeyButMask::BUTTON3,
        XBUTTON_SCROLL_UP => KeyButMask::BUTTON4,
        XBUTTON_SCROLL_DOWN => KeyButMask::BUTTON5,
        _ => KeyButMask::from(0u16),
    }
}

fn modifiers_state_mask(modifiers: &[String]) -> KeyButMask {
    let mut bits = 0u16;
    for m in modifiers {
        match m.trim().to_ascii_lowercase().as_str() {
            "shift" => bits |= u16::from(KeyButMask::SHIFT),
            "ctrl" | "control" => bits |= u16::from(KeyButMask::CONTROL),
            "alt" | "option" => bits |= u16::from(KeyButMask::MOD1),
            "cmd" | "command" | "meta" | "super" | "win" => bits |= u16::from(KeyButMask::MOD4),
            _ => {}
        }
    }
    KeyButMask::from(bits)
}

#[allow(clippy::too_many_arguments)]
fn send_x11_click(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    lx: i16,
    ly: i16,
    rx: i32,
    ry: i32,
    button: u8,
    count: usize,
    modifiers: &[String],
) -> Result<(), BackgroundRefusal> {
    let mod_mask = modifiers_state_mask(modifiers);
    let rx_i16 = rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ry_i16 = ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;

    for i in 0..count.max(1) {
        let press = ButtonPressEvent {
            response_type: BUTTON_PRESS_EVENT,
            detail: button,
            sequence: 0,
            time: CURRENT_TIME,
            root,
            event: xid,
            child: NONE,
            root_x: rx_i16,
            root_y: ry_i16,
            event_x: lx,
            event_y: ly,
            state: mod_mask,
            same_screen: true,
        };
        let release = ButtonReleaseEvent {
            response_type: BUTTON_RELEASE_EVENT,
            detail: button,
            sequence: 0,
            time: CURRENT_TIME,
            root,
            event: xid,
            child: NONE,
            root_x: rx_i16,
            root_y: ry_i16,
            event_x: lx,
            event_y: ly,
            state: KeyButMask::from(u16::from(mod_mask) | u16::from(button_state_mask(button))),
            same_screen: true,
        };
        conn.send_event(false, xid, EventMask::BUTTON_PRESS, press)
            .map_err(|e| BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("X11 XSendEvent ButtonPress failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            })?
            .check()
            .map_err(|e| BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("X11 XSendEvent ButtonPress rejected: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            })?;
        sleep(Duration::from_millis(CLICK_HOLD_MS));
        conn.send_event(
            false,
            xid,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
            release,
        )
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 XSendEvent ButtonRelease failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .check()
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 XSendEvent ButtonRelease rejected: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;
        if i + 1 < count {
            sleep(Duration::from_millis(75));
        }
    }
    let _ = conn.flush();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn send_x11_motion(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    lx: i16,
    ly: i16,
    rx: i32,
    ry: i32,
    held_button: Option<u8>,
) -> Result<(), BackgroundRefusal> {
    let rx_i16 = rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ry_i16 = ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let motion = MotionNotifyEvent {
        response_type: MOTION_NOTIFY_EVENT,
        detail: Motion::NORMAL,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: xid,
        child: NONE,
        root_x: rx_i16,
        root_y: ry_i16,
        event_x: lx,
        event_y: ly,
        state: held_button
            .map(button_state_mask)
            .unwrap_or_else(|| KeyButMask::from(0u16)),
        same_screen: true,
    };
    conn.send_event(false, xid, EventMask::POINTER_MOTION, motion)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 XSendEvent MotionNotify failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;
    let _ = conn.flush();
    Ok(())
}

fn send_x11_drag(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    start: (i16, i16, i32, i32),
    end: (i16, i16, i32, i32),
) -> Result<(), BackgroundRefusal> {
    let (lx0, ly0, rx0, ry0) = start;
    let (lx1, ly1, rx1, ry1) = end;
    let rx0_i16 = rx0.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ry0_i16 = ry0.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let rx1_i16 = rx1.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let ry1_i16 = ry1.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;

    let press = ButtonPressEvent {
        response_type: BUTTON_PRESS_EVENT,
        detail: XBUTTON_LEFT,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: xid,
        child: NONE,
        root_x: rx0_i16,
        root_y: ry0_i16,
        event_x: lx0,
        event_y: ly0,
        state: KeyButMask::from(0u16),
        same_screen: true,
    };
    conn.send_event(false, xid, EventMask::BUTTON_PRESS, press)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 drag start failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;
    sleep(Duration::from_millis(20));

    let steps = 10usize;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let ilx = (f64::from(lx0) + f64::from(lx1 - lx0) * t).round() as i16;
        let ily = (f64::from(ly0) + f64::from(ly1 - ly0) * t).round() as i16;
        let irx = (f64::from(rx0) + f64::from(rx1 - rx0) * t).round() as i32;
        let iry = (f64::from(ry0) + f64::from(ry1 - ry0) * t).round() as i32;
        send_x11_motion(conn, root, xid, ilx, ily, irx, iry, Some(XBUTTON_LEFT))?;
        sleep(Duration::from_millis(8));
    }

    let release = ButtonReleaseEvent {
        response_type: BUTTON_RELEASE_EVENT,
        detail: XBUTTON_LEFT,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: xid,
        child: NONE,
        root_x: rx1_i16,
        root_y: ry1_i16,
        event_x: lx1,
        event_y: ly1,
        state: KeyButMask::BUTTON1,
        same_screen: true,
    };
    conn.send_event(
        false,
        xid,
        EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
        release,
    )
    .map_err(|e| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("X11 drag end failed: {e}"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    let _ = conn.flush();
    Ok(())
}

fn char_to_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => XK_RETURN,
        '\t' => XK_TAB,
        other => {
            let code = other as u32;
            if (0x20..=0xff).contains(&code) {
                code
            } else {
                0x0100_0000 + code
            }
        }
    }
}

fn named_key_to_keysym(name: &str) -> Option<u32> {
    let low = name.trim().to_ascii_lowercase();
    let sym = match low.as_str() {
        "return" | "enter" => XK_RETURN,
        "tab" => XK_TAB,
        "escape" | "esc" => XK_ESCAPE,
        "space" | " " => XK_SPACE,
        "backspace" | "back" => XK_BACKSPACE,
        "delete" | "del" => XK_DELETE,
        "insert" | "ins" => XK_INSERT,
        "home" => XK_HOME,
        "end" => XK_END,
        "pageup" | "pgup" | "page_up" => XK_PAGE_UP,
        "pagedown" | "pgdn" | "page_down" => XK_PAGE_DOWN,
        "up" | "arrowup" => XK_UP,
        "down" | "arrowdown" => XK_DOWN,
        "left" | "arrowleft" => XK_LEFT,
        "right" | "arrowright" => XK_RIGHT,
        "capslock" => XK_CAPS_LOCK,
        "shift" => XK_SHIFT_L,
        "ctrl" | "control" => XK_CONTROL_L,
        "alt" | "option" => XK_ALT_L,
        "cmd" | "command" | "meta" | "super" | "win" => XK_SUPER_L,
        _ => {
            if let Some(rest) = low.strip_prefix('f') {
                if let Ok(n) = rest.parse::<u32>() {
                    if (1..=35).contains(&n) {
                        return Some(XK_F1 + n - 1);
                    }
                }
            }
            let mut chars = name.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) => Some(char_to_keysym(c)),
                _ => None,
            };
        }
    };
    Some(sym)
}

fn lookup_keycode(mapping: &GetKeyboardMappingReply, keysym: u32) -> Option<(u8, bool)> {
    let per = usize::from(mapping.keysyms_per_keycode);
    if per == 0 {
        return None;
    }
    for (idx, syms) in mapping.keysyms.chunks(per).enumerate() {
        if syms.first() == Some(&keysym) {
            return Some(((8 + idx) as u8, false));
        }
        if per > 1 && syms.get(1) == Some(&keysym) {
            return Some(((8 + idx) as u8, true));
        }
    }
    None
}

fn send_x11_key_event(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    keycode: u8,
    state: KeyButMask,
    press: bool,
) -> Result<(), BackgroundRefusal> {
    let ev = KeyPressEvent {
        response_type: if press {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        },
        detail: keycode,
        sequence: 0,
        time: CURRENT_TIME,
        root,
        event: xid,
        child: NONE,
        root_x: 0,
        root_y: 0,
        event_x: 0,
        event_y: 0,
        state,
        same_screen: true,
    };
    let mask = if press {
        EventMask::KEY_PRESS
    } else {
        EventMask::KEY_RELEASE
    };
    conn.send_event(false, xid, mask, ev)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 XSendEvent key failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;
    Ok(())
}

fn send_x11_type_text(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    text: &str,
) -> Result<usize, BackgroundRefusal> {
    let mapping = conn
        .get_keyboard_mapping(8, 248)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 get_keyboard_mapping request failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .reply()
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 get_keyboard_mapping reply failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;

    let mut chars = text.chars().peekable();
    let mut sent = 0usize;
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            let _ = chars.next();
        }
        let keysym = char_to_keysym(ch);
        let Some((keycode, needs_shift)) = lookup_keycode(&mapping, keysym) else {
            return Err(BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!(
                    "character '{ch}' (keysym 0x{keysym:x}) is not mapped in the current X11 keymap; \
                     prefer AT-SPI2 EditableText or retry with delivery='foreground'"
                ),
                recommended_escalation: Some("foreground".to_string()),
            });
        };
        let state = if needs_shift {
            KeyButMask::SHIFT
        } else {
            KeyButMask::from(0u16)
        };
        send_x11_key_event(conn, root, xid, keycode, state, true)?;
        send_x11_key_event(conn, root, xid, keycode, state, false)?;
        sent += 1;
        if sent % 32 == 0 {
            let _ = conn.flush();
            let _ = conn.get_input_focus().ok().and_then(|c| c.reply().ok());
        }
    }
    let _ = conn.flush();
    Ok(sent)
}

fn send_x11_key(
    conn: &RustConnection,
    root: Window,
    xid: Window,
    key: &str,
    modifiers: &[String],
) -> Result<(), BackgroundRefusal> {
    let mapping = conn
        .get_keyboard_mapping(8, 248)
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 get_keyboard_mapping failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?
        .reply()
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("X11 get_keyboard_mapping reply failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;

    let keysym = named_key_to_keysym(key).ok_or_else(|| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("unsupported X11 key name '{key}'"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    let (keycode, key_shift) = lookup_keycode(&mapping, keysym).ok_or_else(|| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("X11 key '{key}' (keysym 0x{keysym:x}) is not in the current keymap"),
        recommended_escalation: Some("foreground".to_string()),
    })?;

    let mut mod_codes: Vec<(u8, u16)> = Vec::new();
    for m in modifiers {
        if let Some(msym) = named_key_to_keysym(m) {
            if let Some((mc, _)) = lookup_keycode(&mapping, msym) {
                let mask = u16::from(modifiers_state_mask(std::slice::from_ref(m)));
                mod_codes.push((mc, mask));
            }
        }
    }
    if key_shift && !mod_codes.iter().any(|(_, m)| (*m & u16::from(KeyButMask::SHIFT)) != 0) {
        if let Some((sc, _)) = lookup_keycode(&mapping, XK_SHIFT_L) {
            mod_codes.push((sc, u16::from(KeyButMask::SHIFT)));
        }
    }

    let mut state_bits = 0u16;
    let mut pressed_mods: Vec<(u8, u16)> = Vec::with_capacity(mod_codes.len());
    for &(mc, mask) in &mod_codes {
        if let Err(err) =
            send_x11_key_event(conn, root, xid, mc, KeyButMask::from(state_bits), true)
        {
            for &(rmc, rmask) in pressed_mods.iter().rev() {
                let _ = send_x11_key_event(conn, root, xid, rmc, KeyButMask::from(state_bits), false);
                state_bits &= !rmask;
            }
            let _ = conn.flush();
            return Err(err);
        }
        pressed_mods.push((mc, mask));
        state_bits |= mask;
    }
    let full_state = KeyButMask::from(state_bits);
    let key_res = (|| -> Result<(), BackgroundRefusal> {
        send_x11_key_event(conn, root, xid, keycode, full_state, true)?;
        let _ = conn.flush();
        sleep(Duration::from_millis(KEY_HOLD_MS));
        send_x11_key_event(conn, root, xid, keycode, full_state, false)?;
        Ok(())
    })();
    for &(mc, mask) in pressed_mods.iter().rev() {
        let _ = send_x11_key_event(conn, root, xid, mc, KeyButMask::from(state_bits), false);
        state_bits &= !mask;
    }
    let _ = conn.flush();
    key_res
}

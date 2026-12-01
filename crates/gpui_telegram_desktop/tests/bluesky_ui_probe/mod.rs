//! Modular `bluesky-desktop-ui-v1` Desktop UI Probe Builder (`M5` Core + `M6` Extension Hook).
//!
//! ZERO `Application::headless().run(...)` calls! Every field is computed live from
//! `gpui_telegram_desktop::views::community::*`, `openbot_shell_layout::*`, and `atproto_core::richtext::*`
//! inside `std::panic::catch_unwind` to count live panics and verify byte-for-byte dual-run replay determinism.
//!
//! ## M6 Extension Guide
//! To plug in `BSKY-F26`..`BSKY-F30` secondary screens in Milestone M6:
//! 1. Create `tests/bluesky_ui_probe/m6_secondary.rs` exporting
//!    `pub fn populate_m6_secondary(sections: &mut Map<String, Value>, scenarios: &mut Map<String, Value>, panics: &mut u64)`.
//! 2. Uncomment `pub mod m6_secondary;` below and invoke `m6_secondary::populate_m6_secondary(&mut root, &mut scenarios, &mut panics);`
//!    right after `m5_core::populate_m5_core(...)` inside `build_probe_single_pass()`.

pub mod m5_core;

use serde_json::{json, Map, Value};

/// Runs a single live pass of all probe builders without setting `replay_deterministic`.
/// Callers run this twice and compare serialized JSON to compute `replay_deterministic` live.
pub fn build_probe_single_pass() -> Value {
    let mut root = Map::new();
    let mut scenarios = Map::new();
    let mut panics: u64 = 0;

    m5_core::populate_m5_core(&mut root, &mut scenarios, &mut panics);
    // M6 hook: call `m6_secondary::populate_m6_secondary(&mut root, &mut scenarios, &mut panics);` here.

    let mut envelope = Map::new();
    envelope.insert("schema_version".to_string(), json!(1));
    envelope.insert("suite".to_string(), json!("bluesky-desktop-ui-v1"));
    envelope.insert("panics".to_string(), json!(panics));
    for (k, v) in root {
        envelope.insert(k, v);
    }
    envelope.insert("scenarios".to_string(), Value::Object(scenarios));
    Value::Object(envelope)
}

/// Builds the full `bluesky-desktop-ui-v1` probe JSON, computing `replay_deterministic`
/// live by executing two independent passes and asserting byte-for-byte equality.
pub fn build_bluesky_ui_probe_json() -> Value {
    let mut pass_a = build_probe_single_pass();
    let pass_b = build_probe_single_pass();
    let s_a = serde_json::to_string(&pass_a).expect("serialize bluesky probe pass A");
    let s_b = serde_json::to_string(&pass_b).expect("serialize bluesky probe pass B");
    let replay_deterministic = s_a == s_b;
    if let Some(obj) = pass_a.as_object_mut() {
        obj.insert("replay_deterministic".to_string(), json!(replay_deterministic));
    }
    pass_a
}

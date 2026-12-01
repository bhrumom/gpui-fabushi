//! Modular `bluesky-desktop-ui-v1` Desktop UI Probe Builder (`M5` Core + `M6` Secondary Screens).
//!
//! ZERO `Application::headless().run(...)` calls! Every field is computed live from
//! `gpui_telegram_desktop::views::community::*`, `openbot_shell_layout::*`, and `atproto_core::richtext::*`
//! inside `std::panic::catch_unwind` to count live panics and verify byte-for-byte dual-run replay determinism.

pub mod m5_core;
pub mod m6_screens;

use serde_json::{json, Map, Value};

/// Runs a single live pass of all probe builders without setting `replay_deterministic`.
/// Callers run this twice and compare serialized JSON to compute `replay_deterministic` live.
pub fn build_probe_single_pass() -> Value {
    let mut root = Map::new();
    let mut scenarios = Map::new();
    let mut panics: u64 = 0;

    m5_core::populate_m5_core(&mut root, &mut scenarios, &mut panics);
    m6_screens::populate_m6_sections(&mut root, &mut panics);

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

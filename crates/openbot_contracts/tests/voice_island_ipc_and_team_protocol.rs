//! Lean CI smoke tests for `openbot_contracts` voice and dynamic island contracts.

use openbot_contracts::dynamic_island::DynamicIslandMode;
use openbot_contracts::voice::default_voice_settings;

#[test]
fn voice_and_dynamic_island_smoke() {
    let settings = default_voice_settings("en");
    assert!(!settings.language.is_empty());
    assert_ne!(
        serde_json::to_string(&DynamicIslandMode::Idle).expect("serialize"),
        ""
    );
}

//! Lean CI smoke tests for `openbot_contracts` avatar and provider descriptors.

use openbot_contracts::avatar::{AvatarHue, bloub_avatar_profile, fnv1a_utf16_32};
use openbot_contracts::providers::AGENT_PROVIDERS;

#[test]
fn avatar_and_providers_smoke() {
    assert!(!AGENT_PROVIDERS.is_empty());
    let profile = bloub_avatar_profile("fabushi-agent", Some(AvatarHue::Blue), None);
    assert!(!profile.color.is_empty());
    assert_eq!(fnv1a_utf16_32("fabushi"), fnv1a_utf16_32("fabushi"));
}

//! Lean CI smoke tests for `openbot_contracts` tags, mentions, and channels.

use openbot_contracts::mentions::fold_mention_text;
use openbot_contracts::tags::EVERYONE_MENTION;

#[test]
fn tags_mentions_and_channels_smoke() {
    assert_eq!(EVERYONE_MENTION, "@everyone");
    assert_eq!(fold_mention_text("Fabushi"), "fabushi");
}

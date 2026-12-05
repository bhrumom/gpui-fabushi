//! Lean CI smoke tests for `openbot_contracts` conversation, queue, and UI block types.

use openbot_contracts::limits::INPUT_LIMITS;
use openbot_contracts::queue::QUEUE_EDIT_HOLD_MS;
use openbot_contracts::ui_blocks::UI_BLOCK_LIMITS;

#[test]
fn conversation_queue_and_ui_blocks_smoke() {
    assert!(INPUT_LIMITS.agents > 0);
    assert!(QUEUE_EDIT_HOLD_MS > 0);
    assert!(UI_BLOCK_LIMITS.spec_json > 0);
}

//! Fabushi Community E2E — Bot Loop Guard Self-Trigger & Hop Limit Boundaries.

use gpui_telegram_community::{BotGuardRejection, BotLoopGuard};
use gpui_telegram_proto::ActorKind;

#[test]
fn community_bot_loop_guard_blocks_self_trigger_and_caps_hops() {
    let guard = BotLoopGuard::new(2, 0);
    assert_eq!(guard.max_hops(), 2);
    assert_eq!(
        guard.try_acquire_turn("t1", "bot-1", "bot-1", ActorKind::Bot, false, 1_000),
        Err(BotGuardRejection::SelfTriggerBlocked)
    );
    assert!(
        guard
            .try_acquire_turn("t1", "bot-1", "bot-2", ActorKind::Bot, false, 1_000)
            .is_ok()
    );
    assert!(
        guard
            .try_acquire_turn("t1", "bot-2", "bot-1", ActorKind::Bot, false, 2_000)
            .is_ok()
    );
    assert!(
        guard
            .try_acquire_turn("t1", "bot-1", "bot-2", ActorKind::Bot, false, 3_000)
            .is_err()
    );
    guard.reset_on_human_turn("t1");
    assert_eq!(guard.current_hops("t1"), 0);
}

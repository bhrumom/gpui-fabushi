//! Fabushi Browser E2E — Browser Control Gate State Transitions.

use bot_browser::{BrowserControlGate, BrowserControlMode};

#[test]
fn browser_control_gate_transitions_cleanly() {
    let gate = BrowserControlGate::new();
    assert_eq!(gate.mode(), BrowserControlMode::Idle);
    gate.request_takeover("manual login");
    assert!(matches!(
        gate.mode(),
        BrowserControlMode::WaitingForTakeover { .. }
    ));
    assert!(!gate.user_resume_ai_checked());
    assert_eq!(gate.mode(), BrowserControlMode::Idle);
}

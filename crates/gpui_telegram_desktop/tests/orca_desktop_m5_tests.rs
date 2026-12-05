//! Unified Fabushi desktop navigation & Browser Design Mode verification (CI target `orca_desktop_m5_tests`).

use gpui_telegram_desktop::views::browser::design_mode::{
    DesignHandoffTarget, DesignModePanelState,
};
use gpui_telegram_desktop::views::nav_rail::{NAV_RAIL_WIDTH, NavDestination, NavRail};

#[test]
fn fabushi_unified_nav_rail_preserves_r5_and_localized_labels() {
    assert!((NAV_RAIL_WIDTH - 52.0).abs() < f32::EPSILON);
    let rail = NavRail::new();
    assert!(rail.items.iter().any(|i| i.destination == NavDestination::OrcaBots));
    assert!(rail.items.iter().any(|i| i.destination == NavDestination::OrcaIde));
    assert_eq!(NavDestination::OrcaBots.localized_label("en"), "Fabushi Agents");
    assert_eq!(NavDestination::OrcaIde.localized_label("en"), "Fabushi Workspace");
    assert_eq!(NavDestination::OrcaBots.localized_label("zh-CN"), "Fabushi 智能体");
    assert_eq!(NavDestination::OrcaIde.localized_label("zh-CN"), "Fabushi 工作台");
}

#[test]
fn browser_design_mode_panel_state_defaults_cleanly() {
    let state = DesignModePanelState::default();
    assert!(!state.enabled);
    let _target = DesignHandoffTarget::ActiveChat;
}

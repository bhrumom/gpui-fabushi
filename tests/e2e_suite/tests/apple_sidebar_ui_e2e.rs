//! Fabushi Sidebar UI E2E — R5 Layout Constants Invariant Check.

use fabushi_desktop::views::apple_sidebar::OPENBOT_PAGE_RAIL_WIDTH;
use fabushi_desktop::views::chat_sidebar::{DEFAULT_WIDTH, ROW_HEIGHT};
use fabushi_desktop::views::context_inspector::DRAWER_WIDTH;
use fabushi_desktop::views::nav_rail::NAV_RAIL_WIDTH;

#[test]
fn fabushi_desktop_layout_contracts_preserved() {
    assert_eq!(NAV_RAIL_WIDTH, 52.0);
    assert_eq!(OPENBOT_PAGE_RAIL_WIDTH, 52.0);
    assert_eq!(DEFAULT_WIDTH, 288.0);
    assert_eq!(ROW_HEIGHT, 62.0);
    assert_eq!(DRAWER_WIDTH, 320.0);
}

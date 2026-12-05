//! Fabushi Creations & Sidebar E2E — PNG Media Helper & Temp Dir Isolation.

use e2e_suite::common::{create_test_png, new_test_dir};

#[test]
fn fabushi_e2e_media_and_temp_dir_boundaries() {
    let png = create_test_png(12, 34, 56, 255);
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let dir = new_test_dir("sidebar_t2");
    assert!(dir.path().exists());
}

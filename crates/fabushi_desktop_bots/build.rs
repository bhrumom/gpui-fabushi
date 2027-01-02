fn main() {
    println!("cargo:rerun-if-changed=native/macos_scene_deck.m");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        #[cfg(target_os = "macos")]
        {
            cc::Build::new()
                .file("native/macos_scene_deck.m")
                .flag("-fobjc-arc")
                .flag("-Wno-deprecated-declarations")
                .compile("fabushi_desktop_bots_macos");

            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=ImageIO");
            println!("cargo:rustc-link-lib=framework=QuartzCore");
            println!("cargo:rustc-link-lib=framework=WebKit");
        }
    }
}

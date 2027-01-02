fn main() {
    println!("cargo:rerun-if-changed=native/macos_clipboard.m");
    println!("cargo:rerun-if-changed=native/macos_microphone.m");
    println!("cargo:rerun-if-changed=native/macos_speech.m");
    println!("cargo:rerun-if-changed=native/macos_fworld_engine.m");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        #[cfg(target_os = "macos")]
        {
            cc::Build::new()
                .file("native/macos_clipboard.m")
                .file("native/macos_microphone.m")
                .file("native/macos_speech.m")
                .file("native/macos_fworld_engine.m")
                .flag("-fobjc-arc")
                .flag("-Wno-deprecated-declarations")
                .compile("fabushi_macos_permission_hud");

            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=AVFoundation");
            println!("cargo:rustc-link-lib=framework=Speech");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=CoreVideo");
            println!("cargo:rustc-link-lib=framework=IOSurface");
            println!("cargo:rustc-link-lib=framework=Metal");
            println!("cargo:rustc-link-lib=framework=QuartzCore");
        }
    }
}

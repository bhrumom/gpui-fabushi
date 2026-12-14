fn main() {
    println!("cargo:rerun-if-changed=native/macos_permission_hud.m");
    println!("cargo:rerun-if-changed=native/macos_clipboard.m");
    println!("cargo:rerun-if-changed=native/macos_passkey_bridge.m");
    println!("cargo:rerun-if-changed=native/macos_microphone.m");
    println!("cargo:rerun-if-changed=native/macos_speech.m");
    println!("cargo:rerun-if-changed=native/macos_global_hotkey.m");
    println!("cargo:rerun-if-changed=native/macos_keep_awake.m");
    println!("cargo:rerun-if-changed=native/macos_scene_deck.m");
    println!("cargo:rerun-if-changed=native/macos_file_dialog.m");
    println!("cargo:rerun-if-changed=native/macos_native_3d_engine.m");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        #[cfg(target_os = "macos")]
        {
            cc::Build::new()
                .file("native/macos_permission_hud.m")
                .file("native/macos_clipboard.m")
                .file("native/macos_passkey_bridge.m")
                .file("native/macos_microphone.m")
                .file("native/macos_speech.m")
                .file("native/macos_global_hotkey.m")
                .file("native/macos_keep_awake.m")
                .file("native/macos_scene_deck.m")
                .file("native/macos_file_dialog.m")
                .file("native/macos_native_3d_engine.m")
                .flag("-fobjc-arc")
                .flag("-Wno-deprecated-declarations")
                .compile("fabushi_macos_permission_hud");

            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=AVFoundation");
            println!("cargo:rustc-link-lib=framework=CoreMedia");
            println!("cargo:rustc-link-lib=framework=CoreVideo");
            println!("cargo:rustc-link-lib=framework=IOSurface");
            println!("cargo:rustc-link-lib=framework=Metal");
            println!("cargo:rustc-link-lib=framework=Speech");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=ImageIO");
            println!("cargo:rustc-link-lib=framework=QuartzCore");
            println!("cargo:rustc-link-lib=framework=WebKit");
            println!("cargo:rustc-link-lib=framework=AuthenticationServices");
            println!("cargo:rustc-link-lib=framework=LocalAuthentication");
            println!("cargo:rustc-link-lib=framework=Security");
            println!("cargo:rustc-link-lib=framework=Carbon");
            println!("cargo:rustc-link-lib=framework=IOKit");
            println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
        }
    }
}

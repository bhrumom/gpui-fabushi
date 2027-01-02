fn main() {
    println!("cargo:rerun-if-changed=native/macos_permission_hud.m");
    println!("cargo:rerun-if-changed=native/macos_passkey_bridge.m");
    println!("cargo:rerun-if-changed=native/macos_global_hotkey.m");
    println!("cargo:rerun-if-changed=native/macos_keep_awake.m");
    println!("cargo:rerun-if-changed=native/macos_file_dialog.m");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        #[cfg(target_os = "macos")]
        {
            cc::Build::new()
                .file("native/macos_permission_hud.m")
                .file("native/macos_passkey_bridge.m")
                .file("native/macos_global_hotkey.m")
                .file("native/macos_keep_awake.m")
                .file("native/macos_file_dialog.m")
                .flag("-fobjc-arc")
                .flag("-Wno-deprecated-declarations")
                .compile("fabushi_desktop_ui_macos");

            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=Foundation");
            println!("cargo:rustc-link-lib=framework=CoreGraphics");
            println!("cargo:rustc-link-lib=framework=QuartzCore");
            println!("cargo:rustc-link-lib=framework=AuthenticationServices");
            println!("cargo:rustc-link-lib=framework=LocalAuthentication");
            println!("cargo:rustc-link-lib=framework=Security");
            println!("cargo:rustc-link-lib=framework=Carbon");
            println!("cargo:rustc-link-lib=framework=IOKit");
            println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
        }
    }
}

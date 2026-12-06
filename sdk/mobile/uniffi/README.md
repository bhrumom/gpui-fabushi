# Fabushi Mobile Core UniFFI Contract (`fabushi_app_core.udl`)

This directory defines the canonical UniFFI boundary shared between:

- **Rust Layer 1 Kernel**: `crates/fabushi_harness/src/apps/mobile_ffi.rs` (`FabushiMobileAppCore`)
- **iOS Native Host SDK**: `sdk/mobile/ios/` (`FabushiAppHost`, SwiftUI + `WKWebView` + `WKURLSchemeHandler`)
- **Android Native Host SDK**: `sdk/mobile/android/` (`com.fabushi.apphost`, Kotlin/Jetpack Compose + `WebViewAssetLoader`)

## Generating Bindings

```bash
# Swift (iOS XCFramework)
uniffi-bindgen generate sdk/mobile/uniffi/fabushi_app_core.udl \
  --language swift \
  --out-dir sdk/mobile/ios/Generated

# Kotlin (Android JNI + JNA)
uniffi-bindgen generate sdk/mobile/uniffi/fabushi_app_core.udl \
  --language kotlin \
  --out-dir sdk/mobile/android/src/main/kotlin
```

## App Store Guideline 3.3.2 & Security Properties

- **Zero JIT**: Portable `.fapp` logic executes inside the bounded, non-JIT Rust Core sandbox; L2 web assets execute exclusively inside platform-provided `WKWebView` (iOS) and `WebView` (Android).
- **Zero-Trust Offline Assets**: Every `fabushi-app://<app_id>/<rel_path>` request is resolved and SHA-256 verified by `resolve_asset()` inside Rust Core and served directly into memory with strict `Content-Security-Policy` and `X-Content-Type-Options: nosniff`.
- **Fail-Closed Permission Diff Gate**: Upgrades adding new capabilities, network hosts, or downgrading `trustTier` fail with `PermissionDiffRequired` until explicitly re-submitted with `approved_diff = true`.

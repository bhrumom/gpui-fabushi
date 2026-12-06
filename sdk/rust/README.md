# Fabushi Rust App SDK (`fabushi_app_sdk` v1.0.0)

Official zero-bloat Rust SDK for building cross-platform installable Fabushi Mini-Apps (`.fapp`) targeting Desktop (GPUI), Native Mobile (iOS SwiftUI + Android Compose via UniFFI), Web, and Chrome Extension hosts.

## Features

- **`manifest` (`fabushi.app/v1`)**: Typed `camelCase` manifest structs, fluent `ManifestBuilder`, strict validator (reverse-DNS ID, slug, SemVer, canonical deny-by-default capabilities), and `compute_permission_diff` (Permission Diff Gate).
- **`bridge` (`fabushi.host.v1`)**: JSON-RPC request/response/event codecs, all 13 canonical error codes (`-32600`..`-32603`, `-32001`..`-32009`), capability negotiation & graceful fallback helpers, and typed RPC builders (`storage.local`, `storage.sync`, `vault`, `net.fetch`, `ui`, `chat`, `ai`, `workflow`).
- **`ui` (L1 Declarative UI)**: Fluent `UiSchemaBuilder` producing `MiniAppUiSchema` trees rendered natively on GPUI, SwiftUI, Jetpack Compose, and Chrome Extension.
- **`wasm_abi`**: Portable `FabushiWasmApp` trait, zero-unsafe `WasmAppRouter` for testing and host execution, and `export_fabushi_wasm_app!` macro for `wasm32-unknown-unknown` `cdylib` modules (`logic/plugin.wasm`).

## Quick Start

```rust
use fabushi_app_sdk::prelude::*;

let manifest = ManifestBuilder::new("com.example.zen-counter", "zen-counter", "Zen Counter", "1.0.0")
    .description("Offline-first mindfulness counter")
    .author("Example Dev", Some("https://example.com"))
    .trust_tier(TrustTier::Community)
    .require_capability("storage.local")
    .require_capability("ai.tools")
    .optional_capability("storage.sync")
    .build_validated()
    .expect("valid fabushi.app/v1 manifest");
```

Run the bundled example and test suite:

```bash
cargo test --manifest-path sdk/rust/Cargo.toml
cargo run --manifest-path sdk/rust/Cargo.toml --example hello_merit
```

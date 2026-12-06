# `@fabushi/app-sdk`

Zero-dependency TypeScript SDK and Node.js CLI for building, signing, verifying, and simulating **Fabushi Installable Mini-Apps (`.fapp`)**.

## Features

- **`fabushi.app/v1` Manifest (`./manifest`)**: Complete TypeScript types, strict runtime validator, SemVer capability negotiation, localization resolver, and **Permission Diff Gate** (`computePermissionDiff`) to prevent silent privilege escalation on upgrades.
- **`fabushi.host.v1` Bridge (`./bridge`)**: `FabushiHostClient` with auto-detected transports across iOS `WKWebView` (`webkit.messageHandlers.fabushiHost`), Android `WebView` (`window.FabushiNativeBridge`), Desktop/Extension iframes (`postMessage`), and Web Workers, plus graceful capability degradation (`withCapability`), Local-First `storage.local`/`storage.sync`, WebMCP `ai.registerTools`, and a backward-compatible `window.Telegram.WebApp` shim (`installTelegramWebAppShim`).
- **L1 Declarative UI (`./ui-schema`)**: Typed `MiniAppUiSchema` v2 fluent builder (`createUiSchema`) covering all 10 native widget kinds for GPUI Desktop, SwiftUI iOS, Jetpack Compose Android, and Chrome Extension Message Cards / Context Inspector panels.
- **Pure-Node `.fapp` Packager (`./packager` & `bin/cli.mjs`)**: Deterministic ZIP writer/reader with zip-slip/symlink/zip-bomb defenses, constant-time `integrity.sha256` verification, RFC 8032 Ed25519 signing (`signature.ed25519`), and a CSP-hardened loopback dev simulator (`dev-sim`).

## Quick Start (Node 22+)

```bash
# Run full test suite (no npm install required)
node --test tests/*.test.ts

# Scaffold, sign, pack, verify, and inspect a .fapp
node bin/cli.mjs init ./my-app --id com.example.my-app --name "My App"
node bin/cli.mjs keygen --out ./keys --key-id my-key
node bin/cli.mjs pack ./my-app --out ./dist/my-app.fapp --key ./keys/my-key.private.pem --key-id my-key
node bin/cli.mjs verify ./dist/my-app.fapp --pubkey "$(cat ./keys/my-key.public.hex)" --require-signature
node bin/cli.mjs inspect ./dist/my-app.fapp
node bin/cli.mjs dev-sim ./dist/my-app.fapp --port 4177
```

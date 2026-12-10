# Installing & Configuring Fabushi Browser v3 (`v2.41.0`)

## 1. Install Fabushi Desktop & `fabushi` CLI

1. Install **Fabushi Desktop** (`v2.41.0` or later) for macOS, Windows, or Linux.
2. Ensure the `fabushi` CLI binary is available on your shell `PATH`.
3. Verify the CLI, embedded Layer-2 guide, and Code-Mode runner:

```bash
fabushi browser skill
fabushi browser status --json
fabushi browser js <<'EOF'
console.log("fabushi-browser ready");
EOF
```

## 2. Install or Refresh the Local Agent Skill

To install this thin Layer-1 Skill into `~/.agents/skills/fabushi-browser/` (or your agent's skill directory):

```bash
fabushi browser install-skill
```

- Re-running `fabushi browser install-skill` after upgrading Fabushi automatically updates unmodified managed files.
- If you have customized `SKILL.md` or references locally, `fabushi` refuses to overwrite them unless you explicitly pass `--force`.
- To install into a custom directory (such as a project-local `.agents/skills/fabushi-browser`), pass `--dir <PATH>`.

### Multi-Host Plugin Distribution (10 Agent Hosts)

`sdk/fabushi-browser-skill/` packages the canonical `fabushi-browser` Skill for all 10 agent hosts:
**Claude Code**, **Codex**, **Cursor**, **GitHub Copilot**, **Grok Build**, **WorkBuddy**, **QwenWork Desktop**, **OpenCode** (`@fabushi/opencode-plugin`), **DeepSeek Harness** (`@fabushi/dsh-plugin`), and **Pi** (`@fabushi/pi-plugin`).

Repository-root marketplaces also expose `fabushi-browser` directly from Git:
- `.claude-plugin/marketplace.json` (Claude Code, GitHub Copilot CLI, WorkBuddy)
- `.agents/plugins/marketplace.json` (Codex)
- `.cursor-plugin/marketplace.json` (Cursor)

## 3. MCP Server Integration

Fabushi Server exposes canonical browser tools over the official MCP endpoint (`/api/v1/fabushi/mcp`):
- `fabushi_browser_status`
- `fabushi_browser_spaces`
- `fabushi_browser_tabs`
- `fabushi_browser_snapshot`
- `fabushi_browser_run`
- `fabushi_browser_js`
- `fabushi_browser_emergency_stop`

## 4. Optional: Connect Your Chrome Browser (MV3 Extension v2.41.0)

Fabushi Browser v3 works out of the box with its built-in **CEF** browser engine, isolated **Agent TaskSpaces**, and cross-platform browser profile login import. If you also want Fabushi to collaborate on explicitly shared tabs in your existing Chrome/Chromium profile:

1. Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select `sdk/fabushi-browser-extension`.
2. Register the `com.fabushi.extension_host` Native Messaging host manifest so the extension automatically discovers `~/.fabushi/extension_bridge.json` (mode `0600`) and authenticates over `ws://127.0.0.1:<port>/v1/fabushi/ext` with WebCrypto `HMAC-SHA256` (zero query-string tokens):
   - **macOS**: `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.fabushi.extension_host.json`
   - **Linux**: `~/.config/google-chrome/NativeMessagingHosts/com.fabushi.extension_host.json`
   - **Windows**: Registry key `HKCU\Software\Google\Chrome\NativeMessagingHosts\com.fabushi.extension_host`
3. Alternatively, open the Fabushi Chrome extension popup, expand **Manual Loopback / Relay Pairing**, and paste the `ws_url` and `session_secret` from `~/.fabushi/extension_bridge.json`.
4. Toggle **Share Browser Tabs** on to share sanitized public `http:`/`https:` tabs. Optionally click **Enable Debugger** in the popup to grant optional `"debugger"` permission for `isTrusted` CDP input, non-disruptive background screenshots (never steals tab focus), native JS dialog handling, and `Accessibility.getFullAXTree` enrichment.

## 5. Canonical Environment & Runtime IPC Paths

| Setting | Canonical Variable / Path |
|---|---|
| Config root | `~/.fabushi/` (`FABUSHI_HOME` / `FABUSHI_CONFIG_DIR`) |
| Local IPC socket (macOS) | `~/Library/Application Support/Fabushi/run/ipc.sock` (`FABUSHI_IPC_SOCKET`) |
| Local IPC socket (Linux) | `${XDG_RUNTIME_DIR:-/tmp}/fabushi/ipc.sock` (`FABUSHI_IPC_SOCKET`) |
| Local IPC pipe (Windows) | `\\.\pipe\fabushi-ipc` (`FABUSHI_IPC_SOCKET`) |
| Server base URL | `FABUSHI_SERVER_URL` (canonical prefix `/api/v1/fabushi/*`) |
| Auth token | `FABUSHI_TOKEN` (or `fabushi auth login`) |
| Extension loopback discovery | `~/.fabushi/extension_bridge.json` (`0600`, zero query tokens) |

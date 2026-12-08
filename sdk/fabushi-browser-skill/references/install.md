# Installing & Configuring Fabushi Browser v2 (`v2.20.0`)

## 1. Install Fabushi Desktop & `fabushi` CLI

1. Install **Fabushi Desktop** (`v2.20.0` or later) for macOS, Windows, or Linux.
2. Ensure the `fabushi` CLI binary is available on your shell `PATH`.
3. Verify the CLI and embedded Layer-2 guide:

```bash
fabushi browser skill
fabushi browser status --json
```

## 2. Install or Refresh the Local Agent Skill

To install this thin Layer-1 Skill into `~/.agents/skills/fabushi-browser/` (for Claude Code, Codex, Cursor, or standalone agents):

```bash
fabushi browser install-skill
```

- Re-running `fabushi browser install-skill` after upgrading Fabushi automatically updates unmodified managed files.
- If you have customized `SKILL.md` or references locally, `fabushi` refuses to overwrite them unless you explicitly pass `--force`.
- To install into a custom directory (such as a project-local `.agents/skills/fabushi-browser`), pass `--dir <PATH>`.

## 3. Optional: Connect Your Chrome Browser (MV3 Extension)

Fabushi Browser v2 works out of the box with its built-in **CEF 156** browser engine and parallel **Agent TaskSpaces**. If you also want Fabushi to collaborate on explicitly shared tabs in your existing Chrome/Chromium profile:

1. Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select `sdk/fabushi-browser-extension`.
2. Register the `com.fabushi.extension_host` Native Messaging host manifest so the extension automatically discovers `~/.fabushi/extension_bridge.json` (mode `0600`) and authenticates over `ws://127.0.0.1:<port>/v1/fabushi/ext` with WebCrypto `HMAC-SHA256`:
   - **macOS**: `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.fabushi.extension_host.json`
   - **Linux**: `~/.config/google-chrome/NativeMessagingHosts/com.fabushi.extension_host.json`
   - **Windows**: Registry key `HKCU\Software\Google\Chrome\NativeMessagingHosts\com.fabushi.extension_host`
3. Alternatively, open the Fabushi Chrome extension popup, expand **Manual Loopback / Relay Pairing**, and paste the `ws_url` and `session_secret` from `~/.fabushi/extension_bridge.json`.
4. Toggle **Share Browser Tabs** on when you want to share sanitized public `http:`/`https:` tabs with Fabushi.

## 4. Environment & Config Paths

| Setting | Canonical Variable / Path |
|---|---|
| Config root | `~/.fabushi/` (`FABUSHI_HOME` / `FABUSHI_CONFIG_DIR`) |
| Local IPC socket / pipe | `~/.fabushi/fabushi.sock` / `\\.\pipe\fabushi-ipc` (`FABUSHI_IPC_SOCKET`) |
| Server base URL | `FABUSHI_SERVER_URL` (canonical prefix `/api/v1/fabushi/*`) |
| Auth token | `FABUSHI_TOKEN` (or `fabushi auth login`) |
| Extension loopback discovery | `~/.fabushi/extension_bridge.json` (`0600`, zero query tokens) |

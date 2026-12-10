# Fabushi Browser Cross-Host Agent Skill & 10-Host Plugin Distribution (`v2.41.0`)

This package distributes the **Two-Layer Version-Locked `fabushi-browser` Agent Skill** across **10 agent hosts** (7 ZIP plugin bundles + 3 npm plugin packages) plus repository-root marketplaces.

## Requirements

- macOS, Windows, or Linux with **Fabushi Desktop (`v2.41.0`+)** installed
- `fabushi` CLI available on the agent's `PATH`
- An agent host that can read Skills and execute local shell commands

## Why Two Layers?

1. **Layer 1 — Thin Entry Skill (`SKILL.md` + `references/`)**: Lightweight, stable across releases, packaged into all 10 host plugins or installed locally via `fabushi browser install-skill`. It instructs the agent to run `fabushi browser skill` before starting any browser task.
2. **Layer 2 — Embedded Binary Guide (`fabushi browser skill`)**: Compiled directly inside the `fabushi` CLI binary (`crates/gpui_telegram_cli/src/browser_cmd.rs`). It auto-detects the OS (`macos` / `windows` / `linux`), prints exact IPC socket paths, Code-Mode JS API (`fabushi browser js <<'EOF'`), round-end status line conventions, and guarantees **zero documentation drift**.

## Packaging (All 10 Agent Hosts)

Validate all 10 host manifests, adapters, synced Skill files, and repository-root marketplaces:

```bash
node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check
```

Build all 10 host artifacts (7 ZIPs + 3 `.tgz` npm packages):

```bash
node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target all --output ./dist/plugins
```

| Host | Target ID | Artifact | Contents |
|---|---|---|---|
| Claude Code | `claude-code` | `fabushi-browser-claude-code-v2.41.0.zip` | `.claude-plugin/plugin.json` + Agent Plugins `plugin.json` + Skill |
| Codex | `codex` | `fabushi-browser-codex-v2.41.0.zip` | `.codex-plugin/plugin.json` + root `.agents/plugins/marketplace.json` + Skill |
| Cursor | `cursor` | `fabushi-browser-cursor-v2.41.0.zip` | `.cursor-plugin/plugin.json` + Skill |
| GitHub Copilot | `github-copilot` | `fabushi-browser-github-copilot-v2.41.0.zip` | Agent Plugins 1.0 `plugin.json` + `.github/plugin/marketplace.json` + Skill |
| Grok Build | `grok-build` | `fabushi-browser-grok-build-v2.41.0.zip` | Agent Plugins `plugin.json` + `.claude-plugin/plugin.json` + Skill |
| WorkBuddy | `workbuddy` | `fabushi-browser-workbuddy-v2.41.0.zip` | `.codebuddy-plugin/marketplace.json` + `plugins/fabushi-browser/.codebuddy-plugin/plugin.json` + Skill |
| QwenWork Desktop | `qwenwork` | `fabushi-browser-qwenwork-v2.41.0.zip` | `.claude-plugin/plugin.json` expert kit + Skill |
| OpenCode | `opencode` | `fabushi-browser-opencode-v2.41.0.tgz` | `@fabushi/opencode-plugin` npm package (OpenCode 1 `server()` + OpenCode 2 `setup()`) |
| DeepSeek Harness | `deepseek-harness` | `fabushi-browser-deepseek-harness-v2.41.0.tgz` | `@fabushi/dsh-plugin` npm bundle (`cordis.patch.yml` + `dsh/src/index.js`) |
| Pi | `pi` | `fabushi-browser-pi-v2.41.0.tgz` | `@fabushi/pi-plugin` Pi package (`pi-package` keyword + `pi.skills`) |

## Repository Distribution

The repository root carries marketplace manifests pointing directly to `./sdk/fabushi-browser-skill`:

| File | Read by |
|---|---|
| `.claude-plugin/marketplace.json` | Claude Code, GitHub Copilot CLI, WorkBuddy |
| `.agents/plugins/marketplace.json` | Codex |
| `.cursor-plugin/marketplace.json` | Cursor |

## Installation

### Claude Code

Extract the Claude Code ZIP, then load its plugin directory or install from the repository marketplace:

```bash
claude --plugin-dir /absolute/path/to/fabushi-browser-claude-code
# or persistent repository marketplace install:
claude plugin marketplace add bhrumom/gpui-fabushi
claude plugin install fabushi-browser@fabushi-agent-skills
```

### Codex

Extract the Codex ZIP and add the extracted directory, or add the repository marketplace directly:

```bash
codex plugin marketplace add /absolute/path/to/fabushi-browser-codex
codex plugin add fabushi-browser@fabushi-browser-codex-local
# or from Git:
codex plugin marketplace add bhrumom/gpui-fabushi
codex plugin add fabushi-browser@fabushi-agent-skills
```

### Cursor

Extract the Cursor ZIP and load via Cursor CLI or Cursor Desktop (`~/.cursor/plugins/local/fabushi-browser`):

```bash
agent --plugin-dir /absolute/path/to/fabushi-browser-cursor
```

### GitHub Copilot

Extract the GitHub Copilot ZIP into a persistent directory and install via Copilot CLI marketplace:

```bash
copilot plugin marketplace add /absolute/path/to/fabushi-browser-github-copilot
copilot plugin install fabushi-browser@fabushi-browser-github-copilot-local
```

### Grok Build

Extract the Grok Build ZIP, validate, and install:

```bash
grok plugin validate /absolute/path/to/fabushi-browser-grok-build
grok plugin install /absolute/path/to/fabushi-browser-grok-build --trust
```

### WorkBuddy

Extract the WorkBuddy ZIP (marketplace root with `.codebuddy-plugin/marketplace.json`) into a persistent directory, open **添加市场**, enter the extracted directory path, select **fabushi-browser-workbuddy-local**, and install **fabushi-browser**.

### QwenWork Desktop

Upload the QwenWork ZIP directly through **扩展 → 专家套件 → + 添加 → 上传套件**, then click **安装**.

### OpenCode

Install `@fabushi/opencode-plugin` (supports both OpenCode 1 `server()` and OpenCode 2 `setup()`):

```bash
opencode plugin @fabushi/opencode-plugin -g
# or OpenCode 2:
opencode plugin add @fabushi/opencode-plugin
```

### DeepSeek Harness

Install `@fabushi/dsh-plugin` (`engines.dsh >= 0.2.0`):

```bash
dsh plugin --profile web add @fabushi/dsh-plugin
# or from local archive:
dsh plugin --profile web add /absolute/path/to/fabushi-browser-deepseek-harness-v2.41.0.tgz
```

### Pi

Install `@fabushi/pi-plugin`:

```bash
pi install npm:@fabushi/pi-plugin
# or from local archive:
pi install "npm:@fabushi/pi-plugin@file:/absolute/path/to/fabushi-browser-pi-v2.41.0.tgz"
```

## Verification

Run the validator and automated packaging test suite:

```bash
node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check
node --test sdk/fabushi-browser-skill/tests/plugins.test.mjs
```

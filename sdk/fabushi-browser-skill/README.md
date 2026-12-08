# Fabushi Browser Cross-Host Agent Skill & Plugin Distribution (`v2.20.0`)

This package distributes the **Two-Layer Version-Locked `fabushi-browser` Agent Skill** across **Claude Code**, **Codex**, **Cursor**, and any standard `~/.agents/skills/`-compatible coding agent.

## Why Two Layers?

1. **Layer 1 — Thin Entry Skill (`SKILL.md` + `references/`)**: Lightweight, stable across releases, packaged into host plugins or installed locally via `fabushi browser install-skill`. It instructs the agent to run `fabushi browser skill` before starting any browser task.
2. **Layer 2 — Embedded Binary Guide (`fabushi browser skill`)**: Compiled directly inside the `fabushi` CLI binary (`crates/gpui_telegram_cli/src/browser_cmd.rs`). It auto-detects the OS (`macos` / `windows` / `linux`), prints exact config/IPC/Native Messaging paths, and guarantees **zero documentation drift** between installed binary capabilities and agent instructions.

## Layout

```text
sdk/fabushi-browser-skill/
├── SKILL.md                                         # Thin Layer-1 Skill entry
├── references/
│   ├── install.md                                   # Cross-OS installation & MV3 pairing
│   └── security.md                                  # Host facts, HardStop, vault & SSRF rules
├── plugins/
│   ├── claude-code/.claude-plugin/plugin.json       # Claude Code plugin manifest
│   ├── codex/.codex-plugin/plugin.json              # Codex plugin manifest
│   └── cursor/.cursor-plugin/plugin.json            # Cursor plugin manifest
├── scripts/
│   └── package-plugins.mjs                          # Zero-dep validator & packager
└── README.md
```

## Validation & Packaging

Validate all manifests, `SKILL.md` frontmatter, references, and version alignment (`2.20.0`):

```bash
node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check
```

Build host-specific plugin bundles (for Claude Code, Codex, and Cursor):

```bash
node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target all --output ./dist/plugins
```

Install the local Skill directly via the Fabushi CLI (without clobbering user edits unless `--force`):

```bash
fabushi browser install-skill
```

#!/usr/bin/env node

/**
 * Zero-dependency validator & cross-host plugin packager for `sdk/fabushi-browser-skill/`.
 *
 * Usage:
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target all --output /tmp/fabushi-plugins
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target claude-code --output /tmp/out --no-zip
 */

import { spawnSync } from "node:child_process";
import { cp, mkdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const SKILL_ROOT = resolve(SCRIPT_DIR, "..");

const TARGETS = [
  {
    id: "claude-code",
    title: "Claude Code",
    manifestRel: "plugins/claude-code/.claude-plugin/plugin.json",
    bundleManifestRel: ".claude-plugin/plugin.json",
  },
  {
    id: "codex",
    title: "Codex",
    manifestRel: "plugins/codex/.codex-plugin/plugin.json",
    bundleManifestRel: ".codex-plugin/plugin.json",
  },
  {
    id: "cursor",
    title: "Cursor",
    manifestRel: "plugins/cursor/.cursor-plugin/plugin.json",
    bundleManifestRel: ".cursor-plugin/plugin.json",
  },
];

const SKILL_FILES = [
  "SKILL.md",
  "references/install.md",
  "references/security.md",
];

function usage() {
  return [
    "Usage:",
    "  node scripts/package-plugins.mjs --check",
    "  node scripts/package-plugins.mjs [--target claude-code|codex|cursor|all] [--output <dir>] [--no-zip]",
  ].join("\n");
}

function parseArgs(argv) {
  const opts = {
    check: false,
    target: "all",
    output: join(SKILL_ROOT, "dist"),
    zip: true,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      opts.check = true;
    } else if (arg === "--no-zip") {
      opts.zip = false;
    } else if (arg === "--help" || arg === "-h") {
      opts.help = true;
    } else if (arg === "--target") {
      const val = argv[i + 1];
      if (!val) throw new Error("--target requires a value (claude-code|codex|cursor|all)");
      opts.target = val;
      i += 1;
    } else if (arg === "--output") {
      const val = argv[i + 1];
      if (!val) throw new Error("--output requires a directory path");
      opts.output = resolve(val);
      i += 1;
    } else {
      throw new Error(`Unknown option: ${arg}\n${usage()}`);
    }
  }
  return opts;
}

async function assertFileExists(filePath) {
  const info = await stat(filePath).catch(() => null);
  if (!info || !info.isFile()) {
    throw new Error(`Missing required file: ${filePath}`);
  }
}

function parseSkillVersion(skillMd) {
  const nameMatch = /^name:\s*fabushi-browser\s*$/m.exec(skillMd);
  if (!nameMatch) {
    throw new Error("SKILL.md frontmatter missing 'name: fabushi-browser'");
  }
  const versionMatch = /^\s*version:\s*"([^"]+)"\s*$/m.exec(skillMd);
  if (!versionMatch) {
    throw new Error("SKILL.md frontmatter missing metadata.version");
  }
  if (!skillMd.includes("fabushi browser skill")) {
    throw new Error("SKILL.md must direct agents to run 'fabushi browser skill'");
  }
  if (!skillMd.includes("[fabushi-browser:skill] end of guide")) {
    throw new Error("SKILL.md must document '[fabushi-browser:skill] end of guide' truncation check");
  }
  return versionMatch[1];
}

async function validateSourceTree() {
  for (const rel of SKILL_FILES) {
    await assertFileExists(join(SKILL_ROOT, rel));
  }
  const skillMd = await readFile(join(SKILL_ROOT, "SKILL.md"), "utf8");
  const skillVersion = parseSkillVersion(skillMd);

  const manifests = new Map();
  for (const target of TARGETS) {
    const absPath = join(SKILL_ROOT, target.manifestRel);
    await assertFileExists(absPath);
    const raw = await readFile(absPath, "utf8");
    const parsed = JSON.parse(raw);
    if (parsed.name !== "fabushi-browser") {
      throw new Error(`${target.manifestRel}: expected name 'fabushi-browser', got '${parsed.name}'`);
    }
    if (parsed.version !== skillVersion) {
      throw new Error(
        `${target.manifestRel}: version mismatch (${parsed.version} != SKILL.md ${skillVersion})`
      );
    }
    if (parsed.skills !== "./skills/") {
      throw new Error(`${target.manifestRel}: expected skills './skills/', got '${parsed.skills}'`);
    }
    manifests.set(target.id, parsed);
  }
  return { skillVersion, manifests };
}

function tryCreateZip(stageDir, zipPath) {
  const res = spawnSync("zip", ["-rq", zipPath, "."], {
    cwd: stageDir,
    encoding: "utf8",
  });
  if (res.error && res.error.code === "ENOENT") {
    return { zipped: false, reason: "zip CLI not installed; staged directory only" };
  }
  if (res.status !== 0) {
    throw new Error(`zip failed for ${zipPath}: ${res.stderr || res.stdout}`);
  }
  return { zipped: true };
}

async function buildTarget(target, skillVersion, outputDir, createZip) {
  const bundleName = `fabushi-browser-${target.id}-v${skillVersion}`;
  const stageDir = join(outputDir, bundleName);
  await rm(stageDir, { recursive: true, force: true });
  await mkdir(join(stageDir, dirname(target.bundleManifestRel)), { recursive: true });
  await mkdir(join(stageDir, "skills", "fabushi-browser", "references"), { recursive: true });

  await cp(join(SKILL_ROOT, target.manifestRel), join(stageDir, target.bundleManifestRel));
  for (const rel of SKILL_FILES) {
    await cp(join(SKILL_ROOT, rel), join(stageDir, "skills", "fabushi-browser", rel));
  }
  await cp(join(SKILL_ROOT, "README.md"), join(stageDir, "README.md"));

  const meta = {
    target: target.id,
    title: target.title,
    version: skillVersion,
    stageDir,
    zipPath: null,
  };

  if (createZip) {
    const zipPath = join(outputDir, `${bundleName}.zip`);
    await rm(zipPath, { force: true });
    const zipRes = tryCreateZip(stageDir, zipPath);
    if (zipRes.zipped) {
      meta.zipPath = zipPath;
    } else {
      meta.zipSkipped = zipRes.reason;
    }
  }
  return meta;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(usage());
    return;
  }

  const { skillVersion } = await validateSourceTree();
  if (opts.check) {
    console.log(
      JSON.stringify(
        {
          ok: true,
          skill: "fabushi-browser",
          version: skillVersion,
          targets: TARGETS.map((t) => t.id),
        },
        null,
        2
      )
    );
    return;
  }

  const selected =
    opts.target === "all"
      ? TARGETS
      : TARGETS.filter((t) => t.id === opts.target);
  if (selected.length === 0) {
    throw new Error(`Unknown --target '${opts.target}' (expected claude-code|codex|cursor|all)`);
  }

  await mkdir(opts.output, { recursive: true });
  const results = [];
  for (const target of selected) {
    results.push(await buildTarget(target, skillVersion, opts.output, opts.zip));
  }
  await writeFile(
    join(opts.output, "manifest-summary.json"),
    JSON.stringify({ ok: true, version: skillVersion, bundles: results }, null, 2) + "\n",
    "utf8"
  );
  console.log(JSON.stringify({ ok: true, version: skillVersion, bundles: results }, null, 2));
}

main().catch((err) => {
  console.error(`[package-plugins] ${err?.message || err}`);
  process.exitCode = 1;
});

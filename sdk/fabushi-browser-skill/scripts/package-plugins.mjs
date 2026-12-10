#!/usr/bin/env node

/**
 * Zero-dependency validator & 10-host plugin packager for `sdk/fabushi-browser-skill/`.
 *
 * Hosts (7 ZIP bundles + 3 npm `.tgz` packages):
 *   1. claude-code      -> Claude Code ZIP
 *   2. codex            -> Codex ZIP (with root `.agents/plugins/marketplace.json`)
 *   3. cursor           -> Cursor ZIP
 *   4. github-copilot   -> GitHub Copilot ZIP (Agent Plugins 1.0 + `.github/plugin/marketplace.json`)
 *   5. grok-build       -> Grok Build ZIP (Agent Plugins 1.0 + `.claude-plugin/plugin.json`)
 *   6. workbuddy        -> WorkBuddy ZIP (`.codebuddy-plugin/marketplace.json` + `plugins/fabushi-browser/`)
 *   7. qwenwork         -> QwenWork Desktop ZIP (`.claude-plugin/plugin.json` expert kit)
 *   8. opencode         -> `@fabushi/opencode-plugin` npm `.tgz`
 *   9. deepseek-harness -> `@fabushi/dsh-plugin` npm `.tgz`
 *  10. pi               -> `@fabushi/pi-plugin` npm `.tgz`
 *
 * Usage:
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --sync
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target all --output /tmp/fabushi-plugins
 *   node sdk/fabushi-browser-skill/scripts/package-plugins.mjs --target claude-code --output /tmp/out --no-zip
 */

import { spawnSync } from "node:child_process";
import { cp, mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const SKILL_ROOT = resolve(SCRIPT_DIR, "..");
const REPO_ROOT = resolve(SKILL_ROOT, "..", "..");

export const TARGETS = [
  {
    id: "claude-code",
    title: "Claude Code",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/claude-code/.claude-plugin/plugin.json",
    files: [
      { src: "plugins/claude-code/.claude-plugin/plugin.json", dst: ".claude-plugin/plugin.json" },
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "codex",
    title: "Codex",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/codex/.codex-plugin/plugin.json",
    marketplace: ".agents/plugins/marketplace.json",
    flat: true,
    files: [
      { src: "plugins/codex/.codex-plugin/plugin.json", dst: ".codex-plugin/plugin.json" },
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "cursor",
    title: "Cursor",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/cursor/.cursor-plugin/plugin.json",
    files: [
      { src: "plugins/cursor/.cursor-plugin/plugin.json", dst: ".cursor-plugin/plugin.json" },
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "github-copilot",
    title: "GitHub Copilot",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/github-copilot/plugin.json",
    marketplace: ".github/plugin/marketplace.json",
    flat: true,
    files: [
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "grok-build",
    title: "Grok Build",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/grok-build/plugin.json",
    files: [
      { src: "plugins/grok-build/plugin.json", dst: "plugin.json" },
      { src: "plugins/grok-build/.claude-plugin/plugin.json", dst: ".claude-plugin/plugin.json" },
    ],
  },
  {
    id: "workbuddy",
    title: "WorkBuddy",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/workbuddy/.codebuddy-plugin/plugin.json",
    marketplace: ".codebuddy-plugin/marketplace.json",
    flat: false,
    files: [
      { src: "plugins/workbuddy/.codebuddy-plugin/plugin.json", dst: ".codebuddy-plugin/plugin.json" },
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "qwenwork",
    title: "QwenWork Desktop",
    format: "zip",
    expectedName: "fabushi-browser",
    manifestRel: "plugins/qwenwork/.claude-plugin/plugin.json",
    files: [
      { src: "plugins/qwenwork/.claude-plugin/plugin.json", dst: ".claude-plugin/plugin.json" },
      { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
    ],
  },
  {
    id: "opencode",
    title: "OpenCode",
    format: "npm",
    expectedName: "@fabushi/opencode-plugin",
    manifestRel: "plugins/opencode/package.json",
    files: [
      { src: "plugins/opencode/package.json", dst: "package.json" },
      { src: "plugins/opencode/index.js", dst: "index.js" },
    ],
  },
  {
    id: "deepseek-harness",
    title: "DeepSeek Harness",
    format: "npm",
    expectedName: "@fabushi/dsh-plugin",
    manifestRel: "plugins/deepseek-harness/package.json",
    files: [
      { src: "plugins/deepseek-harness/package.json", dst: "package.json" },
      { src: "plugins/deepseek-harness/cordis.patch.yml", dst: "cordis.patch.yml" },
      { src: "plugins/deepseek-harness/dsh/src/index.js", dst: "dsh/src/index.js" },
    ],
  },
  {
    id: "pi",
    title: "Pi",
    format: "npm",
    expectedName: "@fabushi/pi-plugin",
    manifestRel: "plugins/pi/package.json",
    files: [
      { src: "plugins/pi/package.json", dst: "package.json" },
    ],
  },
];

const SKILL_FILES = [
  "SKILL.md",
  "references/install.md",
  "references/security.md",
];

const REPO_DISTRIBUTION_MANIFESTS = [
  { src: "plugins/github-copilot/plugin.json", dst: "plugin.json" },
  { src: "plugins/claude-code/.claude-plugin/plugin.json", dst: ".claude-plugin/plugin.json" },
  { src: "plugins/codex/.codex-plugin/plugin.json", dst: ".codex-plugin/plugin.json" },
  { src: "plugins/cursor/.cursor-plugin/plugin.json", dst: ".cursor-plugin/plugin.json" },
  { src: "plugins/workbuddy/.codebuddy-plugin/plugin.json", dst: ".codebuddy-plugin/plugin.json" },
];

const ROOT_MARKETPLACES = [
  { rel: ".claude-plugin/marketplace.json", host: "Claude Code / Copilot / WorkBuddy", pathField: "source" },
  { rel: ".agents/plugins/marketplace.json", host: "Codex", pathField: "source.path" },
  { rel: ".cursor-plugin/marketplace.json", host: "Cursor", pathField: "source" },
];

function usage() {
  const ids = TARGETS.map((t) => t.id).join("|");
  return [
    "Usage:",
    "  node scripts/package-plugins.mjs --check",
    "  node scripts/package-plugins.mjs --sync",
    `  node scripts/package-plugins.mjs [--target ${ids}|all] [--output <dir>] [--no-zip]`,
  ].join("\n");
}

function parseArgs(argv) {
  const opts = {
    check: false,
    sync: false,
    target: "all",
    output: join(SKILL_ROOT, "dist"),
    zip: true,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      opts.check = true;
    } else if (arg === "--sync") {
      opts.sync = true;
    } else if (arg === "--no-zip") {
      opts.zip = false;
    } else if (arg === "--help" || arg === "-h") {
      opts.help = true;
    } else if (arg === "--target") {
      const val = argv[i + 1];
      if (!val) throw new Error("--target requires a host target id or 'all'");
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
  if (!skillMd.includes("fabushi browser js")) {
    throw new Error("SKILL.md must document 'fabushi browser js' Code-Mode workflow");
  }
  if (!skillMd.includes("[fabushi-browser:skill] end of guide")) {
    throw new Error("SKILL.md must document '[fabushi-browser:skill] end of guide' truncation check");
  }
  return versionMatch[1];
}

function extractReadmeSection(readme, heading) {
  const parts = readme.split(`${heading}\n`);
  if (parts.length < 2) return null;
  return parts[1].split(/\n#{1,3} /)[0].trim();
}

async function syncRepoDistributionCopies() {
  for (const rel of SKILL_FILES) {
    const src = join(SKILL_ROOT, rel);
    const dst = join(SKILL_ROOT, "skills", "fabushi-browser", rel);
    await mkdir(dirname(dst), { recursive: true });
    await cp(src, dst);
  }
  for (const item of REPO_DISTRIBUTION_MANIFESTS) {
    const src = join(SKILL_ROOT, item.src);
    const dst = join(SKILL_ROOT, item.dst);
    await mkdir(dirname(dst), { recursive: true });
    await cp(src, dst);
  }
}

async function validateSourceTree() {
  for (const rel of SKILL_FILES) {
    await assertFileExists(join(SKILL_ROOT, rel));
  }
  const skillMd = await readFile(join(SKILL_ROOT, "SKILL.md"), "utf8");
  const skillVersion = parseSkillVersion(skillMd);

  // Verify synced `skills/fabushi-browser/*` copies match canonical source byte-for-byte
  for (const rel of SKILL_FILES) {
    const canonical = await readFile(join(SKILL_ROOT, rel), "utf8");
    const copyPath = join(SKILL_ROOT, "skills", "fabushi-browser", rel);
    await assertFileExists(copyPath);
    const copied = await readFile(copyPath, "utf8");
    if (copied !== canonical) {
      throw new Error(
        `Synced skill copy mismatch for skills/fabushi-browser/${rel}; run 'node scripts/package-plugins.mjs --sync'`
      );
    }
  }

  // Verify repo-distribution root manifests inside sdk/fabushi-browser-skill/
  for (const item of REPO_DISTRIBUTION_MANIFESTS) {
    const srcRaw = await readFile(join(SKILL_ROOT, item.src), "utf8");
    const dstPath = join(SKILL_ROOT, item.dst);
    await assertFileExists(dstPath);
    const dstRaw = await readFile(dstPath, "utf8");
    if (dstRaw !== srcRaw) {
      throw new Error(
        `Synced plugin manifest mismatch for ${item.dst}; run 'node scripts/package-plugins.mjs --sync'`
      );
    }
  }

  const readme = await readFile(join(SKILL_ROOT, "README.md"), "utf8");
  const manifests = new Map();

  for (const target of TARGETS) {
    for (const fileSpec of target.files) {
      await assertFileExists(join(SKILL_ROOT, fileSpec.src));
    }
    const absPath = join(SKILL_ROOT, target.manifestRel);
    const parsed = JSON.parse(await readFile(absPath, "utf8"));
    if (parsed.name !== target.expectedName) {
      throw new Error(
        `${target.manifestRel}: expected name '${target.expectedName}', got '${parsed.name}'`
      );
    }
    if (parsed.version !== skillVersion) {
      throw new Error(
        `${target.manifestRel}: version mismatch (${parsed.version} != SKILL.md ${skillVersion})`
      );
    }

    if (target.format === "zip") {
      if (target.id === "workbuddy") {
        if (!Array.isArray(parsed.skills) || !parsed.skills.includes("./skills/fabushi-browser")) {
          throw new Error(`${target.manifestRel}: WorkBuddy manifest must include './skills/fabushi-browser'`);
        }
      } else if (parsed.skills !== "./skills/") {
        throw new Error(`${target.manifestRel}: expected skills './skills/', got '${parsed.skills}'`);
      }
      if (target.id === "codex") {
        const iface = parsed.interface || {};
        for (const reqField of ["websiteURL", "supportURL", "privacyPolicyURL", "termsOfServiceURL", "category"]) {
          if (!iface[reqField]) {
            throw new Error(`${target.manifestRel}: Codex interface missing required '${reqField}'`);
          }
        }
      }
    } else if (target.id === "opencode") {
      if (!parsed.exports?.["."] || !parsed.exports?.["./server"]) {
        throw new Error(`${target.manifestRel}: OpenCode plugin must export '.' and './server'`);
      }
    } else if (target.id === "deepseek-harness") {
      if (!parsed.engines?.dsh) {
        throw new Error(`${target.manifestRel}: DeepSeek Harness plugin must declare engines.dsh`);
      }
      if (!parsed.exports?.["./dsh"]) {
        throw new Error(`${target.manifestRel}: DeepSeek Harness plugin must export './dsh'`);
      }
      const patchRaw = await readFile(join(SKILL_ROOT, "plugins/deepseek-harness/cordis.patch.yml"), "utf8");
      if (!patchRaw.includes("@fabushi/dsh-plugin/dsh")) {
        throw new Error("plugins/deepseek-harness/cordis.patch.yml must reference '@fabushi/dsh-plugin/dsh'");
      }
    } else if (target.id === "pi") {
      if (!Array.isArray(parsed.keywords) || !parsed.keywords.includes("pi-package")) {
        throw new Error(`${target.manifestRel}: Pi plugin must include 'pi-package' keyword`);
      }
      if (!Array.isArray(parsed.pi?.skills) || !parsed.pi.skills.includes("./skills")) {
        throw new Error(`${target.manifestRel}: Pi plugin must declare pi.skills: ['./skills']`);
      }
    }

    if (!extractReadmeSection(readme, `### ${target.title}`)) {
      throw new Error(`README.md missing installation section '### ${target.title}'`);
    }
    manifests.set(target.id, parsed);
  }

  // Validate repo-root marketplace manifests if present
  const checkedMarketplaces = [];
  for (const mp of ROOT_MARKETPLACES) {
    const absMp = join(REPO_ROOT, mp.rel);
    const info = await stat(absMp).catch(() => null);
    if (!info || !info.isFile()) {
      throw new Error(`Missing repository-root marketplace manifest: ${mp.rel}`);
    }
    const parsed = JSON.parse(await readFile(absMp, "utf8"));
    const pluginEntry = Array.isArray(parsed.plugins)
      ? parsed.plugins.find((p) => p.name === "fabushi-browser")
      : null;
    if (!pluginEntry) {
      throw new Error(`${mp.rel}: missing plugin entry 'fabushi-browser'`);
    }
    const sourcePath =
      mp.pathField === "source.path" ? pluginEntry.source?.path : pluginEntry.source;
    if (sourcePath !== "./sdk/fabushi-browser-skill") {
      throw new Error(
        `${mp.rel}: expected plugin path './sdk/fabushi-browser-skill', got '${sourcePath}'`
      );
    }
    if (parsed.metadata?.version && parsed.metadata.version !== skillVersion) {
      throw new Error(
        `${mp.rel}: metadata.version (${parsed.metadata.version}) != SKILL.md (${skillVersion})`
      );
    }
    if (pluginEntry.version && pluginEntry.version !== skillVersion) {
      throw new Error(
        `${mp.rel}: plugin version (${pluginEntry.version}) != SKILL.md (${skillVersion})`
      );
    }
    checkedMarketplaces.push(mp.rel);
  }

  return { skillVersion, manifests, readme, checkedMarketplaces };
}

function tryCreateZip(stageDir, zipPath) {
  const res = spawnSync("zip", ["-q", "-r", "-X", zipPath, "."], {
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

function tryCreateNpmTarball(payloadRoot, outputDir, targetTgzPath) {
  const res = spawnSync(
    "npm",
    ["pack", "--json", "--ignore-scripts", "--pack-destination", outputDir],
    { cwd: payloadRoot, encoding: "utf8" }
  );
  if (res.error && res.error.code === "ENOENT") {
    return { packed: false, reason: "npm CLI not installed; staged directory only" };
  }
  if (res.status !== 0) {
    throw new Error(`npm pack failed for ${payloadRoot}: ${res.stderr || res.stdout}`);
  }
  const parsedOut = JSON.parse(res.stdout);
  const packed = Array.isArray(parsedOut)
    ? parsedOut[0]
    : parsedOut?.filename
      ? parsedOut
      : Object.values(parsedOut || {}).find((v) => v && typeof v === "object" && v.filename);
  if (!packed?.filename) {
    throw new Error(`npm pack returned unexpected output: ${res.stdout}`);
  }
  return { packed: true, generatedPath: join(outputDir, packed.filename), targetTgzPath };
}

async function writeJson(filePath, data) {
  await mkdir(dirname(filePath), { recursive: true });
  await writeFile(filePath, `${JSON.stringify(data, null, 2)}\n`, "utf8");
}

async function buildTarget(target, skillVersion, readme, outputDir, createArchive) {
  const bundleName = `fabushi-browser-${target.id}-v${skillVersion}`;
  const stageDir = join(outputDir, bundleName);
  await rm(stageDir, { recursive: true, force: true });

  const payloadRoot =
    target.marketplace && !target.flat
      ? join(stageDir, "plugins", "fabushi-browser")
      : stageDir;

  await mkdir(join(payloadRoot, "skills", "fabushi-browser", "references"), { recursive: true });

  for (const fileSpec of target.files) {
    const dst = join(payloadRoot, fileSpec.dst);
    await mkdir(dirname(dst), { recursive: true });
    await cp(join(SKILL_ROOT, fileSpec.src), dst);
  }
  for (const rel of SKILL_FILES) {
    await cp(join(SKILL_ROOT, rel), join(payloadRoot, "skills", "fabushi-browser", rel));
  }

  const requirements = extractReadmeSection(readme, "## Requirements") || "";
  const installation = extractReadmeSection(readme, `### ${target.title}`) || "";
  const hostReadme = `# fabushi-browser for ${target.title} (v${skillVersion})\n\n## Requirements\n\n${requirements}\n\n## Installation\n\n${installation}\n`;
  await writeFile(join(payloadRoot, "README.md"), hostReadme, "utf8");

  if (target.marketplace) {
    const source = target.flat ? "./" : "./plugins/fabushi-browser";
    const catalog =
      target.id === "codex"
        ? {
            name: `fabushi-browser-${target.id}-local`,
            interface: { displayName: `Fabushi Browser for ${target.title}` },
            plugins: [
              {
                name: "fabushi-browser",
                source: { source: "local", path: source },
                policy: {
                  installation: "AVAILABLE",
                  authentication: "ON_INSTALL",
                },
                category: "Developer Tools",
              },
            ],
          }
        : {
            name: `fabushi-browser-${target.id}-local`,
            description: "Browser automation and co-browsing with Fabushi Browser v3",
            owner: { name: "Fabushi", email: "support@fabushi.ai" },
            metadata: { version: skillVersion },
            plugins: [
              {
                name: "fabushi-browser",
                version: skillVersion,
                description: "Browser automation and co-browsing with Fabushi Browser v3",
                source,
              },
            ],
          };
    await writeJson(join(stageDir, target.marketplace), catalog);
    if (!target.flat) {
      await writeFile(join(stageDir, "README.md"), hostReadme, "utf8");
    }
  }

  const meta = {
    target: target.id,
    title: target.title,
    format: target.format,
    packageName: target.expectedName,
    version: skillVersion,
    stageDir,
    artifactPath: null,
  };

  if (createArchive) {
    if (target.format === "npm") {
      const tgzPath = join(outputDir, `${bundleName}.tgz`);
      await rm(tgzPath, { force: true });
      const packRes = tryCreateNpmTarball(payloadRoot, outputDir, tgzPath);
      if (packRes.packed) {
        await rename(packRes.generatedPath, tgzPath);
        meta.artifactPath = tgzPath;
      } else {
        meta.archiveSkipped = packRes.reason;
      }
    } else {
      const zipPath = join(outputDir, `${bundleName}.zip`);
      await rm(zipPath, { force: true });
      const zipRes = tryCreateZip(stageDir, zipPath);
      if (zipRes.zipped) {
        meta.artifactPath = zipPath;
      } else {
        meta.archiveSkipped = zipRes.reason;
      }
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

  if (opts.sync) {
    await syncRepoDistributionCopies();
    console.log(JSON.stringify({ ok: true, synced: true }, null, 2));
    return;
  }

  const { skillVersion, readme, checkedMarketplaces } = await validateSourceTree();
  if (opts.check) {
    console.log(
      JSON.stringify(
        {
          ok: true,
          skill: "fabushi-browser",
          version: skillVersion,
          host_count: TARGETS.length,
          targets: TARGETS.map((t) => ({ id: t.id, title: t.title, format: t.format, name: t.expectedName })),
          root_marketplaces: checkedMarketplaces,
        },
        null,
        2
      )
    );
    return;
  }

  const selected =
    opts.target === "all" ? TARGETS : TARGETS.filter((t) => t.id === opts.target);
  if (selected.length === 0) {
    throw new Error(
      `Unknown --target '${opts.target}' (expected ${TARGETS.map((t) => t.id).join("|")}|all)`
    );
  }

  await mkdir(opts.output, { recursive: true });
  const results = [];
  for (const target of selected) {
    results.push(await buildTarget(target, skillVersion, readme, opts.output, opts.zip));
  }
  await writeFile(
    join(opts.output, "manifest-summary.json"),
    `${JSON.stringify({ ok: true, version: skillVersion, host_count: results.length, bundles: results }, null, 2)}\n`,
    "utf8"
  );
  console.log(
    JSON.stringify({ ok: true, version: skillVersion, host_count: results.length, bundles: results }, null, 2)
  );
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    console.error(`[package-plugins] ${err?.message || err}`);
    process.exitCode = 1;
  });
}

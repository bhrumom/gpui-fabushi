import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SKILL_ROOT = resolve(TEST_DIR, "..");
const PACKAGER = join(SKILL_ROOT, "scripts", "package-plugins.mjs");

test("package-plugins.mjs --check validates all 10 hosts and 3 repo-root marketplaces", () => {
  const res = spawnSync(process.execPath, [PACKAGER, "--check"], { encoding: "utf8" });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const parsed = JSON.parse(res.stdout);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.version, "2.41.0");
  assert.equal(parsed.host_count, 10);
  assert.equal(parsed.root_marketplaces.length, 3);
  const ids = parsed.targets.map((t) => t.id);
  for (const expected of [
    "claude-code",
    "codex",
    "cursor",
    "github-copilot",
    "grok-build",
    "workbuddy",
    "qwenwork",
    "opencode",
    "deepseek-harness",
    "pi",
  ]) {
    assert.ok(ids.includes(expected), `missing host ${expected}`);
  }
});

test("package-plugins.mjs builds all 10 host artifacts and OpenCode/DSH adapters execute cleanly", async () => {
  const outDir = await mkdtemp(join(tmpdir(), "fabushi-plugins-test-"));
  try {
    const res = spawnSync(
      process.execPath,
      [PACKAGER, "--target", "all", "--output", outDir],
      { encoding: "utf8" }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    const parsed = JSON.parse(res.stdout);
    assert.equal(parsed.ok, true);
    assert.equal(parsed.host_count, 10);

    for (const bundle of parsed.bundles) {
      assert.ok(bundle.artifactPath, `missing archive for ${bundle.target}`);
      const info = await stat(bundle.artifactPath);
      assert.ok(info.size > 0, `empty archive for ${bundle.target}`);
      if (bundle.format === "zip") {
        assert.ok(bundle.artifactPath.endsWith(".zip"));
        const verify = spawnSync("unzip", ["-tqq", bundle.artifactPath], { encoding: "utf8" });
        assert.equal(verify.status, 0, `corrupt zip for ${bundle.target}: ${verify.stderr}`);
      } else {
        assert.ok(bundle.artifactPath.endsWith(".tgz"));
      }
    }

    // Verify OpenCode adapter works for both OpenCode 1 (server) and OpenCode 2 (setup)
    const openCodeEntry = join(outDir, "fabushi-browser-opencode-v2.41.0", "index.js");
    const ocMod = (await import(pathToFileURL(openCodeEntry).href)).default;
    assert.equal(ocMod.id, "fabushi.browser");
    const srv = await ocMod.server();
    const oc1Cfg = {};
    await srv.config(oc1Cfg);
    assert.equal(oc1Cfg.skills.paths.length, 1);

    const registered = new Map();
    await ocMod.setup({
      skill: {
        transform: async (fn) =>
          fn({
            get: (id) => registered.get(id),
            add: (s) => registered.set(s.id, s),
          }),
      },
    });
    assert.equal(registered.get("fabushi-browser")?.name, "fabushi-browser");

    // Verify DeepSeek Harness adapter registers provider & reads bundled SKILL.md
    const dshEntry = join(outDir, "fabushi-browser-deepseek-harness-v2.41.0", "dsh", "src", "index.js");
    const dshMod = await import(pathToFileURL(dshEntry).href);
    assert.equal(dshMod.name, "fabushi-browser");
    let providerFactory = null;
    dshMod.apply({
      skills: {
        registerProvider: (factory) => {
          providerFactory = factory;
        },
      },
    });
    assert.ok(providerFactory);
    const provider = providerFactory();
    const candidates = await provider.list();
    assert.equal(candidates.length, 1);
    assert.equal(candidates[0].name, "fabushi-browser");
    const loaded = await provider.get(candidates[0]);
    assert.ok(loaded.content.includes("fabushi browser js"));

    // Verify Pi package.json fields
    const piPkg = JSON.parse(
      await readFile(join(outDir, "fabushi-browser-pi-v2.41.0", "package.json"), "utf8")
    );
    assert.equal(piPkg.name, "@fabushi/pi-plugin");
    assert.ok(piPkg.keywords.includes("pi-package"));
    assert.deepEqual(piPkg.pi.skills, ["./skills"]);
  } finally {
    await rm(outDir, { recursive: true, force: true });
  }
});

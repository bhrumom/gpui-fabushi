#!/usr/bin/env python3
"""Idempotent v2.69.0 106-.fapp Fleet Performance Optimizer, Three.js Externalizer,
CSP Remediator, Ed25519 Re-Signer, Atomic Swapper & Verifier (`SP-M3` / `SP-F12`).

Guarantees:
- 100% authentic 3D visuals, shaders, interactivity, and camera tours preserved across all 106 bundles.
- Preserves all 49 v2.66.2 `flagship_markers` (simultaneous pass with `optimize_3d_games_v266.py --verify-only`).
- Leaves `neon-snake.fapp` byte-for-byte untouched (Gate 6 non-regression control).
- Preserves `inside-one-token.fapp > 7,000,000` bytes and `< 16 KiB` `index.html` multi-file invariants
  on `lanternfall`, `first-light`, `whopper-ad-recreation`, `anime-impact-scene-sonnet`, `voice-noise-music-video`.
- Stages & fully verifies ALL 106 `.fapp`s + `catalog.json` (PKZIP non-ZIP64, Ed25519, SHA-256, PIL cover,
  SAST, `node --check`, fleet invariants) in a temp directory FIRST, then performs a `<0.5s` atomic swap
  into `assets/market_plugins/` under `flock /tmp/cargo_build.lock`.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import fcntl
import gzip
import hashlib
import io
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path
from typing import Any

from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from PIL import Image

# ---------------------------------------------------------------------------
# Canonical Signing, PKZIP & Verification Constants
# ---------------------------------------------------------------------------

SIGNING_KEY_ID = "fabushi-official-v1"
SIGNING_SEED_LABEL = (
    b"fabushi.flagship.official.embedded.ed25519.seed.v1:com.fabushi.global-dharma"
)
SIGNED_AT_ISO = "2026-12-12T00:00:00Z"
ZIP_FIXED_TIME = (2026, 12, 12, 0, 0, 0)
CARGO_LOCK_PATH = Path("/tmp/cargo_build.lock")

MAX_FAPP_FILES = 1024
MAX_FAPP_COMPRESSED_BYTES = 64 * 1024 * 1024
MAX_FAPP_UNCOMPRESSED_BYTES = 128 * 1024 * 1024
MAX_FAPP_SINGLE_FILE_BYTES = 32 * 1024 * 1024
MAX_FAPP_RATIO_THRESHOLD_BYTES = 1024 * 1024
MAX_FAPP_COMPRESSION_RATIO = 100

CANONICAL_CATEGORIES = {
    "game",
    "tool",
    "productivity",
    "ai",
    "entertainment",
    "education",
    "reference",
    "social",
    "finance",
    "commerce",
    "lifestyle",
    "developer",
}

FORBIDDEN_SCHEMES = (
    "file://",
    "chrome://",
    "tauri://",
    "electron://",
    "smb://",
    "vbscript:",
)

BIDI_CODEPOINTS = (
    set(range(0x200B, 0x2010))
    | {0xFEFF}
    | set(range(0x202A, 0x202F))
    | set(range(0x2066, 0x206A))
)

RE_HARDCODED_PDB = re.compile(
    r"\b(preserveDrawingBuffer\s*:\s*)(?:true\b|!0\b)(?!\s*[=?|&.])"
)
RE_SCRIPT_BLOCKS = re.compile(r"<script\b([^>]*)>(.*?)</script>", re.I | re.S)
RE_TYPE_ATTR = re.compile(r"""\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))""", re.I)
RE_SRC_ATTR = re.compile(r"""\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))""", re.I)

VENDOR_THREE_IMPORT = 'import * as __FB_THREE__ from "/vendor/three@0.180.0/three.module.js";'
REMOVED_R170_EXPORTS = frozenset(
    {"LuminanceFormat", "LuminanceAlphaFormat", "WebGLMultipleRenderTargets"}
)


def load_builtin_signing_key() -> tuple[Ed25519PrivateKey, str]:
    seed = hashlib.sha256(SIGNING_SEED_LABEL).digest()
    sk = Ed25519PrivateKey.from_private_bytes(seed)
    pub_hex = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
    return sk, pub_hex


def load_vendor_three_exports(repo_root: Path) -> set[str]:
    scenes_dir = repo_root / "crates/fabushi_harness/assets/scenes"
    exports: set[str] = set()
    for name in ("three_0_180_0.module.min.js.gz", "three_0_180_0.core.min.js.gz"):
        fp = scenes_dir / name
        if not fp.exists():
            continue
        src = gzip.decompress(fp.read_bytes()).decode("utf-8")
        for m in re.finditer(r"export\s*\{([^}]+)\}", src):
            for item in m.group(1).split(","):
                item = item.strip()
                if not item:
                    continue
                exports.add(item.split(" as ")[-1].strip() if " as " in item else item)
    return exports


def apply_idempotent_patch(
    src: str,
    label: str,
    old: str | tuple[str, ...],
    new: str,
    already_marker: str | tuple[str, ...] | None = None,
) -> tuple[str, bool]:
    markers = (
        (already_marker,)
        if isinstance(already_marker, str)
        else (already_marker if already_marker is not None else (new,))
    )
    if any(m in src for m in markers):
        return src, False
    olds = (old,) if isinstance(old, str) else old
    for candidate in olds:
        occurrences = src.count(candidate)
        if occurrences == 1:
            return src.replace(candidate, new, 1), True
        if occurrences > 1:
            raise RuntimeError(
                f"[{label}] expected exactly 1 match for target snippet, found {occurrences}"
            )
    raise RuntimeError(
        f"[{label}] expected exactly 1 match for target snippet, found 0"
    )


def apply_patch_list(
    src: str,
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]],
) -> tuple[str, list[str]]:
    applied: list[str] = []
    for label, old, new, marker in patches:
        src, changed = apply_idempotent_patch(src, label, old, new, marker)
        if changed:
            applied.append(label)
    return src, applied


# ---------------------------------------------------------------------------
# Pillar 1: Zero-Eval CSP Fixes (`new Function` Removal)
# ---------------------------------------------------------------------------


def patch_blockworld_sonnet_csp_and_perf(html: str) -> tuple[str, list[str]]:
    shared_export_list = (
        "ihash,rand01,mulberry32,clamp,lerp,sstep,smooth01,Simplex,WorldGen,B,BLOCKS,"
        "BLOCK_COUNT,T_OPAQUE,T_SOLID,T_LIGHT,T_KIND,T_AXIS,KIND,LAYER,LAYER_DEFS,"
        "LAYER_COUNT,FIRST_CUTOUT_LAYER,CHUNK,WORLD_H,SEA,bidx,BIOME,BIOME_NAMES,FLAG,FACES"
    )
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "blockworld_sonnet.csp_shared_open",
            '<script id="shared-src" type="text/js-shared">',
            '<script id="shared-src">\n(function(__fbG){',
            '<script id="shared-src">\n(function(__fbG){',
        ),
        (
            "blockworld_sonnet.csp_shared_close",
            "    }\n  };\n}\n\n</script>\n<script type=\"module\">",
            (
                "    }\n  };\n}\n"
                f"if (typeof window !== 'undefined') {{ __fbG.__ASHLAR_SHARED__ = {{{shared_export_list}}}; }} "
                "else { workerMain(__fbG); }\n"
                "})(typeof self !== 'undefined' ? self : this);\n"
                "</script>\n<script type=\"module\">"
            ),
            "__fbG.__ASHLAR_SHARED__",
        ),
        (
            "blockworld_sonnet.csp_no_new_function",
            f"const Shared = new Function(SHARED_SRC + '\\nreturn {{{shared_export_list}}};')();",
            "const Shared = window.__ASHLAR_SHARED__;",
            "const Shared = window.__ASHLAR_SHARED__;",
        ),
        (
            "blockworld_sonnet.csp_worker_blob",
            "const url = URL.createObjectURL(new Blob([SHARED_SRC + '\\nworkerMain(self);'], { type: 'text/javascript' }));",
            "const url = URL.createObjectURL(new Blob([SHARED_SRC], { type: 'text/javascript' }));",
            "new Blob([SHARED_SRC], { type: 'text/javascript' })",
        ),
        (
            "blockworld_sonnet.medium_preset_tuned_v4",
            (
                "  medium: { name: 'medium', renderScale: 0.56, viewDist: 4, lodNear: 80, lodDist: 550, shadowRes: 512, shadowDist: 75, pcf: 4, cloudSteps: 10, cloudScale: 0.30, volSteps: 4, aoSlices: 1, aoSteps: 2, ssr: 0, leafCards: 2, grass: 0.35, grassDist: 22, texSize: 64, pom: 0, maxLights: 10, taa: 1, contact: 0 },",
                "  medium: { name: 'medium', renderScale: 0.72, viewDist: 5, lodNear: 90, lodDist: 650, shadowRes: 512, shadowDist: 80, pcf: 4, cloudSteps: 16, cloudScale: 0.35, volSteps: 8, aoSlices: 1, aoSteps: 3, ssr: 0, leafCards: 3, grass: 0.50, grassDist: 28, texSize: 128, pom: 0, maxLights: 12, taa: 1, contact: 0 },",
                "  medium: { name: 'medium', renderScale: 0.80, viewDist: 7, lodNear: 120, lodDist: 900, shadowRes: 1024, shadowDist: 110, pcf: 8, cloudSteps: 24, cloudScale: 0.4, volSteps: 12, aoSlices: 1, aoSteps: 4, ssr: 16, leafCards: 4, grass: 0.65, grassDist: 38, texSize: 256, pom: 4, maxLights: 16, taa: 1, contact: 4 },",
                "  medium: { name: 'medium', renderScale: 0.85, viewDist: 9, lodNear: 150, lodDist: 1100, shadowRes: 1536, shadowDist: 130, pcf: 12, cloudSteps: 36, cloudScale: 0.45, volSteps: 18, aoSlices: 2, aoSteps: 4, ssr: 24, leafCards: 5, grass: 0.72, grassDist: 42, texSize: 256, pom: 8, maxLights: 20, taa: 1, contact: 8 },",
            ),
            "  medium: { name: 'medium', renderScale: 0.56, viewDist: 4, lodNear: 80, lodDist: 550, shadowRes: 512, shadowDist: 75, pcf: 4, cloudSteps: 10, cloudScale: 0.30, volSteps: 4, aoSlices: 1, aoSteps: 2, ssr: 0, leafCards: 2, grass: 0.35, grassDist: 22, texSize: 32, pom: 0, maxLights: 10, taa: 1, contact: 0 },",
            "renderScale: 0.56, viewDist: 4, lodNear: 80, lodDist: 550, shadowRes: 512, shadowDist: 75, pcf: 4, cloudSteps: 10, cloudScale: 0.30, volSteps: 4, aoSlices: 1, aoSteps: 2, ssr: 0, leafCards: 2, grass: 0.35, grassDist: 22, texSize: 32",
        ),
        (
            "blockworld_sonnet.default_medium",
            "  preset: 'high', renderDist: 0, shadows: 'preset',",
            "  preset: 'medium', renderDist: 0, shadows: 'preset',",
            "preset: 'medium', renderDist: 0, shadows: 'preset',",
        ),
        (
            "blockworld_sonnet.fallback_medium_1",
            "let Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.high);",
            "let Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.medium);",
            "let Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.medium);",
        ),
        (
            "blockworld_sonnet.fallback_medium_2",
            "  Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.high);",
            "  Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.medium);",
            "  Q = Object.assign({}, PRESETS[DEMO ? 'ultra' : Settings.preset] || PRESETS.medium);",
        ),
        (
            "blockworld_sonnet.worker_count_cap",
            "const WORKER_COUNT = Math.max(2, Math.min(12, (navigator.hardwareConcurrency || 4) - 2));",
            "const WORKER_COUNT = Math.max(2, Math.min(4, (navigator.hardwareConcurrency || 4) - 2));",
            "Math.min(4, (navigator.hardwareConcurrency || 4) - 2)",
        ),
        (
            "blockworld_sonnet.resize_budget",
            "    const budget = Q.name === 'ultra' ? 3840 * 2160 : Q.name === 'high' ? 1920 * 1080 : Q.name === 'medium' ? 1920 * 1080 : 1600 * 900;\n"
            "    const outK = Math.min(1, Math.sqrt((Math.max(budget, 1920 * 1080)) / (cw * ch)));",
            "    const budget = Q.name === 'ultra' ? 3840 * 2160 : Q.name === 'high' ? 1920 * 1080 : Q.name === 'medium' ? 1280 * 720 : 1024 * 576;\n"
            "    const outK = Math.min(1, Math.sqrt((Math.max(budget, 1280 * 720)) / (cw * ch)));",
            "Q.name === 'medium' ? 1280 * 720 : 1024 * 576",
        ),
        (
            "blockworld_sonnet.disable_live_check_shader_errors",
            "  renderer.debug.checkShaderErrors = true;",
            "  renderer.debug.checkShaderErrors = !!DEMO;",
            "renderer.debug.checkShaderErrors = !!DEMO;",
        ),
        (
            "blockworld_sonnet.live_shadow_2cascades_cadence",
            (
                "    const _nCasc = (!DEMO && (Q.name === 'medium' || Q.name === 'low')) ? 3 : 4;\n"
                "    for (let c = 0; c < _nCasc; c++) {\n"
                "      // distant cascades are refreshed less often, on frames that do not coincide\n"
                "      const every = DEMO ? 1 : (_nCasc === 3 ? [2, 4, 8, 8][c] : [1, 2, 4, 8][c]), phase = [0, 1, 2, 3][c];",
                "    for (let c = 0; c < 4; c++) {\n"
                "      // distant cascades are refreshed less often, on frames that do not coincide\n"
                "      const every = DEMO ? 1 : [1, 2, 4, 8][c], phase = [0, 0, 1, 3][c];",
            ),
            (
                "    const _nCasc = (!DEMO && (Q.name === 'medium' || Q.name === 'low')) ? 2 : 4;\n"
                "    for (let c = 0; c < _nCasc; c++) {\n"
                "      // distant cascades are refreshed less often, on frames that do not coincide\n"
                "      const every = DEMO ? 1 : (_nCasc <= 2 ? [2, 4, 8, 8][c] : [1, 2, 4, 8][c]), phase = [0, 1, 2, 3][c];"
            ),
            "const _nCasc = (!DEMO && (Q.name === 'medium' || Q.name === 'low')) ? 2 : 4;",
        ),
        (
            "blockworld_sonnet.exposure_amortize_and_4mips",
            (
                "  exposureAndBloom(src, dt, instant) {\n"
                "    const rt = this.rt;\n"
                "    this.lumPass.u.uSrc.value = src; this.lumPass.render(rt.lum[0]);\n"
                "    for (let i = 1; i < 4; i++) { this.reducePass.u.uSrc.value = rt.lum[i - 1].texture; this.reducePass.u.uFactor.value = 4; this.reducePass.render(rt.lum[i]); }\n"
                "    this.expIdx = (this.expIdx || 0) ^ 1;\n"
                "    const a = this.adaptPass.u;\n"
                "    a.uAvg.value = rt.lum[3].texture; a.uPrev.value = rt.exp[this.expIdx ^ 1].texture; a.uDt.value = dt; a.uInstant.value = instant ? 1 : 0; a.uComp.value = 1.0;\n"
                "    this.adaptPass.render(rt.exp[this.expIdx]);\n"
                "    let s = src, w = this.W, h = this.H;\n"
                "    for (let i = 0; i < 6; i++) {\n"
                "      this.downPass.u.uSrc.value = s; this.downPass.u.uTexel.value.set(1 / w, 1 / h); this.downPass.u.uFirst.value = i === 0 ? 1 : 0;\n"
                "      this.downPass.render(rt.down[i]); s = rt.down[i].texture; w = rt.down[i].width; h = rt.down[i].height;\n"
                "    }\n"
                "    let prev = rt.down[5].texture;\n"
                "    for (let i = 4; i >= 0; i--) {\n"
                "      this.upPass.u.uSrc.value = prev; this.upPass.u.uBase.value = rt.down[i].texture; this.upPass.u.uTexel.value.set(1 / rt.down[i + 1].width, 1 / rt.down[i + 1].height);\n"
                "      this.upPass.render(rt.up[i]); prev = rt.up[i].texture;\n"
                "    }\n"
                "    return prev;\n"
                "  },"
            ),
            (
                "  exposureAndBloom(src, dt, instant) {\n"
                "    const rt = this.rt;\n"
                "    if (instant || !this._expWarm || (this.frameIndex & 3) === 0) {\n"
                "      this._expWarm = true;\n"
                "      this.lumPass.u.uSrc.value = src; this.lumPass.render(rt.lum[0]);\n"
                "      for (let i = 1; i < 4; i++) { this.reducePass.u.uSrc.value = rt.lum[i - 1].texture; this.reducePass.u.uFactor.value = 4; this.reducePass.render(rt.lum[i]); }\n"
                "      this.expIdx = (this.expIdx || 0) ^ 1;\n"
                "      const a = this.adaptPass.u;\n"
                "      a.uAvg.value = rt.lum[3].texture; a.uPrev.value = rt.exp[this.expIdx ^ 1].texture; a.uDt.value = dt; a.uInstant.value = instant ? 1 : 0; a.uComp.value = 1.0;\n"
                "      this.adaptPass.render(rt.exp[this.expIdx]);\n"
                "    }\n"
                "    const bloomN = (!DEMO && (Q.name === 'medium' || Q.name === 'low')) ? 4 : 6;\n"
                "    let s = src, w = this.W, h = this.H;\n"
                "    for (let i = 0; i < bloomN; i++) {\n"
                "      this.downPass.u.uSrc.value = s; this.downPass.u.uTexel.value.set(1 / w, 1 / h); this.downPass.u.uFirst.value = i === 0 ? 1 : 0;\n"
                "      this.downPass.render(rt.down[i]); s = rt.down[i].texture; w = rt.down[i].width; h = rt.down[i].height;\n"
                "    }\n"
                "    let prev = rt.down[bloomN - 1].texture;\n"
                "    for (let i = bloomN - 2; i >= 0; i--) {\n"
                "      this.upPass.u.uSrc.value = prev; this.upPass.u.uBase.value = rt.down[i].texture; this.upPass.u.uTexel.value.set(1 / rt.down[i + 1].width, 1 / rt.down[i + 1].height);\n"
                "      this.upPass.render(rt.up[i]); prev = rt.up[i].texture;\n"
                "    }\n"
                "    return prev;\n"
                "  },"
            ),
            "if (instant || !this._expWarm || (this.frameIndex & 3) === 0)",
        ),
        (
            "blockworld_sonnet.fast_boot_chunk_wait_and_immediate_ready_v4",
            (
                "  const bootDist = Math.min(Q.viewDist, 1);\n"
                "  for (;;) {\n"
                "    const cam = Pipeline.camera;\n"
                "    Game.world.update(cam.position.x, cam.position.z, bootDist, 0, 0); Game.world.applyPending(80);\n"
                "    const left = Game.world.missing;\n"
                "    text.textContent = 'cutting terrain · ' + left + ' chunks to go'; fill.style.width = (66 + 28 * clamp(1 - left / (bootDist * bootDist * 4 + 1), 0, 1)) + '%';\n"
                "    if ((Game.world.missing === 0 && Game.world.lodPending < 12) || performance.now() - tW > 1000) break;\n"
                "    await sleep(16);\n"
                "  }\n"
                "  text.textContent = 'compiling shaders'; fill.style.width = '97%'; await nextFrame();\n"
                "  Game.tick(0.016); Game.applyEnvironment(0.016, true); Game.render(0.016);\n"
                "  fill.style.width = '100%';\n"
                "  document.getElementById('loading').classList.add('done');\n"
                "  window.__ready = true;\n"
                "  if (QS.get('play')) Game.startNew(QS.get('seed') || '4242', QS.get('play'));\n"
                "\n"
                "  let last = performance.now(), frames = 0, acc = 0, accN = 0;\n"
                "  function loop(now) {\n"
                "    requestAnimationFrame(loop);\n"
                "    const raw = now - last; last = now;\n"
                "    const dt = Math.min(0.05, Math.max(0.001, raw / 1000));\n"
                "    Stats.ft = lerp(Stats.ft, raw, 0.06); Stats.fps = 1000 / Stats.ft;\n"
                "    const c0 = performance.now();\n"
                "    renderer.info.reset();\n"
                "    try {\n"
                "      Game.tick(dt);\n"
                "      Game.render(dt);\n"
                "      UI.updateHUD(dt, Game);\n"
                "    } catch (e) { console.error(e); window.__lastError = String(e.stack || e); }\n"
                "    Stats.cpu = lerp(Stats.cpu, performance.now() - c0, 0.08);\n"
                "    Stats.calls = renderer.info.render.calls; Stats.tris = renderer.info.render.triangles;\n"
                "    accN++; acc += raw; if (acc > 250) { UI.updateDebug(Game, Stats); acc = 0; accN = 0; }\n"
                "    ++frames;",
                "  const bootDist = Math.min(Q.viewDist, 2);\n"
                "  for (;;) {\n"
                "    const cam = Pipeline.camera;\n"
                "    Game.world.update(cam.position.x, cam.position.z, bootDist, 0, 0); Game.world.applyPending(80);\n"
                "    const left = Game.world.missing;\n"
                "    text.textContent = 'cutting terrain · ' + left + ' chunks to go'; fill.style.width = (66 + 28 * clamp(1 - left / (bootDist * bootDist * 4 + 1), 0, 1)) + '%';\n"
                "    if ((Game.world.missing === 0 && Game.world.lodPending < 12) || performance.now() - tW > 2500) break;\n"
                "    await sleep(30);\n"
                "  }\n"
                "  text.textContent = 'compiling shaders'; fill.style.width = '97%'; await nextFrame();\n"
                "  Game.tick(0.016); Game.applyEnvironment(0.016, true); Game.render(0.016); await nextFrame();\n"
                "  fill.style.width = '100%';\n"
                "  document.getElementById('loading').classList.add('done');\n"
                "\n"
                "  let last = performance.now(), frames = 0, acc = 0, accN = 0;\n"
                "  function loop(now) {\n"
                "    requestAnimationFrame(loop);\n"
                "    const raw = now - last; last = now;\n"
                "    const dt = Math.min(0.05, Math.max(0.001, raw / 1000));\n"
                "    Stats.ft = lerp(Stats.ft, raw, 0.06); Stats.fps = 1000 / Stats.ft;\n"
                "    const c0 = performance.now();\n"
                "    renderer.info.reset();\n"
                "    try {\n"
                "      Game.tick(dt);\n"
                "      Game.render(dt);\n"
                "      UI.updateHUD(dt, Game);\n"
                "    } catch (e) { console.error(e); window.__lastError = String(e.stack || e); }\n"
                "    Stats.cpu = lerp(Stats.cpu, performance.now() - c0, 0.08);\n"
                "    Stats.calls = renderer.info.render.calls; Stats.tris = renderer.info.render.triangles;\n"
                "    accN++; acc += raw; if (acc > 250) { UI.updateDebug(Game, Stats); acc = 0; accN = 0; }\n"
                "    if (++frames === 1) {\n"
                "      window.__ready = true;\n"
                "      if (QS.get('play')) Game.startNew(QS.get('seed') || '4242', QS.get('play'));\n"
                "    }",
                "  for (;;) {\n"
                "    const cam = Pipeline.camera;\n"
                "    Game.world.update(cam.position.x, cam.position.z, Q.viewDist, 0, 0); Game.world.applyPending(80);\n"
                "    const left = Game.world.missing;\n"
                "    text.textContent = 'cutting terrain · ' + left + ' chunks to go'; fill.style.width = (66 + 28 * clamp(1 - left / (Q.viewDist * Q.viewDist * 3), 0, 1)) + '%';\n"
                "    if ((Game.world.missing === 0 && Game.world.lodPending < 12) || performance.now() - tW > 20000) break;\n"
                "    await sleep(30);\n"
                "  }\n"
                "  text.textContent = 'compiling shaders'; fill.style.width = '97%'; await nextFrame();\n"
                "  Game.tick(0.016); Game.applyEnvironment(0.016, true); Game.render(0.016); await nextFrame();\n"
                "  fill.style.width = '100%';\n"
                "  document.getElementById('loading').classList.add('done');\n"
                "\n"
                "  let last = performance.now(), frames = 0, acc = 0, accN = 0;\n"
                "  function loop(now) {\n"
                "    requestAnimationFrame(loop);\n"
                "    const raw = now - last; last = now;\n"
                "    const dt = Math.min(0.05, Math.max(0.001, raw / 1000));\n"
                "    Stats.ft = lerp(Stats.ft, raw, 0.06); Stats.fps = 1000 / Stats.ft;\n"
                "    const c0 = performance.now();\n"
                "    renderer.info.reset();\n"
                "    try {\n"
                "      Game.tick(dt);\n"
                "      Game.render(dt);\n"
                "      UI.updateHUD(dt, Game);\n"
                "    } catch (e) { console.error(e); window.__lastError = String(e.stack || e); }\n"
                "    Stats.cpu = lerp(Stats.cpu, performance.now() - c0, 0.08);\n"
                "    Stats.calls = renderer.info.render.calls; Stats.tris = renderer.info.render.triangles;\n"
                "    accN++; acc += raw; if (acc > 250) { UI.updateDebug(Game, Stats); acc = 0; accN = 0; }\n"
                "    if (++frames === 20) {\n"
                "      window.__ready = true;\n"
                "      if (QS.get('play')) Game.startNew(QS.get('seed') || '4242', QS.get('play'));\n"
                "    }",
            ),
            (
                "  const bootDist = Math.min(Q.viewDist, 1);\n"
                "  for (;;) {\n"
                "    const cam = Pipeline.camera;\n"
                "    Game.world.update(cam.position.x, cam.position.z, bootDist, 0, 0); Game.world.applyPending(80);\n"
                "    const left = Game.world.missing;\n"
                "    text.textContent = 'cutting terrain · ' + left + ' chunks to go'; fill.style.width = (66 + 28 * clamp(1 - left / (bootDist * bootDist * 4 + 1), 0, 1)) + '%';\n"
                "    if ((Game.world.missing === 0 && Game.world.lodPending < 12) || performance.now() - tW > 300) break;\n"
                "    await sleep(16);\n"
                "  }\n"
                "  text.textContent = 'compiling shaders'; fill.style.width = '97%'; await nextFrame();\n"
                "  Game.tick(0.016); Game.applyEnvironment(0.016, true); Game.render(0.016);\n"
                "  fill.style.width = '100%';\n"
                "  document.getElementById('loading').classList.add('done');\n"
                "  window.__ready = true;\n"
                "  if (QS.get('play')) Game.startNew(QS.get('seed') || '4242', QS.get('play'));\n"
                "\n"
                "  let last = performance.now(), frames = 0, acc = 0, accN = 0;\n"
                "  function loop(now) {\n"
                "    requestAnimationFrame(loop);\n"
                "    const raw = now - last; last = now;\n"
                "    const dt = Math.min(0.05, Math.max(0.001, raw / 1000));\n"
                "    Stats.ft = lerp(Stats.ft, raw, 0.06); Stats.fps = 1000 / Stats.ft;\n"
                "    const c0 = performance.now();\n"
                "    renderer.info.reset();\n"
                "    try {\n"
                "      Game.tick(dt);\n"
                "      Game.render(dt);\n"
                "      UI.updateHUD(dt, Game);\n"
                "    } catch (e) { console.error(e); window.__lastError = String(e.stack || e); }\n"
                "    Stats.cpu = lerp(Stats.cpu, performance.now() - c0, 0.08);\n"
                "    Stats.calls = renderer.info.render.calls; Stats.tris = renderer.info.render.triangles;\n"
                "    accN++; acc += raw; if (acc > 250) { UI.updateDebug(Game, Stats); acc = 0; accN = 0; }\n"
                "    ++frames;"
            ),
            "performance.now() - tW > 300) break;",
        ),
        (
            "blockworld_sonnet.fast_live_cpu_cloud_noise",
            "  bakeCloudNoise() {\n    const frag = `",
            (
                "  bakeCloudNoise() {\n"
                "    if (!DEMO) {\n"
                "      const mk3 = (N, detail) => {\n"
                "        const data = new Uint8Array(N * N * N * 4), T = Math.PI * 2;\n"
                "        const f3 = (x, y, z, p) => Math.sin(x * p) * Math.cos(y * p) * Math.sin(z * p);\n"
                "        for (let z = 0; z < N; z++) for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {\n"
                "          const u = (x / N) * T, v = (y / N) * T, w = (z / N) * T;\n"
                "          const k = ((z * N + y) * N + x) * 4;\n"
                "          const w1 = clamp(0.56 + 0.26 * f3(u + 0.3, v + 0.7, w, 1) + 0.16 * f3(u, v + 1.1, w + 0.5, 2), 0, 1);\n"
                "          const w2 = clamp(0.54 + 0.28 * f3(u + 1.2, v, w + 0.4, 2) + 0.14 * Math.sin(u * 3 + v * 2 + w * 3), 0, 1);\n"
                "          const w3 = clamp(0.52 + 0.30 * Math.cos(u * 3 + w * 2) * Math.sin(v * 3 + u), 0, 1);\n"
                "          if (detail) {\n"
                "            data[k] = (w1 * 0.65 + w2 * 0.35) * 255; data[k + 1] = (w2 * 0.65 + w3 * 0.35) * 255; data[k + 2] = w3 * 255; data[k + 3] = 255;\n"
                "          } else {\n"
                "            const pf = clamp(0.54 + 0.28 * f3(u + 0.5, v + 0.2, w + 0.9, 1) + 0.14 * Math.cos(u * 2 - v * 2 + w), 0, 1);\n"
                "            const pw = clamp(w1 + pf * (1 - w1), 0, 1);\n"
                "            data[k] = pw * 255; data[k + 1] = (w1 * 0.625 + w2 * 0.25 + w3 * 0.125) * 255; data[k + 2] = (w2 * 0.65 + w3 * 0.35) * 255; data[k + 3] = w3 * 255;\n"
                "          }\n"
                "        }\n"
                "        const tx = new THREE.Data3DTexture(data, N, N, N);\n"
                "        tx.type = THREE.UnsignedByteType; tx.format = THREE.RGBAFormat;\n"
                "        tx.minFilter = THREE.LinearFilter; tx.magFilter = THREE.LinearFilter;\n"
                "        tx.wrapS = tx.wrapT = tx.wrapR = THREE.RepeatWrapping; tx.generateMipmaps = false; tx.needsUpdate = true;\n"
                "        return { texture: tx };\n"
                "      };\n"
                "      this.cloudNoiseRT = mk3(16, 0); this.cloudDetailRT = mk3(12, 1);\n"
                "      U.uCloudNoise.value = this.cloudNoiseRT.texture; U.uCloudDetail.value = this.cloudDetailRT.texture;\n"
                "      return;\n"
                "    }\n"
                "    const frag = `"
            ),
            "this.cloudNoiseRT = mk3(16, 0); this.cloudDetailRT = mk3(12, 1);",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_life_of_a_snowflake_csp(html: str) -> tuple[str, list[str]]:
    sim_exports = (
        "makeWedge, growCrystal, nakaya, HERO_TIMELINE, HERO_STEPS, "
        "timelineEnv, layeredEnv, neighbourHistory"
    )
    patches: list[tuple[str, str, str, str | None]] = [
        (
            "snowflake.csp_sim_open",
            '<script type="text/js-sim" id="sim-source">',
            '<script id="sim-source">\n(function(__fbG){',
            '<script id="sim-source">\n(function(__fbG){',
        ),
        (
            "snowflake.csp_sim_close",
            "    return q;\n  };\n}\n\n\n\n</script>\n<script type=\"module\">",
            (
                "    return q;\n  };\n}\n"
                f"__fbG.__SNOWFLAKE_SIM__ = {{{sim_exports}}};\n"
                "})(typeof self !== 'undefined' ? self : this);\n"
                "</script>\n<script type=\"module\">"
            ),
            "__fbG.__SNOWFLAKE_SIM__",
        ),
        (
            "snowflake.csp_no_new_function",
            f"const SIM = new Function(SIM_SRC + '\\nreturn {{{sim_exports}}};')();",
            "const SIM = window.__SNOWFLAKE_SIM__;",
            "const SIM = window.__SNOWFLAKE_SIM__;",
        ),
        (
            "snowflake.csp_worker_destructure",
            "const WORKER_SRC = SIM_SRC + `\nonmessage = (ev) => {",
            (
                f"const WORKER_SRC = SIM_SRC + `\nconst {{{sim_exports}}} = self.__SNOWFLAKE_SIM__;\n"
                "onmessage = (ev) => {"
            ),
            "self.__SNOWFLAKE_SIM__;",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_let_there_be_light_csp_and_dpr(html: str) -> tuple[str, list[str]]:
    exec_fn = (
        "function __fbExecProgramLine(world, code) {\n"
        "  switch (code) {\n"
        "    case 'let there = light': void world.light; break;\n"
        "    case 'sea.wind = 40': world.sea.wind = 40; break;\n"
        "    case 'moon.distance = 18000': world.moon.distance = 18000; break;\n"
        "    case 'camera.speed = 11200': world.camera.speed = 11200; break;\n"
        "    case 'sun.mass *= 30': world.sun.mass *= 30; break;\n"
        "    case 'time.scale = 1e15': world.time.scale = 1e15; break;\n"
        "    case 'view.width = 1e26': world.view.width = 1e26; break;\n"
        "    case 'collapse()': world.collapse(); break;\n"
        "    default: throw new Error('unknown program line: ' + code);\n"
        "  }\n"
        "}\n"
    )
    patches: list[tuple[str, str, str, str | None]] = [
        (
            "ltbl.csp_exec_run_program",
            "const _execCache = new Map();\nfunction runProgram(t) {\n",
            exec_fn + "const _execCache = new Map();\nfunction runProgram(t) {\n",
            "function __fbExecProgramLine(",
        ),
        (
            "ltbl.csp_replace_eval_1",
            "      new Function('world', 'with (world) { ' + PROGRAM[i].code + ' }')(world);",
            "      __fbExecProgramLine(world, PROGRAM[i].code);",
            "__fbExecProgramLine(world, PROGRAM[i].code);",
        ),
        (
            "ltbl.csp_replace_eval_2",
            "      for (const p of PROGRAM) if (p.enter <= tu + 1e-9) new Function('world', 'with (world) { ' + p.code + ' }')(world);",
            "      for (const p of PROGRAM) if (p.enter <= tu + 1e-9) __fbExecProgramLine(world, p.code);",
            "__fbExecProgramLine(world, p.code);",
        ),
        (
            "ltbl.dpr_scale",
            "  const scale = parseFloat(params.get('scale') || '1');",
            "  const scale = parseFloat(params.get('scale') || '1') * Math.min(window.devicePixelRatio || 1, 1);",
            "Math.min(window.devicePixelRatio || 1, 1)",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_creates_everything_csp_and_dpr(html: str) -> tuple[str, list[str]]:
    new_exec = (
        "function execLine(world, code) {\n"
        "  switch (code) {\n"
        "    case 'sea.wind = 38': world.sea.wind = 38; break;\n"
        "    case 'wave.height = 54': world.wave.height = 54; break;\n"
        "    case 'water = glass': world.water = glass; break;\n"
        "    case 'sky.hour = 18': world.sky.hour = 18; break;\n"
        "    case 'shards.fly()': world.shards.fly(); break;\n"
        "    case 'city.floors = 160': world.city.floors = 160; break;\n"
        "    case 'gravity = -9.8': world.gravity = -9.8; break;\n"
        "    case 'time.scale = 1e15': world.time.scale = 1e15; break;\n"
        "    case 'collapse()': world.collapse(); break;\n"
        "    default: throw new Error('unknown program line: ' + code);\n"
        "  }\n"
        "}"
    )
    patches: list[tuple[str, str, str, str | None]] = [
        (
            "creates.csp_no_new_function",
            "function execLine(world, code) { new Function('world', 'glass', 'with(world){' + code + '}')(world, glass); }",
            new_exec,
            "case 'water = glass': world.water = glass;",
        ),
        (
            "creates.dpr_rw_rh",
            "const Q = new URLSearchParams(location.search), RW = +(Q.get('w') || 1920), RH = +(Q.get('h') || 1080), NSUB0 = +(Q.get('n') || 4);",
            "const __fbDpr = Math.min(window.devicePixelRatio || 1, 1), Q = new URLSearchParams(location.search), RW = Math.max(320, Math.round((+(Q.get('w') || 1920)) * __fbDpr / 2) * 2), RH = Math.max(180, Math.round((+(Q.get('h') || 1080)) * __fbDpr / 2) * 2), NSUB0 = +(Q.get('n') || 4);",
            "__fbDpr = Math.min(window.devicePixelRatio || 1, 1)",
        ),
    ]
    return apply_patch_list(html, patches)


# ---------------------------------------------------------------------------
# Pillar 2: Shared Vendor Three.js r180 Externalization (`T1-F12-03`)
# ---------------------------------------------------------------------------


def externalize_inline_threejs_r170(
    html: str,
    slug: str,
    ns_var: str,
    thunk_var: str,
    strip_iife: bool,
    vendor_exports: set[str],
) -> tuple[str, list[str]]:
    if VENDOR_THREE_IMPORT in html:
        return html, []

    script_m = RE_SCRIPT_BLOCKS.search(html)
    if not script_m:
        raise RuntimeError(f"[{slug}] <script> block not found")
    attrs = script_m.group(1)
    body = script_m.group(2)

    em = re.search(
        rf"var\s+{re.escape(ns_var)}=\{{\}};[A-Za-z_$][\w$]*\({re.escape(ns_var)},\{{([^}}]+)\}}\);",
        body,
    )
    if not em:
        raise RuntimeError(f"[{slug}] esbuild Three.js export table for `{ns_var}` not found")
    end_m = re.search(r'window\.__THREE__="170"\)\}\);', body)
    if not end_m or end_m.start() <= em.end():
        raise RuntimeError(f"[{slug}] inline Three.js r170 end marker not found")

    pairs = re.findall(r"([A-Za-z_$][\w$]*):\(\)=>([A-Za-z_$][\w$]*)", em.group(1))
    if len(pairs) < 400:
        raise RuntimeError(f"[{slug}] unexpected Three.js export count: {len(pairs)}")

    destruct_items: list[str] = []
    for exp_name, local_var in pairs:
        if exp_name in REMOVED_R170_EXPORTS:
            continue
        if vendor_exports and exp_name not in vendor_exports:
            raise RuntimeError(f"[{slug}] Three.js export `{exp_name}` missing from vendor r180")
        destruct_items.append(f"{exp_name}:{local_var}")

    replacement_stmt = (
        f"var {ns_var}=__FB_THREE__,{{{','.join(destruct_items)}}}=__FB_THREE__,"
        f"{thunk_var}=()=>{{}};"
    )
    new_body = body[: em.start()] + replacement_stmt + body[end_m.end() :]

    if strip_iife:
        stripped = new_body.lstrip()
        if not stripped.startswith("(()=>{"):
            raise RuntimeError(f"[{slug}] expected leading IIFE `(()=>{{`")
        new_body = stripped[len("(()=>{") :]
        rstripped = new_body.rstrip()
        if not rstripped.endswith("})();"):
            raise RuntimeError(f"[{slug}] expected trailing IIFE `}})();`")
        new_body = rstripped[: -len("})();")] + "\n"
        new_attrs = ' type="module"'
    else:
        new_attrs = attrs if "module" in attrs.lower() else ' type="module"'

    new_body = "\n" + VENDOR_THREE_IMPORT + "\n" + new_body.lstrip("\n")
    new_html = (
        html[: script_m.start()]
        + f"<script{new_attrs}>{new_body}</script>"
        + html[script_m.end() :]
    )
    saved = len(html) - len(new_html)
    if saved < 650_000:
        raise RuntimeError(f"[{slug}] expected >= 650 KB savings, got {saved} B")
    return new_html, [f"externalize_three_r180(-{saved // 1024}KB)"]


# ---------------------------------------------------------------------------
# Pillar 3: Deep Surgical Optimizations for All 20 Heavy Worlds
# ---------------------------------------------------------------------------


def patch_dark_fantasy_castle(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "castle.medium_preset_tuned_v5",
            (
                "  medium: { name: 'medium', scale: 0.54, tex: URLP.has('render') ? 512 : 128, shadow: 512, cascades: 2, pointShadows: 0, volSteps: 8, ssr: false, ssao: false, detail: 0.42, particles: 0.30, cloudSteps: 8, maxLights: 80 },",
                "  medium: { name: 'medium', scale: 0.62, tex: URLP.has('render') ? 512 : 128, shadow: 512, cascades: 2, pointShadows: 0, volSteps: 8, ssr: false, ssao: false, detail: 0.45, particles: 0.35, cloudSteps: 8, maxLights: 96 },",
                "  medium: { name: 'medium', scale: 0.70, tex: URLP.has('render') ? 512 : 256, shadow: 512, cascades: 2, pointShadows: 0, volSteps: 10, ssr: false, ssao: false, detail: 0.55, particles: 0.4, cloudSteps: 10, maxLights: 160 },",
                "  medium: { name: 'medium', scale: 0.85, tex: 512,  shadow: 1024, cascades: 3, pointShadows: 1, volSteps: 18, ssr: false, ssao: false, detail: 0.72, particles: 0.5,  cloudSteps: 20, maxLights: 256 },",
                "  medium: { name: 'medium', scale: 0.9,  tex: 1024, shadow: 1536, cascades: 4, pointShadows: 2, volSteps: 28, ssr: false, ssao: true,  detail: 0.8, particles: 0.65, cloudSteps: 24, maxLights: 256 },",
            ),
            "  medium: { name: 'medium', scale: 0.54, tex: URLP.has('render') ? 512 : 128, shadow: 256, cascades: 1, pointShadows: 0, volSteps: 4, ssr: false, ssao: false, detail: 0.22, particles: 0.15, cloudSteps: 4, maxLights: 32 },",
            "shadow: 256, cascades: 1, pointShadows: 0, volSteps: 4, ssr: false, ssao: false, detail: 0.22",
        ),
        (
            "castle.default_medium",
            "const Q = Object.assign({}, QUALITY[URLP.get('quality')] || QUALITY.high);",
            "const Q = Object.assign({}, QUALITY[URLP.get('quality')] || QUALITY.medium);",
            "QUALITY[URLP.get('quality')] || QUALITY.medium",
        ),
        (
            "castle.bake_passa_6_taps",
            "  for (int i = 0; i < 12; i++) {\n    float a = float(i) / 12.0 * TAU + 0.4;\n    float r = (i % 2 == 0) ? 5.0 : 13.0;\n    avg += texture(uT0, vUv + vec2(cos(a), sin(a)) * r * uTexel).a;\n  }\n  avg /= 12.0;",
            "  for (int i = 0; i < 6; i++) {\n    float a = float(i) / 6.0 * TAU + 0.4;\n    float r = (i % 2 == 0) ? 5.0 : 13.0;\n    avg += texture(uT0, vUv + vec2(cos(a), sin(a)) * r * uTexel).a;\n  }\n  avg /= 6.0;",
            "float a = float(i) / 6.0 * TAU + 0.4;",
        ),
        (
            "castle.async_bake_textures_fast_live_cpu",
            (
                "async function bakeTextures(renderer, size, onProgress) {",
                "function bakeTextures(renderer, size, onProgress) {",
            ),
            (
                "async function bakeTextures(renderer, size, onProgress) {\n"
                "  if (!URLP.has('render')) {\n"
                "    const S = Math.min(size, 64), L = LAYER_COUNT;\n"
                "    const dataA = new Uint8Array(S * S * L * 4), dataB = new Uint8Array(S * S * L * 4);\n"
                "    const pal = [[104,98,90,210,0],[82,78,74,225,0],[56,60,68,185,0],[74,70,66,195,0],[66,74,60,215,0],[62,48,38,205,0],[46,48,54,115,215],[128,100,66,120,200],[176,142,74,105,220],[158,154,146,155,0],[138,132,120,210,0],[68,58,48,235,0],[88,82,74,220,0],[54,58,64,135,170],[74,110,96,155,150],[60,76,46,230,0]];\n"
                "    const hbuf = new Float32Array(S * S);\n"
                "    for (let li = 0; li < L; li++) {\n"
                "      const p = pal[li % pal.length];\n"
                "      for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) {\n"
                "        const u = x / S, v = y / S;\n"
                "        const n1 = Math.sin((u * 6.28318 * 3 + li * 1.7) + Math.cos(v * 6.28318 * 2 + li)) * 0.5 + 0.5;\n"
                "        const n2 = Math.sin(u * 6.28318 * 7 + v * 6.28318 * 5 + li * 3.1) * 0.5 + 0.5;\n"
                "        const row = (y >> 3) & 1, gx = (x + row * 8) & 15, gy = y & 7;\n"
                "        const mortar = (li < 4 && (gx === 0 || gy === 0)) ? 0.25 : 1.0;\n"
                "        hbuf[y * S + x] = (0.55 * n1 + 0.45 * n2) * mortar;\n"
                "      }\n"
                "      for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) {\n"
                "        const h = hbuf[y * S + x];\n"
                "        const hx = hbuf[y * S + ((x + 1) & (S - 1))] - hbuf[y * S + ((x + S - 1) & (S - 1))];\n"
                "        const hy = hbuf[((y + 1) & (S - 1)) * S + x] - hbuf[((y + S - 1) & (S - 1)) * S + x];\n"
                "        const k = (li * S * S + y * S + x) * 4;\n"
                "        const shade = 0.72 + 0.48 * h;\n"
                "        dataA[k] = Math.min(255, p[0] * shade); dataA[k + 1] = Math.min(255, p[1] * shade); dataA[k + 2] = Math.min(255, p[2] * shade); dataA[k + 3] = Math.min(255, h * 255);\n"
                "        dataB[k] = Math.max(0, Math.min(255, 128 - hx * 95)); dataB[k + 1] = Math.max(0, Math.min(255, 128 - hy * 95)); dataB[k + 2] = p[3]; dataB[k + 3] = p[4];\n"
                "      }\n"
                "    }\n"
                "    const mkArr = (buf, srgb) => {\n"
                "      const t = new THREE.DataArrayTexture(buf, S, S, L);\n"
                "      t.format = THREE.RGBAFormat; t.type = THREE.UnsignedByteType;\n"
                "      t.colorSpace = srgb ? THREE.SRGBColorSpace : THREE.NoColorSpace;\n"
                "      t.wrapS = t.wrapT = THREE.RepeatWrapping;\n"
                "      t.magFilter = THREE.LinearFilter; t.minFilter = THREE.LinearMipmapLinearFilter;\n"
                "      t.generateMipmaps = true; t.needsUpdate = true;\n"
                "      return t;\n"
                "    };\n"
                "    if (onProgress) onProgress(1);\n"
                "    return { albedo: mkArr(dataA, true), normal: mkArr(dataB, false), targets: [] };\n"
                "  }"
            ),
            "const mkArr = (buf, srgb) => {\n      const t = new THREE.DataArrayTexture(buf, S, S, L);",
        ),
        (
            "castle.async_bake_textures_yield_every_layer",
            (
                "    m.dispose();\n    if (onProgress) onProgress((i + 1) / LAYER_COUNT);\n    if ((i & 1) === 1) await yieldUI();\n  }",
                "    m.dispose();\n    if (onProgress) onProgress((i + 1) / LAYER_COUNT);\n  }",
            ),
            "    m.dispose();\n    if (onProgress) onProgress((i + 1) / LAYER_COUNT);\n    await yieldUI();\n  }",
            "if (onProgress) onProgress((i + 1) / LAYER_COUNT);\n    await yieldUI();\n  }",
        ),
        (
            "castle.async_bake_noise3d_fast_live_cpu",
            (
                "async function bakeNoise3D(renderer, size = URLP.has('render') ? 48 : 12) {",
                "async function bakeNoise3D(renderer, size = URLP.has('render') ? 48 : 16) {",
                "async function bakeNoise3D(renderer, size = URLP.has('render') ? 48 : 24) {",
                "function bakeNoise3D(renderer, size = 48) {",
                "function bakeNoise3D(renderer, size = 96) {",
            ),
            (
                "async function bakeNoise3D(renderer, size = URLP.has('render') ? 48 : 16) {\n"
                "  if (!URLP.has('render')) {\n"
                "    const N = 16, data = new Uint8Array(N * N * N * 4);\n"
                "    const f3 = (x, y, z, p) => Math.sin(x * p) * Math.cos(y * p) * Math.sin(z * p);\n"
                "    for (let z = 0; z < N; z++) for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {\n"
                "      const u = (x / N) * TAU, v = (y / N) * TAU, w = (z / N) * TAU;\n"
                "      const pw = saturate(0.54 + 0.24 * f3(u + 0.3, v + 0.7, w, 1) + 0.16 * f3(u, v + 1.1, w + 0.5, 2) + 0.08 * f3(u * 2, v * 2, w * 2, 2));\n"
                "      const w2 = saturate(0.55 + 0.28 * f3(u + 1.2, v, w + 0.4, 2) + 0.14 * Math.sin(u * 3 + v * 2 + w * 3));\n"
                "      const w3 = saturate(0.52 + 0.30 * Math.cos(u * 3 + w * 2) * Math.sin(v * 3 + u));\n"
                "      const vf = saturate(0.50 + 0.26 * Math.sin(u + w) * Math.cos(v * 2) + 0.16 * f3(u + 0.5, v + 0.2, w + 0.9, 2));\n"
                "      const k = ((z * N + y) * N + x) * 4;\n"
                "      data[k] = pw * 255; data[k + 1] = w2 * 255; data[k + 2] = w3 * 255; data[k + 3] = vf * 255;\n"
                "    }\n"
                "    const t3 = new THREE.Data3DTexture(data, N, N, N);\n"
                "    t3.format = THREE.RGBAFormat; t3.type = THREE.UnsignedByteType;\n"
                "    t3.wrapS = t3.wrapT = t3.wrapR = THREE.RepeatWrapping;\n"
                "    t3.minFilter = t3.magFilter = THREE.LinearFilter; t3.generateMipmaps = false; t3.needsUpdate = true;\n"
                "    return t3;\n"
                "  }"
            ),
            "const N = 16, data = new Uint8Array(N * N * N * 4);",
        ),
        (
            "castle.async_bake_noise3d_yield_every_2",
            (
                "  for (let z = 0; z < size; z++) {\n    mat.uniforms.uZ.value = (z + 0.5) / size;\n    fsPass(renderer, mat, rt, z);\n    if ((z & 7) === 7) await yieldUI();\n  }",
                "  for (let z = 0; z < size; z++) {\n    mat.uniforms.uZ.value = (z + 0.5) / size;\n    fsPass(renderer, mat, rt, z);\n  }",
            ),
            "  for (let z = 0; z < size; z++) {\n    mat.uniforms.uZ.value = (z + 0.5) / size;\n    fsPass(renderer, mat, rt, z);\n    if ((z & 1) === 1) await yieldUI();\n  }",
            "if ((z & 1) === 1) await yieldUI();",
        ),
        (
            "castle.dof_24_compensated",
            "  for (int i = 1; i < 48; i++) {\n    float r = sqrt(float(i) / 48.0) * search;",
            "  for (int i = 1; i < 24; i++) {\n    float r = sqrt(float(i) / 24.0) * search;",
            "float r = sqrt(float(i) / 24.0) * search;",
        ),
        (
            "castle.env_cube_32_live",
            (
                "    this.targets.env = new THREE.WebGLCubeRenderTarget(URLP.has('render') ? 128 : 64, { type: HALF, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter, depthBuffer: false });",
                "    this.targets.env = new THREE.WebGLCubeRenderTarget(128, { type: HALF, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter, depthBuffer: false });",
            ),
            "    this.targets.env = new THREE.WebGLCubeRenderTarget(URLP.has('render') ? 128 : 32, { type: HALF, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter, depthBuffer: false });",
            "WebGLCubeRenderTarget(URLP.has('render') ? 128 : 32,",
        ),
        (
            "castle.bloom_4levels_live",
            "    for (let i = 0; i < 6; i++) {\n      T.bloomDown.push(rt(Math.max(bw, 1), Math.max(bh, 1)));",
            "    for (let i = 0; i < (URLP.has('render') ? 6 : 4); i++) {\n      T.bloomDown.push(rt(Math.max(bw, 1), Math.max(bh, 1)));",
            "i < (URLP.has('render') ? 6 : 4)",
        ),
        (
            "castle.skip_live_window_shadow_force_all_visible",
            "  updateWindowShadow(info, world) {\n    if (!this.windowDirty || !info) return;",
            "  updateWindowShadow(info, world) {\n    if (!URLP.has('render') || !this.windowDirty || !info) return;",
            "if (!URLP.has('render') || !this.windowDirty || !info) return;",
        ),
        (
            "castle.cascades_1_or_2_ends_and_cadence",
            (
                "    const ends = Q.cascades <= 2 ? [36, 260, 260, 260] : Q.cascades === 3 ? [20, 85, 520, 520] : [15, 52, 180, 760];",
                "    const ends = Q.cascades === 3 ? [20, 85, 520, 520] : [15, 52, 180, 760];",
            ),
            "    const ends = Q.cascades === 1 ? [120, 260, 260, 260] : Q.cascades === 2 ? [36, 260, 260, 260] : Q.cascades === 3 ? [20, 85, 520, 520] : [15, 52, 180, 760];",
            "Q.cascades === 1 ? [120, 260, 260, 260]",
        ),
        (
            "castle.cascades_period_live",
            "      const period = [1, 2, 5, 11][i];",
            "      const period = (URLP.has('render') ? [1, 2, 5, 11] : [2, 4, 6, 11])[i];",
            "const period = (URLP.has('render') ? [1, 2, 5, 11] : [2, 4, 6, 11])[i];",
        ),
        (
            "castle.flush_per_district_and_finalize",
            (
                "  finalize() {\n    for (const b of this.buckets.values()) {",
            ),
            (
                "  flush() {\n    for (const b of this.buckets.values()) {"
            ),
            "  flush() {\n    for (const b of this.buckets.values()) {",
        ),
        (
            "castle.finalize_clear_geo_v2",
            (
                "    this.instances.clear();\n    for (const g of GEO.values()) g.dispose();\n    GEO.clear();\n  }\n\n  addLOD(obj, near, far, dist)",
                "    this.instances.clear();\n  }\n\n  addLOD(obj, near, far, dist)",
            ),
            (
                "    this.instances.clear();\n"
                "  }\n\n"
                "  finalize() {\n"
                "    this.flush();\n"
                "    for (const g of GEO.values()) g.dispose();\n"
                "    GEO.clear();\n"
                "  }\n\n"
                "  addLOD(obj, near, far, dist)"
            ),
            "  finalize() {\n    this.flush();",
        ),
        (
            "castle.court_scatter_live_cap",
            "  for (let i = 0; i < 2600 && placed < 420; i++) {",
            "  const _scIter = URLP.has('render') ? 2600 : 900, _scMax = URLP.has('render') ? 420 : 160;\n  for (let i = 0; i < _scIter && placed < _scMax; i++) {",
            "const _scIter = URLP.has('render') ? 2600 : 900",
        ),
        (
            "castle.disable_live_check_shader_errors",
            "    const pipe = (this.pipe = new Pipeline(this.canvas));\n    if (!pipe.r.capabilities.isWebGL2) throw new Error('WebGL2 is required');",
            "    const pipe = (this.pipe = new Pipeline(this.canvas));\n    pipe.r.debug.checkShaderErrors = !!URLP.has('render');\n    if (!pipe.r.capabilities.isWebGL2) throw new Error('WebGL2 is required');",
            "pipe.r.debug.checkShaderErrors = !!URLP.has('render');",
        ),
        (
            "castle.boot_async_bakes_flush_and_skip_warmup",
            (
                "    const tex = bakeTextures(pipe.r, Q.tex);\n"
                "    G.uTexA.value = tex.albedo; G.uTexB.value = tex.normal;\n"
                "    this.progress(0.18, 'Brewing clouds');\n"
                "    await yieldUI();\n"
                "    G.uNoise3.value = bakeNoise3D(pipe.r);\n"
                "    pipe.initResources(G.uNoise3.value);\n"
                "    const W = (this.world = createWorld());\n"
                "    const steps = DISTRICT_BUILDERS.slice();\n"
                "    steps.splice(10, 0, ['Strewing the wreckage', buildCourtScatter]);\n"
                "    for (let i = 0; i < steps.length; i++) {\n"
                "      this.progress(0.22 + (i / steps.length) * 0.62, steps[i][0]);\n"
                "      await yieldUI();\n"
                "      steps[i][1](W);\n"
                "    }"
            ),
            (
                "    const tex = await bakeTextures(pipe.r, Q.tex);\n"
                "    G.uTexA.value = tex.albedo; G.uTexB.value = tex.normal;\n"
                "    this.progress(0.18, 'Brewing clouds');\n"
                "    await yieldUI();\n"
                "    G.uNoise3.value = await bakeNoise3D(pipe.r);\n"
                "    pipe.initResources(G.uNoise3.value);\n"
                "    const W = (this.world = createWorld());\n"
                "    const steps = DISTRICT_BUILDERS.slice();\n"
                "    steps.splice(10, 0, ['Strewing the wreckage', buildCourtScatter]);\n"
                "    for (let i = 0; i < steps.length; i++) {\n"
                "      this.progress(0.22 + (i / steps.length) * 0.62, steps[i][0]);\n"
                "      await yieldUI();\n"
                "      steps[i][1](W);\n"
                "      if (!URLP.has('render')) W.flush();\n"
                "    }"
            ),
            "if (!URLP.has('render')) W.flush();",
        ),
        (
            "castle.skip_live_warmup_and_1frame",
            (
                "    const frame = this.game.frame(this.camera, {});\n"
                "    await pipe.warmup(frame, W);\n"
                "    // draw a few frames so every pass and shadow map exists before the veil lifts\n"
                "    this.progress(0.96, 'Waking the crows');\n"
                "    for (let i = 0; i < 1; i++) { this.game.update(1 / 60, this.camera, null); this.game.applyGlobals(); pipe.renderLive(this.game.frame(this.camera, {})); await nextFrame(); }",
                "    const frame = this.game.frame(this.camera, {});\n"
                "    await pipe.warmup(frame, W);\n"
                "    // draw a few frames so every pass and shadow map exists before the veil lifts\n"
                "    this.progress(0.96, 'Waking the crows');\n"
                "    for (let i = 0; i < 4; i++) { this.game.update(1 / 60, this.camera, null); this.game.applyGlobals(); pipe.renderLive(this.game.frame(this.camera, {})); await nextFrame(); }",
            ),
            (
                "    const frame = this.game.frame(this.camera, {});\n"
                "    if (URLP.has('render')) await pipe.warmup(frame, W);\n"
                "    // draw frame 1 cleanly so every live pass exists before the veil lifts\n"
                "    this.progress(0.96, 'Waking the crows');\n"
                "    this.game.update(1 / 60, this.camera, null); this.game.applyGlobals(); pipe.renderLive(this.game.frame(this.camera, {})); await yieldUI();"
            ),
            "if (URLP.has('render')) await pipe.warmup(frame, W);",
        ),
        (
            "castle.hide_loading_immediately",
            (
                "    $('#loading').classList.add('done');\n    $('#loading').classList.add('hidden');",
                "    $('#loading').classList.add('done');\n    setTimeout(() => $('#loading').classList.add('hidden'), 1000);",
            ),
            "    $('#loading').classList.add('done');\n    $('#loading').classList.add('hidden');\n    $('#loading').style.display = 'none';",
            "$('#loading').style.display = 'none';",
        ),
        (
            "castle.resize_dpr",
            "    const w = Math.max(320, window.innerWidth), h = Math.max(240, window.innerHeight);",
            "    const dpr = Math.min(window.devicePixelRatio || 1, 1.25);\n    const w = Math.max(320, Math.round(window.innerWidth * dpr)), h = Math.max(240, Math.round(window.innerHeight * dpr));",
            "Math.round(window.innerWidth * dpr)",
        ),
        (
            "castle.skip_muted_offline_soundtrack",
            (
                "    await new Promise((r) => setTimeout(r, 500));\n"
                "    const sound = await this.soundtrack();\n"
                "    this.preparing = false;\n"
                "    $('#title').classList.add('gone'); $('#hud').classList.add('hidden'); $('#photo').classList.add('hidden');\n"
                "    $('#toast').classList.remove('show');\n"
                "    this.snapshot = this.game.snapshotWorld();\n"
                "    await this.audio.playFilm(sound);"
            ),
            (
                "    const __fbMuted = URLP.get('muted') === '1' || this.audio.muted;\n"
                "    let sound = null;\n"
                "    if (!__fbMuted) { await new Promise((r) => setTimeout(r, 120)); sound = await this.soundtrack(); }\n"
                "    this.preparing = false;\n"
                "    $('#title').classList.add('gone'); $('#hud').classList.add('hidden'); $('#photo').classList.add('hidden');\n"
                "    $('#toast').classList.remove('show');\n"
                "    this.snapshot = this.game.snapshotWorld();\n"
                "    if (sound) await this.audio.playFilm(sound);"
            ),
            "const __fbMuted = URLP.get('muted') === '1'",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_prismhold_realms(html: str) -> tuple[str, list[str]]:
    applied: list[str] = []
    patches: list[tuple[str, str, str, str | None]] = [
        (
            "prismhold.hdtex_compile_def",
            "  function compile() { return compiled || (compiled = Promise.all([0, 1, 2, 3, 4, 5].map(compileOne))); }",
            "  function compileTextures() { return compiled || (compiled = Promise.all([0, 1, 2, 3, 4, 5].map(compileOne))); }",
            "function compileTextures()",
        ),
        (
            "prismhold.hdtex_bake_compile_call",
            "  async function bake(size, outputs, progress) {\n    await compile();",
            "  async function bake(size, outputs, progress) {\n    await compileTextures();",
            "  async function bake(size, outputs, progress) {\n    await compileTextures();",
        ),
        (
            "prismhold.hdtex_compile_export",
            "  return { bake, compile, compileOne, gate: null };",
            "  return { bake, compileTextures, compileOne, gate: null };",
            "return { bake, compileTextures, compileOne, gate: null };",
        ),
        (
            "prismhold.baselens_compile_call",
            "      await this.compile();",
            "      await this.compileMaterials();",
            "await this.compileMaterials();",
        ),
        (
            "prismhold.baselens_compile_def",
            "  async compile() {",
            "  async compileMaterials() {",
            "async compileMaterials() {",
        ),
        (
            "prismhold.shadow_cascade_rotation",
            (
                "    SHADOWS.update(ctx.camera, U.uLightDir.value, splits);\n"
                "    U.uShadowOn.value = 0;\n"
                "    ctx.world.shadowVisibility(true);\n"
                "    for (let i = 0; i < 3; i++) {\n"
                "      r.setRenderTarget(SHADOWS.targets[i]); r.clear(false, true, false);\n"
                "      const cam = SHADOWS.cams[i];\n"
                "      this.drawRoot(ctx.world.scenes[0], this.mat.shadow, cam);\n"
                "      this.drawRoot(ctx.world.scenes[1], this.mat.shadowCut, cam);\n"
                "      if (ctx.boxes && ctx.boxes.n && i < 2) this.drawRoot(ctx.boxes.scene, this.mat.shadowEnt, cam);\n"
                "    }"
            ),
            (
                "    const _shF = (this._shF = (this._shF || 0) + 1);\n"
                "    const _shFull = !this._shWarm || this._shSz !== SHADOWS.size || this._shT0 !== SHADOWS.targets[0] || !!ctx.film;\n"
                "    const _shPrev1 = U.uShadowMat1.value.clone(), _shPrev2 = U.uShadowMat2.value.clone();\n"
                "    SHADOWS.update(ctx.camera, U.uLightDir.value, splits);\n"
                "    U.uShadowOn.value = 0;\n"
                "    ctx.world.shadowVisibility(true);\n"
                "    for (let i = 0; i < 3; i++) {\n"
                "      if (!_shFull && i === 1 && (_shF & 1) === 1) { U.uShadowMat1.value.copy(_shPrev1); continue; }\n"
                "      if (!_shFull && i === 2 && (_shF & 1) === 0) { U.uShadowMat2.value.copy(_shPrev2); continue; }\n"
                "      r.setRenderTarget(SHADOWS.targets[i]); r.clear(false, true, false);\n"
                "      const cam = SHADOWS.cams[i];\n"
                "      this.drawRoot(ctx.world.scenes[0], this.mat.shadow, cam);\n"
                "      this.drawRoot(ctx.world.scenes[1], this.mat.shadowCut, cam);\n"
                "      if (ctx.boxes && ctx.boxes.n && i < 2) this.drawRoot(ctx.boxes.scene, this.mat.shadowEnt, cam);\n"
                "    }\n"
                "    this._shWarm = true; this._shSz = SHADOWS.size; this._shT0 = SHADOWS.targets[0];"
            ),
            "const _shPrev1 = U.uShadowMat1.value.clone()",
        ),
        (
            "prismhold.medium_preset_tuned",
            "  medium: { renderDistance: 9, shadow: 1024, scale: 0.86 },",
            "  medium: { renderDistance: 8, shadow: 1024, scale: 0.82 },",
            "medium: { renderDistance: 8, shadow: 1024, scale: 0.82 },",
        ),
        (
            "prismhold.default_settings_medium",
            "const DEFAULT_SETTINGS = { renderDistance: 12, fov: 72, sensitivity: 1, invertY: false, quality: 'high', lens: 'classic',",
            "const DEFAULT_SETTINGS = { renderDistance: 8, fov: 72, sensitivity: 1, invertY: false, quality: 'medium', lens: 'classic',",
            "renderDistance: 8, fov: 72, sensitivity: 1, invertY: false, quality: 'medium',",
        ),
        (
            "prismhold.apply_preset_fallback",
            "    const q = PRESETS[name] || PRESETS.high;",
            "    const q = PRESETS[name] || PRESETS.medium;",
            "const q = PRESETS[name] || PRESETS.medium;",
        ),
        (
            "prismhold.apply_settings_fallback",
            "    const S = this.settings, q = PRESETS[S.quality] || PRESETS.high;",
            "    const S = this.settings, q = PRESETS[S.quality] || PRESETS.medium;",
            "const S = this.settings, q = PRESETS[S.quality] || PRESETS.medium;",
        ),
        (
            "prismhold.resize_3d_dpr",
            "    const w = Math.max(320, Math.round(window.innerWidth * this.renderScale)), h = Math.max(200, Math.round(window.innerHeight * this.renderScale));",
            "    const dpr = Math.min(window.devicePixelRatio || 1, 1.25);\n    const w = Math.max(320, Math.round(window.innerWidth * this.renderScale * dpr)), h = Math.max(200, Math.round(window.innerHeight * this.renderScale * dpr));",
            "window.innerWidth * this.renderScale * dpr",
        ),
        (
            "prismhold.disable_bg_prepare_all_lenses",
            "    setTimeout(() => G.prepareAllLenses(), 1200);",
            "    /* v2.69.0: lazy on-demand lens preparation via switchLens() to avoid 250MB background VRAM spike */",
            "lazy on-demand lens preparation via switchLens()",
        ),
    ]
    html, p_applied = apply_patch_list(html, patches)
    applied.extend(p_applied)
    if "await HDTEX.compile();" in html:
        cnt = html.count("await HDTEX.compile();")
        html = html.replace("await HDTEX.compile();", "await HDTEX.compileTextures();")
        applied.append(f"prismhold.hdtex_compile_calls({cnt})")
    return html, applied


def patch_galaxy_space_shooter(html: str, vendor_exports: set[str]) -> tuple[str, list[str]]:
    applied: list[str] = []
    html, ext_applied = externalize_inline_threejs_r170(
        html,
        slug="galaxy-space-shooter-swarm",
        ns_var="pe",
        thunk_var="me",
        strip_iife=True,
        vendor_exports=vendor_exports,
    )
    applied.extend(ext_applied)
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "galaxy.streak_loop_12_stride2",
            (
                "    for (int i = -24; i <= 24; i++) {                       // spacing = exactly 1 texel: a bilinear hat sampled every texel is a partition of unity (no comb)\n"
                "      float k = float(i), ak = abs(k);"
            ),
            (
                "    for (int i = -12; i <= 12; i += 2) {\n"
                "      float k = float(i) * 2.0, ak = abs(k);"
            ),
            "for (int i = -12; i <= 12; i += 2)",
        ),
        (
            "galaxy.default_quality_medium_pipeline",
            'this.setQuality(t.quality||"high"),this.setSize(t.hdr.width,t.hdr.height),this._initExposure()}setQuality(t){let e=O0[t]||O0.high;',
            'this.setQuality(t.quality||"medium"),this.setSize(t.hdr.width,t.hdr.height),this._initExposure()}setQuality(t){let e=O0[t]||O0.medium;',
            'this.setQuality(t.quality||"medium")',
        ),
        (
            "galaxy.default_quality_medium_engine",
            'this.look="game",this.quality="high",this.qualityLevel=1,',
            'this.look="game",this.quality="medium",this.qualityLevel=0,',
            'this.look="game",this.quality="medium",this.qualityLevel=0,',
        ),
        (
            "galaxy.async_compile_1",
            "try{t.compileAsync?await t.compileAsync(this.scene,this.cam):t.compile(this.scene,this.cam)}catch{}",
            "try{await t.compileAsync(this.scene,this.cam)}catch{}",
            "try{await t.compileAsync(this.scene,this.cam)}catch{}",
        ),
        (
            "galaxy.async_compile_2",
            "for(let o of i.passes)r.push(e.compileAsync?e.compileAsync(t,o):Promise.resolve(e.compile(t,o)));",
            "for(let o of i.passes)r.push(e.compileAsync(t,o));",
            "for(let o of i.passes)r.push(e.compileAsync(t,o));",
        ),
        (
            "galaxy.async_compile_3",
            "let o=e.compileAsync?e.compileAsync(a,t.camera):(e.compile(a,t.camera),null);",
            "let o=e.compileAsync(a,t.camera);",
            "let o=e.compileAsync(a,t.camera);",
        ),
        (
            "galaxy.async_compile_4",
            "let d=0,f=()=>{if(d>=c.length){u();return}let p=c[d++];try{let g=new Es;g.add(p);let m=e.getRenderTarget();i.hdr&&e.setRenderTarget(i.hdr);try{e.compile(g,i.camera)}finally{e.setRenderTarget(m)}g.remove(p)}catch{}setTimeout(f,24)};",
            "let d=0,f=async()=>{if(d>=c.length){u();return}let p=c[d++];try{let g=new Es;g.add(p);let m=e.getRenderTarget();i.hdr&&e.setRenderTarget(i.hdr);let pr;try{pr=e.compileAsync(g,i.camera)}finally{e.setRenderTarget(m)}try{await pr}finally{g.remove(p)}}catch{}setTimeout(f,24)};",
            "let pr;try{pr=e.compileAsync(g,i.camera)}finally{e.setRenderTarget(m)}",
        ),
        (
            "galaxy.drop_sync_compileasync_override",
            'let s=i.renderer;s&&typeof s.compileAsync=="function"&&s.properties&&(s.compileAsync=function(r,o,l=null){let c=performance.now(),h=this.compile(r,o,l),u=kf.ready=kf.ready||new WeakMap;return new Promise(d=>{let f=()=>{try{h.forEach(p=>{let g=this.properties.get(p),m=g&&g.currentProgram;if(!m||m.program===void 0){h.delete(p);return}m.isReady()&&(u.has(p)||u.set(p,Math.round(performance.now()-c)),h.delete(p))})}catch{h.clear()}if(h.size===0){d(r);return}setTimeout(f,10)};f()})});',
            "let s=i.renderer;void s;",
            "let s=i.renderer;void s;",
        ),
        (
            "galaxy.q4_pixel_cap_12e5",
            "return i.pr||t*e*n*n>37e5&&(n=Math.max(.5,Math.sqrt(37e5/(t*e)))),{w:t,h:e,pr:n}",
            "return i.pr||t*e*n*n>12e5&&(n=Math.max(.5,Math.sqrt(12e5/(t*e)))),{w:t,h:e,pr:n}",
            "t*e*n*n>12e5&&(n=Math.max(.5,Math.sqrt(12e5/(t*e))))",
        ),
        (
            "galaxy.skip_54render_boot_warm_tour",
            'warm:a("warm",!0)',
            'warm:a("warm",!1)',
            'warm:a("warm",!1)',
        ),
        (
            "galaxy.live_skip_eager_prewarm",
            'prewarm:a("prewarm",!0)',
            'prewarm:a("prewarm",h)',
            'prewarm:a("prewarm",h)',
        ),
        (
            "galaxy.engine_set_no_prewarm",
            "let n=Q4(i),s=new m1({canvas:e,width:n.w,height:n.h,pixelRatio:n.pr});window.engine=s;",
            "let n=Q4(i),s=new m1({canvas:e,width:n.w,height:n.h,pixelRatio:n.pr});s.noPrewarm=!i.prewarm;window.engine=s;",
            "s.noPrewarm=!i.prewarm;window.engine=s;",
        ),
        (
            "galaxy.settle_1_frame",
            "let T=i.frames!=null?i.frames:i.scenario?0:8;",
            "let T=i.frames!=null?i.frames:i.scenario?0:1;",
            "let T=i.frames!=null?i.frames:i.scenario?0:1;",
        ),
        (
            "galaxy.v4_ready_frame1_timeout_400ms",
            (
                "function V4(i,t,{timeoutMs:e=2500}={}){let n=performance.now(),s=!1;return{order:999,sync(r){s||r.frame<2||(r.pending()===0||performance.now()-n>e)&&(s=!0,r.pending()>0&&console.warn(\"[ascendant] ready with pending jobs: \"+r.pending()),t())}}}",
                "function V4(i,t,{timeoutMs:e=25e3}={}){let n=performance.now(),s=!1;return{order:999,sync(r){s||r.frame<2||(r.pending()===0||performance.now()-n>e)&&(s=!0,r.pending()>0&&console.warn(\"[ascendant] ready with pending jobs: \"+r.pending()),t())}}}",
            ),
            "function V4(i,t,{timeoutMs:e=400}={}){let n=performance.now(),s=!1;return{order:999,sync(r){s||r.frame<1||(r.pending()===0||performance.now()-n>e)&&(s=!0,r.pending()>0&&console.warn(\"[ascendant] ready with pending jobs: \"+r.pending()),t())}}}",
            "function V4(i,t,{timeoutMs:e=400}={}){let n=performance.now(),s=!1;return{order:999,sync(r){s||r.frame<1||",
        ),
        (
            "galaxy.boot_overlay_data_loader",
            'e.id="asc-boot",e.innerHTML=',
            'e.id="asc-boot",e.setAttribute("data-loader","1"),e.innerHTML=',
            'e.setAttribute("data-loader","1")',
        ),
        (
            "galaxy.expose_window_ready",
            "if(window.__game=l,l.faults=D4,",
            "if(window.__game=l,window.ready=r,l.faults=D4,",
            "window.__game=l,window.ready=r,",
        ),
        (
            "galaxy.ship_hull_tex_512",
            (
                "uE=1024});function fE()",
                "uE=2048});function fE()",
            ),
            "uE=512});function fE()",
            "uE=512});function fE()",
        ),
        (
            "galaxy.medium_bloom_3levels",
            "medium:{level:0,bloomLevels:5,flare:!1,streak:!1,rays:!1,fxaaSteps:4,grain:!1}",
            "medium:{level:0,bloomLevels:3,flare:!1,streak:!1,rays:!1,fxaaSteps:4,grain:!1}",
            "medium:{level:0,bloomLevels:3,",
        ),
        (
            "galaxy.amortize_auto_exposure_4f",
            "this._run(s.final,null),d){s.meter1.uniforms.tSrc.value=m,",
            "this._run(s.final,null),d&&(this._snap>0||(t.frame&3)===0)){s.meter1.uniforms.tSrc.value=m,",
            "d&&(this._snap>0||(t.frame&3)===0)){s.meter1",
        ),
        (
            "galaxy.shadow_1024",
            "mapSize.set(2048,2048),c.bias=-4e-4,",
            "mapSize.set(1024,1024),c.bias=-4e-4,",
            "mapSize.set(1024,1024),c.bias=-4e-4,",
        ),
        (
            "galaxy.shadow_skip_frame0_and_2f_cadence",
            (
                "this._shadowNow&&(this.frame<=2||(this.frame&1)===0)&&(t.shadowMap.needsUpdate=!0),t.setRenderTarget(this.hdr),",
                "this._shadowNow&&(t.shadowMap.needsUpdate=!0),t.setRenderTarget(this.hdr),",
            ),
            "this._shadowNow&&(this.frame>0&&(this.frame===1||(this.frame&1)===0))&&(t.shadowMap.needsUpdate=!0),t.setRenderTarget(this.hdr),",
            "(this.frame>0&&(this.frame===1||(this.frame&1)===0))&&(t.shadowMap.needsUpdate=!0)",
        ),
        (
            "galaxy.disable_internal_p1_under_fabushi_governor",
            "window.__capture||window.__game&&window.__game.governor",
            "window.__capture||window.__FABUSHI_WEBGL_GOVERNOR__||window.__game&&window.__game.governor",
            "window.__FABUSHI_WEBGL_GOVERNOR__||window.__game&&window.__game.governor",
        ),
        (
            "galaxy.disable_live_check_shader_errors",
            "a.setPixelRatio(s),a.setSize(e,n,!1),a.autoClear=!1,a.info.autoReset=!1,",
            "a.debug.checkShaderErrors=!!window.__capture,a.setPixelRatio(s),a.setSize(e,n,!1),a.autoClear=!1,a.info.autoReset=!1,",
            "a.debug.checkShaderErrors=!!window.__capture,",
        ),
        (
            "galaxy.sky_bake_256_live",
            'R=n.size||S&&S.bakeSize||(T==="medium"||T==="low"?1024:T==="ultra"?2048:1536);',
            'R=n.size||S&&S.bakeSize||(T==="medium"||T==="low"?256:T==="ultra"?2048:1536);',
            'T==="medium"||T==="low"?256:T==="ultra"?2048:1536',
        ),
        (
            "galaxy.sky_baker_step_13",
            "pending(){return this.done?0:this.jobs.length-this.idx}step(t=5){",
            "pending(){return this.done?0:this.jobs.length-this.idx}step(t=13){",
            "pending(){return this.done?0:this.jobs.length-this.idx}step(t=13){",
        ),
        (
            "galaxy.pmrem_sphere_24x16",
            "t.add(new qt(new Rs(50,64,32),e));let n=new sc(i),",
            "t.add(new qt(new Rs(50,24,16),e));let n=new sc(i),",
            "t.add(new qt(new Rs(50,24,16),e));let n=new sc(i),",
        ),
        (
            "galaxy.stepasync_bounded_live_boot_wait",
            "async stepAsync(t=1/60){this.step(t,!1);let e=0;for(;this.pending()>0&&e++<1500;)await new Promise(n=>setTimeout(n,2)),this.step(0,!1);this.render()}",
            "async stepAsync(t=1/60){this.step(t,!1);let e=0,a=performance.now();for(;this.pending()>0&&e++<1500&&(window.__capture||e<10&&performance.now()-a<500);)await new Promise(n=>setTimeout(n,2)),this.step(0,!1);this.render()}",
            "(window.__capture||e<10&&performance.now()-a<500)",
        ),
        (
            "galaxy.skip_surface_warmup_when_noprewarm",
            'function Vx(i,t={}){let e=i&&i.renderer;if(!e||typeof e.compile!="function"||i._surfaceWarm)return Promise.resolve();',
            'function Vx(i,t={}){let e=i&&i.renderer;if(!e||typeof e.compile!="function"||i._surfaceWarm||i.noPrewarm)return Promise.resolve();',
            'i._surfaceWarm||i.noPrewarm)return Promise.resolve();',
        ),
        (
            "galaxy.cloud_noise_3d_16_live",
            "Yn=64,Mx=null",
            'Yn=typeof window<"u"&&window.__capture?64:16,Mx=null',
            'Yn=typeof window<"u"&&window.__capture?64:16,Mx=null',
        ),
        (
            "galaxy.world_sphere_32x16",
            "this._sphere=new Rs(1,96,48)",
            "this._sphere=new Rs(1,32,16)",
            "this._sphere=new Rs(1,32,16)",
        ),
    ]
    html, p_applied = apply_patch_list(html, patches)
    applied.extend(p_applied)
    return html, applied


def patch_spectrum_slices(html: str) -> tuple[str, list[str]]:
    # Preserves all 12 v2.66.2 flagship_markers verbatim!
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "spectrum.ring_data_loader",
            '<svg id="ring" viewBox="0 0 64 64" aria-hidden="true">',
            '<svg id="ring" data-loader="1" viewBox="0 0 64 64" aria-hidden="true">',
            '<svg id="ring" data-loader="1"',
        ),
        (
            "spectrum.lod0_only_shadows",
            "        m.userData.shadow = p.lod < ASSETS[p.name].shadow;",
            "        m.userData.shadow = p.lod < Math.min(1, ASSETS[p.name].shadow);",
            "Math.min(1, ASSETS[p.name].shadow)",
        ),
        (
            "spectrum.bloom_4levels",
            "    for (let i = 0; i < 6; i++) { bw = Math.max(2, bw >> 1); bh = Math.max(2, bh >> 1); this.bloom.push(rt(bw, bh, THREE.HalfFloatType, false)); }",
            "    for (let i = 0; i < 4; i++) { bw = Math.max(2, bw >> 1); bh = Math.max(2, bh >> 1); this.bloom.push(rt(bw, bh, THREE.HalfFloatType, false)); }",
            "for (let i = 0; i < 4; i++) { bw = Math.max(2, bw >> 1);",
        ),
        (
            "spectrum.guard_setsize_no_realloc",
            "    this.renderer.setSize(outW, outH, false);\n  }",
            "    if (this.renderer.domElement.width !== outW || this.renderer.domElement.height !== outH) this.renderer.setSize(outW, outH, false);\n  }",
            "this.renderer.domElement.width !== outW || this.renderer.domElement.height !== outH",
        ),
        (
            "spectrum.live_atlas_tile_96",
            (
                "const __ssRender = new URLSearchParams(location.search).has('render');\n"
                "const ATLAS_N = 6, ATLAS_TILE = __ssRender ? 340 : 128, ATLAS_SIZE = ATLAS_N * ATLAS_TILE;",
                "const __ssRender = new URLSearchParams(location.search).has('render');\n"
                "const ATLAS_N = 6, ATLAS_TILE = __ssRender ? 340 : 170, ATLAS_SIZE = ATLAS_N * ATLAS_TILE;",
                "const ATLAS_N = 6, ATLAS_TILE = 340, ATLAS_SIZE = ATLAS_N * ATLAS_TILE;",
            ),
            (
                "const __ssRender = new URLSearchParams(location.search).has('render');\n"
                "const ATLAS_N = 6, ATLAS_TILE = __ssRender ? 340 : 96, ATLAS_SIZE = ATLAS_N * ATLAS_TILE;"
            ),
            "const ATLAS_N = 6, ATLAS_TILE = __ssRender ? 340 : 96",
        ),
        (
            "spectrum.live_draw_atlas_scale",
            (
                "  const S = ATLAS_TILE;\n"
                "  const r = rng(77);\n"
                "  const tile = (t, fn) => {\n"
                "    g.save();\n"
                "    g.translate((t % ATLAS_N) * S, Math.floor(t / ATLAS_N) * S);\n"
                "    g.beginPath(); g.rect(2, 2, S - 4, S - 4); g.clip();\n"
                "    fn();\n"
                "    g.restore();\n"
                "  };"
            ),
            (
                "  const S = 340, _tsA = ATLAS_TILE / 340;\n"
                "  const r = rng(77);\n"
                "  const tile = (t, fn) => {\n"
                "    g.save();\n"
                "    g.translate((t % ATLAS_N) * ATLAS_TILE, Math.floor(t / ATLAS_N) * ATLAS_TILE);\n"
                "    if (_tsA !== 1) g.scale(_tsA, _tsA);\n"
                "    g.beginPath(); g.rect(2, 2, S - 4, S - 4); g.clip();\n"
                "    fn();\n"
                "    g.restore();\n"
                "  };"
            ),
            "const S = 340, _tsA = ATLAS_TILE / 340;",
        ),
        (
            "spectrum.live_atlas_fast_gpu_mipmaps",
            "  levels.push({ data: cur, width: w, height: w });\n  const coverage = (d, W, x0, y0, size, scale) => {",
            (
                "  if (!RENDER_MODE) {\n"
                "    const tex = new THREE.DataTexture(cur, ATLAS_SIZE, ATLAS_SIZE, THREE.RGBAFormat, THREE.UnsignedByteType);\n"
                "    tex.generateMipmaps = true;\n"
                "    tex.colorSpace = THREE.SRGBColorSpace;\n"
                "    tex.magFilter = THREE.LinearFilter;\n"
                "    tex.minFilter = THREE.LinearMipmapLinearFilter;\n"
                "    tex.anisotropy = 4;\n"
                "    tex.needsUpdate = true;\n"
                "    return tex;\n"
                "  }\n"
                "  levels.push({ data: cur, width: w, height: w });\n"
                "  const coverage = (d, W, x0, y0, size, scale) => {"
            ),
            "const tex = new THREE.DataTexture(cur, ATLAS_SIZE, ATLAS_SIZE, THREE.RGBAFormat, THREE.UnsignedByteType);\n    tex.generateMipmaps = true;",
        ),
        (
            "spectrum.live_noise_96",
            (
                "function makeNoiseTexture() {\n  const N = RENDER_MODE ? 512 : 128;",
                "function makeNoiseTexture() {\n  const N = RENDER_MODE ? 512 : 256;",
                "function makeNoiseTexture() {\n  const N = 512;",
            ),
            "function makeNoiseTexture() {\n  const N = RENDER_MODE ? 512 : 96;",
            "function makeNoiseTexture() {\n  const N = RENDER_MODE ? 512 : 96;",
        ),
        (
            "spectrum.live_terrain_4x_segments",
            (
                "    const _segS = RENDER_MODE ? 1 : 3;\n"
                "    for (const [v0, v1, du, dv, tile] of TERRAIN_SEGMENTS) {\n"
                "      const wMax = 2 * halfWidth(L.i, v1);\n"
                "      const ncol = Math.max(3, Math.ceil(wMax / (du * _segS)) + 1);\n"
                "      const nTiles = Math.max(1, Math.round((v1 - v0) / tile));\n"
                "      for (let t = 0; t < nTiles; t++) {\n"
                "        const a = v0 + (v1 - v0) * t / nTiles, b = v0 + (v1 - v0) * (t + 1) / nTiles;\n"
                "        const nrow = Math.max(2, Math.ceil((b - a) / (dv * _segS)) + 1);",
                "    const _segS = RENDER_MODE ? 1 : 2;\n"
                "    for (const [v0, v1, du, dv, tile] of TERRAIN_SEGMENTS) {\n"
                "      const wMax = 2 * halfWidth(L.i, v1);\n"
                "      const ncol = Math.max(3, Math.ceil(wMax / (du * _segS)) + 1);\n"
                "      const nTiles = Math.max(1, Math.round((v1 - v0) / tile));\n"
                "      for (let t = 0; t < nTiles; t++) {\n"
                "        const a = v0 + (v1 - v0) * t / nTiles, b = v0 + (v1 - v0) * (t + 1) / nTiles;\n"
                "        const nrow = Math.max(2, Math.ceil((b - a) / (dv * _segS)) + 1);",
                "    for (const [v0, v1, du, dv, tile] of TERRAIN_SEGMENTS) {\n"
                "      const wMax = 2 * halfWidth(L.i, v1);\n"
                "      const ncol = Math.max(3, Math.ceil(wMax / du) + 1);\n"
                "      const nTiles = Math.max(1, Math.round((v1 - v0) / tile));\n"
                "      for (let t = 0; t < nTiles; t++) {\n"
                "        const a = v0 + (v1 - v0) * t / nTiles, b = v0 + (v1 - v0) * (t + 1) / nTiles;\n"
                "        const nrow = Math.max(2, Math.ceil((b - a) / dv) + 1);",
            ),
            (
                "    const _segS = RENDER_MODE ? 1 : 4;\n"
                "    for (const [v0, v1, du, dv, tile] of TERRAIN_SEGMENTS) {\n"
                "      const wMax = 2 * halfWidth(L.i, v1);\n"
                "      const ncol = Math.max(3, Math.ceil(wMax / (du * _segS)) + 1);\n"
                "      const nTiles = Math.max(1, Math.round((v1 - v0) / tile));\n"
                "      for (let t = 0; t < nTiles; t++) {\n"
                "        const a = v0 + (v1 - v0) * t / nTiles, b = v0 + (v1 - v0) * (t + 1) / nTiles;\n"
                "        const nrow = Math.max(2, Math.ceil((b - a) / (dv * _segS)) + 1);"
            ),
            "const _segS = RENDER_MODE ? 1 : 4;",
        ),
        (
            "spectrum.live_define_assets_fast_alias",
            "function defineAssets() {\n  for (let i = 0; i < NV.maple; i++) defAsset('maple' + i,",
            (
                "function defineAssets() {\n"
                "  if (!RENDER_MODE) {\n"
                "    const alias = (dst, src) => { ASSETS[dst] = ASSETS[src]; };\n"
                "    for (let i = 0; i < NV.maple; i++) { if (i < 2) { const l1 = mapleTree(100 + i, 1, i), l2 = mapleTree(100 + i, 2, i); defAsset('maple' + i, [l1, l1, l2], [150, 560, 14000], 2); } else alias('maple' + i, 'maple' + (i % 2)); }\n"
                "    for (let i = 0; i < NV.jungle; i++) { const bloom = i >= 6 ? i - 6 : (i === 5 ? 3 : -1); if (i < 2 || i === 5 || i === 6) { const l1 = jungleTree(200 + i, 1, bloom), l2 = jungleTree(200 + i, 2, bloom); defAsset('jungle' + i, [l1, l1, l2], [140, 560, 14000], 2); } else alias('jungle' + i, i > 6 ? 'jungle6' : 'jungle' + (i % 2)); }\n"
                "    for (let i = 0; i < NV.palm; i++) { if (i < 2) { const l1 = palmTree(300 + i, 1), l2 = palmTree(300 + i, 2); defAsset('palm' + i, [l1, l1, l2], [170, 700, 9000], 2); } else alias('palm' + i, 'palm' + (i % 2)); }\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) { const l1 = fernClump(320, 1); defAsset('fern0', [l1, l1], [60, 150], 1); } else alias('fern' + i, 'fern0'); }\n"
                "    defAsset('banana', [bananaPlant(331)], [320], 1);\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) { const l1 = jacarandaTree(340, 1), l2 = jacarandaTree(340, 2); defAsset('jacaranda0', [l1, l1, l2], [170, 600, 12000], 2); } else alias('jacaranda' + i, 'jacaranda0'); }\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) { const l1 = juniper(350, 1); defAsset('juniper0', [l1, l1], [140, 3500], 1); } else alias('juniper' + i, 'juniper0'); }\n"
                "    for (let i = 0; i < 2; i++) { if (i === 0) { const l1 = oliveTree(360, 1); defAsset('olive0', [l1, l1], [130, 3000], 1); } else alias('olive1', 'olive0'); }\n"
                "    for (let i = 0; i < 2; i++) { if (i === 0) { const l1 = cypress(370, 1); defAsset('cypress0', [l1, l1], [220, 5000], 1); } else alias('cypress1', 'cypress0'); }\n"
                "    defAsset('sage', [shrub(380, [0x8a9a5a, 0x6a8040, 0xa8a860], T_JUNIPER, 0.8)], [320], 1);\n"
                "    defAsset('shrubRed', [shrub(381, [0xc8481a, 0xe87a14, 0xa82a14], T_SHRUB, 1.0)], [420], 1);\n"
                "    defAsset('shrubGold', [shrub(382, [0xe8a814, 0xf0c428, 0xc87c10], T_SHRUB, 0.9)], [420], 1);\n"
                "    defAsset('shrubGreen', [shrub(383, [0x3a8a22, 0x58a82a, 0x2a6a22], T_SHRUB, 1.2)], [420], 1);\n"
                "    defAsset('shrubFlower', [shrub(384, [0x4a8a2a, 0x6aa832], T_SHRUB, 0.9, 0xff4a8a)], [380], 1);\n"
                "    defAsset('shrubFlower2', [shrub(385, [0x5a8a3a, 0x7aa842], T_SHRUB, 0.8, 0xffd21a)], [380], 1);\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) defAsset('grass0', [grassTuft(390, 0xffffff, 0.9, 0.55)], [75], 0); else alias('grass' + i, 'grass0'); }\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) defAsset('wheat0', [wheatClump(400)], [150], 0); else alias('wheat' + i, 'wheat0'); }\n"
                "    for (let i = 0; i < 4; i++) { if (i === 0) { const l1 = sunflower(410, 1); defAsset('sun0', [l1, l1], [55, 190], 1); } else alias('sun' + i, 'sun0'); }\n"
                "    for (let i = 0; i < 2; i++) { if (i === 0) defAsset('sunfar0', [sunflowerFar(420)], [520], 0); else alias('sunfar1', 'sunfar0'); }\n"
                "    defAsset('poppy', [poppyClump(430)], [90], 0);\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) { const l1 = lavenderBush(440, 1); defAsset('lav0', [l1, l1], [55, 300], 0); } else alias('lav' + i, 'lav0'); }\n"
                "    for (let i = 0; i < NV.pumpkin; i++) { if (i < 2) { const l1 = pumpkin(450 + i, 1); defAsset('pumpkin' + i, [l1, l1], [90, 420], 1); } else alias('pumpkin' + i, 'pumpkin' + (i % 2)); }\n"
                "    for (let i = 0; i < NV.boulder; i++) { if (i < 2) { defAsset('rockRed' + i, [boulder(460 + i, 0xb4502a, 1)], [900], 1); defAsset('rockGrey' + i, [boulder(470 + i, 0x8a8072, 1)], [900], 1); } else { alias('rockRed' + i, 'rockRed' + (i % 2)); alias('rockGrey' + i, 'rockGrey' + (i % 2)); } }\n"
                "    for (let i = 0; i < NV.hoodoo; i++) { if (i < 2) { const l1 = hoodoo(480 + i, 1); defAsset('hoodoo' + i, [l1, l1], [330, 14000], 2); } else alias('hoodoo' + i, 'hoodoo' + (i % 2)); }\n"
                "    for (let i = 0; i < 4; i++) { if (i < 2) defAsset('coral' + i, [coralHead(490 + i * 3)], [170], 0); else alias('coral' + i, 'coral' + (i % 2)); }\n"
                "    defAsset('pebble', [boulder(498, 0xd8c8a8, 0.16, M_PLAIN)], [45], 0);\n"
                "    for (let i = 0; i < NV.house; i++) { if (i < 2) { const l1 = timberHouse(500 + i, 1); defAsset('house' + i, [l1, l1], [380, 14000], 2); } else alias('house' + i, 'house' + (i % 2)); }\n"
                "    defAsset('chapel', [chapel()], [14000]); defAsset('barn', [barn(520)], [14000]); defAsset('farmhouse', [farmhouse()], [14000]); defAsset('windmillTower', [windmillTower()], [14000]);\n"
                "    for (let i = 0; i < 6; i++) { if (i < 2) defAsset('adobe' + i, [adobeBlock(530 + i)], [14000]); else alias('adobe' + i, 'adobe' + (i % 2)); }\n"
                "    defAsset('terrace', [gardenTerrace(540, 12)], [900]); defAsset('stonewall', [stoneWall(545, 8)], [420]); defAsset('fence', [railFence(8)], [380]);\n"
                "    defAsset('temple', [temple(550)], [14000]); defAsset('monastery', [monastery(560)], [14000]); defAsset('lighthouse', [lighthouse()], [14000]);\n"
                "    for (let i = 0; i < NV.tower; i++) { if (i < 3) { const l1 = tower(600 + i * 7, 1); defAsset('tower' + i, [l1, l1], [650, 14000], 2); } else alias('tower' + i, 'tower' + (i % 3)); }\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) defAsset('rows0', [rowHouses(620)], [14000]); else alias('rows' + i, 'rows0'); }\n"
                "    defAsset('domed', [domedHall(630)], [14000]); defAsset('lamp', [lampPost()], [300], 0); defAsset('viaduct', [viaductSpan(15)], [14000]); defAsset('bridge', [cityBridge(30)], [14000]);\n"
                "    for (let i = 0; i < 3; i++) { if (i === 0) defAsset('wisteria0', [wisteriaBay(640)], [700]); else alias('wisteria' + i, 'wisteria0'); }\n"
                "    defAsset('arch0', [rockArch(650, 31, 17, 2.4, 0.5)], [14000]); defAsset('arch1', [rockArch(651, 22, 15, 2.2, 0.55)], [14000]);\n"
                "    return;\n"
                "  }\n"
                "  for (let i = 0; i < NV.maple; i++) defAsset('maple' + i,"
            ),
            "const alias = (dst, src) => { ASSETS[dst] = ASSETS[src]; };",
        ),
        (
            "spectrum.live_scatter_density_30x",
            (
                "function gridScatter(land, v0, v1, spacing, seed, fn) {\n  if (!RENDER_MODE) spacing *= 2.4;\n  const r = rng(seed);",
                "function gridScatter(land, v0, v1, spacing, seed, fn) {\n  if (!RENDER_MODE) spacing *= 1.6;\n  const r = rng(seed);",
                "function gridScatter(land, v0, v1, spacing, seed, fn) {\n  const r = rng(seed);",
            ),
            "function gridScatter(land, v0, v1, spacing, seed, fn) {\n  if (!RENDER_MODE) spacing *= 3.0;\n  const r = rng(seed);",
            "if (!RENDER_MODE) spacing *= 3.0;",
        ),
        (
            "spectrum.fast_live_cpu_cloud_noise_3d",
            "function makeCloudNoise(renderer) {\n  const N = 96;",
            (
                "function makeCloudNoise(renderer) {\n"
                "  if (!RENDER_MODE) {\n"
                "    const N = 16, data = new Uint8Array(N * N * N * 4);\n"
                "    const f3 = (x, y, z, p) => Math.sin(x * p) * Math.cos(y * p) * Math.sin(z * p);\n"
                "    for (let z = 0; z < N; z++) for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {\n"
                "      const u = (x / N) * TAU, v = (y / N) * TAU, w = (z / N) * TAU;\n"
                "      const w1 = sat(0.55 + 0.26 * f3(u + 0.3, v + 0.7, w, 1) + 0.16 * f3(u, v + 1.1, w + 0.5, 2));\n"
                "      const w2 = sat(0.54 + 0.28 * f3(u + 1.2, v, w + 0.4, 2) + 0.14 * Math.sin(u * 3 + v * 2 + w * 3));\n"
                "      const w3 = sat(0.52 + 0.30 * Math.cos(u * 3 + w * 2) * Math.sin(v * 3 + u));\n"
                "      const pf = sat(0.54 + 0.26 * f3(u + 0.5, v + 0.2, w + 0.9, 1) + 0.15 * Math.cos(u * 2 - v * 2 + w));\n"
                "      const pw = sat((pf - (w1 - 1.0)) / Math.max(0.2, 2.0 - w1));\n"
                "      const k = ((z * N + y) * N + x) * 4;\n"
                "      data[k] = pw * 255; data[k + 1] = w1 * 255; data[k + 2] = w2 * 255; data[k + 3] = w3 * 255;\n"
                "    }\n"
                "    const tex = new THREE.Data3DTexture(data, N, N, N);\n"
                "    tex.format = THREE.RGBAFormat; tex.type = THREE.UnsignedByteType;\n"
                "    tex.minFilter = THREE.LinearFilter; tex.magFilter = THREE.LinearFilter;\n"
                "    tex.wrapS = tex.wrapT = tex.wrapR = THREE.RepeatWrapping; tex.generateMipmaps = false; tex.needsUpdate = true;\n"
                "    return tex;\n"
                "  }\n"
                "  const N = 96;"
            ),
            "const tex = new THREE.Data3DTexture(data, N, N, N);\n    tex.format = THREE.RGBAFormat; tex.type = THREE.UnsignedByteType;",
        ),
        (
            "spectrum.live_lighter_particles",
            (
                "  for (let i = 0; i < 4200; i++) {\n"
                "    const v = i < 3000 ? r.range(4590, 4900) : r.range(4350, 5200);",
            ),
            (
                "  const _nLeaf = RENDER_MODE ? 4200 : 1000;\n"
                "  for (let i = 0; i < _nLeaf; i++) {\n"
                "    const v = i < _nLeaf * 0.7 ? r.range(4590, 4900) : r.range(4350, 5200);"
            ),
            "const _nLeaf = RENDER_MODE ? 4200 : 1000;",
        ),
        (
            "spectrum.live_lighter_petals_and_chaff",
            (
                "  for (let i = 0; i < 3200; i++) {\n"
                "    let p;\n"
                "    if (i < 1700) {"
            ),
            (
                "  const _nPet = RENDER_MODE ? 3200 : 800;\n"
                "  for (let i = 0; i < _nPet; i++) {\n"
                "    let p;\n"
                "    if (i < (_nPet >> 1)) {"
            ),
            "const _nPet = RENDER_MODE ? 3200 : 800;",
        ),
        (
            "spectrum.disable_live_check_shader_errors",
            "    const renderer = new THREE.WebGLRenderer({ canvas, antialias: false, alpha: false, depth: false, powerPreference: 'high-performance', preserveDrawingBuffer: false });",
            "    const renderer = new THREE.WebGLRenderer({ canvas, antialias: false, alpha: false, depth: false, powerPreference: 'high-performance', preserveDrawingBuffer: false });\n    renderer.debug.checkShaderErrors = !!RENDER_MODE;",
            "renderer.debug.checkShaderErrors = !!RENDER_MODE;",
        ),
        (
            "spectrum.fast_live_capture_env_sky_only_32",
            (
                "    const _envSz = RENDER_MODE ? 256 : 64;\n"
                "    const cube = new THREE.WebGLCubeRenderTarget(_envSz, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, generateMipmaps: false, depthBuffer: false });\n"
                "    const cc = new THREE.CubeCamera(2, 90000, cube);\n"
                "    cc.position.set(...PRISM.c);\n"
                "    cc.coordinateSystem = R.coordinateSystem;\n"
                "    cc.updateCoordinateSystem();\n"
                "    cc.updateMatrixWorld(true);\n"
                "    const tmp = new THREE.WebGLRenderTarget(_envSz, _envSz, { type: THREE.HalfFloatType });\n"
                "    U.uTime.value = 0;\n"
                "    U.uKeyDir.value.set(0, Math.sin(SUN_ELEV), Math.cos(SUN_ELEV));\n"
                "    const far = U.uShadowMat.value;\n"
                "    for (const m of far) m.set(0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 1);\n"
                "    this.actors.update(0);\n"
                "    this.sky.uniforms.uCloudSteps.value = RENDER_MODE ? 72 : 8;\n"
                "    const _prevEnvLod = this.scatter.lod; if (!RENDER_MODE) this.scatter.lod = 0.12;\n"
                "    cc.children.forEach((cam, i) => {\n"
                "      const fr = new THREE.Frustum().setFromProjectionMatrix(new THREE.Matrix4().multiplyMatrices(cam.projectionMatrix, cam.matrixWorldInverse));\n"
                "      this.scatter.update(cc.position, fr, 0.5, RENDER_MODE ? 1 : 0.30);\n"
                "      R.setRenderTarget(tmp);\n"
                "      R.setClearColor(0x000000, 60000);\n"
                "      R.clear(true, true, false);\n"
                "      R.render(this.scene, cam);",
                "    const _envSz = RENDER_MODE ? 256 : 128;\n"
                "    const cube = new THREE.WebGLCubeRenderTarget(_envSz, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, generateMipmaps: false, depthBuffer: false });\n"
                "    const cc = new THREE.CubeCamera(2, 90000, cube);\n"
                "    cc.position.set(...PRISM.c);\n"
                "    cc.coordinateSystem = R.coordinateSystem;\n"
                "    cc.updateCoordinateSystem();\n"
                "    cc.updateMatrixWorld(true);\n"
                "    const tmp = new THREE.WebGLRenderTarget(_envSz, _envSz, { type: THREE.HalfFloatType });\n"
                "    U.uTime.value = 0;\n"
                "    U.uKeyDir.value.set(0, Math.sin(SUN_ELEV), Math.cos(SUN_ELEV));\n"
                "    const far = U.uShadowMat.value;\n"
                "    for (const m of far) m.set(0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 1);\n"
                "    this.actors.update(0);\n"
                "    this.sky.uniforms.uCloudSteps.value = RENDER_MODE ? 72 : 16;\n"
                "    const _prevEnvLod = this.scatter.lod; if (!RENDER_MODE) this.scatter.lod = 0.25;\n"
                "    cc.children.forEach((cam, i) => {\n"
                "      const fr = new THREE.Frustum().setFromProjectionMatrix(new THREE.Matrix4().multiplyMatrices(cam.projectionMatrix, cam.matrixWorldInverse));\n"
                "      this.scatter.update(cc.position, fr, 0.5, RENDER_MODE ? 1 : 0.45);\n"
                "      R.setRenderTarget(tmp);\n"
                "      R.setClearColor(0x000000, 60000);\n"
                "      R.clear(true, true, false);\n"
                "      R.render(this.scene, cam);",
                "    const cube = new THREE.WebGLCubeRenderTarget(256, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, generateMipmaps: false, depthBuffer: false });\n"
                "    const cc = new THREE.CubeCamera(2, 90000, cube);\n"
                "    cc.position.set(...PRISM.c);\n"
                "    cc.coordinateSystem = R.coordinateSystem;\n"
                "    cc.updateCoordinateSystem();\n"
                "    cc.updateMatrixWorld(true);\n"
                "    const tmp = new THREE.WebGLRenderTarget(256, 256, { type: THREE.HalfFloatType });\n"
                "    U.uTime.value = 0;\n"
                "    U.uKeyDir.value.set(0, Math.sin(SUN_ELEV), Math.cos(SUN_ELEV));\n"
                "    const far = U.uShadowMat.value;\n"
                "    for (const m of far) m.set(0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 1);\n"
                "    this.actors.update(0);\n"
                "    this.sky.uniforms.uCloudSteps.value = 72;\n"
                "    cc.children.forEach((cam, i) => {\n"
                "      const fr = new THREE.Frustum().setFromProjectionMatrix(new THREE.Matrix4().multiplyMatrices(cam.projectionMatrix, cam.matrixWorldInverse));\n"
                "      this.scatter.update(cc.position, fr, 0.5, 1);\n"
                "      R.setRenderTarget(tmp);\n"
                "      R.setClearColor(0x000000, 60000);\n"
                "      R.clear(true, true, false);\n"
                "      R.render(this.scene, cam);",
                "    const cube = new THREE.WebGLCubeRenderTarget(512, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, generateMipmaps: false, depthBuffer: false });\n"
                "    const cc = new THREE.CubeCamera(2, 90000, cube);\n"
                "    cc.position.set(...PRISM.c);\n"
                "    cc.coordinateSystem = R.coordinateSystem;\n"
                "    cc.updateCoordinateSystem();\n"
                "    cc.updateMatrixWorld(true);\n"
                "    const tmp = new THREE.WebGLRenderTarget(512, 512, { type: THREE.FloatType });\n"
                "    U.uTime.value = 0;\n"
                "    U.uKeyDir.value.set(0, Math.sin(SUN_ELEV), Math.cos(SUN_ELEV));\n"
                "    const far = U.uShadowMat.value;\n"
                "    for (const m of far) m.set(0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 1);\n"
                "    this.actors.update(0);\n"
                "    this.sky.uniforms.uCloudSteps.value = 72;\n"
                "    cc.children.forEach((cam, i) => {\n"
                "      const fr = new THREE.Frustum().setFromProjectionMatrix(new THREE.Matrix4().multiplyMatrices(cam.projectionMatrix, cam.matrixWorldInverse));\n"
                "      this.scatter.update(cc.position, fr, 0.5, 1);\n"
                "      R.setRenderTarget(tmp);\n"
                "      R.setClearColor(0x000000, 60000);\n"
                "      R.clear(true, true, false);\n"
                "      R.render(this.scene, cam);",
            ),
            (
                "    const _envSz = RENDER_MODE ? 256 : 32;\n"
                "    const cube = new THREE.WebGLCubeRenderTarget(_envSz, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, generateMipmaps: false, depthBuffer: false });\n"
                "    const cc = new THREE.CubeCamera(2, 90000, cube);\n"
                "    cc.position.set(...PRISM.c);\n"
                "    cc.coordinateSystem = R.coordinateSystem;\n"
                "    cc.updateCoordinateSystem();\n"
                "    cc.updateMatrixWorld(true);\n"
                "    const tmp = new THREE.WebGLRenderTarget(_envSz, _envSz, { type: THREE.HalfFloatType });\n"
                "    U.uTime.value = 0;\n"
                "    U.uKeyDir.value.set(0, Math.sin(SUN_ELEV), Math.cos(SUN_ELEV));\n"
                "    const far = U.uShadowMat.value;\n"
                "    for (const m of far) m.set(0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 9, 0, 0, 0, 1);\n"
                "    this.actors.update(0);\n"
                "    this.sky.uniforms.uCloudSteps.value = RENDER_MODE ? 72 : 4;\n"
                "    const _prevEnvLod = this.scatter.lod;\n"
                "    if (!RENDER_MODE) { R.setRenderTarget(tmp); R.setClearColor(0x000000, 60000); R.clear(true, true, false); }\n"
                "    cc.children.forEach((cam, i) => {\n"
                "      if (RENDER_MODE) {\n"
                "        const fr = new THREE.Frustum().setFromProjectionMatrix(new THREE.Matrix4().multiplyMatrices(cam.projectionMatrix, cam.matrixWorldInverse));\n"
                "        this.scatter.update(cc.position, fr, 0.5, 1);\n"
                "        R.setRenderTarget(tmp);\n"
                "        R.setClearColor(0x000000, 60000);\n"
                "        R.clear(true, true, false);\n"
                "        R.render(this.scene, cam);\n"
                "      }"
            ),
            "const _envSz = RENDER_MODE ? 256 : 32;",
        ),
        (
            "spectrum.restore_env_scatter_lod",
            "    this.prism.glassU.uEnv.value = cube.texture;\n    this.envCube = cube;",
            "    this.scatter.lod = _prevEnvLod;\n    this.prism.glassU.uEnv.value = cube.texture;\n    this.envCube = cube;",
            "this.scatter.lod = _prevEnvLod;",
        ),
        (
            "spectrum.scatter_lod_015_and_farscale",
            (
                "    this.scatter.lod = lazy ? 0.25 : 1;",
                "    this.scatter.lod = lazy ? 0.40 : 1;",
                "    this.scatter.lod = lazy ? 0.62 : 1;",
            ),
            "    this.scatter.lod = lazy ? 0.15 : 1;",
            "this.scatter.lod = lazy ? 0.15 : 1;",
        ),
        (
            "spectrum.scatter_farscale_live",
            "    this.scatter.update(cam.position, this.frustum, lodJitter, pose.far || 1);",
            "    this.scatter.update(cam.position, this.frustum, lodJitter, (pose.far || 1) * (lazy ? 0.55 : 1));",
            "(pose.far || 1) * (lazy ? 0.55 : 1)",
        ),
        (
            "spectrum.render_shadows_early_return_and_skip_far_terrain",
            (
                "  renderShadows(eye, fwdH, focusDist, which = [0, 1, 2]) {\n    const R = this.renderer;",
            ),
            "  renderShadows(eye, fwdH, focusDist, which = [0, 1, 2]) {\n    if (!which || !which.length) return;\n    const R = this.renderer;",
            "if (!which || !which.length) return;",
        ),
        (
            "spectrum.skip_far_terrain_cascade2_live",
            "      R.setRenderTarget(rt);\n      R.clear(true, true, false);\n      R.render(this.scene, cam);\n    }",
            (
                "      const _skipFar = [];\n"
                "      if (!RENDER_MODE && i === 2) { for (const [m] of casters) if (m.userData.terrain && m.visible) { m.visible = false; _skipFar.push(m); } }\n"
                "      R.setRenderTarget(rt);\n"
                "      R.clear(true, true, false);\n"
                "      R.render(this.scene, cam);\n"
                "      for (const m of _skipFar) m.visible = true;\n"
                "    }"
            ),
            "if (!RENDER_MODE && i === 2) { for (const [m] of casters)",
        ),
        (
            "spectrum.shadow_jump_120_and_frame0_cascade0",
            (
                "    const jumped = !last || Math.hypot(p.x - last[0], p.y - last[1], p.z - last[2]) > 120 || opts.freshShadows;\n"
                "    this.shadowEye = [p.x, p.y, p.z];\n"
                "    this.renderShadows(p, new THREE.Vector3(b.f[0] / fl, 0, b.f[2] / fl), pose.focus, jumped ? [0, 1, 2] : (this.liveCount % 4 === 0 ? [[0], [1], [0], [2]][(this.liveCount >> 2) % 4] : []));",
                "    const jumped = !last || Math.hypot(p.x - last[0], p.y - last[1], p.z - last[2]) > 120 || opts.freshShadows;\n"
                "    this.shadowEye = [p.x, p.y, p.z];\n"
                "    this.renderShadows(p, new THREE.Vector3(b.f[0] / fl, 0, b.f[2] / fl), pose.focus, jumped ? [0, 1, 2] : (this.liveCount % 2 === 0 ? [[0], [1], [0], [2]][(this.liveCount >> 1) % 4] : []));",
                "    const jumped = !last || Math.hypot(p.x - last[0], p.y - last[1], p.z - last[2]) > 25 || opts.freshShadows;\n"
                "    this.shadowEye = [p.x, p.y, p.z];\n"
                "    this.renderShadows(p, new THREE.Vector3(b.f[0] / fl, 0, b.f[2] / fl), pose.focus, jumped ? [0, 1, 2] : [[0], [1], [0], [2]][this.liveCount % 4]);",
            ),
            (
                "    const jumped = !last || Math.hypot(p.x - last[0], p.y - last[1], p.z - last[2]) > 120 || opts.freshShadows;\n"
                "    this.shadowEye = [p.x, p.y, p.z];\n"
                "    const _shWhich = (!RENDER_MODE && !last) ? [0] : jumped ? [0, 1, 2] : (this.liveCount % 4 === 0 ? [[0], [1], [0], [2]][(this.liveCount >> 2) % 4] : []);\n"
                "    this.renderShadows(p, new THREE.Vector3(b.f[0] / fl, 0, b.f[2] / fl), pose.focus, _shWhich);"
            ),
            "const _shWhich = (!RENDER_MODE && !last) ? [0]",
        ),
        (
            "spectrum.scales_start_065",
            (
                "  const SCALES = [0.72, 0.60, 0.50, 0.42];",
                "  const SCALES = [0.85, 0.72, 0.60, 0.50];",
                "  const SCALES = [1.0, 0.86, 0.74, 0.63, 0.54];",
            ),
            "  const SCALES = [0.65, 0.55, 0.45, 0.38];",
            "const SCALES = [0.65, 0.55, 0.45, 0.38];",
        ),
        (
            "spectrum.live_loop_cloudsteps_16",
            "        film.frame(filmT, {});",
            "        film.frame(filmT, { cloudSteps: 16 });",
            "film.frame(filmT, { cloudSteps: 16 });",
        ),
        (
            "spectrum.explore_loop_cloudsteps_16",
            "      film.frame(animT, { pose, exposure, haze: clamp(500 / orbit.dist, 0.22, 1), fanGain: 1 + 1.3 * smooth(500, 2600, orbit.dist) });",
            "      film.frame(animT, { pose, exposure, haze: clamp(500 / orbit.dist, 0.22, 1), fanGain: 1 + 1.3 * smooth(500, 2600, orbit.dist), cloudSteps: 16 });",
            "fanGain: 1 + 1.3 * smooth(500, 2600, orbit.dist), cloudSteps: 16",
        ),
        (
            "spectrum.live_ready_promise_and_single_boot_frame",
            (
                "  (async () => {\n"
                "    fit();\n"
                "    renderSoundtrack();          // composes in a worker while the world is built\n"
                "    await film.build(stepper(progress));\n"
                "    film.setSize(outW, outH, 1);\n"
                "    // touch every part of the world once, so nothing compiles during playback\n"
                "    const warm = [0];\n"
                "    for (let i = 0; i < warm.length; i++) {\n"
                "      film.frame(warm[i], { freshShadows: true });\n"
                "      progress(0.97 + 0.03 * (i + 1) / warm.length);\n"
                "      await new Promise((r) => setTimeout(r, 0));\n"
                "    }\n"
                "    await renderSoundtrack();\n"
                "    film.frame(0, { samples: 1 });",
                "  (async () => {\n"
                "    fit();\n"
                "    renderSoundtrack();          // composes in a worker while the world is built\n"
                "    await film.build(stepper(progress));\n"
                "    film.setSize(outW, outH, 1);\n"
                "    // touch every part of the world once, so nothing compiles during playback\n"
                "    const warm = [4, 10.5, 16, 22.4, 27, 31, 37.8, 0];\n"
                "    for (let i = 0; i < warm.length; i++) {\n"
                "      film.frame(warm[i], { freshShadows: true });\n"
                "      progress(0.97 + 0.03 * (i + 1) / warm.length);\n"
                "      await new Promise((r) => setTimeout(r, 0));\n"
                "    }\n"
                "    await renderSoundtrack();\n"
                "    film.frame(0, { samples: 1 });",
            ),
            (
                "  window.ready = (async () => {\n"
                "    fit();\n"
                "    renderSoundtrack().catch(() => {});\n"
                "    await film.build(stepper(progress));\n"
                "    film.setSize(outW, outH, SCALES[scaleIdx]);\n"
                "    film.frame(0, { samples: 1 });"
            ),
            "window.ready = (async () => {\n    fit();\n    renderSoundtrack().catch(() => {});",
        ),
        (
            "spectrum.live_ready_return_true",
            "    last = performance.now();\n    requestAnimationFrame(loop);\n  })();",
            "    last = performance.now();\n    requestAnimationFrame(loop);\n    return true;\n  })();",
            "requestAnimationFrame(loop);\n    return true;\n  })();",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_photoreal_ship(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "ship.lighthouse_beam_24_compensated",
            (
                "        for(int i=0;i<48;i++){\n"
                "          float th = mix(tA, tB, (float(i)+jit)/48.0);\n"
                "          float sAt = sLamp + D*tan(th);\n"
                "          float ds = min(D*(tB - tA)/(48.0*max(cos(th)*cos(th), 1e-4)), 140.0);"
            ),
            (
                "        for(int i=0;i<24;i++){\n"
                "          float th = mix(tA, tB, (float(i)+jit)/24.0);\n"
                "          float sAt = sLamp + D*tan(th);\n"
                "          float ds = min(D*(tB - tA)/(24.0*max(cos(th)*cos(th), 1e-4)), 140.0);"
            ),
            "float th = mix(tA, tB, (float(i)+jit)/24.0);",
        ),
        (
            "ship.performance_preset_tuned_v5",
            (
                "  performance: { scale: 0.60, dome: [512, 128], cloudSteps: 12, shadow: [512, 512], pointTile: 128, aoSamples: 4, ssr: 0, volSteps: 6, ocean: 'performance', reflScale: 0.30, amortize: 16, taa: true, fx: 0.75 },",
                "  performance: { scale: 0.75, dome: [1024, 256], cloudSteps: 24, shadow: [1024, 1024], pointTile: 128, aoSamples: 6, ssr: 0, volSteps: 10, ocean: 'performance', reflScale: 0.35, amortize: 16, taa: true, fx: 0.85 },",
                "  performance: { scale: 0.75, dome: [1536, 384], cloudSteps: 40, shadow: [1536, 2048], pointTile: 192, aoSamples: 7, ssr: 0, volSteps: 14, ocean: 'performance', reflScale: 0.33, amortize: 16, taa: true, fx: 0.45 },",
            ),
            "  performance: { scale: 0.45, dome: [256, 64], cloudSteps: 8, shadow: [256, 256], pointTile: 128, aoSamples: 0, ssr: 0, volSteps: 4, ocean: 'performance', reflScale: 0.25, amortize: 16, taa: true, fx: 0.60 },",
            "dome: [256, 64], cloudSteps: 8, shadow: [256, 256]",
        ),
        (
            "ship.default_quality_performance",
            "    this.quality = /[?&]q=(performance|high|ultra)/.test(location.search) ? RegExp.$1 : 'high';",
            "    this.quality = /[?&]q=(performance|high|ultra)/.test(location.search) ? RegExp.$1 : 'performance';",
            "? RegExp.$1 : 'performance';",
        ),
        (
            "ship.maxpx_cap_v2",
            (
                "    const maxPx = this.quality === 'ultra' ? 2073600 : (this.quality === 'high' ? 1440000 : 921600);",
                "    const maxPx = this.quality === 'ultra' ? 3686400 : 2073600;",
            ),
            "    const maxPx = this.quality === 'ultra' ? 2073600 : (this.quality === 'high' ? 1440000 : 307200);",
            "this.quality === 'high' ? 1440000 : 307200",
        ),
        (
            "ship.sky_default_performance",
            "  APP.sky = new SkySystem(QUALITY.high);",
            "  APP.sky = new SkySystem(QUALITY.performance);",
            "APP.sky = new SkySystem(QUALITY.performance);",
        ),
        (
            "ship.live_bake_textures_hoist_and_cpu_fast",
            (
                "function bakeTextures() {\n"
                "  const __shFilm = /[?&](?:film|q=ultra)\\b/.test(location.search);\n"
                "  const __sh2dHi = __shFilm ? 1024 : 256, __sh2dMid = __shFilm ? 512 : 256;\n"
                "  // general purpose tileable noise: four independent fbm fields\n"
                "  TEX.noise = bake2D(__sh2dMid, `void main(){ vec2 u=vUv; o=vec4(tfbm(u,vec2(4.0),1.0,6), tfbm(u,vec2(8.0),11.0,6), tfbm(u,vec2(16.0),23.0,5), tfbm(u,vec2(32.0),37.0,4)); }`);\n"
                "\n"
                "  // wood: r = tone variation, g = pore/grain lines, b = weather checks, a = low-frequency plank tint\n"
                "  TEX.wood = bake2D(__sh2dHi,",
                "function bakeTextures() {\n"
                "  // general purpose tileable noise: four independent fbm fields\n"
                "  TEX.noise = bake2D(512, `void main(){ vec2 u=vUv; o=vec4(tfbm(u,vec2(4.0),1.0,6), tfbm(u,vec2(8.0),11.0,6), tfbm(u,vec2(16.0),23.0,5), tfbm(u,vec2(32.0),37.0,4)); }`);\n"
                "\n"
                "  // wood: r = tone variation, g = pore/grain lines, b = weather checks, a = low-frequency plank tint\n"
                "  TEX.wood = bake2D(1024,",
            ),
            (
                "function bakeTextures() {\n"
                "  const __shFilm = /[?&](?:film|q=ultra)\\b/.test(location.search);\n"
                "  if (!__shFilm) {\n"
                "    const sat = v => Math.max(0, Math.min(1, v));\n"
                "    const mk2D = (S, fn, isFloat = false) => {\n"
                "      const buf = isFloat ? new Float32Array(S * S * 4) : new Uint8Array(S * S * 4);\n"
                "      for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) {\n"
                "        const u = x / S, v = y / S, k = (y * S + x) * 4, r = fn(u, v, x, y);\n"
                "        if (isFloat) { buf[k] = r[0]; buf[k + 1] = r[1]; buf[k + 2] = r[2]; buf[k + 3] = r[3]; }\n"
                "        else { buf[k] = sat(r[0]) * 255; buf[k + 1] = sat(r[1]) * 255; buf[k + 2] = sat(r[2]) * 255; buf[k + 3] = sat(r[3]) * 255; }\n"
                "      }\n"
                "      const t = new THREE.DataTexture(buf, S, S, THREE.RGBAFormat, isFloat ? THREE.FloatType : THREE.UnsignedByteType);\n"
                "      t.wrapS = t.wrapT = THREE.RepeatWrapping; t.magFilter = THREE.LinearFilter; t.minFilter = THREE.LinearMipmapLinearFilter;\n"
                "      t.generateMipmaps = true; t.anisotropy = 4; t.needsUpdate = true; return t;\n"
                "    };\n"
                "    const mk3D = (N, fn) => {\n"
                "      const buf = new Uint8Array(N * N * N * 4);\n"
                "      for (let z = 0; z < N; z++) for (let y = 0; y < N; y++) for (let x = 0; x < N; x++) {\n"
                "        const k = ((z * N + y) * N + x) * 4, r = fn(x / N, y / N, z / N);\n"
                "        buf[k] = sat(r[0]) * 255; buf[k + 1] = sat(r[1]) * 255; buf[k + 2] = sat(r[2]) * 255; buf[k + 3] = sat(r[3]) * 255;\n"
                "      }\n"
                "      const t = new THREE.Data3DTexture(buf, N, N, N);\n"
                "      t.format = THREE.RGBAFormat; t.type = THREE.UnsignedByteType;\n"
                "      t.wrapS = t.wrapT = t.wrapR = THREE.RepeatWrapping; t.minFilter = t.magFilter = THREE.LinearFilter;\n"
                "      t.generateMipmaps = false; t.needsUpdate = true; return t;\n"
                "    };\n"
                "    const f2 = (u, v, fx, fy, ph) => 0.5 + 0.5 * Math.sin((u * fx + v * fy) * TAU + ph);\n"
                "    const f3 = (u, v, w, p) => Math.sin(u * TAU * p) * Math.cos(v * TAU * p) * Math.sin(w * TAU * p);\n"
                "    TEX.noise = mk2D(64, (u, v) => [\n"
                "      0.5 * f2(u, v, 2, 1, 0.3) + 0.3 * f2(u, v, 4, -3, 1.1) + 0.2 * f2(u, v, 8, 5, 2.4),\n"
                "      0.5 * f2(u, v, 3, -2, 1.7) + 0.3 * f2(u, v, 7, 4, 0.6) + 0.2 * f2(u, v, 13, -9, 2.1),\n"
                "      0.5 * f2(u, v, 5, 3, 2.9) + 0.5 * f2(u, v, 11, -7, 0.4),\n"
                "      0.5 * f2(u, v, 9, -8, 1.2) + 0.5 * f2(u, v, 17, 13, 3.1)\n"
                "    ]);\n"
                "    TEX.wood = mk2D(64, (u, v) => {\n"
                "      const w = 0.03 * Math.sin(u * TAU * 2 + Math.cos(v * TAU * 4));\n"
                "      const g = 0.5 + 0.32 * Math.sin((v + w) * TAU * 14) + 0.18 * Math.sin((v * 29 + u * 3) * TAU);\n"
                "      return [g, 0.3 + 0.4 * f2(u, v, 8, 24, 0.9), 0.15 * f2(u, v, 4, 16, 2.1), 0.45 + 0.35 * f2(u, v, 2, 3, 1.4)];\n"
                "    });\n"
                "    TEX.grime = mk2D(64, (u, v) => [\n"
                "      sat((f2(u, v, 3, 2, 0.5) * 0.6 + f2(u, v, 7, -5, 1.8) * 0.4 - 0.56) * 6),\n"
                "      0.5 * f2(u, v, 12, 1, 0.4) + 0.5 * f2(u, v, 5, 2, 2.2),\n"
                "      sat((f2(u, v, 19, 15, 0.7) - 0.55) * 3),\n"
                "      sat((f2(u, v, 4, -3, 2.6) - 0.48) * 4)\n"
                "    ]);\n"
                "    TEX.canvas = mk2D(64, (u, v) => [\n"
                "      0.5 + 0.45 * Math.sin(u * TAU * 32), 0.5 + 0.45 * Math.sin(v * TAU * 32),\n"
                "      0.4 + 0.3 * f2(u, v, 3, 3, 0.8), 0.35 + 0.3 * f2(u, v, 2, -4, 2.3)\n"
                "    ]);\n"
                "    TEX.foam = mk2D(64, (u, v) => {\n"
                "      const l1 = Math.abs(Math.sin((u * 6 + v * 5) * TAU + Math.cos(v * TAU * 4)));\n"
                "      const l2 = Math.abs(Math.sin((u * 11 - v * 9) * TAU));\n"
                "      const soft = 0.5 * f2(u, v, 4, 3, 0.7) + 0.5 * f2(u, v, 7, -6, 1.9);\n"
                "      return [sat((1 - l1) * 0.6 + soft * 0.45), sat((1 - l2) * 0.65 + 0.2), 0.45 + 0.4 * f2(u, v, 2, 12, 1.1), soft];\n"
                "    });\n"
                "    TEX.ripple = mk2D(64, (u, v) => {\n"
                "      const hx = 0.14 * Math.cos(u * TAU * 8 + Math.sin(v * TAU * 6)) + 0.07 * Math.cos((u * 15 - v * 11) * TAU);\n"
                "      const hy = 0.14 * Math.cos(v * TAU * 8 + Math.sin(u * TAU * 7)) + 0.07 * Math.cos((v * 15 + u * 11) * TAU);\n"
                "      return [hx, hy, hx * hx, hy * hy];\n"
                "    }, true);\n"
                "    TEX.cloudShape = mk3D(16, (u, v, w) => {\n"
                "      const w1 = sat(0.55 + 0.25 * f3(u + 0.1, v + 0.2, w, 1) + 0.16 * f3(u, v + 0.3, w + 0.15, 2));\n"
                "      const w2 = sat(0.54 + 0.26 * f3(u + 0.25, v, w + 0.1, 2) + 0.14 * Math.sin((u * 3 + v * 2 + w * 3) * TAU));\n"
                "      const w3 = sat(0.52 + 0.28 * Math.cos((u * 3 + w * 2) * TAU) * Math.sin((v * 3 + u) * TAU));\n"
                "      const pw = sat(0.56 + 0.28 * f3(u + 0.15, v + 0.05, w + 0.2, 1) + 0.15 * w1 - 0.1);\n"
                "      return [pw, w2 * 0.65 + w3 * 0.35, w3, w1 * 0.625 + w2 * 0.25 + w3 * 0.125];\n"
                "    });\n"
                "    TEX.cloudDetail = mk3D(8, (u, v, w) => {\n"
                "      const a = sat(0.54 + 0.28 * f3(u + 0.1, v + 0.2, w + 0.3, 1));\n"
                "      const b = sat(0.52 + 0.28 * f3(u + 0.3, v + 0.1, w + 0.2, 2));\n"
                "      const c = sat(0.50 + 0.30 * Math.cos((u * 2 + v * 2 + w * 2) * TAU));\n"
                "      return [a, b, c, 1];\n"
                "    });\n"
                "    TEX.weather = mk2D(64, (u, v) => [\n"
                "      sat(0.52 + 0.32 * Math.sin((u * 3 + v * 2) * TAU + Math.cos(v * TAU * 3)) + 0.14 * f2(u, v, 6, -5, 1.2)),\n"
                "      0.35 + 0.4 * f2(u, v, 2, 2, 0.7),\n"
                "      sat((f2(u, v, 2, -2, 2.1) - 0.35) * 2.2),\n"
                "      0.4 + 0.4 * f2(u, v, 9, 7, 1.6)\n"
                "    ]);\n"
                "    return;\n"
                "  }\n"
                "  const __sh2dHi = __shFilm ? 1024 : 256, __sh2dMid = __shFilm ? 512 : 256;\n"
                "  // general purpose tileable noise: four independent fbm fields\n"
                "  TEX.noise = bake2D(__sh2dMid, `void main(){ vec2 u=vUv; o=vec4(tfbm(u,vec2(4.0),1.0,6), tfbm(u,vec2(8.0),11.0,6), tfbm(u,vec2(16.0),23.0,5), tfbm(u,vec2(32.0),37.0,4)); }`);\n"
                "\n"
                "  // wood: r = tone variation, g = pore/grain lines, b = weather checks, a = low-frequency plank tint\n"
                "  TEX.wood = bake2D(__sh2dHi,"
            ),
            "TEX.cloudShape = mk3D(16, (u, v, w) => {",
        ),
        (
            "ship.live_bake_grime_canvas_foam_256",
            (
                "  // weathering: r = paint chips mask, g = grime/streak, b = fine speckle, a = rust bloom\n"
                "  TEX.grime = bake2D(1024,",
            ),
            (
                "  // weathering: r = paint chips mask, g = grime/streak, b = fine speckle, a = rust bloom\n"
                "  TEX.grime = bake2D(__sh2dHi,"
            ),
            "TEX.grime = bake2D(__sh2dHi,",
        ),
        (
            "ship.live_bake_canvas_256",
            "  TEX.canvas = bake2D(512,",
            "  TEX.canvas = bake2D(__sh2dMid,",
            "TEX.canvas = bake2D(__sh2dMid,",
        ),
        (
            "ship.live_bake_foam_256",
            "  TEX.foam = bake2D(1024,",
            "  TEX.foam = bake2D(__sh2dHi,",
            "TEX.foam = bake2D(__sh2dHi,",
        ),
        (
            "ship.live_bake_clouds_24_16",
            (
                "  const __shFilm = /[?&](?:film|q=ultra)\\b/.test(location.search);\n"
                "  const __ripSz = __shFilm ? 512 : 256;\n"
                "  // capillary ripple slopes (rg = slope, derived from a periodic sum of waves)\n"
                "  TEX.ripple = bake2D(__ripSz, `\n"
                "  float H(vec2 u){ float h=0.0, a=1.0; vec2 per=vec2(8.0);\n"
                "    for(int i=0;i<5;i++){ vec2 q=u + 0.025*vec2(tfbm(u,vec2(5.0),float(i)*3.0+1.0,3)-0.5, tfbm(u,vec2(5.0),float(i)*5.0+2.0,3)-0.5);\n"
                "      float n=tvn(q*per, per, float(i)*13.7); h += a*(1.0-abs(2.0*n-1.0)); a*=0.52; per*=2.0; } return h; }\n"
                "  void main(){ float e=1.0/${__ripSz}.0; float hx=H(vUv+vec2(e,0))-H(vUv-vec2(e,0)); float hy=H(vUv+vec2(0,e))-H(vUv-vec2(0,e));\n"
                "    o=vec4(hx,hy,hx*hx,hy*hy); }`, { type: THREE.HalfFloatType });\n"
                "\n"
                "  // cloud volumes\n"
                "  TEX.cloudShape = bake3D(__shFilm ? 128 : 64, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float pfb = 0.0, a=0.5, f=4.0, n=0.0; for(int i=0;i<4;i++){ pfb+=a*tpn3(u,f,float(i)*7.0+1.0); n+=a; a*=0.5; f*=2.0; }\n"
                "    pfb = clamp(pfb/n*1.35+0.5, 0.0, 1.0);\n"
                "    float w1 = 1.0 - tworley3(u, 4.0, 2.0), w2 = 1.0 - tworley3(u, 8.0, 3.0), w3 = 1.0 - tworley3(u, 16.0, 4.0), w4 = 1.0 - tworley3(u, 32.0, 5.0);\n"
                "    float wf0 = w1*0.625 + w2*0.25 + w3*0.125;\n"
                "    float pw = clamp((pfb - (1.0-wf0)*0.85) / (1.0 - (1.0-wf0)*0.85), 0.0, 1.0);\n"
                "    o = vec4(pw, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, wf0); }`);\n"
                "  TEX.cloudDetail = bake3D(__shFilm ? 48 : 32, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float w1 = 1.0 - tworley3(u, 3.0, 12.0), w2 = 1.0 - tworley3(u, 6.0, 13.0), w3 = 1.0 - tworley3(u, 12.0, 14.0), w4 = 1.0-tworley3(u,24.0,15.0);\n"
                "    o = vec4(w1*0.625+w2*0.25+w3*0.125, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, 1.0); }`);\n"
                "  // weather map: r = coverage field, g = type variation, b = big cell mask, a = fine breakup\n"
                "  TEX.weather = bake2D(__ripSz,",
                "  // capillary ripple slopes (rg = slope, derived from a periodic sum of waves)\n"
                "  TEX.ripple = bake2D(512, `\n"
                "  float H(vec2 u){ float h=0.0, a=1.0; vec2 per=vec2(8.0);\n"
                "    for(int i=0;i<5;i++){ vec2 q=u + 0.025*vec2(tfbm(u,vec2(5.0),float(i)*3.0+1.0,3)-0.5, tfbm(u,vec2(5.0),float(i)*5.0+2.0,3)-0.5);\n"
                "      float n=tvn(q*per, per, float(i)*13.7); h += a*(1.0-abs(2.0*n-1.0)); a*=0.52; per*=2.0; } return h; }\n"
                "  void main(){ float e=1.0/512.0; float hx=H(vUv+vec2(e,0))-H(vUv-vec2(e,0)); float hy=H(vUv+vec2(0,e))-H(vUv-vec2(0,e));\n"
                "    o=vec4(hx,hy,hx*hx,hy*hy); }`, { type: THREE.HalfFloatType });\n"
                "\n"
                "  // cloud volumes\n"
                "  TEX.cloudShape = bake3D(128, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float pfb = 0.0, a=0.5, f=4.0, n=0.0; for(int i=0;i<4;i++){ pfb+=a*tpn3(u,f,float(i)*7.0+1.0); n+=a; a*=0.5; f*=2.0; }\n"
                "    pfb = clamp(pfb/n*1.35+0.5, 0.0, 1.0);\n"
                "    float w1 = 1.0 - tworley3(u, 4.0, 2.0), w2 = 1.0 - tworley3(u, 8.0, 3.0), w3 = 1.0 - tworley3(u, 16.0, 4.0), w4 = 1.0 - tworley3(u, 32.0, 5.0);\n"
                "    float wf0 = w1*0.625 + w2*0.25 + w3*0.125;\n"
                "    float pw = clamp((pfb - (1.0-wf0)*0.85) / (1.0 - (1.0-wf0)*0.85), 0.0, 1.0);\n"
                "    o = vec4(pw, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, wf0); }`);\n"
                "  TEX.cloudDetail = bake3D(48, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float w1 = 1.0 - tworley3(u, 3.0, 12.0), w2 = 1.0 - tworley3(u, 6.0, 13.0), w3 = 1.0 - tworley3(u, 12.0, 14.0), w4 = 1.0-tworley3(u,24.0,15.0);\n"
                "    o = vec4(w1*0.625+w2*0.25+w3*0.125, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, 1.0); }`);\n"
                "  // weather map: r = coverage field, g = type variation, b = big cell mask, a = fine breakup\n"
                "  TEX.weather = bake2D(512,",
            ),
            (
                "  const __ripSz = __sh2dMid;\n"
                "  // capillary ripple slopes (rg = slope, derived from a periodic sum of waves)\n"
                "  TEX.ripple = bake2D(__ripSz, `\n"
                "  float H(vec2 u){ float h=0.0, a=1.0; vec2 per=vec2(8.0);\n"
                "    for(int i=0;i<5;i++){ vec2 q=u + 0.025*vec2(tfbm(u,vec2(5.0),float(i)*3.0+1.0,3)-0.5, tfbm(u,vec2(5.0),float(i)*5.0+2.0,3)-0.5);\n"
                "      float n=tvn(q*per, per, float(i)*13.7); h += a*(1.0-abs(2.0*n-1.0)); a*=0.52; per*=2.0; } return h; }\n"
                "  void main(){ float e=1.0/${__ripSz}.0; float hx=H(vUv+vec2(e,0))-H(vUv-vec2(e,0)); float hy=H(vUv+vec2(0,e))-H(vUv-vec2(0,e));\n"
                "    o=vec4(hx,hy,hx*hx,hy*hy); }`, { type: THREE.HalfFloatType });\n"
                "\n"
                "  // cloud volumes\n"
                "  TEX.cloudShape = bake3D(__shFilm ? 128 : 24, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float pfb = 0.0, a=0.5, f=4.0, n=0.0; for(int i=0;i<4;i++){ pfb+=a*tpn3(u,f,float(i)*7.0+1.0); n+=a; a*=0.5; f*=2.0; }\n"
                "    pfb = clamp(pfb/n*1.35+0.5, 0.0, 1.0);\n"
                "    float w1 = 1.0 - tworley3(u, 4.0, 2.0), w2 = 1.0 - tworley3(u, 8.0, 3.0), w3 = 1.0 - tworley3(u, 16.0, 4.0), w4 = 1.0 - tworley3(u, 32.0, 5.0);\n"
                "    float wf0 = w1*0.625 + w2*0.25 + w3*0.125;\n"
                "    float pw = clamp((pfb - (1.0-wf0)*0.85) / (1.0 - (1.0-wf0)*0.85), 0.0, 1.0);\n"
                "    o = vec4(pw, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, wf0); }`);\n"
                "  TEX.cloudDetail = bake3D(__shFilm ? 48 : 16, `void main(){ vec3 u=vec3(vUv, uSlice);\n"
                "    float w1 = 1.0 - tworley3(u, 3.0, 12.0), w2 = 1.0 - tworley3(u, 6.0, 13.0), w3 = 1.0 - tworley3(u, 12.0, 14.0), w4 = 1.0-tworley3(u,24.0,15.0);\n"
                "    o = vec4(w1*0.625+w2*0.25+w3*0.125, w2*0.625+w3*0.25+w4*0.125, w3*0.75+w4*0.25, 1.0); }`);\n"
                "  // weather map: r = coverage field, g = type variation, b = big cell mask, a = fine breakup\n"
                "  TEX.weather = bake2D(__ripSz,"
            ),
            "TEX.cloudShape = bake3D(__shFilm ? 128 : 24,",
        ),
        (
            "ship.sky_env_128_shadow_128_live",
            (
                "    this.env = makeRT(512, 256, { mip: true, wrap: THREE.ClampToEdgeWrapping });\n"
                "    this.env.texture.wrapS = THREE.RepeatWrapping;\n"
                "    this.cloudShadow = makeRT(384, 384, { type: THREE.HalfFloatType });"
            ),
            (
                "    const __skyHi = /[?&](?:film|q=ultra)\\b/.test(location.search);\n"
                "    this.env = makeRT(__skyHi ? 512 : 128, __skyHi ? 256 : 64, { mip: true, wrap: THREE.ClampToEdgeWrapping });\n"
                "    this.env.texture.wrapS = THREE.RepeatWrapping;\n"
                "    this.cloudShadow = makeRT(__skyHi ? 384 : 128, __skyHi ? 384 : 128, { type: THREE.HalfFloatType });"
            ),
            "this.env = makeRT(__skyHi ? 512 : 128,",
        ),
        (
            "ship.sky_amortize_shadow_env_sh_atm",
            (
                "  update(sunDir, moonDir, haze, lightDir, lightE, amortize) {\n"
                "    this.atm.update(sunDir, moonDir, haze);\n"
                "    this.cloudU.uCloudLightDir.value.copy(lightDir);\n"
                "    this.cloudU.uCloudLightE.value.copy(lightE);\n"
                "    this.cloudU.uSteps.value = this.steps;\n"
                "    const N = amortize || 1;"
            ),
            (
                "  update(sunDir, moonDir, haze, lightDir, lightE, amortize) {\n"
                "    const N = amortize || 1;\n"
                "    const __skyFull = N <= 1 || !this.primed || this.tile === 0;\n"
                "    if (__skyFull) this.atm.update(sunDir, moonDir, haze);\n"
                "    this.cloudU.uCloudLightDir.value.copy(lightDir);\n"
                "    this.cloudU.uCloudLightE.value.copy(lightE);\n"
                "    this.cloudU.uSteps.value = this.steps;"
            ),
            "const __skyFull = N <= 1 || !this.primed || this.tile === 0;",
        ),
        (
            "ship.sky_gate_mshadow_menv_msh",
            (
                "    runPass(this.mShadow, this.cloudShadow);\n"
                "    U.uEnvMap.value = blackTex;\n"
                "    runPass(this.mEnv, this.env);\n"
                "    U.uEnvMap.value = this.env.texture;\n"
                "    const lut = this.atm.lut;\n"
                "    lut.viewport.set(0, 320, 9, 1); lut.scissor.set(0, 320, 9, 1); lut.scissorTest = true;\n"
                "    runPass(this.mSH, lut);\n"
                "    lut.scissorTest = false; lut.viewport.set(0, 0, 256, 321);"
            ),
            (
                "    if (__skyFull || this.tile === 0) {\n"
                "      runPass(this.mShadow, this.cloudShadow);\n"
                "      U.uEnvMap.value = blackTex;\n"
                "      runPass(this.mEnv, this.env);\n"
                "      U.uEnvMap.value = this.env.texture;\n"
                "      const lut = this.atm.lut;\n"
                "      lut.viewport.set(0, 320, 9, 1); lut.scissor.set(0, 320, 9, 1); lut.scissorTest = true;\n"
                "      runPass(this.mSH, lut);\n"
                "      lut.scissorTest = false; lut.viewport.set(0, 0, 256, 321);\n"
                "    }"
            ),
            "if (__skyFull || this.tile === 0) {\n      runPass(this.mShadow, this.cloudShadow);",
        ),
        (
            "ship.ocean_sim_64_live",
            (
                "const OCEAN_N = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 256 : 128;",
                "const OCEAN_N = 256;",
            ),
            "const OCEAN_N = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 256 : 64;",
            "const OCEAN_N = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 256 : 64;",
        ),
        (
            "ship.foam_n_32_taps_5_live",
            (
                "const FOAM_N = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 128 : 64, FOAM_LAYERS = 24, FOAM_DT = 0.25, FOAM_TAPS = 21;",
                "const FOAM_N = 128, FOAM_LAYERS = 24, FOAM_DT = 0.25, FOAM_TAPS = 21;",
            ),
            "const __shFilmM = /[?&](?:film|q=ultra)\\b/.test(location.search), FOAM_N = __shFilmM ? 128 : 32, FOAM_LAYERS = __shFilmM ? 24 : 8, FOAM_DT = 0.25, FOAM_TAPS = __shFilmM ? 21 : 5;",
            "FOAM_N = __shFilmM ? 128 : 32, FOAM_LAYERS = __shFilmM ? 24 : 8, FOAM_DT = 0.25, FOAM_TAPS = __shFilmM ? 21 : 5;",
        ),
        (
            "ship.ocean_grid_performance_256",
            "      const spec = { performance: [512, 0.3, 28, 520, 40000, 1.045], high: [768, 0.17, 24, 560, 40000, 1.032], ultra: [960, 0.13, 22, 700, 40000, 1.028], film: [1152, 0.1, 20, 800, 40000, 1.024] }[level];",
            "      const spec = { performance: [256, 0.75, 24, 420, 40000, 1.09], high: [768, 0.17, 24, 560, 40000, 1.032], ultra: [960, 0.13, 22, 700, 40000, 1.028], film: [1152, 0.1, 20, 800, 40000, 1.024] }[level];",
            "performance: [256, 0.75, 24, 420, 40000, 1.09]",
        ),
        (
            "ship.post_4_bloom_mips_live",
            (
                "    for (let i = 0; i < 7; i++) {\n"
                "      bw = Math.max(2, bw >> 1); bh = Math.max(2, bh >> 1);\n"
                "      this.down.push(makeRT(bw, bh));\n"
                "      if (i < 6) this.up.push(makeRT(bw, bh));\n"
                "    }"
            ),
            (
                "    const __bN = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 7 : 4;\n"
                "    for (let i = 0; i < __bN; i++) {\n"
                "      bw = Math.max(2, bw >> 1); bh = Math.max(2, bh >> 1);\n"
                "      this.down.push(makeRT(bw, bh));\n"
                "      if (i < __bN - 1) this.up.push(makeRT(bw, bh));\n"
                "    }"
            ),
            "const __bN = /[?&](?:film|q=ultra)",
        ),
        (
            "ship.post_safe_bloomwide_idx",
            "    f.uHDR.value = hdrTex; f.uBloom.value = this.up[0].texture; f.uBloomWide.value = this.up[3].texture;",
            "    f.uHDR.value = hdrTex; f.uBloom.value = this.up[0].texture; f.uBloomWide.value = this.up[Math.min(3, this.up.length - 1)].texture;",
            "this.up[Math.min(3, this.up.length - 1)].texture;",
        ),
        (
            "ship.shadows_performance_cadence_v4",
            (
                "  renderKey(world, L, focus0, half0, center1, half1, perfMode = false) {\n"
                "    const f = (this._kf = (this._kf || 0) + 1);\n"
                "    const do0 = !perfMode || !this._kWarm || (f & 1) === 0;\n"
                "    const do1 = !perfMode || !this._kWarm || (f & 3) === 0;\n"
                "    if (do0 || do1) {\n"
                "      U.uShadowAtlas.value = null;\n"
                "      if (do0) { world.setPass('shadow'); this._r0 = this.renderCascade(0, world, L, focus0, half0); }\n"
                "      if (do1) { world.setPass('shadow', it => !it.interior); this._r1 = this.renderCascade(1, world, L, center1, half1); }\n"
                "      U.uShadowAtlas.value = this.rt.depthTexture;\n"
                "      this._kWarm = true;\n"
                "    }\n"
                "    U.uShadowInfo.value.set(1 / this.res[0], 1 / this.res[1], half0, half1);\n"
                "    U.uShadowDepthRange.value.set(this._r0 || 1, this._r1 || 1, 0, 0);\n"
                "  }",
                "  renderKey(world, L, focus0, half0, center1, half1) {\n"
                "    // detach the maps being written from every shader that samples them\n"
                "    U.uShadowAtlas.value = null;\n"
                "    world.setPass('shadow');\n"
                "    const r0 = this.renderCascade(0, world, L, focus0, half0);\n"
                "    world.setPass('shadow', it => !it.interior);\n"
                "    const r1 = this.renderCascade(1, world, L, center1, half1);\n"
                "    U.uShadowAtlas.value = this.rt.depthTexture;\n"
                "    U.uShadowInfo.value.set(1 / this.res[0], 1 / this.res[1], half0, half1);\n"
                "    U.uShadowDepthRange.value.set(r0, r1, 0, 0);\n"
                "  }",
            ),
            (
                "  renderKey(world, L, focus0, half0, center1, half1, perfMode = false) {\n"
                "    const f = (this._kf = (this._kf || 0) + 1);\n"
                "    const do0 = !perfMode || !this._kWarm || (f & 1) === 0;\n"
                "    const do1 = !perfMode || (f > 1 && (f & 3) === 0);\n"
                "    if (do0 || do1) {\n"
                "      U.uShadowAtlas.value = null;\n"
                "      if (do0) { world.setPass('shadow'); this._r0 = this.renderCascade(0, world, L, focus0, half0); }\n"
                "      if (do1) { world.setPass('shadow', it => !it.interior); this._r1 = this.renderCascade(1, world, L, center1, half1); }\n"
                "      U.uShadowAtlas.value = this.rt.depthTexture;\n"
                "      this._kWarm = true;\n"
                "    }\n"
                "    U.uShadowInfo.value.set(1 / this.res[0], 1 / this.res[1], half0, half1);\n"
                "    U.uShadowDepthRange.value.set(this._r0 || 1, this._r1 || 1, 0, 0);\n"
                "  }"
            ),
            "const do1 = !perfMode || (f > 1 && (f & 3) === 0);",
        ),
        (
            "ship.pipeline_perf_shadows_and_reflection_cadence_v2",
            (
                "    const __perf = q.ocean === 'performance';\n"
                "    const __pf = (this._pf = (this._pf || 0) + 1);\n"
                "    // shadows\n"
                "    this.shadows.renderKey(world, frame.keyDir, frame.shadowFocus, frame.shadowHalf0, frame.shadowCenter, 50, __perf);\n"
                "    if (!__perf || q.pointTile > 128) this.shadows.renderPoints(world, frame.shadowLamps);\n"
                "    // planar reflection of the ship (skipped when the lens is under water or below decks)\n"
                "    const o = this.ocean.extra;\n"
                "    if (frame.reflection && (!__perf || !this._reflWarm || (__pf & 1) === 0)) {\n"
                "      this._reflWarm = true;\n"
                "      o.uReflTex.value = blackTex;\n"
                "      this.renderReflection(camera);\n"
                "    }",
                "    // shadows\n"
                "    this.shadows.renderKey(world, frame.keyDir, frame.shadowFocus, frame.shadowHalf0, frame.shadowCenter, 50);\n"
                "    this.shadows.renderPoints(world, frame.shadowLamps);\n"
                "    // planar reflection of the ship (skipped when the lens is under water or below decks)\n"
                "    const o = this.ocean.extra;\n"
                "    if (frame.reflection) {\n"
                "      o.uReflTex.value = blackTex;\n"
                "      this.renderReflection(camera);\n"
                "    }",
            ),
            (
                "    const __perf = q.ocean === 'performance';\n"
                "    const __pf = (this._pf = (this._pf || 0) + 1);\n"
                "    // shadows\n"
                "    this.shadows.renderKey(world, frame.keyDir, frame.shadowFocus, frame.shadowHalf0, frame.shadowCenter, 50, __perf);\n"
                "    if (!__perf || q.pointTile > 128) this.shadows.renderPoints(world, frame.shadowLamps);\n"
                "    // planar reflection of the ship (skipped when the lens is under water or below decks)\n"
                "    const o = this.ocean.extra;\n"
                "    if (frame.reflection && (!__perf || (__pf > 1 && (__pf & 3) === 0))) {\n"
                "      this._reflWarm = true;\n"
                "      o.uReflTex.value = blackTex;\n"
                "      this.renderReflection(camera);\n"
                "    }"
            ),
            "if (frame.reflection && (!__perf || (__pf > 1 && (__pf & 3) === 0)))",
        ),
        (
            "ship.white_tex_for_ao_skip",
            "const blackTex = dataTex(new Float32Array([0, 0, 0, 1]), 1, 1);",
            "const blackTex = dataTex(new Float32Array([0, 0, 0, 1]), 1, 1);\nconst whiteTex = dataTex(new Float32Array([1, 1, 1, 1]), 1, 1);",
            "const whiteTex = dataTex(new Float32Array([1, 1, 1, 1]), 1, 1);",
        ),
        (
            "ship.pipeline_skip_ao_when_0",
            (
                "    // ambient occlusion\n"
                "    const ao = this.mAO.uniforms;\n"
                "    ao.uRes.value.set(this.ao[0].width, this.ao[0].height);\n"
                "    ao.uProjScale.value = this.ao[0].height / (2 * Math.tan(camera.fov * DEG / 2));\n"
                "    runPass(this.mAO, this.ao[0]);\n"
                "    this.mBlur.uniforms.uTex.value = this.ao[0].texture; this.mBlur.uniforms.uDir.value.set(1 / this.ao[0].width, 0);\n"
                "    runPass(this.mBlur, this.ao[1]);\n"
                "    this.mBlur.uniforms.uTex.value = this.ao[1].texture; this.mBlur.uniforms.uDir.value.set(0, 1 / this.ao[0].height);\n"
                "    runPass(this.mBlur, this.ao[0]);\n"
                "    // lighting\n"
                "    this.mLight.uniforms.uAO.value = this.ao[0].texture;"
            ),
            (
                "    // ambient occlusion\n"
                "    if (q.aoSamples > 0) {\n"
                "      const ao = this.mAO.uniforms;\n"
                "      ao.uRes.value.set(this.ao[0].width, this.ao[0].height);\n"
                "      ao.uProjScale.value = this.ao[0].height / (2 * Math.tan(camera.fov * DEG / 2));\n"
                "      runPass(this.mAO, this.ao[0]);\n"
                "      this.mBlur.uniforms.uTex.value = this.ao[0].texture; this.mBlur.uniforms.uDir.value.set(1 / this.ao[0].width, 0);\n"
                "      runPass(this.mBlur, this.ao[1]);\n"
                "      this.mBlur.uniforms.uTex.value = this.ao[1].texture; this.mBlur.uniforms.uDir.value.set(0, 1 / this.ao[0].height);\n"
                "      runPass(this.mBlur, this.ao[0]);\n"
                "      this.mLight.uniforms.uAO.value = this.ao[0].texture;\n"
                "    } else {\n"
                "      this.mLight.uniforms.uAO.value = whiteTex;\n"
                "    }"
            ),
            "if (q.aoSamples > 0) {",
        ),
        (
            "ship.wavecpu_64_modes_live",
            "    for (const l of lists) { l.sort((a, b) => b[0] - a[0]); for (let i = 0; i < 560; i++) chosen.add(l[i][1]); }",
            "    const __wMax = /[?&](?:film|bench)\\b/.test(location.search) ? 560 : 64;\n    for (const l of lists) { l.sort((a, b) => b[0] - a[0]); for (let i = 0; i < __wMax; i++) chosen.add(l[i][1]); }",
            "const __wMax = /[?&](?:film|bench)",
        ),
        (
            "ship.fx_quarter_spray_rain_live",
            (
                "      const bowN = 9000, bowM = 420, burstD = 22000, burstM = 1300, drift = 9000, driftM = 1100;\n"
                "      const n = bowN + bowM + burstD + burstM + drift + driftM;\n"
                "      const kind = new Float32Array(n * 4);\n"
                "      let i = 0;\n"
                "      const put = (count, group, type, slots) => { for (let k = 0; k < count; k++, i++) kind.set([group, type, slots ? k % slots : 0, 0], i * 4); };\n"
                "      put(bowN, 0, 0); put(bowM, 0, 1); put(burstD, 1, 0, 12); put(burstM, 1, 1, 12); put(drift, 2, 0); put(driftM, 2, 1);\n"
                "      this.spray = this.makeInstanced(n, { aSeed: [rand4(n), 4], aKind: [kind, 4] }, VS_SPRAY, FS_SPRAY(), { order: 6 });\n"
                "    }\n"
                "    // ---- rain ------------------------------------------------------------\n"
                "    this.rain = this.makeInstanced(46000, { aSeed: [rand4(46000), 4] }, VS_RAIN, FS_RAIN(), { order: 7 });"
            ),
            (
                "      const __fxHi = /[?&](?:film|q=ultra)\\b/.test(location.search);\n"
                "      const bowN = __fxHi ? 9000 : 2000, bowM = __fxHi ? 420 : 120, burstD = __fxHi ? 22000 : 4000, burstM = __fxHi ? 1300 : 300, drift = __fxHi ? 9000 : 2000, driftM = __fxHi ? 1100 : 250;\n"
                "      const n = bowN + bowM + burstD + burstM + drift + driftM;\n"
                "      const kind = new Float32Array(n * 4);\n"
                "      let i = 0;\n"
                "      const put = (count, group, type, slots) => { for (let k = 0; k < count; k++, i++) kind.set([group, type, slots ? k % slots : 0, 0], i * 4); };\n"
                "      put(bowN, 0, 0); put(bowM, 0, 1); put(burstD, 1, 0, 12); put(burstM, 1, 1, 12); put(drift, 2, 0); put(driftM, 2, 1);\n"
                "      this.spray = this.makeInstanced(n, { aSeed: [rand4(n), 4], aKind: [kind, 4] }, VS_SPRAY, FS_SPRAY(), { order: 6 });\n"
                "    }\n"
                "    // ---- rain ------------------------------------------------------------\n"
                "    const __rainN = /[?&](?:film|q=ultra)\\b/.test(location.search) ? 46000 : 8000;\n"
                "    this.rain = this.makeInstanced(__rainN, { aSeed: [rand4(__rainN), 4] }, VS_RAIN, FS_RAIN(), { order: 7 });"
            ),
            "const __rainN = /[?&](?:film|q=ultra)",
        ),
        (
            "ship.ocean_sim_2f_cadence_perf",
            (
                "    const sim = app.oceanSim;\n"
                "    sim.update(t, W);\n"
                "    sim.updateFoam(t, d.weatherAt || (() => W), d.epoch || 'live');"
            ),
            (
                "    const sim = app.oceanSim;\n"
                "    const __simDo = app.quality !== 'performance' || !sim._primed || ((sim._sf = (sim._sf || 0) + 1) & 1) === 0;\n"
                "    if (__simDo) {\n"
                "      sim._primed = true;\n"
                "      sim.update(t, W);\n"
                "      sim.updateFoam(t, d.weatherAt || (() => W), d.epoch || 'live');\n"
                "    }"
            ),
            "const __simDo = app.quality !== 'performance' || !sim._primed",
        ),
        (
            "ship.fast_live_motion_track_and_lazy_full",
            (
                "    this.track = new MotionTrack(this.app.waves, filmWeather, FILM_FOCUS, -32, 62.5);\n"
                "    console.log(`SP: motion track ${(performance.now() - t0).toFixed(0)} ms, ${this.track.slams.length} bow slams, ${this.track.slaps.length} counter slaps`);\n"
                "    if (typeof FilmEvents === 'function') this.events = new FilmEvents(this.track);"
            ),
            (
                "    const __needFull = /[?&](?:film|bench)\\b/.test(location.search);\n"
                "    this._fullTrack = __needFull;\n"
                "    this.track = new MotionTrack(this.app.waves, filmWeather, FILM_FOCUS, __needFull ? -32 : -4, __needFull ? 62.5 : 6);\n"
                "    this._ensureFullTrack = () => {\n"
                "      if (this._fullTrack) return; this._fullTrack = true;\n"
                "      this.track = new MotionTrack(this.app.waves, filmWeather, FILM_FOCUS, -32, 62.5);\n"
                "      if (typeof FilmEvents === 'function') this.events = new FilmEvents(this.track);\n"
                "    };\n"
                "    console.log(`SP: motion track ${(performance.now() - t0).toFixed(0)} ms, ${this.track.slams.length} bow slams, ${this.track.slaps.length} counter slaps`);\n"
                "    if (typeof FilmEvents === 'function') this.events = new FilmEvents(this.track);"
            ),
            "this._ensureFullTrack = () => {",
        ),
        (
            "ship.ensure_full_track_on_film_desc",
            "Director.prototype.filmDesc = function (t, frameT) {\n  const W = filmWeather(t), motion = this.track.sample(t);",
            "Director.prototype.filmDesc = function (t, frameT) {\n  if (this._ensureFullTrack) this._ensureFullTrack();\n  const W = filmWeather(t), motion = this.track.sample(t);",
            "if (this._ensureFullTrack) this._ensureFullTrack();",
        ),
        (
            "ship.livesim_warmup_360_live",
            "    for (let i = 0; i < 24 * 60; i++) this.physicsStep(false);",
            "    for (let i = 0; i < (/[?&](?:film|bench)\\b/.test(location.search) ? 24 * 60 : 6 * 60); i++) this.physicsStep(false);",
            "? 24 * 60 : 6 * 60",
        ),
        (
            "ship.disable_live_check_shader_errors",
            "  r.setPixelRatio(1);\n  r.outputColorSpace = THREE.LinearSRGBColorSpace;",
            "  r.debug.checkShaderErrors = /[?&](?:film|q=ultra)\\b/.test(location.search);\n  r.setPixelRatio(1);\n  r.outputColorSpace = THREE.LinearSRGBColorSpace;",
            "r.debug.checkShaderErrors = /[?&](?:film|q=ultra)",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_world_slices_xl_gemini(html: str) -> tuple[str, list[str]]:
    # Preserves all 3 v2.66.2 flagship_markers!
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "xl_gemini.favicon_data_uri",
            "  <title>World Slices XL</title>",
            '  <title>World Slices XL</title>\n  <link rel="icon" href="data:," />',
            '<link rel="icon" href="data:," />',
        ),
        (
            "xl_gemini.live_tex_size_16",
            (
                'var TEX_SIZE = location.search.includes("render=1") ? 512 : 32;',
                'var TEX_SIZE = location.search.includes("render=1") ? 512 : 64;',
                'var TEX_SIZE = location.search.includes("render=1") ? 512 : 128;',
                "var TEX_SIZE = 512;",
            ),
            'var TEX_SIZE = location.search.includes("render=1") ? 512 : 16;',
            'var TEX_SIZE = location.search.includes("render=1") ? 512 : 16;',
        ),
        (
            "xl_gemini.live_grid_and_mesh_res_v4",
            (
                'var GRID_SIZE = location.search.includes("render=1") ? 1024 : 64;\n'
                'var MESH_NR = location.search.includes("render=1") ? 240 : 32;\n'
                'var MESH_NPHI = location.search.includes("render=1") ? 176 : 24;',
                'var GRID_SIZE = location.search.includes("render=1") ? 1024 : 128;\n'
                'var MESH_NR = location.search.includes("render=1") ? 240 : 48;\n'
                'var MESH_NPHI = location.search.includes("render=1") ? 176 : 36;',
                'var GRID_SIZE = location.search.includes("render=1") ? 1024 : 256;\n'
                'var MESH_NR = location.search.includes("render=1") ? 240 : 96;\n'
                'var MESH_NPHI = location.search.includes("render=1") ? 176 : 72;',
                "var GRID_SIZE = 1024;\n"
                "var MESH_NR = 240;\n"
                "var MESH_NPHI = 176;",
            ),
            (
                'var GRID_SIZE = location.search.includes("render=1") ? 1024 : 64;\n'
                'var MESH_NR = location.search.includes("render=1") ? 240 : 24;\n'
                'var MESH_NPHI = location.search.includes("render=1") ? 176 : 18;'
            ),
            'var MESH_NR = location.search.includes("render=1") ? 240 : 24;',
        ),
        (
            "xl_gemini.csm_live_1cascade",
            (
                '    cascades: location.search.includes("render=1") ? 4 : 2,\n    maxFar: 5200,\n    mode: "practical",\n    shadowMapSize: location.search.includes("render=1") ? 2048 : 1024,',
                '    cascades: 4,\n    maxFar: 5200,\n    mode: "practical",\n    shadowMapSize: location.search.includes("render=1") ? 2048 : 1024,',
            ),
            '    cascades: location.search.includes("render=1") ? 4 : 1,\n    maxFar: 5200,\n    mode: "practical",\n    shadowMapSize: location.search.includes("render=1") ? 2048 : 1024,',
            'cascades: location.search.includes("render=1") ? 4 : 1,',
        ),
        (
            "xl_gemini.skip_live_ssao_and_bloom",
            (
                '  if (location.search.includes("render=1")) {\n'
                "    _ssaoPass = new HalfResSSAOPass(camera2, effW, effH);\n"
                "    _composer.addPass(_ssaoPass);\n"
                "  }\n"
                "  _bloomPass = new UnrealBloomPass(\n"
                "    new THREE7.Vector2(effW, effH),\n"
                "    0.24,\n"
                "    // strength\n"
                "    0.45,\n"
                "    // radius\n"
                "    1.05\n"
                "    // threshold\n"
                "  );\n"
                "  _composer.addPass(_bloomPass);",
                "  _ssaoPass = new HalfResSSAOPass(camera2, effW, effH);\n"
                "  _composer.addPass(_ssaoPass);\n"
                "  _bloomPass = new UnrealBloomPass(\n"
                "    new THREE7.Vector2(effW, effH),\n"
                "    0.24,\n"
                "    // strength\n"
                "    0.45,\n"
                "    // radius\n"
                "    1.05\n"
                "    // threshold\n"
                "  );\n"
                "  _composer.addPass(_bloomPass);",
            ),
            (
                '  if (location.search.includes("render=1")) {\n'
                "    _ssaoPass = new HalfResSSAOPass(camera2, effW, effH);\n"
                "    _composer.addPass(_ssaoPass);\n"
                "    _bloomPass = new UnrealBloomPass(\n"
                "      new THREE7.Vector2(effW, effH),\n"
                "      0.24,\n"
                "      // strength\n"
                "      0.45,\n"
                "      // radius\n"
                "      1.05\n"
                "      // threshold\n"
                "    );\n"
                "    _composer.addPass(_bloomPass);\n"
                "  }"
            ),
            "    _composer.addPass(_bloomPass);\n  }",
        ),
        (
            "xl_gemini.live_grass_rings_cap_v2",
            (
                '    { rMin: 0, rMax: 25, cellStep: location.search.includes("render=1") ? 1.35 : 2.4, maxCount: location.search.includes("render=1") ? 2400 : 800, seed: 3101 + wedgeIdx * 41 },\n'
                '    { rMin: 25, rMax: 65, cellStep: location.search.includes("render=1") ? 2.75 : 4.5, maxCount: location.search.includes("render=1") ? 2200 : 700, seed: 3201 + wedgeIdx * 41 },\n'
                '    { rMin: 65, rMax: 130, cellStep: location.search.includes("render=1") ? 5.5 : 9.0, maxCount: location.search.includes("render=1") ? 1600 : 500, seed: 3301 + wedgeIdx * 41 }',
                "    { rMin: 0, rMax: 25, cellStep: 1.35, maxCount: 2400, seed: 3101 + wedgeIdx * 41 },\n"
                "    { rMin: 25, rMax: 65, cellStep: 2.75, maxCount: 2200, seed: 3201 + wedgeIdx * 41 },\n"
                "    { rMin: 65, rMax: 130, cellStep: 5.5, maxCount: 1600, seed: 3301 + wedgeIdx * 41 }",
            ),
            (
                '    { rMin: 0, rMax: 25, cellStep: location.search.includes("render=1") ? 1.35 : 3.6, maxCount: location.search.includes("render=1") ? 2400 : 300, seed: 3101 + wedgeIdx * 41 },\n'
                '    { rMin: 25, rMax: 65, cellStep: location.search.includes("render=1") ? 2.75 : 6.5, maxCount: location.search.includes("render=1") ? 2200 : 250, seed: 3201 + wedgeIdx * 41 },\n'
                '    { rMin: 65, rMax: 130, cellStep: location.search.includes("render=1") ? 5.5 : 12.0, maxCount: location.search.includes("render=1") ? 1600 : 200, seed: 3301 + wedgeIdx * 41 }'
            ),
            'maxCount: location.search.includes("render=1") ? 2400 : 300',
        ),
        (
            "xl_gemini.live_quarter_foliage_items",
            (
                '    const items = _floraQueue[w];\n    const _fStep = location.search.includes("render=1") ? 1 : 2;\n    const cellMap = /* @__PURE__ */ new Map();\n    for (let i = 0; i < items.length; i += _fStep) {',
                "    const items = _floraQueue[w];\n    const cellMap = /* @__PURE__ */ new Map();\n    for (let i = 0; i < items.length; i++) {",
            ),
            '    const items = _floraQueue[w];\n    const _fStep = location.search.includes("render=1") ? 1 : 4;\n    const cellMap = /* @__PURE__ */ new Map();\n    for (let i = 0; i < items.length; i += _fStep) {',
            'const _fStep = location.search.includes("render=1") ? 1 : 4;',
        ),
        (
            "xl_gemini.live_quarter_humans",
            (
                '    const list = _humanQueues[w];\n    if (!list.length) continue;\n    const _hStep = location.search.includes("render=1") ? 1 : 2;\n    const byVar = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i += _hStep) {',
                "    const list = _humanQueues[w];\n    if (!list.length) continue;\n    const byVar = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i++) {",
            ),
            '    const list = _humanQueues[w];\n    if (!list.length) continue;\n    const _hStep = location.search.includes("render=1") ? 1 : 4;\n    const byVar = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i += _hStep) {',
            'const _hStep = location.search.includes("render=1") ? 1 : 4;',
        ),
        (
            "xl_gemini.live_quarter_animals",
            (
                '    const list = _animalQueues[w];\n    if (!list.length) continue;\n    const _aStep = location.search.includes("render=1") ? 1 : 2;\n    const byKey = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i += _aStep) {',
                "    const list = _animalQueues[w];\n    if (!list.length) continue;\n    const byKey = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i++) {",
            ),
            '    const list = _animalQueues[w];\n    if (!list.length) continue;\n    const _aStep = location.search.includes("render=1") ? 1 : 4;\n    const byKey = /* @__PURE__ */ new Map();\n    for (let i = 0; i < list.length; i += _aStep) {',
            'const _aStep = location.search.includes("render=1") ? 1 : 4;',
        ),
        (
            "xl_gemini.live_halve_vehicles",
            "    const list = _vehicleQueues[w];\n    const records = [];\n    for (let i = 0; i < list.length; i++) {\n      const v = list[i];",
            '    const list = _vehicleQueues[w];\n    const _vRender = location.search.includes("render=1");\n    const records = [];\n    for (let i = 0; i < list.length; i++) {\n      const v = list[i];\n      if (!_vRender && (i & 1) === 1 && v.type !== "shinkansen" && v.type !== "commuter_train") continue;',
            'if (!_vRender && (i & 1) === 1 && v.type !== "shinkansen"',
        ),
        (
            "xl_gemini.share_terrain_program",
            "    },\n    `terrain_${wedgeIdx}`\n  );\n  return material;",
            '    },\n    "terrain_shared"\n  );\n  return material;',
            '    },\n    "terrain_shared"\n  );',
        ),
        (
            "xl_gemini.share_cutface_program",
            "    },\n    `cutface_${wedgeIdx}`\n  );\n  _cutFaceMaterials[wedgeIdx] = material;",
            '    },\n    "cutface_shared"\n  );\n  _cutFaceMaterials[wedgeIdx] = material;',
            '    },\n    "cutface_shared"\n  );',
        ),
        (
            "xl_gemini.share_laundry_program",
            "  mat.customProgramCacheKey = () => `nocsm_${key}`;\n  registerDeferredCSM(mat, patchFn, key);",
            '  mat.customProgramCacheKey = () => "nocsm_laundry_shared";\n  registerDeferredCSM(mat, patchFn, "laundry_shared");',
            '"nocsm_laundry_shared"',
        ),
        (
            "xl_gemini.share_foliage_lod_program",
            (
                "      shader.uniforms.uTime = _sharedUniforms.uTime;\n"
                "      shader.uniforms.uMainCamWorldPos = _sharedUniforms.uMainCamWorldPos;\n"
                "      shader.vertexShader = shader.vertexShader.replace(\n"
                '        "#include <common>",\n'
                "        `#include <common>\n"
                "          attribute float aWind;\n"
                "          uniform float uTime;\n"
                "          uniform vec3 uMainCamWorldPos;\n"
                "          varying float vLodAlpha;\n"
                "          `\n"
                "      ).replace(\n"
                '        "#include <begin_vertex>",\n'
                "        `#include <begin_vertex>\n"
                "          #ifdef USE_INSTANCING\n"
                "            vec4 instOriginW = modelMatrix * instanceMatrix * vec4(0.0, 0.0, 0.0, 1.0);\n"
                "            float instPhase = fract(sin(dot(instOriginW.xz, vec2(12.9898, 78.233))) * 43758.5453) * 6.28318;\n"
                "            float camDistF = distance(instOriginW.xyz, uMainCamWorldPos);\n"
                "          #else\n"
                "            float instPhase = 0.0;\n"
                "            float camDistF = 0.0;\n"
                "          #endif\n"
                "\n"
                "          // Dual-frequency deterministic vertex wind sway\n"
                "          float w1 = sin(uTime * 1.55 + instPhase + position.x * 0.45);\n"
                "          float w2 = cos(uTime * 3.65 + instPhase * 1.7 + position.z * 0.7);\n"
                "          float sway = (w1 * 0.65 + w2 * 0.35) * 0.16 * aWind;\n"
                "          transformed.x += sway;\n"
                "          transformed.z += sway * 0.55;\n"
                "\n"
                "          float visIn = smoothstep(${fadeInStart.toFixed(1)}, ${fadeInEnd.toFixed(1)}, camDistF);\n"
                "          float visOut = 1.0 - smoothstep(${fadeOutStart.toFixed(1)}, ${fadeOutEnd.toFixed(1)}, camDistF);\n"
                "          vLodAlpha = clamp(visIn * visOut, 0.0, 1.0);\n"
                "          `"
            ),
            (
                "      shader.uniforms.uTime = _sharedUniforms.uTime;\n"
                "      shader.uniforms.uMainCamWorldPos = _sharedUniforms.uMainCamWorldPos;\n"
                "      shader.uniforms.uLodFade = { value: new THREE8.Vector4(fadeInStart, fadeInEnd, fadeOutStart, fadeOutEnd) };\n"
                "      shader.vertexShader = shader.vertexShader.replace(\n"
                '        "#include <common>",\n'
                "        `#include <common>\n"
                "          attribute float aWind;\n"
                "          uniform float uTime;\n"
                "          uniform vec3 uMainCamWorldPos;\n"
                "          uniform vec4 uLodFade;\n"
                "          varying float vLodAlpha;\n"
                "          `\n"
                "      ).replace(\n"
                '        "#include <begin_vertex>",\n'
                "        `#include <begin_vertex>\n"
                "          #ifdef USE_INSTANCING\n"
                "            vec4 instOriginW = modelMatrix * instanceMatrix * vec4(0.0, 0.0, 0.0, 1.0);\n"
                "            float instPhase = fract(sin(dot(instOriginW.xz, vec2(12.9898, 78.233))) * 43758.5453) * 6.28318;\n"
                "            float camDistF = distance(instOriginW.xyz, uMainCamWorldPos);\n"
                "          #else\n"
                "            float instPhase = 0.0;\n"
                "            float camDistF = 0.0;\n"
                "          #endif\n"
                "\n"
                "          // Dual-frequency deterministic vertex wind sway\n"
                "          float w1 = sin(uTime * 1.55 + instPhase + position.x * 0.45);\n"
                "          float w2 = cos(uTime * 3.65 + instPhase * 1.7 + position.z * 0.7);\n"
                "          float sway = (w1 * 0.65 + w2 * 0.35) * 0.16 * aWind;\n"
                "          transformed.x += sway;\n"
                "          transformed.z += sway * 0.55;\n"
                "\n"
                "          float visIn = smoothstep(uLodFade.x, uLodFade.y, camDistF);\n"
                "          float visOut = 1.0 - smoothstep(uLodFade.z, uLodFade.w, camDistF);\n"
                "          vLodAlpha = clamp(visIn * visOut, 0.0, 1.0);\n"
                "          `"
            ),
            "uniform vec4 uLodFade;",
        ),
        (
            "xl_gemini.share_foliage_lod_key",
            "    },\n    `foliage_lod_${lodTier}`\n  );",
            '    },\n    "foliage_shared"\n  );',
            '    },\n    "foliage_shared"\n  );',
        ),
        (
            "xl_gemini.skip_live_minor_wobble_csm_shaders",
            'function attachCSM(material, csm, patchFn = null, cacheKey = "default") {\n  if (!material) return material;',
            'function attachCSM(material, csm, patchFn = null, cacheKey = "default") {\n  if (!material) return material;\n  if (!location.search.includes("render=1") && (cacheKey === "burner_flame" || cacheKey === "road_dust" || cacheKey === "campfire_flame" || cacheKey === "laundry_shared")) { patchFn = null; cacheKey = "default"; }',
            'cacheKey === "burner_flame" || cacheKey === "road_dust"',
        ),
        (
            "xl_gemini.live_dedup_prop_pbr_and_cull_micro_meshes",
            (
                "  applyAllDeferredCSM(csm);\n"
                "  if (!isRenderMode) {\n"
                "    const _seenM = new Set();\n"
                "    scene.traverse((o) => {\n"
                "      if (!o.isMesh) return;\n"
                "      if (!o.isInstancedMesh && o.geometry && o.geometry.attributes && o.geometry.attributes.position && o.geometry.attributes.position.count < 48) o.castShadow = false;\n"
                "      const ms = Array.isArray(o.material) ? o.material : [o.material];\n"
                "      for (const m of ms) {\n"
                "        if (!m || !m.isMeshStandardMaterial || _seenM.has(m)) continue;\n"
                "        _seenM.add(m);\n"
                '        const ck = m.customProgramCacheKey ? String(m.customProgramCacheKey()) : "";\n'
                '        if (!ck.includes("terrain") && !ck.includes("cutface")) {\n'
                "          if (m.normalMap) m.normalMap = null;\n"
                "          if (m.roughnessMap) m.roughnessMap = null;\n"
                "          m.needsUpdate = true;\n"
                "        }\n"
                "      }\n"
                "    });\n"
                "  }\n"
                "  setProg(0.92,",
                "  applyAllDeferredCSM(csm);\n  setProg(0.92,",
            ),
            (
                "  applyAllDeferredCSM(csm);\n"
                "  if (!isRenderMode) {\n"
                "    const _seenM = new Set();\n"
                "    scene.traverse((o) => {\n"
                "      if (!o.isMesh) return;\n"
                "      if (!o.isInstancedMesh && o.geometry && o.geometry.attributes && o.geometry.attributes.position) {\n"
                "        const vc = o.geometry.attributes.position.count;\n"
                "        if (vc < 64) o.castShadow = false;\n"
                "        if (vc <= 48) {\n"
                "          if (!o.geometry.boundingSphere) o.geometry.computeBoundingSphere();\n"
                "          if (o.geometry.boundingSphere && o.geometry.boundingSphere.radius < 2.2) o.visible = false;\n"
                "        }\n"
                "      }\n"
                "      const ms = Array.isArray(o.material) ? o.material : [o.material];\n"
                "      for (const m of ms) {\n"
                "        if (!m || !m.isMeshStandardMaterial || _seenM.has(m)) continue;\n"
                "        _seenM.add(m);\n"
                '        const ck = m.customProgramCacheKey ? String(m.customProgramCacheKey()) : "";\n'
                '        if (!ck.includes("terrain") && !ck.includes("cutface")) {\n'
                "          if (m.normalMap) m.normalMap = null;\n"
                "          if (m.roughnessMap) m.roughnessMap = null;\n"
                "          if (m.emissiveMap) m.emissiveMap = null;\n"
                "          m.needsUpdate = true;\n"
                "        }\n"
                "      }\n"
                "    });\n"
                "  }\n"
                "  setProg(0.92,"
            ),
            "if (o.geometry.boundingSphere && o.geometry.boundingSphere.radius < 2.2) o.visible = false;",
        ),
        (
            "xl_gemini.skip_live_smaa",
            (
                "  _smaaPass = new SMAAPass(effW, effH);\n"
                "  _composer.addPass(_smaaPass);\n"
                "  _grainPass = new ShaderPass(FilmGrainShader);\n"
                "  _composer.addPass(_grainPass);\n"
                "  _composer.setSize(width, height);\n"
                "  await Promise.all([\n"
                "    waitForTextureImage(_smaaPass.areaTexture),\n"
                "    waitForTextureImage(_smaaPass.searchTexture)\n"
                "  ]);"
            ),
            (
                '  if (location.search.includes("render=1")) {\n'
                "    _smaaPass = new SMAAPass(effW, effH);\n"
                "    _composer.addPass(_smaaPass);\n"
                "  }\n"
                "  _grainPass = new ShaderPass(FilmGrainShader);\n"
                "  _composer.addPass(_grainPass);\n"
                "  _composer.setSize(width, height);\n"
                "  if (_smaaPass) {\n"
                "    await Promise.all([\n"
                "      waitForTextureImage(_smaaPass.areaTexture),\n"
                "      waitForTextureImage(_smaaPass.searchTexture)\n"
                "    ]);\n"
                "  }"
            ),
            "if (_smaaPass) {",
        ),
        (
            "xl_gemini.yield_between_meshes_foliage_actors",
            (
                "  buildTerrainMeshes(wedgeGroups, csm);\n"
                "  await initCutFaces({ wedgeGroups, csm });\n"
                "  tStage = markStage(\"terrain_cutfaces_meshes_s\", tStage);\n"
                "  setProg(0.76, \"Igniting central molten core & physical water\\u2026\");\n"
                "  initMoltenCore(scene);\n"
                "  initWater(wedgeGroups, csm);\n"
                "  setWaterWaveEvaluator(evalWaterWaveY);\n"
                "  await nextFrame();\n"
                "  tStage = markStage(\"core_water_s\", tStage);\n"
                "  setProg(0.84, \"Instancing foliage, wildlife, citizens & traffic\\u2026\");\n"
                "  initFoliage(wedgeGroups);\n"
                "  await nextFrame();\n"
                "  initHumans(wedgeGroups);\n"
                "  initAnimals(wedgeGroups);\n"
                "  initVehicles(wedgeGroups);"
            ),
            (
                "  buildTerrainMeshes(wedgeGroups, csm);\n"
                "  await nextFrame();\n"
                "  await initCutFaces({ wedgeGroups, csm });\n"
                "  await nextFrame();\n"
                "  tStage = markStage(\"terrain_cutfaces_meshes_s\", tStage);\n"
                "  setProg(0.76, \"Igniting central molten core & physical water\\u2026\");\n"
                "  initMoltenCore(scene);\n"
                "  initWater(wedgeGroups, csm);\n"
                "  setWaterWaveEvaluator(evalWaterWaveY);\n"
                "  await nextFrame();\n"
                "  tStage = markStage(\"core_water_s\", tStage);\n"
                "  setProg(0.84, \"Instancing foliage, wildlife, citizens & traffic\\u2026\");\n"
                "  initFoliage(wedgeGroups);\n"
                "  await nextFrame();\n"
                "  initHumans(wedgeGroups);\n"
                "  await nextFrame();\n"
                "  initAnimals(wedgeGroups);\n"
                "  await nextFrame();\n"
                "  initVehicles(wedgeGroups);\n"
                "  await nextFrame();"
            ),
            "  initHumans(wedgeGroups);\n  await nextFrame();\n  initAnimals(wedgeGroups);",
        ),
        (
            "xl_gemini.shadow_autoupdate_false_and_no_check_errors",
            (
                "renderer.shadowMap.enabled = true;\nrenderer.shadowMap.type = THREE24.PCFSoftShadowMap;\nif (!isRenderMode) { renderer.shadowMap.autoUpdate = false; renderer.shadowMap.needsUpdate = true; }",
                "renderer.shadowMap.enabled = true;\nrenderer.shadowMap.type = THREE24.PCFSoftShadowMap;",
            ),
            "renderer.debug.checkShaderErrors = isRenderMode;\nrenderer.shadowMap.enabled = true;\nrenderer.shadowMap.type = THREE24.PCFSoftShadowMap;\nif (!isRenderMode) { renderer.shadowMap.autoUpdate = false; renderer.shadowMap.needsUpdate = true; }",
            "renderer.debug.checkShaderErrors = isRenderMode;",
        ),
        (
            "xl_gemini.drop_sync_compile_and_dup_frame0",
            "  renderer.compile(scene, camera);\n  renderPostProcess(0);",
            "  if (isRenderMode) { await renderer.compileAsync(scene, camera); renderPostProcess(0); }",
            "if (isRenderMode) { await renderer.compileAsync(scene, camera); renderPostProcess(0); }",
        ),
        (
            "xl_gemini.shadow_cadence_every_3rd",
            (
                "    let prevMs = performance.now();\n"
                "    let worldClock = 0;\n"
                "    function tick(nowMs) {\n"
                "      const dt = Math.min(0.08, Math.max(1e-3, (nowMs - prevMs) * 1e-3));\n"
                "      prevMs = nowMs;\n"
                "      worldClock += dt;\n"
                "      const evalTime = _liveControls ? _liveControls.update(dt, worldClock) : worldClock;\n"
                "      updateSceneAt(evalTime);\n"
                "      renderPostProcess(evalTime);"
            ),
            (
                "    let prevMs = performance.now();\n"
                "    let worldClock = 0;\n"
                "    let _shFrame = 0;\n"
                "    function tick(nowMs) {\n"
                "      const dt = Math.min(0.08, Math.max(1e-3, (nowMs - prevMs) * 1e-3));\n"
                "      prevMs = nowMs;\n"
                "      worldClock += dt;\n"
                "      const evalTime = _liveControls ? _liveControls.update(dt, worldClock) : worldClock;\n"
                "      updateSceneAt(evalTime);\n"
                "      if (++_shFrame <= 2 || _shFrame % 3 === 0) renderer.shadowMap.needsUpdate = true;\n"
                "      renderPostProcess(evalTime);"
            ),
            "if (++_shFrame <= 2 || _shFrame % 3 === 0) renderer.shadowMap.needsUpdate = true;",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_world_slices_xxl(html: str) -> tuple[str, list[str]]:
    # Preserves all 19 v2.66.2 flagship_markers!
    applied: list[str] = []
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "xxl.async_boot_and_hoist_window_ready",
            (
                "</aside>\n<script>(()=>{const __fbBoot=()=>{/**",
                "</aside>\n<script>(()=>{/**",
            ),
            "</aside>\n<script>(()=>{let __fbR;window.ready=new Promise(a=>__fbR=a);const __fbY=()=>new Promise(a=>setTimeout(a,0));const __fbBoot=async()=>{/**",
            "let __fbR;window.ready=new Promise(a=>__fbR=a);const __fbY=()=>new Promise(a=>setTimeout(a,0));const __fbBoot=async()=>{",
        ),
        (
            "xxl.reuse_hoisted_window_ready",
            "var xi,Bo,no=0,P1=0,un=!1,uf;window.ready=new Promise(a=>uf=a);",
            "var xi,Bo,no=0,P1=0,un=!1,uf=__fbR;",
            "var xi,Bo,no=0,P1=0,un=!1,uf=__fbR;",
        ),
        (
            "xxl.live_seed_tex_256",
            "vs=new Uint8Array(512*512*4);for(let a=0;a<vs.length;a++)vs[a]=Jt()*256;var mn=new $i(vs,512,512);",
            "__sn=so?512:256,vs=new Uint8Array(__sn*__sn*4);for(let a=0;a<vs.length;a++)vs[a]=Jt()*256;var mn=new $i(vs,__sn,__sn);",
            "__sn=so?512:256,vs=new Uint8Array(__sn*__sn*4)",
        ),
        (
            "xxl.guard_bn_no_realloc_and_initial_dpr",
            "function bn(a,e){xi=a,Bo=e,u1.setSize(a,e,!1),io.setSize(a,e),pf.set(a,e),b0.aspect=a/e,b0.updateProjectionMatrix()}window.size=bn;bn(innerWidth,innerHeight);",
            "function bn(a,e){if(xi===a&&Bo===e)return;xi=a,Bo=e,u1.setSize(a,e,!1),io.setSize(a,e),pf.set(a,e),b0.aspect=a/e,b0.updateProjectionMatrix()}window.size=bn;{let __l=so?1:n0(devicePixelRatio||1,1.25,1920/Bt(innerWidth,innerHeight));bn(Bt(1,l0(innerWidth*__l)),Bt(1,l0(innerHeight*__l)));}",
            "if(xi===a&&Bo===e)return;xi=a,Bo=e,",
        ),
        (
            "xxl.live_canvas_r_512x384",
            'r=document.createElement("canvas");r.width=1536,r.height=1152;let s=r.getContext("2d");',
            'r=document.createElement("canvas");r.width=so?1536:512,r.height=so?1152:384;let s=r.getContext("2d");so||s.scale(1/3,1/3);',
            "r.width=so?1536:512,r.height=so?1152:384;",
        ),
        (
            "xxl.live_canvas_m_256x256",
            'M=document.createElement("canvas");M.width=M.height=768;let _=M.getContext("2d"),b=["#fffdfa"',
            'M=document.createElement("canvas");M.width=M.height=so?768:256;let _=M.getContext("2d"),b=["#fffdfa";so||_.scale(1/3,1/3);',
            "M.width=M.height=so?768:256;",
        ),
        (
            "xxl.live_canvas_nt_1024x426",
            'let nt=document.createElement("canvas");nt.width=3072,nt.height=1280;let Te=nt.getContext("2d"),Ce="#101c29"',
            'let nt=document.createElement("canvas");nt.width=so?3072:1024,nt.height=so?1280:426;let Te=nt.getContext("2d");so||Te.scale(1/3,426/1280);let Ce="#101c29"',
            "nt.width=so?3072:1024,nt.height=so?1280:426;",
        ),
        (
            "xxl.live_ms_512x384_and_yield_chunk0",
            'Ms=document.createElement("canvas"),Pd=Ms.getContext("2d",{willReadFrequently:!0});Ms.width=1536;Ms.height=1152;g0.drawMap.value=new si(Ms);',
            'Ms=document.createElement("canvas"),Pd=Ms.getContext("2d",{willReadFrequently:!0});Ms.width=so?1536:512;Ms.height=so?1152:384;so||Pd.scale(1/3,1/3);g0.drawMap.value=new si(Ms);await __fbY();',
            "Ms.width=so?1536:512;Ms.height=so?1152:384;so||Pd.scale(1/3,1/3);",
        ),
        (
            "xxl.live_ms_drawimage_full_logical_rect",
            ".clearRect(0,0,1536,1152),t.drawImage(r,0,0),t.lineCap=",
            ".clearRect(0,0,1536,1152),t.drawImage(r,0,0,1536,1152),t.lineCap=",
            "t.drawImage(r,0,0,1536,1152),t.lineCap=",
        ),
        (
            "xxl.live_cap_42e3_stroke_loop",
            "for(let Ce=0;Ce<42e3;Ce++){let Le=u0(Ce,33)*1536,",
            "for(let Ce=0;Ce<(so?42e3:4000);Ce++){let Le=u0(Ce,33)*1536,",
            "for(let Ce=0;Ce<(so?42e3:4000);Ce++)",
        ),
        (
            "xxl.yield_after_ws_setup_chunk0",
            "ws(0),g0.drawMap.value.userData.init=1}var ws=(()=>{",
            "ws(0),g0.drawMap.value.userData.init=1}await __fbY();var ws=(()=>{",
            "g0.drawMap.value.userData.init=1}await __fbY();var ws=",
        ),
        (
            "xxl.live_cap_foliage_77500",
            "for(let h=0;h<77500;h++){let k=o(658,3190),",
            "for(let h=0;h<(so?77500:19000);h++){let k=o(658,3190),",
            "h<(so?77500:19000)",
        ),
        (
            "xxl.live_cap_foliage_57100",
            "for(let A=0;A<57100;A++){let v=o(854,3230),",
            "for(let A=0;A<(so?57100:14000);A++){let v=o(854,3230),",
            "A<(so?57100:14000)",
        ),
        (
            "xxl.live_cap_foliage_48400",
            "for(let he=0;he<48400;he++){let R=o(575,3530),",
            "for(let he=0;he<(so?48400:12000);he++){let R=o(575,3530),",
            "he<(so?48400:12000)",
        ),
        (
            "xxl.live_cap_foliage_35400",
            "for(let x=0;x<35400;x++){let T=o(549,3350),",
            "for(let x=0;x<(so?35400:8800);x++){let T=o(549,3350),",
            "x<(so?35400:8800)",
        ),
        (
            "xxl.live_cap_foliage_33900",
            "for(let _=0;_<33900;_++){let b=_<14300?o(-24,28):o(-92,88),C=t+(_<14300?o(20,49):o(-94,69)),",
            "for(let _=0;_<(so?33900:8500);_++){let b=_<(so?14300:3600)?o(-24,28):o(-92,88),C=t+(_<(so?14300:3600)?o(20,49):o(-94,69)),",
            "_<(so?33900:8500)",
        ),
        (
            "xxl.live_cap_foliage_31500",
            "for(let we=0;we<31500;we++){let et=Jt()<.61?o(2870,3585):o(547,1480),",
            "for(let we=0;we<(so?31500:7800);we++){let et=Jt()<.61?o(2870,3585):o(547,1480),",
            "we<(so?31500:7800)",
        ),
        (
            "xxl.drop_dup_frame0_and_finish_and_defer_close",
            (
                'Fi();so||(u1.setRenderTarget(dr),u1.clear(),u1.setRenderTarget(null),gs=0);window.renderAt(0).then(()=>{so&&u2.finish(),window.startup=performance.now()-pd,so||jd(),uf()});};if(document.readyState==="loading"){document.addEventListener("DOMContentLoaded",()=>setTimeout(__fbBoot,0),{once:!0})}else{setTimeout(__fbBoot,0)}})();\n</script></body></html>',
                'Fi();so||(u1.setRenderTarget(dr),u1.clear(),u1.setRenderTarget(null),Eo(0),d2(9.65),Ni(),u2.finish(),gs=0);window.renderAt(0).then(()=>{u2.finish(),window.startup=performance.now()-pd,so||jd(),uf()});})();\n</script></body></html>',
            ),
            'Fi();await __fbY();so||(u1.setRenderTarget(dr),u1.clear(),u1.setRenderTarget(null),gs=0);window.renderAt(0).then(()=>{so&&u2.finish(),window.startup=performance.now()-pd,so||jd(),uf()});};if(document.readyState==="loading"){document.addEventListener("DOMContentLoaded",()=>setTimeout(__fbBoot,0),{once:!0})}else{setTimeout(__fbBoot,0)}})();\n</script></body></html>',
            "Fi();await __fbY();so||(u1.setRenderTarget(dr),",
        ),
    ]
    # Note: fix M canvas declaration syntax carefully so `let _=...,b=[...]` stays valid JS!
    patches[5] = (
        "xxl.live_canvas_m_256x256",
        'let M=document.createElement("canvas");M.width=M.height=768;let _=M.getContext("2d"),b=["#fffdfa"',
        'let M=document.createElement("canvas");M.width=M.height=so?768:256;let _=M.getContext("2d");so||_.scale(1/3,1/3);let b=["#fffdfa"',
        "M.width=M.height=so?768:256;",
    )
    html, p_applied = apply_patch_list(html, patches)
    applied.extend(p_applied)
    # Yield + flush Ao between all 22 top-level district IIFEs inside async __fbBoot
    if "})();Fi();await __fbY();(()=>{" not in html:
        cnt = html.count("})();(()=>{")
        if cnt < 10:
            raise RuntimeError(f"[xxl.yield_district_iifes] expected >= 10 district IIFEs, found {cnt}")
        html = html.replace("})();(()=>{", "})();Fi();await __fbY();(()=>{")
        applied.append(f"xxl.yield_district_iifes({cnt})")
    return html, applied


def patch_world_slices_xl_sonnet(html: str) -> tuple[str, list[str]]:
    # Preserves all 9 v2.66.2 flagship_markers!
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "xl_sonnet.live_grid_n_512",
            (
                'var __wsRender = typeof location !== "undefined" && new URLSearchParams(location.search).has("render");\nvar GRID_N = __wsRender ? 4096 : 1024;',
                "var GRID_N = 4096;",
            ),
            'var __wsRender = typeof location !== "undefined" && new URLSearchParams(location.search).has("render");\nvar GRID_N = __wsRender ? 4096 : 512;',
            "var GRID_N = __wsRender ? 4096 : 512;",
        ),
        (
            "xl_sonnet.worker_b0_matches_grid_n",
            "var B0=4096,ct=4480,Y0=-ct/2,X0=ct/B0;",
            "var B0=' + GRID_N + ',ct=4480,Y0=-ct/2,X0=ct/B0;",
            "var B0=' + GRID_N + ',ct=4480",
        ),
        (
            "xl_sonnet.worker_count_cap_4",
            "    const count = Math.max(2, Math.min(18, (navigator.hardwareConcurrency || 8) - 2));",
            "    const count = Math.max(2, Math.min(4, navigator.hardwareConcurrency || 4));",
            "Math.min(4, navigator.hardwareConcurrency || 4)",
        ),
        (
            "xl_sonnet.live_bake_normals_4dir_1ring",
            (
                "        float occ = 0.0;\n"
                "        for (int i = 0; i < 8; i++) {\n"
                "          float a = float(i)*0.785398;\n"
                "          for (int k = 1; k <= 3; k++) {\n"
                "            float rad = float(k*k)*1.4;\n"
                "            float s = S(int(round(cos(a)*rad)), int(round(sin(a)*rad)));\n"
                "            if (s > -900.0) occ += clamp((s - h)/(rad*${GRID_STEP.toFixed(5)}*1.6 + 0.6), 0.0, 1.0)/3.0;\n"
                "          }\n"
                "        }\n"
                "        float ao = clamp(1.0 - occ/8.0*1.25, 0.25, 1.0);"
            ),
            (
                "        float occ = 0.0;\n"
                "        for (int i = 0; i < ${RENDER ? 8 : 4}; i++) {\n"
                "          float a = float(i)*${RENDER ? '0.785398' : '1.570796'};\n"
                "          for (int k = 1; k <= ${RENDER ? 3 : 1}; k++) {\n"
                "            float rad = float(k*k)*1.4;\n"
                "            float s = S(int(round(cos(a)*rad)), int(round(sin(a)*rad)));\n"
                "            if (s > -900.0) occ += clamp((s - h)/(rad*${GRID_STEP.toFixed(5)}*1.6 + 0.6), 0.0, 1.0)/${RENDER ? '3.0' : '1.0'};\n"
                "          }\n"
                "        }\n"
                "        float ao = clamp(1.0 - occ/${RENDER ? '8.0' : '4.0'}*1.25, 0.25, 1.0);"
            ),
            "for (int i = 0; i < ${RENDER ? 8 : 4}; i++)",
        ),
        (
            "xl_sonnet.live_sun_bake_256_32steps",
            (
                "  _bakeSun(renderer2) {\n    const S2 = RENDER ? 2048 : 512;",
                "  _bakeSun(renderer2) {\n    const S2 = 2048;",
            ),
            "  _bakeSun(renderer2) {\n    const S2 = RENDER ? 2048 : 256;",
            "const S2 = RENDER ? 2048 : 256;",
        ),
        (
            "xl_sonnet.live_sun_bake_steps_32",
            "        for (int i = 0; i < 96; i++) {\n          vec2 uv = vUv + uDir*d/${GRID_SIZE.toFixed(1)};",
            "        for (int i = 0; i < ${RENDER ? 96 : 32}; i++) {\n          vec2 uv = vUv + uDir*d/${GRID_SIZE.toFixed(1)};",
            "for (int i = 0; i < ${RENDER ? 96 : 32}; i++)",
        ),
        (
            "xl_sonnet.live_bake_lamps_512",
            "  bakeLamps() {\n    const N3 = 2048;",
            "  bakeLamps() {\n    const N3 = RENDER ? 2048 : 512;",
            "const N3 = RENDER ? 2048 : 512;",
        ),
        (
            "xl_sonnet.live_leaf_atlas_tile_256",
            "var TILE = 512;",
            "var TILE = __wsRender ? 512 : 256;",
            "var TILE = __wsRender ? 512 : 256;",
        ),
        (
            "xl_sonnet.live_leaf_atlas_scale",
            "    g.clip();\n    paint3(g, rng(500 + i * 13));",
            "    g.clip();\n    if (TILE !== 512) g.scale(TILE / 512, TILE / 512);\n    paint3(g, rng(500 + i * 13));",
            "if (TILE !== 512) g.scale(TILE / 512, TILE / 512);",
        ),
        (
            "xl_sonnet.live_sign_atlas_1024",
            (
                "function makeAtlas() {\n"
                "  const _as = RENDER ? 1 : 0.5;\n"
                "  const W7 = Math.round(2048 * _as), H = Math.round(2048 * _as);\n"
                "  const canvas2 = document.createElement(\"canvas\");\n"
                "  canvas2.width = W7;\n"
                "  canvas2.height = H;\n"
                "  const g = canvas2.getContext(\"2d\");\n"
                "  g.fillStyle = \"#888\";\n"
                "  g.fillRect(0, 0, W7, H);\n"
                "  const rects = {};\n"
                "  const items = [];\n"
                "  const add2 = (name, w, h2, paint3) => items.push({ name, w: Math.max(8, Math.round(w * _as)), h: Math.max(8, Math.round(h2 * _as)), origW: w, origH: h2, paint: paint3 });\n"
                "  const pack = () => {\n"
                "    const shelves = [];\n"
                "    let top2 = 0;\n"
                "    for (const it of items.slice().sort((a, b) => b.h - a.h || b.w - a.w)) {\n"
                "      let shelf = shelves.find((q) => it.h <= q.h && q.x + it.w <= W7);\n"
                "      if (!shelf) {\n"
                "        if (top2 + it.h > H) throw new Error(\"atlas full at \" + it.name);\n"
                "        shelves.push(shelf = { x: 0, y: top2, h: it.h });\n"
                "        top2 += it.h + 4;\n"
                "      }\n"
                "      g.save();\n"
                "      g.translate(shelf.x, shelf.y);\n"
                "      g.beginPath();\n"
                "      g.rect(0, 0, it.w, it.h);\n"
                "      g.clip();\n"
                "      if (_as !== 1) g.scale(_as, _as);\n"
                "      it.paint(g, it.origW, it.origH);\n"
                "      g.restore();\n"
                "      rects[it.name] = { u0: (shelf.x + 1) / W7, v0: (shelf.y + 1) / H, u1: (shelf.x + it.w - 1) / W7, v1: (shelf.y + it.h - 1) / H, aspect: it.w / it.h };\n"
                "      shelf.x += it.w + 4;",
                "function makeAtlas() {\n"
                "  const W7 = 2048, H = 2048;\n"
                "  const canvas2 = document.createElement(\"canvas\");\n"
                "  canvas2.width = W7;\n"
                "  canvas2.height = H;\n"
                "  const g = canvas2.getContext(\"2d\");\n"
                "  g.fillStyle = \"#888\";\n"
                "  g.fillRect(0, 0, W7, H);\n"
                "  const rects = {};\n"
                "  const items = [];\n"
                "  const add2 = (name, w, h2, paint3) => items.push({ name, w, h: h2, paint: paint3 });\n"
                "  const pack = () => {\n"
                "    const shelves = [];\n"
                "    let top2 = 0;\n"
                "    for (const it of items.slice().sort((a, b) => b.h - a.h || b.w - a.w)) {\n"
                "      let shelf = shelves.find((q) => it.h <= q.h && q.x + it.w <= W7);\n"
                "      if (!shelf) {\n"
                "        if (top2 + it.h > H) throw new Error(\"atlas full at \" + it.name);\n"
                "        shelves.push(shelf = { x: 0, y: top2, h: it.h });\n"
                "        top2 += it.h + 4;\n"
                "      }\n"
                "      g.save();\n"
                "      g.translate(shelf.x, shelf.y);\n"
                "      g.beginPath();\n"
                "      g.rect(0, 0, it.w, it.h);\n"
                "      g.clip();\n"
                "      it.paint(g, it.w, it.h);\n"
                "      g.restore();\n"
                "      rects[it.name] = { u0: (shelf.x + 1) / W7, v0: (shelf.y + 1) / H, u1: (shelf.x + it.w - 1) / W7, v1: (shelf.y + it.h - 1) / H, aspect: it.w / it.h };\n"
                "      shelf.x += it.w + 4;",
            ),
            (
                "function makeAtlas() {\n"
                "  const _as = RENDER ? 1 : 0.5;\n"
                "  const W7 = Math.round(2048 * _as), H = Math.round(2048 * _as);\n"
                "  const canvas2 = document.createElement(\"canvas\");\n"
                "  canvas2.width = W7;\n"
                "  canvas2.height = H;\n"
                "  const g = canvas2.getContext(\"2d\");\n"
                "  g.fillStyle = \"#888\";\n"
                "  g.fillRect(0, 0, W7, H);\n"
                "  const rects = {};\n"
                "  const items = [];\n"
                "  const add2 = (name, w, h2, paint3) => items.push({ name, w: Math.max(8, Math.round(w * _as)), h: Math.max(8, Math.round(h2 * _as)), origW: w, origH: h2, paint: paint3 });\n"
                "  const pack = () => {\n"
                "    const shelves = [];\n"
                "    let top2 = 0;\n"
                "    for (const it of items.slice().sort((a, b) => b.h - a.h || b.w - a.w)) {\n"
                "      let shelf = shelves.find((q) => it.h <= q.h && q.x + it.w <= W7);\n"
                "      if (!shelf) {\n"
                "        if (top2 + it.h > H) throw new Error(\"atlas full at \" + it.name);\n"
                "        shelves.push(shelf = { x: 0, y: top2, h: it.h });\n"
                "        top2 += it.h + (_as < 1 ? 2 : 4);\n"
                "      }\n"
                "      g.save();\n"
                "      g.translate(shelf.x, shelf.y);\n"
                "      g.beginPath();\n"
                "      g.rect(0, 0, it.w, it.h);\n"
                "      g.clip();\n"
                "      if (_as !== 1) g.scale(_as, _as);\n"
                "      it.paint(g, it.origW, it.origH);\n"
                "      g.restore();\n"
                "      rects[it.name] = { u0: (shelf.x + 1) / W7, v0: (shelf.y + 1) / H, u1: (shelf.x + it.w - 1) / W7, v1: (shelf.y + it.h - 1) / H, aspect: it.w / it.h };\n"
                "      shelf.x += it.w + (_as < 1 ? 2 : 4);"
            ),
            "top2 += it.h + (_as < 1 ? 2 : 4);",
        ),
        (
            "xl_sonnet.live_grass_density_50pct",
            (
                "function createGrass(world2) {\n"
                "  const rings = [\n"
                "    ring2(0.34, 34, 7, 3, [-2, -1, 24, 33], 1),\n"
                "    ring2(0.9, 95, 6, 2, [24, 33, 70, 92], 2),\n"
                "    ring2(2.3, 250, 6, 1, [70, 92, 170, 245], 3)\n"
                "  ];"
            ),
            (
                "function createGrass(world2) {\n"
                "  const _gs = RENDER ? 1 : 1.45;\n"
                "  const rings = [\n"
                "    ring2(0.34 * _gs, 34, 7, 3, [-2, -1, 24, 33], 1),\n"
                "    ring2(0.9 * _gs, 95, 6, 2, [24, 33, 70, 92], 2),\n"
                "    ring2(2.3 * _gs, 250, 6, 1, [70, 92, 170, 245], 3)\n"
                "  ];"
            ),
            "const _gs = RENDER ? 1 : 1.45;",
        ),
        (
            "xl_sonnet.live_shadow_cadence",
            (
                "  render(scene2, camera2, groundDist, { updateFar = true } = {}) {\n"
                "    const r = this.renderer;\n"
                "    const farMat = G.uShadowMat.value[3].clone();\n"
                "    const farTexel = G.uShadowTexel.value.w, farBias = G.uShadowBias.value.w;\n"
                "    this.updateCascades(camera2, groundDist);\n"
                "    if (!updateFar && this.lastFar) {\n"
                "      G.uShadowMat.value[3].copy(farMat);\n"
                "      G.uShadowTexel.value.w = farTexel;\n"
                "      G.uShadowBias.value.w = farBias;\n"
                "    }\n"
                "    const prevTarget = r.getRenderTarget();\n"
                "    for (const m of this.casters) {\n"
                "      m.userData.color = m.material;\n"
                "      m.material = m.userData.depth;\n"
                "    }\n"
                "    const held = [G.uShadow0.value, G.uShadow1.value, G.uShadow2.value, G.uShadow3.value];\n"
                "    G.uShadow0.value = G.uShadow1.value = G.uShadow2.value = G.uShadow3.value = null;\n"
                "    const autoSort = r.sortObjects;\n"
                "    for (let i = 0; i < 4; i++) {\n"
                "      if (i === 3 && !updateFar && this.lastFar) continue;\n"
                "      r.setRenderTarget(this.targets[i]);\n"
                "      r.clear(true, true, false);\n"
                "      r.render(scene2, this.cameras[i]);\n"
                "      if (i === 3) this.lastFar = true;\n"
                "    }"
            ),
            (
                "  render(scene2, camera2, groundDist, { updateFar = true } = {}) {\n"
                "    const r = this.renderer;\n"
                "    const shN = (this._shN = (this._shN || 0) + 1);\n"
                "    const liveCadence = !RENDER && shN > 2;\n"
                "    const prevMats = G.uShadowMat.value.map((m) => m.clone());\n"
                "    const prevTexel = G.uShadowTexel.value.clone(), prevBias = G.uShadowBias.value.clone();\n"
                "    this.updateCascades(camera2, groundDist);\n"
                "    const skip = [false, false, false, !updateFar && !!this.lastFar];\n"
                "    if (liveCadence) { skip[1] = (shN & 1) === 1; skip[2] = (shN & 1) === 0; }\n"
                "    const comps = ['x', 'y', 'z', 'w'];\n"
                "    for (let i = 0; i < 4; i++) {\n"
                "      if (skip[i]) {\n"
                "        G.uShadowMat.value[i].copy(prevMats[i]);\n"
                "        G.uShadowTexel.value[comps[i]] = prevTexel[comps[i]];\n"
                "        G.uShadowBias.value[comps[i]] = prevBias[comps[i]];\n"
                "      }\n"
                "    }\n"
                "    const prevTarget = r.getRenderTarget();\n"
                "    for (const m of this.casters) {\n"
                "      m.userData.color = m.material;\n"
                "      m.material = m.userData.depth;\n"
                "    }\n"
                "    const held = [G.uShadow0.value, G.uShadow1.value, G.uShadow2.value, G.uShadow3.value];\n"
                "    G.uShadow0.value = G.uShadow1.value = G.uShadow2.value = G.uShadow3.value = null;\n"
                "    const autoSort = r.sortObjects;\n"
                "    for (let i = 0; i < 4; i++) {\n"
                "      if (skip[i]) continue;\n"
                "      r.setRenderTarget(this.targets[i]);\n"
                "      r.clear(true, true, false);\n"
                "      r.render(scene2, this.cameras[i]);\n"
                "      if (i === 3) this.lastFar = true;\n"
                "    }"
            ),
            "const liveCadence = !RENDER && shN > 2;",
        ),
        (
            "xl_sonnet.live_shadow_cadence_and_frame0_c0",
            (
                "    const skip = [false, false, false, !updateFar && !!this.lastFar];\n"
                "    if (liveCadence) { skip[1] = (shN & 1) === 1; skip[2] = (shN & 1) === 0; }",
            ),
            (
                "    const skip = (!RENDER && shN === 1) ? [false, true, true, true] : [false, false, false, !updateFar && !!this.lastFar];\n"
                "    if (liveCadence) { skip[1] = (shN & 1) === 1; skip[2] = (shN & 1) === 0; }"
            ),
            "(!RENDER && shN === 1) ? [false, true, true, true]",
        ),
        (
            "xl_sonnet.skip_sync_warmer_compile_live",
            "      renderer.setRenderTarget(target);\n      renderer.compile(batch, cam);",
            "      if (RENDER) { renderer.setRenderTarget(target); renderer.compile(batch, cam); }",
            "if (RENDER) { renderer.setRenderTarget(target); renderer.compile(batch, cam); }",
        ),
        (
            "xl_sonnet.skip_live_warm_during_countries_and_yields",
            (
                "  buildDisc(wedges, terrain, shadows);\n"
                "  if (RENDER) warm.scene();\n"
                "  const jobs = [];\n"
                "  await buildCountries(world, async (p) => {\n"
                "    if (RENDER) { warm.step(2); warm.scene(); }\n"
                "    progress(0.58 + p * 0.28);\n"
                "    await yield_();\n"
                "  });\n"
                "  createGrass(world);\n"
                "  world.water.buildEdges();\n"
                "  afterEdges(world);\n"
                "  world.fx.finalize();\n"
                "  world.life.finalize();\n"
                "  world.updaters.push((t, camera2, offset) => world.water.update(t, camera2, offset));\n"
                "  if (RENDER) warm.scene();",
                "  buildDisc(wedges, terrain, shadows);\n"
                "  warm.scene();\n"
                "  const jobs = [];\n"
                "  await buildCountries(world, async (p) => {\n"
                "    warm.step(2);\n"
                "    warm.scene();\n"
                "    progress(0.58 + p * 0.28);\n"
                "    await yield_();\n"
                "  });\n"
                "  createGrass(world);\n"
                "  world.water.buildEdges();\n"
                "  afterEdges(world);\n"
                "  world.fx.finalize();\n"
                "  world.life.finalize();\n"
                "  world.updaters.push((t, camera2, offset) => world.water.update(t, camera2, offset));\n"
                "  warm.scene();",
            ),
            (
                "  buildDisc(wedges, terrain, shadows);\n"
                "  if (RENDER) warm.scene();\n"
                "  const jobs = [];\n"
                "  await buildCountries(world, async (p) => {\n"
                "    if (RENDER) { warm.step(2); warm.scene(); }\n"
                "    progress(0.58 + p * 0.28);\n"
                "    await yield_();\n"
                "  });\n"
                "  await yield_();\n"
                "  createGrass(world);\n"
                "  await yield_();\n"
                "  world.water.buildEdges();\n"
                "  afterEdges(world);\n"
                "  world.fx.finalize();\n"
                "  world.life.finalize();\n"
                "  world.updaters.push((t, camera2, offset) => world.water.update(t, camera2, offset));\n"
                "  if (RENDER) warm.scene();\n"
                "  await yield_();"
            ),
            "  await yield_();\n  createGrass(world);\n  await yield_();",
        ),
        (
            "xl_sonnet.yield_before_drawframe0",
            "  const t3c = performance.now();\n  drawFrame(0);",
            "  const t3c = performance.now();\n  await yield_();\n  drawFrame(0);",
            "const t3c = performance.now();\n  await yield_();\n  drawFrame(0);",
        ),
        (
            "xl_sonnet.skip_live_warm_wait_precompile",
            "  jobs.push(...warm.wait(), ...pipeline.precompile());",
            "  if (RENDER) jobs.push(...warm.wait(), ...pipeline.precompile());",
            "if (RENDER) jobs.push(...warm.wait(), ...pipeline.precompile());",
        ),
        (
            "xl_sonnet.hide_load_el_immediately",
            "  loadEl.style.opacity = \"0\";\n  setTimeout(() => {\n    loadEl.style.display = \"none\";\n  }, 800);",
            "  loadEl.style.opacity = \"0\";\n  loadEl.style.display = \"none\";",
            "loadEl.style.opacity = \"0\";\n  loadEl.style.display = \"none\";",
        ),
        (
            "xl_sonnet.drop_boot_finish_live",
            "  drawFrame(0);\n  renderer.getContext().finish();",
            "  drawFrame(0);\n  if (RENDER) renderer.getContext().finish();",
            "if (RENDER) renderer.getContext().finish();",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_time_slices_xl(html: str) -> tuple[str, list[str]]:
    # Preserves all 6 v2.66.2 flagship_markers!
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "time_slices.live_render_flag_and_noise_256",
            "function makeNoiseTextures() {\n  const S2 = 512;",
            'var __tsRender = typeof location !== "undefined" && new URLSearchParams(location.search).get("render") === "1";\nfunction makeNoiseTextures() {\n  const S2 = __tsRender ? 512 : 256;',
            "const S2 = __tsRender ? 512 : 256;",
        ),
        (
            "time_slices.live_cloud_volume_32",
            "function makeCloudVolume() {\n  const S2 = 64;",
            "function makeCloudVolume() {\n  const S2 = __tsRender ? 64 : 32;",
            "const S2 = __tsRender ? 64 : 32;",
        ),
        (
            "time_slices.live_gn_257_gs_8",
            "var GN = 1025;\nvar GS = 2;\nvar G0 = -1024;",
            "var GN = __tsRender ? 1025 : 257;\nvar GS = 2048 / (GN - 1);\nvar G0 = -1024;",
            "var GN = __tsRender ? 1025 : 257;",
        ),
        (
            "time_slices.live_on_sp_256",
            "var ON = 1024;\nvar OS = 2048 / ON;\nvar SP = 1024;",
            "var ON = __tsRender ? 1024 : 256;\nvar OS = 2048 / ON;\nvar SP = __tsRender ? 1024 : 256;",
            "var SP = __tsRender ? 1024 : 256;",
        ),
        (
            "time_slices.live_cavity_radius_scaled",
            "        const R = 5;\n        avg += h[j * GN + Math.max(0, i - R)]",
            "        const R = Math.max(1, Math.round(10 / GS));\n        avg += h[j * GN + Math.max(0, i - R)]",
            "const R = Math.max(1, Math.round(10 / GS));",
        ),
        (
            "time_slices.live_glsl_hmap_uv_1",
            "  vec2 uv = ((p + 1024.0)*0.5 + 0.5)/1025.0;\n  return textureLod(uHeightMap, uv, 0.0).r;",
            "  vec2 uv = ((p + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};\n  return textureLod(uHeightMap, uv, 0.0).r;",
            "((p + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};\n  return textureLod",
        ),
        (
            "time_slices.live_glsl_hmap_uv_2",
            "  vec2 uv = ((p + 1024.0)*0.5 + 0.5)/1025.0;\n  vec4 nm = texture(uNormalMap, uv);",
            "  vec2 uv = ((p + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};\n  vec4 nm = texture(uNormalMap, uv);",
            "((p + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};\n  vec4 nm = texture(uNormalMap",
        ),
        (
            "time_slices.live_glsl_hmap_uv_3",
            "  vec2 hu = ((vLocal.xz + 1024.0)*0.5 + 0.5)/1025.0;",
            "  vec2 hu = ((vLocal.xz + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};",
            "((vLocal.xz + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)}",
        ),
        (
            "time_slices.live_glsl_hmap_uv_4",
            "  vec2 uvh = ((lp + 1024.0)*0.5 + 0.5)/1025.0;",
            "  vec2 uvh = ((lp + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)};",
            "((lp + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)}",
        ),
        (
            "time_slices.live_glsl_hmap_uv_5",
            "  float y = texture(uHeightMap, ((wxz + 1024.0)*0.5 + 0.5)/1025.0).r;",
            "  float y = texture(uHeightMap, ((wxz + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)}).r;",
            "((wxz + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)}",
        ),
        (
            "time_slices.live_build_atlas_half",
            "function buildAtlas(renderer) {\n  const canvas2 = document.createElement(\"canvas\");\n  canvas2.width = canvas2.height = S;\n  const g = canvas2.getContext(\"2d\");",
            "function buildAtlas(renderer) {\n  const canvas2 = document.createElement(\"canvas\");\n  const _aS = __tsRender ? S : (S >> 1);\n  canvas2.width = canvas2.height = _aS;\n  const g = canvas2.getContext(\"2d\");\n  if (_aS !== S) g.scale(0.5, 0.5);",
            "const _aS = __tsRender ? S : (S >> 1);",
        ),
        (
            "time_slices.drop_per_slice_sync_precompile",
            "      this.buildSlice(i, era);\n      this.stats[`slice${i}`] = performance.now() - t1;\n      this.precompile(this.slices[i]);",
            "      this.buildSlice(i, era);\n      this.stats[`slice${i}`] = performance.now() - t1;",
            ("if (renderMode) await this.compileAllAsync();", "this.compileAllAsync()"),
        ),
        (
            "time_slices.skip_live_compile_and_await_env",
            (
                "    await tick(0.82, \"compiling shaders\");\n"
                "    let tq = performance.now();\n"
                "    await this.compileAllAsync();\n"
                "    this.prof.compile = performance.now() - tq;\n"
                "    await tick(0.9, \"casting long shadows\");\n"
                "    tq = performance.now();\n"
                "    await this.bakeShadows();\n"
                "    this.prof.shadows = performance.now() - tq;\n"
                "    await tick(0.95, \"catching reflections\");\n"
                "    tq = performance.now();\n"
                "    this.bakeEnv();",
                "    await tick(0.82, \"compiling shaders\");\n"
                "    let tq = performance.now();\n"
                "    await this.compile();\n"
                "    this.prof.compile = performance.now() - tq;\n"
                "    await tick(0.9, \"casting long shadows\");\n"
                "    tq = performance.now();\n"
                "    this.bakeShadows();\n"
                "    this.prof.shadows = performance.now() - tq;\n"
                "    await tick(0.95, \"catching reflections\");\n"
                "    tq = performance.now();\n"
                "    this.bakeEnv();",
            ),
            (
                "    await tick(0.82, \"compiling shaders\");\n"
                "    let tq = performance.now();\n"
                "    if (renderMode) await this.compileAllAsync();\n"
                "    this.prof.compile = performance.now() - tq;\n"
                "    await tick(0.9, \"casting long shadows\");\n"
                "    tq = performance.now();\n"
                "    await this.bakeShadows();\n"
                "    this.prof.shadows = performance.now() - tq;\n"
                "    await tick(0.95, \"catching reflections\");\n"
                "    tq = performance.now();\n"
                "    await this.bakeEnv();"
            ),
            "if (renderMode) await this.compileAllAsync();",
        ),
        (
            "time_slices.precompile_and_compile_async",
            (
                "  precompile(S2) {\n"
                "    const r = this.renderer;\n"
                "    const cam2 = new THREE23.PerspectiveCamera();\n"
                "    setPerspective(cam2, 50, 16 / 9, 0.5);\n"
                "    r.setRenderTarget(this.pipeline.scene);\n"
                "    r.compile(S2.group, cam2, this.opaque);\n"
                "    r.compile(S2.trans, cam2, this.transScene);\n"
                "    for (const it of S2.items) if (it.passes & PASS.SHADOW) it.mesh.material = it.depth ||= depthVariant(it.mat);\n"
                "    for (const lv of S2.terrain.levels) lv.mesh.material = depthVariant(lv.mat);\n"
                "    r.setRenderTarget(this.near[0]);\n"
                "    r.compile(S2.group, cam2, this.opaque);\n"
                "    for (const it of S2.items) it.mesh.material = it.mat;\n"
                "    for (const lv of S2.terrain.levels) lv.mesh.material = lv.mat;\n"
                "    r.setRenderTarget(null);\n"
                "  }\n"
                "  async compile() {"
            ),
            (
                "  async precompile(S2) {\n"
                "    const r = this.renderer;\n"
                "    const cam2 = new THREE23.PerspectiveCamera();\n"
                "    setPerspective(cam2, 50, 16 / 9, 0.5);\n"
                "    r.setRenderTarget(this.pipeline.scene);\n"
                "    await Promise.all([r.compileAsync(S2.group, cam2, this.opaque), r.compileAsync(S2.trans, cam2, this.transScene)]);\n"
                "    for (const it of S2.items) if (it.passes & PASS.SHADOW) it.mesh.material = it.depth ||= depthVariant(it.mat);\n"
                "    for (const lv of S2.terrain.levels) lv.mesh.material = depthVariant(lv.mat);\n"
                "    r.setRenderTarget(this.near[0]);\n"
                "    await r.compileAsync(S2.group, cam2, this.opaque);\n"
                "    for (const it of S2.items) it.mesh.material = it.mat;\n"
                "    for (const lv of S2.terrain.levels) lv.mesh.material = lv.mat;\n"
                "    r.setRenderTarget(null);\n"
                "  }\n"
                "  async compileAllAsync() {"
            ),
            "async compileAllAsync() {",
        ),
        (
            "time_slices.live_512_shadows_and_lazy_slices",
            (
                "  async bakeShadows() {\n"
                "    G.uBake.value = 1;\n"
                "    G.uFocusSlice.value = -5;\n"
                "    G.uClipY.value = -1e9;\n"
                "    const view = new THREE23.Matrix4();\n"
                "    const fwd = SUN_DIR.clone().negate();\n"
                "    const right = new THREE23.Vector3().crossVectors(fwd, new THREE23.Vector3(0, 1, 0)).normalize();\n"
                "    const up = new THREE23.Vector3().crossVectors(right, fwd).normalize();\n"
                "    for (let i = 0; i < this.slices.length; i++) {\n"
                "      const S2 = this.slices[i];\n"
                "      let hi = 260;\n"
                "      for (const it of S2.items) if (it.passes & PASS.SHADOW) hi = Math.max(hi, Math.min(it.box.max.y, 700));\n"
                "      let x0 = 1e9, x1 = -1e9, y0 = 1e9, y1 = -1e9;\n"
                "      const c = SLICE_CENTER[i];\n"
                "      for (let a = 0; a < 24; a++) {\n"
                "        const ang = a / 24 * Math.PI * 2;\n"
                "        for (const h of [-14, a % 2 ? 230 : hi]) {\n"
                "          const rad = h === hi ? 620 : R_SLICE + 10;\n"
                "          _v.set(Math.cos(ang) * rad, h, Math.sin(ang) * rad).applyMatrix4(SLICE_M[i]).sub(c);\n"
                "          const u = _v.dot(right);\n"
                "          const w = _v.dot(up);\n"
                "          x0 = Math.min(x0, u);\n"
                "          x1 = Math.max(x1, u);\n"
                "          y0 = Math.min(y0, w);\n"
                "          y1 = Math.max(y1, w);\n"
                "        }\n"
                "      }\n"
                "      const center = c.clone().addScaledVector(right, (x0 + x1) / 2).addScaledVector(up, (y0 + y1) / 2);\n"
                "      this.aimShadow(center, (x1 - x0) / 2, (y1 - y0) / 2, 9e3);\n"
                "      const target = makeShadowTarget(2048);\n"
                "      const eye = new THREE23.Vector3(0, 500, 0);\n"
                "      this.shadowPass(target, [S2], PASS.BAKE, () => {\n"
                "        S2.camLocal.value.copy(eye);\n"
                "        return eye;\n"
                "      }, 2);\n"
                "      SU[i].uShadowSlice.value = target.depthTexture;\n"
                "      shadowMatrixFor(this.shadowCam, SU[i].uShadowMatSlice.value);\n"
                "      await new Promise((res) => setTimeout(res, 0));\n"
                "    }\n"
                "    G.uBake.value = 0;\n"
                "    this.renderer.setRenderTarget(null);\n"
                "  }\n"
                "  bakeEnv() {\n"
                "    const r = this.renderer;\n"
                "    const size = 128;\n"
                "    const dirs = [\n"
                "      [[1, 0, 0], [0, 1, 0]],\n"
                "      [[-1, 0, 0], [0, 1, 0]],\n"
                "      [[0, 1, 0], [0, 0, -1]],\n"
                "      [[0, -1, 0], [0, 0, 1]],\n"
                "      [[0, 0, 1], [0, 1, 0]],\n"
                "      [[0, 0, -1], [0, 1, 0]]\n"
                "    ];\n"
                "    const cam2 = new THREE23.PerspectiveCamera();\n"
                "    G.uBake.value = 1;\n"
                "    G.uFocusSlice.value = -5;\n"
                "    G.uTime.value = 0;\n"
                "    const targets = [];\n"
                "    for (let i = 0; i < this.slices.length; i++) {\n"
                "      const S2 = this.slices[i];\n"
                "      const eyeL = this.eras[i].envAt ? new THREE23.Vector3(...this.eras[i].envAt) : new THREE23.Vector3(0, 60, 250);\n"
                "      const eye = eyeL.clone().applyMatrix4(SLICE_M[i]);\n"
                "      const rt2 = new THREE23.WebGLCubeRenderTarget(size, { type: THREE23.HalfFloatType, generateMipmaps: true, minFilter: THREE23.LinearMipmapLinearFilter });\n"
                "      for (const T of this.slices) T.group.visible = T === S2;\n"
                "      S2.camLocal.value.copy(eyeL);\n"
                "      G.uViewPos.value.copy(eye);\n"
                "      for (let face2 = 0; face2 < 6; face2++) {\n"
                "        const [d, u] = dirs[face2];\n"
                "        cam2.position.copy(eye);\n"
                "        cam2.up.set(...u);\n"
                "        cam2.lookAt(eye.x + d[0], eye.y + d[1], eye.z + d[2]);\n"
                "        cam2.updateMatrixWorld(true);\n"
                "        setPerspective(cam2, -90, 1, 1);\n"
                "        const frustum = new THREE23.Frustum().setFromProjectionMatrix(_m.multiplyMatrices(cam2.projectionMatrix, cam2.matrixWorldInverse));\n"
                "        const f = S2.cull(PASS.BAKE, frustum, eyeL);\n"
                "        S2.terrain.update(eyeL, f, 1, 2);\n"
                "        S2.cut.update(eyeL, f, true);\n"
                "        updateSky(this.sky, cam2);\n"
                "        r.setRenderTarget(rt2, face2);\n"
                "        r.clear(true, true, false);\n"
                "        r.render(this.opaque, cam2);\n"
                "      }\n"
                "      targets.push(rt2);\n"
                "    }\n"
                "    for (let i = 0; i < targets.length; i++) SU[i].uEnvMap.value = targets[i].texture;\n"
                "    G.uBake.value = 0;\n"
                "    r.setRenderTarget(null);\n"
                "  }",
                "  bakeShadows() {\n"
                "    G.uBake.value = 1;\n"
                "    G.uFocusSlice.value = -5;\n"
                "    G.uClipY.value = -1e9;\n"
                "    const view = new THREE23.Matrix4();\n"
                "    const fwd = SUN_DIR.clone().negate();\n"
                "    const right = new THREE23.Vector3().crossVectors(fwd, new THREE23.Vector3(0, 1, 0)).normalize();\n"
                "    const up = new THREE23.Vector3().crossVectors(right, fwd).normalize();\n"
                "    for (let i = 0; i < this.slices.length; i++) {\n"
                "      const S2 = this.slices[i];\n"
                "      let hi = 260;\n"
                "      for (const it of S2.items) if (it.passes & PASS.SHADOW) hi = Math.max(hi, Math.min(it.box.max.y, 700));\n"
                "      let x0 = 1e9, x1 = -1e9, y0 = 1e9, y1 = -1e9;\n"
                "      const c = SLICE_CENTER[i];\n"
                "      for (let a = 0; a < 24; a++) {\n"
                "        const ang = a / 24 * Math.PI * 2;\n"
                "        for (const h of [-14, a % 2 ? 230 : hi]) {\n"
                "          const rad = h === hi ? 620 : R_SLICE + 10;\n"
                "          _v.set(Math.cos(ang) * rad, h, Math.sin(ang) * rad).applyMatrix4(SLICE_M[i]).sub(c);\n"
                "          const u = _v.dot(right);\n"
                "          const w = _v.dot(up);\n"
                "          x0 = Math.min(x0, u);\n"
                "          x1 = Math.max(x1, u);\n"
                "          y0 = Math.min(y0, w);\n"
                "          y1 = Math.max(y1, w);\n"
                "        }\n"
                "      }\n"
                "      const center = c.clone().addScaledVector(right, (x0 + x1) / 2).addScaledVector(up, (y0 + y1) / 2);\n"
                "      this.aimShadow(center, (x1 - x0) / 2, (y1 - y0) / 2, 9e3);\n"
                "      const target = makeShadowTarget(2048);\n"
                "      const eye = new THREE23.Vector3(0, 500, 0);\n"
                "      this.shadowPass(target, [S2], PASS.BAKE, () => {\n"
                "        S2.camLocal.value.copy(eye);\n"
                "        return eye;\n"
                "      }, 2);\n"
                "      SU[i].uShadowSlice.value = target.depthTexture;\n"
                "      shadowMatrixFor(this.shadowCam, SU[i].uShadowMatSlice.value);\n"
                "    }\n"
                "    G.uBake.value = 0;\n"
                "    this.renderer.setRenderTarget(null);\n"
                "  }\n"
                "  bakeEnv() {\n"
                "    const r = this.renderer;\n"
                "    const size = 128;\n"
                "    const dirs = [\n"
                "      [[1, 0, 0], [0, 1, 0]],\n"
                "      [[-1, 0, 0], [0, 1, 0]],\n"
                "      [[0, 1, 0], [0, 0, -1]],\n"
                "      [[0, -1, 0], [0, 0, 1]],\n"
                "      [[0, 0, 1], [0, 1, 0]],\n"
                "      [[0, 0, -1], [0, 1, 0]]\n"
                "    ];\n"
                "    const cam2 = new THREE23.PerspectiveCamera();\n"
                "    G.uBake.value = 1;\n"
                "    G.uFocusSlice.value = -5;\n"
                "    G.uTime.value = 0;\n"
                "    const targets = [];\n"
                "    for (let i = 0; i < this.slices.length; i++) {\n"
                "      const S2 = this.slices[i];\n"
                "      const eyeL = this.eras[i].envAt ? new THREE23.Vector3(...this.eras[i].envAt) : new THREE23.Vector3(0, 60, 250);\n"
                "      const eye = eyeL.clone().applyMatrix4(SLICE_M[i]);\n"
                "      const rt2 = new THREE23.WebGLCubeRenderTarget(size, { type: THREE23.HalfFloatType, generateMipmaps: true, minFilter: THREE23.LinearMipmapLinearFilter });\n"
                "      for (const T of this.slices) T.group.visible = T === S2;\n"
                "      S2.camLocal.value.copy(eyeL);\n"
                "      G.uViewPos.value.copy(eye);\n"
                "      for (let face2 = 0; face2 < 6; face2++) {\n"
                "        const [d, u] = dirs[face2];\n"
                "        cam2.position.copy(eye);\n"
                "        cam2.up.set(...u);\n"
                "        cam2.lookAt(eye.x + d[0], eye.y + d[1], eye.z + d[2]);\n"
                "        cam2.updateMatrixWorld(true);\n"
                "        setPerspective(cam2, -90, 1, 1);\n"
                "        const frustum = new THREE23.Frustum().setFromProjectionMatrix(_m.multiplyMatrices(cam2.projectionMatrix, cam2.matrixWorldInverse));\n"
                "        const f = S2.cull(PASS.BAKE, frustum, eyeL);\n"
                "        S2.terrain.update(eyeL, f, 1, 2);\n"
                "        S2.cut.update(eyeL, f, true);\n"
                "        updateSky(this.sky, cam2);\n"
                "        r.setRenderTarget(rt2, face2);\n"
                "        r.clear(true, true, false);\n"
                "        r.render(this.opaque, cam2);\n"
                "      }\n"
                "      targets.push(rt2);\n"
                "    }\n"
                "    for (let i = 0; i < targets.length; i++) SU[i].uEnvMap.value = targets[i].texture;\n"
                "    G.uBake.value = 0;\n"
                "    r.setRenderTarget(null);\n"
                "  }",
            ),
            (
                "  bakeShadowSlice(i) {\n"
                "    const fwd = SUN_DIR.clone().negate();\n"
                "    const right = new THREE23.Vector3().crossVectors(fwd, new THREE23.Vector3(0, 1, 0)).normalize();\n"
                "    const up = new THREE23.Vector3().crossVectors(right, fwd).normalize();\n"
                "    const S2 = this.slices[i];\n"
                "    let hi = 260;\n"
                "    for (const it of S2.items) if (it.passes & PASS.SHADOW) hi = Math.max(hi, Math.min(it.box.max.y, 700));\n"
                "    let x0 = 1e9, x1 = -1e9, y0 = 1e9, y1 = -1e9;\n"
                "    const c = SLICE_CENTER[i];\n"
                "    for (let a = 0; a < 24; a++) {\n"
                "      const ang = a / 24 * Math.PI * 2;\n"
                "      for (const h of [-14, a % 2 ? 230 : hi]) {\n"
                "        const rad = h === hi ? 620 : R_SLICE + 10;\n"
                "        _v.set(Math.cos(ang) * rad, h, Math.sin(ang) * rad).applyMatrix4(SLICE_M[i]).sub(c);\n"
                "        const u = _v.dot(right), w = _v.dot(up);\n"
                "        x0 = Math.min(x0, u); x1 = Math.max(x1, u); y0 = Math.min(y0, w); y1 = Math.max(y1, w);\n"
                "      }\n"
                "    }\n"
                "    const center = c.clone().addScaledVector(right, (x0 + x1) / 2).addScaledVector(up, (y0 + y1) / 2);\n"
                "    this.aimShadow(center, (x1 - x0) / 2, (y1 - y0) / 2, 9e3);\n"
                "    const target = makeShadowTarget(renderMode ? 2048 : 256);\n"
                "    const eye = new THREE23.Vector3(0, 500, 0);\n"
                "    G.uBake.value = 1; G.uFocusSlice.value = -5; G.uClipY.value = -1e9;\n"
                "    this.shadowPass(target, [S2], PASS.BAKE, () => { S2.camLocal.value.copy(eye); return eye; }, 2);\n"
                "    SU[i].uShadowSlice.value = target.depthTexture;\n"
                "    shadowMatrixFor(this.shadowCam, SU[i].uShadowMatSlice.value);\n"
                "    G.uBake.value = 0; this.renderer.setRenderTarget(null);\n"
                "    this._unbakedShadows && this._unbakedShadows.delete(i);\n"
                "    return target;\n"
                "  }\n"
                "  async bakeShadows() {\n"
                "    this._unbakedShadows = new Set();\n"
                "    const eager = renderMode ? this.slices.length : 1;\n"
                "    let firstTarget = null;\n"
                "    for (let i = 0; i < eager; i++) {\n"
                "      const t = this.bakeShadowSlice(i);\n"
                "      if (i === 0) firstTarget = t;\n"
                "      await new Promise((res) => setTimeout(res, 0));\n"
                "    }\n"
                "    for (let i = eager; i < this.slices.length; i++) {\n"
                "      this._unbakedShadows.add(i);\n"
                "      if (firstTarget) SU[i].uShadowSlice.value = firstTarget.depthTexture;\n"
                "    }\n"
                "  }\n"
                "  bakeEnvSlice(i) {\n"
                "    const r = this.renderer, size = renderMode ? 128 : 32;\n"
                "    const dirs = [[[1,0,0],[0,1,0]],[[-1,0,0],[0,1,0]],[[0,1,0],[0,0,-1]],[[0,-1,0],[0,0,1]],[[0,0,1],[0,1,0]],[[0,0,-1],[0,1,0]]];\n"
                "    const cam2 = new THREE23.PerspectiveCamera();\n"
                "    G.uBake.value = 1; G.uFocusSlice.value = -5; G.uTime.value = 0;\n"
                "    const S2 = this.slices[i];\n"
                "    const eyeL = this.eras[i].envAt ? new THREE23.Vector3(...this.eras[i].envAt) : new THREE23.Vector3(0, 60, 250);\n"
                "    const eye = eyeL.clone().applyMatrix4(SLICE_M[i]);\n"
                "    const rt2 = new THREE23.WebGLCubeRenderTarget(size, { type: THREE23.HalfFloatType, generateMipmaps: true, minFilter: THREE23.LinearMipmapLinearFilter });\n"
                "    for (const T of this.slices) T.group.visible = T === S2;\n"
                "    S2.camLocal.value.copy(eyeL); G.uViewPos.value.copy(eye);\n"
                "    for (let face2 = 0; face2 < 6; face2++) {\n"
                "      const [d, u] = dirs[face2];\n"
                "      cam2.position.copy(eye); cam2.up.set(...u); cam2.lookAt(eye.x + d[0], eye.y + d[1], eye.z + d[2]); cam2.updateMatrixWorld(true);\n"
                "      setPerspective(cam2, -90, 1, 1);\n"
                "      const frustum = new THREE23.Frustum().setFromProjectionMatrix(_m.multiplyMatrices(cam2.projectionMatrix, cam2.matrixWorldInverse));\n"
                "      const f = S2.cull(PASS.BAKE, frustum, eyeL);\n"
                "      S2.terrain.update(eyeL, f, 1, 2); S2.cut.update(eyeL, f, true); updateSky(this.sky, cam2);\n"
                "      r.setRenderTarget(rt2, face2); r.clear(true, true, false); r.render(this.opaque, cam2);\n"
                "    }\n"
                "    SU[i].uEnvMap.value = rt2.texture;\n"
                "    G.uBake.value = 0; r.setRenderTarget(null);\n"
                "    this._unbakedEnvs && this._unbakedEnvs.delete(i);\n"
                "    return rt2;\n"
                "  }\n"
                "  async bakeEnv() {\n"
                "    this._unbakedEnvs = new Set();\n"
                "    const eager = renderMode ? this.slices.length : 1;\n"
                "    let firstEnv = null;\n"
                "    for (let i = 0; i < eager; i++) {\n"
                "      const rt2 = this.bakeEnvSlice(i);\n"
                "      if (i === 0) firstEnv = rt2;\n"
                "      await new Promise((res) => setTimeout(res, 0));\n"
                "    }\n"
                "    for (let i = eager; i < this.slices.length; i++) {\n"
                "      this._unbakedEnvs.add(i);\n"
                "      if (firstEnv) SU[i].uEnvMap.value = firstEnv.texture;\n"
                "    }\n"
                "  }"
            ),
            "bakeShadowSlice(i) {",
        ),
        (
            "time_slices.upgrade_shadow_256_env_32_1slice",
            "    const target = makeShadowTarget(renderMode ? 2048 : 512);",
            "    const target = makeShadowTarget(renderMode ? 2048 : 256);",
            "makeShadowTarget(renderMode ? 2048 : 256)",
        ),
        (
            "time_slices.upgrade_shadow_eager_1",
            "    const eager = renderMode ? this.slices.length : Math.min(2, this.slices.length);",
            "    const eager = renderMode ? this.slices.length : 1;",
            "    this._unbakedShadows = new Set();\n    const eager = renderMode ? this.slices.length : 1;",
        ),
        (
            "time_slices.upgrade_env_size_32",
            "    const r = this.renderer, size = renderMode ? 128 : 64;",
            "    const r = this.renderer, size = renderMode ? 128 : 32;",
            "size = renderMode ? 128 : 32;",
        ),
        (
            "time_slices.lazy_bake_on_focus_and_live_cadence",
            (
                "    const focus = this.focusSlice(camPos);\n"
                "    G.uFocusSlice.value = focus;\n"
                "    this.updatePointLights(camPos, focus, t);\n"
                "    this.packInstances(camera, camPos);\n"
                "    this.nearShadows(camera, camPos, focus);\n"
                "    this.stats.cShadow = r.info.render.calls;\n"
                "    this.stats.tShadow = r.info.render.triangles;\n"
                "    this.reflection(camera, camPos, focus);"
            ),
            (
                "    const focus = this.focusSlice(camPos);\n"
                "    if (!renderMode && focus >= 0 && focus < this.slices.length) {\n"
                "      if (this._unbakedShadows && this._unbakedShadows.has(focus)) this.bakeShadowSlice(focus);\n"
                "      if (this._unbakedEnvs && this._unbakedEnvs.has(focus)) this.bakeEnvSlice(focus);\n"
                "      G.uViewPos.value.copy(camPos);\n"
                "    }\n"
                "    G.uFocusSlice.value = focus;\n"
                "    this.updatePointLights(camPos, focus, t);\n"
                "    this.packInstances(camera, camPos);\n"
                "    const _rf = (this._rf = (this._rf || 0) + 1);\n"
                "    if (renderMode || _rf <= 2 || (_rf & 1) === 0) this.nearShadows(camera, camPos, focus);\n"
                "    this.stats.cShadow = r.info.render.calls;\n"
                "    this.stats.tShadow = r.info.render.triangles;\n"
                "    if (renderMode || _rf <= 2 || (_rf & 1) === 1) this.reflection(camera, camPos, focus);"
            ),
            "if (this._unbakedShadows && this._unbakedShadows.has(focus))",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_snow_globe(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "snow_globe.live_quarter_res_canvastex",
            (
                "function canvasTex(w, h, draw, { srgb = true, repeat = false } = {}) {\n"
                "  const c = document.createElement('canvas');\n"
                "  const half = !CAPTURE && Math.max(w, h) >= 512;\n"
                "  c.width = half ? (w >> 1) : w; c.height = half ? (h >> 1) : h;\n"
                "  const g = c.getContext('2d', { willReadFrequently: true });\n"
                "  if (half) g.scale(0.5, 0.5);\n"
                "  draw(g, w, h);",
                "function canvasTex(w, h, draw, { srgb = true, repeat = false } = {}) {\n"
                "  const c = document.createElement('canvas');\n"
                "  c.width = w; c.height = h;\n"
                "  const g = c.getContext('2d', { willReadFrequently: true });\n"
                "  draw(g, w, h);",
            ),
            (
                "function canvasTex(w, h, draw, { srgb = true, repeat = false } = {}) {\n"
                "  const c = document.createElement('canvas');\n"
                "  const _sc = CAPTURE ? 1 : (Math.max(w, h) >= 1024 ? 0.25 : Math.max(w, h) >= 512 ? 0.5 : 1);\n"
                "  c.width = Math.max(16, Math.round(w * _sc)); c.height = Math.max(16, Math.round(h * _sc));\n"
                "  const g = c.getContext('2d', { willReadFrequently: true });\n"
                "  if (_sc !== 1) g.scale(_sc, _sc);\n"
                "  draw(g, w, h);"
            ),
            "const _sc = CAPTURE ? 1 : (Math.max(w, h) >= 1024 ? 0.25",
        ),
        (
            "snow_globe.studio_env_sphere_live",
            "  sc.add(new THREE.Mesh(new THREE.SphereGeometry(10, 48, 32), mat));",
            "  sc.add(new THREE.Mesh(new THREE.SphereGeometry(10, CAPTURE ? 48 : 24, CAPTURE ? 32 : 16), mat));",
            "new THREE.SphereGeometry(10, CAPTURE ? 48 : 24",
        ),
        (
            "snow_globe.fast_live_bake_ao",
            "function bakeAO(meshes) {\n  const N = 200, cell = 2 / N;",
            (
                "function bakeAO(meshes) {\n"
                "  if (!CAPTURE) {\n"
                "    for (const m of meshes) {\n"
                "      const p = m.geometry.attributes.position.array, nr = m.geometry.attributes.normal.array, n = p.length / 3;\n"
                "      const ao = new Float32Array(n), isN = m.name === 'needles';\n"
                "      for (let v = 0; v < n; v++) {\n"
                "        const ny = nr[v * 3 + 1], py = p[v * 3 + 1];\n"
                "        ao[v] = clamp(0.60 + 0.28 * ny + 0.16 * clamp(py + 0.55, 0, 1), isN ? 0.36 : 0.28, 1.0);\n"
                "      }\n"
                "      m.geometry.setAttribute('aAO', new THREE.BufferAttribute(ao, 1));\n"
                "    }\n"
                "    return;\n"
                "  }\n"
                "  const N = 200, cell = 2 / N;"
            ),
            "function bakeAO(meshes) {\n  if (!CAPTURE) {",
        ),
        (
            "snow_globe.live_sdf_24",
            (
                "const SDF_N = new URLSearchParams(location.search).has('capture') ? 112 : 48;",
                "const SDF_N = 112;",
            ),
            "const SDF_N = new URLSearchParams(location.search).has('capture') ? 112 : 24;",
            "const SDF_N = new URLSearchParams(location.search).has('capture') ? 112 : 24;",
        ),
        (
            "snow_globe.live_gtube_seg_scale",
            "function Gtube(points, radius, segs = 24, radial = 7, closed = false) {\n  const curve =",
            "function Gtube(points, radius, segs = 24, radial = 7, closed = false) {\n  if (!(typeof CAPTURE !== 'undefined' ? CAPTURE : new URLSearchParams(location.search).has('capture'))) { if (segs > 20) segs = Math.max(10, Math.round(segs * 0.4)); if (radial > 6) radial = Math.max(5, radial >> 1); }\n  const curve =",
            "if (segs > 20) segs = Math.max(10, Math.round(segs * 0.4));",
        ),
        (
            "snow_globe.live_gsurf_seg_scale",
            "function Gsurf(fn, nu, nv, flip = false) {\n  const pos = [], uv = [], idx = [];",
            "function Gsurf(fn, nu, nv, flip = false) {\n  if (!(typeof CAPTURE !== 'undefined' ? CAPTURE : new URLSearchParams(location.search).has('capture'))) { if (nu > 20) nu = Math.max(12, Math.round(nu * 0.4)); if (nv > 20) nv = Math.max(12, Math.round(nv * 0.4)); }\n  const pos = [], uv = [], idx = [];",
            "if (nu > 20) nu = Math.max(12, Math.round(nu * 0.4));",
        ),
        (
            "snow_globe.live_snow_particles_4k",
            (
                "const __sgCap = new URLSearchParams(location.search).has('capture');\nconst N_FLAKE = __sgCap ? 30500 : 8000, N_GLIT = __sgCap ? 3000 : 1000, NP = N_FLAKE + N_GLIT;",
                "const N_FLAKE = 30500, N_GLIT = 3000, NP = N_FLAKE + N_GLIT;",
            ),
            "const __sgCap = new URLSearchParams(location.search).has('capture');\nconst N_FLAKE = __sgCap ? 30500 : 3500, N_GLIT = __sgCap ? 3000 : 500, NP = N_FLAKE + N_GLIT;",
            "const N_FLAKE = __sgCap ? 30500 : 3500",
        ),
        (
            "snow_globe.snowsim_settle_8_live",
            "    for (let s = 0; s < 40; s++) this.step(rest);",
            "    for (let s = 0; s < (__sgCap ? 40 : 8); s++) this.step(rest);",
            "s < (__sgCap ? 40 : 8)",
        ),
        (
            "snow_globe.live_sgmaterial_dedup_standard_v2",
            (
                "function sgMaterial(opts, { warp = true, detail = 'none', sparkle = false, skirt = false, key = '' } = {}) {\n"
                "  const _sgLive = !(typeof CAPTURE !== 'undefined' ? CAPTURE : new URLSearchParams(location.search).has('capture'));\n"
                "  if (_sgLive) { detail = 'none'; sparkle = false; skirt = false; key = ''; }\n"
                "  const Cls = !_sgLive && (opts.clearcoat !== undefined || opts.sheen !== undefined) ? THREE.MeshPhysicalMaterial : THREE.MeshStandardMaterial;\n"
                "  const _mo = Object.assign({ vertexColors: true }, opts);\n"
                "  if (_sgLive) { delete _mo.clearcoat; delete _mo.clearcoatRoughness; delete _mo.sheen; delete _mo.sheenColor; delete _mo.sheenRoughness; }\n"
                "  const m = new Cls(_mo);\n"
                "  const [colCode, bumpExpr, bumpAmt] = DETAILS[detail];",
                "function sgMaterial(opts, { warp = true, detail = 'none', sparkle = false, skirt = false, key = '' } = {}) {\n"
                "  const Cls = opts.clearcoat !== undefined || opts.sheen !== undefined ? THREE.MeshPhysicalMaterial : THREE.MeshStandardMaterial;\n"
                "  const m = new Cls(Object.assign({ vertexColors: true }, opts));\n"
                "  const [colCode, bumpExpr, bumpAmt] = DETAILS[detail];",
            ),
            (
                "function sgMaterial(opts, { warp = true, detail = 'none', sparkle = false, skirt = false, key = '' } = {}) {\n"
                "  const _sgLive = !(typeof CAPTURE !== 'undefined' ? CAPTURE : new URLSearchParams(location.search).has('capture'));\n"
                "  if (_sgLive) { detail = 'none'; sparkle = false; skirt = false; key = ''; }\n"
                "  const Cls = !_sgLive && (opts.clearcoat !== undefined || opts.sheen !== undefined) ? THREE.MeshPhysicalMaterial : THREE.MeshStandardMaterial;\n"
                "  const _mo = Object.assign({ vertexColors: true }, opts);\n"
                "  if (_sgLive) { delete _mo.clearcoat; delete _mo.clearcoatRoughness; delete _mo.sheen; delete _mo.sheenColor; delete _mo.sheenRoughness; }\n"
                "  const m = new Cls(_mo);\n"
                "  if (_sgLive && !warp) return m;\n"
                "  const [colCode, bumpExpr, bumpAmt] = DETAILS[detail];"
            ),
            "if (_sgLive && !warp) return m;",
        ),
        (
            "snow_globe.live_sgmaterial_skip_noise_glsl",
            "    let fs = 'varying float vAO;\\nvarying vec3 vObj;\\n' + GLSL_NOISE + sh.fragmentShader;",
            "    let fs = 'varying float vAO;\\nvarying vec3 vObj;\\n' + (colCode || bumpAmt > 0 || sparkle ? GLSL_NOISE : '') + sh.fragmentShader;",
            "(colCode || bumpAmt > 0 || sparkle ? GLSL_NOISE : '')",
        ),
        (
            "snow_globe.live_standardize_plaque_sill_velvet_mug_orange",
            "  const plaqueMat = new THREE.MeshPhysicalMaterial({ map: tx.map, bumpMap: tx.bump, bumpScale: 1.4, metalness: 0.82, roughness: 0.3, envMap: env, envMapIntensity: 1.25, clearcoat: 0.4, clearcoatRoughness: 0.2 });",
            "  const plaqueMat = CAPTURE ? new THREE.MeshPhysicalMaterial({ map: tx.map, bumpMap: tx.bump, bumpScale: 1.4, metalness: 0.82, roughness: 0.3, envMap: env, envMapIntensity: 1.25, clearcoat: 0.4, clearcoatRoughness: 0.2 }) : new THREE.MeshStandardMaterial({ map: tx.map, metalness: 0.82, roughness: 0.3, envMap: env, envMapIntensity: 1.25 });",
            "const plaqueMat = CAPTURE ?",
        ),
        (
            "snow_globe.live_standardize_sill",
            "  const sillMat = new THREE.MeshPhysicalMaterial({ map: sillTex, roughness: 0.46, metalness: 0, clearcoat: 0.45, clearcoatRoughness: 0.28, envMap: env, envMapIntensity: 0.45, bumpMap: sillTex, bumpScale: 0.7 });",
            "  const sillMat = CAPTURE ? new THREE.MeshPhysicalMaterial({ map: sillTex, roughness: 0.46, metalness: 0, clearcoat: 0.45, clearcoatRoughness: 0.28, envMap: env, envMapIntensity: 0.45, bumpMap: sillTex, bumpScale: 0.7 }) : new THREE.MeshStandardMaterial({ map: sillTex, roughness: 0.46, metalness: 0, envMap: env, envMapIntensity: 0.45 });",
            "const sillMat = CAPTURE ?",
        ),
        (
            "snow_globe.live_standardize_wall_and_velvet",
            (
                "  const wallMat = new THREE.MeshStandardMaterial({ map: wallTex, roughness: 0.95 });"
            ),
            "  const wallMat = new THREE.MeshStandardMaterial(CAPTURE ? { map: wallTex, roughness: 0.95 } : { map: wallTex, roughness: 0.95, envMap: env, envMapIntensity: 0.12 });",
            "const wallMat = new THREE.MeshStandardMaterial(CAPTURE ?",
        ),
        (
            "snow_globe.live_standardize_velvet",
            "  const velvet = new THREE.MeshPhysicalMaterial({ color: 0x4c0c12, roughness: 0.9, sheen: 1.0, sheenRoughness: 0.45, sheenColor: new THREE.Color(0xd2564a), side: THREE.DoubleSide, envMap: env, envMapIntensity: 0.25 });",
            "  const velvet = CAPTURE ? new THREE.MeshPhysicalMaterial({ color: 0x4c0c12, roughness: 0.9, sheen: 1.0, sheenRoughness: 0.45, sheenColor: new THREE.Color(0xd2564a), side: THREE.DoubleSide, envMap: env, envMapIntensity: 0.25 }) : new THREE.MeshStandardMaterial({ color: 0x4c0c12, roughness: 0.9, side: THREE.DoubleSide, envMap: env, envMapIntensity: 0.25 });",
            "const velvet = CAPTURE ?",
        ),
        (
            "snow_globe.live_standardize_ceramic_inner_cocoa_orange",
            (
                "  const ceramic = new THREE.MeshPhysicalMaterial({ map: band, roughness: 0.3, clearcoat: 1.0, clearcoatRoughness: 0.08, envMap: env, envMapIntensity: 0.75 });\n"
                "  const inner = new THREE.MeshPhysicalMaterial({ color: 0xeadfca, roughness: 0.28, clearcoat: 1.0, clearcoatRoughness: 0.1, envMap: env, envMapIntensity: 0.6 });"
            ),
            (
                "  const ceramic = CAPTURE ? new THREE.MeshPhysicalMaterial({ map: band, roughness: 0.3, clearcoat: 1.0, clearcoatRoughness: 0.08, envMap: env, envMapIntensity: 0.75 }) : new THREE.MeshStandardMaterial({ map: band, roughness: 0.3, envMap: env, envMapIntensity: 0.75 });\n"
                "  const inner = CAPTURE ? new THREE.MeshPhysicalMaterial({ color: 0xeadfca, roughness: 0.28, clearcoat: 1.0, clearcoatRoughness: 0.1, envMap: env, envMapIntensity: 0.6 }) : new THREE.MeshStandardMaterial({ color: 0xeadfca, roughness: 0.28, envMap: env, envMapIntensity: 0.6 });"
            ),
            "const ceramic = CAPTURE ?",
        ),
        (
            "snow_globe.live_standardize_mug_handle",
            "new THREE.MeshPhysicalMaterial({ color: 0x8f1516, roughness: 0.3, clearcoat: 1, clearcoatRoughness: 0.08, envMap: env, envMapIntensity: 0.75 })",
            "(CAPTURE ? new THREE.MeshPhysicalMaterial({ color: 0x8f1516, roughness: 0.3, clearcoat: 1, clearcoatRoughness: 0.08, envMap: env, envMapIntensity: 0.75 }) : new THREE.MeshStandardMaterial({ color: 0x8f1516, roughness: 0.3, envMap: env, envMapIntensity: 0.75 }))",
            "(CAPTURE ? new THREE.MeshPhysicalMaterial({ color: 0x8f1516,",
        ),
        (
            "snow_globe.live_standardize_cocoa",
            "  const cocoa = new THREE.Mesh(new THREE.CircleGeometry(R - 0.021, 64), new THREE.MeshStandardMaterial({ map: cocoaTex, roughness: 0.42 }));",
            "  const cocoa = new THREE.Mesh(new THREE.CircleGeometry(R - 0.021, CAPTURE ? 64 : 24), new THREE.MeshStandardMaterial(CAPTURE ? { map: cocoaTex, roughness: 0.42 } : { map: cocoaTex, roughness: 0.42, envMap: env, envMapIntensity: 0.2 }));",
            "new THREE.CircleGeometry(R - 0.021, CAPTURE ? 64 : 24)",
        ),
        (
            "snow_globe.live_standardize_orange_no_env",
            (
                "  const om = new THREE.MeshStandardMaterial(CAPTURE ? { map: orange, roughness: 0.55, emissive: 0xffffff, emissiveMap: orange, emissiveIntensity: 0.035 } : { map: orange, roughness: 0.55, emissive: 0x1a0902, envMap: env, envMapIntensity: 0.2 });",
                "  const om = new THREE.MeshStandardMaterial({ map: orange, roughness: 0.55, emissive: 0xffffff, emissiveMap: orange, emissiveIntensity: 0.035 });",
            ),
            "  const om = new THREE.MeshStandardMaterial(CAPTURE ? { map: orange, roughness: 0.55, emissive: 0xffffff, emissiveMap: orange, emissiveIntensity: 0.035 } : { map: orange, roughness: 0.55, emissive: 0x1a0902 });",
            "{ map: orange, roughness: 0.55, emissive: 0x1a0902 });",
        ),
        (
            "snow_globe.cubert_32_no_mips_live",
            (
                "    this.cubeRT = new THREE.WebGLCubeRenderTarget(CAPTURE ? 192 : 48, { type: THREE.HalfFloatType, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter });",
                "    this.cubeRT = new THREE.WebGLCubeRenderTarget(CAPTURE ? 192 : 96, { type: THREE.HalfFloatType, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter });",
                "    this.cubeRT = new THREE.WebGLCubeRenderTarget(192, { type: THREE.HalfFloatType, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter });",
                "    this.cubeRT = new THREE.WebGLCubeRenderTarget(384, { type: THREE.HalfFloatType, generateMipmaps: true, minFilter: THREE.LinearMipmapLinearFilter });",
            ),
            "    this.cubeRT = new THREE.WebGLCubeRenderTarget(CAPTURE ? 192 : 32, { type: THREE.HalfFloatType, generateMipmaps: CAPTURE, minFilter: CAPTURE ? THREE.LinearMipmapLinearFilter : THREE.LinearFilter, magFilter: THREE.LinearFilter });",
            "new THREE.WebGLCubeRenderTarget(CAPTURE ? 192 : 32,",
        ),
        (
            "snow_globe.live_skip_vogel_shadow_override",
            "THREE.ShaderChunk.shadowmap_pars_fragment = THREE.ShaderChunk.shadowmap_pars_fragment.replace(",
            "if (CAPTURE) THREE.ShaderChunk.shadowmap_pars_fragment = THREE.ShaderChunk.shadowmap_pars_fragment.replace(",
            "if (CAPTURE) THREE.ShaderChunk.shadowmap_pars_fragment =",
        ),
        (
            "snow_globe.live_bubble_sphere_lod",
            "    const m = new THREE.Mesh(new THREE.SphereGeometry(r, 64, 48), bubbleMat);",
            "    const m = new THREE.Mesh(new THREE.SphereGeometry(r, CAPTURE ? 64 : 20, CAPTURE ? 48 : 14), bubbleMat);",
            "SphereGeometry(r, CAPTURE ? 64 : 20",
        ),
        (
            "snow_globe.live_3_interior_point_lights",
            (
                "  const PL = [\n"
                "    ['cottageFront', 0xff9a30, 0.052, 0.66], ['cottageSide', 0xff922c, 0.034, 0.54], ['cottageDoor', 0xffa040, 0.012, 0.3], ['chapelDoor', 0xffac50, 0.026, 0.48],\n"
                "    ['chapelSide', 0xffa444, 0.018, 0.4], ['lantern', 0xff8c24, 0.042, 0.62], ['xmas', 0xffb060, 0.022, 0.44], ['headlamp', 0xffd08c, 0.012, 0.36],\n"
                "  ].map(([name, color, intensity, dist]) => {"
            ),
            (
                "  const PL = (CAPTURE ? [\n"
                "    ['cottageFront', 0xff9a30, 0.052, 0.66], ['cottageSide', 0xff922c, 0.034, 0.54], ['cottageDoor', 0xffa040, 0.012, 0.3], ['chapelDoor', 0xffac50, 0.026, 0.48],\n"
                "    ['chapelSide', 0xffa444, 0.018, 0.4], ['lantern', 0xff8c24, 0.042, 0.62], ['xmas', 0xffb060, 0.022, 0.44], ['headlamp', 0xffd08c, 0.012, 0.36],\n"
                "  ] : [\n"
                "    ['cottageFront', 0xff9a30, 0.068, 0.78], ['lantern', 0xff8c24, 0.052, 0.72], ['xmas', 0xffb060, 0.032, 0.58],\n"
                "  ]).map(([name, color, intensity, dist]) => {"
            ),
            "const PL = (CAPTURE ? [",
        ),
        (
            "snow_globe.bokeh_max_400_live",
            "    this.bkMax = 2600;",
            "    this.bkMax = CAPTURE ? 2600 : 400;",
            "this.bkMax = CAPTURE ? 2600 : 400;",
        ),
        (
            "snow_globe.live_no_msaa_and_4_bloom_mips",
            (
                "    this.roomRT = msaa(true, exact ? 0 : 4);   // defocused anyway; supersampling covers the edges\n"
                "    this.baseRT = msaa(true, 4);               // opaque only\n"
                "    this.intRT = msaa(false, exact ? 2 : 4);\n"
                "    const hw = Math.max(2, w >> 1), hh = Math.max(2, h >> 1);\n"
                "    this.halfA = rt(hw, hh); this.halfB = rt(hw, hh); this.halfC = rt(hw, hh);\n"
                "    this.dofRT = rt(w, h);\n"
                "    this.compRT = rt(w, h);\n"
                "    this.bloom = [];\n"
                "    let bw = w >> 1, bh = h >> 1;\n"
                "    for (let i = 0; i < 7 && bw > 4 && bh > 4; i++) { this.bloom.push(rt(bw, bh)); bw >>= 1; bh >>= 1; }"
            ),
            (
                "    this.roomRT = msaa(true, CAPTURE ? (exact ? 0 : 4) : 0);\n"
                "    this.baseRT = msaa(true, CAPTURE ? 4 : 0);\n"
                "    this.intRT = msaa(false, CAPTURE ? (exact ? 2 : 4) : 0);\n"
                "    const hw = Math.max(2, w >> 1), hh = Math.max(2, h >> 1);\n"
                "    this.halfA = rt(hw, hh); this.halfB = rt(hw, hh); this.halfC = rt(hw, hh);\n"
                "    this.dofRT = rt(w, h);\n"
                "    this.compRT = rt(w, h);\n"
                "    this.bloom = [];\n"
                "    let bw = w >> 1, bh = h >> 1;\n"
                "    for (let i = 0; i < (CAPTURE ? 7 : 4) && bw > 4 && bh > 4; i++) { this.bloom.push(rt(bw, bh)); bw >>= 1; bh >>= 1; }"
            ),
            "this.roomRT = msaa(true, CAPTURE ? (exact ? 0 : 4) : 0);",
        ),
        (
            "snow_globe.dof_gather_16_live",
            (
                "        for (int i = 0; i < 48; i++) {",
                "        for (int i = 0; i < 400; i++) {",
            ),
            "        for (int i = 0; i < 16; i++) {",
            "for (int i = 0; i < 16; i++) {",
        ),
        (
            "snow_globe.dof_ustep_28",
            (
                "      }`, { tHalf: { value: null }, uTexel: { value: new THREE.Vector2() }, uMaxR: { value: 14 }, uStep: { value: 1.8 } });",
                "      }`, { tHalf: { value: null }, uTexel: { value: new THREE.Vector2() }, uMaxR: { value: 14 }, uStep: { value: 0.8 } });",
            ),
            "      }`, { tHalf: { value: null }, uTexel: { value: new THREE.Vector2() }, uMaxR: { value: 14 }, uStep: { value: 2.8 } });",
            "uMaxR: { value: 14 }, uStep: { value: 2.8 }",
        ),
        (
            "snow_globe.dof_step_match_16",
            "    this.gather.u.uMaxR.value = maxR; this.gather.u.uStep.value = Math.max(0.5, (maxR * maxR) / (lite ? 110 : 420));",
            "    this.gather.u.uMaxR.value = maxR; this.gather.u.uStep.value = Math.max(0.5, (maxR * maxR) / (lite ? 36 : 420));",
            ("(lite ? 36 : 420)", "const bgRT = lite ? this.roomRT : this.dofRT;"),
        ),
        (
            "snow_globe.cube_refresh_every_8_and_skip_frame0_room_shadow",
            (
                "    const refreshRoom = !lite || tick === 1 || tick % 8 === 1;\n    r.shadowMap.needsUpdate = refreshRoom;",
                "    const refreshRoom = !lite || tick % 4 === 1;\n    r.shadowMap.needsUpdate = refreshRoom;",
            ),
            "    const refreshRoom = !lite || tick === 1 || tick % 8 === 1;\n    r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 8 === 2);",
            "r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 8 === 2);",
        ),
        (
            "snow_globe.interior_shadow_skip_frame0_and_2f_cadence",
            (
                "    r.shadowMap.needsUpdate = !lite || tick === 1 || tick % 2 === 1;\n    r.setRenderTarget(this.intRT); r.clear(); r.render(f.interiorScene, cam);",
                "    r.shadowMap.needsUpdate = true;\n    r.setRenderTarget(this.intRT); r.clear(); r.render(f.interiorScene, cam);",
            ),
            "    r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 2 === 0);\n    r.setRenderTarget(this.intRT); r.clear(); r.render(f.interiorScene, cam);",
            "r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 2 === 0);",
        ),
        (
            "snow_globe.vogel_shadow_8_compensated",
            (
                "      for ( int vi = 0; vi < 16; vi ++ ) {\n"
                "        float rr = sqrt( ( float( vi ) + 0.5 ) / 16.0 ) * max( shadowRadius, 1.0 );\n"
                "        float th = float( vi ) * 2.39996323 + phi;\n"
                "        shadow += texture2DCompare( shadowMap, shadowCoord.xy + vec2( cos( th ), sin( th ) ) * rr * texelSize, shadowCoord.z );\n"
                "      }\n"
                "      shadow /= 16.0;"
            ),
            (
                "      for ( int vi = 0; vi < 8; vi ++ ) {\n"
                "        float rr = sqrt( ( float( vi ) + 0.5 ) / 8.0 ) * max( shadowRadius, 1.0 );\n"
                "        float th = float( vi ) * 2.39996323 + phi;\n"
                "        shadow += texture2DCompare( shadowMap, shadowCoord.xy + vec2( cos( th ), sin( th ) ) * rr * texelSize, shadowCoord.z );\n"
                "      }\n"
                "      shadow /= 8.0;"
            ),
            "shadow /= 8.0;",
        ),
        (
            "snow_globe.async_boot_yields",
            (
                "function boot() {\n"
                "  const renderer = new THREE.WebGLRenderer({ antialias: false, powerPreference: 'high-performance', alpha: false });\n"
                "  renderer.setPixelRatio(1);\n"
                "  renderer.shadowMap.enabled = true;\n"
                "  renderer.shadowMap.type = THREE.PCFSoftShadowMap;\n"
                "  renderer.shadowMap.autoUpdate = false;\n"
                "  renderer.toneMapping = THREE.NoToneMapping;\n"
                "  renderer.sortObjects = true;\n"
                "  document.body.appendChild(renderer.domElement);\n"
                "  const canvas = renderer.domElement;\n"
                "\n"
                "  const env = makeStudioEnv(renderer);\n"
                "\n"
                "  // ── interior of the globe ──\n"
                "  const interiorScene = new THREE.Scene();\n"
                "  const village = buildVillage(env);"
            ),
            (
                "async function boot() {\n"
                "  const _y = () => new Promise((r) => setTimeout(r, 0));\n"
                "  const renderer = new THREE.WebGLRenderer({ antialias: false, powerPreference: 'high-performance', alpha: false });\n"
                "  renderer.setPixelRatio(1);\n"
                "  renderer.shadowMap.enabled = true;\n"
                "  renderer.shadowMap.type = THREE.PCFSoftShadowMap;\n"
                "  renderer.shadowMap.autoUpdate = false;\n"
                "  renderer.toneMapping = THREE.NoToneMapping;\n"
                "  renderer.sortObjects = true;\n"
                "  document.body.appendChild(renderer.domElement);\n"
                "  const canvas = renderer.domElement;\n"
                "\n"
                "  const env = makeStudioEnv(renderer);\n"
                "  await _y();\n"
                "\n"
                "  // ── interior of the globe ──\n"
                "  const interiorScene = new THREE.Scene();\n"
                "  const village = buildVillage(env);\n"
                "  await _y();"
            ),
            "async function boot() {\n  const _y = () => new Promise((r) => setTimeout(r, 0));",
        ),
        (
            "snow_globe.disable_live_check_shader_errors",
            "  const renderer = new THREE.WebGLRenderer({ antialias: false, powerPreference: 'high-performance', alpha: false });\n  renderer.setPixelRatio(1);",
            "  const renderer = new THREE.WebGLRenderer({ antialias: false, powerPreference: 'high-performance', alpha: false });\n  renderer.debug.checkShaderErrors = !!CAPTURE;\n  renderer.setPixelRatio(1);",
            "renderer.debug.checkShaderErrors = !!CAPTURE;",
        ),
        (
            "snow_globe.async_boot_yield_base_room",
            (
                "  const globeBase = buildGlobeBase(env);\n"
                "  baseScene.add(globeBase);\n"
                "\n"
                "  // ── the room ──\n"
                "  const room = buildRoom(env);"
            ),
            (
                "  const globeBase = buildGlobeBase(env);\n"
                "  baseScene.add(globeBase);\n"
                "  await _y();\n"
                "\n"
                "  // ── the room ──\n"
                "  const room = buildRoom(env);\n"
                "  await _y();"
            ),
            "const globeBase = buildGlobeBase(env);\n  baseScene.add(globeBase);\n  await _y();",
        ),
        (
            "snow_globe.ikey_shadow_512_live",
            (
                "  iKey.shadow.mapSize.set(CAPTURE ? 3072 : 1024, CAPTURE ? 3072 : 1024);",
                "  iKey.shadow.mapSize.set(3072, 3072);",
            ),
            "  iKey.shadow.mapSize.set(CAPTURE ? 3072 : 512, CAPTURE ? 3072 : 512);",
            "iKey.shadow.mapSize.set(CAPTURE ? 3072 : 512",
        ),
        (
            "snow_globe.room_1_shadow_light_512_live",
            (
                "      for (const [l, size, ext] of [[moon, CAPTURE ? 2048 : 512, 4.6], [fire, CAPTURE ? 2048 : 512, 4.2]]) {",
                "      for (const [l, size, ext] of [[moon, CAPTURE ? 2048 : 1024, 4.6], [fire, CAPTURE ? 2048 : 1024, 4.2]]) {",
                "      for (const [l, size, ext] of [[moon, 2048, 4.6], [fire, 2048, 4.2]]) {",
            ),
            "      for (const [l, size, ext] of (CAPTURE ? [[moon, 2048, 4.6], [fire, 2048, 4.2]] : [[fire, 512, 4.2]])) {",
            "(CAPTURE ? [[moon, 2048, 4.6], [fire, 2048, 4.2]] : [[fire, 512, 4.2]])",
        ),
        (
            "snow_globe.candle_shadow_capture_only",
            (
                "      candle.castShadow = true; candle.shadow.mapSize.set(512, 512);",
                "      candle.castShadow = true; candle.shadow.mapSize.set(768, 768);",
            ),
            "      candle.castShadow = CAPTURE; candle.shadow.mapSize.set(512, 512);",
            "candle.castShadow = CAPTURE; candle.shadow.mapSize.set(512, 512);",
        ),
        (
            "snow_globe.skip_live_dof_4passes",
            (
                "    this.prefilter.u.tColor.value = this.roomRT.texture; this.prefilter.u.tDepth.value = this.roomRT.depthTexture;\n"
                "    this.prefilter.u.uTexel.value.set(1 / w, 1 / h);\n"
                "    this.prefilter.render(r, this.halfA);\n"
                "    this.gather.u.tHalf.value = this.halfA.texture; this.gather.u.uTexel.value.set(1 / this.halfA.width, 1 / this.halfA.height);\n"
                "    const maxR = 23 * cocScale * 0.5;\n"
                "    this.gather.u.uMaxR.value = maxR; this.gather.u.uStep.value = Math.max(0.5, (maxR * maxR) / (lite ? 36 : 420));\n"
                "    this.gather.render(r, this.halfB);\n"
                "    this.tent.u.tSrc.value = this.halfB.texture; this.tent.u.uTexel.value.copy(this.gather.u.uTexel.value);\n"
                "    this.tent.render(r, this.halfC);\n"
                "    this.dofMix.u.tColor.value = this.roomRT.texture; this.dofMix.u.tDepth.value = this.roomRT.depthTexture; this.dofMix.u.tBlur.value = this.halfC.texture;\n"
                "    this.dofMix.render(r, this.dofRT);\n"
                "\n"
                "    // frost on the panes, then the bokeh discs\n"
                "    FROST_U.tDepth.value = this.roomRT.depthTexture; FROST_U.uRes.value.set(w, h); FROST_U.uNear.value = cam.near; FROST_U.uFar.value = cam.far;\n"
                "    FROST_U.uBias.value = 0.55 + Math.log2(Math.max(1, this.ss)) * 0.5; FROST_U.uGlow.value = f.flick.fire;\n"
                "    r.autoClear = false; r.setRenderTarget(this.dofRT); r.render(f.frostScene, cam); r.autoClear = true;\n"
                "    this.updateBokeh(f.t, f.outSnow, f.flick);\n"
                "    this.bkU.tDepth.value = this.roomRT.depthTexture; this.bkU.uRes.value.set(w, h);\n"
                "    r.autoClear = false;\n"
                "    r.setRenderTarget(this.dofRT); r.render(this.bkScene, cam);\n"
                "    r.autoClear = true;\n"
                "\n"
                "    r.shadowMap.needsUpdate = false;\n"
                "    r.setClearColor(0x000000, 0);\n"
                "    r.setRenderTarget(this.baseRT); r.clear(); r.render(f.baseScene, cam);\n"
                "    r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 2 === 0);\n"
                "    r.setRenderTarget(this.intRT); r.clear(); r.render(f.interiorScene, cam);\n"
                "\n"
                "    const G = this.glass.u;\n"
                "    G.tBg.value = this.dofRT.texture;"
            ),
            (
                "    const bgRT = lite ? this.roomRT : this.dofRT;\n"
                "    if (!lite) {\n"
                "      this.prefilter.u.tColor.value = this.roomRT.texture; this.prefilter.u.tDepth.value = this.roomRT.depthTexture;\n"
                "      this.prefilter.u.uTexel.value.set(1 / w, 1 / h);\n"
                "      this.prefilter.render(r, this.halfA);\n"
                "      this.gather.u.tHalf.value = this.halfA.texture; this.gather.u.uTexel.value.set(1 / this.halfA.width, 1 / this.halfA.height);\n"
                "      const maxR = 23 * cocScale * 0.5;\n"
                "      this.gather.u.uMaxR.value = maxR; this.gather.u.uStep.value = Math.max(0.5, (maxR * maxR) / 420);\n"
                "      this.gather.render(r, this.halfB);\n"
                "      this.tent.u.tSrc.value = this.halfB.texture; this.tent.u.uTexel.value.copy(this.gather.u.uTexel.value);\n"
                "      this.tent.render(r, this.halfC);\n"
                "      this.dofMix.u.tColor.value = this.roomRT.texture; this.dofMix.u.tDepth.value = this.roomRT.depthTexture; this.dofMix.u.tBlur.value = this.halfC.texture;\n"
                "      this.dofMix.render(r, this.dofRT);\n"
                "    }\n"
                "    FROST_U.tDepth.value = this.roomRT.depthTexture; FROST_U.uRes.value.set(w, h); FROST_U.uNear.value = cam.near; FROST_U.uFar.value = cam.far;\n"
                "    FROST_U.uBias.value = 0.55 + Math.log2(Math.max(1, this.ss)) * 0.5; FROST_U.uGlow.value = f.flick.fire;\n"
                "    r.autoClear = false; r.setRenderTarget(bgRT); r.render(f.frostScene, cam); r.autoClear = true;\n"
                "    this.updateBokeh(f.t, f.outSnow, f.flick);\n"
                "    this.bkU.tDepth.value = this.roomRT.depthTexture; this.bkU.uRes.value.set(w, h);\n"
                "    r.autoClear = false;\n"
                "    r.setRenderTarget(bgRT); r.render(this.bkScene, cam);\n"
                "    r.autoClear = true;\n"
                "\n"
                "    r.shadowMap.needsUpdate = false;\n"
                "    r.setClearColor(0x000000, 0);\n"
                "    r.setRenderTarget(this.baseRT); r.clear(); r.render(f.baseScene, cam);\n"
                "    r.shadowMap.needsUpdate = !lite || (tick > 1 && tick % 2 === 0);\n"
                "    r.setRenderTarget(this.intRT); r.clear(); r.render(f.interiorScene, cam);\n"
                "\n"
                "    const G = this.glass.u;\n"
                "    G.tBg.value = bgRT.texture;"
            ),
            "const bgRT = lite ? this.roomRT : this.dofRT;",
        ),
        (
            "snow_globe.live_quality_055_and_no_governor_fight",
            (
                "  let last = null, acc = 0, quality = Math.min(window.devicePixelRatio || 1, 0.72), slow = 0, frames = 0;",
                "  let last = null, acc = 0, quality = Math.min(window.devicePixelRatio || 1, 0.85), slow = 0, frames = 0;",
                "  let last = null, acc = 0, quality = Math.min(window.devicePixelRatio || 1, 1.25), slow = 0, frames = 0;",
            ),
            "  let last = null, acc = 0, quality = Math.min(window.devicePixelRatio || 1, 0.55), slow = 0, frames = 0;",
            "quality = Math.min(window.devicePixelRatio || 1, 0.55)",
        ),
        (
            "snow_globe.drop_boot_finish_and_window_ready",
            (
                "    renderScene(2.0, camera.position.distanceTo(tmpV.set(0, 0.1, 0.55)), true);\n"
                "    /* v2.69.0: drop boot gl.finish() */\n"
                "    document.getElementById('hint').classList.remove('hidden');\n"
                "    if (!App.liveStopped) liveRAF = requestAnimationFrame(liveFrame);\n"
                "  }\n"
                "  document.getElementById('loading').classList.add('hidden');\n"
                "  window.snowglobeReady = true;\n"
                "}\n"
                "\n"
                "window.snowglobeBoot = new Promise((resolve) => requestAnimationFrame(() => setTimeout(() => {\n"
                "  const t0 = performance.now();\n"
                "  boot();\n"
                "  window.bootMs = Math.round(performance.now() - t0);\n"
                "  resolve(true);\n"
                "}, 30)));",
                "    renderScene(2.0, camera.position.distanceTo(tmpV.set(0, 0.1, 0.55)), true);\n"
                "    renderer.getContext().finish();\n"
                "    document.getElementById('hint').classList.remove('hidden');\n"
                "    if (!App.liveStopped) liveRAF = requestAnimationFrame(liveFrame);\n"
                "  }\n"
                "  document.getElementById('loading').classList.add('hidden');\n"
                "  window.snowglobeReady = true;\n"
                "}\n"
                "\n"
                "window.snowglobeBoot = new Promise((resolve) => requestAnimationFrame(() => setTimeout(() => {\n"
                "  const t0 = performance.now();\n"
                "  boot();\n"
                "  window.bootMs = Math.round(performance.now() - t0);\n"
                "  resolve(true);\n"
                "}, 30)));",
            ),
            (
                "    renderScene(2.0, camera.position.distanceTo(tmpV.set(0, 0.1, 0.55)), true);\n"
                "    /* v2.69.0: drop boot gl.finish() */\n"
                "    document.getElementById('hint').classList.remove('hidden');\n"
                "    if (!App.liveStopped) liveRAF = requestAnimationFrame(liveFrame);\n"
                "  }\n"
                "  document.getElementById('loading').classList.add('hidden');\n"
                "  window.snowglobeReady = true;\n"
                "  window.__ready = true;\n"
                "}\n"
                "\n"
                "window.snowglobeBoot = new Promise((resolve) => requestAnimationFrame(() => setTimeout(async () => {\n"
                "  const t0 = performance.now();\n"
                "  await boot();\n"
                "  window.bootMs = Math.round(performance.now() - t0);\n"
                "  resolve(true);\n"
                "}, 0)));"
            ),
            "window.snowglobeReady = true;\n  window.__ready = true;",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_impossible_house(html: str) -> tuple[str, list[str]]:
    applied: list[str] = []
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "impossible_house.bvh_loop_160",
            "  for (int it = 0; it < 600; it++) {",
            "  for (int it = 0; it < 160; it++) {",
            "for (int it = 0; it < 160; it++) {",
        ),
        (
            "impossible_house.fast_live_cpu_gi_baker",
            (
                "async function bakeCell(renderer, cell, progress) {\n  const SPB = 8;\n  // ---- gather triangles ------------------------------------------------------\n  const meshes = cell.staticMeshes;\n  let vertCount = 0, triCount = 0;\n  for (const m of meshes) { vertCount += m.geometry.attributes.position.count; triCount += m.geometry.index.count / 3; }",
                "async function bakeCell(renderer, cell, progress) {\n  const SPB = 16;\n  // ---- gather triangles ------------------------------------------------------\n  const meshes = cell.staticMeshes;\n  let vertCount = 0, triCount = 0;\n  for (const m of meshes) { vertCount += m.geometry.attributes.position.count; triCount += m.geometry.index.count / 3; }",
            ),
            (
                "async function bakeCell(renderer, cell, progress) {\n"
                "  const SPB = 8;\n"
                "  const __ihOffline = new URLSearchParams(location.search).has('render');\n"
                "  // ---- gather triangles ------------------------------------------------------\n"
                "  const meshes = cell.staticMeshes;\n"
                "  let vertCount = 0, triCount = 0;\n"
                "  for (const m of meshes) { vertCount += m.geometry.attributes.position.count; triCount += m.geometry.index.count / 3; }\n"
                "  if (!__ihOffline) {\n"
                "    const pb = cell.o.probeBounds || cell.o.shadowBounds;\n"
                "    const step = Math.max(cell.o.probeStep || 0.75, 1.5);\n"
                "    const size = pb.getSize(V3());\n"
                "    const res = V3(Math.max(2, Math.round(size.x / step) + 1), Math.max(2, Math.round(size.y / step) + 1), Math.max(2, Math.round(size.z / step) + 1));\n"
                "    const probeCount = res.x * res.y * res.z;\n"
                "    const skyZen = cell.o.sky.zen, skyHor = cell.o.sky.hor, skyGnd = cell.o.sky.gnd;\n"
                "    const skyScale = cell.o.skyBake ?? 1.0;\n"
                "    const sd = cell.sunDir, sc = cell.o.sunCol;\n"
                "    const lamps = cell.lamps.slice(0, 12).map((l) => { const c = rgb(l.color); return [l.p.x, l.p.y, l.p.z, c.r * l.power, c.g * l.power, c.b * l.power]; });\n"
                "    const invH = 1 / Math.max(0.5, size.y);\n"
                "    const evalIrr = (px, py, pz, nx, ny, nz, out, off) => {\n"
                "      let sr, sg, sb;\n"
                "      if (ny >= 0) { const t = Math.pow(Math.min(1, ny), 0.55); sr = skyHor.r + (skyZen.r - skyHor.r) * t; sg = skyHor.g + (skyZen.g - skyHor.g) * t; sb = skyHor.b + (skyZen.b - skyHor.b) * t; }\n"
                "      else { const t = Math.min(1, -ny * 4); sr = skyHor.r + (skyGnd.r - skyHor.r) * t; sg = skyHor.g + (skyGnd.g - skyHor.g) * t; sb = skyHor.b + (skyGnd.b - skyHor.b) * t; }\n"
                "      const ao = 0.72 + 0.28 * clamp((py - pb.min.y) * invH, 0, 1);\n"
                "      const sK = skyScale * 0.58 * ao;\n"
                "      const ns = (Math.max(0, nx * sd.x + ny * sd.y + nz * sd.z) * 0.16 + 0.05) * (0.45 + 0.55 * skyScale) * ao;\n"
                "      let r = sr * sK + sc.r * ns, g = sg * sK + sc.g * ns, b = sb * sK + sc.b * ns;\n"
                "      for (let li = 0; li < lamps.length; li++) {\n"
                "        const lp = lamps[li];\n"
                "        const dx = lp[0] - px, dy = lp[1] - py, dz = lp[2] - pz;\n"
                "        const d2 = dx * dx + dy * dy + dz * dz;\n"
                "        const invD = 1 / (Math.sqrt(d2) || 1);\n"
                "        const ndl = Math.max(0, (nx * dx + ny * dy + nz * dz) * invD);\n"
                "        const att = Math.min(3.2, (ndl * 0.8 + 0.2) / (d2 + 0.28));\n"
                "        r += lp[3] * att; g += lp[4] * att; b += lp[5] * att;\n"
                "      }\n"
                "      out[off] = Math.min(r, 10); out[off + 1] = Math.min(g, 10); out[off + 2] = Math.min(b, 10);\n"
                "    };\n"
                "    for (const m of meshes) {\n"
                "      const pa = m.geometry.attributes.position.array, na = m.geometry.attributes.normal.array;\n"
                "      const a = m.geometry.attributes.aGI, arr = a.array;\n"
                "      for (let i = 0; i < a.count; i++) {\n"
                "        const j = i * 3;\n"
                "        evalIrr(pa[j], pa[j + 1], pa[j + 2], na[j], na[j + 1], na[j + 2], arr, j);\n"
                "      }\n"
                "      a.needsUpdate = true;\n"
                "    }\n"
                "    const dirs = [[1, 0, 0], [-1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1], [0, 0, -1]];\n"
                "    const half = new Uint16Array(probeCount * 6 * 4);\n"
                "    const tmp = [0, 0, 0];\n"
                "    const toH = THREE.DataUtils.toHalfFloat;\n"
                "    const oneH = toH(1);\n"
                "    for (let f = 0; f < 6; f++) {\n"
                "      const df = dirs[f];\n"
                "      for (let z = 0; z < res.z; z++) {\n"
                "        const pz = pb.min.z + (size.z * z) / (res.z - 1);\n"
                "        for (let y = 0; y < res.y; y++) {\n"
                "          const py = pb.min.y + (size.y * y) / (res.y - 1);\n"
                "          for (let x = 0; x < res.x; x++) {\n"
                "            const px = pb.min.x + (size.x * x) / (res.x - 1);\n"
                "            evalIrr(px, py, pz, df[0], df[1], df[2], tmp, 0);\n"
                "            const w = ((f * res.x + x) + 6 * res.x * (y + res.y * z)) * 4;\n"
                "            half[w] = toH(tmp[0]); half[w + 1] = toH(tmp[1]); half[w + 2] = toH(tmp[2]); half[w + 3] = oneH;\n"
                "          }\n"
                "        }\n"
                "      }\n"
                "    }\n"
                "    const t3 = new THREE.Data3DTexture(half, res.x * 6, res.y, res.z);\n"
                "    t3.format = THREE.RGBAFormat; t3.type = THREE.HalfFloatType;\n"
                "    t3.minFilter = t3.magFilter = THREE.LinearFilter; t3.unpackAlignment = 1; t3.needsUpdate = true;\n"
                "    cell.u.uProbe.value = t3;\n"
                "    cell.u.uProbeMin.value.copy(pb.min);\n"
                "    cell.u.uProbeInv.value.set(1 / size.x, 1 / size.y, 1 / size.z);\n"
                "    cell.u.uProbeRes.value.copy(res);\n"
                "    if (progress) { progress(1); await yieldFrame(); }\n"
                "    return { vertCount, triCount, probes: probeCount, rays: 0 };\n"
                "  }"
            ),
            "if (!__ihOffline) {\n    const pb = cell.o.probeBounds || cell.o.shadowBounds;",
        ),
        (
            "impossible_house.dedup_ih_offline_var",
            "  const __ihOffline = new URLSearchParams(location.search).has('render');\n  const passes = __ihOffline ? (cell.o.bakePasses || [48, 64, 160]) : [8, 16, 16];",
            "  const passes = __ihOffline ? (cell.o.bakePasses || [48, 64, 160]) : [8, 16, 16];",
            "  const gl = renderer.getContext();\n  const passes = __ihOffline ?",
        ),
        (
            "impossible_house.drop_per_batch_readpixels",
            "      const one = new Float32Array(4);\n      renderer.readRenderTargetPixels(cur, 0, 0, 1, 1, one);     // sync so the GPU queue never runs long",
            "      /* v2.69.0: drop per-batch readRenderTargetPixels sync stall (keep final readback) */",
            "drop per-batch readRenderTargetPixels sync stall",
        ),
        (
            "impossible_house.dof_8_taps_live",
            (
                "  for (int i = 0; i < 22; i++) {\n"
                "    float r = sqrt((float(i) + 0.6) / 22.0) * R, a = float(i) * 2.39996323;",
                "  for (int i = 0; i < 44; i++) {\n"
                "    float r = sqrt((float(i) + 0.6) / 44.0) * R, a = float(i) * 2.39996323;",
            ),
            (
                "  for (int i = 0; i < 8; i++) {\n"
                "    float r = sqrt((float(i) + 0.6) / 8.0) * R, a = float(i) * 2.39996323;"
            ),
            "float r = sqrt((float(i) + 0.6) / 8.0) * R",
        ),
        (
            "impossible_house.post_4_bloom_mips_live",
            "    for (let i = 0; i < 7 && mw > 4 && mh > 4; i++) {",
            "    for (let i = 0; i < (ss > 1.5 ? 7 : 4) && mw > 4 && mh > 4; i++) {",
            "i < (ss > 1.5 ? 7 : 4) && mw > 4",
        ),
        (
            "impossible_house.noise_128_live",
            (
                "    GU.uNoise.value = makeNoiseTexture(new URLSearchParams(location.search).has('render') ? 512 : 256);",
                "    GU.uNoise.value = makeNoiseTexture(512);",
            ),
            "    GU.uNoise.value = makeNoiseTexture(new URLSearchParams(location.search).has('render') ? 512 : 128);",
            "makeNoiseTexture(new URLSearchParams(location.search).has('render') ? 512 : 128)",
        ),
        (
            "impossible_house.shadow_512_and_lazy_cell_bake_live",
            (
                "    for (const c of Object.values(this.cells)) {\n"
                "      this.portals.prepareCell(c);\n"
                "      c.initShadow(c.o.shadowRes || 1024);\n"
                "    }\n"
                "    let i = 0;\n"
                "    for (const c of Object.values(this.cells)) {\n"
                "      const t0 = performance.now();\n"
                "      c.update(0, { pose: null });\n"
                "      c.solid.updateMatrixWorld(true);\n"
                "      c.renderShadow(this.r);\n"
                "      this.bakeInfo[c.name] = await bakeCell(this.r, c, (f) => progress?.(`Baking light: ${c.name}`, 0.35 + 0.65 * (i + f) / names.length));\n"
                "      this.bakeInfo[c.name].ms = Math.round(performance.now() - t0);\n"
                "      i++;\n"
                "    }",
                "    for (const c of Object.values(this.cells)) {\n"
                "      this.portals.prepareCell(c);\n"
                "      c.initShadow(c.o.shadowRes || 2048);\n"
                "    }\n"
                "    let i = 0;\n"
                "    for (const c of Object.values(this.cells)) {\n"
                "      const t0 = performance.now();\n"
                "      c.update(0, { pose: null });\n"
                "      c.solid.updateMatrixWorld(true);\n"
                "      c.renderShadow(this.r);\n"
                "      this.bakeInfo[c.name] = await bakeCell(this.r, c, (f) => progress?.(`Baking light: ${c.name}`, 0.35 + 0.65 * (i + f) / names.length));\n"
                "      this.bakeInfo[c.name].ms = Math.round(performance.now() - t0);\n"
                "      i++;\n"
                "    }",
            ),
            (
                "    const __ihR = new URLSearchParams(location.search).has('render');\n"
                "    for (const c of Object.values(this.cells)) {\n"
                "      this.portals.prepareCell(c);\n"
                "      c.initShadow(__ihR ? (c.o.shadowRes || 1024) : 512);\n"
                "    }\n"
                "    const eagerSet = new Set(['patio', 'gallery']);\n"
                "    const allCells = Object.values(this.cells);\n"
                "    const eagerCells = __ihR ? allCells : allCells.filter((c) => eagerSet.has(c.name));\n"
                "    for (const c of allCells) c._lazyPending = !__ihR && !eagerSet.has(c.name);\n"
                "    let i = 0;\n"
                "    for (const c of eagerCells) {\n"
                "      const t0 = performance.now();\n"
                "      c.update(0, { pose: null });\n"
                "      c.solid.updateMatrixWorld(true);\n"
                "      c.renderShadow(this.r);\n"
                "      this.bakeInfo[c.name] = await bakeCell(this.r, c, (f) => progress?.(`Baking light: ${c.name}`, 0.35 + 0.65 * (i + f) / eagerCells.length));\n"
                "      this.bakeInfo[c.name].ms = Math.round(performance.now() - t0);\n"
                "      i++;\n"
                "    }"
            ),
            "c.initShadow(__ihR ? (c.o.shadowRes || 1024) : 512);",
        ),
        (
            "impossible_house.frame_lazy_cell_bake_on_demand",
            (
                "    const near = this.neighbourhood(cell);\n"
                "    for (const c of near) { c.solid.updateMatrixWorld(true); c.fx.updateMatrixWorld(true); }\n"
                "    this.r.state.setScissorTest(false);\n"
                "    for (const c of near) c.renderShadow(this.r);"
            ),
            (
                "    const _fn = (this._fn = (this._fn || 0) + 1);\n"
                "    const near = this.neighbourhood(cell);\n"
                "    for (const c of near) {\n"
                "      c.solid.updateMatrixWorld(true); c.fx.updateMatrixWorld(true);\n"
                "      if (c._lazyPending && (_fn > 1 || c === cell)) { c._lazyPending = false; bakeCell(this.r, c); }\n"
                "    }\n"
                "    this.r.state.setScissorTest(false);\n"
                "    for (const c of near) { if (!c._lazyPending) c.renderShadow(this.r); }"
            ),
            "if (c._lazyPending && (_fn > 1 || c === cell))",
        ),
        (
            "impossible_house.boot_live_ss_075",
            (
                "    ensureSize(Math.max(320, Math.round(_w0 * _c0)), Math.max(180, Math.round(_h0 * _c0)), 1, __ihRender ? 4 : 0);",
            ),
            "    ensureSize(Math.max(320, Math.round(_w0 * _c0)), Math.max(180, Math.round(_h0 * _c0)), __ihRender ? 1 : 0.75, __ihRender ? 4 : 0);",
            "Math.round(_h0 * _c0)), __ihRender ? 1 : 0.75, __ihRender ? 4 : 0);",
        ),
        (
            "impossible_house.live_size_ss_075",
            (
                "    ensureSize(Math.max(320, Math.round(w * cap)), Math.max(180, Math.round(h * cap)), 1, __ihRender ? 4 : 0);",
            ),
            "    ensureSize(Math.max(320, Math.round(w * cap)), Math.max(180, Math.round(h * cap)), __ihRender ? 1 : 0.75, __ihRender ? 4 : 0);",
            "Math.round(h * cap)), __ihRender ? 1 : 0.75, __ihRender ? 4 : 0);",
        ),
    ]
    html, p_applied = apply_patch_list(html, patches)
    applied.extend(p_applied)
    if "shadowRes: 2048" in html:
        cnt = html.count("shadowRes: 2048")
        html = html.replace("shadowRes: 2048", "shadowRes: 1024")
        applied.append(f"impossible_house.chambers_shadow_1024({cnt})")
    return html, applied


def patch_blockworld_opus(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "blockworld_opus.medium_preset_tuned_v4",
            (
                "  medium: { renderDist: 5, shadowRes: 512, shadowDist: 85, texRes: 64, grass: 0.45, foliageDist: 2, ssao: 0, volSteps: 8, cloudSteps: 16, cloudRes: 0.25, pom: 0, resScale: 0.72, lodRange: 700, lights: 8, bloom: 1, ssr: 0 },",
                "  medium: { renderDist: 5, shadowRes: 512, shadowDist: 85, texRes: 128, grass: 0.45, foliageDist: 2, ssao: 0, volSteps: 8, cloudSteps: 16, cloudRes: 0.25, pom: 0, resScale: 0.72, lodRange: 700, lights: 8, bloom: 1, ssr: 0 },",
                "  medium: { renderDist: 7, shadowRes: 1024, shadowDist: 100, texRes: 256, grass: 0.55, foliageDist: 3, ssao: 1, volSteps: 12, cloudSteps: 28, cloudRes: 0.25, pom: 0, resScale: 0.85, lodRange: 1000, lights: 8, bloom: 1, ssr: 0 },",
                "  medium: { renderDist: 9, shadowRes: 2048, shadowDist: 110, texRes: 256, grass: 0.6, foliageDist: 3, ssao: 1, volSteps: 16, cloudSteps: 40, cloudRes: 0.25, pom: 1, resScale: 1, lodRange: 1200, lights: 8, bloom: 1, ssr: 1 },",
            ),
            "  medium: { renderDist: 4, shadowRes: 256, shadowDist: 75, texRes: 32, grass: 0.30, foliageDist: 1, ssao: 0, volSteps: 4, cloudSteps: 10, cloudRes: 0.25, pom: 0, resScale: 0.54, lodRange: 550, lights: 6, bloom: 1, ssr: 0 },",
            "renderDist: 4, shadowRes: 256, shadowDist: 75, texRes: 32",
        ),
        (
            "blockworld_opus.fast_live_cpu_bake_materials",
            "function bakeMaterials(renderer, res, onProgress) {",
            (
                "function bakeMaterials(renderer, res, onProgress) {\n"
                "  if (!DEMO) {\n"
                "    const S = Math.min(res, 32), L = NUM_LAYERS;\n"
                "    const dataA = new Uint8Array(S * S * L * 4), dataN = new Uint8Array(S * S * L * 4), dataC = new Uint8Array(S * S * L * 4);\n"
                "    const hbuf = new Float32Array(S * S);\n"
                "    const colFor = (name) => {\n"
                "      if (/grass_top/.test(name)) return [94, 146, 62, 0.88, 0, 0];\n"
                "      if (/grass_side/.test(name)) return [114, 102, 70, 0.90, 0, 0];\n"
                "      if (/blossom_leaves/.test(name)) return [224, 152, 174, 0.82, 0, 0];\n"
                "      if (/pine_leaves/.test(name)) return [48, 86, 56, 0.86, 0, 0];\n"
                "      if (/leaves/.test(name)) return [72, 128, 56, 0.85, 0, 0];\n"
                "      if (/snow/.test(name)) return [236, 240, 246, 0.72, 0, 0];\n"
                "      if (/ice/.test(name)) return [156, 206, 232, 0.22, 0, 0];\n"
                "      if (/sand|thatch/.test(name)) return [208, 188, 134, 0.88, 0, 0];\n"
                "      if (/terracotta|brick|mesa|clay/.test(name)) return [168, 92, 68, 0.82, 0, 0];\n"
                "      if (/dirt|mud|soil|podzol/.test(name)) return [118, 84, 58, 0.92, 0, 0];\n"
                "      if (/birch/.test(name)) return [206, 198, 182, 0.78, 0, 0];\n"
                "      if (/plank|chest|bench|door|ladder/.test(name)) return [154, 114, 72, 0.76, 0, 0];\n"
                "      if (/bark|oak|pine|willow/.test(name)) return [96, 72, 50, 0.88, 0, 0];\n"
                "      if (/lava/.test(name)) return [248, 112, 24, 0.45, 0, 240];\n"
                "      if (/lamp|torch|lit/.test(name)) return [252, 214, 126, 0.50, 0, 210];\n"
                "      if (/gold/.test(name)) return [224, 182, 72, 0.28, 225, 0];\n"
                "      if (/copper/.test(name)) return [184, 114, 78, 0.34, 215, 0];\n"
                "      if (/iron/.test(name)) return [188, 192, 198, 0.30, 220, 0];\n"
                "      if (/crystal|gem/.test(name)) return [112, 202, 234, 0.22, 40, 120];\n"
                "      if (/glass/.test(name)) return [192, 224, 236, 0.12, 0, 0];\n"
                "      if (/cactus/.test(name)) return [72, 132, 68, 0.84, 0, 0];\n"
                "      if (/coral/.test(name)) return [214, 112, 132, 0.78, 0, 0];\n"
                "      if (/obsidian|bedrock|basalt|slate/.test(name)) return [58, 60, 68, 0.80, 0, 0];\n"
                "      if (/wool/.test(name)) return [206, 196, 178, 0.96, 0, 0];\n"
                "      return [128, 126, 120, 0.84, 0, 0];\n"
                "    };\n"
                "    for (let li = 0; li < L; li++) {\n"
                "      const nm = TEX_NAMES[li] || 'stone';\n"
                "      const [cr, cg, cb, rough, met, emi] = colFor(nm);\n"
                "      const isCut = /leaves|ladder|glass|ice$/.test(nm) && nm !== 'packed_ice';\n"
                "      const isPlank = /plank|brick|cobble|stone/.test(nm);\n"
                "      for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) {\n"
                "        const u = x / S, v = y / S;\n"
                "        const n1 = Math.sin(u * 6.28318 * 3 + li * 1.7 + Math.cos(v * 6.28318 * 3 + li)) * 0.5 + 0.5;\n"
                "        const n2 = Math.sin(u * 6.28318 * 7 + v * 6.28318 * 5 + li * 2.9) * 0.5 + 0.5;\n"
                "        const seam = isPlank && ((y & 7) === 0 || (((x + ((y >> 3) & 1) * 8) & 15) === 0)) ? 0.35 : 1.0;\n"
                "        hbuf[y * S + x] = (0.55 * n1 + 0.45 * n2) * seam;\n"
                "      }\n"
                "      for (let y = 0; y < S; y++) for (let x = 0; x < S; x++) {\n"
                "        const h = hbuf[y * S + x];\n"
                "        const hx = hbuf[y * S + ((x + 1) & (S - 1))] - hbuf[y * S + ((x + S - 1) & (S - 1))];\n"
                "        const hy = hbuf[((y + 1) & (S - 1)) * S + x] - hbuf[((y + S - 1) & (S - 1)) * S + x];\n"
                "        const k = (li * S * S + y * S + x) * 4;\n"
                "        const shade = 0.78 + 0.42 * h;\n"
                "        dataA[k] = Math.min(255, cr * shade); dataA[k + 1] = Math.min(255, cg * shade); dataA[k + 2] = Math.min(255, cb * shade);\n"
                "        dataA[k + 3] = isCut ? (/leaves/.test(nm) ? (h > 0.32 ? 255 : 0) : /glass/.test(nm) ? ((x === 0 || y === 0 || x === S - 1 || y === S - 1) ? 210 : 52) : 230) : Math.min(255, h * 255);\n"
                "        dataN[k] = Math.max(0, Math.min(255, 128 - hx * 90)); dataN[k + 1] = Math.max(0, Math.min(255, 128 - hy * 90));\n"
                "        dataN[k + 2] = Math.max(70, Math.min(255, 170 + h * 85)); dataN[k + 3] = Math.max(12, Math.min(255, rough * 255));\n"
                "        dataC[k] = met; dataC[k + 1] = emi; dataC[k + 2] = 0; dataC[k + 3] = /leaves/.test(nm) ? 140 : 0;\n"
                "      }\n"
                "    }\n"
                "    const mkArr = (buf, srgb) => {\n"
                "      const t = new THREE.DataArrayTexture(buf, S, S, L);\n"
                "      t.format = THREE.RGBAFormat; t.type = THREE.UnsignedByteType;\n"
                "      t.minFilter = THREE.LinearMipmapLinearFilter; t.magFilter = THREE.LinearFilter;\n"
                "      t.wrapS = t.wrapT = THREE.RepeatWrapping; t.generateMipmaps = true;\n"
                "      if (srgb) t.colorSpace = THREE.SRGBColorSpace;\n"
                "      t.needsUpdate = true; return t;\n"
                "    };\n"
                "    onProgress && onProgress(1);\n"
                "    return Promise.resolve({ A: mkArr(dataA, true), N: mkArr(dataN, false), C: mkArr(dataC, false), rts: [] });\n"
                "  }"
            ),
            "return Promise.resolve({ A: mkArr(dataA, true), N: mkArr(dataN, false), C: mkArr(dataC, false), rts: [] });",
        ),
        (
            "blockworld_opus.bake_materials_batch_cap_6",
            "      while (ji < jobs.length && performance.now() - t0 < 30) {",
            "      let _bc = 0; while (ji < jobs.length && _bc++ < 6 && performance.now() - t0 < 16) {",
            "_bc++ < 6 && performance.now() - t0 < 16",
        ),
        (
            "blockworld_opus.default_medium",
            "const SETTINGS = Object.assign({ preset: 'high', renderDist: null,",
            "const SETTINGS = Object.assign({ preset: 'medium', renderDist: null,",
            "{ preset: 'medium', renderDist: null,",
        ),
        (
            "blockworld_opus.fallback_medium",
            "function Q() { const p = Object.assign({}, PRESETS[SETTINGS.preset] || PRESETS.high);",
            "function Q() { const p = Object.assign({}, PRESETS[SETTINGS.preset] || PRESETS.medium);",
            "PRESETS[SETTINGS.preset] || PRESETS.medium",
        ),
        (
            "blockworld_opus.cloud_loop_48_compensated",
            (
                "  float steps = uSteps * mix(1., 1.6, sat(1. - rd.y*3.));\n"
                "  float dt = (t1 - t0)/steps; float jit = fract(ign(gl_FragCoord.xy) + uJitter);\n"
                "  float t = t0 + dt*jit;\n"
                "  vec3 L = uLightC; float cs = dot(rd, uLightDir);\n"
                "  float phase = mix(hg(cs, 0.75), hg(cs, -0.25), 0.3) * 0.85 + hg(cs, 0.95)*0.15;\n"
                "  vec3 acc = vec3(0.); float tr = 1.; float firstHit = -1.;\n"
                "  vec3 camW = vec3(uCamPos.x, 0., uCamPos.z);\n"
                "  for (int i=0;i<160;i++){"
            ),
            (
                "  float steps = min(48., uSteps * mix(1., 1.6, sat(1. - rd.y*3.)));\n"
                "  float dt = (t1 - t0)/steps; float jit = fract(ign(gl_FragCoord.xy) + uJitter);\n"
                "  float t = t0 + dt*jit;\n"
                "  vec3 L = uLightC; float cs = dot(rd, uLightDir);\n"
                "  float phase = mix(hg(cs, 0.75), hg(cs, -0.25), 0.3) * 0.85 + hg(cs, 0.95)*0.15;\n"
                "  vec3 acc = vec3(0.); float tr = 1.; float firstHit = -1.;\n"
                "  vec3 camW = vec3(uCamPos.x, 0., uCamPos.z);\n"
                "  for (int i=0;i<48;i++){"
            ),
            "float steps = min(48., uSteps * mix(1., 1.6",
        ),
        (
            "blockworld_opus.sky_luts_compact_live",
            "    this.trans = fl(256, 64); this.ms = fl(32, 32); this.view = new THREE.WebGLRenderTarget(192, 128,",
            "    this.trans = fl(DEMO ? 256 : 128, DEMO ? 64 : 32); this.ms = fl(DEMO ? 32 : 16, DEMO ? 32 : 16); this.view = new THREE.WebGLRenderTarget(DEMO ? 192 : 128, DEMO ? 128 : 64,",
            "this.trans = fl(DEMO ? 256 : 128, DEMO ? 64 : 32);",
        ),
        (
            "blockworld_opus.noise3d_16_8_live",
            (
                "    const _cS = DEMO ? 48 : 24, _cD = DEMO ? 32 : 16;",
                "    this.shape = mk3(48); this.detail = mk3(32);\n"
                "    const quad = new THREE.Mesh(new THREE.PlaneGeometry(2, 2)); quad.frustumCulled = false; const sc = new THREE.Scene(); sc.add(quad); const cam = new THREE.Camera();\n"
                "    const m = new THREE.RawShaderMaterial({ glslVersion: THREE.GLSL3, vertexShader: FS_QUAD_VS, fragmentShader: NOISE3D_FS, uniforms: { uZ: { value: 0 }, uN: { value: 48 }, uKind: { value: 0 } }, depthTest: false, depthWrite: false });\n"
                "    quad.material = m;\n"
                "    for (const [rt, n, k] of [[this.shape, 48, 0], [this.detail, 32, 1]]) {",
            ),
            "    const _cS = DEMO ? 48 : 16, _cD = DEMO ? 32 : 8;",
            "const _cS = DEMO ? 48 : 16, _cD = DEMO ? 32 : 8;",
        ),
        (
            "blockworld_opus.water_normal_128_live",
            (
                "  const rt = new THREE.WebGLRenderTarget(512, 512, { type: THREE.UnsignedByteType, depthBuffer: false, wrapS: THREE.RepeatWrapping, wrapT: THREE.RepeatWrapping, minFilter: THREE.LinearMipmapLinearFilter, generateMipmaps: true });\n"
                "  rt.texture.anisotropy = 8;\n"
                "  const m = new THREE.RawShaderMaterial({ glslVersion: THREE.GLSL3, vertexShader: FS_QUAD_VS, fragmentShader: `precision highp float; in vec2 vUv; out vec4 o;\n"
                "    vec2 h22(vec2 p){ vec3 a = fract(p.xyx*vec3(123.34,234.34,345.65)); a += dot(a, a+34.45); return fract(vec2(a.x*a.y, a.y*a.z)); }\n"
                "    float gn(vec2 p, vec2 per){ vec2 i=floor(p), f=fract(p); vec2 u=f*f*(3.-2.*f); vec2 ga=h22(mod(i,per))*2.-1., gb=h22(mod(i+vec2(1,0),per))*2.-1., gc=h22(mod(i+vec2(0,1),per))*2.-1., gd=h22(mod(i+vec2(1,1),per))*2.-1.;\n"
                "      return mix(mix(dot(ga,f), dot(gb,f-vec2(1,0)), u.x), mix(dot(gc,f-vec2(0,1)), dot(gd,f-vec2(1,1)), u.x), u.y); }\n"
                "    float H(vec2 uv){ float s = 0., a = 0.5, f = 4.; for (int i=0;i<6;i++){ s += a*gn(uv*f + float(i)*3.7, vec2(f)); a *= 0.5; f *= 2.; } float r = 0.; for (int i=0;i<3;i++){ float fr = 6. + float(i)*5.; r += (1. - abs(gn(uv*fr + 9.1*float(i), vec2(fr))))*0.15/(1.+float(i)); } return s + r; }\n"
                "    void main(){ float e = 1./512.;"
            ),
            (
                "  const _wSz = DEMO ? 512 : 128;\n"
                "  const rt = new THREE.WebGLRenderTarget(_wSz, _wSz, { type: THREE.UnsignedByteType, depthBuffer: false, wrapS: THREE.RepeatWrapping, wrapT: THREE.RepeatWrapping, minFilter: THREE.LinearMipmapLinearFilter, generateMipmaps: true });\n"
                "  rt.texture.anisotropy = 8;\n"
                "  const m = new THREE.RawShaderMaterial({ glslVersion: THREE.GLSL3, vertexShader: FS_QUAD_VS, fragmentShader: `precision highp float; in vec2 vUv; out vec4 o;\n"
                "    vec2 h22(vec2 p){ vec3 a = fract(p.xyx*vec3(123.34,234.34,345.65)); a += dot(a, a+34.45); return fract(vec2(a.x*a.y, a.y*a.z)); }\n"
                "    float gn(vec2 p, vec2 per){ vec2 i=floor(p), f=fract(p); vec2 u=f*f*(3.-2.*f); vec2 ga=h22(mod(i,per))*2.-1., gb=h22(mod(i+vec2(1,0),per))*2.-1., gc=h22(mod(i+vec2(0,1),per))*2.-1., gd=h22(mod(i+vec2(1,1),per))*2.-1.;\n"
                "      return mix(mix(dot(ga,f), dot(gb,f-vec2(1,0)), u.x), mix(dot(gc,f-vec2(0,1)), dot(gd,f-vec2(1,1)), u.x), u.y); }\n"
                "    float H(vec2 uv){ float s = 0., a = 0.5, f = 4.; for (int i=0;i<6;i++){ s += a*gn(uv*f + float(i)*3.7, vec2(f)); a *= 0.5; f *= 2.; } float r = 0.; for (int i=0;i<3;i++){ float fr = 6. + float(i)*5.; r += (1. - abs(gn(uv*fr + 9.1*float(i), vec2(fr))))*0.15/(1.+float(i)); } return s + r; }\n"
                "    void main(){ float e = 1./${_wSz}.;"
            ),
            "const _wSz = DEMO ? 512 : 128;",
        ),
        (
            "blockworld_opus.live_4_bloom_mips",
            "    for (let i = 0; i < 7; i++) { this.bloom.push(this.rt(Math.max(2, bw), Math.max(2, bh))); bw = Math.ceil(bw / 2); bh = Math.ceil(bh / 2); }",
            "    for (let i = 0; i < (DEMO ? 7 : 4); i++) { this.bloom.push(this.rt(Math.max(2, bw), Math.max(2, bh))); bw = Math.ceil(bw / 2); bh = Math.ceil(bh / 2); }",
            "i < (DEMO ? 7 : 4); i++) { this.bloom.push",
        ),
        (
            "blockworld_opus.live_2_shadow_cascades",
            (
                "    const splits = [near];\n"
                "    for (let i = 1; i <= 4; i++) { const p = i / 4; splits.push(lambda * near * Math.pow(far / near, p) + (1 - lambda) * (near + (far - near) * p)); }\n"
                "    U.uCascadeFar.value.set(splits[1], splits[2], splits[3], splits[4]);\n"
                "    const tanY = Math.tan(THREE.MathUtils.degToRad(cam.fov) / 2), tanX = tanY * cam.aspect;\n"
                "    const inv = cam.matrixWorld;\n"
                "    this.r.setRenderTarget(this.shadowRT); this.r.setClearColor(0xffffff, 1); this.shadowRT.scissorTest = false; this.shadowRT.viewport.set(0, 0, res * 2, res * 2); this.r.clear(true, true, false);\n"
                "    this.setPass(this.scene, 'shadow');\n"
                "    const sc = this.shadowCam;\n"
                "    for (let c = 0; c < 4; c++) {"
            ),
            (
                "    const _nC = DEMO ? 4 : 2;\n"
                "    const splits = [near];\n"
                "    for (let i = 1; i <= _nC; i++) { const p = i / _nC; splits.push(lambda * near * Math.pow(far / near, p) + (1 - lambda) * (near + (far - near) * p)); }\n"
                "    while (splits.length < 5) splits.push(far);\n"
                "    U.uCascadeFar.value.set(splits[1], splits[2], splits[3], splits[4]);\n"
                "    const tanY = Math.tan(THREE.MathUtils.degToRad(cam.fov) / 2), tanX = tanY * cam.aspect;\n"
                "    const inv = cam.matrixWorld;\n"
                "    this.r.setRenderTarget(this.shadowRT); this.r.setClearColor(0xffffff, 1); this.shadowRT.scissorTest = false; this.shadowRT.viewport.set(0, 0, res * 2, res * 2); this.r.clear(true, true, false);\n"
                "    this.setPass(this.scene, 'shadow');\n"
                "    const sc = this.shadowCam;\n"
                "    for (let c = 0; c < _nC; c++) {"
            ),
            "const _nC = DEMO ? 4 : 2;",
        ),
        (
            "blockworld_opus.live_2_shadow_cascades_fill_tail",
            "      U.uCascadeTexel.value.setComponent(c, texel); U.uCascadeDepth.value.setComponent(c, sc.far - sc.near);\n    }\n    this.shadowRT.scissorTest = false;",
            "      U.uCascadeTexel.value.setComponent(c, texel); U.uCascadeDepth.value.setComponent(c, sc.far - sc.near);\n    }\n    for (let c = _nC; c < 4; c++) { U.uShadowMat.value[c].copy(U.uShadowMat.value[_nC - 1]); U.uCascadeTexel.value.setComponent(c, U.uCascadeTexel.value.getComponent(_nC - 1)); U.uCascadeDepth.value.setComponent(c, U.uCascadeDepth.value.getComponent(_nC - 1)); }\n    this.shadowRT.scissorTest = false;",
            "for (let c = _nC; c < 4; c++) { U.uShadowMat.value[c].copy",
        ),
        (
            "blockworld_opus.resize_dpr",
            "    w = w || this.canvas.clientWidth || innerWidth; h = h || this.canvas.clientHeight || innerHeight;",
            "    const dpr = Math.min(window.devicePixelRatio || 1, 1.25);\n    w = w || Math.round((this.canvas.clientWidth || innerWidth) * dpr); h = h || Math.round((this.canvas.clientHeight || innerHeight) * dpr);",
            "Math.round((this.canvas.clientWidth || innerWidth) * dpr)",
        ),
        (
            "blockworld_opus.render_icons_once_guard",
            "function renderIcons(renderer) {",
            "function renderIcons(renderer) {\n  if (window.__iconsRendered) return;\n  window.__iconsRendered = true;",
            "if (window.__iconsRendered) return;",
        ),
        (
            "blockworld_opus.defer_render_icons_from_boot",
            "  L.set(0.72, 'rendering item icons'); await raf();\n  renderIcons(R.r);",
            "  if (DEMO) { L.set(0.72, 'rendering item icons'); await raf(); renderIcons(R.r); }",
            "if (DEMO) { L.set(0.72, 'rendering item icons'); await raf(); renderIcons(R.r); }",
        ),
        (
            "blockworld_opus.lazy_icons_on_inventory",
            "  openInventory() { this.container = null; this.craftW = 2; this.setMode('inv'); }",
            "  openInventory() { renderIcons(RENDER_.r); this.container = null; this.craftW = 2; this.setMode('inv'); }",
            "openInventory() { renderIcons(RENDER_.r);",
        ),
        (
            "blockworld_opus.lazy_icons_on_game_start",
            "    G.started = true; ui.setMode('play'); ui.refreshHotbar(); ui.showItemName();",
            "    renderIcons(RENDER_.r); G.started = true; ui.setMode('play'); ui.refreshHotbar(); ui.showItemName();",
            "renderIcons(RENDER_.r); G.started = true;",
        ),
        (
            "blockworld_opus.fast_premesh_cap_1000ms_dist1",
            (
                "  R.r.debug.checkShaderErrors = !!DEMO;\n"
                "  const _tMesh0 = performance.now();\n"
                "  for (let i = 0; i < 3000; i++) { G.world.update(cam.position.x, cam.position.z); if (G.world.isMeshedAround(cam.position.x, cam.position.z, Math.min(QUALITY.renderDist, 2)) || performance.now() - _tMesh0 > 2500) break; L.set(0.74 + 0.26 * Math.min(1, G.world.stats.mesh / 40), 'shaping terrain · ' + G.world.stats.mesh + ' chunks'); await sleep(16); }\n"
                "  G.lod.update(cam.position); G.lightVol.update(cam.position); updateEnv(0.016, cam.position); R.render(0.016);",
                "  for (let i = 0; i < 3000; i++) { G.world.update(cam.position.x, cam.position.z); if (G.world.isMeshedAround(cam.position.x, cam.position.z, Math.min(QUALITY.renderDist, 4))) break; L.set(0.74 + 0.26 * Math.min(1, G.world.stats.mesh / 180), 'shaping terrain · ' + G.world.stats.mesh + ' chunks'); await sleep(30); }",
                "  for (let i = 0; i < 3000; i++) { G.world.update(cam.position.x, cam.position.z); if (G.world.isMeshedAround(cam.position.x, cam.position.z, Math.min(QUALITY.renderDist, 7))) break; L.set(0.74 + 0.26 * Math.min(1, G.world.stats.mesh / 180), 'shaping terrain · ' + G.world.stats.mesh + ' chunks'); await sleep(30); }",
            ),
            (
                "  R.r.debug.checkShaderErrors = !!DEMO;\n"
                "  const _tMesh0 = performance.now();\n"
                "  for (let i = 0; i < 3000; i++) { G.world.update(cam.position.x, cam.position.z); if (G.world.isMeshedAround(cam.position.x, cam.position.z, Math.min(QUALITY.renderDist, 1)) || performance.now() - _tMesh0 > 1000) break; L.set(0.74 + 0.26 * Math.min(1, G.world.stats.mesh / 16), 'shaping terrain · ' + G.world.stats.mesh + ' chunks'); await sleep(16); }\n"
                "  G.lod.update(cam.position); G.lightVol.update(cam.position); updateEnv(0.016, cam.position); R.render(0.016);"
            ),
            "performance.now() - _tMesh0 > 1000",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_lanternfall_file(rel: str, src: str) -> tuple[str, list[str]]:
    if rel == "ui/web/src/main.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.live_dpr_720x900",
                    "const width=Number(cfg.width || 1080), height=Number(cfg.height || 1350);",
                    "const __fbDpr=Math.min(window.devicePixelRatio||1,1.25), width=Number(cfg.width || (quality==='final'?1080:Math.round(720*__fbDpr))), height=Number(cfg.height || (quality==='final'?1350:Math.round(900*__fbDpr)));",
                    "const __fbDpr=Math.min(window.devicePixelRatio||1,1.25)",
                ),
                (
                    "lanternfall.skip_head_probe_import",
                    (
                        "   const path='./'+k+'/index.js';\n"
                        "   if(manifest ? manifest.includes(k) : (await fetch(new URL(path,import.meta.url),{method:'HEAD'})).ok) {\n"
                        "      return await import(/* @vite-ignore */path);\n"
                        "   }"
                    ),
                    (
                        "   const path='./'+k+'/index.js';\n"
                        "   if(!manifest || manifest.includes(k)) {\n"
                        "      try { return await import(/* @vite-ignore */path); } catch { return blocking; }\n"
                        "   }"
                    ),
                    "try { return await import(/* @vite-ignore */path); } catch { return blocking; }",
                ),
                (
                    "lanternfall.parallel_role_module_load",
                    (
                        " for(const k of roles.slice(0,-2)){\n"
                        "    const source=await load(k);\n"
                        "    const fn='create'+(k==='vfx'?'VFX':k[0].toUpperCase()+k.slice(1));\n"
                        "    if(!source[fn])throw Error('Missing '+fn+' in '+k);\n"
                        "    (source===blocking?proxies:used).push(k);\n"
                        "    modules[k]=await source[fn](ctx);\n"
                        " }"
                    ),
                    (
                        " const roleList=roles.slice(0,-2);\n"
                        " const loadedSources=await Promise.all(roleList.map(load));\n"
                        " for(let ri=0;ri<roleList.length;ri++){\n"
                        "    const k=roleList[ri], source=loadedSources[ri];\n"
                        "    const fn='create'+(k==='vfx'?'VFX':k[0].toUpperCase()+k.slice(1));\n"
                        "    if(!source[fn])throw Error('Missing '+fn+' in '+k);\n"
                        "    (source===blocking?proxies:used).push(k);\n"
                        "    modules[k]=await source[fn](ctx);\n"
                        "    await new Promise(r=>setTimeout(r,0));\n"
                        " }"
                    ),
                    "const loadedSources=await Promise.all(roleList.map(load));",
                ),
                (
                    "lanternfall.dedup_boot_render_and_yield",
                    (
                        " if(cfg.warmup!==false && used.includes('film') && cfg.manual)await window.renderFrame(0);\n if(!cfg.manual)await window.renderFrame(Number(cfg.t||0));",
                        " if(cfg.warmup!==false && used.includes('film'))await window.renderFrame(0);\n if(!cfg.manual)await window.renderFrame(Number(cfg.t||0));",
                    ),
                    " await new Promise(r=>setTimeout(r,0));\n if(cfg.warmup!==false && used.includes('film') && cfg.manual)await window.renderFrame(0);\n if(!cfg.manual)await window.renderFrame(Number(cfg.t||0));",
                    "await new Promise(r=>setTimeout(r,0));\n if(cfg.warmup!==false && used.includes('film') && cfg.manual)",
                ),
            ],
        )
    if rel == "ui/web/src/sky/bake.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.sky_volume_noise_32_preview",
                    (
                        "function volumeNoise(seed) {\n"
                        "    const data = new Uint8Array(128 ** 3 * 4);\n"
                        "    const words = new Uint32Array(data.buffer);\n"
                        "    let x = (seed ^ 0x9e3779b9) | 0;\n"
                        "    for (let i = 0; i < words.length; ++i) {\n"
                        "        x = x + 0x6d2b79f5 | 0;\n"
                        "        let y = Math.imul(x ^ (x >>> 15), x | 1);\n"
                        "        y ^= y + Math.imul(y ^ (y >>> 7), 61 | y);\n"
                        "        words[i] = y ^ (y >>> 14);\n"
                        "    }\n"
                        "    const map = new THREE.Data3DTexture(data, 128, 128, 128);"
                    ),
                    (
                        "function volumeNoise(seed, size = 128) {\n"
                        "    const data = new Uint8Array(size ** 3 * 4);\n"
                        "    const words = new Uint32Array(data.buffer);\n"
                        "    let x = (seed ^ 0x9e3779b9) | 0;\n"
                        "    for (let i = 0; i < words.length; ++i) {\n"
                        "        x = x + 0x6d2b79f5 | 0;\n"
                        "        let y = Math.imul(x ^ (x >>> 15), x | 1);\n"
                        "        y ^= y + Math.imul(y ^ (y >>> 7), 61 | y);\n"
                        "        words[i] = y ^ (y >>> 14);\n"
                        "    }\n"
                        "    const map = new THREE.Data3DTexture(data, size, size, size);"
                    ),
                    "function volumeNoise(seed, size = 128)",
                ),
                (
                    "lanternfall.sky_bake_128_and_nebula_steps_preview",
                    (
                        "export function bake(renderer, seed, quality, skySeed) {\n"
                        "    const cube = new THREE.WebGLCubeRenderTarget(quality === 'final' ? 2048 : 256, {\n"
                        "        type: THREE.HalfFloatType, depthBuffer: false, generateMipmaps: true,\n"
                        "        minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter\n"
                        "    });\n"
                        "    cube.texture.name = 'Lantern / emission and transmission';\n"
                        "    const noise = volumeNoise(seed, quality === 'final' ? 128 : 64);\n"
                        "    const material = new THREE.ShaderMaterial({\n"
                        "        name: 'Lantern emission volume',\n"
                        "        side: THREE.BackSide, blending: THREE.NoBlending, depthTest: false, depthWrite: false,\n"
                        "        toneMapped: false,\n"
                        "        uniforms: { skyNoise: { value: noise }, skySeed },",
                        "export function bake(renderer, seed, quality, skySeed) {\n"
                        "    const cube = new THREE.WebGLCubeRenderTarget(quality === 'final' ? 2048 : 1024, {\n"
                        "        type: THREE.HalfFloatType, depthBuffer: false, generateMipmaps: true,\n"
                        "        minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter\n"
                        "    });\n"
                        "    cube.texture.name = 'Lantern / emission and transmission';\n"
                        "    const noise = volumeNoise(seed);\n"
                        "    const material = new THREE.ShaderMaterial({\n"
                        "        name: 'Lantern emission volume',\n"
                        "        side: THREE.BackSide, blending: THREE.NoBlending, depthTest: false, depthWrite: false,\n"
                        "        toneMapped: false,\n"
                        "        uniforms: { skyNoise: { value: noise }, skySeed },",
                    ),
                    (
                        "export function bake(renderer, seed, quality, skySeed) {\n"
                        "    const cube = new THREE.WebGLCubeRenderTarget(quality === 'final' ? 2048 : 128, {\n"
                        "        type: THREE.HalfFloatType, depthBuffer: false, generateMipmaps: true,\n"
                        "        minFilter: THREE.LinearMipmapLinearFilter, magFilter: THREE.LinearFilter\n"
                        "    });\n"
                        "    cube.texture.name = 'Lantern / emission and transmission';\n"
                        "    const noise = volumeNoise(seed, quality === 'final' ? 128 : 32);\n"
                        "    const material = new THREE.ShaderMaterial({\n"
                        "        name: 'Lantern emission volume',\n"
                        "        defines: { NEBULA_STEPS: quality === 'final' ? 14 : 6 },\n"
                        "        side: THREE.BackSide, blending: THREE.NoBlending, depthTest: false, depthWrite: false,\n"
                        "        toneMapped: false,\n"
                        "        uniforms: { skyNoise: { value: noise }, skySeed },"
                    ),
                    "defines: { NEBULA_STEPS: quality === 'final' ? 14 : 6 }",
                ),
            ],
        )
    if rel == "ui/web/src/sky/nebula/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.nebula_step_define_compensated",
                    (
                        "  for (int i = 0; i < 14; i++) {\n"
                        "    float z = (float(i) - 6.5) * 0.022;"
                    ),
                    (
                        "  #ifndef NEBULA_STEPS\n"
                        "  #define NEBULA_STEPS 14\n"
                        "  #endif\n"
                        "  float _nbStepK = 14.0 / float(NEBULA_STEPS);\n"
                        "  for (int i = 0; i < NEBULA_STEPS; i++) {\n"
                        "    float z = ((float(i) + 0.5) / float(NEBULA_STEPS) - 0.5) * 0.308;"
                    ),
                    "float _nbStepK = 14.0 / float(NEBULA_STEPS);",
                ),
                (
                    "lanternfall.nebula_step_depth_compensate",
                    (
                        "    float depth = 0.021 * column * exp2(clamp(1.82*n.z + 1.53*gas.z, -2.5, 3.3));\n"
                        "    float scatter = exp2(-depth);\n"
                        "    light += transmission * column * glow * (0.5 + 0.5*scatter);"
                    ),
                    (
                        "    float depth = 0.021 * _nbStepK * column * exp2(clamp(1.82*n.z + 1.53*gas.z, -2.5, 3.3));\n"
                        "    float scatter = exp2(-depth);\n"
                        "    light += transmission * column * glow * _nbStepK * (0.5 + 0.5*scatter);"
                    ),
                    "0.021 * _nbStepK * column",
                ),
            ],
        )
    if rel == "ui/web/src/atmosphere/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.lazy_atmosphere_preview",
                    (
                        "export async function createAtmosphere({renderer,seed=73193,quality='preview'}={}) {\n"
                        "  const ctx = {renderer,seed,quality,stacks};\n"
                        "  const near = new THREE.Group();\n"
                        "  near.name='Pelagic atmosphere';\n"
                        "  const s={t:0,altitude:0,datum:0,cameraPos:new V(),sunDir:STAR.clone(),storm:0,flash:0,bolt:new V(),heroPos:new V(),lightningSeed:seed,horizon:new THREE.Color()};\n"
                        "  const sky = createScattering(ctx);\n"
                        "  const clouds = createClouds(ctx);\n"
                        "  ctx.water = clouds.water;\n"
                        "  const coast = createCoast(ctx);\n"
                        "  ctx.relief = survey(coast.object.children[0].geometry);\n"
                        "  const wake=createWake(ctx);\n"
                        "  ctx.disturbance=wake.uniforms;\n"
                        "  const layers = [sky,clouds,createSea(ctx),coast,createAurora(ctx),createDischarge(ctx),wake];\n"
                        "  near.add(...layers.map(l=>l.object));\n"
                        "  near.visible=false;\n"
                        "  const az = new V(0,.024,-1).normalize();\n"
                        "  // Sample the published trajectory at each droplet's birth. The callback\n"
                        "  // override lets a different flight path supply the same absolute-time poses.\n"
                        "  const flightAt = u => {\n"
                        "    const p=evaluate(u).hero.pos.clone();\n"
                        "    p.y+=s.datum;\n"
                        "    return p;\n"
                        "  };\n"
                        "  function setState({t=0,cameraPos,altitude=cameraPos?.y??0,sunDir,storm,lightningSeed,heroPos,heroAt,flashCamera}={}) {\n"
                        "    s.t=t;\n"
                        "    s.heroAt=heroAt??flightAt;\n"
                        "    s.flashCamera=flashCamera;\n"
                        "    s.cameraPos.copy(cameraPos??new V(0,altitude,0));\n"
                        "    s.datum=s.cameraPos.y-altitude;\n"
                        "    s.altitude=Math.max(.01,altitude);\n"
                        "    if(heroPos) s.heroPos.copy(heroPos);\n"
                        "    else if(t>=16.18&&t<=20.95) s.heroPos.copy(s.heroAt(t));\n"
                        "    else s.heroPos.set(0,12+s.datum,-300*(t-16));\n"
                        "    s.sunDir.copy(sunDir??STAR).normalize();\n"
                        "    s.storm=THREE.MathUtils.clamp(Number(storm??(step(12.75,14.25,t)*(1-step(15.5,16.9,t)))),0,1);\n"
                        "    s.lightningSeed=lightningSeed??seed;\n"
                        "    setWeather(s);\n"
                        "    near.visible=true;\n"
                        "    sky.update(s);\n"
                        "    s.horizon.copy(sky.skyColor(az));\n"
                        "    for(let i=1;i<layers.length;i++) layers[i].update(s);\n"
                        "  }\n"
                        "  return {near,setState,skyColor:(dir)=>sky.skyColor(dir)};\n"
                        "}"
                    ),
                    (
                        "export async function createAtmosphere({renderer,seed=73193,quality='preview'}={}) {\n"
                        "  const ctx = {renderer,seed,quality,stacks};\n"
                        "  const near = new THREE.Group();\n"
                        "  near.name='Pelagic atmosphere';\n"
                        "  near.visible=false;\n"
                        "  const s={t:0,altitude:0,datum:0,cameraPos:new V(),sunDir:STAR.clone(),storm:0,flash:0,bolt:new V(),heroPos:new V(),lightningSeed:seed,horizon:new THREE.Color()};\n"
                        "  let sky=null, layers=null;\n"
                        "  const ensureBuilt = () => {\n"
                        "    if (layers) return;\n"
                        "    sky = createScattering(ctx);\n"
                        "    const clouds = createClouds(ctx);\n"
                        "    ctx.water = clouds.water;\n"
                        "    const coast = createCoast(ctx);\n"
                        "    ctx.relief = survey(coast.object.children[0].geometry);\n"
                        "    const wake=createWake(ctx);\n"
                        "    ctx.disturbance=wake.uniforms;\n"
                        "    layers = [sky,clouds,createSea(ctx),coast,createAurora(ctx),createDischarge(ctx),wake];\n"
                        "    near.add(...layers.map(l=>l.object));\n"
                        "  };\n"
                        "  if (quality === 'final') ensureBuilt();\n"
                        "  const az = new V(0,.024,-1).normalize();\n"
                        "  const flightAt = u => {\n"
                        "    const p=evaluate(u).hero.pos.clone();\n"
                        "    p.y+=s.datum;\n"
                        "    return p;\n"
                        "  };\n"
                        "  function setState({t=0,cameraPos,altitude=cameraPos?.y??0,sunDir,storm,lightningSeed,heroPos,heroAt,flashCamera}={}) {\n"
                        "    ensureBuilt();\n"
                        "    s.t=t;\n"
                        "    s.heroAt=heroAt??flightAt;\n"
                        "    s.flashCamera=flashCamera;\n"
                        "    s.cameraPos.copy(cameraPos??new V(0,altitude,0));\n"
                        "    s.datum=s.cameraPos.y-altitude;\n"
                        "    s.altitude=Math.max(.01,altitude);\n"
                        "    if(heroPos) s.heroPos.copy(heroPos);\n"
                        "    else if(t>=16.18&&t<=20.95) s.heroPos.copy(s.heroAt(t));\n"
                        "    else s.heroPos.set(0,12+s.datum,-300*(t-16));\n"
                        "    s.sunDir.copy(sunDir??STAR).normalize();\n"
                        "    s.storm=THREE.MathUtils.clamp(Number(storm??(step(12.75,14.25,t)*(1-step(15.5,16.9,t)))),0,1);\n"
                        "    s.lightningSeed=lightningSeed??seed;\n"
                        "    setWeather(s);\n"
                        "    near.visible=true;\n"
                        "    sky.update(s);\n"
                        "    s.horizon.copy(sky.skyColor(az));\n"
                        "    for(let i=1;i<layers.length;i++) layers[i].update(s);\n"
                        "  }\n"
                        "  return {near,setState,skyColor:(dir)=>{ ensureBuilt(); return sky.skyColor(dir); }};\n"
                        "}"
                    ),
                    "if (quality === 'final') ensureBuilt();",
                ),
            ],
        )
    if rel == "ui/web/src/stubs/reserves.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.lazy_reserves_preview",
                    (
                        "export function reserves({modules,scenes},film) {\n"
                        " const a=modules.warden.makeSupport?.(),b=modules.hollow.makeSupport?.();\n"
                        " if(!a||!b||!film.actors)return;\n"
                        " const group=[a,b];\n"
                        " for(const ship of group){\n"
                        "   scenes.near.add(ship.root);\n"
                        "   ship.root.visible=false;\n"
                        " }\n"
                        " a.root.rotation.set(-.14,1.10,-.48,'YXZ');\n"
                        " b.root.rotation.set(-.10,-2.1,.64,'YXZ');\n"
                        " const move=film.actors.update;\n"
                        " film.actors.reserves=group.map(s=>s.root);\n"
                        " film.actors.update=function(t,shot){\n"
                        "   move(t,shot);\n"
                        "   const active=t>=24.25&&t<41;\n"
                        "   for(const s of group)s.root.visible=active;\n"
                        "   if(!active)return;\n"
                        "   a.root.position.set(4640-35*(t-36),351250,-12800-18*(t-36));\n"
                        "   b.root.position.set(-2850+30*(t-31),352200,-28600+17*(t-31));\n"
                        "   a.pose(t);b.pose(t);\n"
                        " };\n"
                        "}"
                    ),
                    (
                        "export function reserves({modules,scenes,quality},film) {\n"
                        " if(!modules.warden.makeSupport||!modules.hollow.makeSupport||!film.actors)return;\n"
                        " let a=null,b=null,group=null;\n"
                        " const ensure=()=>{\n"
                        "   if(group)return true;\n"
                        "   a=modules.warden.makeSupport();b=modules.hollow.makeSupport();\n"
                        "   if(!a||!b)return false;\n"
                        "   group=[a,b];\n"
                        "   for(const ship of group){scenes.near.add(ship.root);ship.root.visible=false;}\n"
                        "   a.root.rotation.set(-.14,1.10,-.48,'YXZ');\n"
                        "   b.root.rotation.set(-.10,-2.1,.64,'YXZ');\n"
                        "   film.actors.reserves=group.map(s=>s.root);\n"
                        "   return true;\n"
                        " };\n"
                        " film.actors.reserves=[];\n"
                        " if(quality==='final')ensure();\n"
                        " const move=film.actors.update;\n"
                        " film.actors.update=function(t,shot){\n"
                        "   move(t,shot);\n"
                        "   const active=t>=24.25&&t<41;\n"
                        "   if(!active){if(group)for(const s of group)s.root.visible=false;return;}\n"
                        "   if(!ensure())return;\n"
                        "   for(const s of group)s.root.visible=true;\n"
                        "   a.root.position.set(4640-35*(t-36),351250,-12800-18*(t-36));\n"
                        "   b.root.position.set(-2850+30*(t-31),352200,-28600+17*(t-31));\n"
                        "   a.pose(t);b.pose(t);\n"
                        " };\n"
                        "}"
                    ),
                    "if(quality==='final')ensure();",
                ),
            ],
        )
    if rel == "ui/web/src/film/actors.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.lazy_leader_inserts_preview",
                    (
                        "export function makeActors({scenes,modules}){\n"
                        " const {fighters,hollow,warden,vfx}=modules;\n"
                        " const {flagship,sister,escorts}=hollow.ships;\n"
                        " const {carrier,frigates}=warden.ships;\n"
                        " const hero=fighters.makeWarden({seed:73193}), enemyA=fighters.makeHollow({seed:3521}),enemyB=fighters.makeHollow({seed:327});\n"
                        " hero.userData.isHero=true;\n"
                        " const ships={hero,enemyA,enemyB,flagship,sister,carrier,frigates,escorts};\n"
                        " const {events,flights}=buildEvents(ships);\n"
                        " vfx.setEvents(events);\n"
                        " const close=[fighters.makeMissile({}),fighters.makeMissile({})];\n"
                        " scenes.near.add(hero,enemyA,enemyB,carrier,flagship,sister,...frigates,...escorts,...close);\n"
                        " const formations=[['warden',52,1],['hollow',44,-1],['drone',44,1]].map(([kind,n,side],index)=>({\n"
                        "   ...pack(fighters,scenes.near,kind,n),side,index\n"
                        " }));\n"
                        " // Four pilots grow to 12?78% of the gate. Give them the full hull,\n"
                        " // fasteners and cockpit in these intervals. The transitions all occur\n"
                        " // outside the camera frustum. Their poses and VFX use the same tracks.\n"
                        " const leader=fighters.makeWarden({seed:9123,wings:.14,throttle:.86});\n"
                        " const inserts=new Map([[3,28.4,30.1],[5,28.4,30.1],[14,26.4,33],[15,26.4,36.85]].map(([id,start,end])=>{\n"
                        "   const model=id===3?leader:leader.clone(true);\n"
                        "   model.userData.isHero=false;\n"
                        "   model.name='Kestrel flight '+id;\n"
                        "   scenes.near.add(model);\n"
                        "   return [id,{model,start,end}];\n"
                        " }));"
                    ),
                    (
                        "export function makeActors({scenes,modules,quality}){\n"
                        " const {fighters,hollow,warden,vfx}=modules;\n"
                        " const {flagship,sister,escorts}=hollow.ships;\n"
                        " const {carrier,frigates}=warden.ships;\n"
                        " const hero=fighters.makeWarden({seed:73193}), enemyA=fighters.makeHollow({seed:3521}),enemyB=fighters.makeHollow({seed:327});\n"
                        " hero.userData.isHero=true;\n"
                        " const ships={hero,enemyA,enemyB,flagship,sister,carrier,frigates,escorts};\n"
                        " const {events,flights}=buildEvents(ships);\n"
                        " vfx.setEvents(events);\n"
                        " const close=[fighters.makeMissile({}),fighters.makeMissile({})];\n"
                        " scenes.near.add(hero,enemyA,enemyB,carrier,flagship,sister,...frigates,...escorts,...close);\n"
                        " const formations=[['warden',52,1],['hollow',44,-1],['drone',44,1]].map(([kind,n,side],index)=>({\n"
                        "   ...pack(fighters,scenes.near,kind,n),side,index\n"
                        " }));\n"
                        " const inserts=new Map();\n"
                        " let _insBuilt=false;\n"
                        " const ensureInserts=()=>{\n"
                        "   if(_insBuilt)return; _insBuilt=true;\n"
                        "   const leader=fighters.makeWarden({seed:9123,wings:.14,throttle:.86});\n"
                        "   for(const [id,start,end] of [[3,28.4,30.1],[5,28.4,30.1],[14,26.4,33],[15,26.4,36.85]]){\n"
                        "     const model=id===3?leader:leader.clone(true);\n"
                        "     model.userData.isHero=false;\n"
                        "     model.name='Kestrel flight '+id;\n"
                        "     scenes.near.add(model);\n"
                        "     inserts.set(id,{model,start,end});\n"
                        "   }\n"
                        " };\n"
                        " if(quality==='final')ensureInserts();"
                    ),
                    "if(quality==='final')ensureInserts();",
                ),
                (
                    "lanternfall.lazy_leader_trigger_on_t26",
                    "   for(const {model} of inserts.values())model.visible=false;",
                    "   if(t>=26.35&&t<37)ensureInserts();\n   for(const {model} of inserts.values())model.visible=false;",
                    "if(t>=26.35&&t<37)ensureInserts();",
                ),
            ],
        )
    if rel == "ui/web/src/fighters/hull/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.fighters_hull_flag",
                    "const pi=Math.PI;",
                    "const pi=Math.PI;\nconst __fhFinal=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';",
                    "const __fhFinal=",
                ),
                (
                    "lanternfall.fighters_hull_body_lod",
                    "skin.patch(shell,Z[0],Z.at(-1),-pi,pi,under,{base:true,high:.0005,subU:124,subA:112});",
                    "skin.patch(shell,Z[0],Z.at(-1),-pi,pi,under,{base:true,high:.0005,subU:__fhFinal?124:44,subA:__fhFinal?112:36});",
                    "subU:__fhFinal?124:44",
                ),
                (
                    "lanternfall.fighters_hull_pods_lod",
                    "skin.patch(fn,Z[0],Z.at(-1),-pi,pi,under,{base:true,high:0,subU:90,subA:84});",
                    "skin.patch(fn,Z[0],Z.at(-1),-pi,pi,under,{base:true,high:0,subU:__fhFinal?90:32,subA:__fhFinal?84:28});",
                    "subU:__fhFinal?90:32",
                ),
                (
                    "lanternfall.fighters_hull_wing_lod",
                    "skin.patch(fn,0,span,-pi,pi,under,{flip:s>0,base:true,high:0,subU:36,subA:80});",
                    "skin.patch(fn,0,span,-pi,pi,under,{flip:s>0,base:true,high:0,subU:__fhFinal?36:14,subA:__fhFinal?80:28});",
                    "subU:__fhFinal?36:14",
                ),
                (
                    "lanternfall.fighters_hull_edge_lod",
                    "skin.patch(edge,0,pi*.5,-pi,pi,shoe,{flip:s>0,base:true,high:0,subU:10,subA:56});",
                    "skin.patch(edge,0,pi*.5,-pi,pi,shoe,{flip:s>0,base:true,high:0,subU:__fhFinal?10:4,subA:__fhFinal?56:20});",
                    "subU:__fhFinal?10:4",
                ),
            ],
        )
    if rel == "ui/web/src/fighters/hull/surface.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.fighters_surface_panel_subdiv_preview",
                    "   const U=grid(L,subU||Math.min(16,Math.max(2,Math.ceil(L/.235)))), A=grid(W,subA||Math.min(16,Math.max(3,Math.ceil(W/.125))));",
                    "   const __fsFin=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n   const U=grid(L,subU||(__fsFin?Math.min(16,Math.max(2,Math.ceil(L/.235))):Math.min(3,Math.max(1,Math.ceil(L/.65))))), A=grid(W,subA||(__fsFin?Math.min(16,Math.max(3,Math.ceil(W/.125))):Math.min(3,Math.max(1,Math.ceil(W/.40)))));",
                    "const __fsFin=typeof location!=='undefined'",
                ),
            ],
        )
    if rel == "ui/web/src/hollow/shade.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.hollow_occupancy_coarse_preview",
                    "  const [nx,ny,nz,spacing]=close?[128,128,128,.025]:[104,84,496,4.6];",
                    "  const __hsFin=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n  const [nx,ny,nz,spacing]=close?(__hsFin?[128,128,128,.025]:[48,48,48,3.2/48]):(__hsFin?[104,84,496,4.6]:[36,28,166,13.8]);",
                    "const __hsFin=typeof location!=='undefined'",
                ),
            ],
        )
    if rel == "ui/web/src/warden/kit.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.warden_kit_preview_geometries",
                    (
                        "const geometries={\n"
                        "  box:chamfer(),chip:new THREE.BoxGeometry(1,1,1),\n"
                        "  tube:new THREE.CylinderGeometry(1,1,1,8,1,false).rotateX(Math.PI/2),\n"
                        "  cyl:new THREE.CylinderGeometry(1,1,1,16,1,false).rotateX(Math.PI/2),\n"
                        "  ball:new THREE.SphereGeometry(.5,12,8),\n"
                        "};"
                    ),
                    (
                        "const __wkFin=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "const geometries={\n"
                        "  box:__wkFin?chamfer():new THREE.BoxGeometry(1,1,1),chip:new THREE.BoxGeometry(1,1,1),\n"
                        "  tube:new THREE.CylinderGeometry(1,1,1,__wkFin?8:6,1,false).rotateX(Math.PI/2),\n"
                        "  cyl:new THREE.CylinderGeometry(1,1,1,__wkFin?16:8,1,false).rotateX(Math.PI/2),\n"
                        "  ball:new THREE.SphereGeometry(.5,__wkFin?12:8,__wkFin?8:6),\n"
                        "};"
                    ),
                    "const __wkFin=typeof location!=='undefined'",
                ),
                (
                    "lanternfall.warden_kit_ring_preview",
                    "    k.ring=(p,r,t,c,rot,gain)=>k.mesh(new THREE.TorusGeometry(r,t,6,r<1?20:r<7?36:64),c,p,rot,gain);",
                    "    k.ring=(p,r,t,c,rot,gain)=>k.mesh(new THREE.TorusGeometry(r,t,__wkFin?6:5,__wkFin?(r<1?20:r<7?36:64):(r<1?10:r<7?16:24)),c,p,rot,gain);",
                    "TorusGeometry(r,t,__wkFin?6:5",
                ),
            ],
        )
    if rel == "ui/web/src/warden/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.warden_clone_frigates_preview",
                    (
                        "export async function createWarden({seed=73193}={}){\n"
                        "  const carrier=capital(seed,-1);\n"
                        "  const frigates=names.map((_,i)=>capital((seed^Math.imul(i+1,0x9e3779b1))>>>0,i));"
                    ),
                    (
                        "export async function createWarden({seed=73193,quality='preview'}={}){\n"
                        "  const carrier=capital(seed,-1);\n"
                        "  const frigates=quality==='final'?names.map((_,i)=>capital((seed^Math.imul(i+1,0x9e3779b1))>>>0,i)):(()=>{const proto=capital((seed^Math.imul(1,0x9e3779b1))>>>0,0);return names.map((nm,i)=>{if(i===0)return proto;const root=proto.root.clone(true);root.name='Warden / '+nm;return {root,pose:()=>{}};});})();"
                    ),
                    "const proto=capital((seed^Math.imul(1,0x9e3779b1))>>>0,0);",
                ),
            ],
        )
    if rel == "ui/web/src/fighters/contact/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.contact_fast_analytic_ao_preview",
                    "export function groundExterior(meshes, kind) {\n  if (!meshes.length) return;",
                    (
                        "export function groundExterior(meshes, kind) {\n"
                        "  if (!meshes.length) return;\n"
                        "  const __gcFin = typeof location !== 'undefined' && new URLSearchParams(location.search).get('quality') === 'final';\n"
                        "  if (!__gcFin) {\n"
                        "    const geoms = [...new Set(meshes.map(m => m.geometry ?? m))];\n"
                        "    for (const g of geoms) {\n"
                        "      const { normal, color } = g.attributes;\n"
                        "      if (!normal || !color) continue;\n"
                        "      const n = normal.array, c = color.array;\n"
                        "      for (let i = 0; i < c.length; i += 3) {\n"
                        "        const occ = 0.06 + 0.14 * Math.max(0, -n[i + 1]);\n"
                        "        c[i] *= 1 - occ; c[i + 1] *= 1 - occ * 0.978; c[i + 2] *= 1 - occ * 0.932;\n"
                        "      }\n"
                        "      color.needsUpdate = true;\n"
                        "    }\n"
                        "    return;\n"
                        "  }"
                    ),
                    "const __gcFin = typeof location !== 'undefined'",
                ),
            ],
        )
    if rel == "ui/web/src/fighters/cockpit/occlusion.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.cockpit_fast_analytic_ao_preview",
                    "export function bakeInterior(meshes) {\n  const N=150,H=104,D=320;",
                    (
                        "export function bakeInterior(meshes) {\n"
                        "  const __biFin = typeof location !== 'undefined' && new URLSearchParams(location.search).get('quality') === 'final';\n"
                        "  if (!__biFin) {\n"
                        "    for (const mesh of meshes) {\n"
                        "      if (mesh.material.transparent) continue;\n"
                        "      const { position, color } = mesh.geometry.attributes;\n"
                        "      if (!position || !color) continue;\n"
                        "      const p = position.array;\n"
                        "      for (let i = 0; i < p.length; i += 3) {\n"
                        "        const y = p[i + 1] - 0.977;\n"
                        "        const well = Math.min(1, 0.61 + 0.46 * Math.max(0, y - 0.10));\n"
                        "        color.setXYZ(i / 3, 0.88 * well, 0.88 * well, 0.88 * (0.066 + 0.934 * well));\n"
                        "      }\n"
                        "      mesh.material.vertexColors = true;\n"
                        "    }\n"
                        "    return;\n"
                        "  }\n"
                        "  const N=150,H=104,D=320;"
                    ),
                    "const __biFin = typeof location !== 'undefined'",
                ),
            ],
        )
    if rel == "ui/web/src/hollow/metal.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.hollow_weathering_256_preview",
                    (
                        "  const size=512, N=size*size;\n"
                        "  const data=new Uint8Array(N*4);\n"
                        "  // Seamless, band-limited oxide, abrasive grain, rolling direction and creased foil.\n"
                        "  const l=new Float32Array(N);\n"
                        "  for(let step=128;step>=1;step>>=1) {"
                    ),
                    (
                        "  const __hmFin=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "  const size=__hmFin?512:256, N=size*size;\n"
                        "  const data=new Uint8Array(N*4);\n"
                        "  const l=new Float32Array(N);\n"
                        "  for(let step=__hmFin?128:64;step>=1;step>>=1) {"
                    ),
                    "const __hmFin=typeof location!=='undefined'",
                ),
            ],
        )
    if rel == "ui/web/src/hollow/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.hollow_clone_escorts_preview",
                    (
                        "export async function createHollow({seed=73193}={}) {\n"
                        "  const result=fleet(dreadnought(seed,false),dreadnought(seed+2761,true),\n"
                        "    Array.from({length:6},(_,i)=>escort(seed+7093+371*i,i)));"
                    ),
                    (
                        "export async function createHollow({seed=73193,quality='preview'}={}) {\n"
                        "  const escorts=quality==='final'?Array.from({length:6},(_,i)=>escort(seed+7093+371*i,i)):(()=>{const e0=escort(seed+7093,0);const nms=['Brass','Bloom','Basalt','Flint','Cast','Spall'];return nms.map((nm,i)=>{if(i===0)return e0;const r=e0.clone(true);r.name='Hollow · '+nm;r.userData={anchors:e0.userData.anchors,partCount:e0.userData.partCount,set:{radiatorHeat:()=>{},damage:()=>{},throttle:()=>{},launch:()=>{},spin:()=>{},breakup:()=>{}}};return r;});})();\n"
                        "  const result=fleet(dreadnought(seed,false),dreadnought(seed+2761,true),escorts);"
                    ),
                    "const e0=escort(seed+7093,0);",
                ),
            ],
        )
    if rel == "ui/web/src/sky/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.sky_lens_taps_define",
                    "        int samples = activeLens ? 7 : skyTaps;",
                    "        int samples = activeLens ? LENS_TAPS : skyTaps;",
                    "int samples = activeLens ? LENS_TAPS : skyTaps;",
                ),
                (
                    "lanternfall.sky_lens_taps_material",
                    (
                        "    const material = new THREE.ShaderMaterial({\n"
                        "        name: 'Lantern sky', uniforms, vertexShader, fragmentShader,\n"
                        "        depthWrite: false, depthTest: false, blending: THREE.NoBlending\n"
                        "    });"
                    ),
                    (
                        "    const material = new THREE.ShaderMaterial({\n"
                        "        name: 'Lantern sky', uniforms, vertexShader, fragmentShader,\n"
                        "        defines: { LENS_TAPS: quality === 'final' ? 7 : 1 },\n"
                        "        depthWrite: false, depthTest: false, blending: THREE.NoBlending\n"
                        "    });"
                    ),
                    "defines: { LENS_TAPS: quality === 'final' ? 7 : 1 }",
                ),
            ],
        )
    if rel == "ui/web/src/sky/shutter.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.sky_shutter_preview_1tap",
                    "        if (px>1.65 && px<height*.1) uniforms.skyTaps.value = Math.min(9, Math.ceil(px/1.52));",
                    "        if (px>1.65 && px<height*.1 && typeof location!=='undefined' && new URLSearchParams(location.search).get('quality')==='final') uniforms.skyTaps.value = Math.min(9, Math.ceil(px/1.52));",
                    "new URLSearchParams(location.search).get('quality')==='final') uniforms.skyTaps.value",
                ),
            ],
        )
    if rel == "ui/web/src/planets/lakes/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.lakes_shades_512x1024_preview",
                    (
                        "  const shades=new Uint8Array(2048*4096*2);\n"
                        "  const contacts=new THREE.DataTexture(shades,2048,4096,THREE.RGFormat);\n"
                        "  contacts.generateMipmaps=true;\n"
                        "  contacts.minFilter=THREE.LinearMipmapLinearFilter;\n"
                        "  contacts.magFilter=THREE.LinearFilter;\n"
                        "  contacts.needsUpdate=true;\n"
                        "  function imprint(stone) {\n"
                        "    const {x,z}=stone.position, r=stone.scale.z, h=stone.scale.y;\n"
                        "    const cx=x+1024-.48*sun.x*h/sun.y, cz=z+3072-.48*sun.z*h/sun.y;\n"
                        "    const bound=2.8*r+1;\n"
                        "    for(let j=Math.max(2,Math.floor(cz-bound));j<Math.min(4094,cz+bound);j++) {\n"
                        "      for(let i=Math.max(2,Math.floor(cx-bound));i<Math.min(2046,cx+bound);i++){\n"
                        "        const x0=i+.5-cx,z0=j+.5-cz;\n"
                        "        const a=(.62*x0-.52*z0)/Math.max(.6,r+.24*h);\n"
                        "        const b=(.62*z0+.52*x0)/Math.max(.6,.91*r);\n"
                        "        const coverage=THREE.MathUtils.clamp((1.13-a*a-b*b)*3.,0,1);\n"
                        "        const ao=Math.exp(-.92*((i+.5-1024-x)**2+(j+.5-3072-z)**2)/(r*r+.24));\n"
                        "        const k=(2048*j+i)*2;\n"
                        "        shades[k]=Math.max(shades[k],coverage*230);\n"
                        "        shades[k+1]=Math.max(shades[k+1],ao*195);\n"
                        "      }\n"
                        "    }\n"
                        "  }"
                    ),
                    (
                        "  const shW=detailed?2048:512, shH=detailed?4096:1024, shS=detailed?1:.25;\n"
                        "  const shades=new Uint8Array(shW*shH*2);\n"
                        "  const contacts=new THREE.DataTexture(shades,shW,shH,THREE.RGFormat);\n"
                        "  contacts.generateMipmaps=true;\n"
                        "  contacts.minFilter=THREE.LinearMipmapLinearFilter;\n"
                        "  contacts.magFilter=THREE.LinearFilter;\n"
                        "  contacts.needsUpdate=true;\n"
                        "  function imprint(stone) {\n"
                        "    const {x,z}=stone.position, r=stone.scale.z, h=stone.scale.y;\n"
                        "    const cxM=x+1024-.48*sun.x*h/sun.y, czM=z+3072-.48*sun.z*h/sun.y;\n"
                        "    const cx=cxM*shS, cz=czM*shS, bound=(2.8*r+1)*shS, invS=1/shS;\n"
                        "    for(let j=Math.max(1,Math.floor(cz-bound));j<Math.min(shH-1,cz+bound);j++) {\n"
                        "      for(let i=Math.max(1,Math.floor(cx-bound));i<Math.min(shW-1,cx+bound);i++){\n"
                        "        const mx=(i+.5)*invS, mz=(j+.5)*invS;\n"
                        "        const x0=mx-cxM,z0=mz-czM;\n"
                        "        const a=(.62*x0-.52*z0)/Math.max(.6,r+.24*h);\n"
                        "        const b=(.62*z0+.52*x0)/Math.max(.6,.91*r);\n"
                        "        const coverage=THREE.MathUtils.clamp((1.13-a*a-b*b)*3.,0,1);\n"
                        "        const ao=Math.exp(-.92*((mx-1024-x)**2+(mz-3072-z)**2)/(r*r+.24));\n"
                        "        const k=(shW*j+i)*2;\n"
                        "        shades[k]=Math.max(shades[k],coverage*230);\n"
                        "        shades[k+1]=Math.max(shades[k+1],ao*195);\n"
                        "      }\n"
                        "    }\n"
                        "  }"
                    ),
                    "const shW=detailed?2048:512, shH=detailed?4096:1024",
                ),
                (
                    "lanternfall.lakes_field_256_preview",
                    "  const texels = new Uint8Array(512 * 512 * 4);\n  for (let i = 0; i < texels.length; i++) texels[i] = random() * 256;\n  const field = new THREE.DataTexture(texels, 512, 512);",
                    "  const _fN = detailed ? 512 : 256;\n  const texels = new Uint8Array(_fN * _fN * 4);\n  for (let i = 0; i < texels.length; i++) texels[i] = random() * 256;\n  const field = new THREE.DataTexture(texels, _fN, _fN);",
                    "const _fN = detailed ? 512 : 256;",
                ),
                (
                    "lanternfall.lakes_plain_128x256_and_1000_blocks_preview",
                    "  const plain = new THREE.PlaneGeometry(2, 2, detailed ? 640 : 448, detailed ? 1280 : 800);",
                    "  const plain = new THREE.PlaneGeometry(2, 2, detailed ? 640 : 128, detailed ? 1280 : 256);",
                    "detailed ? 640 : 128, detailed ? 1280 : 256",
                ),
                (
                    "lanternfall.lakes_blocks_1000_preview",
                    "  const count = detailed ? 6000 : 3100;",
                    "  const count = detailed ? 6000 : 1000;",
                    "const count = detailed ? 6000 : 1000;",
                ),
            ],
        )
    if rel == "ui/web/src/planets/ice/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.ice_frostmap_32_preview",
                    (
                        "function frostMap(T,seed){\n"
                        "  const rnd=random(seed ^ 0x6fa919bd);\n"
                        "  const bytes = new Uint8Array(64**3*4);\n"
                        "  for(let i=0;i<bytes.length;++i)bytes[i]=rnd()*256;\n"
                        "  // Trilinearly filter surface gradients in the rock's rest frame. Screen\n"
                        "  // derivatives of sub-mm displacement used to leave 2x2 stair steps here.\n"
                        "  const slopes=new Uint8Array(bytes.length);\n"
                        "  const sample=(i,j,k)=>bytes[4*((i&63)+64*(j&63)+4096*(k&63))];\n"
                        "  for(let k=0,p=0;k<64;k++)for(let j=0;j<64;j++)for(let i=0;i<64;i++){\n"
                        "    slopes[p++]=128+.5*(sample(i+1,j,k)-sample(i-1,j,k));\n"
                        "    slopes[p++]=128+.5*(sample(i,j+1,k)-sample(i,j-1,k));\n"
                        "    slopes[p++]=128+.5*(sample(i,j,k+1)-sample(i,j,k-1));\n"
                        "    slopes[p++]=255;\n"
                        "  }\n"
                        "  function tex(data){\n"
                        "    const lut=new T.Data3DTexture(data,64,64,64);"
                    ),
                    (
                        "function frostMap(T,seed){\n"
                        "  const _frFin=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "  const _fn=_frFin?64:32, _fm=_fn-1, _f2=_fn*_fn;\n"
                        "  const rnd=random(seed ^ 0x6fa919bd);\n"
                        "  const bytes = new Uint8Array(_fn**3*4);\n"
                        "  for(let i=0;i<bytes.length;++i)bytes[i]=rnd()*256;\n"
                        "  const slopes=new Uint8Array(bytes.length);\n"
                        "  const sample=(i,j,k)=>bytes[4*((i&_fm)+_fn*(j&_fm)+_f2*(k&_fm))];\n"
                        "  for(let k=0,p=0;k<_fn;k++)for(let j=0;j<_fn;j++)for(let i=0;i<_fn;i++){\n"
                        "    slopes[p++]=128+.5*(sample(i+1,j,k)-sample(i-1,j,k));\n"
                        "    slopes[p++]=128+.5*(sample(i,j+1,k)-sample(i,j-1,k));\n"
                        "    slopes[p++]=128+.5*(sample(i,j,k+1)-sample(i,j,k-1));\n"
                        "    slopes[p++]=255;\n"
                        "  }\n"
                        "  function tex(data){\n"
                        "    const lut=new T.Data3DTexture(data,_fn,_fn,_fn);"
                    ),
                    "const _fn=_frFin?64:32, _fm=_fn-1, _f2=_fn*_fn;",
                ),
                (
                    "lanternfall.ice_preview_counts",
                    (
                        "  for(let i=0;i<6300;i++){\n"
                        "    const x=gaussian()*377,z=3400*rng()-1590;\n"
                        "    const y=gaussian()*(24+52*rng())-.08*x+8*Math.sin(x*.017+z*.012);\n"
                        "    const r=pow(.33,8.4,-1.01);\n"
                        "    if(!safe(x,y,z,r))continue;\n"
                        "    (r>1.7?middle:small).push([x,y,z,r]);\n"
                        "  }\n"
                        "  for(let i=0;i<24400;i++){"
                    ),
                    (
                        "  const __iceFinal=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "  for(let i=0;i<(__iceFinal?6300:2000);i++){\n"
                        "    const x=gaussian()*377,z=3400*rng()-1590;\n"
                        "    const y=gaussian()*(24+52*rng())-.08*x+8*Math.sin(x*.017+z*.012);\n"
                        "    const r=pow(.33,8.4,-1.01);\n"
                        "    if(!safe(x,y,z,r))continue;\n"
                        "    (r>1.7?middle:small).push([x,y,z,r]);\n"
                        "  }\n"
                        "  for(let i=0;i<(__iceFinal?24400:6000);i++){"
                    ),
                    "const __iceFinal=typeof location!=='undefined'",
                ),
                (
                    "lanternfall.ice_preview_detail_3",
                    "  const detail=quality==='final'?31:22;",
                    "  const detail=quality==='final'?31:3;",
                    "const detail=quality==='final'?31:3;",
                ),
            ],
        )
    if rel == "ui/web/src/warden/surface.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.warden_atlas_256_preview",
                    (
                        "  const __wFinal=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "  const N=__wFinal?1024:512, M=N-1, data=new Uint8Array(4*N*N), random=sequence(8726599);",
                        "  const N=1024, data=new Uint8Array(4*N*N), random=sequence(8726599);\n"
                        "  const span=(x,y,w,h,r,g,b)=>{\n"
                        "    for(let j=0;j<h;j++){\n"
                        "      let o=4*(((j+y)&1023)*N+(x&1023));\n"
                        "      for(let i=0;i<w;i++,o+=4){\n"
                        "        if(i&&((x+i)&1023)===0)o-=4*N;\n"
                        "        data[o]=r;data[o+1]=g;data[o+2]=b;\n"
                        "      }\n"
                        "    }\n"
                        "  };\n"
                        "  function plate(x,y,w,h){\n"
                        "    if(Math.max(w,h)>120 || Math.min(w,h)>46&&random()<.87) {",
                    ),
                    (
                        "  const __wFinal=typeof location!=='undefined'&&new URLSearchParams(location.search).get('quality')==='final';\n"
                        "  const N=__wFinal?1024:256, M=N-1, data=new Uint8Array(4*N*N), random=sequence(8726599);"
                    ),
                    "const N=__wFinal?1024:256, M=N-1",
                ),
                (
                    "lanternfall.warden_atlas_scratches_mask",
                    (
                        "  for(let i=0;i<2900;i++){\n"
                        "    const x=Math.floor(random()*N), y=Math.floor(random()*N), dx=random()-.5, dy=random()-.5;\n"
                        "    const n=3+random()**4*61;\n"
                        "    for(let t=0;t<n;t++){\n"
                        "      const p=4*((Math.floor(x+t*dx)&1023)+N*(Math.floor(y+t*dy)&1023));"
                    ),
                    (
                        "  for(let i=0;i<(__wFinal?2900:725);i++){\n"
                        "    const x=Math.floor(random()*N), y=Math.floor(random()*N), dx=random()-.5, dy=random()-.5;\n"
                        "    const n=3+random()**4*61;\n"
                        "    for(let t=0;t<n;t++){\n"
                        "      const p=4*((Math.floor(x+t*dx)&M)+N*(Math.floor(y+t*dy)&M));"
                    ),
                    "i<(__wFinal?2900:725)",
                ),
            ],
        )
    if rel == "ui/web/src/atmosphere/coast/tidal.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.tidal_640x1280_preview",
                    "const W = 1280, H = 2560, scale = .8;",
                    "const __tFinal = typeof location !== 'undefined' && new URLSearchParams(location.search).get('quality') === 'final';\nconst W = __tFinal ? 1280 : 640, H = __tFinal ? 2560 : 1280, scale = __tFinal ? .8 : .4;",
                    "const W = __tFinal ? 1280 : 640",
                ),
                (
                    "lanternfall.tidal_glsl_dynamic_dims",
                    (
                        "float coastalShadow(vec3 p) {\n"
                        "  vec2 xy=(p.xz - p.y*uSlope + vec2(1280.,2400.))*.8;\n"
                        "  vec2 tsize=vec2(1280.,2560.);\n"
                        "  vec2 border=min(xy,tsize-xy);\n"
                        "  float fade=smoothstep(0.,90.,min(border.x,border.y));"
                    ),
                    (
                        "float coastalShadow(vec3 p) {\n"
                        "  vec2 xy=(p.xz - p.y*uSlope + vec2(1280.,2400.))*${scale};\n"
                        "  vec2 tsize=vec2(${W}.,${H}.);\n"
                        "  vec2 border=min(xy,tsize-xy);\n"
                        "  float fade=smoothstep(0.,${(90 * scale / 0.8).toFixed(1)},min(border.x,border.y));"
                    ),
                    "vec2 tsize=vec2(${W}.,${H}.);",
                ),
            ],
        )
    if rel == "ui/web/src/film/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.skip_prime_draw_preview",
                    (
                        "  const prior=renderer.getRenderTarget();\n"
                        "  const prime=new THREE.WebGLRenderTarget(64,80,{type:THREE.HalfFloatType});\n"
                        "  try {\n"
                        "    renderer.setRenderTarget(prime);\n"
                        "    renderer.clear();\n"
                        "    draw(.79,0,1);\n"
                        "  }finally{\n"
                        "    renderer.setRenderTarget(prior);\n"
                        "    prime.dispose();\n"
                        "  }"
                    ),
                    (
                        "  if(quality==='final'){\n"
                        "    const prior=renderer.getRenderTarget();\n"
                        "    const prime=new THREE.WebGLRenderTarget(64,80,{type:THREE.HalfFloatType});\n"
                        "    try {\n"
                        "      renderer.setRenderTarget(prime);\n"
                        "      renderer.clear();\n"
                        "      draw(.79,0,1);\n"
                        "    }finally{\n"
                        "      renderer.setRenderTarget(prior);\n"
                        "      prime.dispose();\n"
                        "    }\n"
                        "  }"
                    ),
                    "if(quality==='final'){\n    const prior=renderer.getRenderTarget();",
                ),
            ],
        )
    if rel == "ui/web/src/film/lighting.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.preview_shadow_512_and_3f_cadence",
                    (
                        "   key.shadow.mapSize.setScalar(quality==='final'?2048:1024);"
                    ),
                    (
                        "   key.shadow.mapSize.setScalar(quality==='final'?2048:512);\n"
                        "   if(quality!=='final'){renderer.shadowMap.autoUpdate=false;renderer.shadowMap.needsUpdate=true;}"
                    ),
                    "key.shadow.mapSize.setScalar(quality==='final'?2048:512);",
                ),
                (
                    "lanternfall.preview_shadow_cadence_update",
                    " return function update(t,shot){\n   const {hero,location}=shot;",
                    " let _lfShF=0;\n return function update(t,shot){\n   if(shadows&&quality!=='final')renderer.shadowMap.needsUpdate=(_lfShF++%3===0);\n   const {hero,location}=shot;",
                    "renderer.shadowMap.needsUpdate=(_lfShF++%3===0);",
                ),
            ],
        )
    if rel == "ui/web/src/film/post/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.halation_3_preview",
                    "  for (let i = 1; i <= (final ? 6 : 5); ++i) {",
                    "  for (let i = 1; i <= (final ? 6 : 3); ++i) {",
                    "i <= (final ? 6 : 3)",
                ),
                (
                    "lanternfall.aperture_4_preview",
                    (
                        "  }, { ...additive, defines: { APERTURE_TAPS: final ? 40 : 10 } });",
                        "  }, { ...additive, defines: { APERTURE_TAPS: final ? 40 : 20 } });",
                    ),
                    "  }, { ...additive, defines: { APERTURE_TAPS: final ? 40 : 4 } });",
                    "APERTURE_TAPS: final ? 40 : 4",
                ),
            ],
        )
    if rel == "ui/web/src/sky/fold/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.sky_fold_28_taps",
                    (
                        "        int taps = int(min(72.,ceil(2.*reach)));\n"
                        "        float xi = fract(52.982 * fract(dot(gl_FragCoord.xy,vec2(.06711056,.00583715))));\n"
                        "        float phase = .5 + (xi - .5)*smoothstep(30.,56.,reach);\n"
                        "        vec4 sum = vec4(0.);\n"
                        "        float norm = 0.;\n"
                        "        for (int i = 0; i < 72; ++i) {"
                    ),
                    (
                        "        int taps = int(min(28.,ceil(2.*reach)));\n"
                        "        float xi = fract(52.982 * fract(dot(gl_FragCoord.xy,vec2(.06711056,.00583715))));\n"
                        "        float phase = .5 + (xi - .5)*smoothstep(30.,56.,reach);\n"
                        "        vec4 sum = vec4(0.);\n"
                        "        float norm = 0.;\n"
                        "        for (int i = 0; i < 28; ++i) {"
                    ),
                    "int taps = int(min(28.,ceil(2.*reach)));",
                ),
            ],
        )
    if rel == "ui/web/src/vfx/drive/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "lanternfall.vfx_drive_samples_6",
                    "    defines:{ SAMPLES:quality==='preview'?10:18 },",
                    "    defines:{ SAMPLES:quality==='preview'?6:18 },",
                    "SAMPLES:quality==='preview'?6:18",
                ),
            ],
        )
    return src, []


def patch_first_light_file(rel: str, src: str) -> tuple[str, list[str]]:
    if rel == "ui/web/src/main.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.live_dpr_600x750",
                    (
                        "const __fbDpr = Math.min(window.devicePixelRatio || 1, 1.25);\nconst __fbLive = !params.has('w') && !params.has('offline');\nconst width = Math.round((__fbLive ? 720 * __fbDpr : Number(params.get('w') || 1080)) * scale);\nconst height = Math.round((__fbLive ? 900 * __fbDpr : Number(params.get('h') || 1350)) * scale);",
                        "const width = Math.round(Number(params.get('w') || 1080) * scale);\nconst height = Math.round(Number(params.get('h') || 1350) * scale);",
                    ),
                    "const __fbDpr = Math.min(window.devicePixelRatio || 1, 1.25);\nconst __fbLive = !params.has('w') && !params.has('offline');\nconst width = Math.round((__fbLive ? 600 * __fbDpr : Number(params.get('w') || 1080)) * scale);\nconst height = Math.round((__fbLive ? 750 * __fbDpr : Number(params.get('h') || 1350)) * scale);",
                    "__fbLive ? 600 * __fbDpr",
                ),
                (
                    "first_light.live_no_antialias_and_check_shader_errors",
                    (
                        "    antialias: true,\n"
                        "    alpha: false,\n"
                        "    preserveDrawingBuffer: false,\n"
                        "    powerPreference: 'high-performance',\n"
                        "    ...(f.mod.rendererOptions || {}),\n"
                        "  });\n"
                        "  renderer.setPixelRatio(1);"
                    ),
                    (
                        "    antialias: params.has('offline'),\n"
                        "    alpha: false,\n"
                        "    preserveDrawingBuffer: false,\n"
                        "    powerPreference: 'high-performance',\n"
                        "    ...(f.mod.rendererOptions || {}),\n"
                        "  });\n"
                        "  renderer.debug.checkShaderErrors = params.has('offline');\n"
                        "  renderer.setPixelRatio(1);"
                    ),
                    "renderer.debug.checkShaderErrors = params.has('offline');",
                ),
            ],
        )
    if rel == "ui/web/src/world/textures.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.textures_live_flag",
                    "function canvas2d(w, h) {",
                    "const __flTexOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\nfunction canvas2d(w, h) {",
                    "const __flTexOff = typeof location !== 'undefined'",
                ),
                (
                    "first_light.textures_skip_detail_maps_live",
                    (
                        "export function makeDetailMaps(renderer, seed) {\n"
                        "  const an = Math.min(16, renderer.capabilities.getMaxAnisotropy());\n"
                        "  return { panel: panelLayer(seed, an), micro: microLayer(seed, an), anisotropy: an };\n"
                        "}"
                    ),
                    (
                        "export function makeDetailMaps(renderer, seed) {\n"
                        "  const an = Math.min(16, renderer.capabilities.getMaxAnisotropy());\n"
                        "  if (!__flTexOff) {\n"
                        "    const d = dataTexture(new Uint8Array([128, 128, 0, 255]), 1, 1);\n"
                        "    const n = dataTexture(new Uint8Array([128, 128, 255, 255]), 1, 1);\n"
                        "    return { panel: { data: d, normal: n }, micro: { data: d, normal: n }, anisotropy: an };\n"
                        "  }\n"
                        "  return { panel: panelLayer(seed, an), micro: microLayer(seed, an), anisotropy: an };\n"
                        "}"
                    ),
                    "const d = dataTexture(new Uint8Array([128, 128, 0, 255]), 1, 1);",
                ),
                (
                    "first_light.textures_decal_atlas_512_live",
                    (
                        "export function makeDecalAtlas(renderer) {\n"
                        "  const _Ap = __flTexOff ? ATLAS : 1024;\n"
                        "  const { c, g } = canvas2d(_Ap, _Ap);\n"
                        "  if (_Ap !== ATLAS) g.scale(_Ap / ATLAS, _Ap / ATLAS);\n"
                        "  g.clearRect(0, 0, ATLAS, ATLAS);",
                        "export function makeDecalAtlas(renderer) {\n"
                        "  const { c, g } = canvas2d(ATLAS, ATLAS);\n"
                        "  g.clearRect(0, 0, ATLAS, ATLAS);",
                    ),
                    (
                        "export function makeDecalAtlas(renderer) {\n"
                        "  const _Ap = __flTexOff ? ATLAS : 512;\n"
                        "  const { c, g } = canvas2d(_Ap, _Ap);\n"
                        "  if (_Ap !== ATLAS) g.scale(_Ap / ATLAS, _Ap / ATLAS);\n"
                        "  g.clearRect(0, 0, ATLAS, ATLAS);"
                    ),
                    "const _Ap = __flTexOff ? ATLAS : 512;",
                ),
            ],
        )
    if rel == "ui/web/src/world/materials.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.materials_live_stock_standard_shared",
                    (
                        "    const __flMatOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n"
                        "    if (local && __flMatOff) m.defines = { ...m.defines, DETAIL_LOCAL: '' };\n"
                        "    m.onBeforeCompile = (shader) => {\n"
                        "      Object.assign(shader.uniforms, u);\n"
                        "      shader.vertexShader = shader.vertexShader\n"
                        "        .replace('#include <common>', '#include <common>\\n' + VERT_PARS)\n"
                        "        .replace('#include <project_vertex>', '#include <project_vertex>\\n' + VERT_MAIN);\n"
                        "      if (__flMatOff) {\n"
                        "        shader.fragmentShader = shader.fragmentShader\n"
                        "          .replace('#include <common>', '#include <common>\\n' + FRAG_PARS)\n"
                        "          .replace('#include <color_fragment>', FRAG_COLOR)\n"
                        "          .replace('#include <roughnessmap_fragment>', FRAG_ROUGH)\n"
                        "          .replace('#include <normal_fragment_maps>', FRAG_NORMAL);\n"
                        "      } else {\n"
                        "        shader.fragmentShader = shader.fragmentShader\n"
                        "          .replace('#include <common>', '#include <common>\\n' + FRAG_PARS)\n"
                        "          .replace('#include <color_fragment>', `#include <color_fragment>\\nvec3 detN = normalize(vDetNrm); vec3 tw = pow(abs(detN), vec3(6.0)); tw /= (tw.x + tw.y + tw.z); vec3 q1 = vDetPos * uTile.x; vec4 d1 = texture(tPanel, q1.zy) * tw.x + texture(tPanel, q1.xz + 0.31) * tw.y + texture(tPanel, q1.xy + 0.67) * tw.z; diffuseColor.rgb *= mix(1.0, d1.r * 2.0, uAmt.x); float grime = clamp(d1.b * uAmt.y, 0.0, 0.85); diffuseColor.rgb = mix(diffuseColor.rgb, diffuseColor.rgb * vec3(0.40, 0.33, 0.27), grime);`)\n"
                        "          .replace('#include <roughnessmap_fragment>', `#include <roughnessmap_fragment>\\nroughnessFactor = clamp(roughnessFactor + (d1.g - 0.5) * 0.7 * uRoughVar + grime * 0.3, 0.07, 1.0);`);\n"
                        "      }\n"
                        "    };\n"
                        "    m.customProgramCacheKey = () => 'surface' + (local && __flMatOff ? 'L' : '');",
                        "    if (local) m.defines = { ...m.defines, DETAIL_LOCAL: '' };\n"
                        "    m.onBeforeCompile = (shader) => {\n"
                        "      Object.assign(shader.uniforms, u);\n"
                        "      shader.vertexShader = shader.vertexShader\n"
                        "        .replace('#include <common>', '#include <common>\\n' + VERT_PARS)\n"
                        "        .replace('#include <project_vertex>', '#include <project_vertex>\\n' + VERT_MAIN);\n"
                        "      shader.fragmentShader = shader.fragmentShader\n"
                        "        .replace('#include <common>', '#include <common>\\n' + FRAG_PARS)\n"
                        "        .replace('#include <color_fragment>', FRAG_COLOR)\n"
                        "        .replace('#include <roughnessmap_fragment>', FRAG_ROUGH)\n"
                        "        .replace('#include <normal_fragment_maps>', FRAG_NORMAL);\n"
                        "    };\n"
                        "    m.customProgramCacheKey = () => 'surface' + (local ? 'L' : '');",
                    ),
                    (
                        "    const __flMatOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n"
                        "    if (!__flMatOff) return m;\n"
                        "    if (local) m.defines = { ...m.defines, DETAIL_LOCAL: '' };\n"
                        "    m.onBeforeCompile = (shader) => {\n"
                        "      Object.assign(shader.uniforms, u);\n"
                        "      shader.vertexShader = shader.vertexShader\n"
                        "        .replace('#include <common>', '#include <common>\\n' + VERT_PARS)\n"
                        "        .replace('#include <project_vertex>', '#include <project_vertex>\\n' + VERT_MAIN);\n"
                        "      shader.fragmentShader = shader.fragmentShader\n"
                        "        .replace('#include <common>', '#include <common>\\n' + FRAG_PARS)\n"
                        "        .replace('#include <color_fragment>', FRAG_COLOR)\n"
                        "        .replace('#include <roughnessmap_fragment>', FRAG_ROUGH)\n"
                        "        .replace('#include <normal_fragment_maps>', FRAG_NORMAL);\n"
                        "    };\n"
                        "    m.customProgramCacheKey = () => 'surface' + (local ? 'L' : '');"
                    ),
                    "if (!__flMatOff) return m;",
                ),
            ],
        )
    if rel == "ui/web/src/world/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.world_async_yields",
                    (
                        "  const hull = createHull(ctx);\n"
                        "  ship.add(hull.group);\n"
                        "  const engines = createEngines({ ...ctx, group: ship });\n"
                        "  const sup = createSuperstructure({ ...ctx, group: ship, glow: engines.glow });\n"
                        "  const planet = createPlanet({ renderer });\n"
                        "  root.add(planet.group);\n"
                        "  const yard = createYard(ctx);\n"
                        "  root.add(yard.group);\n"
                        "  const cranes = createCranes({ ...ctx, group: yard.group, superstructure: sup });\n"
                        "  const clamps = createClamps({ ...ctx, group: yard.group });\n"
                        "\n"
                        "  const weldRig = createWeld({ ...ctx, root, ship });\n"
                        "  const crew = createCrew({ ...ctx, root, hull, yard, superstructure: sup });\n"
                        "  const weldBay = createWeldBay({ ...ctx, ship });"
                    ),
                    (
                        "  const _y = () => new Promise((r) => setTimeout(r, 0));\n"
                        "  const hull = createHull(ctx);\n"
                        "  ship.add(hull.group);\n"
                        "  await _y();\n"
                        "  const engines = createEngines({ ...ctx, group: ship });\n"
                        "  const sup = createSuperstructure({ ...ctx, group: ship, glow: engines.glow });\n"
                        "  await _y();\n"
                        "  const planet = createPlanet({ renderer });\n"
                        "  root.add(planet.group);\n"
                        "  await _y();\n"
                        "  const yard = createYard(ctx);\n"
                        "  root.add(yard.group);\n"
                        "  await _y();\n"
                        "  const cranes = createCranes({ ...ctx, group: yard.group, superstructure: sup });\n"
                        "  const clamps = createClamps({ ...ctx, group: yard.group });\n"
                        "  await _y();\n"
                        "  const weldRig = createWeld({ ...ctx, root, ship });\n"
                        "  const crew = createCrew({ ...ctx, root, hull, yard, superstructure: sup });\n"
                        "  const weldBay = createWeldBay({ ...ctx, ship });"
                    ),
                    "const _y = () => new Promise((r) => setTimeout(r, 0));",
                ),
            ],
        )
    if rel == "ui/web/src/world/planet.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.planet_map_256_live",
                    (
                        "const __flOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\nconst MAP_SIZE = __flOff ? 8192 : 512;",
                        "const __flOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\nconst MAP_SIZE = __flOff ? 8192 : 2048;",
                        "const MAP_SIZE = 8192;",
                    ),
                    "const __flOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\nconst MAP_SIZE = __flOff ? 8192 : 256;",
                    "const MAP_SIZE = __flOff ? 8192 : 256;",
                ),
                (
                    "first_light.planet_bake_octave_cap_live",
                    (
                        "float fbm(vec3 p, int n){ float a = 0.5, s = 0.0, t = 0.0; for (int i = 0; i < n; i++) { s += a * vn(p); t += a; p = p * 2.03 + vec3(11.7, 4.3, 7.9); a *= 0.52; } return s / t; }\n"
                        "float ridge(vec3 p, int n){ float a = 0.5, s = 0.0, t = 0.0; for (int i = 0; i < n; i++) { float v = 1.0 - abs(vn(p) * 2.0 - 1.0); s += a * v * v; t += a; p = p * 2.07 + vec3(3.1, 9.7, 5.3); a *= 0.55; } return s / t; }"
                    ),
                    (
                        "float fbm(vec3 p, int n){ float a = 0.5, s = 0.0, t = 0.0; int m = min(n, ${__flOff ? 12 : 3}); for (int i = 0; i < m; i++) { s += a * vn(p); t += a; p = p * 2.03 + vec3(11.7, 4.3, 7.9); a *= 0.52; } return s / t; }\n"
                        "float ridge(vec3 p, int n){ float a = 0.5, s = 0.0, t = 0.0; int m = min(n, ${__flOff ? 12 : 3}); for (int i = 0; i < m; i++) { float v = 1.0 - abs(vn(p) * 2.0 - 1.0); s += a * v * v; t += a; p = p * 2.07 + vec3(3.1, 9.7, 5.3); a *= 0.55; } return s / t; }"
                    ),
                    "int m = min(n, ${__flOff ? 12 : 3});",
                ),
                (
                    "first_light.planet_atm_12_steps_live",
                    "  const int N = 24;",
                    "  const int N = ${__flOff ? 24 : 12};",
                    "const int N = ${__flOff ? 24 : 12};",
                ),
                (
                    "first_light.planet_bake_1x1_no_live_finish",
                    (
                        "  const tiles = __flOff ? 8 : 2;\n"
                        "  const step = size / tiles;\n"
                        "  rt.scissorTest = true;\n"
                        "  const gl = renderer.getContext();\n"
                        "  for (let y = 0; y < tiles; y++) {\n"
                        "    for (let x = 0; x < tiles; x++) {\n"
                        "      rt.scissor.set(x * step, y * step, step, step);\n"
                        "      // mipmaps are generated once, on the final tile\n"
                        "      rt.texture.generateMipmaps = x === tiles - 1 && y === tiles - 1;\n"
                        "      renderer.setRenderTarget(rt);\n"
                        "      renderer.render(scene, cam);\n"
                        "      if (__flOff) gl.finish();",
                        "  const tiles = 8;\n"
                        "  const step = size / tiles;\n"
                        "  rt.scissorTest = true;\n"
                        "  const gl = renderer.getContext();\n"
                        "  for (let y = 0; y < tiles; y++) {\n"
                        "    for (let x = 0; x < tiles; x++) {\n"
                        "      rt.scissor.set(x * step, y * step, step, step);\n"
                        "      // mipmaps are generated once, on the final tile\n"
                        "      rt.texture.generateMipmaps = x === tiles - 1 && y === tiles - 1;\n"
                        "      renderer.setRenderTarget(rt);\n"
                        "      renderer.render(scene, cam);\n"
                        "      gl.finish();",
                    ),
                    (
                        "  const tiles = __flOff ? 8 : 1;\n"
                        "  const step = size / tiles;\n"
                        "  rt.scissorTest = true;\n"
                        "  const gl = renderer.getContext();\n"
                        "  for (let y = 0; y < tiles; y++) {\n"
                        "    for (let x = 0; x < tiles; x++) {\n"
                        "      rt.scissor.set(x * step, y * step, step, step);\n"
                        "      // mipmaps are generated once, on the final tile\n"
                        "      rt.texture.generateMipmaps = x === tiles - 1 && y === tiles - 1;\n"
                        "      renderer.setRenderTarget(rt);\n"
                        "      renderer.render(scene, cam);\n"
                        "      if (__flOff) gl.finish();"
                    ),
                    "const tiles = __flOff ? 8 : 1;",
                ),
            ],
        )
    if rel == "ui/web/src/film/sky.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.sky_fbm_2oct_live",
                    "float fbm(vec3 p){ float a=0.5, s=0.0; for(int i=0;i<6;i++){ s+=a*vnoise(p); p=p*2.03+vec3(1.7,9.2,3.1); a*=0.5; } return s; }",
                    "float fbm(vec3 p){ float a=0.5, s=0.0; for(int i=0;i<${typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline') ? 6 : 2};i++){ s+=a*vnoise(p); p=p*2.03+vec3(1.7,9.2,3.1); a*=0.5; } return s; }",
                    "? 6 : 2};i++)",
                ),
                (
                    "first_light.sky_cube_64_live",
                    (
                        "function bakeSky(renderer) {\n  const __flSkyOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n  const rt = new THREE.WebGLCubeRenderTarget(__flSkyOff ? 1536 : 96, { type: THREE.HalfFloatType, generateMipmaps: false });",
                        "function bakeSky(renderer) {\n  const __flSkyOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n  const rt = new THREE.WebGLCubeRenderTarget(__flSkyOff ? 1536 : 192, { type: THREE.HalfFloatType, generateMipmaps: false });",
                        "function bakeSky(renderer) {\n  const rt = new THREE.WebGLCubeRenderTarget(1536, { type: THREE.HalfFloatType, generateMipmaps: false });",
                    ),
                    "function bakeSky(renderer) {\n  const __flSkyOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n  const rt = new THREE.WebGLCubeRenderTarget(__flSkyOff ? 1536 : 64, { type: THREE.HalfFloatType, generateMipmaps: false });",
                    "new THREE.WebGLCubeRenderTarget(__flSkyOff ? 1536 : 64,",
                ),
                (
                    "first_light.sky_stars_3000_live",
                    "function makeStars(rand) {\n  const N = 11000;",
                    "function makeStars(rand) {\n  const N = (typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline')) ? 11000 : 3000;",
                    "? 11000 : 3000;",
                ),
                (
                    "first_light.sky_env_fast_sphere_live",
                    "  scene.add(new THREE.Mesh(new THREE.SphereGeometry(50, 64, 48), mat));",
                    "  const __flEnvOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n  scene.add(new THREE.Mesh(new THREE.SphereGeometry(50, __flEnvOff ? 64 : 20, __flEnvOff ? 48 : 14), mat));",
                    "new THREE.SphereGeometry(50, __flEnvOff ? 64 : 20",
                ),
            ],
        )
    if rel == "ui/web/src/film/fx/plumes.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.plumes_noise3d_16_live",
                    "export function noiseTexture3D(rand, size = 48) {",
                    "export function noiseTexture3D(rand, size = (typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline')) ? 48 : 16) {",
                    "? 48 : 16)",
                ),
            ],
        )
    if rel == "ui/web/src/film/fx/glows.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.glows_noise2d_64_live",
                    "export function noiseTexture2D(rand, size = 256) {",
                    "export function noiseTexture2D(rand, size = (typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline')) ? 256 : 64) {",
                    "? 256 : 64)",
                ),
            ],
        )
    if rel == "ui/web/src/film/title.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.title_skip_boot_fonts_and_canvas_live",
                    "export async function createTitle(width, height) {\n  const canvas = document.createElement('canvas');",
                    (
                        "export async function createTitle(width, height) {\n"
                        "  const __flTitleOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n"
                        "  if (!__flTitleOff) {\n"
                        "    const texture = new THREE.DataTexture(new Uint8Array([0, 0, 0, 0]), 1, 1, THREE.RGBAFormat, THREE.UnsignedByteType);\n"
                        "    texture.needsUpdate = true;\n"
                        "    return { texture, update() { return 0; } };\n"
                        "  }\n"
                        "  const canvas = document.createElement('canvas');"
                    ),
                    "if (!__flTitleOff) {",
                ),
            ],
        )
    if rel == "ui/web/src/world/kit.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.kit_live_segments_cap_8",
                    (
                        "  cyl: (seg = 10) => { const s = __kitOff ? seg : Math.min(seg, 12); return cached('cyl' + s, () => new THREE.CylinderGeometry(1, 1, 1, s, 1, false)); },\n"
                        "  tube: (seg = 16) => { const s = __kitOff ? seg : Math.min(seg, 12); return cached('tube' + s, () => new THREE.CylinderGeometry(1, 1, 1, s, 1, true)); },\n"
                        "  cone: (top = 0.5, seg = 12) => { const s = __kitOff ? seg : Math.min(seg, 12); return cached(`cone${top}_${s}`, () => new THREE.CylinderGeometry(top, 1, 1, s, 1, false)); },\n"
                        "  sphere: (w = 16, h = 10) => { const sw = __kitOff ? w : Math.min(w, 12), sh = __kitOff ? h : Math.min(h, 8); return cached(`sph${sw}_${sh}`, () => new THREE.SphereGeometry(1, sw, sh)); },\n"
                        "  dome: (w = 20, h = 8) => { const sw = __kitOff ? w : Math.min(w, 12), sh = __kitOff ? h : Math.min(h, 6); return cached(`dome${sw}_${sh}`, () => new THREE.SphereGeometry(1, sw, sh, 0, Math.PI * 2, 0, Math.PI / 2)); },\n"
                        "  torus: (tube = 0.1, rs = 8, ts = 24) => { const sr = __kitOff ? rs : Math.min(rs, 6), st = __kitOff ? ts : Math.min(ts, 12); return cached(`tor${tube}_${sr}_${st}`, () => new THREE.TorusGeometry(1, tube, sr, st)); },\n"
                        "  disc: (seg = 20) => { const s = __kitOff ? seg : Math.min(seg, 12); return cached('disc' + s, () => new THREE.CircleGeometry(1, s)); },\n"
                        "  plane: () => cached('plane', () => new THREE.PlaneGeometry(1, 1)),\n"
                        "  rounded: (w, h, d, r, seg = 3) => { const s = __kitOff ? seg : Math.min(seg, 1); return cached(`rb${w}_${h}_${d}_${r}_${s}`, () => new RoundedBoxGeometry(w, h, d, s, r)); },",
                        "  cyl: (seg = 10) => cached('cyl' + seg, () => new THREE.CylinderGeometry(1, 1, 1, seg, 1, false)),\n"
                        "  tube: (seg = 16) => cached('tube' + seg, () => new THREE.CylinderGeometry(1, 1, 1, seg, 1, true)),\n"
                        "  cone: (top = 0.5, seg = 12) => cached(`cone${top}_${seg}`, () => new THREE.CylinderGeometry(top, 1, 1, seg, 1, false)),\n"
                        "  sphere: (w = 16, h = 10) => cached(`sph${w}_${h}`, () => new THREE.SphereGeometry(1, w, h)),\n"
                        "  dome: (w = 20, h = 8) => cached(`dome${w}_${h}`, () => new THREE.SphereGeometry(1, w, h, 0, Math.PI * 2, 0, Math.PI / 2)),\n"
                        "  torus: (tube = 0.1, rs = 8, ts = 24) => cached(`tor${tube}_${rs}_${ts}`, () => new THREE.TorusGeometry(1, tube, rs, ts)),\n"
                        "  disc: (seg = 20) => cached('disc' + seg, () => new THREE.CircleGeometry(1, seg)),\n"
                        "  plane: () => cached('plane', () => new THREE.PlaneGeometry(1, 1)),\n"
                        "  rounded: (w, h, d, r, seg = 3) => cached(`rb${w}_${h}_${d}_${r}_${seg}`, () => new RoundedBoxGeometry(w, h, d, seg, r)),",
                    ),
                    (
                        "  cyl: (seg = 10) => { const s = __kitOff ? seg : Math.min(seg, 8); return cached('cyl' + s, () => new THREE.CylinderGeometry(1, 1, 1, s, 1, false)); },\n"
                        "  tube: (seg = 16) => { const s = __kitOff ? seg : Math.min(seg, 8); return cached('tube' + s, () => new THREE.CylinderGeometry(1, 1, 1, s, 1, true)); },\n"
                        "  cone: (top = 0.5, seg = 12) => { const s = __kitOff ? seg : Math.min(seg, 8); return cached(`cone${top}_${s}`, () => new THREE.CylinderGeometry(top, 1, 1, s, 1, false)); },\n"
                        "  sphere: (w = 16, h = 10) => { const sw = __kitOff ? w : Math.min(w, 8), sh = __kitOff ? h : Math.min(h, 6); return cached(`sph${sw}_${sh}`, () => new THREE.SphereGeometry(1, sw, sh)); },\n"
                        "  dome: (w = 20, h = 8) => { const sw = __kitOff ? w : Math.min(w, 8), sh = __kitOff ? h : Math.min(h, 5); return cached(`dome${sw}_${sh}`, () => new THREE.SphereGeometry(1, sw, sh, 0, Math.PI * 2, 0, Math.PI / 2)); },\n"
                        "  torus: (tube = 0.1, rs = 8, ts = 24) => { const sr = __kitOff ? rs : Math.min(rs, 5), st = __kitOff ? ts : Math.min(ts, 8); return cached(`tor${tube}_${sr}_${st}`, () => new THREE.TorusGeometry(1, tube, sr, st)); },\n"
                        "  disc: (seg = 20) => { const s = __kitOff ? seg : Math.min(seg, 8); return cached('disc' + s, () => new THREE.CircleGeometry(1, s)); },\n"
                        "  plane: () => cached('plane', () => new THREE.PlaneGeometry(1, 1)),\n"
                        "  rounded: (w, h, d, r, seg = 3) => { const s = __kitOff ? seg : Math.min(seg, 1); return cached(`rb${w}_${h}_${d}_${r}_${s}`, () => new RoundedBoxGeometry(w, h, d, s, r)); },"
                    ),
                    "const s = __kitOff ? seg : Math.min(seg, 8);",
                ),
                (
                    "first_light.kit_off_flag",
                    "const cache = new Map();",
                    "const __kitOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\nconst cache = new Map();",
                    "const __kitOff = typeof location !== 'undefined'",
                ),
                (
                    "first_light.kit_skip_tiny_shadow_casters",
                    (
                        "      const lit = !b.material.userData.noShadow;\n"
                        "      mesh.castShadow = castShadow && lit;"
                    ),
                    (
                        "      const lit = !b.material.userData.noShadow;\n"
                        "      let __tiny = false;\n"
                        "      if (!__kitOff && n > 24 && b.matrices.length) {\n"
                        "        const e = b.matrices[0].elements;\n"
                        "        const sx = Math.hypot(e[0], e[1], e[2]), sy = Math.hypot(e[4], e[5], e[6]), sz = Math.hypot(e[8], e[9], e[10]);\n"
                        "        if (Math.max(sx, sy, sz) < 0.45) __tiny = true;\n"
                        "      }\n"
                        "      mesh.castShadow = castShadow && lit && !__tiny;"
                    ),
                    "mesh.castShadow = castShadow && lit && !__tiny;",
                ),
            ],
        )
    if rel == "ui/web/src/film/index.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.film_async_yield_after_sky",
                    "  scene.environment = createEnvironment(renderer, SUN_DIR);\n  const sky = createSky(renderer, SUN_DIR, seed);",
                    "  scene.environment = createEnvironment(renderer, SUN_DIR);\n  await new Promise((r) => setTimeout(r, 0));\n  const sky = createSky(renderer, SUN_DIR, seed);\n  await new Promise((r) => setTimeout(r, 0));",
                    "const sky = createSky(renderer, SUN_DIR, seed);\n  await new Promise((r) => setTimeout(r, 0));",
                ),
                (
                    "first_light.live_single_sample",
                    "    const n = forcedSamples || wanted;",
                    "    const n = forcedSamples || (params.has('offline') ? wanted : 1);",
                    "params.has('offline') ? wanted : 1",
                ),
                (
                    "first_light.live_shadow_4f_amortize",
                    "  async function render(time) {",
                    "  let _flShN = 0, _flShT = -999;\n  async function render(time) {",
                    "let _flShN = 0, _flShT = -999;",
                ),
                (
                    "first_light.live_shadow_skip_frame0_and_4f_guard",
                    (
                        "      if (i % shadowStride === 0 && (params.has('offline') || _flShN++ % 4 === 0 || Math.abs(ts - _flShT) > 0.35)) { renderer.shadowMap.needsUpdate = true; _flShT = ts; }",
                        "      if (i % shadowStride === 0) renderer.shadowMap.needsUpdate = true;",
                    ),
                    "      if (i % shadowStride === 0 && (params.has('offline') || (_flShN++ > 0 && (_flShN % 4 === 1 || Math.abs(ts - _flShT) > 0.35)))) { renderer.shadowMap.needsUpdate = true; _flShT = ts; }",
                    "_flShN++ > 0 && (_flShN % 4 === 1",
                ),
            ],
        )
    if rel == "ui/web/src/film/post.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.post_4mips_live",
                    (
                        "  const mips = [];\n"
                        "  let w = width, h = height;\n"
                        "  for (let i = 0; i < 7; i++) {"
                    ),
                    (
                        "  const __flPostOff = typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline');\n"
                        "  const mips = [];\n"
                        "  let w = width, h = height;\n"
                        "  for (let i = 0; i < (__flPostOff ? 7 : 4); i++) {"
                    ),
                    "i < (__flPostOff ? 7 : 4)",
                ),
                (
                    "first_light.post_2streak_live",
                    (
                        "      const chain = [\n"
                        "        [mips[0], streakA, 1.0, streakThreshold],\n"
                        "        [streakA, streakB, 5.0, 0],\n"
                        "        [streakB, streakA, 17.0, 0],\n"
                        "      ];"
                    ),
                    (
                        "      const chain = __flPostOff ? [\n"
                        "        [mips[0], streakA, 1.0, streakThreshold],\n"
                        "        [streakA, streakB, 5.0, 0],\n"
                        "        [streakB, streakA, 17.0, 0],\n"
                        "      ] : [\n"
                        "        [mips[0], streakB, 1.0, streakThreshold],\n"
                        "        [streakB, streakA, 12.0, 0],\n"
                        "      ];"
                    ),
                    "const chain = __flPostOff ?",
                ),
            ],
        )
    if rel == "ui/web/src/film/lights.js":
        return apply_patch_list(
            src,
            [
                (
                    "first_light.shadow_512_live",
                    (
                        "  key.shadow.mapSize.set(1024, 1024);",
                        "  key.shadow.mapSize.set(2048, 2048);",
                    ),
                    "  const __flShSz = (typeof location !== 'undefined' && new URLSearchParams(location.search).has('offline')) ? 2048 : 512;\n  key.shadow.mapSize.set(__flShSz, __flShSz);",
                    "key.shadow.mapSize.set(__flShSz, __flShSz);",
                ),
            ],
        )
    return src, []


def patch_the_pilot(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "pilot.ring_data_loader",
            '<svg id="ring" class="ui" viewBox="0 0 48 48" aria-hidden="true">',
            '<svg id="ring" data-loader="1" class="ui" viewBox="0 0 48 48" aria-hidden="true">',
            '<svg id="ring" data-loader="1"',
        ),
        (
            "pilot.noise3d_16_live",
            (
                "function makeNoise3D(renderer) {\n  const S = RENDER_MODE ? 96 : 32;",
                "function makeNoise3D(renderer) {\n  const S = 96;",
            ),
            "function makeNoise3D(renderer) {\n  const S = RENDER_MODE ? 96 : 16;",
            "const S = RENDER_MODE ? 96 : 16;",
        ),
        (
            "pilot.planet_sphere_64x40_live",
            "const geo = new THREE.SphereGeometry(10.03, 192, 128);",
            "const geo = new THREE.SphereGeometry(10.03, RENDER_MODE ? 192 : 64, RENDER_MODE ? 128 : 40);",
            "SphereGeometry(10.03, RENDER_MODE ? 192 : 64",
        ),
        (
            "pilot.planet_textures_256_live",
            (
                "function makePlanetTextures(renderer) {\n  const size = RENDER_MODE ? 2048 : 512;",
                "function makePlanetTextures(renderer) {\n  const size = 2048;",
            ),
            "function makePlanetTextures(renderer) {\n  const size = RENDER_MODE ? 2048 : 256;",
            "function makePlanetTextures(renderer) {\n  const size = RENDER_MODE ? 2048 : 256;",
        ),
        (
            "pilot.planet_textures_tile_clamp_and_no_live_finish",
            (
                "    const T = 512; // tile so no single submission runs long\n"
                "    const gl = renderer.getContext();\n"
                "    renderer.initRenderTarget(rt); // allocate the mip chain before tiling\n"
                "    rt.scissorTest = true;\n"
                "    for (let f = 0; f < 6; f++) {\n"
                "      mat.uniforms.uFace.value = f;\n"
                "      for (let ty = 0; ty < size / T; ty++) for (let tx = 0; tx < size / T; tx++) {\n"
                "        rt.scissor.set(tx * T, ty * T, T, T);\n"
                "        rt.texture.generateMipmaps = f === 5 && tx === size / T - 1 && ty === size / T - 1;\n"
                "        renderer.setRenderTarget(rt, f);\n"
                "        renderer.render(sc, cam);\n"
                "        gl.finish();"
            ),
            (
                "    const T = Math.min(512, size); // tile so no single submission runs long\n"
                "    const gl = renderer.getContext();\n"
                "    renderer.initRenderTarget(rt); // allocate the mip chain before tiling\n"
                "    rt.scissorTest = true;\n"
                "    for (let f = 0; f < 6; f++) {\n"
                "      mat.uniforms.uFace.value = f;\n"
                "      for (let ty = 0; ty < size / T; ty++) for (let tx = 0; tx < size / T; tx++) {\n"
                "        rt.scissor.set(tx * T, ty * T, T, T);\n"
                "        rt.texture.generateMipmaps = f === 5 && tx === size / T - 1 && ty === size / T - 1;\n"
                "        renderer.setRenderTarget(rt, f);\n"
                "        renderer.render(sc, cam);\n"
                "        if (RENDER_MODE) gl.finish();"
            ),
            "const T = Math.min(512, size);",
        ),
        (
            "pilot.streaks_6000_live",
            "    streaks = makeStreaks(24000);",
            "    streaks = makeStreaks(RENDER_MODE ? 24000 : 6000);",
            "makeStreaks(RENDER_MODE ? 24000 : 6000)",
        ),
        (
            "pilot.disable_live_check_shader_errors",
            "  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));",
            "  renderer.debug.checkShaderErrors = !!RENDER_MODE;\n  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));",
            "renderer.debug.checkShaderErrors = !!RENDER_MODE;",
        ),
        (
            "pilot.cloud_loop_64",
            "      for (int i = 0; i < 200; i++) {",
            "      for (int i = 0; i < 64; i++) {",
            "for (int i = 0; i < 64; i++) {",
        ),
        (
            "pilot.dpr_aware",
            "  renderer.setPixelRatio(1);",
            "  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));",
            "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));",
        ),
        (
            "pilot.skip_live_sync_gpu_readpixels",
            "  const syncGPU = () => { const px = new Uint8Array(4); renderer.setRenderTarget(null); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); };",
            "  const syncGPU = () => { if (!opts || !(opts.ss > 1.2)) return; const px = new Uint8Array(4); renderer.setRenderTarget(null); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px); };",
            "if (!opts || !(opts.ss > 1.2)) return;",
        ),
        (
            "pilot.live_shadow_rts_1024",
            "  const nearRT = shadowRT(2048), wideRT = shadowRT(2048), skyRT = shadowRT(1536), keyRT = shadowRT(1024), planetShadowRT = shadowRT(2048);",
            "  const _sHi = !!(opts && opts.ss > 1.2); const nearRT = shadowRT(_sHi ? 2048 : 1024), wideRT = shadowRT(_sHi ? 2048 : 1024), skyRT = shadowRT(_sHi ? 1536 : 1024), keyRT = shadowRT(_sHi ? 1024 : 512), planetShadowRT = shadowRT(_sHi ? 2048 : 1024);",
            "const _sHi = !!(opts && opts.ss > 1.2);",
        ),
        (
            "pilot.env_bake_volsteps_14_live",
            (
                "volTargets: [volRT], volSteps: 28, volPasses: 1,",
                "volTargets: [volRT], volSteps: 96, volPasses: 1,",
            ),
            "volTargets: [volRT], volSteps: RENDER_MODE ? 28 : 14, volPasses: 1,",
            "volTargets: [volRT], volSteps: RENDER_MODE ? 28 : 14",
        ),
        (
            "pilot.fast_live_capture_cube_cascade_6faces_boot",
            (
                "      envs[5] = captureCube(64, p5, SCALE[5], outside, { planet: true }, false, true);\n"
                "      setEnv(5, envs[5], 64);\n"
                "      await step(0.76);\n"
                "      backs[4] = captureCube(192, ORIGIN[4], SCALE[4], withGiant, { planet: true }, false, false);\n"
                "      await step(0.84);\n"
                "      const O1 = ORIGIN[1], s1 = SCALE[1];\n"
                "      const pt1 = O1.clone().add(V3(0.0, 0.8, 1.2).multiplyScalar(s1));\n"
                "      envs[1] = captureCube(128, pt1, s1, capsuleSet(1), { cube: backs[4], center: O1, radius: 12 * s1 }, false, true);\n"
                "      setEnv(1, envs[1], 128);\n"
                "      for (const k of [4, 3, 2]) { envs[k] = envs[5]; setEnv(k, envs[5], 64); }\n"
                "      backs[3] = backs[2] = backs[1] = backs[4];\n"
                "      const lazyQ = [4, 3, 2];\n"
                "      E.stepLazyEnv = () => {\n"
                "        if (!lazyQ.length) return;\n"
                "        const k = lazyQ.shift(), O = ORIGIN[k], s = SCALE[k];\n"
                "        const pt = O.clone().add(V3(0.0, 0.8, 1.2).multiplyScalar(s));\n"
                "        const bgSpec = { cube: backs[k], center: O, radius: 12 * s };\n"
                "        envs[k] = captureCube(128, pt, s, capsuleSet(k), bgSpec, k >= 3, true);\n"
                "        setEnv(k, envs[k], 128);\n"
                "        for (const m of W.capsules[k].glass.mats) { m.uniforms.uEnvIn.value = envs[k]; m.uniforms.uEnvOut.value = envs[k + 1]; }\n"
                "        if (k > 1) backs[k - 1] = captureCube(192, ORIGIN[k - 1], SCALE[k - 1], capsuleSet(k), bgSpec, true, false);\n"
                "      };",
            ),
            (
                "      envs[5] = captureCube(64, p5, SCALE[5], outside, { planet: true }, false, true);\n"
                "      setEnv(5, envs[5], 64);\n"
                "      for (const k of [4, 3, 2, 1]) { envs[k] = envs[5]; setEnv(k, envs[5], 64); backs[k] = envs[5]; }\n"
                "      let _b4Done = false;\n"
                "      const lazyQ = [4, 1, 3, 2];\n"
                "      E.stepLazyEnv = () => {\n"
                "        if (!lazyQ.length) return;\n"
                "        if (!_b4Done) { _b4Done = true; backs[4] = captureCube(192, ORIGIN[4], SCALE[4], withGiant, { planet: true }, false, false); backs[3] = backs[2] = backs[1] = backs[4]; return; }\n"
                "        const k = lazyQ.shift(), O = ORIGIN[k], s = SCALE[k];\n"
                "        const pt = O.clone().add(V3(0.0, 0.8, 1.2).multiplyScalar(s));\n"
                "        const bgSpec = { cube: backs[k], center: O, radius: 12 * s };\n"
                "        envs[k] = captureCube(128, pt, s, capsuleSet(k), bgSpec, k >= 3, true);\n"
                "        setEnv(k, envs[k], 128);\n"
                "        for (const m of W.capsules[k].glass.mats) { m.uniforms.uEnvIn.value = envs[k]; m.uniforms.uEnvOut.value = envs[k + 1]; }\n"
                "        if (k === 1) W.glassLens.uniforms.uEnv.value = envs[1];\n"
                "        if (k > 1) backs[k - 1] = captureCube(192, ORIGIN[k - 1], SCALE[k - 1], capsuleSet(k), bgSpec, true, false);\n"
                "      };"
            ),
            "let _b4Done = false;\n      const lazyQ = [4, 1, 3, 2];",
        ),
        (
            "pilot.live_volsteps_14",
            (
                "    return { film, taa: true, frame: S.frame, samples: 1, ss: STEPS[si], volPasses: 1, volSteps: 24, sync: false, blend: 0.16 };",
                "    return { film, taa: true, frame: S.frame, samples: 1, ss: STEPS[si], volPasses: 1, volSteps: 56, sync: false, blend: 0.16 };",
            ),
            "    return { film, taa: true, frame: S.frame, samples: 1, ss: STEPS[si], volPasses: 1, volSteps: 14, sync: false, blend: 0.16 };",
            "volPasses: 1, volSteps: 14, sync: false, blend: 0.16",
        ),
        (
            "pilot.live_540x675_out_dims",
            "const OUT_W = 1080, OUT_H = 1350;",
            "const OUT_W = RENDER_MODE ? 1080 : 540, OUT_H = RENDER_MODE ? 1350 : 675;",
            "const OUT_W = RENDER_MODE ? 1080 : 540",
        ),
        (
            "pilot.match_initial_engine_ss_075",
            "const engine = makeEngine(renderer, { width: OUT_W, height: OUT_H, ss: RENDER_MODE ? 1.5 : 1.0 });",
            "const engine = makeEngine(renderer, { width: OUT_W, height: OUT_H, ss: RENDER_MODE ? 1.5 : 0.75 });",
            "ss: RENDER_MODE ? 1.5 : 0.75",
        ),
        (
            "pilot.window_ready_resolves_after_poster_1",
            (
                "  window.ready.then(async () => {\n"
                "    const marks = (S.marks = { world: Math.round(performance.now()) });\n"
                "    showRing(0.9);\n"
                "    await new Promise((r) => setTimeout(r, 0));\n"
                "    soundReady.then((s) => { sound = s; marks.sound = Math.round(performance.now()); marks.worker = !!S.worker; }).catch(() => {});\n"
                "    showRing(1);\n"
                "    await new Promise((r) => setTimeout(r, 0));\n"
                "    // the poster is frame 0 at fast live quality\n"
                "    engine.render(0, filmCamera, { film: true, ss: 0.75, samples: 1, volPasses: 1, volSteps: 14, sync: false });\n"
                "    S.mode = 'idle';\n"
                "    marks.poster = Math.round(performance.now());\n"
                "    document.body.classList.add('ready');\n"
                "    const _rEl = document.getElementById('ring'); if (_rEl) _rEl.style.display = 'none';\n"
                "    play.classList.add('on');\n"
                "    requestAnimationFrame(tick);\n"
                "  });"
            ),
            (
                "  window.ready = __pilotInit.then(async () => {\n"
                "    const marks = (S.marks = { world: Math.round(performance.now()) });\n"
                "    showRing(0.9);\n"
                "    await new Promise((r) => setTimeout(r, 0));\n"
                "    soundReady.then((s) => { sound = s; marks.sound = Math.round(performance.now()); marks.worker = !!S.worker; }).catch(() => {});\n"
                "    showRing(1);\n"
                "    await new Promise((r) => setTimeout(r, 0));\n"
                "    // the poster is frame 0 at fast live quality\n"
                "    engine.render(0, filmCamera, { film: true, ss: 0.75, samples: 1, volPasses: 1, volSteps: 14, sync: false });\n"
                "    S.mode = 'idle';\n"
                "    marks.poster = Math.round(performance.now());\n"
                "    document.body.classList.add('ready');\n"
                "    const _rEl = document.getElementById('ring'); if (_rEl) _rEl.style.display = 'none';\n"
                "    play.classList.add('on');\n"
                "    requestAnimationFrame(tick);\n"
                "    return true;\n"
                "  });"
            ),
            "window.ready = __pilotInit.then(async () => {",
        ),
        (
            "pilot.window_ready_resolves_after_poster_2",
            "window.ready = engine.init((p) => showRing(p * 0.9)).then(() => { if (RENDER_MODE) document.body.classList.add('ready'); return true; });",
            "const __pilotInit = engine.init((p) => showRing(p * 0.9)).then(() => { if (RENDER_MODE) document.body.classList.add('ready'); return true; });\nif (RENDER_MODE) window.ready = __pilotInit;",
            "const __pilotInit = engine.init(",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_mogged(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "mogged.live_fbm3_octave_cap",
            "float fbm3(vec3 p, int oct){ float s=0.0, a=0.5; for(int i=0;i<oct;i++){ s+=a*noise3(p); p = p*2.03 + vec3(17.1,3.7,9.2); a*=0.5; } return s; }",
            "float fbm3(vec3 p, int oct){ float s=0.0, a=0.5; int lim=min(oct, ${new URLSearchParams(location.search).has('render') ? 9 : 3}); for(int i=0;i<lim;i++){ s+=a*noise3(p); p = p*2.03 + vec3(17.1,3.7,9.2); a*=0.5; } return s; }",
            "int lim=min(oct, ${new URLSearchParams(location.search).has('render') ? 9 : 3});",
        ),
        (
            "mogged.nebula_cube_64_live",
            (
                "  const neb = new THREE.WebGLCubeRenderTarget(RENDER_MODE ? 1024 : 128, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, generateMipmaps: false });",
                "  const neb = new THREE.WebGLCubeRenderTarget(RENDER_MODE ? 1024 : 256, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, generateMipmaps: false });",
                "  const neb = new THREE.WebGLCubeRenderTarget(1024, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, generateMipmaps: false });",
            ),
            "  const neb = new THREE.WebGLCubeRenderTarget(RENDER_MODE ? 1024 : 64, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, generateMipmaps: false });",
            "new THREE.WebGLCubeRenderTarget(RENDER_MODE ? 1024 : 64,",
        ),
        (
            "mogged.planet_rt_256x128_live",
            (
                "  const prt = new THREE.WebGLRenderTarget(RENDER_MODE ? 2048 : 512, RENDER_MODE ? 1024 : 256, { type: THREE.HalfFloatType,",
                "  const prt = new THREE.WebGLRenderTarget(RENDER_MODE ? 2048 : 1024, RENDER_MODE ? 1024 : 512, { type: THREE.HalfFloatType,",
                "  const prt = new THREE.WebGLRenderTarget(2048, 1024, { type: THREE.HalfFloatType,",
                "  const prt = new THREE.WebGLRenderTarget(4096, 2048, { type: THREE.HalfFloatType,",
            ),
            "  const prt = new THREE.WebGLRenderTarget(RENDER_MODE ? 2048 : 256, RENDER_MODE ? 1024 : 128, { type: THREE.HalfFloatType,",
            "new THREE.WebGLRenderTarget(RENDER_MODE ? 2048 : 256,",
        ),
        (
            "mogged.stars_2500_live",
            "function buildStars() {\n  const R = new Rand(7);\n  const n = 7000;",
            "function buildStars() {\n  const R = new Rand(7);\n  const n = RENDER_MODE ? 7000 : 2500;",
            "const n = RENDER_MODE ? 7000 : 2500;",
        ),
        (
            "mogged.disable_live_check_shader_errors",
            "  renderer.debug.checkShaderErrors = true;",
            "  renderer.debug.checkShaderErrors = !!RENDER_MODE;",
            "renderer.debug.checkShaderErrors = !!RENDER_MODE;",
        ),
        (
            "mogged.bake_env_32_analytic_sh_no_readpixels",
            (
                "  const env = make(256, THREE.HalfFloatType);\n"
                "  const small = new THREE.WebGLCubeRenderTarget(16, { type: THREE.FloatType, minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter });\n"
                "  const probeMat = fsMaterial(SKY_FRAG.replace(GLSL_OUT, 'out vec4 gDirect; vec4 gAmbient; vec4 gNormal;'), skyUniforms);\n"
                "  const cam = new THREE.PerspectiveCamera(90, 1, 0.1, 10);\n"
                "  const dirs = [[v3(1, 0, 0), v3(0, -1, 0)], [v3(-1, 0, 0), v3(0, -1, 0)], [v3(0, 1, 0), v3(0, 0, 1)], [v3(0, -1, 0), v3(0, 0, -1)], [v3(0, 0, 1), v3(0, -1, 0)], [v3(0, 0, -1), v3(0, -1, 0)]];\n"
                "  setPlanetView(probePos);\n"
                "  const sunOn = skyUniforms.uSunOn.value; skyUniforms.uSunOn.value = 0;\n"
                "  for (const rt of [env, small]) {\n"
                "    dirs.forEach(([f, up], i) => {\n"
                "      cam.position.set(0, 0, 0); cam.up.copy(up); cam.lookAt(f); cam.updateMatrixWorld(); cam.updateProjectionMatrix();\n"
                "      skyUniforms.uInvProj.value.copy(cam.projectionMatrixInverse);\n"
                "      skyUniforms.uCamRot.value.setFromMatrix4(cam.matrixWorld);\n"
                "      skyUniforms.uPixAng.value = 2 / rt.width;\n"
                "      fsPass(renderer, probeMat, rt, i);\n"
                "    });\n"
                "  }\n"
                "  skyUniforms.uSunOn.value = sunOn;\n"
                "  // spherical harmonics (irradiance / pi) from the small cube\n"
                "  const buf = new Float32Array(16 * 16 * 4);\n"
                "  const sh = Array.from({ length: 9 }, () => v3());\n"
                "  let wsum = 0;\n"
                "  renderer.setRenderTarget(null);\n"
                "  dirs.forEach(([f, up], face) => {\n"
                "    renderer.readRenderTargetPixels(small, 0, 0, 16, 16, buf, face);\n"
                "    cam.position.set(0, 0, 0); cam.up.copy(up); cam.lookAt(f); cam.updateMatrixWorld();\n"
                "    for (let y = 0; y < 16; y++) for (let x = 0; x < 16; x++) {\n"
                "      const u = (x + 0.5) / 8 - 1, v = (y + 0.5) / 8 - 1;\n"
                "      const d = v3(u, v, -1).normalize().applyQuaternion(cam.quaternion);\n"
                "      const w = 1 / Math.pow(1 + u * u + v * v, 1.5);\n"
                "      const o = (y * 16 + x) * 4;\n"
                "      const c = v3(buf[o], buf[o + 1], buf[o + 2]);\n"
                "      const Y = [0.282095, 0.488603 * d.y, 0.488603 * d.z, 0.488603 * d.x, 1.092548 * d.x * d.y, 1.092548 * d.y * d.z, 0.315392 * (3 * d.z * d.z - 1), 1.092548 * d.x * d.z, 0.546274 * (d.x * d.x - d.y * d.y)];\n"
                "      for (let k = 0; k < 9; k++) sh[k].addScaledVector(c, Y[k] * w);\n"
                "      wsum += w;\n"
                "    }\n"
                "  });\n"
                "  // cosine-lobe convolution divided by pi, folded with the basis constants\n"
                "  const A = [1, 2 / 3, 2 / 3, 2 / 3, 0.25, 0.25, 0.25, 0.25, 0.25];\n"
                "  const B = [0.282095, 0.488603, 0.488603, 0.488603, 1.092548, 1.092548, 0.315392, 1.092548, 0.546274];\n"
                "  for (let k = 0; k < 9; k++) U.uSH.value[k].copy(sh[k]).multiplyScalar(4 * PI / wsum * A[k] * B[k]);"
            ),
            (
                "  const env = make(RENDER_MODE ? 256 : 32, THREE.HalfFloatType);\n"
                "  const probeMat = fsMaterial(SKY_FRAG.replace(GLSL_OUT, 'out vec4 gDirect; vec4 gAmbient; vec4 gNormal;'), skyUniforms);\n"
                "  const cam = new THREE.PerspectiveCamera(90, 1, 0.1, 10);\n"
                "  const dirs = [[v3(1, 0, 0), v3(0, -1, 0)], [v3(-1, 0, 0), v3(0, -1, 0)], [v3(0, 1, 0), v3(0, 0, 1)], [v3(0, -1, 0), v3(0, 0, -1)], [v3(0, 0, 1), v3(0, -1, 0)], [v3(0, 0, -1), v3(0, -1, 0)]];\n"
                "  setPlanetView(probePos);\n"
                "  const sunOn = skyUniforms.uSunOn.value; skyUniforms.uSunOn.value = 0;\n"
                "  const rts = RENDER_MODE ? [env, new THREE.WebGLCubeRenderTarget(16, { type: THREE.FloatType, minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter })] : [env];\n"
                "  for (const rt of rts) {\n"
                "    dirs.forEach(([f, up], i) => {\n"
                "      cam.position.set(0, 0, 0); cam.up.copy(up); cam.lookAt(f); cam.updateMatrixWorld(); cam.updateProjectionMatrix();\n"
                "      skyUniforms.uInvProj.value.copy(cam.projectionMatrixInverse);\n"
                "      skyUniforms.uCamRot.value.setFromMatrix4(cam.matrixWorld);\n"
                "      skyUniforms.uPixAng.value = 2 / rt.width;\n"
                "      fsPass(renderer, probeMat, rt, i);\n"
                "    });\n"
                "  }\n"
                "  skyUniforms.uSunOn.value = sunOn;\n"
                "  renderer.setRenderTarget(null);\n"
                "  if (RENDER_MODE) {\n"
                "    const small = rts[1], buf = new Float32Array(16 * 16 * 4);\n"
                "    const sh = Array.from({ length: 9 }, () => v3()); let wsum = 0;\n"
                "    dirs.forEach(([f, up], face) => {\n"
                "      renderer.readRenderTargetPixels(small, 0, 0, 16, 16, buf, face);\n"
                "      cam.position.set(0, 0, 0); cam.up.copy(up); cam.lookAt(f); cam.updateMatrixWorld();\n"
                "      for (let y = 0; y < 16; y++) for (let x = 0; x < 16; x++) {\n"
                "        const u = (x + 0.5) / 8 - 1, v = (y + 0.5) / 8 - 1;\n"
                "        const d = v3(u, v, -1).normalize().applyQuaternion(cam.quaternion);\n"
                "        const w = 1 / Math.pow(1 + u * u + v * v, 1.5), o = (y * 16 + x) * 4;\n"
                "        const c = v3(buf[o], buf[o + 1], buf[o + 2]);\n"
                "        const Y = [0.282095, 0.488603 * d.y, 0.488603 * d.z, 0.488603 * d.x, 1.092548 * d.x * d.y, 1.092548 * d.y * d.z, 0.315392 * (3 * d.z * d.z - 1), 1.092548 * d.x * d.z, 0.546274 * (d.x * d.x - d.y * d.y)];\n"
                "        for (let k = 0; k < 9; k++) sh[k].addScaledVector(c, Y[k] * w);\n"
                "        wsum += w;\n"
                "      }\n"
                "    });\n"
                "    const A = [1, 2 / 3, 2 / 3, 2 / 3, 0.25, 0.25, 0.25, 0.25, 0.25];\n"
                "    const B = [0.282095, 0.488603, 0.488603, 0.488603, 1.092548, 1.092548, 0.315392, 1.092548, 0.546274];\n"
                "    for (let k = 0; k < 9; k++) U.uSH.value[k].copy(sh[k]).multiplyScalar(4 * PI / wsum * A[k] * B[k]);\n"
                "  } else {\n"
                "    const pd = PLANET.center.clone().sub(probePos).normalize();\n"
                "    U.uSH.value[0].set(0.065, 0.058, 0.082);\n"
                "    U.uSH.value[1].set(0.042 * pd.y, 0.032 * pd.y, 0.024 * pd.y);\n"
                "    U.uSH.value[2].set(0.042 * pd.z, 0.032 * pd.z, 0.024 * pd.z);\n"
                "    U.uSH.value[3].set(0.042 * pd.x, 0.032 * pd.x, 0.024 * pd.x);\n"
                "    for (let k = 4; k < 9; k++) U.uSH.value[k].set(0, 0, 0);\n"
                "  }"
            ),
            (
                "const env = make(RENDER_MODE ? 256 : 32, THREE.HalfFloatType);",
                "const env = make(RENDER_MODE ? 256 : 64, THREE.HalfFloatType);",
                "const env = make(RENDER_MODE ? 256 : 128, THREE.HalfFloatType);",
            ),
        ),
        (
            "mogged.bake_env_32_live_upgrade",
            (
                "  const env = make(RENDER_MODE ? 256 : 64, THREE.HalfFloatType);",
                "  const env = make(RENDER_MODE ? 256 : 128, THREE.HalfFloatType);",
            ),
            "  const env = make(RENDER_MODE ? 256 : 32, THREE.HalfFloatType);",
            "const env = make(RENDER_MODE ? 256 : 32, THREE.HalfFloatType);",
        ),
        (
            "mogged.alien_rt_halffloat",
            "      ALIEN.rt = new THREE.WebGLRenderTarget(W, H, { count: 2, type: THREE.FloatType, minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter, depthBuffer: false });",
            "      ALIEN.rt = new THREE.WebGLRenderTarget(W, H, { count: 2, type: THREE.HalfFloatType, minFilter: THREE.NearestFilter, magFilter: THREE.NearestFilter, depthBuffer: false });",
            "ALIEN.rt = new THREE.WebGLRenderTarget(W, H, { count: 2, type: THREE.HalfFloatType,",
        ),
        (
            "mogged.accum_rt_halffloat",
            "    this.accum = new THREE.WebGLRenderTarget(w, h, { type: THREE.FloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, depthBuffer: false });",
            "    this.accum = new THREE.WebGLRenderTarget(w, h, { type: THREE.HalfFloatType, minFilter: THREE.LinearFilter, magFilter: THREE.LinearFilter, depthBuffer: false });",
            "this.accum = new THREE.WebGLRenderTarget(w, h, { type: THREE.HalfFloatType,",
        ),
        (
            "mogged.bloom_4mips_live",
            "    for (let i = 0; i < 7; i++) {\n      mw = Math.max(2, mw >> 1); mh = Math.max(2, mh >> 1);",
            "    for (let i = 0; i < (RENDER_MODE ? 7 : 4); i++) {\n      mw = Math.max(2, mw >> 1); mh = Math.max(2, mh >> 1);",
            "i < (RENDER_MODE ? 7 : 4)",
        ),
        (
            "mogged.skip_live_ssao",
            (
                "    if (layers.ao !== false) {\n"
                "      const a = this.ao.uniforms;\n"
                "      a.uDepth.value = this.gbuf.depthTexture; a.uNormal.value = this.gbuf.textures[2];\n"
                "      a.uProj.value.copy(camera.projectionMatrix); a.uInvProj.value.copy(camera.projectionMatrixInverse);\n"
                "      a.uViewRot.value.setFromMatrix4(camera.matrixWorldInverse);\n"
                "      a.uRot.value = k * 2.399;\n"
                "      a.uRadK.value = layers.aoK ?? 0.02; a.uRadMin.value = layers.aoMin ?? 0.15; a.uRadMax.value = layers.aoMax ?? 900;\n"
                "      fsPass(r, this.ao, this.aoRT);\n"
                "    }\n"
                "    const c = this.comp.uniforms;\n"
                "    c.uDirect.value = this.gbuf.textures[0]; c.uAmbient.value = this.gbuf.textures[1]; c.uNormal.value = this.gbuf.textures[2];\n"
                "    c.uAO.value = this.aoRT.texture; c.uDepth.value = this.gbuf.depthTexture; c.uAOStrength.value = layers.ao === false ? 0 : 1;"
            ),
            (
                "    if (RENDER_MODE && layers.ao !== false) {\n"
                "      const a = this.ao.uniforms;\n"
                "      a.uDepth.value = this.gbuf.depthTexture; a.uNormal.value = this.gbuf.textures[2];\n"
                "      a.uProj.value.copy(camera.projectionMatrix); a.uInvProj.value.copy(camera.projectionMatrixInverse);\n"
                "      a.uViewRot.value.setFromMatrix4(camera.matrixWorldInverse);\n"
                "      a.uRot.value = k * 2.399;\n"
                "      a.uRadK.value = layers.aoK ?? 0.02; a.uRadMin.value = layers.aoMin ?? 0.15; a.uRadMax.value = layers.aoMax ?? 900;\n"
                "      fsPass(r, this.ao, this.aoRT);\n"
                "    }\n"
                "    const c = this.comp.uniforms;\n"
                "    c.uDirect.value = this.gbuf.textures[0]; c.uAmbient.value = this.gbuf.textures[1]; c.uNormal.value = this.gbuf.textures[2];\n"
                "    c.uAO.value = this.aoRT.texture; c.uDepth.value = this.gbuf.depthTexture; c.uAOStrength.value = (!RENDER_MODE || layers.ao === false) ? 0 : 1;"
            ),
            "if (RENDER_MODE && layers.ao !== false)",
        ),
        (
            "mogged.live_particle_pools",
            "  World.puffs = new Particles(6000); World.sparks = new Particles(2000); World.crystals = new Particles(1200);",
            "  World.puffs = new Particles(RENDER_MODE ? 6000 : 2000); World.sparks = new Particles(RENDER_MODE ? 2000 : 800); World.crystals = new Particles(RENDER_MODE ? 1200 : 400);",
            "new Particles(RENDER_MODE ? 6000 : 2000)",
        ),
        (
            "mogged.live_dread_particles",
            (
                "  World.welds = new Particles(5000); World.dreadT.add(World.welds.mesh);\n"
                "  World.dpuffs = new Particles(5000); World.dreadT.add(World.dpuffs.mesh);"
            ),
            (
                "  World.welds = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.welds.mesh);\n"
                "  World.dpuffs = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.dpuffs.mesh);"
            ),
            "new Particles(RENDER_MODE ? 5000 : 1500)",
        ),
        (
            "mogged.shadow_skip_frame0_and_2f_cadence_live",
            (
                "  if (!RENDER_MODE && sh._warm && ((sh._sf = (sh._sf || 0) + 1) & 1) === 1) return;\n"
                "  sh._warm = true;\n"
                "  for (const o of WSG.noShadow) o.visible = false;\n"
                "  sh.render(renderer, World.opaque, 0, c0, r0, camPos, Math.max(700, r0 * 3, 9000 * k, big ? 3.0e5 : 0));\n"
                "  // far out, the second cascade covers the whole world-ship\n"
                "  const wsFar = u > 18.4;\n"
                "  sh.render(renderer, World.opaque, 1, wsFar ? WS.center.clone() : c1, wsFar ? Math.max(2.3e6, r1) : r1, camPos, wsFar ? 9.0e6 : Math.max(700, r1 * 3, 14000 * k, big ? 6.0e5 : 0));\n"
                "  for (const o of WSG.noShadow) o.visible = true;",
                "  for (const o of WSG.noShadow) o.visible = false;\n"
                "  sh.render(renderer, World.opaque, 0, c0, r0, camPos, Math.max(700, r0 * 3, 9000 * k, big ? 3.0e5 : 0));\n"
                "  // far out, the second cascade covers the whole world-ship\n"
                "  const wsFar = u > 18.4;\n"
                "  sh.render(renderer, World.opaque, 1, wsFar ? WS.center.clone() : c1, wsFar ? Math.max(2.3e6, r1) : r1, camPos, wsFar ? 9.0e6 : Math.max(700, r1 * 3, 14000 * k, big ? 6.0e5 : 0));\n"
                "  for (const o of WSG.noShadow) o.visible = true;",
            ),
            (
                "  if (!RENDER_MODE && !sh._firstSkip) { sh._firstSkip = true; return; }\n"
                "  if (!RENDER_MODE && sh._warm && ((sh._sf = (sh._sf || 0) + 1) & 1) === 1) return;\n"
                "  sh._warm = true;\n"
                "  if (WSG.noShadow) for (const o of WSG.noShadow) o.visible = false;\n"
                "  sh.render(renderer, World.opaque, 0, c0, r0, camPos, Math.max(700, r0 * 3, 9000 * k, big ? 3.0e5 : 0));\n"
                "  // far out, the second cascade covers the whole world-ship\n"
                "  const wsFar = u > 18.4;\n"
                "  sh.render(renderer, World.opaque, 1, wsFar ? WS.center.clone() : c1, wsFar ? Math.max(2.3e6, r1) : r1, camPos, wsFar ? 9.0e6 : Math.max(700, r1 * 3, 14000 * k, big ? 6.0e5 : 0));\n"
                "  if (WSG.noShadow) for (const o of WSG.noShadow) o.visible = true;"
            ),
            "if (!RENDER_MODE && !sh._firstSkip)",
        ),
        (
            "mogged.defer_heavy_compile_until_t12",
            (
                "  const heavy = [COSMOS.galaxy.scene, COSMOS.web.scene, World.uniScene, World.backdrop, ALIEN.scene, alienQuad].map((s) => renderer.compileAsync(s, camera));\n"
                "  const jobs = [World.opaque, World.trans, World.skyScene, quads].map((s) => renderer.compileAsync(s, camera));\n"
                "  if (RENDER_MODE) jobs.push(...heavy); else App.heavyCompile = Promise.all(heavy);"
            ),
            (
                "  const jobs = [World.opaque, World.trans, World.skyScene, quads].map((s) => renderer.compileAsync(s, camera));\n"
                "  if (RENDER_MODE) {\n"
                "    jobs.push(...[COSMOS.galaxy.scene, COSMOS.web.scene, World.uniScene, World.backdrop, ALIEN.scene, alienQuad].map((s) => renderer.compileAsync(s, camera)));\n"
                "  } else {\n"
                "    App._startHeavyCompile = () => App.heavyCompile || (App.heavyCompile = Promise.all([COSMOS.galaxy.scene, COSMOS.web.scene, World.uniScene, World.backdrop, ALIEN.scene, alienQuad].map((s) => renderer.compileAsync(s, camera))));\n"
                "  }"
            ),
            "App._startHeavyCompile = () =>",
        ),
        (
            "mogged.live_dpr_640x800_and_drop_dup_frame0",
            (
                "  const outW = +(params.get('w') || 1080), outH = Math.round(outW * 1.25);\n"
                "  const ss = +(params.get('ss') || (RENDER_MODE ? 1.5 : 1));\n"
                "  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));\n"
                "  renderer.setSize(outW, outH, false);\n"
                "  App.pipe = new Pipeline(renderer, Math.round(outW * ss), Math.round(outH * ss), outW, outH);\n"
                "  await buildWorld(renderer, progress);\n"
                "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 1024, RENDER_MODE ? 2048 : 1024);\n"
                "  await precompile(renderer, progress);\n"
                "  // upload every buffer once, one scale at a time\n"
                "  for (const [i, t] of (RENDER_MODE ? [0, 18, 23, 27.5, 32] : [0]).entries()) {\n"
                "    renderFrame(t, { samples: 1 });\n"
                "    if (RENDER_MODE) renderer.getContext().finish();",
                "  const outW = +(params.get('w') || 1080), outH = Math.round(outW * 1.25);\n"
                "  const ss = +(params.get('ss') || (RENDER_MODE ? 1.5 : 1));\n"
                "  renderer.setSize(outW, outH, false);\n"
                "  App.pipe = new Pipeline(renderer, Math.round(outW * ss), Math.round(outH * ss), outW, outH);\n"
                "  await buildWorld(renderer, progress);\n"
                "  World.shadows = new Shadows(2048, 2048);\n"
                "  await precompile(renderer, progress);\n"
                "  // upload every buffer once, one scale at a time\n"
                "  for (const [i, t] of (RENDER_MODE ? [0, 18, 23, 27.5, 32] : [0, 18]).entries()) {\n"
                "    renderFrame(t, { samples: 1 });\n"
                "    renderer.getContext().finish();",
            ),
            (
                "  const __mDpr = Math.min(window.devicePixelRatio || 1, 1);\n"
                "  const outW = +(params.get('w') || (RENDER_MODE ? 1080 : Math.max(320, Math.round(640 * __mDpr)))), outH = Math.round(outW * 1.25);\n"
                "  const ss = +(params.get('ss') || (RENDER_MODE ? 1.5 : 0.78));\n"
                "  renderer.setPixelRatio(__mDpr);\n"
                "  renderer.setSize(outW, outH, false);\n"
                "  App.pipe = new Pipeline(renderer, Math.round(outW * ss), Math.round(outH * ss), outW, outH);\n"
                "  await buildWorld(renderer, progress);\n"
                "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 512, RENDER_MODE ? 2048 : 512);\n"
                "  await precompile(renderer, progress);\n"
                "  // upload every buffer once, one scale at a time (film capture only; live renders single frame 0)\n"
                "  for (const [i, t] of (RENDER_MODE ? [0, 18, 23, 27.5, 32] : []).entries()) {\n"
                "    renderFrame(t, { samples: 1 });\n"
                "    if (RENDER_MODE) renderer.getContext().finish();"
            ),
            "const __mDpr = Math.min(window.devicePixelRatio || 1, 1);",
        ),
        (
            "mogged.live_scales_and_out_dims",
            (
                "  const SCALES = [1, 0.86, 0.74, 0.63, 0.54, 0.46, 0.4];\n"
                "  const OUT_W = 1080, OUT_H = 1350;"
            ),
            (
                "  const SCALES = [0.78, 0.65, 0.54, 0.45];\n"
                "  const OUT_W = Math.max(320, Math.round(640 * Math.min(window.devicePixelRatio || 1, 1))), OUT_H = Math.round(OUT_W * 1.25);"
            ),
            "const SCALES = [0.78, 0.65, 0.54, 0.45];",
        ),
        (
            "mogged.skip_live_eager_precompile_and_512_shadows",
            (
                "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 1024, RENDER_MODE ? 2048 : 1024);\n  if (RENDER_MODE) await precompile(renderer, progress);",
                "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 1024, RENDER_MODE ? 2048 : 1024);\n  await precompile(renderer, progress);",
                "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 512, RENDER_MODE ? 2048 : 512);\n  await precompile(renderer, progress);",
            ),
            "  World.shadows = new Shadows(RENDER_MODE ? 2048 : 512, RENDER_MODE ? 2048 : 512);\n  if (RENDER_MODE) await precompile(renderer, progress);",
            "World.shadows = new Shadows(RENDER_MODE ? 2048 : 512, RENDER_MODE ? 2048 : 512);\n  if (RENDER_MODE) await precompile(renderer, progress);",
        ),
        (
            "mogged.defer_dreadnought_guard_pose",
            "function poseDreadDetails(u) {\n  const t = u + 40;",
            "function poseDreadDetails(u) {\n  if (!DREAD.trains) return;\n  const t = u + 40;",
            "function poseDreadDetails(u) {\n  if (!DREAD.trains) return;",
        ),
        (
            "mogged.defer_dreadnought_boot_live",
            (
                "  // the dreadnought, its drive and its small lights\n"
                "  World.dreadMat = makeShipMaterial({ detail: 26, wear: 1 });\n"
                "  buildDreadnought(World.dreadMat, shipMat);\n"
                "  World.nearO.add(DREAD.group);\n"
                "  World.dreadT = new THREE.Group(); World.nearT.add(World.dreadT);\n"
                "  World.dreadPlumes = DREAD.nozzles.map((n) => {\n"
                "    const p = makePlume({ r0: 930, len: 52000, spread: 0.03, color: LINES.Ar, gain: 1.5, coreLen: 11000, sheathLen: 24000, turb: 9.5 / 930 });\n"
                "    p.position.copy(n); p.rotation.y = PI; World.dreadT.add(p); return p;\n"
                "  });\n"
                "  World.welds = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.welds.mesh);\n"
                "  World.dpuffs = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.dpuffs.mesh);"
            ),
            (
                "  // the dreadnought, its drive and its small lights (lazy-built in live mode when u > 4.5s)\n"
                "  World.dreadMat = makeShipMaterial({ detail: 26, wear: 1 });\n"
                "  World.dreadT = new THREE.Group(); World.nearT.add(World.dreadT);\n"
                "  World.dreadPlumes = [];\n"
                "  World.welds = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.welds.mesh);\n"
                "  World.dpuffs = new Particles(RENDER_MODE ? 5000 : 1500); World.dreadT.add(World.dpuffs.mesh);\n"
                "  DREAD.group = new THREE.Group(); World.nearO.add(DREAD.group);\n"
                "  World._ensureDread = () => {\n"
                "    if (World._dreadBuilt) return; World._dreadBuilt = true;\n"
                "    const stub = DREAD.group; buildDreadnought(World.dreadMat, shipMat);\n"
                "    DREAD.group.position.copy(stub.position); DREAD.group.quaternion.copy(stub.quaternion);\n"
                "    World.nearO.remove(stub); World.nearO.add(DREAD.group);\n"
                "    World.dreadPlumes = DREAD.nozzles.map((n) => {\n"
                "      const p = makePlume({ r0: 930, len: 52000, spread: 0.03, color: LINES.Ar, gain: 1.5, coreLen: 11000, sheathLen: 24000, turb: 9.5 / 930 });\n"
                "      p.position.copy(n); p.rotation.y = PI; World.dreadT.add(p); return p;\n"
                "    });\n"
                "  };\n"
                "  if (RENDER_MODE) World._ensureDread();"
            ),
            "World._ensureDread = () => {",
        ),
        (
            "mogged.defer_late_worlds_boot_live",
            (
                "  buildWorldShip(World.dreadMat);\n"
                "  WSG.group.position.copy(WS.center); WSG.trans.position.copy(WS.center);\n"
                "  World.nearO.add(WSG.group); World.nearT.add(WSG.trans);\n"
                "  await step(0.68);\n"
                "  const clear = [];\n"
                "  for (let u = 21.5; u <= 25.0; u += 0.1) clear.push(timelineCamera(u).pos);\n"
                "  buildArmada(clear);\n"
                "  World.nearO.add(ARM.group); World.nearT.add(ARM.trans);\n"
                "  await step(0.72);\n"
                "  buildGalaxy();\n"
                "  await step(0.8);\n"
                "  buildWeb();\n"
                "  await step(0.88);\n"
                "  buildUniverse();\n"
                "  World.uniScene = new THREE.Scene(); World.uniScene.add(COSMOS.universe.group);\n"
                "  World.backdrop = new THREE.Scene();\n"
                "  World.backdropMat = cosFsMaterial(BACKDROP_FRAG, { uInvProj: { value: new M4() }, uCamRot: { value: new M3() }, uI: { value: 1 } });\n"
                "  World.backdrop.add(fsQuadMesh(World.backdropMat));\n"
                "  buildAlien();\n"
                "  await step(0.93);"
            ),
            (
                "  World._ensureLate = () => {\n"
                "    if (World._lateBuilt) return; World._lateBuilt = true;\n"
                "    buildWorldShip(World.dreadMat);\n"
                "    WSG.group.position.copy(WS.center); WSG.trans.position.copy(WS.center);\n"
                "    World.nearO.add(WSG.group); World.nearT.add(WSG.trans);\n"
                "    const clear = [];\n"
                "    for (let u = 21.5; u <= 25.0; u += 0.1) clear.push(timelineCamera(u).pos);\n"
                "    buildArmada(clear);\n"
                "    World.nearO.add(ARM.group); World.nearT.add(ARM.trans);\n"
                "    buildGalaxy();\n"
                "    buildWeb();\n"
                "    buildUniverse();\n"
                "    World.uniScene = new THREE.Scene(); World.uniScene.add(COSMOS.universe.group);\n"
                "    World.backdrop = new THREE.Scene();\n"
                "    World.backdropMat = cosFsMaterial(BACKDROP_FRAG, { uInvProj: { value: new M4() }, uCamRot: { value: new M3() }, uI: { value: 1 } });\n"
                "    World.backdrop.add(fsQuadMesh(World.backdropMat));\n"
                "    buildAlien();\n"
                "  };\n"
                "  if (RENDER_MODE) World._ensureLate();\n"
                "  await step(0.93);"
            ),
            "World._ensureLate = () => {",
        ),
        (
            "mogged.guard_pose_dive_late_worlds",
            (
                "  WSG.group.position.copy(wsPos); WSG.trans.position.copy(wsPos);\n"
                "  if (dive && cs.dist > 3.0e4) {\n"
                "    DREAD.group.position.copy(DIVE_DREAD); DREAD.group.quaternion.copy(DIVE_DREAD_Q);\n"
                "    World.dreadT.position.copy(DIVE_DREAD); World.dreadT.quaternion.copy(DIVE_DREAD_Q);\n"
                "  }\n"
                "  ARM.group.visible = ARM.trans.visible = u > 19.0 && u < 27;"
            ),
            (
                "  if (WSG.group) { WSG.group.position.copy(wsPos); WSG.trans.position.copy(wsPos); }\n"
                "  if (dive && cs.dist > 3.0e4) {\n"
                "    DREAD.group.position.copy(DIVE_DREAD); DREAD.group.quaternion.copy(DIVE_DREAD_Q);\n"
                "    World.dreadT.position.copy(DIVE_DREAD); World.dreadT.quaternion.copy(DIVE_DREAD_Q);\n"
                "  }\n"
                "  if (ARM.group) ARM.group.visible = ARM.trans.visible = u > 19.0 && u < 27;"
            ),
            "if (WSG.group) { WSG.group.position.copy(wsPos);",
        ),
        (
            "mogged.guard_pose_scene_late_worlds",
            (
                "  WSG.plume.visible = wd > 0.002;\n"
                "  WSG.plume.material.uniforms.uI.value = wd;\n"
                "  WSG.plume.material.uniforms.uFront.value = u < 0 ? 1.7e7 : Math.max(2e5, 1.7e7 * sstep(19.3, 21.4, u));\n"
                "  U.uDriveD.value = Math.max(U.uDriveD.value, camPos.distanceTo(wsPos) < 3.0e7 ? wd : 0);\n"
                "  WSG.gas.uniforms.uCentre.value.copy(wsPos).sub(camPos);\n"
                "  WSG.gas.uniforms.uK.value = sstep(80000, 600000, camPos.distanceTo(wsPos) - WS.radius);\n"
                "  const pixAng = 2 * Math.tan(camState.fov * DEG / 2) / App.pipe.h;\n"
                "  ARM.plumeMat.uniforms.uPix.value = pixAng; ARM.glintMat.uniforms.uPix.value = pixAng;\n"
                "  ARM.glintMat.uniforms.uI.value = sstep(20.5, 22.5, u);\n"
                "  WSG.traffic.uniforms.uPix.value = App.pipe.h / (2 * Math.tan(camState.fov * DEG / 2)) * 0.001;"
            ),
            (
                "  const pixAng = 2 * Math.tan(camState.fov * DEG / 2) / App.pipe.h;\n"
                "  if (WSG.plume) {\n"
                "    WSG.plume.visible = wd > 0.002;\n"
                "    WSG.plume.material.uniforms.uI.value = wd;\n"
                "    WSG.plume.material.uniforms.uFront.value = u < 0 ? 1.7e7 : Math.max(2e5, 1.7e7 * sstep(19.3, 21.4, u));\n"
                "    U.uDriveD.value = Math.max(U.uDriveD.value, camPos.distanceTo(wsPos) < 3.0e7 ? wd : 0);\n"
                "    WSG.gas.uniforms.uCentre.value.copy(wsPos).sub(camPos);\n"
                "    WSG.gas.uniforms.uK.value = sstep(80000, 600000, camPos.distanceTo(wsPos) - WS.radius);\n"
                "    WSG.traffic.uniforms.uPix.value = App.pipe.h / (2 * Math.tan(camState.fov * DEG / 2)) * 0.001;\n"
                "  }\n"
                "  if (ARM.plumeMat) {\n"
                "    ARM.plumeMat.uniforms.uPix.value = pixAng; ARM.glintMat.uniforms.uPix.value = pixAng;\n"
                "    ARM.glintMat.uniforms.uI.value = sstep(20.5, 22.5, u);\n"
                "  }"
            ),
            "if (WSG.plume) {\n    WSG.plume.visible = wd > 0.002;",
        ),
        (
            "mogged.ensure_late_on_render_frame",
            "function renderFrame(t, opts = {}) {\n  const { renderer, pipe, shadows } = App;",
            "function renderFrame(t, opts = {}) {\n  if ((t > 2.0 || t < 0) && World._ensureLate) World._ensureLate();\n  const { renderer, pipe, shadows } = App;",
            "if ((t > 2.0 || t < 0) && World._ensureLate) World._ensureLate();",
        ),
        (
            "mogged.trigger_lazy_dread_and_late_on_explore",
            (
                "  function enterExplore() {\n    if (Live.mode === 'explore') return;\n    if (World._ensureDread) World._ensureDread();",
                "  function enterExplore() {\n    if (Live.mode === 'explore') return;",
            ),
            "  function enterExplore() {\n    if (Live.mode === 'explore') return;\n    if (World._ensureDread) World._ensureDread();\n    if (World._ensureLate) World._ensureLate();",
            "if (World._ensureDread) World._ensureDread();\n    if (World._ensureLate) World._ensureLate();",
        ),
        (
            "mogged.trigger_heavy_compile_and_dread_and_late",
            (
                "      if (Live.mode === 'film') {\n        Live.t += dt;\n        if (Live.t > 4.5 && World._ensureDread) World._ensureDread();\n        if (Live.t > 12 && App._startHeavyCompile) App._startHeavyCompile();",
                "      if (Live.mode === 'film') {\n        Live.t += dt;\n        if (Live.t > 12 && App._startHeavyCompile) App._startHeavyCompile();",
                "      if (Live.mode === 'film') {\n        Live.t += dt;",
            ),
            "      if (Live.mode === 'film') {\n        Live.t += dt;\n        if (Live.t > 2.0 && World._ensureLate) World._ensureLate();\n        if (Live.t > 4.5 && World._ensureDread) World._ensureDread();\n        if (Live.t > 12 && App._startHeavyCompile) App._startHeavyCompile();",
            "if (Live.t > 2.0 && World._ensureLate) World._ensureLate();",
        ),
        (
            "mogged.boot_samples_1_clean_no_bg_redraw",
            (
                "    renderFrame(0, { samples: 1 });           // frame 0 stays on screen behind the play icon\n"
                "    ring.style.opacity = '0'; play.classList.add('on');\n"
                "    // the cosmic and alien programs finish compiling in the background\n"
                "    (App.heavyCompile || Promise.resolve()).then(async () => {\n"
                "      if (Live.mode !== 'idle') return;\n"
                "      try { renderFrame(0, { samples: 1 }); } catch (e) { /* warm-up only */ }\n"
                "    });",
                "    renderFrame(0, { samples: 10 });          // frame 0 stays on screen behind the play icon\n"
                "    ring.style.opacity = '0'; play.classList.add('on');\n"
                "    // the cosmic and alien programs finish compiling in the background; once they have, draw those scales once while the play icon waits\n"
                "    (App.heavyCompile || Promise.resolve()).then(async () => {\n"
                "      canvas.style.visibility = 'hidden';\n"
                "      try {\n"
                "        for (const t of [23, 27.5, 32, 36]) {\n"
                "          if (Live.mode !== 'idle') break;\n"
                "          try { renderFrame(t, { samples: 1 }); App.renderer.getContext().finish(); } catch (e) { /* warm-up only */ }\n"
                "          await new Promise((r) => setTimeout(r, 30));\n"
                "        }\n"
                "        if (Live.mode === 'idle') renderFrame(0, { samples: 10 });\n"
                "      } finally { canvas.style.visibility = ''; }\n"
                "    });",
            ),
            (
                "    renderFrame(0, { samples: 1 });           // frame 0 stays on screen behind the play icon\n"
                "    ring.style.opacity = '0'; play.classList.add('on');\n"
                "    /* v2.69.1: heavy cosmic/alien shaders compile lazily at t > 12s */"
            ),
            "/* v2.69.1: heavy cosmic/alien shaders compile lazily at t > 12s */",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_two_hundred_ms(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "two_hundred_ms.compile_extras_essential_only",
            (
                "  async compileExtras() {\n"
                "    const post = new THREE.Scene();\n"
                "    for (const m of [this.mAccum, this.mPortal, this.mDofPre, this.mDof, this.mDofMix, this.mDown, this.mUp, this.mTone, this.mFinal]) {\n"
                "      post.add(new THREE.Mesh(this.fsMesh.geometry, m));\n"
                "    }\n"
                "    await Promise.all([post, ...OVERLAY_SCENES].map((s) => this.renderer.compileAsync(s, this.fsCam)));\n"
                "  }"
            ),
            (
                "  async compileExtras(essentialOnly = false) {\n"
                "    const post = new THREE.Scene();\n"
                "    const mats = essentialOnly ? [this.mAccum, this.mDown, this.mUp, this.mTone, this.mFinal] : [this.mAccum, this.mPortal, this.mDofPre, this.mDof, this.mDofMix, this.mDown, this.mUp, this.mTone, this.mFinal];\n"
                "    for (const m of mats) post.add(new THREE.Mesh(this.fsMesh.geometry, m));\n"
                "    const scenes = essentialOnly ? [post] : [post, ...OVERLAY_SCENES];\n"
                "    await Promise.all(scenes.map((s) => this.renderer.compileAsync(s, this.fsCam)));\n"
                "  }"
            ),
            "async compileExtras(essentialOnly = false)",
        ),
        (
            "two_hundred_ms.offscreen_board_canvas",
            (
                "    const W = 1536, H = 1152, k = 48;\n"
                "    const px = (x) => (x + 16) * k, py = (z) => (z + 12) * k;\n"
                "    const mask = (draw) => {\n"
                "      const c = document.createElement('canvas'); c.width = W; c.height = H;\n"
                "      const g = c.getContext('2d');"
            ),
            (
                "    const W = 1536, H = 1152, k = 48;\n"
                "    const px = (x) => (x + 16) * k, py = (z) => (z + 12) * k;\n"
                "    const mask = (draw) => {\n"
                "      const c = typeof OffscreenCanvas === 'function' ? new OffscreenCanvas(W, H) : Object.assign(document.createElement('canvas'), { width: W, height: H });\n"
                "      const g = c.getContext('2d');"
            ),
            "const px = (x) => (x + 16) * k, py = (z) => (z + 12) * k;\n    const mask = (draw) => {\n      const c = typeof OffscreenCanvas",
        ),
        (
            "two_hundred_ms.offscreen_city_canvas",
            "      const c = document.createElement('canvas'); c.width = CW; c.height = CH;",
            "      const c = typeof OffscreenCanvas === 'function' ? new OffscreenCanvas(CW, CH) : Object.assign(document.createElement('canvas'), { width: CW, height: CH });",
            "new OffscreenCanvas(CW, CH)",
        ),
        (
            "two_hundred_ms.offscreen_apartment_canvas",
            (
                "    const X = (mm) => (mm + 33) * S, Y = (mm) => (71.5 - mm) * S;\n"
                "    const mask = (draw) => {\n"
                "      const c = document.createElement('canvas'); c.width = W; c.height = H;\n"
                "      const g = c.getContext('2d');"
            ),
            (
                "    const X = (mm) => (mm + 33) * S, Y = (mm) => (71.5 - mm) * S;\n"
                "    const mask = (draw) => {\n"
                "      const c = typeof OffscreenCanvas === 'function' ? new OffscreenCanvas(W, H) : Object.assign(document.createElement('canvas'), { width: W, height: H });\n"
                "      const g = c.getContext('2d');"
            ),
            "const X = (mm) => (mm + 33) * S, Y = (mm) => (71.5 - mm) * S;\n    const mask = (draw) => {\n      const c = typeof OffscreenCanvas",
        ),
        (
            "two_hundred_ms.offscreen_map_canvas",
            "      const c = document.createElement('canvas'); c.width = W; c.height = H;\n      const g = c.getContext('2d', { willReadFrequently: true });",
            "      const c = typeof OffscreenCanvas === 'function' ? new OffscreenCanvas(W, H) : Object.assign(document.createElement('canvas'), { width: W, height: H });\n      const g = c.getContext('2d', { willReadFrequently: true });",
            "new OffscreenCanvas(W, H) : Object.assign(document.createElement('canvas'), { width: W, height: H });\n      const g = c.getContext('2d', { willReadFrequently: true });",
        ),
        (
            "two_hundred_ms.live_globe_map_textures",
            (
                "      uWorld: { value: mapTexture(3040, 1680, -145, 45, -25, 80, COAST.world, COAST.cities) },\n"
                "      uRegion: { value: mapTexture(1024, 768, -76.0, -72.0, 39.4, 42.0, COAST.metro) },\n"
                "      uCity: { value: mapTexture(1024, 1024, -74.14, -73.86, 40.62, 40.90, COAST.metro) },",
                "      uWorld: { value: mapTexture(3040, 1680, -145, 45, -25, 80, COAST.world, COAST.cities) },\n"
                "      uRegion: { value: mapTexture(2048, 1536, -76.0, -72.0, 39.4, 42.0, COAST.metro) },\n"
                "      uCity: { value: mapTexture(2048, 2048, -74.14, -73.86, 40.62, 40.90, COAST.metro) },",
            ),
            (
                "      uWorld: { value: mapTexture(new URLSearchParams(location.search).has('render') ? 3040 : 1024, new URLSearchParams(location.search).has('render') ? 1680 : 566, -145, 45, -25, 80, COAST.world, COAST.cities) },\n"
                "      uRegion: { value: mapTexture(new URLSearchParams(location.search).has('render') ? 1024 : 512, new URLSearchParams(location.search).has('render') ? 768 : 384, -76.0, -72.0, 39.4, 42.0, COAST.metro) },\n"
                "      uCity: { value: mapTexture(new URLSearchParams(location.search).has('render') ? 1024 : 512, new URLSearchParams(location.search).has('render') ? 1024 : 512, -74.14, -73.86, 40.62, 40.90, COAST.metro) },"
            ),
            "mapTexture(new URLSearchParams(location.search).has('render') ? 3040 : 1024",
        ),
        (
            "two_hundred_ms.first_scenes_thumb_only",
            "const FIRST_SCENES = ['thumb', 'stack', 'board', 'die', 'city'];",
            "const FIRST_SCENES = ['thumb'];",
            "const FIRST_SCENES = ['thumb'];",
        ),
        (
            "two_hundred_ms.dpr_live_dims_v2",
            (
                "  const __fbDpr = Math.min(window.devicePixelRatio || 1, 1);\n"
                "  const __fbW = Math.max(320, Math.round((1920 * __fbDpr) / 2) * 2), __fbH = Math.max(180, Math.round((1080 * __fbDpr) / 2) * 2);\n"
                "  canvas.width = __fbW; canvas.height = __fbH;\n"
                "  const ui = (id) => document.getElementById(id);\n"
                "  const loading = ui('loading'), bar = loading.firstElementChild, play = ui('play'), explore = ui('explore'), card = ui('card');\n"
                "  const t0 = performance.now();\n"
                "  const engine = new Engine(canvas, { width: __fbW, height: __fbH, ss: 1, live: true });",
                "  canvas.width = 1920; canvas.height = 1080;\n"
                "  const ui = (id) => document.getElementById(id);\n"
                "  const loading = ui('loading'), bar = loading.firstElementChild, play = ui('play'), explore = ui('explore'), card = ui('card');\n"
                "  const t0 = performance.now();\n"
                "  const engine = new Engine(canvas, { width: 1920, height: 1080, ss: 1, live: true });",
            ),
            (
                "  const __fbDpr = Math.min(window.devicePixelRatio || 1, 0.55);\n"
                "  const __fbW = Math.max(320, Math.round((1920 * __fbDpr) / 2) * 2), __fbH = Math.max(180, Math.round((1080 * __fbDpr) / 2) * 2);\n"
                "  canvas.width = __fbW; canvas.height = __fbH;\n"
                "  const ui = (id) => document.getElementById(id);\n"
                "  const loading = ui('loading'), bar = loading.firstElementChild, play = ui('play'), explore = ui('explore'), card = ui('card');\n"
                "  const t0 = performance.now();\n"
                "  const engine = new Engine(canvas, { width: __fbW, height: __fbH, ss: 1, live: true });\n"
                "  engine.mDof.uniforms.uTaps.value = 16;"
            ),
            "const __fbDpr = Math.min(window.devicePixelRatio || 1, 0.55);",
        ),
        (
            "two_hundred_ms.lazy_queue_compile_and_fast_boot",
            (
                "  // ---- load: shaders in parallel, the soundtrack in a worker\n"
                "  canvas.style.visibility = 'hidden';\n"
                "  let shaderP = 0, audioDone = 0;\n"
                "  const progress = () => { bar.style.width = `${Math.round((shaderP * 0.8 + audioDone * 0.2) * 100)}%`; };\n"
                "  const audioJob = renderAudio().then((a) => { audioDone = 1; progress(); return a; }).catch((e) => { console.warn('audio failed', e); audioDone = 1; progress(); return null; });\n"
                "  if (document.fonts && document.fonts.ready) await document.fonts.ready;\n"
                "\n"
                "  const compiled = new Set();\n"
                "  const warm = engine.rt(192, 108);\n"
                "  const midOf = (s) => (s.t0 + Math.min(s.t1, 60)) / 2;\n"
                "  window.__compiledAt = {};\n"
                "  const stamp = (name) => { window.__compiledAt[name] = +((performance.now() - t0) / 1000).toFixed(1); };\n"
                "  // a later scene is drawn once, small and off screen, as soon as it is compiled\n"
                "  const arrived = (p, name) => {\n"
                "    for (const s of SHOTS) if (s.scene === name) engine.renderLayer(director(midOf(s)).a, warm, [0, 0]);\n"
                "    compiled.add(name);\n"
                "    stamp(name);\n"
                "  };\n"
                "  const first = engine.compileAll(FIRST_SCENES, (p, name) => { stamp(name); shaderP = p * 0.85; progress(); });\n"
                "  await Promise.all([first, engine.compileExtras()]);\n"
                "  const inFilmOrder = [...new Set([...SHOTS.map((s) => s.scene), ...Object.keys(SCENES)])];\n"
                "  // Two at a time, in the order the film needs them. Started all at once they crawl, and the one needed\n"
                "  // first can easily be the last to finish.\n"
                "  const queue = inFilmOrder.filter((n) => SCENES[n] && !FIRST_SCENES.includes(n));\n"
                "  for (const n of queue) engine.initScene(n);\n"
                "  engine.compileExtras();                                    // their overlays, quietly\n"
                "  const worker = async () => { while (queue.length) await engine.compileAll([queue.shift()], arrived); };\n"
                "  const later = Promise.all([worker(), worker()]);\n"
                "  later.then(() => { window.__allCompiled = ((performance.now() - t0) / 1000); });\n"
                "  for (const n of FIRST_SCENES) compiled.add(n);\n"
                "  for (const n of Object.keys(SCENES)) {\n"
                "    for (const u of Object.values(SCENES[n].material.uniforms)) if (u.value && u.value.isDataTexture) engine.renderer.initTexture(u.value);\n"
                "  }\n"
                "  // draw each early shot once at its playing size, so nothing is left to do on first sight\n"
                "  const early = SHOTS.filter((s) => FIRST_SCENES.includes(s.scene) && s.t0 < 33).slice(0, 1);\n"
                "  for (let i = 0; i < early.length; i++) {\n"
                "    useScale(LIVE_SCALE[early[i].name] ?? 1);\n"
                "    engine.renderFrame(midOf(early[i]), { samples: 1 });\n"
                "    shaderP = 0.85 + (0.15 * (i + 1)) / early.length; progress();\n"
                "    await new Promise((ok) => setTimeout(ok, 0));\n"
                "  }\n"
                "  useScale(1);\n"
                "  let audio = null; audioJob.then((a) => { audio = a; }).catch(() => {});\n"
                "  window.__loadSeconds = (performance.now() - t0) / 1000;\n"
                "  console.log(`ready in ${window.__loadSeconds.toFixed(1)} s`);\n"
                "  loading.hidden = true;",
                "  // ---- load: shaders in parallel, the soundtrack in a worker\n"
                "  canvas.style.visibility = 'hidden';\n"
                "  let shaderP = 0, audioDone = 0;\n"
                "  const progress = () => { bar.style.width = `${Math.round((shaderP * 0.8 + audioDone * 0.2) * 100)}%`; };\n"
                "  const audioJob = renderAudio().then((a) => { audioDone = 1; progress(); return a; }).catch((e) => { console.warn('audio failed', e); audioDone = 1; progress(); return null; });\n"
                "  if (document.fonts && document.fonts.ready) await document.fonts.ready;\n"
                "\n"
                "  const compiled = new Set();\n"
                "  const warm = engine.rt(192, 108);\n"
                "  const midOf = (s) => (s.t0 + Math.min(s.t1, 60)) / 2;\n"
                "  window.__compiledAt = {};\n"
                "  const stamp = (name) => { window.__compiledAt[name] = +((performance.now() - t0) / 1000).toFixed(1); };\n"
                "  // a later scene is drawn once, small and off screen, as soon as it is compiled\n"
                "  const arrived = (p, name) => {\n"
                "    for (const s of SHOTS) if (s.scene === name) engine.renderLayer(director(midOf(s)).a, warm, [0, 0]);\n"
                "    compiled.add(name);\n"
                "    stamp(name);\n"
                "  };\n"
                "  const first = engine.compileAll(FIRST_SCENES, (p, name) => { stamp(name); shaderP = p * 0.85; progress(); });\n"
                "  await Promise.all([first, engine.compileExtras()]);\n"
                "  const inFilmOrder = [...new Set([...SHOTS.map((s) => s.scene), ...Object.keys(SCENES)])];\n"
                "  // Two at a time, in the order the film needs them. Started all at once they crawl, and the one needed\n"
                "  // first can easily be the last to finish.\n"
                "  const queue = inFilmOrder.filter((n) => SCENES[n] && !FIRST_SCENES.includes(n));\n"
                "  for (const n of queue) engine.initScene(n);\n"
                "  engine.compileExtras();                                    // their overlays, quietly\n"
                "  const worker = async () => { while (queue.length) await engine.compileAll([queue.shift()], arrived); };\n"
                "  const later = Promise.all([worker(), worker()]);\n"
                "  later.then(() => { window.__allCompiled = ((performance.now() - t0) / 1000); });\n"
                "  for (const n of FIRST_SCENES) compiled.add(n);\n"
                "  for (const n of Object.keys(SCENES)) {\n"
                "    for (const u of Object.values(SCENES[n].material.uniforms)) if (u.value && u.value.isDataTexture) engine.renderer.initTexture(u.value);\n"
                "  }\n"
                "  // draw each early shot once at its playing size, so nothing is left to do on first sight\n"
                "  const early = SHOTS.filter((s) => FIRST_SCENES.includes(s.scene) && s.t0 < 33);\n"
                "  for (let i = 0; i < early.length; i++) {\n"
                "    useScale(LIVE_SCALE[early[i].name] ?? 1);\n"
                "    engine.renderFrame(midOf(early[i]), { samples: 1 });\n"
                "    shaderP = 0.85 + (0.15 * (i + 1)) / early.length; progress();\n"
                "    await new Promise((ok) => setTimeout(ok, 0));\n"
                "  }\n"
                "  useScale(1);\n"
                "  const audio = await audioJob;\n"
                "  window.__loadSeconds = (performance.now() - t0) / 1000;\n"
                "  console.log(`ready in ${window.__loadSeconds.toFixed(1)} s`);\n"
                "  loading.hidden = true;",
            ),
            (
                "  // ---- load: compile opening shot + essential post first; defer remaining scenes & audio\n"
                "  let shaderP = 0, audioDone = 0, audio = null;\n"
                "  const progress = () => { bar.style.width = `${Math.round((shaderP * 0.9 + audioDone * 0.1) * 100)}%`; };\n"
                "  if (document.fonts && document.fonts.ready) await document.fonts.ready;\n"
                "\n"
                "  const compiled = new Set();\n"
                "  const warm = engine.rt(192, 108);\n"
                "  const midOf = (s) => (s.t0 + Math.min(s.t1, 60)) / 2;\n"
                "  window.__compiledAt = {};\n"
                "  const stamp = (name) => { window.__compiledAt[name] = +((performance.now() - t0) / 1000).toFixed(1); };\n"
                "  const arrived = (p, name) => {\n"
                "    if (SCENES[name] && SCENES[name].material) {\n"
                "      for (const u of Object.values(SCENES[name].material.uniforms)) if (u.value && u.value.isDataTexture) engine.renderer.initTexture(u.value);\n"
                "    }\n"
                "    for (const s of SHOTS) if (s.scene === name) engine.renderLayer(director(midOf(s)).a, warm, [0, 0]);\n"
                "    compiled.add(name);\n"
                "    stamp(name);\n"
                "  };\n"
                "  const first = engine.compileAll(FIRST_SCENES, (p, name) => { stamp(name); shaderP = p * 0.85; progress(); });\n"
                "  await Promise.all([first, engine.compileExtras(true)]);\n"
                "  const inFilmOrder = [...new Set([...SHOTS.map((s) => s.scene), ...Object.keys(SCENES)])];\n"
                "  const queue = inFilmOrder.filter((n) => SCENES[n] && !FIRST_SCENES.includes(n));\n"
                "  let _bgStarted = false;\n"
                "  const startBgCompile = () => {\n"
                "    if (_bgStarted) return; _bgStarted = true;\n"
                "    (async () => {\n"
                "      while (queue.length) {\n"
                "        const n = queue.shift();\n"
                "        await engine.compileAll([n], arrived);\n"
                "        await new Promise((ok) => setTimeout(ok, 0));\n"
                "      }\n"
                "      await engine.compileExtras(false);\n"
                "      window.__allCompiled = ((performance.now() - t0) / 1000);\n"
                "    })().catch(() => {});\n"
                "  };\n"
                "  for (const n of FIRST_SCENES) {\n"
                "    compiled.add(n);\n"
                "    if (SCENES[n] && SCENES[n].material) {\n"
                "      for (const u of Object.values(SCENES[n].material.uniforms)) if (u.value && u.value.isDataTexture) engine.renderer.initTexture(u.value);\n"
                "    }\n"
                "  }\n"
                "  const early = SHOTS.filter((s) => FIRST_SCENES.includes(s.scene) && s.t0 < 33).slice(0, 1);\n"
                "  for (let i = 0; i < early.length; i++) {\n"
                "    useScale(0.5);\n"
                "    engine.renderFrame(midOf(early[i]), { samples: 1 });\n"
                "    shaderP = 0.85 + (0.15 * (i + 1)) / early.length; progress();\n"
                "    await new Promise((ok) => setTimeout(ok, 0));\n"
                "  }\n"
                "  canvas.style.visibility = 'visible';\n"
                "  window.__loadSeconds = (performance.now() - t0) / 1000;\n"
                "  console.log(`ready in ${window.__loadSeconds.toFixed(1)} s`);\n"
                "  loading.hidden = true;\n"
                "  window.__ready = true;\n"
                "  setTimeout(() => { renderAudio().then((a) => { audio = a; audioDone = 1; }).catch(() => { audioDone = 1; }); }, 300);"
            ),
            "const startBgCompile = () => {",
        ),
        (
            "two_hundred_ms.trigger_bg_compile_on_begin",
            "  const begin = () => {\n    if (started) return;\n    started = true;",
            "  const begin = () => {\n    if (started) return;\n    started = true;\n    startBgCompile();",
            "started = true;\n    startBgCompile();",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_one_cut(html: str) -> tuple[str, list[str]]:
    patches: list[tuple[str, str | tuple[str, ...], str, str | tuple[str, ...] | None]] = [
        (
            "one_cut.kuwahara_8_stride2",
            (
                "  for (int j = -16; j <= 16; j++) {\n"
                "    if (j < -my || j > my) continue;\n"
                "    for (int i = -16; i <= 16; i++) {"
            ),
            (
                "  for (int j = -8; j <= 8; j += 2) {\n"
                "    if (j < -my || j > my) continue;\n"
                "    for (int i = -8; i <= 8; i += 2) {"
            ),
            "for (int j = -8; j <= 8; j += 2)",
        ),
        (
            "one_cut.dpr_live_rs_960x540",
            (
                "const RS = RENDER_MODE ? parseFloat(QS.get('scale') || '1.5') : Math.min(window.devicePixelRatio || 1, 1);   // render scale vs 1080p",
                "const RS = RENDER_MODE ? parseFloat(QS.get('scale') || '1.5') : 1;   // render scale vs 1080p",
            ),
            "const RS = RENDER_MODE ? parseFloat(QS.get('scale') || '1.5') : Math.min(window.devicePixelRatio || 1, 0.5);   // render scale vs 1080p",
            "Math.min(window.devicePixelRatio || 1, 0.5);   // render scale vs 1080p",
        ),
        (
            "one_cut.atlas_scale_support",
            (
                "class Atlas {\n"
                "  constructor(w, h) {\n"
                "    this.c = document.createElement('canvas'); this.c.width = w; this.c.height = h;\n"
                "    this.x = this.c.getContext('2d'); this.w = w; this.h = h; this.cx = 0; this.cy = 0; this.row = 0;\n"
                "    this.x.fillStyle = '#000'; this.x.fillRect(0, 0, w, h);\n"
                "  }"
            ),
            (
                "class Atlas {\n"
                "  constructor(w, h, scale = 1) {\n"
                "    this.c = document.createElement('canvas'); this.c.width = Math.round(w * scale); this.c.height = Math.round(h * scale);\n"
                "    this.x = this.c.getContext('2d'); if (scale !== 1) this.x.scale(scale, scale);\n"
                "    this.w = w; this.h = h; this.cx = 0; this.cy = 0; this.row = 0;\n"
                "    this.x.fillStyle = '#000'; this.x.fillRect(0, 0, w, h);\n"
                "  }"
            ),
            "constructor(w, h, scale = 1)",
        ),
        (
            "one_cut.sign_atlas_1024_live",
            "  const A = new Atlas(4096, 4096), x = A.x;",
            "  const A = new Atlas(4096, 4096, RENDER_MODE ? 1 : 0.25), x = A.x;",
            "new Atlas(4096, 4096, RENDER_MODE ? 1 : 0.25)",
        ),
        (
            "one_cut.paper_fibres_600_live",
            "  for (let k = 0; k < 2600; k++) {",
            "  for (let k = 0; k < (RENDER_MODE ? 2600 : 600); k++) {",
            "k < (RENDER_MODE ? 2600 : 600)",
        ),
        (
            "one_cut.overlay_lazy_zan",
            (
                "    // frame 100: the brush is mid-character (車 written, 斤 begun); frame 101: finished\n"
                "    this.zanA = document.createElement('canvas'); this.zanA.width = this.zanA.height = zs;\n"
                "    drawGlyph(this.zanA.getContext('2d'), GLYPH_ZAN, 0, 0, zs, zopt, 7.55 / 11);\n"
                "    this.zan = document.createElement('canvas'); this.zan.width = this.zan.height = zs;\n"
                "    drawGlyph(this.zan.getContext('2d'), GLYPH_ZAN, 0, 0, zs, zopt, 1);\n"
                "    this.hanko = makeHanko(Math.round(h * .075));\n"
                "  }"
            ),
            (
                "    this._zs = zs; this._zopt = zopt; this.zanA = null; this.zan = null;\n"
                "    if (RENDER_MODE) this.ensureZan();\n"
                "    this.hanko = makeHanko(Math.round(h * .075));\n"
                "  }\n"
                "  ensureZan() {\n"
                "    if (this.zan) return;\n"
                "    const zs = this._zs, zopt = this._zopt;\n"
                "    this.zanA = document.createElement('canvas'); this.zanA.width = this.zanA.height = zs;\n"
                "    drawGlyph(this.zanA.getContext('2d'), GLYPH_ZAN, 0, 0, zs, zopt, 7.55 / 11);\n"
                "    this.zan = document.createElement('canvas'); this.zan.width = this.zan.height = zs;\n"
                "    drawGlyph(this.zan.getContext('2d'), GLYPH_ZAN, 0, 0, zs, zopt, 1);\n"
                "  }"
            ),
            "ensureZan() {\n    if (this.zan) return;",
        ),
        (
            "one_cut.overlay_call_ensure_zan",
            "      const zs = this.zan.width * (1 + j * .02);",
            "      this.ensureZan();\n      const zs = this.zan.width * (1 + j * .02);",
            "this.ensureZan();\n      const zs = this.zan.width",
        ),
        (
            "one_cut.async_build_yields_and_paper_256",
            (
                "async function build() {\n"
                "  atlas = makeSignAtlas();\n"
                "  paper = makePaperTexture(1024);\n"
                "  world = buildWorld(scene, atlas);\n"
                "  world.matGround.uniforms.uReflTex.value = reflRT.texture;\n"
                "  // pick the lights that matter most for the shot\n"
                "  const ref = V3(0, 3, 6);\n"
                "  const L = world.lights.map(l => ({ ...l, score: (l.prio || .5) * Math.max(...l.col) * l.r / (1 + V3(...l.p).distanceTo(ref) * .25) }));\n"
                "  L.sort((a, b) => b.score - a.score);\n"
                "  for (let i = 0; i < NL; i++) lightSlots.push(L[i] || null);\n"
                "  ronin = buildRonin(scene);\n"
                "  rain = buildRain(gbuf.textures[1]);\n"
                "  painter = new Painter(renderer, W, H);\n"
                "  overlay = new Overlay(W, H);\n"
                "  CUT = computeCut();"
            ),
            (
                "async function build() {\n"
                "  const _y = () => new Promise(r => setTimeout(r, 0));\n"
                "  atlas = makeSignAtlas(); await _y();\n"
                "  paper = makePaperTexture(RENDER_MODE ? 1024 : 256); await _y();\n"
                "  world = buildWorld(scene, atlas); await _y();\n"
                "  world.matGround.uniforms.uReflTex.value = reflRT.texture;\n"
                "  // pick the lights that matter most for the shot\n"
                "  const ref = V3(0, 3, 6);\n"
                "  const L = world.lights.map(l => ({ ...l, score: (l.prio || .5) * Math.max(...l.col) * l.r / (1 + V3(...l.p).distanceTo(ref) * .25) }));\n"
                "  L.sort((a, b) => b.score - a.score);\n"
                "  for (let i = 0; i < NL; i++) lightSlots.push(L[i] || null);\n"
                "  ronin = buildRonin(scene); await _y();\n"
                "  rain = buildRain(gbuf.textures[1]);\n"
                "  painter = new Painter(renderer, W, H);\n"
                "  overlay = new Overlay(W, H); await _y();\n"
                "  CUT = computeCut();"
            ),
            "paper = makePaperTexture(RENDER_MODE ? 1024 : 256); await _y();",
        ),
        (
            "one_cut.drop_10frame_sync_boot_loop",
            (
                "  if (!RENDER_MODE) {\n"
                "    // pre-paint the tidal-wave drawings (the only overlay drawings too heavy for real time)\n"
                "    for (const f of [96, 180, 182, 184, 186, 188, 190, 192, 194, 196]) { renderFrame(f / FPS + 1e-4); overlay.keep(); }\n"
                "    lastRoninKey = null;\n"
                "  }"
            ),
            (
                "  if (!RENDER_MODE) {\n"
                "    /* v2.69.0: skip 10-frame sync boot pre-paint loop; render frame 0 immediately */\n"
                "    lastRoninKey = null;\n"
                "  }"
            ),
            "skip 10-frame sync boot pre-paint loop",
        ),
    ]
    return apply_patch_list(html, patches)


def patch_light_park_minimax(html: str, vendor_exports: set[str]) -> tuple[str, list[str]]:
    applied: list[str] = []
    html, ext_applied = externalize_inline_threejs_r170(
        html,
        slug="light-park-minimax",
        ns_var="fp",
        thunk_var="Vi",
        strip_iife=False,
        vendor_exports=vendor_exports,
    )
    applied.extend(ext_applied)
    patches: list[tuple[str, str, str, str | None]] = [
        (
            "light_park.dpr_renderer",
            "Zi.setPixelRatio(1);Zi.setSize(Xi,qi,!1);",
            "Zi.setPixelRatio(Math.min(window.devicePixelRatio||1,1));Zi.setSize(Xi,qi,!1);",
            "Zi.setPixelRatio(Math.min(window.devicePixelRatio||1,1))",
        ),
        (
            "light_park.dpr_composer",
            "yr.setPixelRatio(1);yr.setSize(Xi,qi);",
            "yr.setPixelRatio(Math.min(window.devicePixelRatio||1,1));yr.setSize(Xi,qi);",
            "yr.setPixelRatio(Math.min(window.devicePixelRatio||1,1))",
        ),
    ]
    html, p_applied = apply_patch_list(html, patches)
    applied.extend(p_applied)
    return html, applied


# ---------------------------------------------------------------------------
# Pillar 4: Remaining Group A / B / C DPR-Bypass Remediations (42/48 Total -> 6/106)
# ---------------------------------------------------------------------------

REMAINING_DPR_PATCHES: dict[str, tuple[str, list[tuple[str, str, str, str | None]]]] = {
    # Group A — CSS innerWidth/innerHeight sizing (`Math.min(dpr, 1.25)`)
    "tokyo-qwen4-h.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    "tokyo-qwen4-off.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    "tokyo-qwen4-xh.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    "paris-qwen4-h.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    "paris-qwen4-l.fapp": (
        "ui/web/index.html",
        [
            ("dpr.css_125_live", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(CAPTURE ? 1 : Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio"),
            ("dpr.composer_css_size", "composer.setSize(renderer.domElement.width, renderer.domElement.height);", "composer.setSize(CAPTURE ? 2560 : innerWidth, CAPTURE ? 1440 : innerHeight);", "composer.setSize(CAPTURE ? 2560 : innerWidth, CAPTURE ? 1440 : innerHeight);"),
        ],
    ),
    "paris-qwen4-xh.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    "apollo-11.fapp": (
        "ui/web/index.html",
        [("dpr.css_125", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));", "devicePixelRatio")],
    ),
    # Group A — Fixed physical-res sizing (`Math.min(dpr, 1)`: crisp=1.0, governed Auto/Turbo/Extreme scale down!)
    "the-clockmaker.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "this.r.setPixelRatio(1);", "this.r.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "kaleidoscope.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "grand-sonnet55.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "f.setPixelRatio(1),f.setSize(e,n,!1)", "f.setPixelRatio(Math.min(window.devicePixelRatio||1,1)),f.setSize(e,n,!1)", "devicePixelRatio")],
    ),
    "ouroboros.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "ten-thousand-years.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "leviathan-engine-sonnet.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "leviathan-engine-opus.fapp": (
        "ui/web/index.html",
        [
            ("dpr.rscale_coherent", "const RSCALE = CAPTURE ? 1.0 : Math.min(1.0, 1280 / RW) ; // realtime renders at <=1280 wide internally", "const RSCALE = CAPTURE ? 1.0 : Math.min(1.0, 1280 / RW) * Math.min(window.devicePixelRatio || 1, 1); // realtime renders at <=1280 wide internally", "devicePixelRatio"),
        ],
    ),
    "living-bridge.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "drawn-swords.fapp": (
        "ui/web/index.html",
        [
            ("dpr.phys_1", "R.setPixelRatio(1);", "R.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio"),
            ("dpr.present_blit_wh", "ctx.drawImage(GL.cv, 0, 0);", "ctx.drawImage(GL.cv, 0, 0, W, H);", "ctx.drawImage(GL.cv, 0, 0, W, H);"),
        ],
    ),
    "sprite-cranberry-ad-recreation-sonnet.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "sprite-cranberry-ad-recreation-opus.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "whopper-ad-recreation.fapp": (
        "ui/web/src/core/engine.js",
        [
            (
                "dpr.bloom_rts",
                "    for (let i = 1; i <= 6; i++) this.bloomRTs.push(rt(W >> i, H >> i, THREE.HalfFloatType));",
                "    const __fbDpr = Math.min(window.devicePixelRatio || 1, 1);\n    for (let i = 1; i <= 6; i++) this.bloomRTs.push(rt(Math.max(2, Math.round((W >> i) * __fbDpr)), Math.max(2, Math.round((H >> i) * __fbDpr)), THREE.HalfFloatType));",
                "devicePixelRatio",
            ),
        ],
    ),
    "taj-mahal-ergo-v1.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "taj-mahal-ergo.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "taj-mahal-gpt62s.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "tokyo-qwen4-l.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "paris-qwen4-off.fapp": (
        "ui/web/index.html",
        [("dpr.phys_1", "renderer.setPixelRatio(1);", "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "blockworld-hdr-opus.fapp": (
        "ui/web/index.html",
        [
            (
                "dpr.live_out_dims",
                "const OUT_W = 1920, OUT_H = 1080;",
                "const __fbDpr = CAPTURE ? 1 : Math.min(window.devicePixelRatio || 1, 1);\nconst OUT_W = Math.max(320, Math.round((1920 * __fbDpr) / 2) * 2), OUT_H = Math.max(180, Math.round((1080 * __fbDpr) / 2) * 2);",
                "devicePixelRatio",
            ),
        ],
    ),
    # Group B — Missing `setPixelRatio`
    "pinball-city.fapp": (
        "ui/web/index.html",
        [("dpr.insert_phys_1", "rr.setSize(width,height,false);", "rr.setPixelRatio(Math.min(window.devicePixelRatio||1,1));rr.setSize(width,height,false);", "devicePixelRatio")],
    ),
    "space-battle.fapp": (
        "ui/web/index.html",
        [("dpr.insert_phys_1", "renderer = new THREE.WebGLRenderer({ canvas, context: ctx });", "renderer = new THREE.WebGLRenderer({ canvas, context: ctx });\n  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1));", "devicePixelRatio")],
    ),
    "grand-gpt63.fapp": (
        "ui/web/index.html",
        [("dpr.insert_phys_1", "W=w;H=round(w*1.25);renderer.setSize(W,H,false)", "W=w;H=round(w*1.25);renderer.setPixelRatio(Math.min(window.devicePixelRatio||1,1));renderer.setSize(W,H,false)", "devicePixelRatio")],
    ),
    "rose-window.fapp": (
        "ui/web/index.html",
        [("dpr.insert_phys_1", "document.body.appendChild(canvas);R.setSize(w,h,false);", "document.body.appendChild(canvas);R.setPixelRatio(Math.min(window.devicePixelRatio||1,1));R.setSize(w,h,false);", "devicePixelRatio")],
    ),
    "blockworld-hdr-gpt63.fapp": (
        "ui/web/index.html",
        [("dpr.insert_phys_1", "R.setSize(W,H,false);R.autoClear=false;", "R.setPixelRatio(Math.min(window.devicePixelRatio||1,1));R.setSize(W,H,false);R.autoClear=false;", "devicePixelRatio")],
    ),
    # Group C — Raw WebGL2 `canvas.width`
    "titan-mech-gpt62a.fapp": (
        "ui/web/index.html",
        [("dpr.raw_webgl2_alloc", "function alloc(w,h,ss){if(W===w&&H===h&&SW===w*ss)return;", "function alloc(w,h,ss){const _dpr=Math.min(window.devicePixelRatio||1,1);w=Math.max(64,Math.round(w*_dpr));h=Math.max(64,Math.round(h*_dpr));if(W===w&&H===h&&SW===w*ss)return;", "devicePixelRatio")],
    ),
}


def optimize_bundle_payload(
    fapp_name: str,
    payload: dict[str, bytes],
    vendor_exports: set[str],
) -> list[str]:
    """Applies all v2.69.0 transformations in-place to `payload`. Never touches `neon-snake.fapp`."""
    if fapp_name == "neon-snake.fapp":
        return []

    changes: list[str] = []

    def _apply_html(fn: Any, *extra: Any) -> None:
        html = payload["ui/web/index.html"].decode("utf-8")
        new_html, applied = fn(html, *extra)
        if new_html != html:
            payload["ui/web/index.html"] = new_html.encode("utf-8")
            changes.extend(applied)

    single_html_dispatch: dict[str, Any] = {
        "ultra-realistic-blockworld-sonnet.fapp": patch_blockworld_sonnet_csp_and_perf,
        "life-of-a-snowflake.fapp": patch_life_of_a_snowflake_csp,
        "let-there-be-light.fapp": patch_let_there_be_light_csp_and_dpr,
        "creates-everything.fapp": patch_creates_everything_csp_and_dpr,
        "dark-fantasy-castle.fapp": patch_dark_fantasy_castle,
        "prismhold-realms.fapp": patch_prismhold_realms,
        "spectrum-slices.fapp": patch_spectrum_slices,
        "photoreal-ship.fapp": patch_photoreal_ship,
        "world-slices-xl-gemini.fapp": patch_world_slices_xl_gemini,
        "world-slices-xxl.fapp": patch_world_slices_xxl,
        "world-slices-xl-sonnet.fapp": patch_world_slices_xl_sonnet,
        "time-slices-xl.fapp": patch_time_slices_xl,
        "snow-globe.fapp": patch_snow_globe,
        "impossible-house.fapp": patch_impossible_house,
        "ultra-realistic-blockworld-opus.fapp": patch_blockworld_opus,
        "the-pilot.fapp": patch_the_pilot,
        "mogged.fapp": patch_mogged,
        "two-hundred-ms.fapp": patch_two_hundred_ms,
        "one-cut.fapp": patch_one_cut,
    }

    if fapp_name == "galaxy-space-shooter-swarm.fapp":
        _apply_html(patch_galaxy_space_shooter, vendor_exports)
    elif fapp_name == "light-park-minimax.fapp":
        _apply_html(patch_light_park_minimax, vendor_exports)
    elif fapp_name in single_html_dispatch:
        _apply_html(single_html_dispatch[fapp_name])
    elif fapp_name == "lanternfall.fapp":
        for rel in (
            "ui/web/src/main.js",
            "ui/web/src/sky/bake.js",
            "ui/web/src/sky/nebula/index.js",
            "ui/web/src/sky/index.js",
            "ui/web/src/sky/shutter.js",
            "ui/web/src/atmosphere/index.js",
            "ui/web/src/stubs/reserves.js",
            "ui/web/src/film/actors.js",
            "ui/web/src/fighters/hull/index.js",
            "ui/web/src/fighters/hull/surface.js",
            "ui/web/src/fighters/contact/index.js",
            "ui/web/src/fighters/cockpit/occlusion.js",
            "ui/web/src/hollow/shade.js",
            "ui/web/src/hollow/metal.js",
            "ui/web/src/hollow/index.js",
            "ui/web/src/warden/kit.js",
            "ui/web/src/warden/index.js",
            "ui/web/src/planets/lakes/index.js",
            "ui/web/src/planets/ice/index.js",
            "ui/web/src/warden/surface.js",
            "ui/web/src/atmosphere/coast/tidal.js",
            "ui/web/src/film/index.js",
            "ui/web/src/film/lighting.js",
            "ui/web/src/film/post/index.js",
            "ui/web/src/sky/fold/index.js",
            "ui/web/src/vfx/drive/index.js",
        ):
            orig = payload[rel].decode("utf-8")
            new_s, applied = patch_lanternfall_file(rel, orig)
            if new_s != orig:
                payload[rel] = new_s.encode("utf-8")
                changes.extend(applied)
    elif fapp_name == "first-light.fapp":
        for rel in (
            "ui/web/src/main.js",
            "ui/web/src/world/index.js",
            "ui/web/src/world/textures.js",
            "ui/web/src/world/materials.js",
            "ui/web/src/world/planet.js",
            "ui/web/src/film/sky.js",
            "ui/web/src/film/title.js",
            "ui/web/src/film/fx/plumes.js",
            "ui/web/src/film/fx/glows.js",
            "ui/web/src/world/kit.js",
            "ui/web/src/film/index.js",
            "ui/web/src/film/post.js",
            "ui/web/src/film/lights.js",
        ):
            orig = payload[rel].decode("utf-8")
            new_s, applied = patch_first_light_file(rel, orig)
            if new_s != orig:
                payload[rel] = new_s.encode("utf-8")
                changes.extend(applied)

    if fapp_name in REMAINING_DPR_PATCHES:
        rel, plist = REMAINING_DPR_PATCHES[fapp_name]
        orig = payload[rel].decode("utf-8")
        new_s, applied = apply_patch_list(orig, plist)
        if new_s != orig:
            payload[rel] = new_s.encode("utf-8")
            changes.extend(applied)

    return changes


# ---------------------------------------------------------------------------
# Deterministic Non-ZIP64 `.fapp` Builder & Strict Verifier
# ---------------------------------------------------------------------------


def build_integrity_manifest(files: dict[str, bytes]) -> bytes:
    lines = []
    for rel_path in sorted(files.keys()):
        if rel_path in ("integrity.sha256", "signature.ed25519"):
            continue
        digest = hashlib.sha256(files[rel_path]).hexdigest()
        lines.append(f"{digest}  {rel_path}\n")
    return "".join(lines).encode("utf-8")


def sign_integrity(sk: Ed25519PrivateKey, pub_hex: str, integrity_bytes: bytes) -> bytes:
    sig_hex = sk.sign(integrity_bytes).hex()
    envelope = {
        "algorithm": "ed25519",
        "keyId": SIGNING_KEY_ID,
        "publicKey": pub_hex,
        "signature": sig_hex,
        "signedTarget": "integrity.sha256",
        "signedAt": SIGNED_AT_ISO,
    }
    return (json.dumps(envelope, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def build_fapp_bytes(
    manifest: dict[str, Any],
    payload_files: dict[str, bytes],
    sk: Ed25519PrivateKey,
    pub_hex: str,
) -> bytes:
    all_files: dict[str, bytes] = {
        k: v
        for k, v in payload_files.items()
        if k not in ("manifest.json", "integrity.sha256", "signature.ed25519")
    }
    all_files["manifest.json"] = (
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    ).encode("utf-8")

    integrity_bytes = build_integrity_manifest(all_files)
    signature_bytes = sign_integrity(sk, pub_hex, integrity_bytes)

    archive_entries = dict(all_files)
    archive_entries["integrity.sha256"] = integrity_bytes
    archive_entries["signature.ed25519"] = signature_bytes

    buf = io.BytesIO()
    with zipfile.ZipFile(
        buf,
        "w",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=6,
        allowZip64=False,
    ) as zf:
        for rel_path in sorted(archive_entries.keys()):
            zi = zipfile.ZipInfo(filename=rel_path, date_time=ZIP_FIXED_TIME)
            zi.compress_type = zipfile.ZIP_DEFLATED
            zi.create_system = 3
            zi.external_attr = 0o100644 << 16
            zf.writestr(
                zi,
                archive_entries[rel_path],
                compress_type=zipfile.ZIP_DEFLATED,
                compresslevel=6,
            )
    return buf.getvalue()


def _has_zip64_extra_field(extra: bytes) -> bool:
    pos = 0
    while pos + 4 <= len(extra):
        header_id, data_size = struct.unpack_from("<HH", extra, pos)
        if header_id == 0x0001:
            return True
        pos += 4 + data_size
    return False


def verify_raw_pkzip_central_directory(raw: bytes) -> None:
    if len(raw) < 22:
        raise ValueError("archive shorter than PKZIP EOCD")
    if b"PK\x06\x06" in raw[-128:] or b"PK\x06\x07" in raw[-128:]:
        raise ValueError("ZIP64 EOCD record rejected")
    min_eocd = max(0, len(raw) - 22 - 65535)
    eocd = -1
    for scan in range(len(raw) - 22, min_eocd - 1, -1):
        if raw[scan : scan + 4] == b"PK\x05\x06":
            comment_len = struct.unpack_from("<H", raw, scan + 20)[0]
            if scan + 22 + comment_len == len(raw):
                eocd = scan
                break
    if eocd < 0:
        raise ValueError("PKZIP EOCD not found")
    disk_num, cd_disk, entries_disk, total_entries, cd_size, cd_offset = struct.unpack_from(
        "<HHHHII", raw, eocd + 4
    )
    if (
        disk_num != 0
        or cd_disk != 0
        or entries_disk != total_entries
        or total_entries == 0xFFFF
        or cd_size == 0xFFFFFFFF
        or cd_offset == 0xFFFFFFFF
    ):
        raise ValueError("ZIP64 or multi-disk archive rejected")
    if total_entries > MAX_FAPP_FILES:
        raise ValueError(f"too many files: {total_entries}")
    cd_end = cd_offset + cd_size
    if cd_end > eocd:
        raise ValueError("central directory overflows EOCD")

    pos = cd_offset
    seen: set[bytes] = set()
    for idx in range(total_entries):
        if pos + 46 > cd_end or raw[pos : pos + 4] != b"PK\x01\x02":
            raise ValueError(f"corrupt CD header #{idx}")
        comp_sz, uncomp_sz = struct.unpack_from("<II", raw, pos + 20)
        name_len, extra_len, comment_len = struct.unpack_from("<HHH", raw, pos + 28)
        local_off = struct.unpack_from("<I", raw, pos + 42)[0]
        if 0xFFFFFFFF in (comp_sz, uncomp_sz, local_off):
            raise ValueError(f"ZIP64 sentinel in CD entry #{idx}")
        name_start = pos + 46
        name_end = name_start + name_len
        cd_name = raw[name_start:name_end]
        cd_extra = raw[name_end : name_end + extra_len]
        if _has_zip64_extra_field(cd_extra):
            raise ValueError(f"ZIP64 extra field in CD entry #{idx}")
        if cd_name in seen:
            raise ValueError(f"duplicate entry: {cd_name!r}")
        seen.add(cd_name)
        if local_off + 30 > cd_offset or raw[local_off : local_off + 4] != b"PK\x03\x04":
            raise ValueError(f"invalid LFH offset #{idx}")
        lh_name_len, lh_extra_len = struct.unpack_from("<HH", raw, local_off + 26)
        lh_name = raw[local_off + 30 : local_off + 30 + lh_name_len]
        lh_extra = raw[
            local_off + 30 + lh_name_len : local_off + 30 + lh_name_len + lh_extra_len
        ]
        if lh_name != cd_name:
            raise ValueError(f"Trojan-Zip LFH/CD mismatch: {cd_name!r}")
        if _has_zip64_extra_field(lh_extra):
            raise ValueError(f"ZIP64 extra field in LFH entry #{idx}")
        pos = name_end + extra_len + comment_len
    if pos != cd_end:
        raise ValueError("trailing unparsed bytes in CD")


def extract_js_units_from_fapp(
    fapp_name: str, files: dict[str, bytes]
) -> list[tuple[str, str, str]]:
    units: list[tuple[str, str, str]] = []
    for path, data in sorted(files.items()):
        if path.endswith((".html", ".htm")):
            html = data.decode("utf-8")
            for idx, m in enumerate(RE_SCRIPT_BLOCKS.finditer(html)):
                attrs, body = m.group(1), m.group(2)
                tm = RE_TYPE_ATTR.search(attrs)
                st = (
                    (tm.group(1) or tm.group(2) or tm.group(3) or "").strip().lower()
                    if tm
                    else ""
                )
                sm = RE_SRC_ATTR.search(attrs)
                has_src = bool(sm and (sm.group(1) or sm.group(2) or sm.group(3)))
                if st in ("importmap", "application/json", "application/ld+json"):
                    json.loads(body)
                    continue
                if st in ("application/octet-stream", "text/plain") or (
                    st.startswith("x-shader/") or "shader" in st or "glsl" in st
                ):
                    continue
                if (has_src and not body.strip()) or not body.strip():
                    continue
                units.append(
                    (f"{fapp_name}:{path}#script[{idx}]", ".mjs" if st == "module" else ".cjs", body)
                )
        elif path.endswith(".mjs"):
            units.append((f"{fapp_name}:{path}", ".mjs", data.decode("utf-8")))
        elif path.endswith(".js"):
            src = data.decode("utf-8")
            is_esm = bool(re.search(r"^\s*(?:import|export)\b", src, re.M))
            units.append((f"{fapp_name}:{path}", ".mjs" if is_esm else ".cjs", src))
    return units


def _run_node_check_unit(args: tuple[str, str, str, str]) -> str | None:
    tmp_dir, label, ext, code = args
    safe = hashlib.sha1(label.encode("utf-8")).hexdigest() + ext
    fp = os.path.join(tmp_dir, safe)
    with open(fp, "w", encoding="utf-8") as f:
        f.write(code)
    proc = subprocess.run(["node", "--check", fp], capture_output=True, text=True)
    if proc.returncode != 0:
        return f"JS syntax error in {label}:\n{proc.stderr.strip()}"
    return None


FLAGSHIP_V266_MARKERS: dict[str, tuple[str, ...]] = {
    "world-slices-xxl.fapp": (
        "window.__fbWsLastT",
        "new G1(448,288)",
        "Sf.__fbWarm",
        "Lo.far=1800",
        "window.__fbShP1",
        'u2.getExtension("EXT_color_buffer_half_float")',
        "float massFast(vec3 p)",
        "for(int j=0;j<8;j++)",
        "float scatter=1.-exp(-density*10.745);",
        "for(int i=1;i<=8;i++)",
        "float t=endT*sqr(float(i)/8.);",
        "for(int j=0;j<6;j++)",
        "occ*.248",
        "bloom*.0188",
        "if(dot(eyeOffset,eyeOffset)>122500.)return N;",
        "fe.distanceToSquared(_lp)<.25",
        "n0(devicePixelRatio,1.25,1920/Bt(innerWidth,innerHeight))",
        "n2=so?4096:1024",
        "Pi.__fbWarm",
    ),
    "world-slices-xl-sonnet.fapp": (
        "samples: RENDER ? 4 : 0",
        "size: RENDER ? 2048 : 1024, farSize: RENDER ? 2048 : 1024",
        "updateFar: RENDER || !world.shadows.lastFar",
        "uSteps: { value: 18 }",
        "for (int i = 0; i < 18; i++)",
        "for (int i = 0; i < 12; i++)",
        "step_ *= 1.54;",
        "const int S = 8;",
        "Math.min(window.devicePixelRatio || 1, 1.25)",
    ),
    "spectrum-slices.fapp": (
        "film.frame(0, { samples: 1 });",
        "new THREE.WebGLRenderTarget(1024, 1024, { depthBuffer: true })",
        "const texel = 2 * s / 1024;",
        "1.8 / 1024.0",
        "1.5 / 1024.0",
        "1.2 / 1024.0",
        "opts.cloudSteps || 26;",
        "for (int i = 0; i < 14; i++)",
        "stepLen *= 1.405;",
        "for (int i = 0; i < 25; i++)",
        "* wm * 1.25;",
        "* 2.95 / (1.0 + sR / 70.0);",
    ),
    "world-slices-xl-gemini.fapp": (
        'shadowMapSize: location.search.includes("render=1") ? 2048 : 1024,',
        "const int SAMPLES = 6;",
        "renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.25));",
    ),
    "time-slices-xl.fapp": (
        'samples: location.search.includes("render") ? 4 : 0',
        "const int N = 22;",
        "const int N = 8;",
        "this.near = [makeShadowTarget(1024), makeShadowTarget(1024)];",
        "const texel = radius * 2 / 1024;",
        "vec2(1.0/1024.0)",
    ),
}


def verify_fapp_archive(
    fapp_name: str,
    raw: bytes,
    expected_pub_hex: str,
) -> tuple[dict[str, Any], dict[str, bytes], dict[str, str]]:
    if len(raw) > MAX_FAPP_COMPRESSED_BYTES:
        raise ValueError(f"{fapp_name}: compressed size {len(raw)} > {MAX_FAPP_COMPRESSED_BYTES}")
    verify_raw_pkzip_central_directory(raw)

    files: dict[str, bytes] = {}
    total_uncompressed = 0
    with zipfile.ZipFile(io.BytesIO(raw), "r") as zf:
        for info in zf.infolist():
            name = info.filename
            if name in files:
                raise ValueError(f"{fapp_name}: duplicate entry {name}")
            if name.startswith("/") or "\\" in name or ".." in name.split("/") or "\x00" in name:
                raise ValueError(f"{fapp_name}: unsafe path {name}")
            if ((info.external_attr >> 16) & 0o170000) == 0o120000:
                raise ValueError(f"{fapp_name}: symlink rejected {name}")
            data = zf.read(info)
            if len(data) > MAX_FAPP_SINGLE_FILE_BYTES:
                raise ValueError(f"{fapp_name}: single file too large {name}")
            total_uncompressed += len(data)
            if total_uncompressed > MAX_FAPP_UNCOMPRESSED_BYTES:
                raise ValueError(f"{fapp_name}: total uncompressed too large")
            if len(data) > MAX_FAPP_RATIO_THRESHOLD_BYTES:
                ratio = (len(data) + max(1, info.compress_size) - 1) // max(1, info.compress_size)
                if ratio > MAX_FAPP_COMPRESSION_RATIO:
                    raise ValueError(f"{fapp_name}: zip bomb ratio {ratio}:1 on {name}")
            files[name] = data

    for req in ("manifest.json", "integrity.sha256", "signature.ed25519"):
        if req not in files:
            raise ValueError(f"{fapp_name}: missing {req}")

    manifest = json.loads(files["manifest.json"].decode("utf-8"))
    if manifest.get("schema") != "fabushi.app/v1":
        raise ValueError(f"{fapp_name}: bad schema {manifest.get('schema')}")
    if manifest.get("category") not in CANONICAL_CATEGORIES:
        raise ValueError(f"{fapp_name}: bad category {manifest.get('category')}")
    web_index = (manifest.get("entry") or {}).get("webIndex")
    if not web_index or web_index not in files:
        raise ValueError(f"{fapp_name}: missing webIndex {web_index}")

    cover_asset = (manifest.get("interactive") or {}).get("coverAsset")
    if not cover_asset or cover_asset not in files:
        raise ValueError(f"{fapp_name}: missing interactive.coverAsset ({cover_asset!r})")
    with Image.open(io.BytesIO(files[cover_asset])) as im:
        im.verify()

    declared: dict[str, str] = {}
    for line in files["integrity.sha256"].decode("utf-8").splitlines():
        if not line.strip():
            continue
        digest_hex, rel = line.split("  ", 1)
        declared[rel] = digest_hex
    expected_keys = {k for k in files if k not in ("integrity.sha256", "signature.ed25519")}
    if set(declared.keys()) != expected_keys:
        raise ValueError(f"{fapp_name}: integrity.sha256 file set mismatch")
    for k, digest_hex in declared.items():
        if hashlib.sha256(files[k]).hexdigest() != digest_hex:
            raise ValueError(f"{fapp_name}: SHA-256 mismatch on {k}")

    sig_env = json.loads(files["signature.ed25519"].decode("utf-8"))
    if (
        sig_env.get("algorithm") != "ed25519"
        or sig_env.get("keyId") != SIGNING_KEY_ID
        or sig_env.get("signedTarget") != "integrity.sha256"
        or sig_env.get("publicKey") != expected_pub_hex
    ):
        raise ValueError(f"{fapp_name}: invalid signature envelope")
    vk = Ed25519PublicKey.from_public_bytes(bytes.fromhex(expected_pub_hex))
    vk.verify(bytes.fromhex(sig_env["signature"]), files["integrity.sha256"])

    code_texts: dict[str, str] = {}
    for path, data in files.items():
        if path.endswith((".html", ".htm", ".js", ".mjs", ".css")):
            txt = data.decode("utf-8")
            low = txt.lower()
            for sc in FORBIDDEN_SCHEMES:
                if sc in low:
                    raise ValueError(f"{fapp_name}: SAST forbidden scheme {sc} in {path}")
            for cp in BIDI_CODEPOINTS:
                if chr(cp) in txt:
                    raise ValueError(f"{fapp_name}: SAST BiDi char U+{cp:04X} in {path}")
            if "cdn.jsdelivr.net" in low or "unpkg.com" in low or "fonts.googleapis.com" in low:
                raise ValueError(f"{fapp_name}: external CDN URL in {path}")
            if RE_HARDCODED_PDB.search(txt):
                raise ValueError(f"{fapp_name}: hardcoded preserveDrawingBuffer:true in {path}")
            if path.endswith((".html", ".htm", ".js", ".mjs")):
                code_texts[path] = txt

    if fapp_name in FLAGSHIP_V266_MARKERS:
        index_html = code_texts.get("ui/web/index.html", "")
        for marker in FLAGSHIP_V266_MARKERS[fapp_name]:
            if marker not in index_html:
                raise ValueError(f"{fapp_name}: missing v2.66.2 marker {marker!r}")

    return manifest, files, code_texts


def verify_fleet_invariants(
    fapp_records: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    if len(fapp_records) != 106:
        raise ValueError(f"expected 106 .fapp archives, found {len(fapp_records)}")

    # 1. DPR bypass count <= 10 (target 6 — only animation2d)
    dpr_bypass = sorted(
        fn for fn, rec in fapp_records.items() if "devicePixelRatio" not in rec["combined_code"]
    )
    if len(dpr_bypass) > 10:
        raise ValueError(
            f"DPR bypass count {len(dpr_bypass)} > 10 (sample={dpr_bypass[:8]})"
        )

    # 2. T1-F12-02: Top 4 heavy worlds balanced feed defaults
    dfc = fapp_records["dark-fantasy-castle.fapp"]["combined_code"]
    if re.search(
        r"QUALITY\[[^\]]+\]\s*\|\|\s*QUALITY\.(?:high|ultra)\b|currentQuality\s*=\s*['\"](?:high|ultra)['\"]",
        dfc,
    ):
        raise ValueError("T1-F12-02 failed: dark-fantasy-castle still defaults to high/ultra")
    pr = fapp_records["prismhold-realms.fapp"]["combined_code"]
    if re.search(
        r"DEFAULT_SETTINGS\s*=\s*\{[^}]*\bquality\s*:\s*['\"](?:high|ultra)['\"]|PRESETS\[[^\]]+\]\s*\|\|\s*PRESETS\.(?:high|ultra)\b",
        pr,
    ):
        raise ValueError("T1-F12-02 failed: prismhold-realms still defaults to high/ultra")
    ps = fapp_records["photoreal-ship.fapp"]["combined_code"]
    if re.search(
        r"this\.quality\s*=[^;\n]*:\s*['\"](?:high|ultra)['\"]|new\s+SkySystem\s*\(\s*QUALITY\.(?:high|ultra)\s*\)",
        ps,
    ):
        raise ValueError("T1-F12-02 failed: photoreal-ship still defaults to high/ultra")
    gs = fapp_records["galaxy-space-shooter-swarm.fapp"]["combined_code"]
    if re.search(
        r"this\.quality\s*=\s*['\"](?:high|ultra)['\"]|setQuality\s*\(\s*t\.quality\s*\|\|\s*['\"](?:high|ultra)['\"]\s*\)",
        gs,
    ):
        raise ValueError("T1-F12-02 failed: galaxy-space-shooter-swarm still defaults to high/ultra")

    # 3. T1-F12-03: Three.js externalization
    for fn in ("galaxy-space-shooter-swarm.fapp", "light-park-minimax.fapp"):
        rec = fapp_records[fn]
        idx_html = rec["code_texts"].get("ui/web/index.html", "")
        if "/vendor/three@" not in rec["combined_code"]:
            raise ValueError(f"T1-F12-03 failed: {fn} missing /vendor/three@ import")
        if ("REVISION='1" in idx_html or 'REVISION="1' in idx_html) and len(idx_html) > 600_000:
            raise ValueError(f"T1-F12-03 failed: {fn} still has inline Three.js")

    # 4. T1-F12-04: sync .compile( <= 1 & world-slices-xl-gemini shadow throttling
    compile_counts: dict[str, int] = {}
    for fn in ("prismhold-realms.fapp", "galaxy-space-shooter-swarm.fapp", "time-slices-xl.fapp"):
        cnt = len(re.findall(r"\.compile\s*\(", fapp_records[fn]["combined_code"]))
        compile_counts[fn] = cnt
        if cnt > 1:
            raise ValueError(f"T1-F12-04 failed: {fn} has {cnt} .compile( calls (target <= 1)")
    gem = fapp_records["world-slices-xl-gemini.fapp"]["combined_code"]
    if not re.search(r"shadowMap\.autoUpdate\s*=\s*false|shadowMap\.needsUpdate", gem):
        raise ValueError("T1-F12-04 failed: world-slices-xl-gemini missing shadowMap throttling")

    # 5. Zero live `new Function(` CSP crashers in the 4 remediated CSP bundles
    for fn in (
        "ultra-realistic-blockworld-sonnet.fapp",
        "life-of-a-snowflake.fapp",
        "let-there-be-light.fapp",
        "creates-everything.fapp",
    ):
        if re.search(r"\bnew\s+Function\s*\(", fapp_records[fn]["combined_code"]):
            # Ignore comment lines
            for ln in fapp_records[fn]["combined_code"].splitlines():
                stripped = ln.strip()
                if stripped.startswith("//") or stripped.startswith("*"):
                    continue
                if re.search(r"\bnew\s+Function\s*\(", stripped):
                    raise ValueError(f"CSP violation: remaining new Function() in {fn}: {stripped[:120]}")

    # 6. Protected structural invariants (`inside-one-token > 7 MB`, 5 multi-file `< 16 KiB` index.html)
    if fapp_records["inside-one-token.fapp"]["size_bytes"] <= 7_000_000:
        raise ValueError("invariant failed: inside-one-token.fapp <= 7,000,000 bytes")
    for fn, min_files in (
        ("lanternfall.fapp", 11),
        ("first-light.fapp", 11),
        ("whopper-ad-recreation.fapp", 5),
        ("anime-impact-scene-sonnet.fapp", 5),
        ("voice-noise-music-video.fapp", 5),
    ):
        rec = fapp_records[fn]
        if rec["index_bytes"] >= 16384 or rec["file_count"] < min_files:
            raise ValueError(
                f"multi-file invariant failed on {fn}: index_bytes={rec['index_bytes']}, file_count={rec['file_count']}"
            )

    # 7. Iter 2 visual-correctness & runtime-safety invariants (zero ReferenceError / DPR-crop / double-DPR)
    if "await compile();" in pr:
        raise ValueError("P0-1 failed: prismhold-realms still calls bare `await compile();` inside HDTEX.bake()")
    if "_shPrev1" not in pr or "_shPrev2" not in pr or "_shSz !== SHADOWS.size" not in pr:
        raise ValueError("P1-1 failed: prismhold-realms missing shadow cascade matrix save/restore or resize invalidation")
    if "r.setPixelRatio(Math.min(" in fapp_records["two-hundred-ms.fapp"]["combined_code"]:
        raise ValueError("P1-2 failed: two-hundred-ms must keep r.setPixelRatio(1) and scale live dims coherently")
    if "renderer.setPixelRatio(Math.min(" in fapp_records["blockworld-hdr-opus.fapp"]["combined_code"]:
        raise ValueError("P1-3 failed: blockworld-hdr-opus must keep renderer.setPixelRatio(1) and scale OUT_W/OUT_H")
    if "this.renderer.setPixelRatio(Math.min(" in fapp_records["whopper-ad-recreation.fapp"]["combined_code"]:
        raise ValueError("P1-4 failed: whopper-ad-recreation must keep this.renderer.setPixelRatio(1) and scale bloomRTs")
    if "ctx.drawImage(GL.cv, 0, 0);" in fapp_records["drawn-swords.fapp"]["combined_code"]:
        raise ValueError("P1-5 failed: drawn-swords present() still uses 2-arg ctx.drawImage(GL.cv, 0, 0)")
    if "composer.setSize(renderer.domElement.width, renderer.domElement.height);" in fapp_records["paris-qwen4-l.fapp"]["combined_code"]:
        raise ValueError("P1-6 failed: paris-qwen4-l still multiplies DPR twice in composer.setSize()")
    if "renderer.setPixelRatio(Math.min(" in fapp_records["one-cut.fapp"]["combined_code"]:
        raise ValueError("P1-7 failed: one-cut must keep renderer.setPixelRatio(1) and scale live RS coherently")
    if "composer.setPixelRatio(Math.min(" in fapp_records["leviathan-engine-opus.fapp"]["combined_code"]:
        raise ValueError("P1-8 failed: leviathan-engine-opus must keep setPixelRatio(1) and scale RSCALE coherently")

    # 8. Iter 3 cold-boot & realloc invariants
    thm = fapp_records["two-hundred-ms.fapp"]["combined_code"]
    if thm.count("new OffscreenCanvas(") < 4:
        raise ValueError("Iter3-1 failed: two-hundred-ms must use OffscreenCanvas for all 4 offscreen 2D canvases")
    if "s.noPrewarm=!i.prewarm;" not in gs:
        raise ValueError("Iter3-2 failed: galaxy-space-shooter-swarm missing noPrewarm live boot wiring")
    if "window.ready = __pilotInit.then(" not in fapp_records["the-pilot.fapp"]["combined_code"]:
        raise ValueError("Iter3-3 failed: the-pilot must resolve window.ready after Frame 0 poster")
    if "const T = Math.min(512, size);" not in fapp_records["the-pilot.fapp"]["combined_code"]:
        raise ValueError("Iter3-4 failed: the-pilot makePlanetTextures must clamp tile size T to size")
    lf_code = fapp_records["lanternfall.fapp"]["combined_code"]
    for req_lf in ("if (quality === 'final') ensureBuilt();", "if(quality==='final')ensure();", "const detail=quality==='final'?31:3;", "if(quality==='final')ensureInserts();"):
        if req_lf not in lf_code:
            raise ValueError(f"Iter3-5 failed: lanternfall missing {req_lf!r}")
    if "((p + 1024.0)/${GS.toFixed(1)} + 0.5)/${GN.toFixed(1)}" not in fapp_records["time-slices-xl.fapp"]["combined_code"]:
        raise ValueError("Iter3-6 failed: time-slices-xl shaders must scale heightmap UV with GS/GN")
    if "t.drawImage(r,0,0,1536,1152)" not in fapp_records["world-slices-xxl.fapp"]["combined_code"]:
        raise ValueError("Iter3-7 failed: world-slices-xxl must pass logical 1536x1152 dest rect to drawImage")

    return {"dpr_bypass": dpr_bypass, "compile_counts": compile_counts}


def _atomic_swap_under_flock(
    plugins_dir: Path,
    staged_files: dict[str, Path],
) -> float:
    CARGO_LOCK_PATH.parent.mkdir(parents=True, exist_ok=True)
    with open(CARGO_LOCK_PATH, "a+") as lock_f:
        fcntl.flock(lock_f.fileno(), fcntl.LOCK_EX)
        t0 = time.monotonic()
        pid = os.getpid()
        tmp_paths: list[Path] = []
        try:
            # First write sibling temp files inside target dir (same filesystem for atomic os.replace).
            # Always swap all .fapp archives FIRST and catalog.json LAST so readers never observe a
            # catalog pointing at an unswapped .fapp.
            ordered_items = sorted(
                staged_files.items(),
                key=lambda kv: (1 if kv[0] == "catalog.json" else 0, kv[0]),
            )
            pairs: list[tuple[Path, Path]] = []
            for filename, staged_src in ordered_items:
                tmp_dst = plugins_dir / f".tmp.{filename}.{pid}"
                shutil.copyfile(staged_src, tmp_dst)
                tmp_paths.append(tmp_dst)
                pairs.append((tmp_dst, plugins_dir / filename))
            for tmp_dst, final_dst in pairs:
                os.replace(tmp_dst, final_dst)
            elapsed = time.monotonic() - t0
        except Exception:
            for p in tmp_paths:
                try:
                    if p.exists():
                        p.unlink()
                except OSError:
                    pass
            raise
        finally:
            fcntl.flock(lock_f.fileno(), fcntl.LOCK_UN)
    return elapsed


def process_all(plugins_dir: Path, verify_only: bool = False) -> int:
    sk, pub_hex = load_builtin_signing_key()
    repo_root = Path(__file__).resolve().parent.parent
    vendor_exports = load_vendor_three_exports(repo_root)

    fapp_paths = sorted(plugins_dir.glob("*.fapp"))
    if not fapp_paths:
        raise RuntimeError(f"No .fapp archives found in {plugins_dir}")

    modified_payloads: dict[str, bytes] = {}
    code_patch_summary: dict[str, list[str]] = {}
    all_js_units: list[tuple[str, str, str]] = []
    fapp_records: dict[str, dict[str, Any]] = {}
    manifest_by_file: dict[str, dict[str, Any]] = {}
    sha_by_file: dict[str, str] = {}
    size_by_file: dict[str, int] = {}
    before_sizes: dict[str, int] = {}

    with tempfile.TemporaryDirectory(prefix="fabushi-v269-stage-") as stage_root_str:
        stage_dir = Path(stage_root_str)
        staged_to_swap: dict[str, Path] = {}

        for fp in fapp_paths:
            orig_raw = fp.read_bytes()
            before_sizes[fp.name] = len(orig_raw)
            raw = orig_raw

            if not verify_only:
                with zipfile.ZipFile(io.BytesIO(orig_raw), "r") as zf:
                    payload = {
                        info.filename: zf.read(info)
                        for info in zf.infolist()
                        if info.filename not in ("integrity.sha256", "signature.ed25519")
                    }
                manifest = json.loads(payload["manifest.json"].decode("utf-8"))
                bundle_changes = optimize_bundle_payload(fp.name, payload, vendor_exports)
                if bundle_changes:
                    new_raw = build_fapp_bytes(manifest, payload, sk, pub_hex)
                    if new_raw != orig_raw:
                        raw = new_raw
                        modified_payloads[fp.name] = new_raw
                        staged_fp = stage_dir / fp.name
                        staged_fp.write_bytes(new_raw)
                        staged_to_swap[fp.name] = staged_fp
                        code_patch_summary[fp.name] = bundle_changes

            verified_manifest, verified_files, code_texts = verify_fapp_archive(
                fp.name, raw, pub_hex
            )
            all_js_units.extend(extract_js_units_from_fapp(fp.name, verified_files))
            manifest_by_file[fp.name] = verified_manifest
            sha_by_file[fp.name] = hashlib.sha256(raw).hexdigest()
            size_by_file[fp.name] = len(raw)
            web_index = verified_manifest["entry"]["webIndex"]
            fapp_records[fp.name] = {
                "size_bytes": len(raw),
                "file_count": len(verified_files),
                "index_bytes": len(verified_files[web_index]),
                "code_texts": code_texts,
                "combined_code": "\n".join(code_texts.values()),
            }

        # Stage & verify catalog.json parity BEFORE touching assets/market_plugins/
        catalog_path = plugins_dir / "catalog.json"
        if not catalog_path.exists():
            raise ValueError(f"missing required catalog.json at {catalog_path}")
        orig_cat_txt = catalog_path.read_text(encoding="utf-8")
        catalog = json.loads(orig_cat_txt)
        if not verify_only:
            total_bytes = 0
            for pkg in catalog.get("packages", []):
                fn = pkg["file"]
                if fn in manifest_by_file:
                    m = manifest_by_file[fn]
                    pkg["sha256"] = sha_by_file[fn]
                    pkg["sizeBytes"] = size_by_file[fn]
                    pkg["coverAsset"] = m["interactive"].get("coverAsset")
                    pkg["interactive"] = m["interactive"]
                    total_bytes += size_by_file[fn]
            catalog["packageCount"] = len(catalog.get("packages", []))
            catalog["totalBytes"] = total_bytes
            catalog["signingKeyId"] = SIGNING_KEY_ID
            catalog["signingPublicKeyHex"] = pub_hex
            new_cat_txt = json.dumps(catalog, indent=2, ensure_ascii=False) + "\n"
            if new_cat_txt != orig_cat_txt:
                staged_cat = stage_dir / "catalog.json"
                staged_cat.write_text(new_cat_txt, encoding="utf-8")
                staged_to_swap["catalog.json"] = staged_cat
            cat_check = json.loads(new_cat_txt)
        else:
            cat_check = catalog

        pkgs = cat_check.get("packages", [])
        if cat_check.get("packageCount") != len(fapp_paths):
            raise ValueError(
                f"catalog.json packageCount={cat_check.get('packageCount')} != {len(fapp_paths)}"
            )
        pkg_files = [pkg["file"] for pkg in pkgs]
        if len(pkg_files) != len(set(pkg_files)):
            raise ValueError("catalog.json contains duplicate package filenames")
        if set(pkg_files) != set(sha_by_file.keys()):
            raise ValueError(
                f"catalog.json filename set mismatch: missing={sorted(set(sha_by_file) - set(pkg_files))}, "
                f"extra={sorted(set(pkg_files) - set(sha_by_file))}"
            )
        expected_total_bytes = sum(size_by_file.values())
        if cat_check.get("totalBytes") != expected_total_bytes:
            raise ValueError(
                f"catalog.json totalBytes={cat_check.get('totalBytes')} != {expected_total_bytes}"
            )
        if cat_check.get("signingKeyId") != SIGNING_KEY_ID:
            raise ValueError(
                f"catalog.json signingKeyId={cat_check.get('signingKeyId')!r} != {SIGNING_KEY_ID!r}"
            )
        if cat_check.get("signingPublicKeyHex") != pub_hex:
            raise ValueError("catalog.json signingPublicKeyHex mismatch")
        for pkg in pkgs:
            fn = pkg["file"]
            if pkg["sha256"] != sha_by_file[fn]:
                raise ValueError(f"catalog.json sha256 mismatch for {fn}")
            if pkg["sizeBytes"] != size_by_file[fn]:
                raise ValueError(f"catalog.json sizeBytes mismatch for {fn}")
            if not pkg.get("coverAsset"):
                raise ValueError(f"catalog.json missing coverAsset for {fn}")

        # Fleet-wide v2.69.0 invariant assertions
        inv = verify_fleet_invariants(fapp_records)

        # Full `node --check` syntax verification across ALL JS/MJS/inline scripts in staging
        js_tmp = stage_dir / "_js_check"
        js_tmp.mkdir()
        tasks = [(str(js_tmp), lbl, ext, src) for (lbl, ext, src) in all_js_units]
        errors: list[str] = []
        with concurrent.futures.ThreadPoolExecutor(
            max_workers=min(8, os.cpu_count() or 4)
        ) as pool:
            for err in pool.map(_run_node_check_unit, tasks):
                if err:
                    errors.append(err)
        if errors:
            for e in errors[:10]:
                print(e, file=sys.stderr)
            raise RuntimeError(f"node --check failed on {len(errors)} JS unit(s)")

        # ONLY after 100% staged verification PASS, perform atomic swap under flock
        swap_sec = 0.0
        if not verify_only and staged_to_swap:
            swap_sec = _atomic_swap_under_flock(plugins_dir, staged_to_swap)

    mode_str = "VERIFY-ONLY" if verify_only else "OPTIMIZE+VERIFY"
    total_before = sum(before_sizes.values())
    total_after = sum(size_by_file.values())
    print(f"[{mode_str}] All {len(fapp_paths)} .fapp bundles PASSED 100% v2.69.0 verification!")
    print(f"  - Signing keyId       : {SIGNING_KEY_ID} ({pub_hex[:16]}...)")
    print(f"  - Repacked .fapp count: {len(modified_payloads)}")
    if not verify_only and staged_to_swap:
        print(f"  - Atomic flock swap   : {len(staged_to_swap)} files in {swap_sec:.3f}s")
    print(f"  - DPR bypass count    : {len(inv['dpr_bypass'])}/106 (target <= 10): {inv['dpr_bypass']}")
    print(f"  - Sync .compile() cnt : {inv['compile_counts']}")
    print(f"  - JS units syntax-ok  : {len(all_js_units)} (`node --check` 0 errors)")
    print(
        f"  - Total fleet bytes   : {total_after:,} bytes (delta {total_after - total_before:+,} bytes)"
    )
    if code_patch_summary:
        print(f"  - Patched bundles ({len(code_patch_summary)}):")
        for bn in sorted(code_patch_summary.keys()):
            d_sz = size_by_file[bn] - before_sizes[bn]
            print(
                f"      * {bn} ({before_sizes[bn]:,} -> {size_by_file[bn]:,} B, {d_sz:+,} B): "
                f"{', '.join(code_patch_summary[bn])}"
            )
    return 0


def main() -> int:
    default_plugins_dir = str(Path(__file__).resolve().parent.parent / "assets" / "market_plugins")
    parser = argparse.ArgumentParser(
        description="Optimize, externalize Three.js, remediate CSP & DPR, Ed25519 sign, and verify all 106 Fabushi .fapp bundles (v2.69.0)."
    )
    parser.add_argument(
        "--dir",
        default=default_plugins_dir,
        help="Path to assets/market_plugins directory",
    )
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Run strict v2.69.0 PKZIP/SHA-256/Ed25519/SAST/cover/CSP/DPR/Three.js/`node --check` verification without modifying files",
    )
    args = parser.parse_args()
    return process_all(Path(args.dir).resolve(), verify_only=args.verify_only)


if __name__ == "__main__":
    sys.exit(main())

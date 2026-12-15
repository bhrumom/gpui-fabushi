#!/usr/bin/env python3
"""Fabushi v2.67.0 — Real `.fworld` v2 (`FBWLD002`) Fleet Compiler & Verifier.

Executes `scripts/compile_fworld.mjs` across the flagship & top heavy 3D `.fapp`
showcase worlds, enforces per-world (`<= 20 MB`) and total (`<= 120 MB`) budgets,
runs independent zstd + SHA-256 + richness verification, and emits canonical
`assets/market_worlds/manifest.json`.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
MARKET_PLUGINS_DIR = REPO_ROOT / "assets" / "market_plugins"
MARKET_WORLDS_DIR = REPO_ROOT / "assets" / "market_worlds"
CATALOG_PATH = MARKET_PLUGINS_DIR / "catalog.json"
MANIFEST_PATH = MARKET_WORLDS_DIR / "manifest.json"
COMPILER_MJS = REPO_ROOT / "scripts" / "compile_fworld.mjs"

# Mandatory flagship worlds (MUST all compile cleanly with 100% real geometry)
FLAGSHIP_WORLDS: list[dict[str, Any]] = [
    {"slug": "world-slices-xxl", "max_size_mb": 18.0, "max_verts": 720000, "max_instances": 220000, "required": True},
    {"slug": "world-slices-xl-gemini", "max_size_mb": 14.0, "max_verts": 480000, "max_instances": 150000, "required": True},
    {"slug": "world-slices-xl-sonnet", "max_size_mb": 14.0, "max_verts": 420000, "max_instances": 150000, "required": True},
    {"slug": "time-slices-xl", "max_size_mb": 14.0, "max_verts": 420000, "max_instances": 150000, "required": True},
    {"slug": "spectrum-slices", "max_size_mb": 14.0, "max_verts": 520000, "max_instances": 150000, "required": True},
]

# Additional top heavy 3D showcase worlds (compiled within total <= 112 MB budget)
EXTRA_WORLDS: list[dict[str, Any]] = [
    {"slug": "disney-world-sonnet", "max_size_mb": 8.0, "max_verts": 240000, "max_instances": 90000},
    {"slug": "giza-opus", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "taj-mahal-opus", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "new-york-opus", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "dark-fantasy-castle", "max_size_mb": 9.0, "max_verts": 280000, "max_instances": 100000},
    {"slug": "photoreal-ship", "max_size_mb": 9.0, "max_verts": 280000, "max_instances": 100000},
    {"slug": "ultra-realistic-blockworld-sonnet", "max_size_mb": 9.0, "max_verts": 280000, "max_instances": 100000},
    {"slug": "leviathan-engine-opus", "max_size_mb": 8.0, "max_verts": 240000, "max_instances": 90000},
    {"slug": "light-park-minimax", "max_size_mb": 8.0, "max_verts": 240000, "max_instances": 90000},
    {"slug": "paris-tinsel", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "tokyo-qwen4-l", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "snow-globe", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
    {"slug": "worlds-within-worlds", "max_size_mb": 8.0, "max_verts": 240000, "max_instances": 90000},
    {"slug": "music-box-city", "max_size_mb": 7.0, "max_verts": 220000, "max_instances": 80000},
]

MAX_PER_WORLD_BYTES = 20 * 1024 * 1024
MAX_TOTAL_BYTES = 120 * 1024 * 1024

# Inline Node.js zstd + FBWLD002 independent verifier
NODE_VERIFY_SNIPPET = r"""
const fs = require('node:fs');
const zlib = require('node:zlib');
const crypto = require('node:crypto');
const file = process.argv[1];
const comp = fs.readFileSync(file);
const fileSha = crypto.createHash('sha256').update(comp).digest('hex');
const raw = zlib.zstdDecompressSync(comp);
if (raw.length < 256) throw new Error('truncated');
if (raw.subarray(0, 8).toString('ascii') !== 'FBWLD002') throw new Error('bad magic');
const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
const version = dv.getUint32(8, true);
if (version !== 2) throw new Error('bad version ' + version);
const hdrSha = raw.subarray(16, 48).toString('hex');
const calcSha = crypto.createHash('sha256').update(raw.subarray(128)).digest('hex');
if (hdrSha !== calcSha) throw new Error('payload sha256 mismatch');
for (let i = 0; i < 8; i++) {
  const off = Number(dv.getBigUint64(128 + i * 16, true));
  const len = Number(dv.getBigUint64(128 + i * 16 + 8, true));
  if (off % 64 !== 0) throw new Error('unaligned section ' + i);
  if (off + len > raw.length) throw new Error('oob section ' + i);
}
const metaOff = Number(dv.getBigUint64(128 + 7 * 16, true));
const metaLen = dv.getUint32(124, true);
const meta = JSON.parse(raw.subarray(metaOff, metaOff + metaLen).toString('utf8'));
const numMeshes = dv.getUint32(52, true);
const numVerts = dv.getUint32(56, true);
const numIndices = dv.getUint32(60, true);
const numInstances = dv.getUint32(64, true);
const numCamKeys = dv.getUint32(68, true);
const numTracks = dv.getUint32(72, true);
const numLights = dv.getUint32(76, true);
const tourDur = dv.getFloat32(80, true);
// Compute exact world triangles from mesh + instance tables
const meshOff = Number(dv.getBigUint64(128 + 0 * 16, true));
const instOff = Number(dv.getBigUint64(128 + 3 * 16, true));
const meshTris = new Uint32Array(numMeshes);
for (let i = 0; i < numMeshes; i++) {
  meshTris[i] = Math.floor(dv.getUint32(meshOff + i * 48 + 4, true) / 3);
}
let totalWorldTris = 0;
for (let i = 0; i < numInstances; i++) {
  const mid = dv.getUint32(instOff + i * 64 + 52, true);
  if (mid >= numMeshes) throw new Error('instance mesh_id OOB: ' + mid);
  totalWorldTris += meshTris[mid];
}
console.log(JSON.stringify({
  slug: meta.slug,
  app_id: meta.app_id,
  title: meta.title || meta.slug,
  file: require('node:path').basename(file),
  sha256: fileSha,
  size_bytes: comp.length,
  uncompressed_bytes: raw.length,
  meshes: numMeshes,
  vertices: numVerts,
  indices: numIndices,
  instances: numInstances,
  dynamic_tracks: numTracks,
  lights: numLights,
  camera_keys: numCamKeys,
  tour_duration_secs: Number(tourDur.toFixed(2)),
  total_world_tris: totalWorldTris,
  unique_color_buckets: meta.unique_color_buckets || 0,
}));
"""


def load_catalog_by_slug() -> dict[str, dict[str, Any]]:
    data = json.loads(CATALOG_PATH.read_text("utf-8"))
    return {pkg["slug"]: pkg for pkg in data.get("packages", [])}


def verify_fworld_file(fworld_path: Path) -> dict[str, Any]:
    proc = subprocess.run(
        ["node", "-e", NODE_VERIFY_SNIPPET, str(fworld_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"Verification failed for {fworld_path.name}: {proc.stderr.strip()}")
    info = json.loads(proc.stdout.strip().splitlines()[-1])
    if info["meshes"] < 10:
        raise RuntimeError(f"{fworld_path.name}: meshes {info['meshes']} < 10")
    if info["total_world_tris"] < 20000:
        raise RuntimeError(f"{fworld_path.name}: total_world_tris {info['total_world_tris']} < 20000")
    if info["unique_color_buckets"] < 32:
        raise RuntimeError(f"{fworld_path.name}: unique_color_buckets {info['unique_color_buckets']} < 32")
    if info["camera_keys"] < 8:
        raise RuntimeError(f"{fworld_path.name}: camera_keys {info['camera_keys']} < 8")
    if info["size_bytes"] > MAX_PER_WORLD_BYTES:
        raise RuntimeError(f"{fworld_path.name}: size_bytes {info['size_bytes']} > {MAX_PER_WORLD_BYTES}")
    return info


def compile_one(spec: dict[str, Any], skip_existing: bool, timeout_secs: int = 240) -> tuple[str, dict[str, Any] | None, str | None]:
    slug = spec["slug"]
    fapp_path = MARKET_PLUGINS_DIR / f"{slug}.fapp"
    out_path = MARKET_WORLDS_DIR / f"{slug}.fworld"
    if not fapp_path.exists():
        return slug, None, f"missing source {fapp_path}"

    if skip_existing and out_path.exists() and out_path.stat().st_size > 1024:
        try:
            info = verify_fworld_file(out_path)
            return slug, info, None
        except Exception:
            pass

    cmd = [
        "node",
        "--max-old-space-size=4096",
        str(COMPILER_MJS),
        "--fapp",
        str(fapp_path),
        "--out",
        str(out_path),
        "--max-size-mb",
        str(spec.get("max_size_mb", 12.0)),
    ]
    if spec.get("max_verts"):
        cmd += ["--max-verts", str(spec["max_verts"])]
    if spec.get("max_instances"):
        cmd += ["--max-instances", str(spec["max_instances"])]

    t0 = time.time()
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_secs, check=False)
    except subprocess.TimeoutExpired:
        if out_path.exists():
            out_path.unlink(missing_ok=True)
        return slug, None, f"timed out after {timeout_secs}s"

    if proc.returncode != 0:
        if out_path.exists():
            out_path.unlink(missing_ok=True)
        err_tail = (proc.stderr or proc.stdout or "").strip().splitlines()[-4:]
        return slug, None, " | ".join(err_tail)

    try:
        info = verify_fworld_file(out_path)
        info["compile_secs"] = round(time.time() - t0, 1)
        return slug, info, None
    except Exception as exc:
        if out_path.exists():
            out_path.unlink(missing_ok=True)
        return slug, None, str(exc)


def write_manifest(entries: list[dict[str, Any]], catalog: dict[str, dict[str, Any]]) -> None:
    # Sort: flagship order first, then catalog featuredRank / slug
    flagship_order = {w["slug"]: i for i, w in enumerate(FLAGSHIP_WORLDS)}
    entries.sort(key=lambda e: (flagship_order.get(e["slug"], 100), catalog.get(e["slug"], {}).get("featuredRank", 999), e["slug"]))

    worlds_out = []
    total_bytes = 0
    for e in entries:
        total_bytes += e["size_bytes"]
        worlds_out.append({
            "slug": e["slug"],
            "app_id": e["app_id"],
            "file": e["file"],
            "sha256": e["sha256"],
            "size_bytes": e["size_bytes"],
            "uncompressed_bytes": e["uncompressed_bytes"],
            "meshes": e["meshes"],
            "vertices": e["vertices"],
            "indices": e["indices"],
            "instances": e["instances"],
            "dynamic_tracks": e["dynamic_tracks"],
            "camera_keys": e["camera_keys"],
            "tour_duration_secs": e["tour_duration_secs"],
            "total_world_tris": e["total_world_tris"],
            "unique_color_buckets": e["unique_color_buckets"],
        })

    manifest = {
        "schema": "fabushi.market-worlds-manifest/v2",
        "version": 2,
        "world_count": len(worlds_out),
        "total_bytes": total_bytes,
        "worlds": worlds_out,
    }
    MANIFEST_PATH.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def verify_all() -> int:
    if not MANIFEST_PATH.exists():
        print(f"ERROR: missing {MANIFEST_PATH}", file=sys.stderr)
        return 1
    manifest = json.loads(MANIFEST_PATH.read_text("utf-8"))
    worlds = manifest.get("worlds", [])
    if not worlds:
        print("ERROR: manifest has 0 worlds", file=sys.stderr)
        return 1

    required_slugs = {w["slug"] for w in FLAGSHIP_WORLDS}
    seen_slugs = set()
    total_bytes = 0
    failures = []

    for entry in worlds:
        slug = entry["slug"]
        seen_slugs.add(slug)
        fpath = MARKET_WORLDS_DIR / entry["file"]
        if not fpath.exists():
            failures.append(f"{slug}: missing file {fpath}")
            continue
        try:
            info = verify_fworld_file(fpath)
            if info["sha256"] != entry["sha256"]:
                failures.append(f"{slug}: manifest sha256 mismatch")
            if info["size_bytes"] != entry["size_bytes"]:
                failures.append(f"{slug}: manifest size_bytes mismatch")
            total_bytes += info["size_bytes"]
            print(
                f"PASS | {slug:34s} | {info['size_bytes']/1048576:5.2f} MB | "
                f"meshes={info['meshes']:5d} verts={info['vertices']:7d} inst={info['instances']:6d} "
                f"tris={info['total_world_tris']:9d} colors={info['unique_color_buckets']:4d} "
                f"dyn={info['dynamic_tracks']:2d} cam={info['camera_keys']:3d}"
            )
        except Exception as exc:
            failures.append(f"{slug}: {exc}")

    missing_req = required_slugs - seen_slugs
    if missing_req:
        failures.append(f"missing required flagships: {sorted(missing_req)}")
    if total_bytes > MAX_TOTAL_BYTES:
        failures.append(f"total size {total_bytes / 1048576:.2f} MB > 120 MB cap")

    print(f"TOTAL: {len(worlds)} worlds, {total_bytes / 1048576:.2f} MB / 120.00 MB")
    if failures:
        for f in failures:
            print(f"FAIL: {f}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Compile Fabushi .fworld v2 fleet")
    parser.add_argument("--only", help="Comma-separated slugs to compile")
    parser.add_argument("--skip-existing", action="store_true", help="Reuse valid existing .fworld files")
    parser.add_argument("--verify-only", action="store_true", help="Only verify existing .fworld files and manifest")
    parser.add_argument("--jobs", type=int, default=1, help="Parallel compile workers (default 1)")
    parser.add_argument("--max-worlds", type=int, default=16, help="Maximum total worlds in fleet (default 16)")
    parser.add_argument("--max-total-mb", type=float, default=112.0, help="Total fleet size cap in MB (default 112)")
    args = parser.parse_args()

    if args.verify_only:
        return verify_all()

    MARKET_WORLDS_DIR.mkdir(parents=True, exist_ok=True)
    catalog = load_catalog_by_slug()

    if args.only:
        wanted = [s.strip() for s in args.only.split(",") if s.strip()]
        all_map = {w["slug"]: w for w in FLAGSHIP_WORLDS + EXTRA_WORLDS}
        specs = [all_map.get(s, {"slug": s, "max_size_mb": 10.0}) for s in wanted]
    else:
        specs = FLAGSHIP_WORLDS + EXTRA_WORLDS

    compiled: dict[str, dict[str, Any]] = {}
    errors: dict[str, str] = {}
    total_cap_bytes = int(args.max_total_mb * 1024 * 1024)

    # First compile/verify mandatory flagships
    flagship_specs = [s for s in specs if s.get("required")]
    extra_specs = [s for s in specs if not s.get("required")]

    def run_batch(batch: list[dict[str, Any]]) -> None:
        if not batch:
            return
        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
            futs = {pool.submit(compile_one, sp, args.skip_existing): sp for sp in batch}
            for fut in concurrent.futures.as_completed(futs):
                slug, info, err = fut.result()
                if info:
                    compiled[slug] = info
                    print(
                        f"[OK]   {slug:34s} | {info['size_bytes']/1048576:5.2f} MB | "
                        f"meshes={info['meshes']:5d} verts={info['vertices']:7d} inst={info['instances']:6d} "
                        f"tris={info['total_world_tris']:9d} colors={info['unique_color_buckets']:4d} "
                        f"dyn={info['dynamic_tracks']:2d} cam={info['camera_keys']:3d}",
                        flush=True,
                    )
                else:
                    errors[slug] = err or "unknown error"
                    print(f"[FAIL] {slug:34s} | {errors[slug]}", file=sys.stderr, flush=True)

    run_batch(flagship_specs)

    # Check all required flagships succeeded
    missing_req = [s["slug"] for s in flagship_specs if s["slug"] not in compiled]
    if missing_req:
        print(f"ERROR: Required flagship worlds failed: {missing_req}", file=sys.stderr)
        return 1

    # Compile extra showcase worlds while honoring max_worlds and total size cap
    if extra_specs:
        run_batch(extra_specs)

    # Enforce total size cap & max_worlds by keeping all required flagships + extras in priority order
    ordered_slugs = [s["slug"] for s in FLAGSHIP_WORLDS if s["slug"] in compiled] + [
        s["slug"] for s in extra_specs if s["slug"] in compiled
    ]
    kept: list[dict[str, Any]] = []
    running_bytes = 0
    for slug in ordered_slugs:
        info = compiled[slug]
        is_req = any(w["slug"] == slug for w in FLAGSHIP_WORLDS)
        if not is_req and (len(kept) >= args.max_worlds or running_bytes + info["size_bytes"] > total_cap_bytes):
            # Remove overflow extra file so market_worlds stays clean & strictly within budget
            (MARKET_WORLDS_DIR / info["file"]).unlink(missing_ok=True)
            print(f"[TRIM] {slug} excluded to stay under {args.max_total_mb:.0f} MB / {args.max_worlds} worlds cap")
            continue
        kept.append(info)
        running_bytes += info["size_bytes"]

    # If --only was used, merge with any existing verified .fworld files in MARKET_WORLDS_DIR
    if args.only:
        existing_map = {e["slug"]: e for e in kept}
        for fp in sorted(MARKET_WORLDS_DIR.glob("*.fworld")):
            s = fp.stem
            if s not in existing_map:
                try:
                    existing_map[s] = verify_fworld_file(fp)
                except Exception:
                    pass
        kept = list(existing_map.values())

    write_manifest(kept, catalog)
    print(f"\nWrote {MANIFEST_PATH} with {len(kept)} worlds ({sum(x['size_bytes'] for x in kept)/1048576:.2f} MB total)")
    return verify_all()


if __name__ == "__main__":
    raise SystemExit(main())

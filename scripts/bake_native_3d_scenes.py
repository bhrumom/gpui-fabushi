#!/usr/bin/env python3
"""
Fabushi AOT Native 3D `.fbscene` v1 Binary Baker & Verifier (`scripts/bake_native_3d_scenes.py`)

Zero-external-dependency Python 3 AOT tool for the canonical `.fbscene` v1 binary format:
  - Encodes and verifies `FBSCN001` v1 128-byte headers, 64-byte cache-line aligned section
    directories and payloads, SHA-256 payload integrity digests, 32-byte `PackedVertex32`,
    `u32` triangle indices, 64-byte `InstanceBatchRecord`, mipmapped `BakedTextureSection`,
    40-byte `CameraTourKeyframe` splines, and `FBLG0001` `SpatialLightGrid` sections.
  - Inspects flagship `.fapp` manifests (`world-slices-xxl`, `world-slices-xl-sonnet`,
    `time-slices-xl`, etc.) read-only and bakes deterministic `.fbscene` bundles or verifies
    existing `.fbscene` files produced by `fabushi_harness::native_scene`.

Usage:
  python3 scripts/bake_native_3d_scenes.py --self-test
  python3 scripts/bake_native_3d_scenes.py --verify-file <path/to/scene.fbscene>
  python3 scripts/bake_native_3d_scenes.py --bake-flagships --out-dir <dir>
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import struct
import sys
import tempfile
import time
import zipfile
from pathlib import Path

FBSCENE_MAGIC = b"FBSCN001"
FBSCENE_FORMAT_VERSION = 1
FBSCENE_ALIGNMENT = 64
FBSCENE_HEADER_BYTES = 128
LIGHT_GRID_MAGIC = b"FBLG0001"

FBSCENE_FLAG_HAS_TEXTURES = 1 << 0
FBSCENE_FLAG_HAS_LIGHT_GRID = 1 << 1
FBSCENE_FLAG_HAS_GREAT_TURN = 1 << 2
FBSCENE_FLAG_TOUR_LOOPS = 1 << 3

SEC_METADATA_JSON = 1
SEC_VERTICES = 2
SEC_INDICES = 3
SEC_INSTANCES = 4
SEC_TEXTURES = 5
SEC_CAMERA_TOUR = 6
SEC_SPATIAL_LIGHT_GRID = 7

WORLD_SLICES_XXL_COUNTRIES = [
    "Japan",
    "Egypt",
    "Iceland",
    "Brazil",
    "United States",
    "India",
    "Australia",
    "Kenya",
    "Italy",
    "Norway",
    "Indonesia",
    "China",
    "Peru",
    "Mexico",
    "France",
    "Canada",
]


def align_up(val: int, align: int = FBSCENE_ALIGNMENT) -> int:
    mask = align - 1
    return (val + mask) & ~mask


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = max(0.0, min(1.0, (x - edge0) / max(1e-6, edge1 - edge0)))
    return t * t * (3.0 - 2.0 * t)


def great_turn_phase(t_secs: float) -> float:
    if t_secs < 88.0:
        return 0.27 * smoothstep(72.0, 88.0, t_secs)
    if t_secs < 96.0:
        return 0.27 + 0.23 * (t_secs - 88.0) / 8.0
    if t_secs < 106.0:
        return 0.5
    if t_secs < 116.0:
        return 0.5 + 0.23 * (t_secs - 106.0) / 10.0
    return 0.73 + 0.27 * smoothstep(116.0, 124.0, t_secs)


def encode_oct_normal(nx: float, ny: float, nz: float) -> tuple[int, int]:
    l1 = abs(nx) + abs(ny) + abs(nz)
    if l1 < 1e-9:
        return 0, 32767
    ox = nx / l1
    oy = ny / l1
    if nz < 0.0:
        ox, oy = (
            (1.0 - abs(oy)) * (1.0 if ox >= 0.0 else -1.0),
            (1.0 - abs(ox)) * (1.0 if oy >= 0.0 else -1.0),
        )
    return (
        int(round(max(-1.0, min(1.0, ox)) * 32767.0)),
        int(round(max(-1.0, min(1.0, oy)) * 32767.0)),
    )


def look_at_rh_quat(
    eye: tuple[float, float, float],
    target: tuple[float, float, float],
    up: tuple[float, float, float] = (0.0, 1.0, 0.0),
) -> tuple[float, float, float, float]:
    zx, zy, zz = eye[0] - target[0], eye[1] - target[1], eye[2] - target[2]
    zl = math.sqrt(zx * zx + zy * zy + zz * zz)
    if zl < 1e-6:
        zx, zy, zz = 0.0, 0.0, 1.0
    else:
        zx, zy, zz = zx / zl, zy / zl, zz / zl
    xx = up[1] * zz - up[2] * zy
    xy = up[2] * zx - up[0] * zz
    xz = up[0] * zy - up[1] * zx
    xl = math.sqrt(xx * xx + xy * xy + xz * xz)
    if xl < 1e-6:
        xx, xy, xz = 1.0, 0.0, 0.0
    else:
        xx, xy, xz = xx / xl, xy / xl, xz / xl
    yx = zy * xz - zz * xy
    yy = zz * xx - zx * xz
    yz = zx * xy - zy * xx
    trace = xx + yy + zz
    if trace > 0.0:
        s = math.sqrt(trace + 1.0) * 2.0
        qx, qy, qz, qw = (yz - zy) / s, (zx - xz) / s, (xy - yx) / s, 0.25 * s
    elif xx > yy and xx > zz:
        s = math.sqrt(1.0 + xx - yy - zz) * 2.0
        qx, qy, qz, qw = 0.25 * s, (yx + xy) / s, (zx + xz) / s, (yz - zy) / s
    elif yy > zz:
        s = math.sqrt(1.0 + yy - xx - zz) * 2.0
        qx, qy, qz, qw = (yx + xy) / s, 0.25 * s, (zy + yz) / s, (zx - xz) / s
    else:
        s = math.sqrt(1.0 + zz - xx - yy) * 2.0
        qx, qy, qz, qw = (zx + xz) / s, (zy + yz) / s, 0.25 * s, (xy - yx) / s
    ql = max(1e-9, math.sqrt(qx * qx + qy * qy + qz * qz + qw * qw))
    return qx / ql, qy / ql, qz / ql, qw / ql


def pack_vertex32(
    pos: tuple[float, float, float],
    normal: tuple[float, float, float],
    uv: tuple[float, float],
    rgba: tuple[int, int, int, int],
    rough_metal_ao_mat: tuple[int, int, int, int],
) -> bytes:
    ox, oy = encode_oct_normal(*normal)
    u16 = int(round((uv[0] % 1.0) * 65535.0)) & 0xFFFF
    v16 = int(round((uv[1] % 1.0) * 65535.0)) & 0xFFFF
    return struct.pack(
        "<3f2h2H4B4BI",
        pos[0],
        pos[1],
        pos[2],
        ox,
        oy,
        u16,
        v16,
        rgba[0],
        rgba[1],
        rgba[2],
        rgba[3],
        rough_metal_ao_mat[0],
        rough_metal_ao_mat[1],
        rough_metal_ao_mat[2],
        rough_metal_ao_mat[3],
        0,
    )


def pack_instance64(
    pos: tuple[float, float, float],
    yaw_y: float,
    roll_z: float,
    scale: float,
    rgba: tuple[int, int, int, int],
    bounding_radius: float,
    mesh_id: int,
    material_kind: int,
    lod_mask: int,
) -> bytes:
    sy, cy = math.sin(yaw_y), math.cos(yaw_y)
    sz, cz = math.sin(roll_z), math.cos(roll_z)
    m = (
        cy * cz * scale,
        -cy * sz * scale,
        sy * scale,
        pos[0],
        sz * scale,
        cz * scale,
        0.0,
        pos[1],
        -sy * cz * scale,
        sy * sz * scale,
        cy * scale,
        pos[2],
    )
    return struct.pack(
        "<12f4BffHBB",
        *m,
        rgba[0],
        rgba[1],
        rgba[2],
        rgba[3],
        scale,
        bounding_radius * scale,
        mesh_id,
        material_kind,
        lod_mask,
    )


def encode_minimal_light_grid(
    lights: list[tuple[float, float, float, float, float, float, float, float]],
) -> bytes:
    light_count = len(lights)
    slot_count = 32
    macro_count = 256
    cand_indices = list(range(min(light_count, 16)))
    pool = cand_indices * macro_count
    lights_bytes = light_count * 32
    slots_offset = align_up(64 + lights_bytes, 4)
    macro_offset = slots_offset + slot_count * 20
    pool_offset = macro_offset + macro_count * 6
    total = align_up(pool_offset + len(pool) * 2, FBSCENE_ALIGNMENT)

    buf = bytearray(total)
    buf[0:8] = LIGHT_GRID_MAGIC
    struct.pack_into(
        "<IIfffffffI",
        buf,
        8,
        light_count,
        slot_count,
        180.0,
        -8000.0,
        -2000.0,
        -8000.0,
        1.0 / 16000.0,
        1.0 / 16000.0,
        1.0 / 16000.0,
        len(pool),
    )
    for i, l in enumerate(lights):
        struct.pack_into("<8f", buf, 64 + i * 32, *l)
    step = len(cand_indices)
    for m in range(macro_count):
        struct.pack_into("<IH", buf, macro_offset + m * 6, m * step, step)
    for i, li in enumerate(pool):
        struct.pack_into("<H", buf, pool_offset + i * 2, li)
    return bytes(buf)


def encode_textures_section() -> tuple[int, bytes]:
    tex_specs = [
        (0, 0, 16, 16, 1, 1, 1),  # SeedNoise2D
        (1, 0, 32, 32, 4, 2, 2),  # CumulusVolume3DAtlas
        (2, 1, 16, 16, 1, 1, 1),  # TerrainAlbedoNormalLod
        (3, 1, 16, 16, 1, 1, 1),  # ArchitectureAlbedoNormalLod
    ]
    tex_count = len(tex_specs)
    cursor = align_up(64 + tex_count * 128, FBSCENE_ALIGNMENT)
    headers = []
    payloads = []
    for kind, fmt, w, h, depth, acols, arows in tex_specs:
        mips = []
        cw, ch = w, h
        while True:
            mips.append(bytes(((i * 37 + kind * 59 + cw) & 0xFF) for i in range(cw * ch * 4)))
            if cw == 1 and ch == 1:
                break
            cw = max(1, cw // 2)
            ch = max(1, ch // 2)
        mip_offs = [0] * 12
        mip_lens = [0] * 12
        rel = 0
        blob = bytearray()
        for idx, mb in enumerate(mips):
            mip_offs[idx] = rel
            mip_lens[idx] = len(mb)
            blob.extend(mb)
            rel += len(mb)
        headers.append((kind, fmt, len(mips), w, h, depth, acols, arows, cursor, rel, mip_offs, mip_lens))
        payloads.append((cursor, bytes(blob)))
        cursor = align_up(cursor + rel, FBSCENE_ALIGNMENT)

    out = bytearray(cursor)
    struct.pack_into("<I", out, 0, tex_count)
    for i, hdr in enumerate(headers):
        kind, fmt, mc, w, h, depth, acols, arows, roff, tot, moffs, mlens = hdr
        base = 64 + i * 128
        struct.pack_into("<BBHHHHBBII", out, base, kind, fmt, mc, w, h, depth, acols, arows, roff, tot)
        struct.pack_into("<12I", out, base + 20, *moffs)
        struct.pack_into("<12I", out, base + 68, *mlens)
    for roff, blob in payloads:
        out[roff : roff + len(blob)] = blob
    return tex_count, bytes(out)


def bake_flagship_fbscene_bytes(slug: str, repo_root: Path) -> bytes:
    fapp_map = {
        "world-slices-xxl": "world-slices-xxl.fapp",
        "world-slices-xl-sonnet": "world-slices-xl-sonnet.fapp",
        "time-slices-xl": "time-slices-xl.fapp",
    }
    app_id = f"io.fabushi.showcase.{slug}"
    title = slug
    duration_secs = 192.0 if slug == "world-slices-xxl" else 100.0
    has_turn = slug == "world-slices-xxl"
    fapp_path = repo_root / "assets" / "market_plugins" / fapp_map.get(slug, f"{slug}.fapp")
    if fapp_path.is_file():
        with zipfile.ZipFile(fapp_path, "r") as zf:
            manifest = json.loads(zf.read("manifest.json").decode("utf-8"))
            app_id = manifest.get("id", app_id)
            title = manifest.get("name", title)
            tour = manifest.get("interactive", {}).get("tour", {})
            duration_secs = float(tour.get("durationSecs", duration_secs))

    # Build a clean double-sided wedge + monument mesh in PackedVertex32 + u32 triangle indices.
    verts_bin = bytearray()
    quad_pts = [
        ((-120.0, 0.0, -240.0), (0.0, 0.0)),
        ((120.0, 0.0, -240.0), (1.0, 0.0)),
        ((160.0, 38.0, 240.0), (1.0, 1.0)),
        ((-160.0, 38.0, 240.0), (0.0, 1.0)),
        ((0.0, 96.0, 0.0), (0.5, 0.5)),
    ]
    for pos, uv in quad_pts:
        verts_bin.extend(pack_vertex32(pos, (0.0, 1.0, 0.0), uv, (96, 168, 112, 255), (180, 12, 230, 0)))
    tri_indices = [0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0, 4]
    idx_bin = struct.pack(f"<{len(tri_indices)}I", *tri_indices)

    names = WORLD_SLICES_XXL_COUNTRIES if slug == "world-slices-xxl" else [f"Slice-{i}" for i in range(8)]
    inst_bin = bytearray()
    lights = []
    bookmarks = []
    tour_bin = bytearray()
    n_arms = 8 if slug == "world-slices-xxl" else len(names)
    for i, name in enumerate(names):
        arm = i % n_arms
        inv = i >= 8
        yaw = -arm * (2.0 * math.pi / n_arms)
        y = -450.0 if inv else 450.0
        roll = math.pi if inv else 0.0
        px = 1850.0 * math.sin(yaw)
        pz = 1850.0 * math.cos(yaw)
        inst_bin.extend(pack_instance64((px, y, pz), yaw, roll, 4.0, (220, 196, 168, 255), 260.0, 0, 0, 0b111))
        lights.append((px, y + (40.0 if not inv else -40.0), pz, 220.0, 1.0, 0.82, 0.52, 2.4))
        t_kf = (i / max(1, len(names))) * duration_secs
        bookmarks.append({"index": i, "name": name, "ring_layer": 1 if inv else 0, "tour_t_secs": t_kf, "focus_pos": [px, y, pz]})
        eye = (px + 420.0 * math.cos(yaw), y + 260.0, pz - 420.0 * math.sin(yaw))
        quat = look_at_rh_quat(eye, (px, y, pz))
        tp = great_turn_phase(t_kf) if has_turn else 0.0
        tour_bin.extend(struct.pack("<f3f4fff", t_kf, *eye, *quat, 53.0, tp))

    meta = {
        "slug": slug,
        "app_id": app_id,
        "title": title,
        "subtitle": f"AOT pre-baked .fbscene v1 ({slug})",
        "controls_hint": "Drag orbit · WASD fly · T auto-tour",
        "tour_duration_secs": duration_secs,
        "tour_loops": True,
        "has_great_turn": has_turn,
        "default_fov_deg": 53.0,
        "sun_direction": [0.48, 0.74, 0.47],
        "sun_color_rgb": [1.0, 0.95, 0.86],
        "sky_zenith_rgb": [0.16, 0.36, 0.68],
        "sky_horizon_rgb": [0.72, 0.84, 0.96],
        "water_level_y": -1450.0,
        "fog_density": 0.000045,
        "submeshes": [
            {
                "mesh_id": 0,
                "lod_level": 0,
                "material_kind": "Terrain",
                "first_index": 0,
                "index_count": len(tri_indices),
                "vertex_offset": 0,
                "vertex_count": len(quad_pts),
                "local_bounding_radius": 295.0,
                "label": "wedge-sector",
            }
        ],
        "bookmarks": bookmarks,
    }
    meta_bytes = json.dumps(meta, ensure_ascii=False).encode("utf-8")
    tex_count, tex_bytes = encode_textures_section()
    lg_bytes = encode_minimal_light_grid(lights)

    sections = [
        (SEC_METADATA_JSON, 1, len(meta_bytes), meta_bytes),
        (SEC_VERTICES, 32, len(quad_pts), bytes(verts_bin)),
        (SEC_INDICES, 4, len(tri_indices), idx_bin),
        (SEC_INSTANCES, 64, len(names), bytes(inst_bin)),
        (SEC_TEXTURES, 1, tex_count, tex_bytes),
        (SEC_CAMERA_TOUR, 40, len(names), bytes(tour_bin)),
        (SEC_SPATIAL_LIGHT_GRID, 1, len(lights), lg_bytes),
    ]

    cursor = align_up(FBSCENE_HEADER_BYTES + len(sections) * 32, FBSCENE_ALIGNMENT)
    dir_entries = []
    for kind, stride, count, payload in sections:
        dir_entries.append((kind, stride, cursor, len(payload), count, payload))
        cursor = align_up(cursor + len(payload), FBSCENE_ALIGNMENT)

    total_len = cursor
    buf = bytearray(total_len)
    for idx, (kind, stride, off, blen, cnt, payload) in enumerate(dir_entries):
        struct.pack_into("<IIQQQ", buf, FBSCENE_HEADER_BYTES + idx * 32, kind, stride, off, blen, cnt)
        buf[off : off + blen] = payload

    payload_sha = hashlib.sha256(buf[FBSCENE_HEADER_BYTES:]).digest()
    flags = FBSCENE_FLAG_HAS_TEXTURES | FBSCENE_FLAG_HAS_LIGHT_GRID | FBSCENE_FLAG_TOUR_LOOPS
    if has_turn:
        flags |= FBSCENE_FLAG_HAS_GREAT_TURN

    buf[0:8] = FBSCENE_MAGIC
    struct.pack_into("<IIQII", buf, 8, FBSCENE_FORMAT_VERSION, len(sections), total_len, flags, FBSCENE_ALIGNMENT)
    buf[32:64] = payload_sha
    struct.pack_into(
        "<6If6f",
        buf,
        64,
        len(quad_pts),
        len(tri_indices),
        len(names),
        tex_count,
        len(names),
        len(lights),
        duration_secs,
        -16250.0,
        -4800.0,
        -16250.0,
        16250.0,
        16250.0,
        16250.0,
    )
    return bytes(buf)


def verify_fbscene_bytes(data: bytes) -> dict[str, object]:
    if len(data) < FBSCENE_HEADER_BYTES:
        raise ValueError(f"truncated .fbscene ({len(data)} < {FBSCENE_HEADER_BYTES})")
    if data[0:8] != FBSCENE_MAGIC:
        raise ValueError(f"bad .fbscene magic: {data[0:8]!r}")
    version, sec_count, total_len, flags, align = struct.unpack_from("<IIQII", data, 8)
    if version != FBSCENE_FORMAT_VERSION:
        raise ValueError(f"unsupported version {version}")
    if total_len != len(data) or (len(data) % FBSCENE_ALIGNMENT) != 0:
        raise ValueError(f"size/64B alignment mismatch: header={total_len} actual={len(data)}")
    if align != FBSCENE_ALIGNMENT:
        raise ValueError(f"invalid alignment {align}")
    expected_sha = data[32:64]
    actual_sha = hashlib.sha256(data[FBSCENE_HEADER_BYTES:]).digest()
    if expected_sha != actual_sha:
        raise ValueError("SHA-256 payload integrity mismatch")

    v_cnt, i_cnt, inst_cnt, tex_cnt, kf_cnt, light_cnt, dur = struct.unpack_from("<6If", data, 64)
    min_start = align_up(FBSCENE_HEADER_BYTES + sec_count * 32, FBSCENE_ALIGNMENT)
    seen_kinds = set()
    meta_obj = {}
    for idx in range(sec_count):
        kind, stride, off, blen, cnt = struct.unpack_from("<IIQQQ", data, FBSCENE_HEADER_BYTES + idx * 32)
        if off < min_start or (off % FBSCENE_ALIGNMENT) != 0:
            raise ValueError(f"section {kind} offset {off} is not 64-byte aligned")
        if off + blen > len(data) or stride == 0 or (blen % stride) != 0:
            raise ValueError(f"section {kind} out of bounds or invalid stride {stride}")
        seen_kinds.add(kind)
        if kind == SEC_METADATA_JSON:
            meta_obj = json.loads(data[off : off + blen].decode("utf-8"))
        elif kind == SEC_TEXTURES:
            tcount = struct.unpack_from("<I", data, off)[0]
            for ti in range(tcount):
                roff = struct.unpack_from("<I", data, off + 64 + ti * 128 + 12)[0]
                if (roff % FBSCENE_ALIGNMENT) != 0:
                    raise ValueError(f"texture {ti} rel_data_offset {roff} not 64-byte aligned")
        elif kind == SEC_SPATIAL_LIGHT_GRID:
            if data[off : off + 8] != LIGHT_GRID_MAGIC:
                raise ValueError("invalid SpatialLightGrid magic")

    required = {
        SEC_METADATA_JSON,
        SEC_VERTICES,
        SEC_INDICES,
        SEC_INSTANCES,
        SEC_TEXTURES,
        SEC_CAMERA_TOUR,
        SEC_SPATIAL_LIGHT_GRID,
    }
    missing = required - seen_kinds
    if missing:
        raise ValueError(f"missing required sections: {sorted(missing)}")

    return {
        "slug": meta_obj.get("slug"),
        "total_bytes": total_len,
        "vertices": v_cnt,
        "indices": i_cnt,
        "instances": inst_cnt,
        "textures": tex_cnt,
        "tour_keyframes": kf_cnt,
        "lights": light_cnt,
        "tour_duration_secs": round(dur, 2),
        "flags": flags,
        "sha256": expected_sha.hex()[:16],
    }


def run_self_test(repo_root: Path) -> int:
    t0 = time.perf_counter()
    for slug in ("world-slices-xxl", "world-slices-xl-sonnet", "time-slices-xl"):
        blob = bake_flagship_fbscene_bytes(slug, repo_root)
        report = verify_fbscene_bytes(blob)
        assert report["total_bytes"] % 64 == 0
        # Verify 1-bit tamper fails closed.
        tampered = bytearray(blob)
        tampered[-11] ^= 0x01
        try:
            verify_fbscene_bytes(bytes(tampered))
            raise AssertionError("tampered .fbscene must fail SHA-256 check")
        except ValueError as exc:
            assert "SHA-256" in str(exc)

    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    print(f"[PASS] bake_native_3d_scenes.py --self-test verified 3 flagship .fbscene bundles in {elapsed_ms:.2f} ms")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Fabushi AOT Native 3D .fbscene v1 baker & verifier")
    parser.add_argument("--self-test", action="store_true", help="Run in-memory .fbscene format & tamper self-tests")
    parser.add_argument("--verify-file", type=Path, help="Verify an existing .fbscene file")
    parser.add_argument("--bake-flagships", action="store_true", help="Bake flagship .fbscene files into --out-dir")
    parser.add_argument("--out-dir", type=Path, help="Destination directory for --bake-flagships")
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent

    if args.self_test:
        return run_self_test(repo_root)

    if args.verify_file:
        info = verify_fbscene_bytes(args.verify_file.read_bytes())
        print(json.dumps({"status": "PASS", "file": str(args.verify_file), **info}, ensure_ascii=False))
        return 0

    if args.bake_flagships:
        out_dir = args.out_dir or Path(tempfile.gettempdir()) / "fabushi_native_scenes"
        out_dir.mkdir(parents=True, exist_ok=True)
        for slug in ("world-slices-xxl", "world-slices-xl-sonnet", "time-slices-xl"):
            blob = bake_flagship_fbscene_bytes(slug, repo_root)
            info = verify_fbscene_bytes(blob)
            out_path = out_dir / f"{slug}-v1.fbscene"
            tmp_path = out_dir / f".{slug}-v1.fbscene.tmp-{os.getpid()}"
            tmp_path.write_bytes(blob)
            os.replace(tmp_path, out_path)
            print(json.dumps({"baked": str(out_path), **info}, ensure_ascii=False))
        return 0

    parser.print_help()
    return 0


if __name__ == "__main__":
    sys.exit(main())

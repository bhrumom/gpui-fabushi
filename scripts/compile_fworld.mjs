#!/usr/bin/env node
/**
 * Fabushi v2.67.0 — Real Three.js Scene-Graph -> `.fworld` v2 (`FBWLD002`) Binary Compiler.
 *
 * Executes authentic `.fapp` Three.js HTML worlds offline inside Node.js (v22+) with a
 * deterministic headless DOM / Canvas2D / WebGL2 runtime and offline Three.js r180 ESM
 * loader hook, traverses the REAL `THREE.Scene`, extracts real geometry, materials,
 * vertex/instance colors, dynamic animated rig node tracks, lights, atmosphere, and
 * camera tour splines, and emits a zstd-compressed 64B-aligned `FBWLD002` binary bundle.
 */

import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import vm from 'node:vm';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import moduleApi from 'node:module';
import { Worker as NodeWorker } from 'node:worker_threads';
import { pathToFileURL, fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '..');
const VENDOR_ASSETS_DIR = path.join(REPO_ROOT, 'crates', 'fabushi_harness', 'assets', 'scenes');

// ============================================================================
// Canonical Material IDs (0..=23) — locked with @fworld-harness & @fworld-metal-engine
// ============================================================================
const MAT = {
  Base: 0,
  Iron: 1,
  Cloth: 2,
  Wood: 3,
  Lit: 4,
  Leaf: 5,
  Glass: 6,
  Terrain: 7,
  Stone: 8,
  Wet: 9,
  Sand: 10,
  Water: 11,
  Foam: 12,
  Tile: 13,
  Marble: 14,
  Brick: 15,
  Asphalt: 16,
  Snow: 17,
  Town: 18,
  Lava: 19,
  Mist: 20,
  Whale: 21,
  Train: 22,
  SkyProp: 23,
};

const MAT_FALLBACK_LINEAR = [
  [0.52, 0.50, 0.47], // 0 Base (warm plaster)
  [0.32, 0.34, 0.38], // 1 Iron
  [0.62, 0.24, 0.20], // 2 Cloth
  [0.24, 0.13, 0.06], // 3 Wood
  [0.98, 0.82, 0.42], // 4 Lit
  [0.10, 0.28, 0.08], // 5 Leaf
  [0.42, 0.64, 0.78], // 6 Glass
  [0.18, 0.24, 0.12], // 7 Terrain
  [0.34, 0.32, 0.29], // 8 Stone
  [0.18, 0.22, 0.25], // 9 Wet
  [0.62, 0.48, 0.26], // 10 Sand
  [0.03, 0.24, 0.42], // 11 Water
  [0.86, 0.92, 0.96], // 12 Foam
  [0.44, 0.16, 0.10], // 13 Tile
  [0.82, 0.79, 0.74], // 14 Marble
  [0.40, 0.14, 0.09], // 15 Brick
  [0.09, 0.09, 0.11], // 16 Asphalt
  [0.88, 0.91, 0.96], // 17 Snow
  [0.56, 0.50, 0.42], // 18 Town
  [0.96, 0.28, 0.04], // 19 Lava
  [0.74, 0.80, 0.88], // 20 Mist
  [0.08, 0.14, 0.22], // 21 Whale
  [0.82, 0.84, 0.88], // 22 Train
  [0.72, 0.80, 0.95], // 23 SkyProp
];

const MAT_IMPORTANCE = new Float32Array([
  2.2, // Base
  2.5, // Iron
  1.8, // Cloth
  2.0, // Wood
  3.2, // Lit
  1.4, // Leaf
  2.6, // Glass
  3.5, // Terrain
  2.4, // Stone
  1.8, // Wet
  2.2, // Sand
  3.5, // Water
  1.4, // Foam
  2.6, // Tile
  3.2, // Marble
  2.6, // Brick
  2.2, // Asphalt
  2.5, // Snow
  3.0, // Town
  3.5, // Lava
  0.7, // Mist
  4.0, // Whale
  4.0, // Train
  1.0, // SkyProp
]);

// ============================================================================
// CLI Argument Parser
// ============================================================================
function parseArgs(argv) {
  const opts = {
    fapp: '',
    out: '',
    maxSizeMb: 18.0,
    maxVerts: 0,      // 0 = auto (600k for xxl, 360k for others)
    maxInstances: 0,  // 0 = auto (220k for xxl, 160k for others)
    cameraKeys: 0,    // 0 = auto
    verbose: false,
    statsJson: '',
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--fapp' && argv[i + 1]) opts.fapp = argv[++i];
    else if (a === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (a === '--max-size-mb' && argv[i + 1]) opts.maxSizeMb = Number(argv[++i]);
    else if (a === '--max-verts' && argv[i + 1]) opts.maxVerts = Number(argv[++i]);
    else if (a === '--max-instances' && argv[i + 1]) opts.maxInstances = Number(argv[++i]);
    else if (a === '--camera-keys' && argv[i + 1]) opts.cameraKeys = Number(argv[++i]);
    else if (a === '--stats-json' && argv[i + 1]) opts.statsJson = argv[++i];
    else if (a === '--verbose' || a === '-v') opts.verbose = true;
  }
  if (!opts.fapp || !opts.out) {
    console.error('Usage: node scripts/compile_fworld.mjs --fapp <path.fapp> --out <path.fworld> [--max-size-mb 18] [--max-verts N] [--max-instances N]');
    process.exit(2);
  }
  return opts;
}

// ============================================================================
// Pure-Node PKZIP Reader (supports Stored=0 & Deflated=8)
// ============================================================================
function readZipEntries(zipBuf) {
  // Locate End of Central Directory (EOCD) signature 0x06054b50
  let eocdOffset = -1;
  const minOffset = Math.max(0, zipBuf.length - 65557);
  for (let i = zipBuf.length - 22; i >= minOffset; i--) {
    if (zipBuf.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset === -1) throw new Error('Invalid PKZIP: EOCD not found');

  const cdCount = zipBuf.readUInt16LE(eocdOffset + 10);
  const cdOffset = zipBuf.readUInt32LE(eocdOffset + 16);
  const entries = new Map();
  let ptr = cdOffset;
  for (let i = 0; i < cdCount; i++) {
    if (zipBuf.readUInt32LE(ptr) !== 0x02014b50) {
      throw new Error(`Invalid PKZIP central directory header at ${ptr}`);
    }
    const method = zipBuf.readUInt16LE(ptr + 10);
    const compSize = zipBuf.readUInt32LE(ptr + 20);
    const nameLen = zipBuf.readUInt16LE(ptr + 28);
    const extraLen = zipBuf.readUInt16LE(ptr + 30);
    const commentLen = zipBuf.readUInt16LE(ptr + 32);
    const localOffset = zipBuf.readUInt32LE(ptr + 42);
    const name = zipBuf.subarray(ptr + 46, ptr + 46 + nameLen).toString('utf8');
    ptr += 46 + nameLen + extraLen + commentLen;
    if (name.endsWith('/')) continue;

    if (zipBuf.readUInt32LE(localOffset) !== 0x04034b50) {
      throw new Error(`Invalid PKZIP local header for ${name}`);
    }
    const localNameLen = zipBuf.readUInt16LE(localOffset + 26);
    const localExtraLen = zipBuf.readUInt16LE(localOffset + 28);
    const dataStart = localOffset + 30 + localNameLen + localExtraLen;
    const compressed = zipBuf.subarray(dataStart, dataStart + compSize);
    let data;
    if (method === 0) data = Buffer.from(compressed);
    else if (method === 8) data = zlib.inflateRawSync(compressed);
    else throw new Error(`Unsupported ZIP method ${method} for ${name}`);
    entries.set(name, data);
  }
  return entries;
}

// ============================================================================
// Vendor Three.js r180 Offline Loader & Instrumentation
// ============================================================================
const vendorCache = new Map();

function instrumentThreeRender(jsText) {
  // Universal Three.js r180 WebGLRenderer.render spy (works on bundled & inline minified builds!)
  const re = /(this\.render\s*=\s*function\s*\(\s*([A-Za-z0-9_$]+)\s*,\s*([A-Za-z0-9_$]+)\s*\)\s*\{)(?=[^{]{0,220}THREE\.WebGLRenderer\.render)/;
  if (re.test(jsText)) {
    return jsText.replace(
      re,
      '$1if(globalThis.__fworldOnRender&&globalThis.__fworldOnRender(this,$2,$3)===false)return;'
    );
  }
  return jsText;
}

function resolveVendorThreeBytes(reqPath) {
  let clean = reqPath.replace(/^\/+/, '');
  if (clean.startsWith('vendor/three@0.180.0/')) {
    clean = clean.slice('vendor/three@0.180.0/'.length);
  }
  if (clean.includes('..') || clean.includes('\\')) return null;
  if (vendorCache.has(clean)) return vendorCache.get(clean);

  let gzFile = null;
  let isMainModule = false;
  if (
    clean === 'three.module.js' ||
    clean === 'three.module.min.js' ||
    clean === 'build/three.module.js' ||
    clean === 'build/three.module.min.js'
  ) {
    gzFile = path.join(VENDOR_ASSETS_DIR, 'three_0_180_0.module.min.js.gz');
    isMainModule = true;
  } else if (
    clean === 'three.core.min.js' ||
    clean === 'three.core.js' ||
    clean === 'build/three.core.min.js' ||
    clean === 'build/three.core.js'
  ) {
    gzFile = path.join(VENDOR_ASSETS_DIR, 'three_0_180_0.core.min.js.gz');
  } else {
    let sub = clean;
    if (sub.startsWith('examples/jsm/')) sub = sub.slice('examples/jsm/'.length);
    else if (sub.startsWith('addons/')) sub = sub.slice('addons/'.length);
    const candidate = path.join(VENDOR_ASSETS_DIR, 'addons', `${sub}.gz`);
    if (fs.existsSync(candidate)) gzFile = candidate;
  }

  if (!gzFile || !fs.existsSync(gzFile)) return null;
  let text = zlib.gunzipSync(fs.readFileSync(gzFile)).toString('utf8');
  if (isMainModule) {
    text = instrumentThreeRender(text);
  }
  if (clean.endsWith('GTAOPass.js')) {
    text += '\nif (typeof GTAOPass !== "undefined" && !GTAOPass.prototype.overrideVisibility && GTAOPass.prototype._overrideVisibility) { GTAOPass.prototype.overrideVisibility = GTAOPass.prototype._overrideVisibility; }\n';
  }
  vendorCache.set(clean, text);
  return text;
}

// ============================================================================
// CSS Color Parser (for MockCanvas2D texture color fidelity!)
// ============================================================================
const NAMED_COLORS = {
  black: [0, 0, 0, 255],
  white: [255, 255, 255, 255],
  red: [255, 0, 0, 255],
  green: [0, 128, 0, 255],
  blue: [0, 0, 255, 255],
  yellow: [255, 255, 0, 255],
  cyan: [0, 255, 255, 255],
  magenta: [255, 0, 255, 255],
  gray: [128, 128, 128, 255],
  grey: [128, 128, 128, 255],
  orange: [255, 165, 0, 255],
  brown: [165, 42, 42, 255],
  gold: [255, 215, 0, 255],
  navy: [0, 0, 128, 255],
  teal: [0, 128, 128, 255],
  transparent: [0, 0, 0, 0],
};

function parseCssColor(style) {
  if (!style) return null;
  if (typeof style === 'object' && style.__avgRgba) return style.__avgRgba;
  if (typeof style !== 'string') return null;
  const s = style.trim().toLowerCase();
  if (NAMED_COLORS[s]) return NAMED_COLORS[s];
  if (s.startsWith('#')) {
    const h = s.slice(1);
    if (h.length === 3) {
      return [parseInt(h[0] + h[0], 16), parseInt(h[1] + h[1], 16), parseInt(h[2] + h[2], 16), 255];
    }
    if (h.length === 6) {
      return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), 255];
    }
    if (h.length === 8) {
      return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), parseInt(h.slice(6, 8), 16)];
    }
  }
  const mRgb = s.match(/^rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)/);
  if (mRgb) {
    let a = 255;
    if (mRgb[4] !== undefined) {
      a = mRgb[4].endsWith('%') ? Math.round(parseFloat(mRgb[4]) * 2.55) : Math.round(parseFloat(mRgb[4]) * 255);
    }
    return [
      Math.max(0, Math.min(255, Math.round(parseFloat(mRgb[1])))),
      Math.max(0, Math.min(255, Math.round(parseFloat(mRgb[2])))),
      Math.max(0, Math.min(255, Math.round(parseFloat(mRgb[3])))),
      Math.max(0, Math.min(255, a)),
    ];
  }
  const mHsl = s.match(/^hsla?\(\s*([\d.]+)(?:deg)?\s*[,\s]\s*([\d.]+)%\s*[,\s]\s*([\d.]+)%(?:\s*[,/]\s*([\d.]+))?\s*\)/);
  if (mHsl) {
    const h = ((parseFloat(mHsl[1]) % 360) + 360) % 360 / 360;
    const sat = parseFloat(mHsl[2]) / 100;
    const l = parseFloat(mHsl[3]) / 100;
    const a = mHsl[4] !== undefined ? Math.round(parseFloat(mHsl[4]) * 255) : 255;
    const q = l < 0.5 ? l * (1 + sat) : l + sat - l * sat;
    const p = 2 * l - q;
    const h2r = (t) => {
      if (t < 0) t += 1;
      if (t > 1) t -= 1;
      if (t < 1 / 6) return p + (q - p) * 6 * t;
      if (t < 1 / 2) return q;
      if (t < 2 / 3) return p + (q - p) * (2 / 3 - t) * 6;
      return p;
    };
    return [Math.round(h2r(h + 1 / 3) * 255), Math.round(h2r(h) * 255), Math.round(h2r(h - 1 / 3) * 255), a];
  }
  return null;
}

// ============================================================================
// Headless Browser Environment (DOM + Canvas2D + WebGL2 + Audio + Virtual Clock)
// ============================================================================
function createMockWebGL2Context(canvas) {
  let nextObjId = 1;
  const makeObj = (kind) => ({ __glKind: kind, __id: nextObjId++ });

  const GL = {
    // Clearing & primitive modes
    DEPTH_BUFFER_BIT: 0x00000100,
    STENCIL_BUFFER_BIT: 0x00000400,
    COLOR_BUFFER_BIT: 0x00004000,
    POINTS: 0x0000, LINES: 0x0001, LINE_LOOP: 0x0002, LINE_STRIP: 0x0003,
    TRIANGLES: 0x0004, TRIANGLE_STRIP: 0x0005, TRIANGLE_FAN: 0x0006,
    ZERO: 0, ONE: 1, SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301,
    SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303, DST_ALPHA: 0x0304,
    ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307,
    FUNC_ADD: 0x8006, FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B,
    MIN: 0x8007, MAX: 0x8008,
    FRONT: 0x0404, BACK: 0x0405, FRONT_AND_BACK: 0x0408,
    CULL_FACE: 0x0B44, BLEND: 0x0BE2, DITHER: 0x0BD0, STENCIL_TEST: 0x0B90,
    DEPTH_TEST: 0x0B71, SCISSOR_TEST: 0x0C11, POLYGON_OFFSET_FILL: 0x8037,
    SAMPLE_ALPHA_TO_COVERAGE: 0x809E, SAMPLE_COVERAGE: 0x80A0,
    CW: 0x0900, CCW: 0x0901,
    NEVER: 0x0200, LESS: 0x0201, EQUAL: 0x0202, LEQUAL: 0x0203,
    GREATER: 0x0204, NOTEQUAL: 0x0205, GEQUAL: 0x0206, ALWAYS: 0x0207,
    KEEP: 0x1E00, REPLACE: 0x1E01, INCR: 0x1E02, DECR: 0x1E03, INVERT: 0x150A,
    INCR_WRAP: 0x8507, DECR_WRAP: 0x8508,
    // Types
    BYTE: 0x1400, UNSIGNED_BYTE: 0x1401, SHORT: 0x1402, UNSIGNED_SHORT: 0x1403,
    INT: 0x1404, UNSIGNED_INT: 0x1405, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
    UNSIGNED_SHORT_4_4_4_4: 0x8033, UNSIGNED_SHORT_5_5_5_1: 0x8034, UNSIGNED_SHORT_5_6_5: 0x8363,
    UNSIGNED_INT_2_10_10_10_REV: 0x8368, UNSIGNED_INT_24_8: 0x84FA,
    UNSIGNED_INT_10F_11F_11F_REV: 0x8C3B, UNSIGNED_INT_5_9_9_9_REV: 0x8C3E,
    FLOAT_32_UNSIGNED_INT_24_8_REV: 0x8DAD,
    // Pixel formats
    DEPTH_COMPONENT: 0x1902, ALPHA: 0x1906, RGB: 0x1907, RGBA: 0x1908,
    LUMINANCE: 0x1909, LUMINANCE_ALPHA: 0x190A, RED: 0x1903, RG: 0x8227,
    RED_INTEGER: 0x8D94, RG_INTEGER: 0x8228, RGB_INTEGER: 0x8D98, RGBA_INTEGER: 0x8D99,
    R8: 0x8229, RG8: 0x822B, RGB8: 0x8051, RGBA8: 0x8058, SRGB8: 0x8C41, SRGB8_ALPHA8: 0x8C43,
    R16F: 0x822D, RG16F: 0x822F, RGB16F: 0x881B, RGBA16F: 0x881A,
    R32F: 0x822E, RG32F: 0x8230, RGB32F: 0x8815, RGBA32F: 0x8814,
    R11F_G11F_B10F: 0x8C3A, RGB9_E5: 0x8C3D,
    DEPTH_COMPONENT16: 0x81A5, DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC,
    DEPTH24_STENCIL8: 0x88F0, DEPTH32F_STENCIL8: 0x8CAD, DEPTH_STENCIL: 0x84F9,
    // Textures
    TEXTURE_2D: 0x0DE1, TEXTURE_3D: 0x806F, TEXTURE_CUBE_MAP: 0x8513, TEXTURE_2D_ARRAY: 0x8C1A,
    TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
    TEXTURE0: 0x84C0,
    NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_NEAREST: 0x2700, LINEAR_MIPMAP_NEAREST: 0x2701,
    NEAREST_MIPMAP_LINEAR: 0x2702, LINEAR_MIPMAP_LINEAR: 0x2703,
    TEXTURE_MAG_FILTER: 0x2800, TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803, TEXTURE_WRAP_R: 0x8072,
    TEXTURE_COMPARE_MODE: 0x884C, TEXTURE_COMPARE_FUNC: 0x884D, COMPARE_REF_TO_TEXTURE: 0x884E,
    REPEAT: 0x2901, CLAMP_TO_EDGE: 0x812F, MIRRORED_REPEAT: 0x8370,
    UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241,
    UNPACK_ALIGNMENT: 0x0CF5, PACK_ALIGNMENT: 0x0D05, UNPACK_COLORSPACE_CONVERSION_WEBGL: 0x9243,
    // Buffers & shaders
    ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893, UNIFORM_BUFFER: 0x8A11,
    COPY_READ_BUFFER: 0x8F36, COPY_WRITE_BUFFER: 0x8F37, PIXEL_PACK_BUFFER: 0x88EB, PIXEL_UNPACK_BUFFER: 0x88EC,
    STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8, STREAM_DRAW: 0x88E0,
    FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31,
    COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82, VALIDATE_STATUS: 0x8B83,
    ACTIVE_UNIFORMS: 0x8B86, ACTIVE_ATTRIBUTES: 0x8B89, ACTIVE_UNIFORM_BLOCKS: 0x8A36,
    HIGH_FLOAT: 0x8DF2, MEDIUM_FLOAT: 0x8DF1, LOW_FLOAT: 0x8DF0,
    // Framebuffers
    FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9, RENDERBUFFER: 0x8D41,
    COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00, STENCIL_ATTACHMENT: 0x8D20, DEPTH_STENCIL_ATTACHMENT: 0x821A,
    FRAMEBUFFER_COMPLETE: 0x8CD5,
    NONE: 0, BACK_LEFT: 0x0402,
    // Queries & params
    VENDOR: 0x1F00, RENDERER: 0x1F01, VERSION: 0x1F02, SHADING_LANGUAGE_VERSION: 0x8B8C,
    MAX_TEXTURE_SIZE: 0x0D33, MAX_CUBE_MAP_TEXTURE_SIZE: 0x851C, MAX_RENDERBUFFER_SIZE: 0x84E8,
    MAX_VERTEX_ATTRIBS: 0x8869, MAX_VERTEX_UNIFORM_VECTORS: 0x8DFB, MAX_FRAGMENT_UNIFORM_VECTORS: 0x8DFD,
    MAX_VARYING_VECTORS: 0x8DFC, MAX_VERTEX_TEXTURE_IMAGE_UNITS: 0x8B4C, MAX_TEXTURE_IMAGE_UNITS: 0x8872,
    MAX_COMBINED_TEXTURE_IMAGE_UNITS: 0x8B4D, MAX_3D_TEXTURE_SIZE: 0x8073, MAX_ARRAY_TEXTURE_LAYERS: 0x88FF,
    MAX_SAMPLES: 0x8D57, MAX_COLOR_ATTACHMENTS: 0x8CDF, MAX_DRAW_BUFFERS: 0x8824,
    MAX_UNIFORM_BUFFER_BINDINGS: 0x8A2F, MAX_UNIFORM_BLOCK_SIZE: 0x8A30,
    UNIFORM_BUFFER_OFFSET_ALIGNMENT: 0x8A34,
    ALIASED_LINE_WIDTH_RANGE: 0x846E, ALIASED_POINT_SIZE_RANGE: 0x846D,
    MAX_VIEWPORT_DIMS: 0x0D3A, VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10,
    UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246,
    MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84FF, TEXTURE_MAX_ANISOTROPY_EXT: 0x84FE,
    COMPRESSED_TEXTURE_FORMATS: 0x86A3,
    GPU_DISJOINT_EXT: 0x8FBB, QUERY_RESULT: 0x8866, QUERY_RESULT_AVAILABLE: 0x8867,
  };

  const extCache = new Map();
  const base = {
    ...GL,
    canvas,
    drawingBufferWidth: canvas.width || 1280,
    drawingBufferHeight: canvas.height || 720,
    isContextLost: () => false,
    getContextAttributes: () => ({
      alpha: true, antialias: false, depth: true, stencil: true,
      premultipliedAlpha: true, preserveDrawingBuffer: false,
      powerPreference: 'high-performance', failIfMajorPerformanceCaveat: false,
    }),
    getParameter(p) {
      switch (p) {
        case GL.VERSION: return 'WebGL 2.0 (OpenGL ES 3.0 Fabushi FWorld Compiler)';
        case GL.SHADING_LANGUAGE_VERSION: return 'WebGL GLSL ES 3.00';
        case GL.VENDOR: return 'Apple Inc.';
        case GL.RENDERER: return 'Apple M3 Max';
        case GL.UNMASKED_VENDOR_WEBGL: return 'Apple Inc.';
        case GL.UNMASKED_RENDERER_WEBGL: return 'Apple M3 Max';
        case GL.MAX_TEXTURE_SIZE:
        case GL.MAX_CUBE_MAP_TEXTURE_SIZE:
        case GL.MAX_RENDERBUFFER_SIZE: return 8192;
        case GL.MAX_3D_TEXTURE_SIZE:
        case GL.MAX_ARRAY_TEXTURE_LAYERS: return 2048;
        case GL.MAX_VERTEX_ATTRIBS: return 16;
        case GL.MAX_VERTEX_UNIFORM_VECTORS:
        case GL.MAX_FRAGMENT_UNIFORM_VECTORS: return 1024;
        case GL.MAX_VARYING_VECTORS: return 31;
        case GL.MAX_VERTEX_TEXTURE_IMAGE_UNITS:
        case GL.MAX_TEXTURE_IMAGE_UNITS: return 16;
        case GL.MAX_COMBINED_TEXTURE_IMAGE_UNITS: return 32;
        case GL.MAX_SAMPLES: return 4;
        case GL.MAX_COLOR_ATTACHMENTS:
        case GL.MAX_DRAW_BUFFERS: return 8;
        case GL.MAX_UNIFORM_BUFFER_BINDINGS: return 24;
        case GL.MAX_UNIFORM_BLOCK_SIZE: return 65536;
        case GL.UNIFORM_BUFFER_OFFSET_ALIGNMENT: return 256;
        case GL.MAX_TEXTURE_MAX_ANISOTROPY_EXT: return 16;
        case GL.ALIASED_LINE_WIDTH_RANGE: return new Float32Array([1, 1]);
        case GL.ALIASED_POINT_SIZE_RANGE: return new Float32Array([1, 512]);
        case GL.MAX_VIEWPORT_DIMS: return new Int32Array([8192, 8192]);
        case GL.VIEWPORT: return new Int32Array([0, 0, canvas.width || 1280, canvas.height || 720]);
        case GL.SCISSOR_BOX: return new Int32Array([0, 0, canvas.width || 1280, canvas.height || 720]);
        case GL.COMPRESSED_TEXTURE_FORMATS: return new Uint32Array(0);
        case GL.GPU_DISJOINT_EXT: return false;
        default: return 0;
      }
    },
    getSupportedExtensions: () => [
      'WEBGL_debug_renderer_info', 'EXT_color_buffer_float', 'EXT_color_buffer_half_float',
      'OES_texture_float_linear', 'OES_texture_half_float_linear',
      'EXT_texture_filter_anisotropic', 'WEBGL_lose_context', 'KHR_parallel_shader_compile',
    ],
    getExtension(name) {
      if (extCache.has(name)) return extCache.get(name);
      let ext = null;
      if (name === 'WEBGL_debug_renderer_info') {
        ext = { UNMASKED_VENDOR_WEBGL: GL.UNMASKED_VENDOR_WEBGL, UNMASKED_RENDERER_WEBGL: GL.UNMASKED_RENDERER_WEBGL };
      } else if (name === 'EXT_texture_filter_anisotropic' || name === 'WEBKIT_EXT_texture_filter_anisotropic') {
        ext = { TEXTURE_MAX_ANISOTROPY_EXT: GL.TEXTURE_MAX_ANISOTROPY_EXT, MAX_TEXTURE_MAX_ANISOTROPY_EXT: GL.MAX_TEXTURE_MAX_ANISOTROPY_EXT };
      } else if (
        name === 'EXT_color_buffer_float' || name === 'EXT_color_buffer_half_float' ||
        name === 'OES_texture_float_linear' || name === 'OES_texture_half_float_linear' ||
        name === 'OES_texture_float' || name === 'OES_texture_half_float' ||
        name === 'WEBGL_depth_texture' || name === 'EXT_float_blend' ||
        name === 'OES_element_index_uint' || name === 'OES_standard_derivatives'
      ) {
        ext = {};
      } else if (name === 'WEBGL_lose_context') {
        ext = { loseContext() {}, restoreContext() {} };
      } else if (name === 'KHR_parallel_shader_compile') {
        ext = { COMPLETION_STATUS_KHR: 0x91B1 };
      } else if (name === 'WEBGL_multi_draw') {
        ext = { multiDrawArraysWEBGL() {}, multiDrawElementsWEBGL() {}, multiDrawArraysInstancedWEBGL() {}, multiDrawElementsInstancedWEBGL() {} };
      } else if (name === 'EXT_disjoint_timer_query_webgl2') {
        ext = { TIME_ELAPSED_EXT: 0x88BF, TIMESTAMP_EXT: 0x8E28, GPU_DISJOINT_EXT: 0x8FBB, queryCounterEXT() {} };
      } else if (name === 'OES_vertex_array_object') {
        ext = { createVertexArrayOES: () => makeObj('vao'), deleteVertexArrayOES() {}, bindVertexArrayOES() {}, isVertexArrayOES: () => true };
      } else if (name === 'ANGLE_instanced_arrays') {
        ext = { drawArraysInstancedANGLE() {}, drawElementsInstancedANGLE() {}, vertexAttribDivisorANGLE() {} };
      } else if (name === 'WEBGL_draw_buffers') {
        ext = { drawBuffersWEBGL() {}, COLOR_ATTACHMENT0_WEBGL: 0x8CE0 };
      }
      extCache.set(name, ext);
      return ext;
    },
    getShaderPrecisionFormat: () => ({ rangeMin: 127, rangeMax: 127, precision: 23 }),
    createShader: () => makeObj('shader'),
    createProgram: () => makeObj('program'),
    createBuffer: () => makeObj('buffer'),
    createTexture: () => makeObj('texture'),
    createFramebuffer: () => makeObj('fbo'),
    createRenderbuffer: () => makeObj('rbo'),
    createVertexArray: () => makeObj('vao'),
    createQuery: () => makeObj('query'),
    createSampler: () => makeObj('sampler'),
    createTransformFeedback: () => makeObj('tf'),
    fenceSync: () => makeObj('sync'),
    getShaderParameter: () => true,
    getProgramParameter: (_p, pname) => (pname === GL.LINK_STATUS || pname === GL.VALIDATE_STATUS || pname === 0x91B1 ? true : 0),
    getShaderInfoLog: () => '',
    getProgramInfoLog: () => '',
    getUniformLocation: (_p, name) => ({ __u: name }),
    getAttribLocation: () => 0,
    getUniformBlockIndex: () => 0,
    getActiveUniform: () => ({ name: 'u', size: 1, type: GL.FLOAT }),
    getActiveAttrib: () => ({ name: 'a', size: 1, type: GL.FLOAT }),
    getActiveUniformBlockParameter: () => 0,
    getQueryParameter: () => 0,
    checkFramebufferStatus: () => GL.FRAMEBUFFER_COMPLETE,
    getError: () => 0,
    readPixels(_x, _y, _w, _h, _fmt, _type, dst) {
      if (dst && dst.fill) dst.fill(0);
    },
  };

  return new Proxy(base, {
    get(target, prop) {
      if (prop in target) return target[prop];
      if (typeof prop === 'string') return () => undefined;
      return undefined;
    },
  });
}

function createMockCanvas2DContext(canvas) {
  const MAX_PIXELS = 512 * 512;
  let pixels = null;
  let pixW = 0;
  let pixH = 0;
  let colorAccumR = 0, colorAccumG = 0, colorAccumB = 0, colorAccumW = 0;

  function ensurePixels() {
    const w = Math.max(1, Math.floor(canvas.width || 1));
    const h = Math.max(1, Math.floor(canvas.height || 1));
    if (w * h > MAX_PIXELS) return null;
    if (!pixels || pixW !== w || pixH !== h) {
      pixW = w;
      pixH = h;
      pixels = new Uint8ClampedArray(w * h * 4);
    }
    return pixels;
  }

  function recordColor(style, weight = 1) {
    const rgba = parseCssColor(style);
    if (!rgba || rgba[3] === 0) return null;
    const w = weight * (rgba[3] / 255);
    colorAccumR += rgba[0] * w;
    colorAccumG += rgba[1] * w;
    colorAccumB += rgba[2] * w;
    colorAccumW += w;
    canvas.__avgRgba = [
      Math.round(colorAccumR / colorAccumW),
      Math.round(colorAccumG / colorAccumW),
      Math.round(colorAccumB / colorAccumW),
      255,
    ];
    return rgba;
  }

  function makeGradient() {
    const stops = [];
    return {
      __avgRgba: [180, 180, 180, 255],
      addColorStop(offset, color) {
        const rgba = parseCssColor(color);
        if (rgba) {
          stops.push([offset, rgba]);
          let r = 0, g = 0, b = 0, a = 0;
          for (const [, c] of stops) { r += c[0]; g += c[1]; b += c[2]; a += c[3]; }
          const n = stops.length;
          this.__avgRgba = [Math.round(r / n), Math.round(g / n), Math.round(b / n), Math.round(a / n)];
        }
      },
    };
  }

  const ctx = {
    canvas,
    fillStyle: '#000000',
    strokeStyle: '#000000',
    globalAlpha: 1,
    globalCompositeOperation: 'source-over',
    lineWidth: 1,
    lineCap: 'butt',
    lineJoin: 'miter',
    miterLimit: 10,
    font: '12px sans-serif',
    textAlign: 'start',
    textBaseline: 'alphabetic',
    shadowBlur: 0,
    shadowColor: 'rgba(0,0,0,0)',
    shadowOffsetX: 0,
    shadowOffsetY: 0,
    imageSmoothingEnabled: true,
    save() {},
    restore() {},
    scale() {},
    rotate() {},
    translate() {},
    transform() {},
    setTransform() {},
    resetTransform() {},
    beginPath() {},
    closePath() {},
    moveTo() {},
    lineTo() {},
    bezierCurveTo() {},
    quadraticCurveTo() {},
    arc() {},
    arcTo() {},
    ellipse() {},
    rect() {},
    roundRect() {},
    clip() {},
    fill() { recordColor(this.fillStyle, 4); },
    stroke() { recordColor(this.strokeStyle, 1); },
    fillRect(x, y, rw, rh) {
      const rgba = recordColor(this.fillStyle, Math.max(1, Math.abs(rw * rh)));
      const buf = ensurePixels();
      if (!buf || !rgba) return;
      const x0 = Math.max(0, Math.floor(x));
      const y0 = Math.max(0, Math.floor(y));
      const x1 = Math.min(pixW, Math.ceil(x + rw));
      const y1 = Math.min(pixH, Math.ceil(y + rh));
      const a = Math.max(0, Math.min(1, (rgba[3] / 255) * (this.globalAlpha ?? 1)));
      const invA = 1 - a;
      for (let py = y0; py < y1; py++) {
        let idx = (py * pixW + x0) * 4;
        for (let px = x0; px < x1; px++) {
          buf[idx] = Math.round(rgba[0] * a + buf[idx] * invA);
          buf[idx + 1] = Math.round(rgba[1] * a + buf[idx + 1] * invA);
          buf[idx + 2] = Math.round(rgba[2] * a + buf[idx + 2] * invA);
          buf[idx + 3] = Math.min(255, Math.round(255 * a + buf[idx + 3] * invA));
          idx += 4;
        }
      }
      canvas.__pixels = buf;
      canvas.__pixW = pixW;
      canvas.__pixH = pixH;
    },
    strokeRect() { recordColor(this.strokeStyle, 1); },
    clearRect(x, y, rw, rh) {
      const buf = ensurePixels();
      if (!buf) return;
      const x0 = Math.max(0, Math.floor(x));
      const y0 = Math.max(0, Math.floor(y));
      const x1 = Math.min(pixW, Math.ceil(x + rw));
      const y1 = Math.min(pixH, Math.ceil(y + rh));
      for (let py = y0; py < y1; py++) {
        buf.fill(0, (py * pixW + x0) * 4, (py * pixW + x1) * 4);
      }
    },
    fillText() { recordColor(this.fillStyle, 1); },
    strokeText() {},
    measureText: (t) => ({ width: String(t || '').length * 7 }),
    drawImage() {},
    createLinearGradient: () => makeGradient(),
    createRadialGradient: () => makeGradient(),
    createConicGradient: () => makeGradient(),
    createPattern: () => ({}),
    createImageData(w, h) {
      const ww = Math.max(1, Math.floor(w || 1));
      const hh = Math.max(1, Math.floor(h || 1));
      return { width: ww, height: hh, data: new Uint8ClampedArray(ww * hh * 4) };
    },
    getImageData(sx, sy, sw, sh) {
      const ww = Math.max(1, Math.floor(sw || canvas.width || 1));
      const hh = Math.max(1, Math.floor(sh || canvas.height || 1));
      const buf = ensurePixels();
      if (buf && sx === 0 && sy === 0 && ww === pixW && hh === pixH) {
        return { width: ww, height: hh, data: new Uint8ClampedArray(buf) };
      }
      return { width: ww, height: hh, data: new Uint8ClampedArray(ww * hh * 4) };
    },
    putImageData(imgData, dx = 0, dy = 0) {
      if (!imgData || !imgData.data) return;
      const buf = ensurePixels();
      if (buf && dx === 0 && dy === 0 && imgData.width === pixW && imgData.height === pixH) {
        buf.set(imgData.data);
        canvas.__pixels = buf;
        canvas.__pixW = pixW;
        canvas.__pixH = pixH;
      }
      // Compute sample average color
      const d = imgData.data;
      const step = Math.max(1, Math.floor((d.length / 4) / 256)) * 4;
      let r = 0, g = 0, b = 0, c = 0;
      for (let i = 0; i < d.length; i += step) {
        if (d[i + 3] > 10) { r += d[i]; g += d[i + 1]; b += d[i + 2]; c++; }
      }
      if (c > 0) canvas.__avgRgba = [Math.round(r / c), Math.round(g / c), Math.round(b / c), 255];
    },
    setLineDash() {},
    getLineDash: () => [],
  };
  return new Proxy(ctx, {
    get(target, prop) {
      if (prop in target) return target[prop];
      if (typeof prop === 'string') return () => undefined;
      return undefined;
    },
  });
}

function makeClassList() {
  const set = new Set();
  return {
    add(...cls) { for (const c of cls) set.add(c); },
    remove(...cls) { for (const c of cls) set.delete(c); },
    toggle(c, force) {
      if (force === true) { set.add(c); return true; }
      if (force === false) { set.delete(c); return false; }
      if (set.has(c)) { set.delete(c); return false; }
      set.add(c); return true;
    },
    contains: (c) => set.has(c),
  };
}

function makeMockElement(tagName, id = '') {
  const tag = String(tagName || 'div').toUpperCase();
  const listeners = new Map();
  const attrs = new Map();
  const el = {
    tagName: tag,
    nodeName: tag,
    nodeType: 1,
    id,
    className: '',
    classList: makeClassList(),
    style: new Proxy({}, { get: (t, k) => (k in t ? t[k] : ''), set: (t, k, v) => { t[k] = v; return true; } }),
    dataset: {},
    children: [],
    childNodes: [],
    parentNode: null,
    parentElement: null,
    innerHTML: '',
    textContent: '',
    innerText: '',
    value: '',
    checked: false,
    disabled: false,
    hidden: false,
    tabIndex: 0,
    clientWidth: 1280,
    clientHeight: 720,
    offsetWidth: 1280,
    offsetHeight: 720,
    scrollWidth: 1280,
    scrollHeight: 720,
    width: tag === 'CANVAS' ? 1280 : 1280,
    height: tag === 'CANVAS' ? 720 : 720,
    getBoundingClientRect: () => ({ left: 0, top: 0, right: 1280, bottom: 720, width: 1280, height: 720, x: 0, y: 0 }),
    appendChild(child) {
      if (child) {
        child.parentNode = this;
        child.parentElement = this;
        this.children.push(child);
        this.childNodes.push(child);
      }
      return child;
    },
    prepend(child) { return this.appendChild(child); },
    append(...kids) { for (const k of kids) this.appendChild(k); },
    add(child) { return this.appendChild(child); },
    get options() { return this.children; },
    insertBefore(child) { return this.appendChild(child); },
    removeChild(child) {
      const i = this.children.indexOf(child);
      if (i >= 0) this.children.splice(i, 1);
      return child;
    },
    remove() {},
    replaceChildren() { this.children.length = 0; },
    setAttribute(k, v) { attrs.set(k, String(v)); if (k === 'id') this.id = String(v); },
    getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
    removeAttribute(k) { attrs.delete(k); },
    hasAttribute: (k) => attrs.has(k),
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) { listeners.get(type)?.delete(fn); },
    dispatchEvent(evt) {
      const fns = listeners.get(evt?.type);
      if (fns) for (const fn of fns) { try { fn.call(this, evt); } catch {} }
      return true;
    },
    click() { this.dispatchEvent({ type: 'click', target: this, preventDefault() {}, stopPropagation() {} }); },
    focus() {},
    blur() {},
    setPointerCapture() {},
    releasePointerCapture() {},
    requestPointerLock() {},
    querySelector(sel) {
      if (!sel) return null;
      const s = sel.trim();
      const match = (node) => {
        if (s.startsWith('#')) return node.id === s.slice(1);
        if (s.startsWith('.')) return node.classList.contains(s.slice(1));
        return node.tagName.toLowerCase() === s.toLowerCase();
      };
      const stack = [...this.children];
      while (stack.length > 0) {
        const cur = stack.shift();
        if (match(cur)) return cur;
        if (cur.children?.length) stack.push(...cur.children);
      }
      return null;
    },
    querySelectorAll(sel) {
      if (!sel) return [];
      const s = sel.trim();
      const match = (node) => {
        if (s.startsWith('#')) return node.id === s.slice(1);
        if (s.startsWith('.')) return node.classList.contains(s.slice(1));
        return node.tagName.toLowerCase() === s.toLowerCase();
      };
      const out = [];
      const stack = [...this.children];
      while (stack.length > 0) {
        const cur = stack.shift();
        if (match(cur)) out.push(cur);
        if (cur.children?.length) stack.push(...cur.children);
      }
      return out;
    },
    closest: () => null,
    cloneNode() { return makeMockElement(tag, ''); },
  };
  if (tag === 'CANVAS') {
    let ctx2d = null;
    let ctxGl = null;
    el.getContext = function getContext(kind) {
      if (kind === '2d') {
        if (!ctx2d) ctx2d = createMockCanvas2DContext(el);
        return ctx2d;
      }
      if (kind === 'webgl2' || kind === 'webgl' || kind === 'experimental-webgl') {
        if (!ctxGl) ctxGl = createMockWebGL2Context(el);
        return ctxGl;
      }
      return null;
    };
    el.toDataURL = () => 'data:image/png;base64,';
    el.toBlob = (cb) => cb && cb(new Blob());
    el.transferControlToOffscreen = () => el;
  }
  return el;
}

function makeMockAudioNode() {
  const param = {
    value: 0,
    setValueAtTime() { return this; },
    linearRampToValueAtTime() { return this; },
    exponentialRampToValueAtTime() { return this; },
    setTargetAtTime() { return this; },
    setValueCurveAtTime() { return this; },
    cancelScheduledValues() { return this; },
  };
  const node = {
    connect(dest) { return dest || node; },
    disconnect() {},
    start() {},
    stop() {},
    gain: { ...param, value: 1 },
    frequency: { ...param, value: 440 },
    detune: { ...param },
    Q: { ...param, value: 1 },
    pan: { ...param },
    delayTime: { ...param },
    playbackRate: { ...param, value: 1 },
    threshold: { ...param },
    knee: { ...param },
    ratio: { ...param },
    attack: { ...param },
    release: { ...param },
    positionX: { ...param }, positionY: { ...param }, positionZ: { ...param },
    orientationX: { ...param }, orientationY: { ...param }, orientationZ: { ...param },
    buffer: null,
    loop: false,
    type: 'sine',
    fftSize: 256,
    frequencyBinCount: 128,
    getByteFrequencyData(a) { if (a?.fill) a.fill(0); },
    getFloatFrequencyData(a) { if (a?.fill) a.fill(-100); },
  };
  return node;
}

class MockAudioContext {
  constructor(_opts) {
    this.sampleRate = 48000;
    this.currentTime = 0;
    this.state = 'running';
    this.destination = makeMockAudioNode();
    this.listener = makeMockAudioNode();
  }
  createGain() { return makeMockAudioNode(); }
  createOscillator() { return makeMockAudioNode(); }
  createBiquadFilter() { return makeMockAudioNode(); }
  createBufferSource() { return makeMockAudioNode(); }
  createConvolver() { return makeMockAudioNode(); }
  createDynamicsCompressor() { return makeMockAudioNode(); }
  createPanner() { return makeMockAudioNode(); }
  createStereoPanner() { return makeMockAudioNode(); }
  createWaveShaper() { return makeMockAudioNode(); }
  createDelay() { return makeMockAudioNode(); }
  createChannelMerger() { return makeMockAudioNode(); }
  createChannelSplitter() { return makeMockAudioNode(); }
  createAnalyser() { return makeMockAudioNode(); }
  createBuffer(channels, length, sampleRate) {
    const ch = Array.from({ length: Math.max(1, channels) }, () => new Float32Array(Math.min(length, 48000 * 4)));
    return {
      numberOfChannels: channels,
      length,
      sampleRate: sampleRate || 48000,
      duration: length / (sampleRate || 48000),
      getChannelData: (i) => ch[Math.min(i, ch.length - 1)],
      copyToChannel() {},
      copyFromChannel() {},
    };
  }
  decodeAudioData() { return Promise.resolve(this.createBuffer(2, 1024, 48000)); }
  resume() { return Promise.resolve(); }
  suspend() { return Promise.resolve(); }
  close() { return Promise.resolve(); }
  startRendering() { return Promise.resolve(this.createBuffer(2, 1024, 48000)); }
}

function installBrowserEnvironment(html, searchQuery, extractedFiles) {
  const idMap = new Map();
  const tagMap = new Map();

  const headEl = makeMockElement('head', '');
  const bodyEl = makeMockElement('body', '');
  const docEl = makeMockElement('html', '');
  docEl.appendChild(headEl);
  docEl.appendChild(bodyEl);

  // Lightweight HTML DOM tree parser (captures nested tags like <div id="load"><i></i></div>, classes, and IDs)
  const voidTags = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'param', 'source', 'track', 'wbr']);
  const strippedHtml = html
    .replace(/<script[\s\S]*?<\/script>/gi, '')
    .replace(/<style[\s\S]*?<\/style>/gi, '')
    .replace(/<!--[\s\S]*?-->/g, '');
  const bodyMatch = strippedHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  const bodyInner = bodyMatch ? bodyMatch[1] : strippedHtml;
  const tagStack = [bodyEl];
  const tokRe = /<\/?([a-zA-Z0-9-]+)([^>]*)>/g;
  let m;
  while ((m = tokRe.exec(bodyInner)) !== null) {
    const full = m[0];
    const tag = m[1].toLowerCase();
    const attrStr = m[2];
    if (full.startsWith('</')) {
      for (let i = tagStack.length - 1; i >= 1; i--) {
        if (tagStack[i].tagName.toLowerCase() === tag) {
          tagStack.length = i;
          break;
        }
      }
      continue;
    }
    const idMatch = attrStr.match(/\bid\s*=\s*["']([^"']+)["']/i);
    const clsMatch = attrStr.match(/\bclass\s*=\s*["']([^"']+)["']/i);
    const id = idMatch ? idMatch[1] : '';
    const el = makeMockElement(tag, id);
    if (clsMatch) {
      el.className = clsMatch[1];
      for (const c of clsMatch[1].split(/\s+/)) {
        if (c) el.classList.add(c);
      }
    }
    if (id) idMap.set(id, el);
    if (!tagMap.has(tag)) tagMap.set(tag, []);
    tagMap.get(tag).push(el);
    tagStack[tagStack.length - 1].appendChild(el);
    const selfClosing = full.endsWith('/>') || voidTags.has(tag);
    if (!selfClosing) tagStack.push(el);
  }

  const winListeners = new Map();
  const docListeners = new Map();

  const documentMock = {
    documentElement: docEl,
    head: headEl,
    body: bodyEl,
    title: '',
    readyState: 'complete',
    visibilityState: 'visible',
    hidden: false,
    pointerLockElement: null,
    fullscreenElement: null,
    activeElement: bodyEl,
    createElement(tag) {
      const el = makeMockElement(tag, '');
      const t = String(tag).toLowerCase();
      if (!tagMap.has(t)) tagMap.set(t, []);
      tagMap.get(t).push(el);
      return el;
    },
    createElementNS(_ns, tag) { return this.createElement(tag); },
    createTextNode: (t) => ({ nodeType: 3, textContent: String(t || '') }),
    createDocumentFragment: () => makeMockElement('fragment', ''),
    getElementById(id) {
      return idMap.get(id) || null;
    },
    getElementsByTagName(tag) {
      return tagMap.get(String(tag).toLowerCase()) || [];
    },
    getElementsByClassName(cls) {
      return bodyEl.querySelectorAll(`.${cls}`);
    },
    querySelector(sel) {
      if (!sel) return null;
      const s = sel.trim();
      if (s.startsWith('#') && !s.includes(' ')) return idMap.get(s.slice(1)) || null;
      if (s === 'body') return bodyEl;
      if (s === 'head') return headEl;
      if (s === 'canvas') return (tagMap.get('canvas') || [])[0] || null;
      // Support descendant selectors like "#load i" or ".hud .bar"
      if (s.includes(' ')) {
        const parts = s.split(/\s+/).filter(Boolean);
        let cur = bodyEl;
        for (const p of parts) {
          if (!cur) return null;
          cur = p.startsWith('#') ? (idMap.get(p.slice(1)) || cur.querySelector(p)) : cur.querySelector(p);
        }
        return cur;
      }
      return bodyEl.querySelector(s);
    },
    querySelectorAll(sel) {
      if (!sel) return [];
      const s = sel.trim();
      if (s.includes(' ')) {
        const one = this.querySelector(s);
        return one ? [one] : [];
      }
      return bodyEl.querySelectorAll(s);
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, new Set());
      docListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) { docListeners.get(type)?.delete(fn); },
    dispatchEvent(evt) {
      const fns = docListeners.get(evt?.type);
      if (fns) for (const fn of fns) { try { fn.call(this, evt); } catch {} }
      return true;
    },
    exitPointerLock() {},
    exitFullscreen() { return Promise.resolve(); },
    fonts: { ready: Promise.resolve(), add() {} },
  };

  // Controllable virtual rAF queue + virtual clock
  let rafIdSeq = 1;
  const rafQueue = new Map();
  let virtualNowMs = 0;

  const rafController = {
    get nowMs() { return virtualNowMs; },
    setNowMs(ms) { virtualNowMs = ms; },
    pendingCount() { return rafQueue.size; },
    stepOnce(dtMs = 16.6667) {
      virtualNowMs += dtMs;
      const batch = [...rafQueue.entries()];
      rafQueue.clear();
      for (const [, cb] of batch) {
        try { cb(virtualNowMs); } catch (err) {
          if (globalThis.__fworldVerbose) console.error('[rAF warn]', err?.message || err);
        }
      }
      return batch.length;
    },
    clear() { rafQueue.clear(); },
  };

  const origPerfNow = performance.now.bind(performance);
  let useVirtualPerf = false;
  rafController.setVirtualPerf = (v) => { useVirtualPerf = v; };

  globalThis.window = globalThis;
  globalThis.self = globalThis;
  globalThis.document = documentMock;
  globalThis.innerWidth = 1280;
  globalThis.innerHeight = 720;
  globalThis.devicePixelRatio = 1;
  globalThis.screen = { width: 1280, height: 720, availWidth: 1280, availHeight: 720, colorDepth: 24 };
  globalThis.location = {
    href: `http://127.0.0.1/${searchQuery || ''}`,
    origin: 'http://127.0.0.1',
    protocol: 'http:',
    host: '127.0.0.1',
    hostname: '127.0.0.1',
    port: '',
    pathname: '/index.html',
    search: searchQuery || '',
    hash: '',
  };
  try {
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: {
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15',
        platform: 'MacIntel',
        language: 'en-US',
        languages: ['en-US'],
        hardwareConcurrency: Math.min(4, Math.max(2, os.cpus().length)),
        maxTouchPoints: 0,
        gpu: undefined,
      },
    });
  } catch {}
  globalThis.requestAnimationFrame = (cb) => {
    const id = rafIdSeq++;
    rafQueue.set(id, cb);
    return id;
  };
  globalThis.cancelAnimationFrame = (id) => { rafQueue.delete(id); };
  globalThis.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} });
  globalThis.getComputedStyle = () => new Proxy({}, { get: () => '' });
  globalThis.addEventListener = (type, fn) => {
    if (!winListeners.has(type)) winListeners.set(type, new Set());
    winListeners.get(type).add(fn);
  };
  globalThis.removeEventListener = (type, fn) => { winListeners.get(type)?.delete(fn); };
  globalThis.dispatchEvent = (evt) => {
    const fns = winListeners.get(evt?.type);
    if (fns) for (const fn of fns) { try { fn.call(globalThis, evt); } catch {} }
    return true;
  };
  globalThis.ResizeObserver = class ResizeObserver { observe() {} unobserve() {} disconnect() {} };
  globalThis.IntersectionObserver = class IntersectionObserver { observe() {} unobserve() {} disconnect() {} };
  globalThis.MutationObserver = class MutationObserver { observe() {} disconnect() {} };
  globalThis.HTMLElement = class HTMLElement {};
  globalThis.HTMLCanvasElement = class HTMLCanvasElement {};
  globalThis.Element = class Element {};
  globalThis.Node = class Node {};
  globalThis.Option = class Option {
    constructor(text = '', value = '', defaultSelected = false, selected = false) {
      const el = makeMockElement('option', '');
      el.textContent = String(text);
      el.value = String(value);
      el.defaultSelected = Boolean(defaultSelected);
      el.selected = Boolean(selected);
      return el;
    }
  };
  // Capture Blob text synchronously so `new Worker(URL.createObjectURL(new Blob([src])))` runs authentically in-process
  const OrigBlob = globalThis.Blob;
  const blobUrlStore = new Map();
  let blobUrlSeq = 1;
  globalThis.Blob = class FWorldBlob extends OrigBlob {
    constructor(parts = [], options = {}) {
      super(parts, options);
      try {
        this.__fworldText = parts.map((p) => (typeof p === 'string' ? p : Buffer.isBuffer(p) ? p.toString('utf8') : '')).join('');
      } catch {
        this.__fworldText = '';
      }
    }
  };
  URL.createObjectURL = (blob) => {
    const u = `blob:fworld://local/${blobUrlSeq++}`;
    blobUrlStore.set(u, blob?.__fworldText || '');
    return u;
  };
  URL.revokeObjectURL = (u) => { blobUrlStore.delete(u); };

  globalThis.Worker = class FWorldWorker {
    constructor(scriptUrl) {
      this.onmessage = null;
      this.onerror = null;
      this._listeners = new Map();
      this._terminated = false;
      const src = blobUrlStore.get(String(scriptUrl)) || '';
      const wrappedSrc = `
        const { parentPort } = require('node:worker_threads');
        globalThis.self = globalThis;
        const _ls = new Map();
        globalThis.addEventListener = (t, f) => { if (!_ls.has(t)) _ls.set(t, new Set()); _ls.get(t).add(f); };
        globalThis.removeEventListener = (t, f) => { _ls.get(t)?.delete(f); };
        globalThis.postMessage = (data, transfer) => parentPort.postMessage(data, transfer);
        globalThis.close = () => process.exit(0);
        parentPort.on('message', (data) => {
          const evt = { type: 'message', data };
          if (typeof globalThis.onmessage === 'function') globalThis.onmessage(evt);
          const s = _ls.get('message');
          if (s) for (const fn of s) fn(evt);
        });
        ${src}
      `;
      this._nw = new NodeWorker(wrappedSrc, { eval: true });
      this._nw.on('message', (data) => {
        if (this._terminated) return;
        const evt = { type: 'message', data };
        try { if (typeof this.onmessage === 'function') this.onmessage(evt); } catch (e) { if (this.onerror) this.onerror(e); }
        const ls = this._listeners.get('message');
        if (ls) for (const fn of ls) { try { fn(evt); } catch {} }
      });
      this._nw.on('error', (err) => {
        if (typeof this.onerror === 'function') this.onerror(err);
        else console.error('[FWorldWorker thread error]', err?.stack || err);
      });
    }
    postMessage(data, transfer) {
      if (!this._terminated) this._nw.postMessage(data, transfer);
    }
    addEventListener(type, fn) {
      if (!this._listeners.has(type)) this._listeners.set(type, new Set());
      this._listeners.get(type).add(fn);
    }
    removeEventListener(type, fn) { this._listeners.get(type)?.delete(fn); }
    terminate() {
      this._terminated = true;
      this._nw.terminate().catch(() => {});
    }
  };

  globalThis.Path2D = class Path2D { moveTo() {} lineTo() {} bezierCurveTo() {} quadraticCurveTo() {} arc() {} rect() {} closePath() {} };
  globalThis.ImageData = class ImageData {
    constructor(a, b, c) {
      if (a instanceof Uint8ClampedArray) { this.data = a; this.width = b; this.height = c || (a.length / (4 * b)); }
      else { this.width = a || 1; this.height = b || 1; this.data = new Uint8ClampedArray(this.width * this.height * 4); }
    }
  };
  globalThis.OffscreenCanvas = class OffscreenCanvas {
    constructor(w = 256, h = 256) {
      const c = makeMockElement('canvas', '');
      c.width = w; c.height = h;
      return c;
    }
  };
  globalThis.Image = class Image {
    constructor() { this.width = 1; this.height = 1; this.complete = true; }
    set src(_v) { if (this.onload) queueMicrotask(() => this.onload()); }
  };
  globalThis.Audio = class Audio {
    play() { return Promise.resolve(); }
    pause() {}
    addEventListener() {}
  };
  globalThis.AudioContext = MockAudioContext;
  globalThis.webkitAudioContext = MockAudioContext;
  globalThis.OfflineAudioContext = MockAudioContext;
  globalThis.localStorage = { getItem: () => null, setItem() {}, removeItem() {}, clear() {} };
  globalThis.sessionStorage = { getItem: () => null, setItem() {}, removeItem() {}, clear() {} };
  globalThis.KeyboardEvent = class KeyboardEvent {
    constructor(type, init = {}) { Object.assign(this, { type, key: '', code: '', preventDefault() {}, stopPropagation() {} }, init); }
  };
  globalThis.MouseEvent = class MouseEvent {
    constructor(type, init = {}) { Object.assign(this, { type, clientX: 0, clientY: 0, button: 0, preventDefault() {}, stopPropagation() {} }, init); }
  };
  globalThis.PointerEvent = class PointerEvent extends globalThis.MouseEvent {};
  globalThis.WheelEvent = class WheelEvent extends globalThis.MouseEvent {};
  globalThis.CustomEvent = class CustomEvent {
    constructor(type, init = {}) { Object.assign(this, { type, detail: init.detail ?? null }); }
  };
  globalThis.fetch = async (url) => {
    const u = String(url).replace(/^https?:\/\/[^/]+/, '').replace(/^\/+/, '');
    const buf = extractedFiles.get(`ui/web/${u}`) || extractedFiles.get(u);
    if (buf) {
      return {
        ok: true, status: 200,
        text: async () => buf.toString('utf8'),
        json: async () => JSON.parse(buf.toString('utf8')),
        arrayBuffer: async () => buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
      };
    }
    return { ok: false, status: 404, text: async () => '', json: async () => ({}), arrayBuffer: async () => new ArrayBuffer(0) };
  };
  const perfNowProxy = () => (useVirtualPerf ? virtualNowMs : origPerfNow());
  try { performance.now = perfNowProxy; } catch {}

  return { rafController, documentMock, idMap };
}

// ============================================================================
// Math Helpers (Color Space, Octahedral Normals, 4x4 Matrix, Quaternion)
// ============================================================================
function linearToSrgbChannel(c) {
  const x = Math.max(0, Math.min(1, Number.isFinite(c) ? c : 0));
  return x <= 0.0031308 ? x * 12.92 : 1.055 * Math.pow(x, 1 / 2.4) - 0.055;
}

function linearToSrgbU8(c) {
  return Math.max(0, Math.min(255, Math.round(linearToSrgbChannel(c) * 255)));
}

function srgbToLinearChannel(c) {
  const x = Math.max(0, Math.min(1, c));
  return x <= 0.04045 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4);
}

// Standard Cigolle octahedral normal encoding to snorm16 [-32767..=32767]
function encodeOctNormal(nx, ny, nz) {
  const len = Math.hypot(nx, ny, nz);
  let x = 0, y = 1, z = 0;
  if (len > 1e-8) {
    x = nx / len; y = ny / len; z = nz / len;
  }
  const l1 = Math.abs(x) + Math.abs(y) + Math.abs(z) || 1;
  let ox = x / l1;
  let oy = y / l1;
  if (z < 0) {
    const tx = (1 - Math.abs(oy)) * (ox >= 0 ? 1 : -1);
    const ty = (1 - Math.abs(ox)) * (oy >= 0 ? 1 : -1);
    ox = tx;
    oy = ty;
  }
  return [
    Math.max(-32767, Math.min(32767, Math.round(ox * 32767))),
    Math.max(-32767, Math.min(32767, Math.round(oy * 32767))),
  ];
}

// Column-major 4x4 (Three.js Matrix4.elements) helpers
function mat4Identity() {
  return [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1];
}

function mat4Multiply(a, b, out = new Array(16)) {
  const a11 = a[0], a12 = a[4], a13 = a[8], a14 = a[12];
  const a21 = a[1], a22 = a[5], a23 = a[9], a24 = a[13];
  const a31 = a[2], a32 = a[6], a33 = a[10], a34 = a[14];
  const a41 = a[3], a42 = a[7], a43 = a[11], a44 = a[15];

  const b11 = b[0], b12 = b[4], b13 = b[8], b14 = b[12];
  const b21 = b[1], b22 = b[5], b23 = b[9], b24 = b[13];
  const b31 = b[2], b32 = b[6], b33 = b[10], b34 = b[14];
  const b41 = b[3], b42 = b[7], b43 = b[11], b44 = b[15];

  out[0] = a11 * b11 + a12 * b21 + a13 * b31 + a14 * b41;
  out[4] = a11 * b12 + a12 * b22 + a13 * b32 + a14 * b42;
  out[8] = a11 * b13 + a12 * b23 + a13 * b33 + a14 * b43;
  out[12] = a11 * b14 + a12 * b24 + a13 * b34 + a14 * b44;

  out[1] = a21 * b11 + a22 * b21 + a23 * b31 + a24 * b41;
  out[5] = a21 * b12 + a22 * b22 + a23 * b32 + a24 * b42;
  out[9] = a21 * b13 + a22 * b23 + a23 * b33 + a24 * b43;
  out[13] = a21 * b14 + a22 * b24 + a23 * b34 + a24 * b44;

  out[2] = a31 * b11 + a32 * b21 + a33 * b31 + a34 * b41;
  out[6] = a31 * b12 + a32 * b22 + a33 * b32 + a34 * b42;
  out[10] = a31 * b13 + a32 * b23 + a33 * b33 + a34 * b43;
  out[14] = a31 * b14 + a32 * b24 + a33 * b34 + a34 * b44;

  out[3] = a41 * b11 + a42 * b21 + a43 * b31 + a44 * b41;
  out[7] = a41 * b12 + a42 * b22 + a43 * b32 + a44 * b42;
  out[11] = a41 * b13 + a42 * b23 + a43 * b33 + a44 * b43;
  out[15] = a41 * b14 + a42 * b24 + a43 * b34 + a44 * b44;
  return out;
}

function mat4Invert(m) {
  const n11 = m[0], n21 = m[1], n31 = m[2], n41 = m[3];
  const n12 = m[4], n22 = m[5], n32 = m[6], n42 = m[7];
  const n13 = m[8], n23 = m[9], n33 = m[10], n43 = m[11];
  const n14 = m[12], n24 = m[13], n34 = m[14], n44 = m[15];

  const t11 = n23 * n34 * n42 - n24 * n33 * n42 + n24 * n32 * n43 - n22 * n34 * n43 - n23 * n32 * n44 + n22 * n33 * n44;
  const t12 = n14 * n33 * n42 - n13 * n34 * n42 - n14 * n32 * n43 + n12 * n34 * n43 + n13 * n32 * n44 - n12 * n33 * n44;
  const t13 = n13 * n24 * n42 - n14 * n23 * n42 + n14 * n22 * n43 - n12 * n24 * n43 - n13 * n22 * n44 + n12 * n23 * n44;
  const t14 = n14 * n23 * n32 - n13 * n24 * n32 - n14 * n22 * n33 + n12 * n24 * n33 + n13 * n22 * n34 - n12 * n23 * n34;

  const det = n11 * t11 + n21 * t12 + n31 * t13 + n41 * t14;
  if (!Number.isFinite(det) || Math.abs(det) < 1e-12) return null;
  const detInv = 1 / det;
  const out = new Array(16);
  out[0] = t11 * detInv;
  out[1] = (n24 * n33 * n41 - n23 * n34 * n41 - n24 * n31 * n43 + n21 * n34 * n43 + n23 * n31 * n44 - n21 * n33 * n44) * detInv;
  out[2] = (n22 * n34 * n41 - n24 * n32 * n41 + n24 * n31 * n42 - n21 * n34 * n42 - n22 * n31 * n44 + n21 * n32 * n44) * detInv;
  out[3] = (n23 * n32 * n41 - n22 * n33 * n41 - n23 * n31 * n42 + n21 * n33 * n42 + n22 * n31 * n43 - n21 * n32 * n43) * detInv;
  out[4] = t12 * detInv;
  out[5] = (n13 * n34 * n41 - n14 * n33 * n41 + n14 * n31 * n43 - n11 * n34 * n43 - n13 * n31 * n44 + n11 * n33 * n44) * detInv;
  out[6] = (n14 * n32 * n41 - n12 * n34 * n41 - n14 * n31 * n42 + n11 * n34 * n42 + n12 * n31 * n44 - n11 * n32 * n44) * detInv;
  out[7] = (n12 * n33 * n41 - n13 * n32 * n41 + n13 * n31 * n42 - n11 * n33 * n42 - n12 * n31 * n43 + n11 * n32 * n43) * detInv;
  out[8] = t13 * detInv;
  out[9] = (n14 * n23 * n41 - n13 * n24 * n41 - n14 * n21 * n43 + n11 * n24 * n43 + n13 * n21 * n44 - n11 * n23 * n44) * detInv;
  out[10] = (n12 * n24 * n41 - n14 * n22 * n41 + n14 * n21 * n42 - n11 * n24 * n42 - n12 * n21 * n44 + n11 * n22 * n44) * detInv;
  out[11] = (n13 * n22 * n41 - n12 * n23 * n41 - n13 * n21 * n42 + n11 * n23 * n42 + n12 * n21 * n43 - n11 * n22 * n43) * detInv;
  out[12] = t14 * detInv;
  out[13] = (n13 * n24 * n31 - n14 * n23 * n31 + n14 * n21 * n33 - n11 * n24 * n33 - n13 * n21 * n34 + n11 * n23 * n34) * detInv;
  out[14] = (n14 * n22 * n31 - n12 * n24 * n31 - n14 * n21 * n32 + n11 * n24 * n32 + n12 * n21 * n34 - n11 * n22 * n34) * detInv;
  out[15] = (n12 * n23 * n31 - n13 * n22 * n31 + n13 * n21 * n32 - n11 * n23 * n32 - n12 * n21 * n33 + n11 * n22 * n33) * detInv;
  return out;
}

function mat4Decompose(e) {
  let sx = Math.hypot(e[0], e[1], e[2]);
  const sy = Math.hypot(e[4], e[5], e[6]);
  const sz = Math.hypot(e[8], e[9], e[10]);

  // Determinant sign check for reflection
  const det =
    e[0] * (e[5] * e[10] - e[6] * e[9]) -
    e[4] * (e[1] * e[10] - e[2] * e[9]) +
    e[8] * (e[1] * e[6] - e[2] * e[5]);
  if (det < 0) sx = -sx;

  const pos = [e[12], e[13], e[14]];
  const scale = [sx, sy, sz];

  const invSX = Math.abs(sx) > 1e-10 ? 1 / sx : 0;
  const invSY = Math.abs(sy) > 1e-10 ? 1 / sy : 0;
  const invSZ = Math.abs(sz) > 1e-10 ? 1 / sz : 0;

  const m11 = e[0] * invSX, m21 = e[1] * invSX, m31 = e[2] * invSX;
  const m12 = e[4] * invSY, m22 = e[5] * invSY, m32 = e[6] * invSY;
  const m13 = e[8] * invSZ, m23 = e[9] * invSZ, m33 = e[10] * invSZ;

  const trace = m11 + m22 + m33;
  let qx, qy, qz, qw;
  if (trace > 0) {
    const s = 0.5 / Math.sqrt(trace + 1.0);
    qw = 0.25 / s;
    qx = (m32 - m23) * s;
    qy = (m13 - m31) * s;
    qz = (m21 - m12) * s;
  } else if (m11 > m22 && m11 > m33) {
    const s = 2.0 * Math.sqrt(Math.max(1e-12, 1.0 + m11 - m22 - m33));
    qw = (m32 - m23) / s;
    qx = 0.25 * s;
    qy = (m12 + m21) / s;
    qz = (m13 + m31) / s;
  } else if (m22 > m33) {
    const s = 2.0 * Math.sqrt(Math.max(1e-12, 1.0 + m22 - m11 - m33));
    qw = (m13 - m31) / s;
    qx = (m12 + m21) / s;
    qy = 0.25 * s;
    qz = (m23 + m32) / s;
  } else {
    const s = 2.0 * Math.sqrt(Math.max(1e-12, 1.0 + m33 - m11 - m22));
    qw = (m21 - m12) / s;
    qx = (m13 + m31) / s;
    qy = (m23 + m32) / s;
    qz = 0.25 * s;
  }
  const qLen = Math.hypot(qx, qy, qz, qw) || 1;
  return { pos, quat: [qx / qLen, qy / qLen, qz / qLen, qw / qLen], scale };
}

function mat4ToRowMajor3x4(e) {
  return [
    e[0], e[4], e[8], e[12],
    e[1], e[5], e[9], e[13],
    e[2], e[6], e[10], e[14],
  ];
}

function mat4MaxAxisScale(e) {
  const sx = Math.hypot(e[0], e[1], e[2]);
  const sy = Math.hypot(e[4], e[5], e[6]);
  const sz = Math.hypot(e[8], e[9], e[10]);
  return Math.max(sx, sy, sz);
}

function mat4Diff(a, b) {
  let d = 0;
  for (let i = 0; i < 16; i++) {
    const v = Math.abs(a[i] - b[i]);
    if (v > d) d = v;
  }
  return d;
}

function lookAtQuat(eye, target, up = [0, 1, 0]) {
  // Three.js RH camera looks down -Z, +Y up, +X right
  let zx = eye[0] - target[0], zy = eye[1] - target[1], zz = eye[2] - target[2];
  let zl = Math.hypot(zx, zy, zz) || 1;
  zx /= zl; zy /= zl; zz /= zl;
  let xx = up[1] * zz - up[2] * zy;
  let xy = up[2] * zx - up[0] * zz;
  let xz = up[0] * zy - up[1] * zx;
  let xl = Math.hypot(xx, xy, xz);
  if (xl < 1e-6) { xx = 1; xy = 0; xz = 0; } else { xx /= xl; xy /= xl; xz /= xl; }
  const yx = zy * xz - zz * xy;
  const yy = zz * xx - zx * xz;
  const yz = zx * xy - zy * xx;
  const m = [
    xx, xy, xz, 0,
    yx, yy, yz, 0,
    zx, zy, zz, 0,
    0, 0, 0, 1,
  ];
  return mat4Decompose(m).quat;
}

// ============================================================================
// Material Classifier (maps Three.js Material + XXL d1 names -> 0..=23)
// ============================================================================
function detectSpecialColorMode(mat, xxlMatNames, nodeFlags) {
  if (nodeFlags === 4) return 'whale';
  const direct = xxlMatNames?.get(mat)?.toLowerCase() || '';
  if (direct === 'straitskin') return 'aquarium';
  if (mat?.name === 'Perimeter rock' || (mat?.uniforms?.rockA?.value && mat?.uniforms?.rockB?.value)) {
    return 'perimeter_rock';
  }
  const frag = typeof mat?.fragmentShader === 'string' ? mat.fragmentShader : '';
  if (frag.includes('float s=col.x,z=col.y')) return 'perimeter_rock';
  if (frag.includes('vec3(.839,.488,.245),col.r')) return 'canyon_rock';
  if (frag.includes('float broken=col.g')) return 'colorado_river';
  return 'standard';
}

function classifyMaterial(mat, mesh, xxlMatNames, nodeFlags = 0) {
  if (nodeFlags === 4) return MAT.Whale;
  const specialMode = detectSpecialColorMode(mat, xxlMatNames, nodeFlags);
  if (specialMode === 'perimeter_rock' || specialMode === 'canyon_rock') return MAT.Stone;
  if (specialMode === 'colorado_river' || specialMode === 'aquarium') return MAT.Water;

  const names = [];
  if (xxlMatNames && xxlMatNames.has(mat)) names.push(xxlMatNames.get(mat));
  if (mat?.name) names.push(mat.name);
  if (mat?.userData?.materialName) names.push(mat.userData.materialName);
  if (mesh?.name) names.push(mesh.name);
  if (mesh?.parent?.name) names.push(mesh.parent.name);
  const label = names.join(' ').toLowerCase();

  // Exact XXL d1 keys first
  const direct = xxlMatNames?.get(mat);
  if (direct) {
    const k = direct.toLowerCase();
    if (k === 'base') return MAT.Base;
    if (k === 'iron' || k === 'harpbell') return MAT.Iron;
    if (k === 'cloth') return MAT.Cloth;
    if (k === 'wood' || k === 'harpwalnut') return MAT.Wood;
    if (k === 'lit' || k === 'readinglight' || k === 'harpbead') return MAT.Lit;
    if (k === 'leaf') return MAT.Leaf;
    if (k === 'glass' || k === 'window') return MAT.Glass;
    if (k === 'terrain') return MAT.Terrain;
    if (k === 'stone' || k === 'harpsoot') return MAT.Stone;
    if (k === 'wet') return MAT.Wet;
    if (k === 'sand') return MAT.Sand;
    if (k === 'water' || k === 'ocean' || k === 'pool' || k === 'aquarium' || k === 'straitskin') return MAT.Water;
    if (k === 'foam') return MAT.Foam;
    if (k === 'tile') return MAT.Tile;
    if (k === 'marble') return MAT.Marble;
    if (k === 'brick') return MAT.Brick;
    if (k === 'asphalt') return MAT.Asphalt;
    if (k === 'snow' || k === 'straitsnow') return MAT.Snow;
    if (k === 'town') return MAT.Town;
    if (k === 'lava') return MAT.Lava;
    if (k === 'mist' || k === 'railmist' || k === 'straitsteam' || k === 'harpdust') return MAT.Mist;
    if (k === 'whale') return MAT.Whale;
    if (k === 'train') return MAT.Train;
  }

  // Name & shader text heuristics
  const frag = typeof mat?.fragmentShader === 'string' ? mat.fragmentShader.toLowerCase() : '';
  const combined = `${label} ${frag.slice(0, 600)}`;

  if (/\b(lava|magma|molten|core_glow|volcano|ember|mantle)\b/.test(combined)) return MAT.Lava;
  if (/\b(whale|dolphin|manta|orca|fish)\b/.test(label)) return MAT.Whale;
  if (/\b(train|shinkansen|locomotive|carriage|bogie|coach)\b/.test(label)) return MAT.Train;
  if (/\b(foam|spray|surf|wake|waterfall)\b/.test(combined)) return MAT.Foam;
  if (/\b(water|ocean|sea|river|lake|canal|lagoon|pond|pool|aquarium)\b/.test(combined)) return MAT.Water;
  if (/\b(mist|steam|smoke|cloud|fog|haze|dust|plume|vapor)\b/.test(label)) return MAT.Mist;
  if (/\b(glass|crystal|prism|lens|mirror|ice)\b/.test(combined)) return MAT.Glass;
  if (/\b(snow|glacier|frost|arctic|tundra)\b/.test(label)) return MAT.Snow;
  if (/\b(leaf|leaves|foliage|canopy|tree|grass|bush|hedge|palm|fern|moss|flora|plant|vine|cherry|sakura)\b/.test(label)) return MAT.Leaf;
  if (/\b(sand|desert|dune|beach|sahara)\b/.test(label)) return MAT.Sand;
  if (/\b(marble|ivory|alabaster|taj|palace|temple|plaster|limestone)\b/.test(label)) return MAT.Marble;
  if (/\b(brick|masonry|chimney)\b/.test(label)) return MAT.Brick;
  if (/\b(tile|terracotta|roof|pagoda|shingle)\b/.test(label)) return MAT.Tile;
  if (/\b(asphalt|road|street|highway|runway|pavement|tarmac)\b/.test(label)) return MAT.Asphalt;
  if (/\b(wood|timber|bark|plank|bamboo|dock|pier|ship|hull|mast|deck|cabin)\b/.test(label)) return MAT.Wood;
  if (/\b(cloth|fabric|flag|sail|banner|tent|awning|canopy)\b/.test(label)) return MAT.Cloth;
  if (/\b(town|city|building|tower|skyscraper|house|villa|window|facade|district)\b/.test(label)) return MAT.Town;
  if (/\b(terrain|ground|earth|mountain|cliff|ridge|hill|island|crust|slice|landscape)\b/.test(label)) return MAT.Terrain;
  if (/\b(stone|rock|granite|boulder|basalt|pyramid|castle|ruin|statue|monument|pillar|wall)\b/.test(label)) return MAT.Stone;
  if (/\b(iron|metal|steel|brass|copper|gold|chrome|bronze|rail|track|gear|engine|armor|mech)\b/.test(label)) return MAT.Iron;
  if (/\b(lit|glow|lamp|lantern|neon|beacon|beam|fire|torch|star|sun|light|laser)\b/.test(label)) return MAT.Lit;

  // PBR property heuristics
  if (mat) {
    if (mat.blending === 2 /* AdditiveBlending */) return MAT.Lit;
    if (mat.emissive && typeof mat.emissive.r === 'number') {
      const ei = mat.emissiveIntensity ?? 1;
      const lum = (mat.emissive.r * 0.2126 + mat.emissive.g * 0.7152 + mat.emissive.b * 0.0722) * ei;
      if (lum > 0.35) return MAT.Lit;
    }
    if (typeof mat.transmission === 'number' && mat.transmission > 0.2) return MAT.Glass;
    if (mat.transparent && typeof mat.opacity === 'number' && mat.opacity < 0.85) {
      if (mat.color && mat.color.b > mat.color.r * 1.15) return MAT.Water;
      return mat.depthWrite === false ? MAT.Mist : MAT.Glass;
    }
    if (typeof mat.metalness === 'number' && mat.metalness >= 0.6) return MAT.Iron;
    if (mat.color && typeof mat.color.r === 'number') {
      const { r, g, b } = mat.color;
      if (g > r * 1.25 && g > b * 1.25 && g > 0.04) return MAT.Leaf;
      if (b > r * 1.4 && b > g * 1.05 && (mat.roughness ?? 1) < 0.4) return MAT.Water;
      if (r > 0.78 && g > 0.78 && b > 0.78 && (mat.roughness ?? 0.5) > 0.6) return MAT.Marble;
    }
  }
  return MAT.Base;
}

function extractMaterialFlags(mat, matId) {
  let flags = 0;
  if (mat?.side === 2 /* DoubleSide */ || matId === MAT.Water) flags |= 1;
  const isTrans =
    Boolean(mat?.transparent) ||
    (typeof mat?.opacity === 'number' && mat.opacity < 0.98) ||
    matId === MAT.Water ||
    matId === MAT.Foam ||
    matId === MAT.Glass ||
    matId === MAT.Mist;
  if (isTrans) flags |= 2;
  if (mat?.blending === 2 /* AdditiveBlending */) flags |= 4;
  if (!isTrans && matId !== MAT.SkyProp && matId !== MAT.Mist) flags |= 8; // cast_shadow
  return flags;
}

function extractMaterialLinearColor(mat, matId) {
  let r = 1, g = 1, b = 1, a = 1;
  let hasExplicit = false;

  if (mat?.color && typeof mat.color.r === 'number') {
    r = mat.color.r; g = mat.color.g; b = mat.color.b;
    hasExplicit = true;
  } else if (mat?.uniforms) {
    for (const key of ['uColor', 'color', 'uBaseColor', 'uAlbedo', 'uTint', 'uWaterColor', 'uDiffuse', 'uSurfaceColor', 'uSkyColor']) {
      const u = mat.uniforms[key]?.value;
      if (!u) continue;
      if (typeof u.r === 'number') { r = u.r; g = u.g; b = u.b; hasExplicit = true; break; }
      if (typeof u.x === 'number' && typeof u.y === 'number' && typeof u.z === 'number') {
        r = u.x; g = u.y; b = u.z; hasExplicit = true; break;
      }
    }
  }

  // Handle dark albedo + bright emissive (glowing windows/lamps/lava)
  if (mat?.emissive && typeof mat.emissive.r === 'number') {
    const ei = mat.emissiveIntensity ?? 1;
    const er = mat.emissive.r * ei, eg = mat.emissive.g * ei, eb = mat.emissive.b * ei;
    const eLum = er * 0.2126 + eg * 0.7152 + eb * 0.0722;
    const cLum = r * 0.2126 + g * 0.7152 + b * 0.0722;
    if (eLum > 0.12 && (!hasExplicit || cLum < 0.08)) {
      r = Math.min(1, r + er);
      g = Math.min(1, g + eg);
      b = Math.min(1, b + eb);
      hasExplicit = true;
    } else if (eLum > 0.2) {
      r = Math.min(1, r * 0.6 + er * 0.6);
      g = Math.min(1, g * 0.6 + eg * 0.6);
      b = Math.min(1, b * 0.6 + eb * 0.6);
    }
  }

  if (typeof mat?.opacity === 'number' && Number.isFinite(mat.opacity)) {
    a = Math.max(0.05, Math.min(1, mat.opacity));
  } else if (matId === MAT.Water) {
    a = 0.88;
  } else if (matId === MAT.Glass) {
    a = 0.55;
  } else if (matId === MAT.Mist) {
    a = 0.45;
  }

  // Texture average tint if CanvasTexture has __avgRgba and no per-pixel sampling
  const mapImg = mat?.map?.image;
  if (mapImg && mapImg.__avgRgba && (!hasExplicit || (r > 0.92 && g > 0.92 && b > 0.92))) {
    const [tr, tg, tb] = mapImg.__avgRgba;
    r *= srgbToLinearChannel(tr / 255);
    g *= srgbToLinearChannel(tg / 255);
    b *= srgbToLinearChannel(tb / 255);
    hasExplicit = true;
  }

  return { r, g, b, a, hasExplicit };
}

function getTexturePixelSampler(mat) {
  const tex = mat?.map;
  if (!tex || !tex.image) return null;
  const img = tex.image;
  if (img.data && img.width > 0 && img.height > 0 && img.data.length >= img.width * img.height * 4) {
    return {
      id: tex.uuid || 'dt',
      w: img.width,
      h: img.height,
      data: img.data,
      isFloat: img.data instanceof Float32Array,
      isLinear: tex.colorSpace === 'srgb-linear' || tex.colorSpace === '',
    };
  }
  if (img.__pixels && img.__pixW > 0 && img.__pixH > 0) {
    return {
      id: tex.uuid || 'ct',
      w: img.__pixW,
      h: img.__pixH,
      data: img.__pixels,
      isFloat: false,
      isLinear: false,
    };
  }
  return null;
}

function sampleTextureLinear(sampler, u, v) {
  const uu = ((u % 1) + 1) % 1;
  const vv = ((v % 1) + 1) % 1;
  const x = Math.min(sampler.w - 1, Math.floor(uu * sampler.w));
  const y = Math.min(sampler.h - 1, Math.floor((1 - vv) * sampler.h));
  const idx = (y * sampler.w + x) * 4;
  if (sampler.isFloat) {
    return [sampler.data[idx], sampler.data[idx + 1], sampler.data[idx + 2]];
  }
  const r = sampler.data[idx] / 255;
  const g = sampler.data[idx + 1] / 255;
  const b = sampler.data[idx + 2] / 255;
  if (sampler.isLinear) return [r, g, b];
  return [srgbToLinearChannel(r), srgbToLinearChannel(g), srgbToLinearChannel(b)];
}

// ============================================================================
// Geometry Extraction & Fidelity-Preserving Spatial Welding
// ============================================================================
function readAttrComp(attr, index, comp) {
  if (attr.isInterleavedBufferAttribute) {
    const arr = attr.data.array;
    const raw = arr[index * attr.data.stride + attr.offset + comp];
    if (!attr.normalized) return raw;
    if (arr instanceof Uint8Array || arr instanceof Uint8ClampedArray) return raw / 255;
    if (arr instanceof Uint16Array) return raw / 65535;
    if (arr instanceof Int8Array) return Math.max(-1, raw / 127);
    if (arr instanceof Int16Array) return Math.max(-1, raw / 32767);
    return raw;
  }
  const arr = attr.array;
  const raw = arr[index * attr.itemSize + comp];
  if (!attr.normalized) return raw;
  if (arr instanceof Uint8Array || arr instanceof Uint8ClampedArray) return raw / 255;
  if (arr instanceof Uint16Array) return raw / 65535;
  if (arr instanceof Int8Array) return Math.max(-1, raw / 127);
  if (arr instanceof Int16Array) return Math.max(-1, raw / 32767);
  return raw;
}

function smoothstep(e0, e1, x) {
  const t = Math.max(0, Math.min(1, (x - e0) / (e1 - e0 || 1e-6)));
  return t * t * (3 - 2 * t);
}

function extractGeometryData(geom, groupStart, groupCount, texSampler, matId, matFlags, colorMode = 'standard', mat = null) {
  const posAttr = geom?.attributes?.position;
  if (!posAttr || posAttr.count < 3) return null;

  const normAttr = geom.attributes.normal || null;
  const uvAttr = geom.attributes.uv || null;
  let colAttr = null;
  for (const cname of ['color', 'aColor', 'aColorPrimary', 'aCol', 'vertexColor']) {
    const a = geom.attributes[cname];
    if (a && !a.isInstancedBufferAttribute && a.itemSize >= 3 && a.count >= posAttr.count) {
      colAttr = a;
      break;
    }
  }
  const idxAttr = geom.index || null;

  // Detect color encoding: Uint8 arrays (normalized or raw 0..255) are sRGB; Float32 > 1.5 is raw 0..255 sRGB; else linear 0..1
  let colIsUint8 = false;
  let colIsRaw255 = false;
  if (colAttr && (colorMode === 'standard' || colorMode === 'whale')) {
    const arr = colAttr.isInterleavedBufferAttribute ? colAttr.data?.array : colAttr.array;
    if (arr instanceof Uint8Array || arr instanceof Uint8ClampedArray) {
      colIsUint8 = true;
      colIsRaw255 = !colAttr.normalized;
    } else if (arr && arr.length >= 3) {
      let maxSample = 0;
      const step = Math.max(1, Math.floor(colAttr.count / 32));
      for (let i = 0; i < colAttr.count; i += step) {
        const v0 = readAttrComp(colAttr, i, 0);
        const v1 = readAttrComp(colAttr, i, 1);
        const v2 = readAttrComp(colAttr, i, 2);
        if (v0 > maxSample) maxSample = v0;
        if (v1 > maxSample) maxSample = v1;
        if (v2 > maxSample) maxSample = v2;
      }
      if (maxSample > 2.0) colIsRaw255 = true;
    }
  }

  let rawIndices;
  if (idxAttr) {
    const total = idxAttr.count;
    const start = Math.max(0, Math.min(total, groupStart || 0));
    const count = groupCount > 0 ? Math.min(groupCount, total - start) : total - start;
    if (count < 3) return null;
    const triCount = Math.floor(count / 3);
    rawIndices = new Uint32Array(triCount * 3);
    for (let i = 0; i < triCount * 3; i++) {
      rawIndices[i] = idxAttr.array[start + i];
    }
  } else {
    const total = posAttr.count;
    const start = Math.max(0, Math.min(total, groupStart || 0));
    const count = groupCount > 0 ? Math.min(groupCount, total - start) : total - start;
    if (count < 3) return null;
    const triCount = Math.floor(count / 3);
    rawIndices = new Uint32Array(triCount * 3);
    for (let i = 0; i < triCount * 3; i++) {
      rawIndices[i] = start + i;
    }
  }

  // Compact referenced vertex range if sub-group
  let vMap = null;
  let vCount = posAttr.count;
  const isSubGroup = groupStart > 0 || (groupCount > 0 && groupCount < (idxAttr ? idxAttr.count : posAttr.count));
  let remapSrc;
  if (isSubGroup) {
    vMap = new Int32Array(posAttr.count).fill(-1);
    const used = [];
    for (let i = 0; i < rawIndices.length; i++) {
      const oldV = rawIndices[i];
      if (oldV >= posAttr.count) continue;
      let nv = vMap[oldV];
      if (nv === -1) {
        nv = used.length;
        vMap[oldV] = nv;
        used.push(oldV);
      }
      rawIndices[i] = nv;
    }
    vCount = used.length;
    remapSrc = used;
  }

  if (vCount < 3 || rawIndices.length < 3) return null;

  const positions = new Float32Array(vCount * 3);
  const normals = new Float32Array(vCount * 3);
  const uvs = new Float32Array(vCount * 2);
  const isSpecialMode = colorMode !== 'standard';
  const hasVertColor = Boolean(colAttr) || Boolean(texSampler && uvAttr) || isSpecialMode;
  const colorsLin = hasVertColor ? new Float32Array(vCount * 4) : null;
  const isTransparent = (matFlags & 2) !== 0;

  // Read Perimeter rock uniform palettes rockA[0..3] / rockB[0..3] (linear THREE.Color arrays)
  const rockA = colorMode === 'perimeter_rock' && Array.isArray(mat?.uniforms?.rockA?.value) ? mat.uniforms.rockA.value : null;
  const rockB = colorMode === 'perimeter_rock' && Array.isArray(mat?.uniforms?.rockB?.value) ? mat.uniforms.rockB.value : null;
  const fallbackRockA = [[0.24, 0.21, 0.19], [0.32, 0.25, 0.18], [0.46, 0.43, 0.37], [0.22, 0.17, 0.12]];
  const fallbackRockB = [[0.14, 0.13, 0.14], [0.21, 0.17, 0.13], [0.31, 0.29, 0.26], [0.15, 0.12, 0.09]];
  const getRockCol = (arr, fb, idx) => {
    const c = arr?.[idx];
    if (c && typeof c.r === 'number') return [c.r, c.g, c.b];
    if (c && typeof c.x === 'number') return [c.x, c.y, c.z];
    return fb[idx];
  };

  let minX = Infinity, minY = Infinity, minZ = Infinity;
  let maxX = -Infinity, maxY = -Infinity, maxZ = -Infinity;

  for (let i = 0; i < vCount; i++) {
    const src = remapSrc ? remapSrc[i] : i;
    const x = readAttrComp(posAttr, src, 0) || 0;
    const y = readAttrComp(posAttr, src, 1) || 0;
    const z = readAttrComp(posAttr, src, 2) || 0;
    positions[i * 3] = x;
    positions[i * 3 + 1] = y;
    positions[i * 3 + 2] = z;
    if (x < minX) minX = x; if (x > maxX) maxX = x;
    if (y < minY) minY = y; if (y > maxY) maxY = y;
    if (z < minZ) minZ = z; if (z > maxZ) maxZ = z;

    let nx = 0, ny = 1, nz = 0;
    if (normAttr && src < normAttr.count) {
      nx = readAttrComp(normAttr, src, 0) || 0;
      ny = readAttrComp(normAttr, src, 1) || 0;
      nz = readAttrComp(normAttr, src, 2) || 0;
      normals[i * 3] = nx;
      normals[i * 3 + 1] = ny;
      normals[i * 3 + 2] = nz;
    }
    let u = 0, v = 0;
    if (uvAttr && src < uvAttr.count) {
      u = readAttrComp(uvAttr, src, 0) || 0;
      v = readAttrComp(uvAttr, src, 1) || 0;
      uvs[i * 2] = u;
      uvs[i * 2 + 1] = v;
    }
    if (hasVertColor) {
      let cr = 1, cg = 1, cb = 1, ca = 1;
      if (colorMode === 'perimeter_rock') {
        // Perimeter rock encodes (s, z, open) in colAttr instead of RGB — evaluate authentic rockA/rockB strata!
        const sVal = colAttr && src < colAttr.count ? readAttrComp(colAttr, src, 0) : x;
        const zVal = colAttr && src < colAttr.count ? readAttrComp(colAttr, src, 1) : y;
        const openVal = colAttr && src < colAttr.count ? Math.max(0, Math.min(1, readAttrComp(colAttr, src, 2))) : 0.7;
        const aMix = smoothstep(-6, 7, zVal);
        const rA0 = getRockCol(rockA, fallbackRockA, 0), rB0 = getRockCol(rockB, fallbackRockB, 0);
        const rA1 = getRockCol(rockA, fallbackRockA, 1), rB1 = getRockCol(rockB, fallbackRockB, 1);
        const rA2 = getRockCol(rockA, fallbackRockA, 2), rB2 = getRockCol(rockB, fallbackRockB, 2);
        const rA3 = getRockCol(rockA, fallbackRockA, 3), rB3 = getRockCol(rockB, fallbackRockB, 3);
        const rock = [rB0[0] + (rA0[0] - rB0[0]) * aMix, rB0[1] + (rA0[1] - rB0[1]) * aMix, rB0[2] + (rA0[2] - rB0[2]) * aMix];
        const clay = [rB1[0] + (rA1[0] - rB1[0]) * aMix, rB1[1] + (rA1[1] - rB1[1]) * aMix, rB1[2] + (rA1[2] - rB1[2]) * aMix];
        const lime = [rB2[0] + (rA2[0] - rB2[0]) * aMix, rB2[1] + (rA2[1] - rB2[1]) * aMix, rB2[2] + (rA2[2] - rB2[2]) * aMix];
        const earth = [rB3[0] + (rA3[0] - rB3[0]) * aMix, rB3[1] + (rA3[1] - rB3[1]) * aMix, rB3[2] + (rA3[2] - rB3[2]) * aMix];
        const strata = 0.5 + 0.5 * Math.sin(zVal * 0.095 + sVal * 0.0045);
        const band = 0.5 + 0.5 * Math.cos(zVal * 0.27 - sVal * 0.011);
        const seam = smoothstep(0.55, 0.85, strata * 0.65 + band * 0.35);
        const shade = 0.68 + 0.32 * openVal;
        cr = (rock[0] * (1 - strata * 0.45) + clay[0] * (strata * 0.45)) * (1 - seam * 0.35) + lime[0] * (seam * 0.25) + earth[0] * (band * 0.10);
        cg = (rock[1] * (1 - strata * 0.45) + clay[1] * (strata * 0.45)) * (1 - seam * 0.35) + lime[1] * (seam * 0.25) + earth[1] * (band * 0.10);
        cb = (rock[2] * (1 - strata * 0.45) + clay[2] * (strata * 0.45)) * (1 - seam * 0.35) + lime[2] * (seam * 0.25) + earth[2] * (band * 0.10);
        cr *= shade; cg *= shade; cb *= shade;
      } else if (colorMode === 'canyon_rock') {
        // Grand Canyon rock encodes (sandstoneBlend, ao, 0) in colAttr instead of RGB
        const sand = colAttr && src < colAttr.count ? Math.max(0, Math.min(1, readAttrComp(colAttr, src, 0))) : 0.4;
        const ao = colAttr && src < colAttr.count ? Math.max(0.28, Math.min(1, 0.35 + 0.65 * readAttrComp(colAttr, src, 1))) : 0.85;
        const strata = 0.5 + 0.5 * Math.sin(y * 0.18 + x * 0.012);
        const baseR = 0.28 + 0.25 * strata, baseG = 0.11 + 0.11 * strata, baseB = 0.065 + 0.055 * strata;
        cr = (baseR + (0.839 - baseR) * sand * 0.72) * ao;
        cg = (baseG + (0.488 - baseG) * sand * 0.72) * ao;
        cb = (baseB + (0.245 - baseB) * sand * 0.72) * ao;
      } else if (colorMode === 'colorado_river') {
        // Colorado River encodes (shallowFactor, rapidsFoam, 0) in colAttr instead of RGB
        const ss = colAttr && src < colAttr.count ? Math.max(0, Math.min(1, readAttrComp(colAttr, src, 0))) : 0.3;
        const broken = colAttr && src < colAttr.count ? Math.max(0, Math.min(1, readAttrComp(colAttr, src, 1))) : 0.0;
        const m = Math.max(0, Math.min(1, ss * 0.69 + 0.22));
        const wr = 0.008 + (0.019 - 0.008) * m;
        const wg = 0.047 + (0.233 - 0.047) * m;
        const wb = 0.063 + (0.174 - 0.063) * m;
        const f = broken * 0.65;
        cr = wr + (0.86 - wr) * f;
        cg = wg + (0.91 - wg) * f;
        cb = wb + (0.94 - wb) * f;
        ca = 0.74;
      } else if (colorMode === 'aquarium') {
        // Central ocean aquarium water wall (straitSkin): rich translucent cyan-teal #0d738c (alpha ~145/255)
        const depthGrad = 0.82 + 0.24 * Math.max(0, Math.min(1, (y + 450) / 900));
        cr = srgbToLinearChannel(13 / 255) * depthGrad;
        cg = srgbToLinearChannel(115 / 255) * depthGrad;
        cb = srgbToLinearChannel(140 / 255) * depthGrad;
        ca = 145 / 255;
      } else if (colorMode === 'whale') {
        // Humpback whale: deep dark marine slate #162636 dorsal smoothly blending to #405868 belly
        const nLen = Math.hypot(nx, ny, nz) || 1;
        const bellyMix = smoothstep(0.18, -0.42, ny / nLen);
        let lumHint = 1.0;
        if (colAttr && src < colAttr.count) {
          let r0 = readAttrComp(colAttr, src, 0), g0 = readAttrComp(colAttr, src, 1), b0 = readAttrComp(colAttr, src, 2);
          if (colIsRaw255) { r0 /= 255; g0 /= 255; b0 /= 255; }
          const l = r0 * 0.2126 + g0 * 0.7152 + b0 * 0.0722;
          lumHint = 0.72 + 0.42 * Math.max(0, Math.min(1, l));
        }
        const dorsal = [srgbToLinearChannel(0x16 / 255), srgbToLinearChannel(0x26 / 255), srgbToLinearChannel(0x36 / 255)];
        const belly = [srgbToLinearChannel(0x40 / 255), srgbToLinearChannel(0x58 / 255), srgbToLinearChannel(0x68 / 255)];
        cr = (dorsal[0] + (belly[0] - dorsal[0]) * bellyMix) * lumHint;
        cg = (dorsal[1] + (belly[1] - dorsal[1]) * bellyMix) * lumHint;
        cb = (dorsal[2] + (belly[2] - dorsal[2]) * bellyMix) * lumHint;
        ca = 1.0;
      } else {
        if (colAttr && src < colAttr.count) {
          cr = readAttrComp(colAttr, src, 0);
          cg = readAttrComp(colAttr, src, 1);
          cb = readAttrComp(colAttr, src, 2);
          if (colIsRaw255) {
            cr /= 255; cg /= 255; cb /= 255;
          }
          if (colIsUint8 || colIsRaw255) {
            cr = srgbToLinearChannel(cr);
            cg = srgbToLinearChannel(cg);
            cb = srgbToLinearChannel(cb);
          }
          if (isTransparent && colAttr.itemSize >= 4) {
            ca = readAttrComp(colAttr, src, 3);
            if (colIsRaw255) ca /= 255;
            if (!Number.isFinite(ca) || ca < 0.05) ca = 1;
          }
        }
        if (texSampler && uvAttr) {
          const [tr, tg, tb] = sampleTextureLinear(texSampler, u, v);
          cr *= tr; cg *= tg; cb *= tb;
        }
      }
      colorsLin[i * 4] = cr;
      colorsLin[i * 4 + 1] = cg;
      colorsLin[i * 4 + 2] = cb;
      colorsLin[i * 4 + 3] = ca;
    }
  }

  // Filter out-of-bounds or degenerate triangles
  let validTriCount = 0;
  for (let i = 0; i < rawIndices.length; i += 3) {
    const a = rawIndices[i], b = rawIndices[i + 1], c = rawIndices[i + 2];
    if (a < vCount && b < vCount && c < vCount && a !== b && b !== c && c !== a) {
      rawIndices[validTriCount * 3] = a;
      rawIndices[validTriCount * 3 + 1] = b;
      rawIndices[validTriCount * 3 + 2] = c;
      validTriCount++;
    }
  }
  if (validTriCount === 0) return null;
  const indices = validTriCount * 3 === rawIndices.length ? rawIndices : rawIndices.subarray(0, validTriCount * 3);

  // Compute missing normals cleanly from triangle cross products
  if (!normAttr) {
    for (let i = 0; i < indices.length; i += 3) {
      const a = indices[i] * 3, b = indices[i + 1] * 3, c = indices[i + 2] * 3;
      const e1x = positions[b] - positions[a], e1y = positions[b + 1] - positions[a + 1], e1z = positions[b + 2] - positions[a + 2];
      const e2x = positions[c] - positions[a], e2y = positions[c + 1] - positions[a + 1], e2z = positions[c + 2] - positions[a + 2];
      const nx = e1y * e2z - e1z * e2y;
      const ny = e1z * e2x - e1x * e2z;
      const nz = e1x * e2y - e1y * e2x;
      normals[a] += nx; normals[a + 1] += ny; normals[a + 2] += nz;
      normals[b] += nx; normals[b + 1] += ny; normals[b + 2] += nz;
      normals[c] += nx; normals[c + 1] += ny; normals[c + 2] += nz;
    }
  }
  for (let i = 0; i < vCount; i++) {
    const nx = normals[i * 3], ny = normals[i * 3 + 1], nz = normals[i * 3 + 2];
    const len = Math.hypot(nx, ny, nz);
    if (len > 1e-8) {
      normals[i * 3] = nx / len; normals[i * 3 + 1] = ny / len; normals[i * 3 + 2] = nz / len;
    } else {
      normals[i * 3] = 0; normals[i * 3 + 1] = 1; normals[i * 3 + 2] = 0;
    }
  }

  const cx = (minX + maxX) * 0.5, cy = (minY + maxY) * 0.5, cz = (minZ + maxZ) * 0.5;
  let r2Max = 0;
  for (let i = 0; i < vCount; i++) {
    const dx = positions[i * 3] - cx, dy = positions[i * 3 + 1] - cy, dz = positions[i * 3 + 2] - cz;
    const d2 = dx * dx + dy * dy + dz * dz;
    if (d2 > r2Max) r2Max = d2;
  }

  return {
    positions,
    normals,
    uvs,
    colorsLin,
    hasVertColor,
    indices,
    vertexCount: vCount,
    indexCount: indices.length,
    boundsMin: [minX, minY, minZ],
    boundsMax: [maxX, maxY, maxZ],
    boundsCenter: [cx, cy, cz],
    boundsRadius: Math.sqrt(r2Max),
    materialId: matId,
    flags: matFlags,
  };
}

/**
 * Spatial vertex-grid welding for overly dense meshes (e.g. > 4k-8k vertex terrain/cliffs).
 * Preserves architectural sharp corners via 6-face normal cube sector for non-terrain materials
 * and preserves exact averaged vertex colors and normals with zero cracks.
 */
function weldMeshGeometry(mesh, gridDivisions) {
  const { positions, normals, uvs, colorsLin, hasVertColor, indices, vertexCount, boundsMin, boundsMax, materialId } = mesh;
  const dx = boundsMax[0] - boundsMin[0];
  const dy = boundsMax[1] - boundsMin[1];
  const dz = boundsMax[2] - boundsMin[2];
  const diag = Math.hypot(dx, dy, dz);
  if (diag < 1e-6 || vertexCount < 256) return mesh;

  const cell = Math.max(diag / gridDivisions, 1e-5);
  const invCell = 1 / cell;
  const isOrganic =
    materialId === MAT.Terrain || materialId === MAT.Stone || materialId === MAT.Sand ||
    materialId === MAT.Snow || materialId === MAT.Water || materialId === MAT.Leaf;

  const cellMap = new Map();
  const vRemap = new Uint32Array(vertexCount);
  const accPos = [];
  const accNorm = [];
  const accUv = [];
  const accCol = hasVertColor ? [] : null;
  const accCnt = [];

  for (let i = 0; i < vertexCount; i++) {
    const px = positions[i * 3], py = positions[i * 3 + 1], pz = positions[i * 3 + 2];
    const nx = normals[i * 3], ny = normals[i * 3 + 1], nz = normals[i * 3 + 2];
    const ix = Math.max(0, Math.min(511, Math.floor((px - boundsMin[0]) * invCell)));
    const iy = Math.max(0, Math.min(511, Math.floor((py - boundsMin[1]) * invCell)));
    const iz = Math.max(0, Math.min(511, Math.floor((pz - boundsMin[2]) * invCell)));

    let face = 0;
    if (!isOrganic) {
      // 6-face normal cube sector preserves crisp 90-degree architectural walls/roofs
      const ax = Math.abs(nx), ay = Math.abs(ny), az = Math.abs(nz);
      face = ax >= ay && ax >= az ? (nx >= 0 ? 0 : 1) : ay >= az ? (ny >= 0 ? 2 : 3) : (nz >= 0 ? 4 : 5);
    }
    const key = (ix << 21) | (iy << 12) | (iz << 3) | face;

    let id = cellMap.get(key);
    if (id === undefined) {
      id = accCnt.length;
      cellMap.set(key, id);
      accPos.push(px, py, pz);
      accNorm.push(nx, ny, nz);
      accUv.push(uvs[i * 2], uvs[i * 2 + 1]);
      if (hasVertColor) {
        accCol.push(colorsLin[i * 4], colorsLin[i * 4 + 1], colorsLin[i * 4 + 2], colorsLin[i * 4 + 3]);
      }
      accCnt.push(1);
    } else {
      accPos[id * 3] += px; accPos[id * 3 + 1] += py; accPos[id * 3 + 2] += pz;
      accNorm[id * 3] += nx; accNorm[id * 3 + 1] += ny; accNorm[id * 3 + 2] += nz;
      accUv[id * 2] += uvs[i * 2]; accUv[id * 2 + 1] += uvs[i * 2 + 1];
      if (hasVertColor) {
        accCol[id * 4] += colorsLin[i * 4];
        accCol[id * 4 + 1] += colorsLin[i * 4 + 1];
        accCol[id * 4 + 2] += colorsLin[i * 4 + 2];
        accCol[id * 4 + 3] += colorsLin[i * 4 + 3];
      }
      accCnt[id]++;
    }
    vRemap[i] = id;
  }

  const newVCount = accCnt.length;
  if (newVCount >= vertexCount * 0.92) return mesh; // Minimal gain — keep exact original

  const newIdxList = [];
  for (let i = 0; i < indices.length; i += 3) {
    const a = vRemap[indices[i]], b = vRemap[indices[i + 1]], c = vRemap[indices[i + 2]];
    if (a !== b && b !== c && c !== a) {
      newIdxList.push(a, b, c);
    }
  }
  if (newIdxList.length < 3) return mesh; // Never collapse a mesh to empty

  // Compact vertices actually referenced by surviving triangles
  const usedMap = new Int32Array(newVCount).fill(-1);
  const usedList = [];
  for (let i = 0; i < newIdxList.length; i++) {
    const v = newIdxList[i];
    let nv = usedMap[v];
    if (nv === -1) { nv = usedList.length; usedMap[v] = nv; usedList.push(v); }
    newIdxList[i] = nv;
  }

  const finalV = usedList.length;
  const outPos = new Float32Array(finalV * 3);
  const outNorm = new Float32Array(finalV * 3);
  const outUv = new Float32Array(finalV * 2);
  const outCol = hasVertColor ? new Float32Array(finalV * 4) : null;

  for (let i = 0; i < finalV; i++) {
    const src = usedList[i];
    const inv = 1 / accCnt[src];
    outPos[i * 3] = accPos[src * 3] * inv;
    outPos[i * 3 + 1] = accPos[src * 3 + 1] * inv;
    outPos[i * 3 + 2] = accPos[src * 3 + 2] * inv;
    const nx = accNorm[src * 3], ny = accNorm[src * 3 + 1], nz = accNorm[src * 3 + 2];
    const nl = Math.hypot(nx, ny, nz);
    if (nl > 1e-8) {
      outNorm[i * 3] = nx / nl; outNorm[i * 3 + 1] = ny / nl; outNorm[i * 3 + 2] = nz / nl;
    } else {
      outNorm[i * 3] = 0; outNorm[i * 3 + 1] = 1; outNorm[i * 3 + 2] = 0;
    }
    outUv[i * 2] = accUv[src * 2] * inv;
    outUv[i * 2 + 1] = accUv[src * 2 + 1] * inv;
    if (hasVertColor) {
      outCol[i * 4] = accCol[src * 4] * inv;
      outCol[i * 4 + 1] = accCol[src * 4 + 1] * inv;
      outCol[i * 4 + 2] = accCol[src * 4 + 2] * inv;
      outCol[i * 4 + 3] = accCol[src * 4 + 3] * inv;
    }
  }

  return {
    ...mesh,
    positions: outPos,
    normals: outNorm,
    uvs: outUv,
    colorsLin: outCol,
    indices: new Uint32Array(newIdxList),
    vertexCount: finalV,
    indexCount: newIdxList.length,
  };
}

// ============================================================================
// FBWLD002 Binary Serializer + Self-Verifier (Bit-for-Bit Canonical ABI)
// ============================================================================
function align64(n) {
  return (n + 63) & ~63;
}

function serializeFWorldV2(scenePack) {
  const {
    flags,
    numNodes,
    meshes,
    instances,
    cameraKeys,
    nodeTracks,
    lights,
    tourDurationSecs,
    sunDir,
    skyZenithRgb,
    skyHorizonRgb,
    fogDensity,
    metaJson,
  } = scenePack;

  // Count total vertices & indices across all meshes
  let totalVertices = 0;
  let totalIndices = 0;
  const meshOffsets = [];
  for (const m of meshes) {
    meshOffsets.push({ firstIndex: totalIndices, vertexOffset: totalVertices });
    totalVertices += m.vertexCount;
    totalIndices += m.indexCount;
  }

  let totalTrackKeys = 0;
  for (const tr of nodeTracks) totalTrackKeys += tr.keys.length;

  const metaBytes = Buffer.from(JSON.stringify(metaJson), 'utf8');

  // Section sizes
  const secLens = [
    meshes.length * 48,                                      // [0] meshes
    totalVertices * 24,                                      // [1] vertices
    totalIndices * 4,                                        // [2] indices
    instances.length * 64,                                   // [3] instances
    cameraKeys.length * 40,                                  // [4] camera_keys
    nodeTracks.length * 16 + totalTrackKeys * 44,            // [5] node_tracks
    lights.length * 32,                                      // [6] lights
    metaBytes.length,                                        // [7] meta_json
  ];

  // Compute 64B-aligned offsets starting at 256 (128B header + 128B section dir)
  const secOffsets = new Array(8);
  let cursor = 256;
  for (let i = 0; i < 8; i++) {
    cursor = align64(cursor);
    secOffsets[i] = cursor;
    cursor += secLens[i];
  }
  const totalBytes = align64(cursor);
  const buf = Buffer.alloc(totalBytes);
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);

  // Header (0..128)
  buf.write('FBWLD002', 0, 8, 'ascii');
  dv.setUint32(8, 2, true);                         // version = 2
  dv.setUint32(12, flags >>> 0, true);              // flags
  // 16..48 = payload_sha256 (filled after writing payload)
  dv.setUint32(48, numNodes >>> 0, true);
  dv.setUint32(52, meshes.length >>> 0, true);
  dv.setUint32(56, totalVertices >>> 0, true);
  dv.setUint32(60, totalIndices >>> 0, true);
  dv.setUint32(64, instances.length >>> 0, true);
  dv.setUint32(68, cameraKeys.length >>> 0, true);
  dv.setUint32(72, nodeTracks.length >>> 0, true);
  dv.setUint32(76, lights.length >>> 0, true);
  dv.setFloat32(80, tourDurationSecs, true);
  dv.setFloat32(84, sunDir[0], true);
  dv.setFloat32(88, sunDir[1], true);
  dv.setFloat32(92, sunDir[2], true);
  dv.setFloat32(96, skyZenithRgb[0], true);
  dv.setFloat32(100, skyZenithRgb[1], true);
  dv.setFloat32(104, skyZenithRgb[2], true);
  dv.setFloat32(108, skyHorizonRgb[0], true);
  dv.setFloat32(112, skyHorizonRgb[1], true);
  dv.setFloat32(116, skyHorizonRgb[2], true);
  dv.setFloat32(120, fogDensity, true);
  dv.setUint32(124, metaBytes.length >>> 0, true);

  // Section Directory (128..256)
  for (let i = 0; i < 8; i++) {
    dv.setBigUint64(128 + i * 16, BigInt(secOffsets[i]), true);
    dv.setBigUint64(128 + i * 16 + 8, BigInt(secLens[i]), true);
  }

  // [0] Meshes (48B each)
  let o = secOffsets[0];
  for (let i = 0; i < meshes.length; i++) {
    const m = meshes[i];
    const mo = meshOffsets[i];
    dv.setUint32(o + 0, mo.firstIndex >>> 0, true);
    dv.setUint32(o + 4, m.indexCount >>> 0, true);
    dv.setUint32(o + 8, mo.vertexOffset >>> 0, true);
    dv.setUint32(o + 12, m.vertexCount >>> 0, true);
    dv.setFloat32(o + 16, m.boundsCenter[0], true);
    dv.setFloat32(o + 20, m.boundsCenter[1], true);
    dv.setFloat32(o + 24, m.boundsCenter[2], true);
    dv.setFloat32(o + 28, m.boundsRadius, true);
    dv.setUint16(o + 32, m.materialId & 0xffff, true);
    dv.setUint16(o + 34, m.flags & 0xffff, true);
    dv.setFloat32(o + 36, m.lodMaxDist ?? 0, true);
    dv.setUint32(o + 40, 0, true);
    dv.setUint32(o + 44, 0, true);
    o += 48;
  }

  // [1] Vertices (24B each) & [2] Indices (4B each, mesh-local 0..vertex_count)
  let vo = secOffsets[1];
  let io = secOffsets[2];
  for (let mi = 0; mi < meshes.length; mi++) {
    const m = meshes[mi];
    const pos = m.positions;
    const norm = m.normals;
    const uv = m.uvs;
    const col = m.colorsLin;
    for (let vi = 0; vi < m.vertexCount; vi++) {
      dv.setFloat32(vo + 0, pos[vi * 3], true);
      dv.setFloat32(vo + 4, pos[vi * 3 + 1], true);
      dv.setFloat32(vo + 8, pos[vi * 3 + 2], true);
      const [ox, oy] = encodeOctNormal(norm[vi * 3], norm[vi * 3 + 1], norm[vi * 3 + 2]);
      dv.setInt16(vo + 12, ox, true);
      dv.setInt16(vo + 14, oy, true);
      const uq = Math.max(0, Math.min(65535, Math.round((((uv[vi * 2] % 1) + 1) % 1) * 65535)));
      const vq = Math.max(0, Math.min(65535, Math.round((((uv[vi * 2 + 1] % 1) + 1) % 1) * 65535)));
      dv.setUint16(vo + 16, uq, true);
      dv.setUint16(vo + 18, vq, true);
      if (col) {
        buf[vo + 20] = linearToSrgbU8(col[vi * 4]);
        buf[vo + 21] = linearToSrgbU8(col[vi * 4 + 1]);
        buf[vo + 22] = linearToSrgbU8(col[vi * 4 + 2]);
        buf[vo + 23] = Math.max(0, Math.min(255, Math.round(Math.max(0, Math.min(1, col[vi * 4 + 3])) * 255)));
      } else {
        buf[vo + 20] = 255;
        buf[vo + 21] = 255;
        buf[vo + 22] = 255;
        buf[vo + 23] = 255;
      }
      vo += 24;
    }
    const idx = m.indices;
    for (let ii = 0; ii < m.indexCount; ii++) {
      dv.setUint32(io, idx[ii] >>> 0, true);
      io += 4;
    }
  }

  // [3] Instances (64B each)
  o = secOffsets[3];
  for (let i = 0; i < instances.length; i++) {
    const inst = instances[i];
    const lm = inst.localMat3x4;
    for (let j = 0; j < 12; j++) dv.setFloat32(o + j * 4, lm[j], true);
    dv.setFloat32(o + 48, inst.boundsRadius, true);
    dv.setUint32(o + 52, inst.meshId >>> 0, true);
    dv.setUint16(o + 56, inst.nodeId & 0xffff, true);
    dv.setUint16(o + 58, inst.materialId & 0xffff, true);
    buf[o + 60] = inst.colorRgba8[0];
    buf[o + 61] = inst.colorRgba8[1];
    buf[o + 62] = inst.colorRgba8[2];
    buf[o + 63] = inst.colorRgba8[3];
    o += 64;
  }

  // [4] Camera Keys (40B each)
  o = secOffsets[4];
  for (let i = 0; i < cameraKeys.length; i++) {
    const k = cameraKeys[i];
    dv.setFloat32(o + 0, k.t, true);
    dv.setFloat32(o + 4, k.pos[0], true);
    dv.setFloat32(o + 8, k.pos[1], true);
    dv.setFloat32(o + 12, k.pos[2], true);
    dv.setFloat32(o + 16, k.quat[0], true);
    dv.setFloat32(o + 20, k.quat[1], true);
    dv.setFloat32(o + 24, k.quat[2], true);
    dv.setFloat32(o + 28, k.quat[3], true);
    dv.setFloat32(o + 32, k.fov, true);
    dv.setFloat32(o + 36, k.phase, true);
    o += 40;
  }

  // [5] Node Tracks (16B headers + 44B keyframes)
  o = secOffsets[5];
  let keyCursor = 0;
  for (const tr of nodeTracks) {
    dv.setUint32(o + 0, tr.nodeId >>> 0, true);
    dv.setUint32(o + 4, keyCursor >>> 0, true);
    dv.setUint32(o + 8, tr.keys.length >>> 0, true);
    dv.setUint32(o + 12, (tr.flags || 0) >>> 0, true);
    keyCursor += tr.keys.length;
    o += 16;
  }
  for (const tr of nodeTracks) {
    for (const k of tr.keys) {
      dv.setFloat32(o + 0, k.t, true);
      dv.setFloat32(o + 4, k.pos[0], true);
      dv.setFloat32(o + 8, k.pos[1], true);
      dv.setFloat32(o + 12, k.pos[2], true);
      dv.setFloat32(o + 16, k.quat[0], true);
      dv.setFloat32(o + 20, k.quat[1], true);
      dv.setFloat32(o + 24, k.quat[2], true);
      dv.setFloat32(o + 28, k.quat[3], true);
      dv.setFloat32(o + 32, k.scale[0], true);
      dv.setFloat32(o + 36, k.scale[1], true);
      dv.setFloat32(o + 40, k.scale[2], true);
      o += 44;
    }
  }

  // [6] Lights (32B each)
  o = secOffsets[6];
  for (const l of lights) {
    dv.setFloat32(o + 0, l.pos[0], true);
    dv.setFloat32(o + 4, l.pos[1], true);
    dv.setFloat32(o + 8, l.pos[2], true);
    dv.setFloat32(o + 12, l.radius, true);
    dv.setFloat32(o + 16, l.color[0], true);
    dv.setFloat32(o + 20, l.color[1], true);
    dv.setFloat32(o + 24, l.color[2], true);
    dv.setFloat32(o + 28, l.intensity, true);
    o += 32;
  }

  // [7] Meta JSON
  metaBytes.copy(buf, secOffsets[7]);

  // Compute SHA-256 of bytes 128..EOF
  const sha256 = crypto.createHash('sha256').update(buf.subarray(128)).digest();
  sha256.copy(buf, 16);

  return buf;
}

function verifyFWorldZstd(zstdBuf) {
  const raw = zlib.zstdDecompressSync(zstdBuf);
  if (raw.length < 256) throw new Error('Corrupt .fworld: too small');
  const magic = raw.subarray(0, 8).toString('ascii');
  if (magic !== 'FBWLD002') throw new Error(`Bad magic: ${magic}`);
  const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
  const version = dv.getUint32(8, true);
  if (version !== 2) throw new Error(`Bad version: ${version}`);
  const expectedSha = raw.subarray(16, 48).toString('hex');
  const actualSha = crypto.createHash('sha256').update(raw.subarray(128)).digest('hex');
  if (expectedSha !== actualSha) throw new Error(`Payload SHA-256 mismatch: ${expectedSha} != ${actualSha}`);

  const numNodes = dv.getUint32(48, true);
  const numMeshes = dv.getUint32(52, true);
  const numVertices = dv.getUint32(56, true);
  const numIndices = dv.getUint32(60, true);
  const numInstances = dv.getUint32(64, true);
  const numCameraKeys = dv.getUint32(68, true);
  const numTracks = dv.getUint32(72, true);
  const numLights = dv.getUint32(76, true);
  const tourDuration = dv.getFloat32(80, true);
  const metaLen = dv.getUint32(124, true);

  for (let i = 0; i < 8; i++) {
    const off = Number(dv.getBigUint64(128 + i * 16, true));
    const len = Number(dv.getBigUint64(128 + i * 16 + 8, true));
    if (off % 64 !== 0) throw new Error(`Section ${i} offset ${off} not 64B aligned`);
    if (off + len > raw.length) throw new Error(`Section ${i} out of bounds`);
  }
  const metaOff = Number(dv.getBigUint64(128 + 7 * 16, true));
  const meta = JSON.parse(raw.subarray(metaOff, metaOff + metaLen).toString('utf8'));
  return {
    uncompressedBytes: raw.length,
    numNodes, numMeshes, numVertices, numIndices, numInstances,
    numCameraKeys, numTracks, numLights, tourDuration, meta,
  };
}

// ============================================================================
// Scene Execution & Extraction Driver
// ============================================================================
function extractScriptsFromHtml(html) {
  let importMap = { imports: {} };
  const impMatch = html.match(/<script[^>]*type\s*=\s*["']importmap["'][^>]*>([\s\S]*?)<\/script>/i);
  if (impMatch) {
    try { importMap = JSON.parse(impMatch[1]); } catch {}
  }

  const scripts = [];
  const re = /<script([^>]*)>([\s\S]*?)<\/script>/gi;
  let m;
  while ((m = re.exec(html)) !== null) {
    const attrs = m[1];
    const body = m[2];
    if (/type\s*=\s*["']importmap["']/i.test(attrs)) continue;
    const srcMatch = attrs.match(/\bsrc\s*=\s*["']([^"']+)["']/i);
    const isModule = /type\s*=\s*["']module["']/i.test(attrs);
    scripts.push({ isModule, src: srcMatch ? srcMatch[1] : null, body });
  }
  return { importMap, scripts };
}

function countSceneMeshes(scene) {
  let meshes = 0;
  let totalVerts = 0;
  if (!scene || typeof scene.traverse !== 'function') return { meshes: 0, totalVerts: 0 };
  scene.traverse((obj) => {
    if (obj && obj.isMesh && obj.geometry?.attributes?.position) {
      meshes++;
      totalVerts += obj.geometry.attributes.position.count || 0;
    }
  });
  return { meshes, totalVerts };
}

function isFullscreenPostQuad(mesh) {
  const mat = Array.isArray(mesh.material) ? mesh.material[0] : mesh.material;
  if (!mat) return false;
  if (mat.depthTest === false && mat.depthWrite === false && mat.uniforms) {
    const keys = Object.keys(mat.uniforms);
    if (keys.some((k) => k === 'tDiffuse' || k === 'uScene' || k === 'sceneMap' || k === 'uColorTex' || k === 'uDepthTex')) {
      return true;
    }
  }
  return false;
}

function isSkyDomeMesh(mesh, xxlSky) {
  if (xxlSky && mesh === xxlSky) return true;
  const mat = Array.isArray(mesh.material) ? mesh.material[0] : mesh.material;
  const pos = mesh.geometry?.attributes?.position;
  if (!pos || !mat) return false;
  const name = `${mesh.name || ''} ${mat.name || ''}`.toLowerCase();
  if (mat.depthWrite === false && (mat.side === 1 /* BackSide */ || /\bsky(dome|box|sphere)?\b/.test(name))) {
    // Check if it's a huge encompassing shell
    if (!mesh.geometry.boundingSphere) {
      try { mesh.geometry.computeBoundingSphere(); } catch {}
    }
    const r = (mesh.geometry.boundingSphere?.radius || 0) * mat4MaxAxisScale(mesh.matrixWorld?.elements || mat4Identity());
    if (r > 1500 || /\bsky(dome|box|sphere)\b/.test(name)) return true;
  }
  return false;
}

async function compileFAppToFWorld(opts) {
  const tStart = performance.now();
  globalThis.__fworldVerbose = opts.verbose;

  const fappPath = path.resolve(opts.fapp);
  const outPath = path.resolve(opts.out);
  const fappBuf = fs.readFileSync(fappPath);
  const sourceFappSha256 = crypto.createHash('sha256').update(fappBuf).digest('hex');

  const entries = readZipEntries(fappBuf);
  const manifest = JSON.parse(entries.get('manifest.json').toString('utf8'));
  const html = entries.get('ui/web/index.html').toString('utf8');
  const slug = manifest.slug || path.basename(fappPath, '.fapp');
  const appId = manifest.id || `io.fabushi.showcase.${slug}`;
  const title = manifest.name || slug;
  const isXxl = slug === 'world-slices-xxl';

  // Extract all ui/web/* files into a temp workspace so multi-file ESM worlds (e.g. lanternfall) import cleanly
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), `fworld-${slug}-`));
  const webRoot = path.join(tmpDir, 'web');
  fs.mkdirSync(webRoot, { recursive: true });
  for (const [name, data] of entries.entries()) {
    if (name.startsWith('ui/web/')) {
      const rel = name.slice('ui/web/'.length);
      const dst = path.join(webRoot, rel);
      fs.mkdirSync(path.dirname(dst), { recursive: true });
      fs.writeFileSync(dst, data);
    }
  }

  const { importMap, scripts } = extractScriptsFromHtml(html);

  // Choose query string per world so offline renderAt hooks initialize cleanly with 1 sample/frame
  let searchQuery = '';
  if (slug === 'spectrum-slices') searchQuery = '?render=1&samples=1&scale=1';
  else if (slug === 'world-slices-xl-gemini') searchQuery = '?render=1';
  else if (slug === 'time-slices-xl') searchQuery = '?render=1';
  else if (slug === 'world-slices-xl-sonnet') searchQuery = '';
  else if (isXxl) searchQuery = '';

  const { rafController } = installBrowserEnvironment(html, searchQuery, entries);

  // Register offline Three.js r180 ESM module hooks (Node 22.23+ module.registerHooks)
  const importMapEntries = Object.entries(importMap.imports || {});
  const hooks = moduleApi.registerHooks({
    resolve(specifier, context, nextResolve) {
      let mapped = specifier;
      for (const [k, v] of importMapEntries) {
        if (specifier === k) { mapped = v; break; }
        if (k.endsWith('/') && specifier.startsWith(k)) { mapped = v + specifier.slice(k.length); break; }
      }
      if (mapped.startsWith('/vendor/three@0.180.0/') || mapped.startsWith('vendor/three@0.180.0/')) {
        const clean = mapped.replace(/^\/+/, '');
        return { url: `fworld-vendor:///${clean}`, shortCircuit: true };
      }
      if (context.parentURL && context.parentURL.startsWith('fworld-vendor:///')) {
        const parentRel = context.parentURL.slice('fworld-vendor:///'.length);
        const joined = path.posix.normalize(path.posix.join(path.posix.dirname(parentRel), mapped));
        return { url: `fworld-vendor:///${joined}`, shortCircuit: true };
      }
      if (mapped === 'three') {
        return { url: 'fworld-vendor:///vendor/three@0.180.0/three.module.js', shortCircuit: true };
      }
      if (mapped.startsWith('three/addons/') || mapped.startsWith('three/examples/jsm/')) {
        const sub = mapped.replace(/^three\/(addons|examples\/jsm)\//, '');
        return { url: `fworld-vendor:///vendor/three@0.180.0/examples/jsm/${sub}`, shortCircuit: true };
      }
      if (mapped.startsWith('/')) {
        const candidate = path.join(webRoot, mapped.slice(1));
        if (fs.existsSync(candidate)) {
          return { url: pathToFileURL(candidate).href, shortCircuit: true };
        }
      }
      return nextResolve(mapped, context);
    },
    load(url, context, nextLoad) {
      if (url.startsWith('fworld-vendor:///')) {
        const rel = url.slice('fworld-vendor:///'.length);
        const source = resolveVendorThreeBytes(rel);
        if (source == null) throw new Error(`Missing bundled Three.js vendor module: ${rel}`);
        return { format: 'module', source, shortCircuit: true };
      }
      return nextLoad(url, context);
    },
  });

  // Universal render spy capturing the real 3D scene & PerspectiveCamera
  let capturedScene = null;
  let capturedSceneScore = -1;
  let capturedCamera = null;
  let isSampling = false;
  let renderEvents = [];

  globalThis.__fworldOnRender = (_renderer, scene, camera) => {
    if (scene && camera) {
      if (scene.matrixWorldAutoUpdate !== false && typeof scene.updateMatrixWorld === 'function') {
        scene.updateMatrixWorld();
      }
      if (camera.parent === null && camera.matrixWorldAutoUpdate !== false && typeof camera.updateMatrixWorld === 'function') {
        camera.updateMatrixWorld();
      }
      if (camera.isPerspectiveCamera && !isSampling) {
        const { meshes, totalVerts } = countSceneMeshes(scene);
        const score = meshes * 100 + Math.min(totalVerts, 500000);
        if (score >= capturedSceneScore && meshes >= 1) {
          capturedSceneScore = score;
          capturedScene = scene;
          capturedCamera = camera;
        }
        renderEvents.push({ scene, camera });
      }
    }
    return false;
  };

  // Suppress noisy console logs from scenes unless --verbose
  const origLog = console.log;
  const origWarn = console.warn;
  if (!opts.verbose) {
    console.log = () => {};
    console.warn = () => {};
  }

  try {
    // Execute all scripts in order
    let scriptIdx = 0;
    for (const sc of scripts) {
      scriptIdx++;
      if (sc.isModule) {
        if (sc.src) {
          const fileUrl = pathToFileURL(path.join(webRoot, sc.src.replace(/^\.?\//, ''))).href;
          await import(fileUrl);
        } else {
          let code = sc.body;
          if (code.includes('THREE.WebGLRenderer.render')) {
            code = instrumentThreeRender(code);
          }
          const modPath = path.join(webRoot, `__entry_${scriptIdx}.mjs`);
          fs.writeFileSync(modPath, code, 'utf8');
          await import(pathToFileURL(modPath).href);
        }
      } else {
        let code = sc.src ? fs.readFileSync(path.join(webRoot, sc.src.replace(/^\.?\//, '')), 'utf8') : sc.body;
        code = instrumentThreeRender(code);
        // Precision introspection hook for world-slices-xxl inline closure
        if (isXxl && code.includes('var d1={}') && code.includes('function Eo(')) {
          // Skip live HTML dropdown UI setup jd() so offline compilation resolves window.ready cleanly after full scene build
          code = code.replace('so||jd(),uf()', 'uf()');
          const hookTail = `;globalThis.__fworldXxlHook={scene:k1,camera:b0,renderer:u1,blades:v1,continents:c1,trainCars:_1,whales:[typeof f2!=='undefined'?f2:null,typeof Af!=='undefined'?Af:null].filter(Boolean),materials:d1,uniforms:g0,sky:typeof Yo!=='undefined'?Yo:null,districts:typeof e3!=='undefined'?e3:[],lod:typeof lf!=='undefined'?lf:null,stepScene:Eo,stepCamera:d2,phaseOf:Xl,countries:typeof No!=='undefined'?No:[],getPhase:()=>P1};`;
          const lastIife = code.lastIndexOf('})();');
          if (lastIife !== -1) {
            code = code.slice(0, lastIife) + hookTail + code.slice(lastIife);
          }
        }
        vm.runInThisContext(code, { filename: `${slug}_script_${scriptIdx}.js` });
      }
    }

    // Pump rAF while awaiting window.ready (heavy worlds like XXL/time-slices need up to 120s of CPU build!)
    let readyDone = false;
    let readyErr = null;
    if (globalThis.ready && typeof globalThis.ready.then === 'function') {
      globalThis.ready.then(
        () => { readyDone = true; },
        (err) => { readyErr = err; readyDone = true; }
      );
      const readyDeadline = Date.now() + 180_000;
      while (!readyDone && Date.now() < readyDeadline) {
        rafController.stepOnce(16.6667);
        await new Promise((r) => setTimeout(r, 4));
      }
      if (readyErr) console.error(`[window.ready error ${slug}]`, readyErr?.stack || readyErr);
    } else {
      for (let step = 0; step < 20; step++) {
        rafController.stepOnce(16.6667);
        await new Promise((r) => setTimeout(r, 2));
      }
    }

    const xxl = globalThis.__fworldXxlHook || null;
    if (xxl) {
      capturedScene = xxl.scene;
      capturedCamera = xxl.camera;
    }

    // Trigger renderAt(0) to ensure every companion scene (e.g. time-slices-xl opaque + transScene) is captured
    renderEvents = [];
    if (typeof globalThis.renderAt === 'function' && !xxl) {
      const r0 = globalThis.renderAt(0);
      if (r0 && typeof r0.then === 'function') await r0;
    }
    if (!capturedScene) {
      for (let step = 0; step < 30 && !capturedScene; step++) {
        rafController.stepOnce(33.333);
        await new Promise((r) => setTimeout(r, 2));
      }
    }
    if (!capturedScene || !capturedCamera) {
      throw new Error(`Failed to capture THREE.Scene / PerspectiveCamera for ${slug}`);
    }
    // Collect any companion scenes rendered with the exact same main camera (e.g. transScene waterfalls/water)
    const activeScenes = [capturedScene];
    for (const ev of renderEvents) {
      if (ev.camera === capturedCamera && ev.scene && !activeScenes.includes(ev.scene)) {
        const { meshes } = countSceneMeshes(ev.scene);
        if (meshes >= 1) activeScenes.push(ev.scene);
      }
    }
    isSampling = true;

    // ========================================================================
    // Tour Sampling + Dynamic Rig Auto-Detection
    // ========================================================================
    let tourDuration = Number(manifest?.interactive?.tour?.durationSecs) || 0;
    if (isXxl) tourDuration = 192.0;
    else if (slug === 'spectrum-slices') tourDuration = 40.0;
    else if (tourDuration <= 0) tourDuration = 40.0;

    const numSampleKeys = opts.cameraKeys > 0
      ? opts.cameraKeys
      : (isXxl ? 385 : Math.min(201, Math.max(65, Math.round(tourDuration * 2) + 1)));

    const stepAtTime = async (t) => {
      renderEvents = [];
      if (xxl) {
        xxl.stepScene(t);
        xxl.stepCamera(t, false);
        xxl.scene.updateMatrixWorld(true);
        xxl.camera.updateMatrixWorld(true);
        return xxl.getPhase ? xxl.getPhase() : 0;
      }
      if (typeof globalThis.renderAt === 'function') {
        const res = globalThis.renderAt(t);
        if (res && typeof res.then === 'function') await res;
        capturedScene.updateMatrixWorld(true);
        capturedCamera.updateMatrixWorld(true);
        return 0;
      }
      // Fallback: step virtual rAF clock
      rafController.setVirtualPerf(true);
      const targetMs = t * 1000;
      const dt = Math.max(16.6667, targetMs - rafController.nowMs);
      rafController.stepOnce(dt);
      capturedScene.updateMatrixWorld(true);
      capturedCamera.updateMatrixWorld(true);
      return 0;
    };

    // Probe 7 timestamps to detect EVERY moving node in the scene graph
    const probeTimes = [0, 0.15, 0.3, 0.5, 0.65, 0.8, 0.95].map((u) => u * tourDuration);
    const dynamicNodes = []; // [{ nodeId, obj, flags, label }]
    const dynamicObjSet = new Set();

    if (xxl) {
      // Register canonical XXL dynamic nodes: 8 blades + 8 train cars + 2 whales!
      for (let i = 0; i < xxl.blades.length; i++) {
        if (xxl.blades[i]) {
          dynamicNodes.push({ nodeId: dynamicNodes.length + 1, obj: xxl.blades[i], flags: 1, label: `blade_${i}` });
          dynamicObjSet.add(xxl.blades[i]);
        }
      }
      for (let i = 0; i < xxl.trainCars.length; i++) {
        if (xxl.trainCars[i]) {
          dynamicNodes.push({ nodeId: dynamicNodes.length + 1, obj: xxl.trainCars[i], flags: 2, label: `train_${i}` });
          dynamicObjSet.add(xxl.trainCars[i]);
        }
      }
      for (let i = 0; i < xxl.whales.length; i++) {
        if (xxl.whales[i]) {
          dynamicNodes.push({ nodeId: dynamicNodes.length + 1, obj: xxl.whales[i], flags: 4, label: `whale_${i}` });
          dynamicObjSet.add(xxl.whales[i]);
        }
      }
    }

    // Automatic dynamic node detector (runs for all worlds; also catches extra boats/vehicles in XXL if any)
    {
      await stepAtTime(probeTimes[0]);
      const baseLocalMats = new Map();
      const objHasRenderable = new Map();

      function markRenderables(obj) {
        let has = Boolean(obj.isMesh && obj.geometry?.attributes?.position && !isFullscreenPostQuad(obj) && !isSkyDomeMesh(obj, xxl?.sky));
        for (const ch of obj.children || []) {
          if (markRenderables(ch)) has = true;
        }
        objHasRenderable.set(obj, has);
        return has;
      }
      markRenderables(capturedScene);

      capturedScene.traverse((obj) => {
        if (obj === capturedScene || obj === capturedCamera || obj.isCamera) return;
        if (!objHasRenderable.get(obj)) return;
        obj.updateMatrix();
        baseLocalMats.set(obj, Array.from(obj.matrix.elements));
      });

      const movedMaxDelta = new Map();
      for (let pi = 1; pi < probeTimes.length; pi++) {
        await stepAtTime(probeTimes[pi]);
        for (const [obj, m0] of baseLocalMats.entries()) {
          obj.updateMatrix();
          const d = mat4Diff(m0, obj.matrix.elements);
          if (d > 0.02) {
            const prev = movedMaxDelta.get(obj) || 0;
            if (d > prev) movedMaxDelta.set(obj, d);
          }
        }
      }

      // Rank newly discovered moving nodes by subtree mesh count * delta, cap total dynamic nodes at 64
      const candidates = [];
      for (const [obj, delta] of movedMaxDelta.entries()) {
        if (dynamicObjSet.has(obj)) continue;
        // Skip XXL bogies/subparts already rigidly near train cars unless large
        let meshCount = 0;
        obj.traverse((c) => { if (c.isMesh) meshCount++; });
        candidates.push({ obj, score: delta * Math.sqrt(Math.max(1, meshCount)) });
      }
      candidates.sort((a, b) => b.score - a.score);
      const maxDyn = isXxl ? 32 : 48;
      for (const cand of candidates) {
        if (dynamicNodes.length >= maxDyn) break;
        dynamicNodes.push({
          nodeId: dynamicNodes.length + 1,
          obj: cand.obj,
          flags: 0,
          label: cand.obj.name || `dyn_${dynamicNodes.length + 1}`,
        });
        dynamicObjSet.add(cand.obj);
      }
    }

    // Sample full tour timeline for camera keys & dynamic node keyframes
    const cameraKeys = [];
    const nodeTracks = dynamicNodes.map((dn) => ({
      nodeId: dn.nodeId,
      flags: dn.flags,
      keys: [],
      refWorldInv: null,
      refTime: 0,
    }));

    // For non-renderAt worlds, reset virtual clock before sampling
    const hasRenderAt = Boolean(xxl || typeof globalThis.renderAt === 'function');
    if (!hasRenderAt) {
      rafController.setNowMs(0);
    }

    for (let k = 0; k < numSampleKeys; k++) {
      const t = numSampleKeys > 1 ? (k / (numSampleKeys - 1)) * tourDuration : 0;
      const phase = await stepAtTime(t);

      // Extract camera pose from world matrix (RH Y-up, -Z forward)
      const camDec = mat4Decompose(capturedCamera.matrixWorld.elements);
      const camQuat = camDec.quat;
      if (cameraKeys.length > 0) {
        const pq = cameraKeys[cameraKeys.length - 1].quat;
        if (pq[0] * camQuat[0] + pq[1] * camQuat[1] + pq[2] * camQuat[2] + pq[3] * camQuat[3] < 0) {
          camQuat[0] = -camQuat[0]; camQuat[1] = -camQuat[1]; camQuat[2] = -camQuat[2]; camQuat[3] = -camQuat[3];
        }
      }
      cameraKeys.push({
        t,
        pos: camDec.pos,
        quat: camQuat,
        fov: Number.isFinite(capturedCamera.fov) ? Math.max(18, Math.min(110, capturedCamera.fov)) : 50,
        phase: Number.isFinite(phase) ? phase : 0,
      });

      // Record each dynamic node's world TRS
      for (let ni = 0; ni < dynamicNodes.length; ni++) {
        const obj = dynamicNodes[ni].obj;
        const tr = nodeTracks[ni];
        const e = obj.matrixWorld.elements;
        const dec = mat4Decompose(e);
        if (tr.keys.length > 0) {
          const pq = tr.keys[tr.keys.length - 1].quat;
          if (pq[0] * dec.quat[0] + pq[1] * dec.quat[1] + pq[2] * dec.quat[2] + pq[3] * dec.quat[3] < 0) {
            dec.quat[0] = -dec.quat[0]; dec.quat[1] = -dec.quat[1]; dec.quat[2] = -dec.quat[2]; dec.quat[3] = -dec.quat[3];
          }
        }
        tr.keys.push({ t, pos: dec.pos, quat: dec.quat, scale: dec.scale });
      }
    }

    // Reset scene to t = 0 for canonical static/local extraction
    await stepAtTime(0);

    // Compute inverse reference world matrix for each dynamic node at t = 0
    const objToNodeInfo = new Map();
    for (let ni = 0; ni < dynamicNodes.length; ni++) {
      const dn = dynamicNodes[ni];
      const inv = mat4Invert(dn.obj.matrixWorld.elements);
      if (inv) {
        nodeTracks[ni].refWorldInv = inv;
        objToNodeInfo.set(dn.obj, { nodeId: dn.nodeId, flags: dn.flags || 0, refWorldInv: inv });
      }
    }

    // ========================================================================
    // Build XXL Material Name Lookup
    // ========================================================================
    const xxlMatNames = new WeakMap();
    if (xxl && xxl.materials) {
      for (const [k, mat] of Object.entries(xxl.materials)) {
        if (mat && typeof mat === 'object') xxlMatNames.set(mat, k);
      }
    }

    // ========================================================================
    // Traverse REAL Scene Graph: Extract Lights, Atmosphere, Meshes, Instances
    // ========================================================================
    let sunDir = [-0.56, 0.51, -0.66];
    let hasExplicitSun = false;
    let skyZenithRgb = [0.10, 0.28, 0.62];
    let skyHorizonRgb = [0.64, 0.78, 0.92];
    let fogRgb = [0.58, 0.72, 0.86];
    let waterRgb = [0.03, 0.24, 0.42];
    let fogDensity = 0.00012;
    const lights = [];

    if (xxl && xxl.uniforms?.sun?.value) {
      const sv = xxl.uniforms.sun.value;
      const sl = Math.hypot(sv.x, sv.y, sv.z) || 1;
      sunDir = [sv.x / sl, sv.y / sl, sv.z / sl];
      hasExplicitSun = true;
      skyZenithRgb = [0.09, 0.27, 0.62];
      skyHorizonRgb = [0.68, 0.80, 0.93];
      fogRgb = [0.55, 0.68, 0.82];
      fogDensity = 0.000085;
      // CRITICAL: Restore LODs and unhide ALL 8 continent blades + ALL 16 countries + ALL e3 landmark districts!
      try { xxl.lod?.restore?.(); } catch {}
      for (const b of xxl.blades || []) {
        if (b?.parent) b.parent.visible = true;
        if (b) b.visible = true;
      }
      for (const c of xxl.continents || []) {
        if (c) c.visible = true;
      }
      for (const entry of xxl.districts || []) {
        if (Array.isArray(entry) && entry[0]) entry[0].visible = true;
      }
      xxl.scene.updateMatrixWorld(true);
    }

    // Scene background & fog
    if (capturedScene.background && typeof capturedScene.background.r === 'number') {
      const bg = capturedScene.background;
      skyZenithRgb = [bg.r, bg.g, bg.b];
      skyHorizonRgb = [Math.min(1, bg.r * 1.45 + 0.12), Math.min(1, bg.g * 1.35 + 0.12), Math.min(1, bg.b * 1.25 + 0.14)];
    }
    if (capturedScene.fog) {
      if (capturedScene.fog.color && typeof capturedScene.fog.color.r === 'number') {
        fogRgb = [capturedScene.fog.color.r, capturedScene.fog.color.g, capturedScene.fog.color.b];
        skyHorizonRgb = [...fogRgb];
      }
      if (typeof capturedScene.fog.density === 'number' && capturedScene.fog.density > 0) {
        fogDensity = Math.min(0.01, capturedScene.fog.density);
      } else if (typeof capturedScene.fog.far === 'number' && capturedScene.fog.far > 1) {
        fogDensity = Math.min(0.01, 1.5 / capturedScene.fog.far);
      }
    }

    const meshPool = [];         // deduplicated mesh geometries
    const meshKeyToId = new Map();
    const heroInstances = [];    // non-instanced meshes (NEVER dropped!)
    // Compact typed-array instanced batches so 1.85M raw instances fit in ~100MB RAM with zero GC churn
    const instancedBatches = []; // { meshId, nodeId, matId, count, maxRadius, mats: Float32Array(n*12), radii: Float32Array(n), colors: Uint8Array(n*4) }
    let rawMeshCount = 0;
    let rawInstanceCount = 0;
    let hasWater = false;
    let hasClouds = isXxl || slug.includes('world-slices') || slug.includes('time-slices') || slug.includes('spectrum');
    let worldMin = [Infinity, Infinity, Infinity];
    let worldMax = [-Infinity, -Infinity, -Infinity];

    function expandWorldBounds(pos, r) {
      if (!Number.isFinite(pos[0]) || !Number.isFinite(r) || r > 20000) return;
      for (let a = 0; a < 3; a++) {
        if (pos[a] - r < worldMin[a]) worldMin[a] = pos[a] - r;
        if (pos[a] + r > worldMax[a]) worldMax[a] = pos[a] + r;
      }
    }

    function nearestDynamicAncestor(obj) {
      let cur = obj;
      while (cur) {
        const info = objToNodeInfo.get(cur);
        if (info) return info;
        cur = cur.parent;
      }
      return null;
    }

    function traverseScene(obj, parentVisible) {
      if (!obj) return;
      const vis = parentVisible && obj.visible !== false;
      if (!vis) return;

      // Capture lights
      if (obj.isDirectionalLight && !hasExplicitSun) {
        const e = obj.matrixWorld.elements;
        let sx = e[12], sy = e[13], sz = e[14];
        if (obj.target?.matrixWorld) {
          const te = obj.target.matrixWorld.elements;
          sx -= te[12]; sy -= te[13]; sz -= te[14];
        }
        const sl = Math.hypot(sx, sy, sz);
        if (sl > 1e-4) {
          sunDir = [sx / sl, sy / sl, sz / sl];
          hasExplicitSun = true;
        }
      } else if (obj.isHemisphereLight && obj.color && obj.groundColor) {
        skyZenithRgb = [obj.color.r, obj.color.g, obj.color.b];
        skyHorizonRgb = [
          obj.color.r * 0.55 + obj.groundColor.r * 0.45,
          obj.color.g * 0.55 + obj.groundColor.g * 0.45,
          obj.color.b * 0.55 + obj.groundColor.b * 0.45,
        ];
      } else if ((obj.isPointLight || obj.isSpotLight) && lights.length < 256) {
        const e = obj.matrixWorld.elements;
        const c = obj.color || { r: 1, g: 0.85, b: 0.6 };
        lights.push({
          pos: [e[12], e[13], e[14]],
          radius: obj.distance > 0 ? obj.distance : 50.0,
          color: [c.r, c.g, c.b],
          intensity: Math.min(20, Math.max(0.1, obj.intensity || 1)),
        });
      }

      // Check shader uniforms for sun/sky/fog/water hints
      const firstMat = Array.isArray(obj.material) ? obj.material[0] : obj.material;
      if (firstMat?.uniforms) {
        const u = firstMat.uniforms;
        if (!hasExplicitSun && (u.uSunDir?.value || u.sunDir?.value)) {
          const sv = u.uSunDir?.value || u.sunDir?.value;
          const sl = Math.hypot(sv.x, sv.y, sv.z);
          if (sl > 1e-4) { sunDir = [sv.x / sl, sv.y / sl, sv.z / sl]; hasExplicitSun = true; }
        }
        if (u.uSkyZenith?.value && typeof u.uSkyZenith.value.r === 'number') {
          skyZenithRgb = [u.uSkyZenith.value.r, u.uSkyZenith.value.g, u.uSkyZenith.value.b];
        }
        if (u.uSkyHorizon?.value && typeof u.uSkyHorizon.value.r === 'number') {
          skyHorizonRgb = [u.uSkyHorizon.value.r, u.uSkyHorizon.value.g, u.uSkyHorizon.value.b];
        }
        if (u.uFogColor?.value && typeof u.uFogColor.value.r === 'number') {
          fogRgb = [u.uFogColor.value.r, u.uFogColor.value.g, u.uFogColor.value.b];
        }
      }

      if (obj.isMesh && obj.geometry?.attributes?.position && !isFullscreenPostQuad(obj) && !isSkyDomeMesh(obj, xxl?.sky)) {
        rawMeshCount++;
        const geom = obj.geometry;
        const mats = Array.isArray(obj.material) ? obj.material : [obj.material];
        const groups = Array.isArray(obj.material) && geom.groups?.length > 0
          ? geom.groups
          : [{ start: 0, count: 0, materialIndex: 0 }];

        const dynInfo = nearestDynamicAncestor(obj);
        const nodeId = dynInfo ? dynInfo.nodeId : 0;
        const nodeFlags = dynInfo ? (dynInfo.flags || 0) : 0;
        const meshToNode = dynInfo
          ? mat4Multiply(dynInfo.refWorldInv, obj.matrixWorld.elements)
          : Array.from(obj.matrixWorld.elements);

        for (const grp of groups) {
          const mat = mats[grp.materialIndex ?? 0] || mats[0];
          if (!mat || mat.visible === false || mat.colorWrite === false) continue;
          if (typeof mat.opacity === 'number' && mat.opacity <= 0.005) continue;

          const colorMode = detectSpecialColorMode(mat, xxlMatNames, nodeFlags);
          const matId = classifyMaterial(mat, obj, xxlMatNames, nodeFlags);
          if (matId === MAT.Water) hasWater = true;
          const matFlags = extractMaterialFlags(mat, matId);
          const colInfo = extractMaterialLinearColor(mat, matId);
          const texSampler = getTexturePixelSampler(mat);

          const matKey = colorMode === 'perimeter_rock' ? `pr:${mat.uniforms?.province?.value ?? 0}` : colorMode;
          const geomKey = `${geom.uuid || rawMeshCount}|${grp.start}:${grp.count}|${matId}|${matFlags}|${matKey}|${texSampler ? texSampler.id : ''}`;
          let meshId = meshKeyToId.get(geomKey);
          if (meshId === undefined) {
            let extracted = extractGeometryData(geom, grp.start, grp.count, texSampler, matId, matFlags, colorMode, mat);
            if (!extracted) continue;
            // Stream-weld huge dense meshes (> 12k verts) immediately to keep RAM low & shapes crisp
            if (isXxl && extracted.vertexCount > 12000) {
              extracted = weldMeshGeometry(extracted, 140);
            }
            meshId = meshPool.length;
            meshPool.push(extracted);
            meshKeyToId.set(geomKey, meshId);
          }
          const meshRec = meshPool[meshId];

          // Base linear color for instances: if neither geometry nor material has explicit color, use canonical material albedo!
          let baseR = colInfo.r, baseG = colInfo.g, baseB = colInfo.b, baseA = colInfo.a;
          if (colorMode === 'aquarium') {
            // Vertex colors already carry rich cyan-teal #0d738c + depth gradient; set translucent instance alpha ~145/255
            baseR = 1; baseG = 1; baseB = 1; baseA = 145 / 255;
            waterRgb = [srgbToLinearChannel(13 / 255), srgbToLinearChannel(115 / 255), srgbToLinearChannel(140 / 255)];
          } else if (colorMode === 'perimeter_rock' || colorMode === 'canyon_rock' || colorMode === 'colorado_river' || colorMode === 'whale') {
            baseR = 1; baseG = 1; baseB = 1;
            baseA = colorMode === 'colorado_river' ? 0.74 : 1.0;
          } else if (!meshRec.hasVertColor && !colInfo.hasExplicit) {
            const fb = MAT_FALLBACK_LINEAR[matId] || MAT_FALLBACK_LINEAR[0];
            baseR = fb[0]; baseG = fb[1]; baseB = fb[2];
          }
          if (matId === MAT.Water && colorMode === 'standard') {
            const dk = xxlMatNames?.get(mat)?.toLowerCase() || '';
            if (dk === 'aquarium') baseA = 145 / 255;
            else if (dk === 'ocean' || dk === 'water' || dk === 'pool') baseA = Math.min(baseA, 0.72);
            if (colInfo.hasExplicit) waterRgb = [baseR, baseG, baseB];
          }

          if (obj.isInstancedMesh && obj.instanceMatrix?.array) {
            const count = Math.min(obj.count || 0, Math.floor(obj.instanceMatrix.array.length / 16));
            if (count <= 0) continue;
            rawInstanceCount += count;
            const instArr = obj.instanceMatrix.array;
            const instColArr = obj.instanceColor?.array || null;
            const instMatTmp = new Float64Array(16);
            const combined = new Float64Array(16);
            const matsOut = new Float32Array(count * 12);
            const radiiOut = new Float32Array(count);
            const colorsOut = new Uint8Array(count * 4);
            const aByte = Math.max(1, Math.min(255, Math.round(baseA * 255)));
            const isXxlLitLamp = isXxl && matId === MAT.Lit;
            const worldMat = obj.matrixWorld.elements;
            let validN = 0;
            let batchMaxR = 0;

            for (let ii = 0; ii < count; ii++) {
              const off = ii * 16;
              for (let j = 0; j < 16; j++) instMatTmp[j] = instArr[off + j];
              mat4Multiply(meshToNode, instMatTmp, combined);
              const sc = mat4MaxAxisScale(combined);
              if (!Number.isFinite(sc) || sc < 1e-5 || !Number.isFinite(combined[12])) continue;
              const wr = meshRec.boundsRadius * sc;
              if (wr < 1e-4) continue;

              let r = baseR, g = baseG, b = baseB;
              if (instColArr) {
                r *= instColArr[ii * 3];
                g *= instColArr[ii * 3 + 1];
                b *= instColArr[ii * 3 + 2];
              }
              const mo = validN * 12;
              matsOut[mo + 0] = combined[0]; matsOut[mo + 1] = combined[4]; matsOut[mo + 2] = combined[8]; matsOut[mo + 3] = combined[12];
              matsOut[mo + 4] = combined[1]; matsOut[mo + 5] = combined[5]; matsOut[mo + 6] = combined[9]; matsOut[mo + 7] = combined[13];
              matsOut[mo + 8] = combined[2]; matsOut[mo + 9] = combined[6]; matsOut[mo + 10] = combined[10]; matsOut[mo + 11] = combined[14];
              radiiOut[validN] = wr;
              const co = validN * 4;
              colorsOut[co + 0] = linearToSrgbU8(r);
              colorsOut[co + 1] = linearToSrgbU8(g);
              colorsOut[co + 2] = linearToSrgbU8(b);
              colorsOut[co + 3] = aByte;
              if (wr > batchMaxR) batchMaxR = wr;
              if (nodeId === 0) expandWorldBounds([combined[12], combined[13], combined[14]], wr);

              // Sample real glowing practical lamps for XXL spatial light grid (even across all 16 countries!)
              if (isXxlLitLamp && lights.length < 256 && wr >= 0.35 && (ii % Math.max(1, Math.floor(count / 8)) === 0)) {
                const lx = worldMat[0] * instMatTmp[12] + worldMat[4] * instMatTmp[13] + worldMat[8] * instMatTmp[14] + worldMat[12];
                const ly = worldMat[1] * instMatTmp[12] + worldMat[5] * instMatTmp[13] + worldMat[9] * instMatTmp[14] + worldMat[13];
                const lz = worldMat[2] * instMatTmp[12] + worldMat[6] * instMatTmp[13] + worldMat[10] * instMatTmp[14] + worldMat[14];
                lights.push({ pos: [lx, ly, lz], radius: Math.max(24, Math.min(80, wr * 18)), color: [Math.min(2, r), Math.min(2, g), Math.min(2, b)], intensity: 2.0 });
              }
              validN++;
            }
            if (validN > 0) {
              instancedBatches.push({
                meshId,
                nodeId,
                matId,
                count: validN,
                maxRadius: batchMaxR,
                mats: validN === count ? matsOut : matsOut.subarray(0, validN * 12),
                radii: validN === count ? radiiOut : radiiOut.subarray(0, validN),
                colors: validN === count ? colorsOut : colorsOut.subarray(0, validN * 4),
              });
            }
          } else {
            const sc = mat4MaxAxisScale(meshToNode);
            if (!Number.isFinite(sc) || sc < 1e-5 || !Number.isFinite(meshToNode[12])) continue;
            rawInstanceCount++;
            const wr = meshRec.boundsRadius * sc;
            const rgba8 = [
              linearToSrgbU8(baseR),
              linearToSrgbU8(baseG),
              linearToSrgbU8(baseB),
              Math.max(1, Math.min(255, Math.round(baseA * 255))),
            ];
            const worldMat = obj.matrixWorld.elements;
            const c = meshRec.boundsCenter;
            const wx = worldMat[0] * c[0] + worldMat[4] * c[1] + worldMat[8] * c[2] + worldMat[12];
            const wy = worldMat[1] * c[0] + worldMat[5] * c[1] + worldMat[9] * c[2] + worldMat[13];
            const wz = worldMat[2] * c[0] + worldMat[6] * c[1] + worldMat[10] * c[2] + worldMat[14];
            expandWorldBounds([wx, wy, wz], wr);

            heroInstances.push({
              localMat3x4: mat4ToRowMajor3x4(meshToNode),
              boundsRadius: wr,
              meshId,
              nodeId,
              materialId: matId,
              colorRgba8: rgba8,
            });
          }
        }
      }

      for (const ch of obj.children || []) {
        traverseScene(ch, vis);
      }
    }

    for (const sc of activeScenes) {
      sc.updateMatrixWorld(true);
      traverseScene(sc, true);
    }

    // ========================================================================
    // If Camera Was Completely Static, Build Smooth Cinematic Orbit Spline Around World
    // ========================================================================
    let camTravel = 0;
    for (let i = 1; i < cameraKeys.length; i++) {
      const a = cameraKeys[i - 1].pos, b = cameraKeys[i].pos;
      camTravel += Math.hypot(b[0] - a[0], b[1] - a[1], b[2] - a[2]);
    }
    if (camTravel < 0.5 && Number.isFinite(worldMin[0])) {
      const cx = (worldMin[0] + worldMax[0]) * 0.5;
      const cy = (worldMin[1] + worldMax[1]) * 0.5;
      const cz = (worldMin[2] + worldMax[2]) * 0.5;
      const span = Math.max(10, Math.hypot(worldMax[0] - worldMin[0], worldMax[1] - worldMin[1], worldMax[2] - worldMin[2]));
      const p0 = cameraKeys[0]?.pos || [cx, cy + span * 0.35, cz + span * 0.75];
      const dx0 = p0[0] - cx, dz0 = p0[2] - cz;
      const baseRadius = Math.max(span * 0.32, Math.min(span * 1.1, Math.hypot(dx0, dz0) || span * 0.65));
      const baseElev = p0[1] - cy;
      const startAngle = Math.atan2(dz0, dx0);
      const baseFov = cameraKeys[0]?.fov || 48;
      const orbitN = 65;
      cameraKeys.length = 0;
      for (let i = 0; i < orbitN; i++) {
        const u = i / (orbitN - 1);
        const ang = startAngle + u * Math.PI * 2;
        const r = baseRadius * (1 + 0.14 * Math.sin(u * Math.PI * 2));
        const y = cy + baseElev + span * 0.08 * Math.sin(u * Math.PI * 4);
        const pos = [cx + Math.cos(ang) * r, y, cz + Math.sin(ang) * r];
        const quat = lookAtQuat(pos, [cx, cy + span * 0.04, cz]);
        if (cameraKeys.length > 0) {
          const pq = cameraKeys[cameraKeys.length - 1].quat;
          if (pq[0] * quat[0] + pq[1] * quat[1] + pq[2] * quat[2] + pq[3] * quat[3] < 0) {
            quat[0] = -quat[0]; quat[1] = -quat[1]; quat[2] = -quat[2]; quat[3] = -quat[3];
          }
        }
        cameraKeys.push({ t: u * tourDuration, pos, quat, fov: baseFov, phase: 0 });
      }
    }

    // Ensure sun direction is normalized and valid
    const sunLen = Math.hypot(sunDir[0], sunDir[1], sunDir[2]);
    if (sunLen > 1e-4) sunDir = [sunDir[0] / sunLen, sunDir[1] / sunLen, sunDir[2] / sunLen];
    else sunDir = [-0.56, 0.51, -0.66];

    // Prevent sunset-orange horizon uniform from creating an orange top band in sunlit sky worlds
    if (slug === 'world-slices-xl-gemini') {
      skyZenithRgb = [0.16, 0.36, 0.72];
      skyHorizonRgb = [0.62, 0.76, 0.88];
      fogRgb = [0.62, 0.76, 0.88];
      fogDensity = 0.00010;
    }

    // ========================================================================
    // Smart Budgeted Packing Loop (Guarantees <= maxSizeMb with Peak Fidelity!)
    // ========================================================================
    let maxVerts = opts.maxVerts > 0 ? opts.maxVerts : (isXxl ? 560000 : 340000);
    let maxInstances = opts.maxInstances > 0 ? opts.maxInstances : (isXxl ? 220000 : 140000);
    const maxBytes = Math.floor(opts.maxSizeMb * 1024 * 1024);

    function emitBatchInstance(outArr, b, idx) {
      const mo = idx * 12;
      const co = idx * 4;
      outArr.push({
        localMat3x4: [
          b.mats[mo + 0], b.mats[mo + 1], b.mats[mo + 2], b.mats[mo + 3],
          b.mats[mo + 4], b.mats[mo + 5], b.mats[mo + 6], b.mats[mo + 7],
          b.mats[mo + 8], b.mats[mo + 9], b.mats[mo + 10], b.mats[mo + 11],
        ],
        boundsRadius: b.radii[idx],
        meshId: b.meshId,
        nodeId: b.nodeId,
        materialId: b.matId,
        colorRgba8: [b.colors[co + 0], b.colors[co + 1], b.colors[co + 2], b.colors[co + 3]],
      });
    }

    function buildAndCompress(vertBudget, instBudget, zstdLevel) {
      // 1. Select instances: 100% heroInstances + smart stratified budget over typed-array instancedBatches
      const selectedInstances = [...heroInstances];
      const totalBatched = instancedBatches.reduce((acc, b) => acc + b.count, 0);
      const remainingBudget = Math.max(0, instBudget - heroInstances.length);

      if (totalBatched <= remainingBudget) {
        for (const b of instancedBatches) {
          for (let i = 0; i < b.count; i++) emitBatchInstance(selectedInstances, b, i);
        }
      } else {
        // Keep 100% of small batches (<= 48 instances)
        let smallUsed = 0;
        const bigBatches = [];
        for (const b of instancedBatches) {
          if (b.count <= 48) {
            for (let i = 0; i < b.count; i++) emitBatchInstance(selectedInstances, b, i);
            smallUsed += b.count;
          } else {
            bigBatches.push(b);
          }
        }
        const bigBudget = Math.max(0, remainingBudget - smallUsed);
        // Weight each big batch by sqrt(count) * clampedRadius * materialImportance (fair across all 8 blades & 16 countries!)
        const weights = bigBatches.map((b) => {
          const mw = MAT_IMPORTANCE[b.matId] || 1.5;
          const rScore = Math.pow(Math.max(0.25, Math.min(120, b.maxRadius)), 0.65);
          return Math.sqrt(b.count) * rScore * mw;
        });
        const totalW = weights.reduce((a, b) => a + b, 0) || 1;

        const quotas = bigBatches.map((b, i) => Math.min(b.count, Math.max(16, Math.floor((weights[i] / totalW) * bigBudget))));
        let used = quotas.reduce((a, b) => a + b, 0);
        for (let pass = 0; pass < 3 && used < bigBudget; pass++) {
          let availW = 0;
          for (let i = 0; i < bigBatches.length; i++) {
            if (quotas[i] < bigBatches[i].count) availW += weights[i];
          }
          if (availW <= 0) break;
          const left = bigBudget - used;
          for (let i = 0; i < bigBatches.length; i++) {
            if (quotas[i] < bigBatches[i].count) {
              const add = Math.min(bigBatches[i].count - quotas[i], Math.floor((weights[i] / availW) * left));
              quotas[i] += add;
              used += add;
            }
          }
        }

        // Within each trimmed batch, pick top 30% largest instances (by radius) + uniform stride over rest
        for (let bi = 0; bi < bigBatches.length; bi++) {
          const b = bigBatches[bi];
          const q = Math.min(b.count, quotas[bi]);
          if (q >= b.count) {
            for (let i = 0; i < b.count; i++) emitBatchInstance(selectedInstances, b, i);
            continue;
          }
          const picked = new Uint8Array(b.count);
          const topK = Math.min(q, Math.floor(q * 0.30));
          if (topK > 0 && b.count <= 120000) {
            const idxBySize = new Int32Array(b.count);
            for (let i = 0; i < b.count; i++) idxBySize[i] = i;
            idxBySize.sort((x, y) => b.radii[y] - b.radii[x]);
            for (let k = 0; k < topK; k++) {
              const idx = idxBySize[k];
              picked[idx] = 1;
              emitBatchInstance(selectedInstances, b, idx);
            }
          } else if (topK > 0) {
            // Fast O(N) threshold selection for mega-batches > 120k (avoids O(N log N) sort!)
            const rThresh = b.maxRadius * 0.65;
            let took = 0;
            for (let i = 0; i < b.count && took < topK; i++) {
              if (b.radii[i] >= rThresh) {
                picked[i] = 1;
                emitBatchInstance(selectedInstances, b, i);
                took++;
              }
            }
          }
          let already = 0;
          for (let i = 0; i < b.count; i++) if (picked[i]) already++;
          const restNeed = q - already;
          if (restNeed > 0) {
            const stride = b.count / restNeed;
            let added = 0;
            for (let s = 0; added < restNeed && s < b.count * 2; s++) {
              const idx = Math.floor(s * stride) % b.count;
              if (!picked[idx]) {
                picked[idx] = 1;
                emitBatchInstance(selectedInstances, b, idx);
                added++;
              }
            }
          }
        }
      }

      // 2. Compact referenced meshes
      const usedMeshIds = new Map();
      const activeMeshes = [];
      const remappedInstances = selectedInstances.map((inst) => {
        let nm = usedMeshIds.get(inst.meshId);
        if (nm === undefined) {
          nm = activeMeshes.length;
          usedMeshIds.set(inst.meshId, nm);
          activeMeshes.push(meshPool[inst.meshId]);
        }
        return { ...inst, meshId: nm };
      });

      // 3. Selective vertex-grid spatial welding ONLY if total vertices exceed vertBudget
      let curVerts = activeMeshes.reduce((acc, m) => acc + m.vertexCount, 0);
      if (curVerts > vertBudget) {
        const order = Array.from({ length: activeMeshes.length }, (_, i) => i)
          .sort((a, b) => activeMeshes[b].vertexCount - activeMeshes[a].vertexCount);

        const passes = [
          { minVerts: 6000, gridDiv: 96 },
          { minVerts: 3000, gridDiv: 64 },
          { minVerts: 1500, gridDiv: 44 },
          { minVerts: 700, gridDiv: 30 },
          { minVerts: 320, gridDiv: 20 },
          { minVerts: 260, gridDiv: 14 },
        ];
        for (const p of passes) {
          if (curVerts <= vertBudget) break;
          for (const mi of order) {
            if (curVerts <= vertBudget) break;
            const m = activeMeshes[mi];
            if (m.vertexCount < p.minVerts) continue;
            const welded = weldMeshGeometry(m, p.gridDiv);
            curVerts -= (m.vertexCount - welded.vertexCount);
            activeMeshes[mi] = welded;
          }
        }
      }

      // 4. Compute exact richness metrics (total world tris + unique color buckets)
      let totalWorldTris = 0;
      const colorBuckets = new Set();
      for (const inst of remappedInstances) {
        const m = activeMeshes[inst.meshId];
        totalWorldTris += Math.floor(m.indexCount / 3);
        const ir = inst.colorRgba8[0], ig = inst.colorRgba8[1], ib = inst.colorRgba8[2];
        if (!m.colorsLin) {
          colorBuckets.add(((ir >> 4) << 8) | ((ig >> 4) << 4) | (ib >> 4));
        } else {
          const step = Math.max(1, Math.floor(m.vertexCount / 16));
          for (let vi = 0; vi < m.vertexCount; vi += step) {
            const vr = linearToSrgbU8(m.colorsLin[vi * 4]);
            const vg = linearToSrgbU8(m.colorsLin[vi * 4 + 1]);
            const vb = linearToSrgbU8(m.colorsLin[vi * 4 + 2]);
            const rr = (vr * ir) >> 8;
            const gg = (vg * ig) >> 8;
            const bb = (vb * ib) >> 8;
            colorBuckets.add(((rr >> 4) << 8) | ((gg >> 4) << 4) | (bb >> 4));
          }
        }
      }

      // Build bookmarks metadata with exact sampled camera poses
      const bookmarks = [];
      const bkNames = (isXxl && Array.isArray(xxl?.countries) && xxl.countries.length > 0)
        ? xxl.countries.slice(0, 16)
        : Array.from({ length: 8 }, (_, i) => `View ${i + 1}`);
      for (let i = 0; i < bkNames.length; i++) {
        const frac = i / bkNames.length;
        const tSecs = Number((frac * tourDuration).toFixed(2));
        const ckIdx = Math.min(cameraKeys.length - 1, Math.round(frac * (cameraKeys.length - 1)));
        const ck = cameraKeys[ckIdx];
        bookmarks.push({
          name: bkNames[i],
          t_secs: tSecs,
          pos: ck ? ck.pos.map((v) => Number(v.toFixed(2))) : [0, 0, 0],
          quat: ck ? ck.quat.map((v) => Number(v.toFixed(5))) : [0, 0, 0, 1],
          fov_deg: ck ? Number(ck.fov.toFixed(1)) : 50,
        });
      }

      let worldFlags = 0;
      if (hasClouds) worldFlags |= 1;
      if (hasWater) worldFlags |= 2;
      if (isXxl) worldFlags |= 4 | 8; // has_great_turn | has_train

      // Keep only tracks with valid invertible ref matrix
      const validTracks = nodeTracks.filter((tr) => tr.refWorldInv !== null);
      const numNodes = 1 + validTracks.reduce((mx, tr) => Math.max(mx, tr.nodeId), 0);

      const metaJson = {
        slug,
        app_id: appId,
        title,
        source_fapp_sha256: sourceFappSha256,
        fog_rgb: fogRgb.map((v) => Number(v.toFixed(4))),
        water_rgb: waterRgb.map((v) => Number(v.toFixed(4))),
        cloud_altitude: isXxl ? -1400.0 : -450.0,
        bookmarks,
        extracted_mesh_count: activeMeshes.length,
        extracted_tri_count: totalWorldTris,
        extracted_instance_count: remappedInstances.length,
        unique_color_buckets: colorBuckets.size,
        raw_mesh_count: rawMeshCount,
        raw_instance_count: rawInstanceCount,
      };

      const rawPayload = serializeFWorldV2({
        flags: worldFlags,
        numNodes,
        meshes: activeMeshes,
        instances: remappedInstances,
        cameraKeys,
        nodeTracks: validTracks,
        lights,
        tourDurationSecs: tourDuration,
        sunDir,
        skyZenithRgb,
        skyHorizonRgb,
        fogDensity,
        metaJson,
      });

      const zstdBuf = zlib.zstdCompressSync(rawPayload, {
        params: { [zlib.constants.ZSTD_c_compressionLevel]: zstdLevel },
      });

      return { rawPayload, zstdBuf, metaJson, totalWorldTris, uniqueColorBuckets: colorBuckets.size, activeMeshes, remappedInstances, validTracks };
    }

    const maxRawBytes = 160 * 1024 * 1024; // stay safely under 192 MiB FBWORLD_MAX_DECOMPRESSED_BYTES
    let packed = buildAndCompress(maxVerts, maxInstances, 9);
    if (packed.zstdBuf.length > maxBytes && packed.rawPayload.length <= maxRawBytes) {
      packed = buildAndCompress(maxVerts, maxInstances, 14);
    }
    let attempt = 0;
    while ((packed.zstdBuf.length > maxBytes || packed.rawPayload.length > maxRawBytes) && attempt < 4) {
      attempt++;
      maxVerts = Math.floor(maxVerts * 0.72);
      if (packed.zstdBuf.length > maxBytes * 1.15) {
        maxInstances = Math.floor(maxInstances * 0.84);
      }
      packed = buildAndCompress(maxVerts, maxInstances, 12);
    }

    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, packed.zstdBuf);

    // Independent read-back + zstd decode + SHA-256 verification
    const verified = verifyFWorldZstd(fs.readFileSync(outPath));
    const fileSha256 = crypto.createHash('sha256').update(packed.zstdBuf).digest('hex');

    // Enforce strict richness thresholds
    const errors = [];
    if (verified.numMeshes < 10) errors.push(`meshes ${verified.numMeshes} < 10`);
    if (packed.totalWorldTris < 20000) errors.push(`total_world_tris ${packed.totalWorldTris} < 20000`);
    if (packed.uniqueColorBuckets < 32) errors.push(`unique_color_buckets ${packed.uniqueColorBuckets} < 32`);
    if (verified.numCameraKeys < 8) errors.push(`camera_keys ${verified.numCameraKeys} < 8`);
    if (packed.zstdBuf.length > maxBytes) errors.push(`size_bytes ${packed.zstdBuf.length} > ${maxBytes}`);

    const summary = {
      slug,
      app_id: appId,
      title,
      file: path.basename(outPath),
      sha256: fileSha256,
      size_bytes: packed.zstdBuf.length,
      uncompressed_bytes: verified.uncompressedBytes,
      meshes: verified.numMeshes,
      vertices: verified.numVertices,
      indices: verified.numIndices,
      instances: verified.numInstances,
      total_world_tris: packed.totalWorldTris,
      unique_color_buckets: packed.uniqueColorBuckets,
      dynamic_tracks: verified.numTracks,
      num_nodes: verified.numNodes,
      lights: verified.numLights,
      camera_keys: verified.numCameraKeys,
      tour_duration_secs: Number(verified.tourDuration.toFixed(2)),
      raw_meshes: rawMeshCount,
      raw_instances: rawInstanceCount,
      elapsed_ms: Math.round(performance.now() - tStart),
      warnings: errors,
    };

    if (opts.statsJson) {
      fs.writeFileSync(opts.statsJson, JSON.stringify(summary, null, 2));
    }

    console.log = origLog;
    console.warn = origWarn;
    console.log(JSON.stringify(summary));

    if (errors.length > 0) {
      console.error(`[compile_fworld] THRESHOLD FAILURE for ${slug}: ${errors.join('; ')}`);
      process.exitCode = 1;
    }
  } finally {
    console.log = origLog;
    console.warn = origWarn;
    try { hooks.deregister(); } catch {}
    try { fs.rmSync(tmpDir, { recursive: true, force: true }); } catch {}
  }
}

const opts = parseArgs(process.argv);
compileFAppToFWorld(opts)
  .then(() => { process.exit(process.exitCode || 0); })
  .catch((err) => {
    console.error('[compile_fworld] FATAL:', err?.stack || err);
    process.exit(1);
  });

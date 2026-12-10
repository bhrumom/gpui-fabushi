/**
 * Canonical `fabushi-client-browser-v1` (v1.1) Wire Protocol, Crypto & SSRF Guards.
 *
 * Matches `crates/bot-browser/src/extension_protocol.rs` byte-for-byte:
 * - Zero query-string tokens on WebSocket URIs
 * - First-frame `auth_challenge` -> WebCrypto HMAC-SHA256 / Bearer `auth_hello` -> `auth_ok`
 * - Bounded safe atomic command surface (v1 + v1.1); `eval_js` and `cookies` strictly forbidden
 * - 5+1 value-bound approvals (sensitive kinds strictly forbid `always`)
 * - Strict SSRF / private IP / IMDS / non-canonical IPv4 / IPv6 blocking
 */

export const PROTOCOL_NAME = "fabushi-client-browser-v1";
export const PROTOCOL_VERSION = 1;
export const EXTENSION_VERSION = "2.41.0";
export const LOOPBACK_WS_PATH = "/v1/fabushi/ext";
export const SERVER_WS_PATH = "/api/v1/fabushi/browser/bridge";
export const NATIVE_HOST_NAME = "com.fabushi.extension_host";
export const CLIENT_KIND = "extension";
export const DEFAULT_HEARTBEAT_MS = 25000;
export const DEFAULT_PRESENCE_TTL_MS = 75000;
export const MAX_WIRE_FRAME_BYTES = 2 * 1024 * 1024;
export const MAX_PRESENCE_URL_BYTES = 8192;
export const MAX_PRESENCE_TABS = 256;
export const DEFAULT_POLICY = "ask_on_new_site";

export const EXTENSION_CAPABILITIES = Object.freeze([
  "atomic_commands_v1",
  "atomic_commands_v1_1",
  "approval_sync_v1",
  "policy_sync_v1",
  "emergency_stop_v1",
]);

export const SENSITIVE_APPROVAL_KINDS = new Set([
  "password",
  "payment",
  "sign_in",
  "download",
  "prompt_injection",
]);

export const ALLOWED_OPS = new Set([
  // v1.0 atomic ops (12)
  "list_tabs",
  "health",
  "open",
  "navigate",
  "snapshot",
  "screenshot",
  "click",
  "type",
  "press",
  "scroll",
  "wait_for",
  "close_tab",
  // v1.1 atomic ops (+ alias "select" for "select_option")
  "hover",
  "select_option",
  "select",
  "drag",
  "dblclick",
  "dbl_click",
  "right_click",
  "handle_dialog",
  "paste_rich",
  "wait_for_selector",
]);

export const FORBIDDEN_OPS = new Set([
  "eval_js",
  "evaluate",
  "browser_evaluate",
  "cookies",
  "get_cookies",
  "set_cookies",
  "delete_cookies",
  "manage_cookies",
  "cdp_send",
  "raw_cdp",
]);

const textEncoder = new TextEncoder();

export function normalizeCommandOp(rawOp) {
  const op = String(rawOp || "").trim();
  if (op === "select") return "select_option";
  if (op === "dbl_click") return "dblclick";
  return op;
}

export function isAllowedOp(rawOp) {
  const op = String(rawOp || "").trim();
  if (!op || FORBIDDEN_OPS.has(op)) return false;
  return ALLOWED_OPS.has(op);
}

export function bytesToLowerHex(bytes) {
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

export async function hmacSha256Hex(secret, message) {
  if (!secret || typeof secret !== "string") {
    throw new Error("HMAC secret must be a non-empty string");
  }
  const key = await crypto.subtle.importKey(
    "raw",
    textEncoder.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  const sig = await crypto.subtle.sign("HMAC", key, textEncoder.encode(message));
  return bytesToLowerHex(new Uint8Array(sig));
}

export async function sha256Hex(message) {
  const digest = await crypto.subtle.digest("SHA-256", textEncoder.encode(message));
  return bytesToLowerHex(new Uint8Array(digest));
}

export function randomId(prefix) {
  const buf = new Uint8Array(12);
  crypto.getRandomValues(buf);
  return `${prefix}-${bytesToLowerHex(buf)}`;
}

export function canonicalOrigin(rawUrl) {
  try {
    const parsed = new URL(String(rawUrl || "").trim());
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return null;
    }
    return parsed.origin.toLowerCase();
  } catch {
    return null;
  }
}

export function sanitizeShortText(raw, maxBytes) {
  const cleaned = String(raw || "")
    .replace(/[\u0000-\u001f\u007f]/g, " ")
    .trim();
  if (textEncoder.encode(cleaned).length <= maxBytes) {
    return cleaned;
  }
  let out = cleaned;
  while (out.length > 0 && textEncoder.encode(out).length > maxBytes) {
    out = out.slice(0, -1);
  }
  return out;
}

/**
 * Matches `extension_protocol::sanitize_presence_url`:
 * `http:`/`https:` only, strips username/password/query/fragment, rejects control chars, <= 8192 bytes.
 */
export function sanitizePresenceUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) {
    return null;
  }
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
    return null;
  }
  parsed.username = "";
  parsed.password = "";
  parsed.search = "";
  parsed.hash = "";
  const full = parsed.toString();
  if (textEncoder.encode(full).length <= MAX_PRESENCE_URL_BYTES) {
    return full;
  }
  return sanitizeShortText(full, MAX_PRESENCE_URL_BYTES);
}

function isBlockedIpv4Octets(a, b, c, d) {
  if ([a, b, c, d].some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
    return true;
  }
  return (
    a === 0 ||
    a === 10 ||
    a === 127 ||
    (a === 100 && b >= 64 && b <= 127) || // CGNAT 100.64.0.0/10
    (a === 169 && b === 254) || // Link-local & Cloud IMDS 169.254.169.254
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 192 && b === 0 && c === 0) ||
    (a === 192 && b === 0 && c === 2) ||
    (a === 198 && (b === 18 || b === 19)) || // Benchmarking 198.18.0.0/15
    a >= 224 // Multicast / reserved / broadcast
  );
}

function parseNonCanonicalIpv4Segment(seg) {
  if (/^0x[0-9a-f]+$/i.test(seg)) return Number.parseInt(seg, 16);
  if (/^0[0-7]+$/.test(seg)) return Number.parseInt(seg, 8);
  if (/^\d+$/.test(seg)) return Number.parseInt(seg, 10);
  return NaN;
}

function parseLooseIpv4Host(host) {
  const parts = host.split(".");
  if (parts.length < 1 || parts.length > 4) return null;
  if (!parts.every((p) => /^(0x[0-9a-f]+|0[0-7]*|\d+)$/i.test(p))) {
    return null;
  }
  const nums = parts.map(parseNonCanonicalIpv4Segment);
  if (nums.some((n) => !Number.isFinite(n) || n < 0)) return null;
  let value = 0;
  if (nums.length === 1) {
    if (nums[0] > 0xffffffff) return null;
    value = nums[0] >>> 0;
  } else if (nums.length === 2) {
    if (nums[0] > 255 || nums[1] > 0xffffff) return null;
    value = ((nums[0] << 24) | nums[1]) >>> 0;
  } else if (nums.length === 3) {
    if (nums[0] > 255 || nums[1] > 255 || nums[2] > 0xffff) return null;
    value = ((nums[0] << 24) | (nums[1] << 16) | nums[2]) >>> 0;
  } else {
    if (nums.some((n) => n > 255)) return null;
    value = ((nums[0] << 24) | (nums[1] << 16) | (nums[2] << 8) | nums[3]) >>> 0;
  }
  return [(value >>> 24) & 255, (value >>> 16) & 255, (value >>> 8) & 255, value & 255];
}

export function isBlockedPrivateOrSpecialHost(hostname) {
  const host = String(hostname || "")
    .trim()
    .toLowerCase()
    .replace(/\.+$/, "")
    .replace(/^\[|\]$/g, "");
  if (!host) return true;
  if (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host.endsWith(".internal") ||
    host === "metadata.google.internal" ||
    host === "metadata" ||
    host === "instance-data" ||
    host === "0.0.0.0" ||
    host === "::" ||
    host === "::1" ||
    host === "0:0:0:0:0:0:0:0" ||
    host === "0:0:0:0:0:0:0:1"
  ) {
    return true;
  }

  // IPv6 private / link-local / ULA / NAT64 / IPv4-mapped checks
  if (host.includes(":")) {
    if (
      host.startsWith("fe8") ||
      host.startsWith("fe9") ||
      host.startsWith("fea") ||
      host.startsWith("feb") ||
      host.startsWith("fc") ||
      host.startsWith("fd") ||
      host.startsWith("ff") ||
      host.startsWith("64:ff9b:") ||
      host.startsWith("::ffff:") ||
      host.startsWith("0:0:0:0:0:ffff:")
    ) {
      return true;
    }
    const mappedHex = /::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(host);
    if (mappedHex) {
      const hi = Number.parseInt(mappedHex[1], 16);
      const lo = Number.parseInt(mappedHex[2], 16);
      return isBlockedIpv4Octets((hi >> 8) & 255, hi & 255, (lo >> 8) & 255, lo & 255);
    }
    return false;
  }

  // Standard or non-canonical IPv4 literals (integer, hex, octal, short dotted)
  const ipv4 = parseLooseIpv4Host(host);
  if (ipv4) {
    return isBlockedIpv4Octets(ipv4[0], ipv4[1], ipv4[2], ipv4[3]);
  }
  return false;
}

export function originMatchesRules(origin, host, rules) {
  if (!Array.isArray(rules)) return false;
  const normOrigin = String(origin || "").trim().toLowerCase();
  const normHost = String(host || "").trim().toLowerCase();
  for (const rawRule of rules) {
    const rule = String(rawRule || "").trim().toLowerCase();
    if (!rule) continue;
    if (rule === normOrigin || rule === normHost) return true;
    if (rule.startsWith("*.")) {
      const base = rule.slice(2);
      if (normHost.length > base.length + 1 && normHost.endsWith(`.${base}`)) {
        return true;
      }
    }
  }
  return false;
}

export function validateNavigationUrl(rawUrl, blockedOrigins = []) {
  const trimmed = String(rawUrl || "").trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) {
    return { ok: false, code: "restricted_url", message: `Invalid navigation URL: '${trimmed}'` };
  }
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, code: "restricted_url", message: `Invalid navigation URL: '${trimmed}'` };
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return {
      ok: false,
      code: "restricted_url",
      message: `Disallowed URL scheme '${parsed.protocol}' (only public http/https allowed)`,
    };
  }
  if (parsed.username || parsed.password) {
    return {
      ok: false,
      code: "restricted_url",
      message: "Credentials embedded in navigation URL are forbidden",
    };
  }
  if (isBlockedPrivateOrSpecialHost(parsed.hostname)) {
    return {
      ok: false,
      code: "ssrf_blocked",
      message: `Navigation to private/loopback/link-local host '${parsed.hostname}' is blocked`,
    };
  }
  const origin = parsed.origin.toLowerCase();
  const host = parsed.hostname.toLowerCase();
  if (originMatchesRules(origin, host, blockedOrigins)) {
    return {
      ok: false,
      code: "origin_blocked",
      message: `Origin '${origin}' is explicitly blocked by user policy`,
    };
  }
  return { ok: true, url: parsed.toString(), origin, host };
}

export function validateLoopbackWsUrl(rawUrl) {
  let parsed;
  try {
    parsed = new URL(String(rawUrl || "").trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "ws:") return null;
  if (parsed.hostname !== "127.0.0.1") return null;
  if (parsed.pathname !== LOOPBACK_WS_PATH) return null;
  if (parsed.search || parsed.hash || parsed.username || parsed.password) return null;
  const port = Number(parsed.port);
  if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
  return `ws://127.0.0.1:${port}${LOOPBACK_WS_PATH}`;
}

export function validateRemoteWsUrl(rawUrl) {
  let parsed;
  try {
    parsed = new URL(String(rawUrl || "").trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "wss:" && parsed.protocol !== "ws:") return null;
  if (
    parsed.protocol === "ws:" &&
    parsed.hostname !== "127.0.0.1" &&
    parsed.hostname !== "localhost"
  ) {
    return null;
  }
  if (parsed.search || parsed.hash || parsed.username || parsed.password) return null;
  if (!parsed.pathname || parsed.pathname === "/") {
    parsed.pathname = SERVER_WS_PATH;
  }
  if (parsed.pathname !== SERVER_WS_PATH) return null;
  return parsed.toString();
}

export async function computeApprovalArgsHash(kind, origin, command) {
  const canonical = canonicalOrigin(origin) || String(origin || "").trim().toLowerCase();
  const cmdJson = command ? JSON.stringify(command) : "";
  return sha256Hex(`${kind}\x1f${canonical}\x1f${cmdJson}`);
}

export function validateApprovalDecision(kind, decision) {
  if (decision === "always" && SENSITIVE_APPROVAL_KINDS.has(kind)) {
    return {
      ok: false,
      error: `Decision 'always' is strictly forbidden for sensitive kind '${kind}'`,
    };
  }
  if (decision !== "once" && decision !== "always" && decision !== "deny") {
    return { ok: false, error: `Invalid approval decision '${decision}'` };
  }
  return { ok: true };
}

export function encodeWireFrameBounded(frame) {
  const encoded = JSON.stringify(frame);
  if (textEncoder.encode(encoded).length > MAX_WIRE_FRAME_BYTES) {
    throw new Error(`Wire frame exceeds ${MAX_WIRE_FRAME_BYTES} bytes`);
  }
  return encoded;
}

export function parseWireFrameBounded(raw) {
  if (typeof raw !== "string") {
    throw new Error("Wire frame must be a JSON string");
  }
  if (textEncoder.encode(raw).length > MAX_WIRE_FRAME_BYTES) {
    throw new Error(`Wire frame exceeds ${MAX_WIRE_FRAME_BYTES} bytes`);
  }
  const parsed = JSON.parse(raw);
  if (!parsed || typeof parsed !== "object" || typeof parsed.type !== "string") {
    throw new Error("Wire frame missing string 'type'");
  }
  return parsed;
}

export async function buildAuthHelloFrame({
  extensionId,
  extensionVersion = EXTENSION_VERSION,
  deviceId,
  transportMode = "local",
  sessionSecret = null,
  bearerToken = null,
  nonce,
  extraCapabilities = [],
}) {
  let auth;
  if (transportMode === "remote") {
    if (!bearerToken) {
      throw new Error("Missing Bearer token for remote relay authentication");
    }
    auth = { kind: "bearer", token: bearerToken };
  } else {
    if (!sessionSecret || !nonce) {
      throw new Error("Missing session_secret or nonce for local HMAC-SHA256 authentication");
    }
    const mac = await hmacSha256Hex(sessionSecret, `${nonce}:${extensionId}:${deviceId}`);
    auth = { kind: "hmac_sha256", mac };
  }
  const caps = Array.from(new Set([...EXTENSION_CAPABILITIES, ...extraCapabilities]));
  return {
    type: "auth_hello",
    extension_id: extensionId,
    extension_version: extensionVersion,
    device_id: deviceId,
    protocol_version: PROTOCOL_VERSION,
    capabilities: caps,
    client_kind: CLIENT_KIND,
    auth,
  };
}

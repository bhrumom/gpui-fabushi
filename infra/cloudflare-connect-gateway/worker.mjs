/**
 * Fabushi Connect & Official MCP HTTPS Gateway
 * (https://connect.ombhrum.com & https://mcp.ombhrum.com)
 *
 * Terminates HTTPS via Cloudflare edge for gpui_telegram_server (34.46.77.133:8080):
 * - Serves RFC OAuth 2.1 Client ID Metadata Document (/oauth/mcp-client.json) with zero-downtime fallback
 * - Relays HTTPS MCP OAuth callbacks (/oauth/mcp-callback) straight to desktop loopback 127.0.0.1:28417/mcp-auth
 * - Preserves HTTPS scheme across OAuth 2.1 / RFC 9728 / RFC 8414 / RFC 9207 / RFC 8707 discovery,
 *   WWW-Authenticate challenges, authorization redirects, Secure cookies, and Streamable HTTP /mcp
 *   (compensating for Cloudflare Workers overwriting X-Forwarded-Proto when fetching an HTTP origin).
 * - Proxies GitHub / Slack / Discord / Telegram OAuth broker endpoints, marketplace APIs, and health routes.
 */

import { OAUTH_UI_CLIENT_JS } from "./oauth_ui_bundle.mjs";
import { upgradeLegacyOAuthHtml } from "./oauth_ui.mjs";

export const ORIGIN_BASE = "http://133.77.46.34.bc.googleusercontent.com:8080";
export const DEFAULT_PUBLIC_HOST = "connect.ombhrum.com";
export const ALLOWED_PUBLIC_HOSTS = new Set([
  "connect.ombhrum.com",
  "mcp.ombhrum.com",
  "staging.ombhrum.com",
  "staging-mcp.ombhrum.com",
]);
const DESKTOP_LOOPBACK_CALLBACK = "http://127.0.0.1:28417/mcp-auth";

export const DEFAULT_MCP_OAUTH_SCOPES = [
  "devices:read",
  "devices:connect",
  "screen:view",
  "input:control",
  "terminal:exec",
  "files:read",
  "files:write",
  "assist:manage",
  "power:control",
  "messaging:read",
  "messaging:write",
  "chats:read",
  "miniapp:control",
  "tasks:manage",
];
export const DEFAULT_MCP_OAUTH_SCOPE_STR = DEFAULT_MCP_OAUTH_SCOPES.join(" ");

const LEGACY_MAPPED_MCP_VERSIONS = new Set([
  "2026-07-28",
  "2026-06-18",
  "2026-03-26",
  "2024-11-05",
]);
const LEGACY_FALLBACK_MCP_VERSION = "2025-11-25";

function buildCanonicalOAuthConfig(publicBase) {
  return {
    githubClientId: "Iv23liL2h8S0YhSRlDgh",
    githubAppSlug: "fabushi-ai",
    githubOauthEnabled: false,
    slackOauthEnabled: false,
    discordOauthEnabled: false,
    telegramBotUsername: null,
    mcpClientMetadataUrl: `${publicBase}/oauth/mcp-client.json`,
    publicBaseUrl: publicBase,
  };
}

function buildCanonicalCimdDocument(publicBase) {
  return {
    client_id: `${publicBase}/oauth/mcp-client.json`,
    client_name: "Fabushi",
    client_uri: publicBase,
    redirect_uris: [DESKTOP_LOOPBACK_CALLBACK, `${publicBase}/oauth/mcp-callback`],
    grant_types: ["authorization_code", "refresh_token"],
    response_types: ["code"],
    token_endpoint_auth_method: "none",
    application_type: "native",
  };
}

function parseAllowedHosts(env) {
  const raw = env && typeof env.ALLOWED_PUBLIC_HOSTS === "string" ? env.ALLOWED_PUBLIC_HOSTS : "";
  if (!raw.trim()) return ALLOWED_PUBLIC_HOSTS;
  const set = new Set();
  for (const part of raw.split(",")) {
    const h = part.trim().toLowerCase();
    if (h) set.add(h);
  }
  return set.size > 0 ? set : ALLOWED_PUBLIC_HOSTS;
}

export function resolvePublicHost(incomingUrl, env = {}) {
  const host = (incomingUrl.host || "").toLowerCase();
  const allowed = parseAllowedHosts(env);
  if (allowed.has(host)) return host;
  const fallback =
    env && typeof env.DEFAULT_PUBLIC_HOST === "string" && env.DEFAULT_PUBLIC_HOST.trim()
      ? env.DEFAULT_PUBLIC_HOST.trim().toLowerCase()
      : DEFAULT_PUBLIC_HOST;
  return fallback;
}

export function resolveOriginBase(env = {}, explicitOrigin = null) {
  if (typeof explicitOrigin === "string" && explicitOrigin.trim()) {
    return explicitOrigin.trim().replace(/\/+$/, "");
  }
  if (env && typeof env.ORIGIN_BASE === "string" && env.ORIGIN_BASE.trim()) {
    return env.ORIGIN_BASE.trim().replace(/\/+$/, "");
  }
  return ORIGIN_BASE;
}

function isSafeWorldSlug(raw) {
  if (typeof raw !== "string" || raw.length === 0 || raw.length > 128) return false;
  return /^[a-zA-Z0-9_-]+$/.test(raw);
}

function isSafeReleaseTag(tag) {
  if (typeof tag !== "string" || tag.length === 0 || tag.length > 64 || tag.includes("..")) {
    return false;
  }
  if (!/^[A-Za-z0-9._-]+$/.test(tag)) return false;
  return (
    tag.startsWith("v") ||
    tag.startsWith("V") ||
    tag.startsWith("macos-main-") ||
    /^[0-9]/.test(tag)
  );
}

function isSafeReleaseFilename(filename) {
  if (
    typeof filename !== "string" ||
    filename.length === 0 ||
    filename.length > 128 ||
    filename.includes("..") ||
    filename.includes("/") ||
    filename.includes("\\")
  ) {
    return false;
  }
  if (!/^[A-Za-z0-9._-]+$/.test(filename)) return false;
  const lower = filename.toLowerCase();
  if (
    lower.includes("browser-engine") ||
    lower.includes("browser_engine") ||
    lower.includes("opencode")
  ) {
    return false;
  }
  return (
    filename.startsWith("Fabushi-") ||
    filename.startsWith("gpui_telegram") ||
    filename.startsWith("fabushi") ||
    filename === "latest-mac.json" ||
    filename === "latest-windows.json" ||
    filename === "SHA256SUMS" ||
    filename === "SHA256SUMS-windows.txt"
  );
}

function parseSingleByteRange(rangeHeader, totalSize) {
  if (typeof rangeHeader !== "string" || !Number.isFinite(totalSize) || totalSize <= 0) {
    return null;
  }
  const m = /^bytes=(\d*)-(\d*)$/i.exec(rangeHeader.trim());
  if (!m) return null;
  const [, startStr, endStr] = m;
  if (!startStr && !endStr) return null;
  let start;
  let end;
  if (!startStr) {
    const suffixLen = Number(endStr);
    if (!Number.isFinite(suffixLen) || suffixLen <= 0) return null;
    start = Math.max(0, totalSize - suffixLen);
    end = totalSize - 1;
  } else {
    start = Number(startStr);
    end = endStr ? Math.min(Number(endStr), totalSize - 1) : totalSize - 1;
  }
  if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || start >= totalSize || end < start) {
    return "unsatisfiable";
  }
  return { offset: start, length: end - start + 1, start, end };
}

export function resolveR2AssetRoute(pathname) {
  if (pathname === "/api/v1/fabushi/worlds/manifest") {
    return {
      key: "market_worlds/manifest.json",
      contentType: "application/json; charset=utf-8",
      cacheControl: "public, max-age=300",
      isWorldAsset: true,
    };
  }
  if (pathname.startsWith("/api/v1/fabushi/worlds/")) {
    const rawSlug = pathname.slice("/api/v1/fabushi/worlds/".length);
    if (!rawSlug || rawSlug.includes("/")) return null;
    const slug = rawSlug.endsWith(".fworld") ? rawSlug.slice(0, -7) : rawSlug;
    if (!isSafeWorldSlug(slug)) return null;
    return {
      key: `market_worlds/${slug}.fworld`,
      contentType: "application/octet-stream",
      cacheControl: "public, max-age=31536000, immutable",
      isWorldAsset: true,
    };
  }
  if (pathname === "/api/v1/updates/latest-mac.json") {
    return {
      key: "updates/latest-mac.json",
      contentType: "application/json; charset=utf-8",
      cacheControl: "public, max-age=60",
      isWorldAsset: false,
    };
  }
  if (pathname.startsWith("/api/v1/updates/assets/")) {
    const rest = pathname.slice("/api/v1/updates/assets/".length);
    const parts = rest.split("/");
    if (parts.length !== 2) return null;
    const [tag, filename] = parts;
    if (!isSafeReleaseTag(tag) || !isSafeReleaseFilename(filename)) return null;
    const contentType = filename.endsWith(".json")
      ? "application/json; charset=utf-8"
      : filename.endsWith(".txt") || filename === "SHA256SUMS"
        ? "text/plain; charset=utf-8"
        : "application/octet-stream";
    return {
      key: `updates/assets/${tag}/${filename}`,
      contentType,
      cacheControl: "public, max-age=86400",
      isWorldAsset: false,
    };
  }
  return null;
}

function etagMatchesHeader(ifNoneMatch, etag) {
  if (!ifNoneMatch || !etag) return false;
  return ifNoneMatch.split(",").some((cand) => {
    const clean = cand.trim().replace(/^W\//i, "").trim();
    return clean === "*" || clean === etag;
  });
}

async function tryServeFromR2(request, pathname, bucket) {
  if (!bucket || (request.method !== "GET" && request.method !== "HEAD")) {
    return null;
  }
  const route = resolveR2AssetRoute(pathname);
  if (!route) return null;

  const rangeHeader = request.headers.get("range");
  let obj = null;
  let byteRange = null;

  if (request.method === "HEAD") {
    obj = typeof bucket.head === "function" ? await bucket.head(route.key) : await bucket.get(route.key);
  } else if (rangeHeader) {
    const meta = typeof bucket.head === "function" ? await bucket.head(route.key) : null;
    if (!meta) {
      obj = await bucket.get(route.key);
    } else {
      const parsedRange = parseSingleByteRange(rangeHeader, meta.size);
      if (parsedRange === "unsatisfiable") {
        return new Response(null, {
          status: 416,
          headers: corsHeaders({
            "content-range": `bytes */${meta.size}`,
            "accept-ranges": "bytes",
            "x-fabushi-edge-cache": "r2",
          }),
        });
      }
      if (parsedRange) {
        byteRange = parsedRange;
        obj = await bucket.get(route.key, {
          range: { offset: parsedRange.offset, length: parsedRange.length },
        });
      } else {
        obj = await bucket.get(route.key);
      }
    }
  } else {
    obj = await bucket.get(route.key);
  }

  if (!obj) return null;

  const rawEtag = obj.httpEtag || (obj.etag ? `"${obj.etag.replace(/^"+|"+$/g, "")}"` : "");
  const headers = new Headers(
    corsHeaders({
      "content-type": (obj.httpMetadata && obj.httpMetadata.contentType) || route.contentType,
      "cache-control": route.cacheControl,
      "accept-ranges": "bytes",
      "x-content-type-options": "nosniff",
      "x-fabushi-edge-cache": "r2",
    }),
  );
  if (rawEtag) headers.set("etag", rawEtag);
  const sha256 = obj.customMetadata && obj.customMetadata.sha256;
  if (route.isWorldAsset && sha256) {
    headers.set("x-fabushi-fworld-sha256", sha256);
    headers.set("access-control-expose-headers", mergeExposeHeaders("ETag,x-fabushi-fworld-sha256"));
  }

  if (rawEtag && etagMatchesHeader(request.headers.get("if-none-match"), rawEtag)) {
    return new Response(null, { status: 304, headers });
  }

  if (request.method === "HEAD") {
    if (Number.isFinite(obj.size)) headers.set("content-length", String(obj.size));
    return new Response(null, { status: 200, headers });
  }

  if (byteRange && Number.isFinite(obj.size)) {
    headers.set("content-range", `bytes ${byteRange.start}-${byteRange.end}/${obj.size}`);
    headers.set("content-length", String(byteRange.length));
    return new Response(obj.body, { status: 206, headers });
  }

  if (Number.isFinite(obj.size)) headers.set("content-length", String(obj.size));
  return new Response(obj.body, { status: 200, headers });
}

export function isExpectedPublicResource(raw, publicBase) {
  if (typeof raw !== "string") return false;
  const norm = raw.trim().replace(/\/+$/, "");
  if (!norm) return false;
  return norm === publicBase || norm === `${publicBase}/mcp`;
}

export function upgradeHttpOriginRefs(text, publicHost) {
  if (typeof text !== "string" || !text) return text;
  const insecureBase = `http://${publicHost}`;
  const publicBase = `https://${publicHost}`;
  return text.split(insecureBase).join(publicBase);
}

export function appendIssParam(location, issuer) {
  if (!location || !issuer) return location;
  try {
    const parsed = new URL(location);
    if (!parsed.searchParams.has("iss")) {
      parsed.searchParams.set("iss", issuer);
    }
    return parsed.toString();
  } catch {
    return location;
  }
}

export function decodeBasicAuth(authHeader) {
  if (!authHeader || !/^Basic\s+/i.test(authHeader)) return null;
  const encoded = authHeader.replace(/^Basic\s+/i, "").trim();
  if (!encoded) return null;
  try {
    const decoded = atob(encoded);
    const sep = decoded.indexOf(":");
    if (sep < 0) return null;
    const rawId = decoded.slice(0, sep);
    const rawSecret = decoded.slice(sep + 1);
    const safeDecode = (s) => {
      try {
        return decodeURIComponent(s.replace(/\+/g, "%20"));
      } catch {
        return s;
      }
    };
    return {
      clientId: safeDecode(rawId),
      clientSecret: safeDecode(rawSecret),
    };
  } catch {
    return null;
  }
}

const REQUIRED_CORS_EXPOSE_HEADERS = [
  "Mcp-Protocol-Version",
  "Mcp-Session-Id",
  "WWW-Authenticate",
  "Atproto-Repo-Rev",
  "Atproto-Content-Labelers",
  "DPoP-Nonce",
  "RateLimit-Limit",
  "RateLimit-Remaining",
  "RateLimit-Reset",
];

function mergeExposeHeaders(existingRaw) {
  const merged = [];
  const seen = new Set();
  const pushToken = (raw) => {
    const token = raw.trim();
    if (!token) return;
    const lower = token.toLowerCase();
    if (!seen.has(lower)) {
      seen.add(lower);
      merged.push(token);
    }
  };
  if (typeof existingRaw === "string" && existingRaw.trim()) {
    for (const part of existingRaw.split(",")) {
      pushToken(part);
    }
  }
  for (const required of REQUIRED_CORS_EXPOSE_HEADERS) {
    pushToken(required);
  }
  return merged.join(",");
}

function corsHeaders(extra = {}) {
  return {
    "access-control-allow-origin": "*",
    "access-control-allow-methods": "GET,POST,PUT,PATCH,DELETE,HEAD,OPTIONS",
    "access-control-allow-headers":
      "Authorization,Content-Type,Accept,Mcp-Protocol-Version,Mcp-Session-Id,Last-Event-ID,X-Requested-With,Atproto-Proxy,Atproto-Accept-Labelers,DPoP,X-Community-Actor-Id",
    "access-control-expose-headers": REQUIRED_CORS_EXPOSE_HEADERS.join(","),
    ...extra,
  };
}

function hardenSetCookies(upstreamHeaders, respHeaders) {
  const rawCookies =
    typeof upstreamHeaders.getSetCookie === "function"
      ? upstreamHeaders.getSetCookie()
      : upstreamHeaders.has("set-cookie")
        ? [upstreamHeaders.get("set-cookie")]
        : [];
  if (rawCookies.length === 0) return;
  respHeaders.delete("set-cookie");
  for (const cookie of rawCookies) {
    if (!cookie) continue;
    const hasSecure = /(?:^|;\s*)secure(?:\s*;|$)/i.test(cookie);
    respHeaders.append("set-cookie", hasSecure ? cookie : `${cookie}; Secure`);
  }
}

function buildForwardHeaders(requestHeaders, publicHost) {
  const fwdHeaders = new Headers(requestHeaders);
  fwdHeaders.set("x-forwarded-proto", "https");
  fwdHeaders.set("x-fabushi-forwarded-proto", "https");
  fwdHeaders.set("x-forwarded-host", publicHost);
  fwdHeaders.delete("cf-connecting-ip");
  fwdHeaders.delete("cf-ipcountry");
  fwdHeaders.delete("cf-ray");
  fwdHeaders.delete("cf-visitor");
  return fwdHeaders;
}

function buildBaseResponseHeaders(upstreamHeaders, publicHost, { hardenCookies = false } = {}) {
  const respHeaders = new Headers(upstreamHeaders);
  if (!respHeaders.has("access-control-allow-origin")) {
    respHeaders.set("access-control-allow-origin", "*");
  }
  const existingExpose = respHeaders.get("access-control-expose-headers") || "";
  respHeaders.set("access-control-expose-headers", mergeExposeHeaders(existingExpose));
  const wwwAuth = respHeaders.get("www-authenticate");
  if (wwwAuth) {
    respHeaders.set("www-authenticate", upgradeHttpOriginRefs(wwwAuth, publicHost));
  }
  if (hardenCookies) {
    hardenSetCookies(upstreamHeaders, respHeaders);
  }
  return respHeaders;
}

function unauthorizedMcpResponse(publicBase, rpcId = null) {
  return new Response(
    JSON.stringify({
      jsonrpc: "2.0",
      id: rpcId,
      error: {
        code: -32001,
        message: "Missing or malformed Bearer token",
      },
    }),
    {
      status: 401,
      headers: corsHeaders({
        "content-type": "application/json; charset=utf-8",
        "cache-control": "no-store",
        "www-authenticate": `Bearer resource_metadata="${publicBase}/.well-known/oauth-protected-resource", scope="${DEFAULT_MCP_OAUTH_SCOPE_STR}"`,
      }),
    },
  );
}

function createBackendFetcher(baseFetchImpl, env) {
  if (
    env &&
    env.BACKEND_MODE === "container" &&
    env.FABUSHI_BACKEND &&
    typeof env.FABUSHI_BACKEND.getByName === "function"
  ) {
    const instanceName =
      typeof env.BACKEND_INSTANCE_NAME === "string" && env.BACKEND_INSTANCE_NAME.trim()
        ? env.BACKEND_INSTANCE_NAME.trim()
        : "primary";
    const stub = env.FABUSHI_BACKEND.getByName(instanceName);
    return (targetUrl, init = {}) => stub.fetch(new Request(targetUrl, init));
  }
  return baseFetchImpl;
}

export async function handleRequest(
  request,
  fetchImpl = fetch,
  originBaseOverride = null,
  env = {},
) {
  const incomingUrl = new URL(request.url);
  const { pathname, search } = incomingUrl;
  const publicHost = resolvePublicHost(incomingUrl, env);
  const publicBase = `https://${publicHost}`;
  const originBase = resolveOriginBase(env, originBaseOverride);
  const backendMode =
    env && env.BACKEND_MODE === "container" && env.FABUSHI_BACKEND ? "container" : "origin";
  const upstreamFetch = createBackendFetcher(fetchImpl, env);

  if (request.method === "OPTIONS") {
    return new Response(null, { status: 204, headers: corsHeaders() });
  }

  // Zero-dependency edge health diagnostic (never leaks secrets or raw origin URLs).
  if (pathname === "/_edge/health" && (request.method === "GET" || request.method === "HEAD")) {
    const body = JSON.stringify({
      ok: true,
      service: "fabushi-connect-gateway",
      env: (env && env.DEPLOY_ENV) || "production",
      publicHost,
      backendMode,
      r2AssetsBound: Boolean(env && env.ASSETS_R2),
    });
    return new Response(request.method === "HEAD" ? null : body, {
      status: 200,
      headers: corsHeaders({
        "content-type": "application/json; charset=utf-8",
        "cache-control": "no-store",
      }),
    });
  }

  // Zero-egress Cloudflare R2 edge offload for compiled .fworld bundles and desktop release updates.
  // Transparently falls back to origin on cache/object miss.
  if (env && env.ASSETS_R2) {
    const r2Resp = await tryServeFromR2(request, pathname, env.ASSETS_R2);
    if (r2Resp) {
      return r2Resp;
    }
  }

  // Transparent WebSocket 101 Switching Protocols passthrough for Jetstream (/subscribe),
  // ATProto firehose (/xrpc/com.atproto.sync.subscribeRepos), Ozone labels
  // (/xrpc/com.atproto.label.subscribeLabels), /api/v1/ws, and /api/v1/tailnet/derp.
  // Must return upstreamFetch(...) directly without re-wrapping in new Response(...).
  const isWebSocketUpgrade =
    (request.headers.get("upgrade") || "").toLowerCase() === "websocket";
  if (isWebSocketUpgrade) {
    const fwdHeaders = buildForwardHeaders(request.headers, publicHost);
    return upstreamFetch(`${originBase}${pathname}${search}`, {
      method: request.method,
      headers: fwdHeaders,
      redirect: "manual",
    });
  }

  // Direct HTTPS -> desktop loopback relay so MCP OAuth callbacks complete even during VM restarts.
  if (pathname === "/oauth/mcp-callback" && request.method === "GET") {
    if (search && search.length > 1) {
      return new Response(null, {
        status: 307,
        headers: {
          location: `${DESKTOP_LOOPBACK_CALLBACK}${search}`,
          "cache-control": "no-store",
        },
      });
    }
    return new Response(
      `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><title>Fabushi OAuth</title></head><body style="background:#0b0d12;color:#f3f4f6;font-family:-apple-system,sans-serif;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0"><div style="text-align:center;padding:32px;border-radius:16px;background:#141821;border:1px solid #262c3a"><h2>授权已返回</h2><p style="color:#9ca3af">如果桌面客户端未自动接管，请返回 Fabushi 继续操作。</p></div></body></html>`,
      {
        status: 200,
        headers: {
          "content-type": "text/html; charset=utf-8",
          "cache-control": "no-store",
        },
      },
    );
  }

  // Self-contained Split-Key V2 Argon2id + QR SVG + Desktop OAuth UI script (zero external CDN).
  if (
    pathname === "/oauth/assets/oauth-ui.js" &&
    (request.method === "GET" || request.method === "HEAD")
  ) {
    return new Response(request.method === "HEAD" ? null : OAUTH_UI_CLIENT_JS, {
      status: 200,
      headers: {
        "content-type": "application/javascript; charset=utf-8",
        "cache-control": "public, max-age=3600",
        "x-content-type-options": "nosniff",
      },
    });
  }

  // Serve OAuth 2.1 CIMD document via upstream when available, falling back to canonical JSON.
  if (pathname === "/oauth/mcp-client.json" && request.method === "GET") {
    try {
      const upstreamResp = await upstreamFetch(`${originBase}/oauth/mcp-client.json`, {
        headers: {
          "x-forwarded-proto": "https",
          "x-fabushi-forwarded-proto": "https",
          "x-forwarded-host": publicHost,
        },
        redirect: "manual",
      });
      if (upstreamResp.ok) {
        const text = upgradeHttpOriginRefs(await upstreamResp.text(), publicHost);
        return new Response(text, {
          status: 200,
          headers: corsHeaders({
            "content-type": "application/json; charset=utf-8",
            "cache-control": "public, max-age=3600",
          }),
        });
      }
    } catch (_) {
      // Fall through to canonical CIMD document.
    }
    return new Response(JSON.stringify(buildCanonicalCimdDocument(publicBase), null, 2), {
      status: 200,
      headers: corsHeaders({
        "content-type": "application/json; charset=utf-8",
        "cache-control": "public, max-age=3600",
      }),
    });
  }

  // RFC 9728 Protected Resource Metadata (root and /mcp suffix).
  if (
    request.method === "GET" &&
    (pathname === "/.well-known/oauth-protected-resource" ||
      pathname === "/.well-known/oauth-protected-resource/mcp")
  ) {
    const upstream = await upstreamFetch(`${originBase}${pathname}`, {
      method: "GET",
      headers: buildForwardHeaders(request.headers, publicHost),
      redirect: "manual",
    });
    const text = upgradeHttpOriginRefs(await upstream.text(), publicHost);
    let bodyText = text;
    if (upstream.ok) {
      try {
        const meta = JSON.parse(text);
        meta.resource = `${publicBase}/mcp`;
        meta.authorization_servers = [publicBase];
        meta.resource_documentation = `${publicBase}/.well-known/oauth-authorization-server`;
        bodyText = JSON.stringify(meta);
      } catch (_) {
        // Keep upgraded raw text if non-JSON.
      }
    }
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    respHeaders.delete("content-length");
    respHeaders.set("content-type", "application/json; charset=utf-8");
    respHeaders.set("cache-control", "no-store");
    return new Response(bodyText, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // RFC 8414 Authorization Server Metadata & OpenID Connect Discovery (root and /mcp path-inserted).
  if (
    request.method === "GET" &&
    (pathname === "/.well-known/oauth-authorization-server" ||
      pathname === "/.well-known/oauth-authorization-server/mcp" ||
      pathname === "/.well-known/openid-configuration" ||
      pathname === "/.well-known/openid-configuration/mcp")
  ) {
    const upstreamPath = pathname.endsWith("/mcp") ? pathname.slice(0, -4) : pathname;
    const upstream = await upstreamFetch(`${originBase}${upstreamPath}`, {
      method: "GET",
      headers: buildForwardHeaders(request.headers, publicHost),
      redirect: "manual",
    });
    const text = upgradeHttpOriginRefs(await upstream.text(), publicHost);
    let bodyText = text;
    if (upstream.ok) {
      try {
        const meta = JSON.parse(text);
        meta.issuer = publicBase;
        meta.authorization_endpoint = `${publicBase}/oauth/authorize`;
        meta.token_endpoint = `${publicBase}/oauth/token`;
        meta.registration_endpoint = `${publicBase}/oauth/register`;
        meta.revocation_endpoint = `${publicBase}/oauth/revoke`;
        meta.authorization_response_iss_parameter_supported = true;
        if (
          Array.isArray(meta.token_endpoint_auth_methods_supported) &&
          !meta.token_endpoint_auth_methods_supported.includes("client_secret_basic")
        ) {
          meta.token_endpoint_auth_methods_supported.push("client_secret_basic");
        }
        bodyText = JSON.stringify(meta);
      } catch (_) {
        // Keep upgraded raw text if non-JSON.
      }
    }
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    respHeaders.delete("content-length");
    respHeaders.set("content-type", "application/json; charset=utf-8");
    respHeaders.set("cache-control", "no-store");
    return new Response(bodyText, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // ATProto & Ozone discovery documents: upgrade http://<publicHost> refs to https://<publicHost>
  // while preserving JSON content-type and CORS headers (MCP OAuth discovery stays untouched above).
  if (
    request.method === "GET" &&
    (pathname === "/.well-known/did.json" || pathname === "/.well-known/ozone-metadata.json")
  ) {
    const upstream = await upstreamFetch(`${originBase}${pathname}${search}`, {
      method: "GET",
      headers: buildForwardHeaders(request.headers, publicHost),
      redirect: "manual",
    });
    const bodyText = upgradeHttpOriginRefs(await upstream.text(), publicHost);
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    respHeaders.delete("content-length");
    const ct = (respHeaders.get("content-type") || "").toLowerCase();
    if (upstream.ok && !ct.includes("application/json")) {
      respHeaders.set("content-type", "application/json; charset=utf-8");
    }
    return new Response(bodyText, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // RFC 7591 Dynamic Client Registration (transparent client_secret_basic fallback for legacy origins).
  if (pathname === "/oauth/register" && request.method === "POST") {
    const rawBody = await request.text();
    let parsed = null;
    try {
      parsed = JSON.parse(rawBody);
    } catch (_) {
      parsed = null;
    }
    const requestedBasic = parsed && parsed.token_endpoint_auth_method === "client_secret_basic";

    const fwdHeaders = buildForwardHeaders(request.headers, publicHost);
    fwdHeaders.delete("content-length");
    let upstream = await upstreamFetch(`${originBase}${pathname}${search}`, {
      method: "POST",
      headers: fwdHeaders,
      body: rawBody,
      redirect: "manual",
    });
    let respText = await upstream.text();
    if (requestedBasic && upstream.status === 400 && respText.includes("invalid_client_metadata")) {
      const patchedReq = JSON.stringify({
        ...parsed,
        token_endpoint_auth_method: "client_secret_post",
      });
      const retryHeaders = buildForwardHeaders(request.headers, publicHost);
      retryHeaders.delete("content-length");
      retryHeaders.set("content-type", "application/json");
      upstream = await upstreamFetch(`${originBase}${pathname}${search}`, {
        method: "POST",
        headers: retryHeaders,
        body: patchedReq,
        redirect: "manual",
      });
      respText = await upstream.text();
      if (upstream.ok) {
        try {
          const respJson = JSON.parse(respText);
          respJson.token_endpoint_auth_method = "client_secret_basic";
          respText = JSON.stringify(respJson);
        } catch (_) {
          // Leave raw text intact.
        }
      }
    }
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    respHeaders.delete("content-length");
    return new Response(respText, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // OAuth 2.1 Authorization UI & Redirect (RFC 8707 resource validation + RFC 9207 iss + Secure cookies).
  if (pathname === "/oauth/authorize" && request.method === "GET") {
    const forwardParams = new URLSearchParams(incomingUrl.searchParams);
    const resParam = forwardParams.get("resource");
    // Strictly validate against the HTTPS public resource; only strip when valid so legacy HTTP-origin
    // backends bind to their matching local resource instead of rejecting https:// vs http://.
    // Invalid resource targets are forwarded untouched so upstream rejects with invalid_target.
    if (resParam && isExpectedPublicResource(resParam, publicBase)) {
      forwardParams.delete("resource");
    }
    const qs = forwardParams.toString();
    const targetUrl = `${originBase}${pathname}${qs ? `?${qs}` : ""}`;
    const upstream = await upstreamFetch(targetUrl, {
      method: "GET",
      headers: buildForwardHeaders(request.headers, publicHost),
      redirect: "manual",
    });
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost, {
      hardenCookies: true,
    });
    if (upstream.status >= 300 && upstream.status < 400) {
      const loc = respHeaders.get("location");
      if (loc) {
        respHeaders.set("location", appendIssParam(loc, publicBase));
      }
      return new Response(upstream.body, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: respHeaders,
      });
    }
    const ct = (respHeaders.get("content-type") || "").toLowerCase();
    if (ct.includes("text/html")) {
      const html = upgradeLegacyOAuthHtml(await upstream.text(), publicHost);
      respHeaders.delete("content-length");
      return new Response(html, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: respHeaders,
      });
    }
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // OAuth Login, QR Poll & Consent Approval (Secure cookies + RFC 9207 iss on approve/deny redirects).
  if (
    pathname === "/oauth/authorize/login" ||
    pathname === "/oauth/authorize/qr-poll" ||
    pathname === "/oauth/authorize/approve"
  ) {
    const fwdHeaders = buildForwardHeaders(request.headers, publicHost);
    const init = {
      method: request.method,
      headers: fwdHeaders,
      redirect: "manual",
    };
    if (request.method !== "GET" && request.method !== "HEAD") {
      init.body = request.body;
    }
    const upstream = await upstreamFetch(`${originBase}${pathname}${search}`, init);
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost, {
      hardenCookies: true,
    });
    if (pathname === "/oauth/authorize/approve" && upstream.status >= 300 && upstream.status < 400) {
      const loc = respHeaders.get("location");
      if (loc) {
        respHeaders.set("location", appendIssParam(loc, publicBase));
      }
      return new Response(upstream.body, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: respHeaders,
      });
    }
    const ct = (respHeaders.get("content-type") || "").toLowerCase();
    if (ct.includes("text/html")) {
      const html = upgradeLegacyOAuthHtml(await upstream.text(), publicHost);
      respHeaders.delete("content-length");
      return new Response(html, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: respHeaders,
      });
    }
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // OAuth 2.1 Token Endpoint (RFC 8707 resource validation + client_secret_basic normalization).
  if (pathname === "/oauth/token" && request.method === "POST") {
    const rawBody = await request.text();
    const ct = (request.headers.get("content-type") || "").toLowerCase();
    const isJson = ct.includes("application/json") || rawBody.trimStart().startsWith("{");
    const basicCreds = decodeBasicAuth(request.headers.get("authorization"));
    const fwdHeaders = buildForwardHeaders(request.headers, publicHost);
    let forwardBody = rawBody;
    let modified = false;

    if (isJson) {
      try {
        const obj = JSON.parse(rawBody);
        if (obj && typeof obj === "object" && !Array.isArray(obj)) {
          if (basicCreds) {
            if (!obj.client_id && basicCreds.clientId) {
              obj.client_id = basicCreds.clientId;
              modified = true;
            }
            if (!obj.client_secret && basicCreds.clientSecret) {
              obj.client_secret = basicCreds.clientSecret;
              modified = true;
            }
            fwdHeaders.delete("authorization");
          }
          if (
            typeof obj.resource === "string" &&
            isExpectedPublicResource(obj.resource, publicBase)
          ) {
            delete obj.resource;
            modified = true;
          }
          if (modified) {
            forwardBody = JSON.stringify(obj);
          }
        }
      } catch (_) {
        // Forward raw JSON on parse error so upstream returns standard error.
      }
    } else {
      const form = new URLSearchParams(rawBody);
      if (basicCreds) {
        if (!form.get("client_id") && basicCreds.clientId) {
          form.set("client_id", basicCreds.clientId);
          modified = true;
        }
        if (!form.get("client_secret") && basicCreds.clientSecret) {
          form.set("client_secret", basicCreds.clientSecret);
          modified = true;
        }
        fwdHeaders.delete("authorization");
      }
      const resParam = form.get("resource");
      if (resParam && isExpectedPublicResource(resParam, publicBase)) {
        form.delete("resource");
        modified = true;
      }
      if (modified) {
        forwardBody = form.toString();
      }
    }

    fwdHeaders.delete("content-length");
    const upstream = await upstreamFetch(`${originBase}${pathname}${search}`, {
      method: "POST",
      headers: fwdHeaders,
      body: forwardBody,
      redirect: "manual",
    });
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // Streamable HTTP /mcp endpoint:
  // - Return 401 + HTTPS RFC 9728 challenge even on empty-body unauthenticated POST probes
  // - Normalize newer/older MCP-Protocol-Version headers for legacy HTTP-origin compatibility
  // - Stream SSE / JSON-RPC responses transparently without buffering
  if (pathname === "/mcp") {
    const authHeader = (request.headers.get("authorization") || "").trim();
    const hasBearer = /^Bearer\s+\S+/i.test(authHeader);
    if ((request.method === "POST" || request.method === "GET") && !hasBearer) {
      let rpcId = null;
      if (request.method === "POST") {
        try {
          const text = await request.text();
          if (text && text.trim()) {
            const parsed = JSON.parse(text);
            if (parsed && typeof parsed === "object" && "id" in parsed) {
              rpcId = parsed.id;
            }
          }
        } catch (_) {
          rpcId = null;
        }
      }
      return unauthorizedMcpResponse(publicBase, rpcId);
    }

    const fwdHeaders = buildForwardHeaders(request.headers, publicHost);
    const protoVer = (fwdHeaders.get("mcp-protocol-version") || "").trim();
    if (protoVer && LEGACY_MAPPED_MCP_VERSIONS.has(protoVer)) {
      fwdHeaders.set("mcp-protocol-version", LEGACY_FALLBACK_MCP_VERSION);
    }
    const init = {
      method: request.method,
      headers: fwdHeaders,
      redirect: "manual",
    };
    if (request.method !== "GET" && request.method !== "HEAD") {
      init.body = request.body;
    }
    const upstream = await upstreamFetch(`${originBase}${pathname}${search}`, init);
    const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  }

  // Forward all remaining API, OAuth broker, and health routes transparently to gpui_telegram_server.
  const targetUrl = `${originBase}${pathname}${search}`;
  const fwdHeaders = buildForwardHeaders(request.headers, publicHost);

  const init = {
    method: request.method,
    headers: fwdHeaders,
    redirect: "manual",
  };
  if (request.method !== "GET" && request.method !== "HEAD") {
    init.body = request.body;
  }

  const upstream = await upstreamFetch(targetUrl, init);
  if (
    pathname === "/api/v1/marketplace/oauth/config" &&
    request.method === "GET" &&
    upstream.status === 404
  ) {
    return new Response(JSON.stringify(buildCanonicalOAuthConfig(publicBase)), {
      status: 200,
      headers: corsHeaders({
        "content-type": "application/json; charset=utf-8",
        "cache-control": "no-store",
      }),
    });
  }
  const respHeaders = buildBaseResponseHeaders(upstream.headers, publicHost);
  return new Response(upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers: respHeaders,
  });
}

export default {
  async fetch(request, env) {
    return handleRequest(request, fetch, null, env);
  },
};

/**
 * Fabushi Connect HTTPS Gateway (https://connect.ombhrum.com)
 *
 * Terminates HTTPS via Cloudflare edge for gpui_telegram_server (34.46.77.133:8080):
 * - Serves RFC OAuth 2.1 Client ID Metadata Document (/oauth/mcp-client.json) with zero-downtime fallback
 * - Relays HTTPS MCP OAuth callbacks (/oauth/mcp-callback) straight to desktop loopback 127.0.0.1:28417/mcp-auth
 * - Proxies Slack / Discord / Telegram OAuth broker endpoints, marketplace APIs, and health routes
 *   with X-Forwarded-Proto=https & X-Forwarded-Host=connect.ombhrum.com and manual redirect preservation.
 */

const ORIGIN_BASE = "http://133.77.46.34.bc.googleusercontent.com:8080";
const PUBLIC_HOST = "connect.ombhrum.com";
const PUBLIC_BASE = `https://${PUBLIC_HOST}`;
const DESKTOP_LOOPBACK_CALLBACK = "http://127.0.0.1:28417/mcp-auth";

const CANONICAL_OAUTH_CONFIG = {
  githubClientId: "Iv23liL2h8S0YhSRlDgh",
  githubAppSlug: "fabushi-ai",
  slackOauthEnabled: false,
  discordOauthEnabled: false,
  telegramBotUsername: null,
  mcpClientMetadataUrl: `${PUBLIC_BASE}/oauth/mcp-client.json`,
  publicBaseUrl: PUBLIC_BASE,
};

const CANONICAL_CIMD_DOCUMENT = {
  client_id: `${PUBLIC_BASE}/oauth/mcp-client.json`,
  client_name: "Fabushi",
  client_uri: PUBLIC_BASE,
  redirect_uris: [DESKTOP_LOOPBACK_CALLBACK, `${PUBLIC_BASE}/oauth/mcp-callback`],
  grant_types: ["authorization_code", "refresh_token"],
  response_types: ["code"],
  token_endpoint_auth_method: "none",
  application_type: "native",
};

function corsHeaders(extra = {}) {
  return {
    "access-control-allow-origin": "*",
    "access-control-allow-methods": "GET,POST,PUT,PATCH,DELETE,OPTIONS",
    "access-control-allow-headers":
      "Authorization,Content-Type,Accept,Mcp-Protocol-Version,Mcp-Session-Id,X-Requested-With",
    "access-control-expose-headers": "Mcp-Protocol-Version,Mcp-Session-Id,WWW-Authenticate",
    ...extra,
  };
}

export default {
  async fetch(request) {
    const incomingUrl = new URL(request.url);
    const { pathname, search } = incomingUrl;

    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: corsHeaders() });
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

    // Serve OAuth 2.1 CIMD document via upstream when available, falling back to canonical JSON.
    if (pathname === "/oauth/mcp-client.json" && request.method === "GET") {
      try {
        const upstreamResp = await fetch(`${ORIGIN_BASE}/oauth/mcp-client.json`, {
          headers: {
            "x-forwarded-proto": "https",
            "x-forwarded-host": PUBLIC_HOST,
          },
          redirect: "manual",
        });
        if (upstreamResp.ok) {
          const text = await upstreamResp.text();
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
      return new Response(JSON.stringify(CANONICAL_CIMD_DOCUMENT, null, 2), {
        status: 200,
        headers: corsHeaders({
          "content-type": "application/json; charset=utf-8",
          "cache-control": "public, max-age=3600",
        }),
      });
    }

    // Forward all API, OAuth callback, and health routes transparently to gpui_telegram_server.
    const targetUrl = `${ORIGIN_BASE}${pathname}${search}`;
    const fwdHeaders = new Headers(request.headers);
    fwdHeaders.set("x-forwarded-proto", "https");
    fwdHeaders.set("x-forwarded-host", PUBLIC_HOST);
    fwdHeaders.delete("cf-connecting-ip");
    fwdHeaders.delete("cf-ipcountry");
    fwdHeaders.delete("cf-ray");
    fwdHeaders.delete("cf-visitor");

    const init = {
      method: request.method,
      headers: fwdHeaders,
      redirect: "manual",
    };
    if (request.method !== "GET" && request.method !== "HEAD") {
      init.body = request.body;
    }

    const upstream = await fetch(targetUrl, init);
    if (
      pathname === "/api/v1/marketplace/oauth/config" &&
      request.method === "GET" &&
      upstream.status === 404
    ) {
      return new Response(JSON.stringify(CANONICAL_OAUTH_CONFIG), {
        status: 200,
        headers: corsHeaders({
          "content-type": "application/json; charset=utf-8",
          "cache-control": "no-store",
        }),
      });
    }
    const respHeaders = new Headers(upstream.headers);
    if (!respHeaders.has("access-control-allow-origin")) {
      respHeaders.set("access-control-allow-origin", "*");
    }
    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: respHeaders,
    });
  },
};

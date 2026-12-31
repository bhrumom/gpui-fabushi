import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  handleRequest,
  isExpectedPublicResource,
  appendIssParam,
  decodeBasicAuth,
  upgradeHttpOriginRefs,
} from "./worker.mjs";
import {
  deriveSplitKeyVerifierB64,
  encodeQrMatrix,
  renderQrSvg,
  buildOAuthClientBrowserScript,
} from "./oauth_client_script.mjs";
import {
  extractLegacyLoginContext,
  upgradeLegacyOAuthHtml,
} from "./oauth_ui.mjs";

function makeLegacyHttpOriginMock() {
  const calls = [];
  const mockFetch = async (url, init = {}) => {
    const parsed = new URL(url);
    const headers = new Headers(init.headers || {});
    // Simulate Cloudflare Workers overwriting X-Forwarded-Proto -> http on HTTP origin fetches.
    const host = headers.get("x-forwarded-host") || "connect.ombhrum.com";
    const base = `http://${host}`;
    const bodyText =
      typeof init.body === "string"
        ? init.body
        : init.body
          ? await new Response(init.body).text()
          : "";
    calls.push({ url: parsed.toString(), method: init.method || "GET", headers, body: bodyText });

    if (
      parsed.pathname === "/.well-known/oauth-protected-resource" ||
      parsed.pathname === "/.well-known/oauth-protected-resource/mcp"
    ) {
      return new Response(
        JSON.stringify({
          resource: `${base}/mcp`,
          authorization_servers: [base],
          bearer_methods_supported: ["header"],
          scopes_supported: ["devices:read", "devices:connect"],
          resource_name: "Fabushi Official MCP Server",
          resource_documentation: `${base}/.well-known/oauth-authorization-server`,
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }

    if (
      parsed.pathname === "/.well-known/oauth-authorization-server" ||
      parsed.pathname === "/.well-known/openid-configuration"
    ) {
      return new Response(
        JSON.stringify({
          issuer: base,
          authorization_endpoint: `${base}/oauth/authorize`,
          token_endpoint: `${base}/oauth/token`,
          registration_endpoint: `${base}/oauth/register`,
          revocation_endpoint: `${base}/oauth/revoke`,
          code_challenge_methods_supported: ["S256"],
          client_id_metadata_document_supported: true,
          token_endpoint_auth_methods_supported: ["none", "client_secret_post"],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }

    if (parsed.pathname === "/oauth/register" && init.method === "POST") {
      const reqJson = JSON.parse(bodyText);
      if (reqJson.token_endpoint_auth_method === "client_secret_basic") {
        return new Response(
          JSON.stringify({
            error: "invalid_client_metadata",
            error_description: "token_endpoint_auth_method must be 'none' or 'client_secret_post'",
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({
          client_id: "fbmcp_cli_test123",
          client_secret:
            reqJson.token_endpoint_auth_method === "client_secret_post"
              ? "fbmcp_cs_secret"
              : undefined,
          token_endpoint_auth_method: reqJson.token_endpoint_auth_method || "none",
          redirect_uris: reqJson.redirect_uris,
        }),
        { status: 201, headers: { "content-type": "application/json" } },
      );
    }

    if (parsed.pathname === "/oauth/authorize") {
      const resource = parsed.searchParams.get("resource");
      if (resource && resource !== `${base}/mcp` && resource !== base) {
        const redir = new URL(parsed.searchParams.get("redirect_uri"));
        redir.searchParams.set("error", "invalid_target");
        redir.searchParams.set(
          "error_description",
          `Invalid resource audience \`${resource}\`; expected \`${base}/mcp\``,
        );
        if (parsed.searchParams.get("state")) {
          redir.searchParams.set("state", parsed.searchParams.get("state"));
        }
        return new Response(null, { status: 302, headers: { location: redir.toString() } });
      }
      return new Response(
        `<html><body>Resource: <span>${base}/mcp</span></body></html>`,
        {
          status: 200,
          headers: {
            "content-type": "text/html; charset=utf-8",
            "set-cookie": "fbmcp_oauth_sess=abc123; HttpOnly; SameSite=Lax; Path=/oauth; Max-Age=900",
          },
        },
      );
    }

    if (parsed.pathname === "/oauth/authorize/approve" && init.method === "POST") {
      return new Response(null, {
        status: 302,
        headers: {
          location: "https://chatgpt.com/connector_platform_oauth_redirect?code=fbmcp_code_ok&state=st1",
        },
      });
    }

    if (parsed.pathname === "/oauth/token" && init.method === "POST") {
      const form = new URLSearchParams(bodyText);
      const resource = form.get("resource");
      if (resource && resource !== `${base}/mcp` && resource !== base) {
        return new Response(
          JSON.stringify({
            error: "invalid_target",
            error_description: `Invalid resource audience \`${resource}\`; expected \`${base}/mcp\``,
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({
          access_token: "fbmcp_at_ok",
          token_type: "Bearer",
          expires_in: 3600,
          refresh_token: "fbmcp_rt_ok",
          scope: "devices:read devices:connect",
          echoed_client_id: form.get("client_id"),
          echoed_client_secret: form.get("client_secret"),
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }

    if (parsed.pathname === "/mcp") {
      const auth = headers.get("authorization") || "";
      if (!auth.startsWith("Bearer ")) {
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: null,
            error: { code: -32001, message: "Missing or malformed Bearer token" },
          }),
          {
            status: 401,
            headers: {
              "content-type": "application/json",
              "www-authenticate": `Bearer resource_metadata="${base}/.well-known/oauth-protected-resource", scope="devices:read devices:connect"`,
            },
          },
        );
      }
      const pv = headers.get("mcp-protocol-version");
      if (pv && !["2025-11-25", "2025-06-18", "2025-03-26"].includes(pv)) {
        return new Response(
          JSON.stringify({
            jsonrpc: "2.0",
            id: 1,
            error: { code: -32600, message: `Unsupported MCP-Protocol-Version \`${pv}\`` },
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({
          jsonrpc: "2.0",
          id: 1,
          result: { protocolVersion: "2025-11-25", ok: true },
        }),
        {
          status: 200,
          headers: {
            "content-type": "application/json",
            "mcp-protocol-version": "2025-11-25",
            "mcp-session-id": "mcp_sess_123",
          },
        },
      );
    }

    return new Response("not found", { status: 404 });
  };
  return { mockFetch, calls };
}

test("helpers validate public resource, iss param, basic auth, and http->https upgrades", () => {
  assert.equal(isExpectedPublicResource("https://mcp.ombhrum.com/mcp", "https://mcp.ombhrum.com"), true);
  assert.equal(isExpectedPublicResource("https://mcp.ombhrum.com/mcp/", "https://mcp.ombhrum.com"), true);
  assert.equal(isExpectedPublicResource("https://mcp.ombhrum.com", "https://mcp.ombhrum.com"), true);
  assert.equal(isExpectedPublicResource("https://evil.example/mcp", "https://mcp.ombhrum.com"), false);
  assert.equal(isExpectedPublicResource("http://mcp.ombhrum.com/mcp", "https://mcp.ombhrum.com"), false);

  const loc = appendIssParam(
    "https://chatgpt.com/connector_platform_oauth_redirect?code=abc&state=123",
    "https://mcp.ombhrum.com",
  );
  assert.equal(new URL(loc).searchParams.get("iss"), "https://mcp.ombhrum.com");

  const basic = decodeBasicAuth(`Basic ${btoa("my%20client:sec%2Bret")}`);
  assert.deepEqual(basic, { clientId: "my client", clientSecret: "sec+ret" });

  assert.equal(
    upgradeHttpOriginRefs("http://mcp.ombhrum.com/mcp", "mcp.ombhrum.com"),
    "https://mcp.ombhrum.com/mcp",
  );
});

test("OAuth 2.1 discovery returns HTTPS metadata and RFC 9207 iss support on both mcp and connect domains", async () => {
  for (const host of ["mcp.ombhrum.com", "connect.ombhrum.com"]) {
    const { mockFetch } = makeLegacyHttpOriginMock();
    const prmResp = await handleRequest(
      new Request(`https://${host}/.well-known/oauth-protected-resource`),
      mockFetch,
    );
    assert.equal(prmResp.status, 200);
    const prm = await prmResp.json();
    assert.equal(prm.resource, `https://${host}/mcp`);
    assert.deepEqual(prm.authorization_servers, [`https://${host}`]);
    assert.equal(prm.resource_documentation, `https://${host}/.well-known/oauth-authorization-server`);

    for (const path of [
      "/.well-known/oauth-authorization-server",
      "/.well-known/oauth-authorization-server/mcp",
      "/.well-known/openid-configuration",
      "/.well-known/openid-configuration/mcp",
    ]) {
      const asResp = await handleRequest(new Request(`https://${host}${path}`), mockFetch);
      assert.equal(asResp.status, 200, `${host}${path} should return 200`);
      const asMeta = await asResp.json();
      assert.equal(asMeta.issuer, `https://${host}`);
      assert.equal(asMeta.authorization_endpoint, `https://${host}/oauth/authorize`);
      assert.equal(asMeta.token_endpoint, `https://${host}/oauth/token`);
      assert.equal(asMeta.registration_endpoint, `https://${host}/oauth/register`);
      assert.equal(asMeta.authorization_response_iss_parameter_supported, true);
      assert.ok(asMeta.token_endpoint_auth_methods_supported.includes("client_secret_basic"));
    }
  }
});

test("unauthenticated POST /mcp (empty or JSON) and GET /mcp return 401 with HTTPS WWW-Authenticate and full scopes", async () => {
  const { mockFetch } = makeLegacyHttpOriginMock();
  const expectedScopes = [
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

  const assertFullChallenge = (wwwAuth) => {
    assert.match(
      wwwAuth,
      /resource_metadata="https:\/\/mcp\.ombhrum\.com\/\.well-known\/oauth-protected-resource"/,
    );
    for (const sc of expectedScopes) {
      assert.ok(wwwAuth.includes(sc), `expected scope ${sc} in WWW-Authenticate: ${wwwAuth}`);
    }
  };

  const emptyPost = await handleRequest(
    new Request("https://mcp.ombhrum.com/mcp", { method: "POST" }),
    mockFetch,
  );
  assert.equal(emptyPost.status, 401);
  assertFullChallenge(emptyPost.headers.get("www-authenticate"));

  const jsonPost = await handleRequest(
    new Request("https://mcp.ombhrum.com/mcp", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 42, method: "initialize" }),
    }),
    mockFetch,
  );
  assert.equal(jsonPost.status, 401);
  const body = await jsonPost.json();
  assert.equal(body.id, 42);
  assertFullChallenge(jsonPost.headers.get("www-authenticate"));

  const getSse = await handleRequest(
    new Request("https://mcp.ombhrum.com/mcp", { method: "GET" }),
    mockFetch,
  );
  assert.equal(getSse.status, 401);
  assertFullChallenge(getSse.headers.get("www-authenticate"));
});

test("OAuth authorize + approve + token handles HTTPS resource, RFC 9207 iss, Secure cookies, and rejects evil resource", async () => {
  const { mockFetch } = makeLegacyHttpOriginMock();

  // Valid HTTPS resource succeeds against legacy HTTP-origin backend & hardens cookies + HTML.
  const authOk = await handleRequest(
    new Request(
      "https://mcp.ombhrum.com/oauth/authorize?response_type=code&client_id=https%3A%2F%2Fchatgpt.com%2Foauth%2Fclient.json&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge=abc&code_challenge_method=S256&resource=https%3A%2F%2Fmcp.ombhrum.com%2Fmcp&state=st1",
    ),
    mockFetch,
  );
  assert.equal(authOk.status, 200);
  const html = await authOk.text();
  assert.ok(html.includes("https://mcp.ombhrum.com/mcp"));
  assert.ok(!html.includes("http://mcp.ombhrum.com/mcp"));
  const cookies = authOk.headers.getSetCookie();
  assert.equal(cookies.length, 1);
  assert.match(cookies[0], /;\s*Secure/i);

  // Invalid resource MUST still be rejected with invalid_target + RFC 9207 iss.
  const authBad = await handleRequest(
    new Request(
      "https://mcp.ombhrum.com/oauth/authorize?response_type=code&client_id=https%3A%2F%2Fchatgpt.com%2Foauth%2Fclient.json&redirect_uri=https%3A%2F%2Fchatgpt.com%2Fconnector_platform_oauth_redirect&code_challenge=abc&code_challenge_method=S256&resource=https%3A%2F%2Fevil.example%2Fmcp&state=st1",
    ),
    mockFetch,
  );
  assert.equal(authBad.status, 302);
  const badLoc = new URL(authBad.headers.get("location"));
  assert.equal(badLoc.searchParams.get("error"), "invalid_target");
  assert.equal(badLoc.searchParams.get("iss"), "https://mcp.ombhrum.com");

  // Approve redirect carries RFC 9207 iss matching metadata issuer.
  const approveResp = await handleRequest(
    new Request("https://mcp.ombhrum.com/oauth/authorize/approve", {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: "tx_id=1&csrf_token=2&decision=approve",
    }),
    mockFetch,
  );
  assert.equal(approveResp.status, 302);
  const appLoc = new URL(approveResp.headers.get("location"));
  assert.equal(appLoc.searchParams.get("code"), "fbmcp_code_ok");
  assert.equal(appLoc.searchParams.get("iss"), "https://mcp.ombhrum.com");

  // Token exchange with valid HTTPS resource & Basic auth succeeds against legacy origin.
  const tokOk = await handleRequest(
    new Request("https://mcp.ombhrum.com/oauth/token", {
      method: "POST",
      headers: {
        "content-type": "application/x-www-form-urlencoded",
        authorization: `Basic ${btoa("fbmcp_cli_test123:fbmcp_cs_secret")}`,
      },
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code: "fbmcp_code_ok",
        redirect_uri: "https://chatgpt.com/connector_platform_oauth_redirect",
        code_verifier: "verifier",
        resource: "https://mcp.ombhrum.com/mcp",
      }).toString(),
    }),
    mockFetch,
  );
  assert.equal(tokOk.status, 200);
  const tokJson = await tokOk.json();
  assert.equal(tokJson.access_token, "fbmcp_at_ok");
  assert.equal(tokJson.echoed_client_id, "fbmcp_cli_test123");
  assert.equal(tokJson.echoed_client_secret, "fbmcp_cs_secret");

  // Token exchange with mismatched resource still fails with 400 invalid_target.
  const tokBad = await handleRequest(
    new Request("https://mcp.ombhrum.com/oauth/token", {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code: "fbmcp_code_ok",
        client_id: "fbmcp_cli_test123",
        redirect_uri: "https://chatgpt.com/connector_platform_oauth_redirect",
        code_verifier: "verifier",
        resource: "https://evil.example/mcp",
      }).toString(),
    }),
    mockFetch,
  );
  assert.equal(tokBad.status, 400);
  const tokBadJson = await tokBad.json();
  assert.equal(tokBadJson.error, "invalid_target");
});

test("DCR supports client_secret_basic fallback and /mcp normalizes 2026 MCP-Protocol-Version header", async () => {
  const { mockFetch } = makeLegacyHttpOriginMock();

  const regResp = await handleRequest(
    new Request("https://mcp.ombhrum.com/oauth/register", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        client_name: "ChatGPT",
        redirect_uris: ["https://chatgpt.com/connector_platform_oauth_redirect"],
        token_endpoint_auth_method: "client_secret_basic",
      }),
    }),
    mockFetch,
  );
  assert.equal(regResp.status, 201);
  const regJson = await regResp.json();
  assert.equal(regJson.client_id, "fbmcp_cli_test123");
  assert.equal(regJson.token_endpoint_auth_method, "client_secret_basic");

  const mcpResp = await handleRequest(
    new Request("https://mcp.ombhrum.com/mcp", {
      method: "POST",
      headers: {
        authorization: "Bearer fbmcp_at_ok",
        "content-type": "application/json",
        "mcp-protocol-version": "2026-07-28",
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize" }),
    }),
    mockFetch,
  );
  assert.equal(mcpResp.status, 200);
  assert.equal(mcpResp.headers.get("mcp-session-id"), "mcp_sess_123");
});

test("deriveSplitKeyVerifierB64 matches Rust bot-browser Split-Key V2 vector exactly", async () => {
  const verifier = await deriveSplitKeyVerifierB64("123", "HaSMuZ3+s0Yn3halImsPOg==", {
    m_cost_kib: 65536,
    t_cost: 3,
    p_cost: 1,
  });
  assert.equal(verifier, "+VCoNpNUp7Llzcd064Tx5OlSIKcv4R6o7l2iUcKQWpY=");
});

test("QR encoder generates valid EC-Q matrices and SVG cards for Alipay and Fabushi pairing URIs", () => {
  const alipayUrl =
    "https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=2021006150643038&scope=auth_user&redirect_uri=https%3A%2F%2Fconnect.ombhrum.com%2Fapi%2Fv1%2Fauth%2Falipay%2Fcallback&state=st_123456";
  const m1 = encodeQrMatrix(alipayUrl);
  assert.ok(m1.version >= 7 && m1.version <= 20, `expected V7..V20, got V${m1.version}`);
  assert.equal(m1.size, m1.version * 4 + 17);
  // Top-left finder pattern center (3,3) is dark and ring at (1,1) is light
  assert.equal(m1.modules[3 * m1.size + 3], 1);
  assert.equal(m1.modules[1 * m1.size + 1], 0);
  // Dark module at (8, size - 8)
  assert.equal(m1.modules[(m1.size - 8) * m1.size + 8], 1);

  const svgAlipay = renderQrSvg(alipayUrl, { badgeText: "支", badgeBg: "#1677FF" });
  assert.ok(svgAlipay.startsWith("<svg "));
  assert.ok(svgAlipay.includes('fill="#1677FF"'));
  assert.ok(svgAlipay.includes(">支</text>"));

  const pairUri = "tg://login?token=pair_0123456789abcdef0123456789abcdef";
  const m2 = encodeQrMatrix(pairUri);
  assert.ok(m2.version >= 2 && m2.version <= 6);
  const svgApp = renderQrSvg(pairUri, { badgeText: "F", badgeBg: "#1E6BFF" });
  assert.ok(svgApp.includes('fill="#1E6BFF"'));
});

test("/oauth/assets/oauth-ui.js serves valid JS synced byte-for-byte with server asset", async () => {
  const { mockFetch } = makeLegacyHttpOriginMock();
  const resp = await handleRequest(
    new Request("https://connect.ombhrum.com/oauth/assets/oauth-ui.js"),
    mockFetch,
  );
  assert.equal(resp.status, 200);
  assert.match(resp.headers.get("content-type"), /application\/javascript/);
  assert.equal(resp.headers.get("x-content-type-options"), "nosniff");
  const script = await resp.text();
  assert.doesNotThrow(() => new Function(script));
  assert.equal(script, buildOAuthClientBrowserScript());

  const headResp = await handleRequest(
    new Request("https://connect.ombhrum.com/oauth/assets/oauth-ui.js", { method: "HEAD" }),
    mockFetch,
  );
  assert.equal(headResp.status, 200);
  assert.equal(await headResp.text(), "");

  const here = path.dirname(fileURLToPath(import.meta.url));
  const serverAssetPath = path.resolve(
    here,
    "../../crates/fabushi_server/assets/oauth_ui.js",
  );
  const serverAsset = fs.readFileSync(serverAssetPath, "utf8").trimEnd();
  assert.equal(
    serverAsset,
    script.trimEnd(),
    "crates/fabushi_server/assets/oauth_ui.js drifted from oauth_client_script.mjs",
  );
});

test("legacy VM v1.6.x OAuth login & consent HTML transparently upgrade to Fabushi Desktop UI", async () => {
  const legacyLoginHtml = `<!DOCTYPE html>
<html lang="zh-CN">
<head><meta charset="utf-8"/><style>body{background:#0d1117}</style></head>
<body>
  <div class="card">
    <span class="badge">Fabushi Official MCP · OAuth 2.1</span>
    <h1>登录以授权 ChatGPT</h1>
    <p class="sub">Sign in to your Fabushi account to authorize <strong>ChatGPT</strong> (<span class="mono">fbmcp_cli_chat_1</span>).</p>
    <div class="err">用户名或密码错误 / Invalid username or password</div>
    <form method="post" action="/oauth/authorize/login">
      <input type="hidden" name="tx_id" value="tx_abc123" />
      <input type="hidden" name="csrf_token" value="csrf_xyz789" />
      <input type="text" name="username" required />
      <input type="password" name="password" required />
    </form>
    <div class="box">
      <div class="mono">tg://login?token=pair_deadbeef</div>
      <form method="post" action="/oauth/authorize/login">
        <input type="hidden" name="tx_id" value="tx_abc123" />
        <input type="hidden" name="csrf_token" value="csrf_xyz789" />
        <input type="hidden" name="pair_token" value="pair_deadbeef" />
      </form>
    </div>
  </div>
</body></html>`;

  const ctx = extractLegacyLoginContext(legacyLoginHtml);
  assert.deepEqual(ctx, {
    txId: "tx_abc123",
    csrfToken: "csrf_xyz789",
    pairToken: "pair_deadbeef",
    clientName: "ChatGPT",
    clientId: "fbmcp_cli_chat_1",
    errorMsg: "用户名或密码错误 / Invalid username or password",
  });

  const upgradedLogin = upgradeLegacyOAuthHtml(legacyLoginHtml, "connect.ombhrum.com");
  assert.ok(upgradedLogin.includes('data-fabushi-oauth-ui="v2"'));
  assert.ok(upgradedLogin.includes('id="fb-oauth-root"'));
  assert.ok(upgradedLogin.includes('name="tx_id" value="tx_abc123"'));
  assert.ok(upgradedLogin.includes('name="csrf_token" value="csrf_xyz789"'));
  assert.ok(upgradedLogin.includes('name="pair_token" value="pair_deadbeef"'));
  assert.ok(upgradedLogin.includes('data-fb-tab="alipay"'));
  assert.ok(upgradedLogin.includes('src="/oauth/assets/oauth-ui.js"'));
  assert.ok(upgradedLogin.includes("用户名或密码错误 / Invalid username or password"));
  assert.ok(!upgradedLogin.includes("tg://login?token=pair_deadbeef"));

  // Already v2 HTML passes through untouched (only http->https upgraded).
  const v2Passthrough = upgradeLegacyOAuthHtml(
    upgradedLogin + "<!-- http://connect.ombhrum.com/mcp -->",
    "connect.ombhrum.com",
  );
  assert.ok(v2Passthrough.includes("https://connect.ombhrum.com/mcp"));
  assert.ok(!v2Passthrough.includes("http://connect.ombhrum.com/mcp"));

  // Legacy consent HTML gets desktop styling & HTTPS resource without modifying inputs.
  const legacyConsentHtml = `<!DOCTYPE html><html><head><style>body{background:#0d1117}</style></head><body><div class="card"><h1>授权 ChatGPT 访问您的账号？</h1><p class="sub">Resource: <span class="mono">http://connect.ombhrum.com/mcp</span></p><form method="post" action="/oauth/authorize/approve"><input type="hidden" name="tx_id" value="tx_abc123" /><input type="hidden" name="csrf_token" value="csrf_next" /><button type="submit" name="decision" value="approve">Approve</button></form></div></body></html>`;
  const upgradedConsent = upgradeLegacyOAuthHtml(legacyConsentHtml, "connect.ombhrum.com");
  assert.ok(upgradedConsent.includes("https://connect.ombhrum.com/mcp"));
  assert.ok(upgradedConsent.includes("fb-hero fb-hero--sm"));
  assert.ok(upgradedConsent.includes('name="csrf_token" value="csrf_next"'));
});

test("WebSocket upgrades pass through directly with 101 response untouched for Jetstream, Firehose, Ozone, and /api/v1/ws", async () => {
  const wsPaths = [
    "/subscribe?wantedCollections=app.bsky.feed.post&cursor=1700000000",
    "/xrpc/com.atproto.sync.subscribeRepos?cursor=42",
    "/xrpc/com.atproto.label.subscribeLabels?cursor=7",
    "/api/v1/ws?token=sess_tok_123",
    "/api/v1/tailnet/derp",
  ];

  for (const wsPath of wsPaths) {
    const fakeWebSocket = { readyState: 1, marker: wsPath };
    const fake101Response = {
      status: 101,
      statusText: "Switching Protocols",
      headers: new Headers({ upgrade: "websocket", connection: "Upgrade" }),
      webSocket: fakeWebSocket,
    };

    let capturedUrl = null;
    let capturedInit = null;
    const mockFetch = async (url, init) => {
      capturedUrl = url;
      capturedInit = init;
      return fake101Response;
    };

    const req = new Request(`https://connect.ombhrum.com${wsPath}`, {
      method: "GET",
      headers: {
        upgrade: "WebSocket",
        connection: "Upgrade",
        "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==",
        "sec-websocket-version": "13",
        "atproto-accept-labelers": "did:web:connect.ombhrum.com;redact",
        "x-community-actor-id": "b:600001",
        "cf-ray": "should-be-stripped",
      },
    });

    const resp = await handleRequest(req, mockFetch);
    // Must return upstream 101 object directly without re-wrapping in new Response(...)
    assert.strictEqual(resp, fake101Response, `WS path ${wsPath} must not re-wrap 101 response`);
    assert.strictEqual(resp.webSocket, fakeWebSocket);
    assert.equal(capturedInit.redirect, "manual");
    assert.equal(capturedUrl, `http://133.77.46.34.bc.googleusercontent.com:8080${wsPath}`);
    assert.equal(capturedInit.headers.get("upgrade"), "WebSocket");
    assert.equal(capturedInit.headers.get("sec-websocket-key"), "dGhlIHNhbXBsZSBub25jZQ==");
    assert.equal(capturedInit.headers.get("x-forwarded-proto"), "https");
    assert.equal(capturedInit.headers.get("x-forwarded-host"), "connect.ombhrum.com");
    assert.equal(
      capturedInit.headers.get("atproto-accept-labelers"),
      "did:web:connect.ombhrum.com;redact",
    );
    assert.equal(capturedInit.headers.get("x-community-actor-id"), "b:600001");
    assert.equal(capturedInit.headers.get("cf-ray"), null);
  }
});

test("ATProto CORS allow/expose headers are advertised on OPTIONS and merged non-destructively on responses", async () => {
  const { mockFetch } = makeLegacyHttpOriginMock();
  const optResp = await handleRequest(
    new Request("https://connect.ombhrum.com/xrpc/app.bsky.feed.getAuthorFeed", {
      method: "OPTIONS",
    }),
    mockFetch,
  );
  assert.equal(optResp.status, 204);
  const allowHeaders = (optResp.headers.get("access-control-allow-headers") || "")
    .split(",")
    .map((h) => h.trim().toLowerCase());
  for (const expected of [
    "authorization",
    "atproto-proxy",
    "atproto-accept-labelers",
    "dpop",
    "x-community-actor-id",
    "mcp-protocol-version",
  ]) {
    assert.ok(allowHeaders.includes(expected), `missing allow header: ${expected}`);
  }

  const exposeHeaders = (optResp.headers.get("access-control-expose-headers") || "")
    .split(",")
    .map((h) => h.trim().toLowerCase());
  for (const expected of [
    "mcp-protocol-version",
    "mcp-session-id",
    "www-authenticate",
    "atproto-repo-rev",
    "atproto-content-labelers",
    "dpop-nonce",
    "ratelimit-limit",
    "ratelimit-remaining",
    "ratelimit-reset",
  ]) {
    assert.ok(exposeHeaders.includes(expected), `missing expose header: ${expected}`);
  }

  // Upstream custom expose headers must be preserved alongside required MCP + ATProto headers without duplicates.
  const customFetch = async () =>
    new Response(JSON.stringify({ feed: [] }), {
      status: 200,
      headers: {
        "content-type": "application/json",
        "access-control-expose-headers": "X-Custom-Trace, Atproto-Repo-Rev",
        "atproto-repo-rev": "3k2abc1234567",
        "atproto-content-labelers": "did:web:connect.ombhrum.com",
      },
    });
  const feedResp = await handleRequest(
    new Request("https://connect.ombhrum.com/xrpc/app.bsky.feed.getAuthorFeed?actor=alice"),
    customFetch,
  );
  assert.equal(feedResp.status, 200);
  assert.equal(feedResp.headers.get("atproto-repo-rev"), "3k2abc1234567");
  assert.equal(feedResp.headers.get("atproto-content-labelers"), "did:web:connect.ombhrum.com");
  const mergedExpose = (feedResp.headers.get("access-control-expose-headers") || "")
    .split(",")
    .map((h) => h.trim());
  const lowerMerged = mergedExpose.map((h) => h.toLowerCase());
  assert.ok(lowerMerged.includes("x-custom-trace"), "upstream custom expose header was overwritten");
  assert.ok(lowerMerged.includes("atproto-repo-rev"));
  assert.ok(lowerMerged.includes("atproto-content-labelers"));
  assert.ok(lowerMerged.includes("dpop-nonce"));
  assert.ok(lowerMerged.includes("ratelimit-limit"));
  assert.ok(lowerMerged.includes("www-authenticate"));
  assert.equal(
    lowerMerged.filter((h) => h === "atproto-repo-rev").length,
    1,
    "atproto-repo-rev should not be duplicated",
  );
});

test("ATProto discovery docs (/.well-known/did.json and ozone-metadata.json) upgrade http refs to https while keeping MCP OAuth untouched", async () => {
  const atprotoFetch = async (url, init) => {
    const parsed = new URL(url);
    const host = new Headers(init.headers).get("x-forwarded-host") || "connect.ombhrum.com";
    const insecureBase = `http://${host}`;
    if (parsed.pathname === "/.well-known/did.json") {
      return new Response(
        JSON.stringify({
          id: `did:web:${host}`,
          service: [
            { id: "#atproto_pds", type: "AtprotoPersonalDataServer", serviceEndpoint: insecureBase },
            { id: "#bsky_appview", type: "BskyAppView", serviceEndpoint: insecureBase },
            { id: "#bsky_fg", type: "BskyFeedGenerator", serviceEndpoint: insecureBase },
            { id: "#atproto_labeler", type: "AtprotoLabeler", serviceEndpoint: insecureBase },
          ],
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }
    if (parsed.pathname === "/.well-known/ozone-metadata.json") {
      return new Response(
        JSON.stringify({
          did: `did:web:${host}`,
          url: insecureBase,
          publicKey: "zQ3shOzoneLabelKey123",
        }),
        { status: 200, headers: { "content-type": "application/json; charset=utf-8" } },
      );
    }
    return new Response("not found", { status: 404 });
  };

  const didResp = await handleRequest(
    new Request("https://connect.ombhrum.com/.well-known/did.json"),
    atprotoFetch,
  );
  assert.equal(didResp.status, 200);
  assert.match(didResp.headers.get("content-type"), /application\/json/);
  assert.equal(didResp.headers.get("access-control-allow-origin"), "*");
  const didDoc = await didResp.json();
  assert.equal(didDoc.id, "did:web:connect.ombhrum.com");
  for (const svc of didDoc.service) {
    assert.equal(svc.serviceEndpoint, "https://connect.ombhrum.com");
  }

  const ozoneResp = await handleRequest(
    new Request("https://connect.ombhrum.com/.well-known/ozone-metadata.json"),
    atprotoFetch,
  );
  assert.equal(ozoneResp.status, 200);
  assert.match(ozoneResp.headers.get("content-type"), /application\/json/);
  const ozoneMeta = await ozoneResp.json();
  assert.equal(ozoneMeta.url, "https://connect.ombhrum.com");
  assert.equal(ozoneMeta.publicKey, "zQ3shOzoneLabelKey123");
});

test("ATProto CARv1 binaries, blob CSP sandbox headers, 302 redirects, and well-known text endpoints stream transparently", async () => {
  const carBytes = new Uint8Array([0x0a, 0xa2, 0x65, 0x72, 0x6f, 0x6f, 0x74, 0x73, 0x00, 0xff]);
  const passthroughFetch = async (url, init) => {
    assert.equal(init.redirect, "manual");
    const parsed = new URL(url);
    if (parsed.pathname === "/xrpc/com.atproto.sync.getRepo") {
      return new Response(carBytes, {
        status: 200,
        headers: { "content-type": "application/vnd.ipld.car" },
      });
    }
    if (parsed.pathname === "/xrpc/com.atproto.sync.getBlob") {
      return new Response(new Uint8Array([0x89, 0x50, 0x4e, 0x47]), {
        status: 200,
        headers: {
          "content-type": "image/png",
          "content-security-policy": "default-src 'none'; sandbox",
          "x-content-type-options": "nosniff",
        },
      });
    }
    if (parsed.pathname === "/.well-known/atproto-did") {
      return new Response("did:plc:alice1234567890", {
        status: 200,
        headers: { "content-type": "text/plain; charset=utf-8" },
      });
    }
    if (parsed.pathname === "/tls-check") {
      return new Response("ok", { status: 200 });
    }
    return new Response(null, {
      status: 302,
      headers: { location: "https://pds.example/xrpc/com.atproto.sync.getRepo?did=did:plc:remote" },
    });
  };

  const repoResp = await handleRequest(
    new Request("https://connect.ombhrum.com/xrpc/com.atproto.sync.getRepo?did=did:plc:local"),
    passthroughFetch,
  );
  assert.equal(repoResp.status, 200);
  assert.equal(repoResp.headers.get("content-type"), "application/vnd.ipld.car");
  assert.deepEqual(new Uint8Array(await repoResp.arrayBuffer()), carBytes);

  const blobResp = await handleRequest(
    new Request("https://connect.ombhrum.com/xrpc/com.atproto.sync.getBlob?did=did:plc:local&cid=bafy1"),
    passthroughFetch,
  );
  assert.equal(blobResp.status, 200);
  assert.equal(blobResp.headers.get("content-security-policy"), "default-src 'none'; sandbox");
  assert.equal(blobResp.headers.get("x-content-type-options"), "nosniff");

  const didTxtResp = await handleRequest(
    new Request("https://connect.ombhrum.com/.well-known/atproto-did"),
    passthroughFetch,
  );
  assert.equal(didTxtResp.status, 200);
  assert.equal(await didTxtResp.text(), "did:plc:alice1234567890");

  const tlsResp = await handleRequest(
    new Request("https://connect.ombhrum.com/tls-check?domain=connect.ombhrum.com"),
    passthroughFetch,
  );
  assert.equal(tlsResp.status, 200);

  const redirResp = await handleRequest(
    new Request("https://connect.ombhrum.com/xrpc/com.atproto.sync.getRepoRedirect"),
    passthroughFetch,
  );
  assert.equal(redirResp.status, 302);
  assert.equal(
    redirResp.headers.get("location"),
    "https://pds.example/xrpc/com.atproto.sync.getRepo?did=did:plc:remote",
  );
});

test("staging environment routes to non-GCP env.ORIGIN_BASE, exposes /_edge/health, and preserves HTTPS OAuth metadata", async () => {
  const { calls, mockFetch } = makeLegacyHttpOriginMock();
  const stagingEnv = {
    DEPLOY_ENV: "staging",
    DEFAULT_PUBLIC_HOST: "staging.ombhrum.com",
    ALLOWED_PUBLIC_HOSTS: "staging.ombhrum.com,staging-mcp.ombhrum.com",
    ORIGIN_BASE: "https://staging-origin.ombhrum.com",
  };

  const edgeHealth = await handleRequest(
    new Request("https://staging.ombhrum.com/_edge/health"),
    mockFetch,
    null,
    stagingEnv,
  );
  assert.equal(edgeHealth.status, 200);
  const edgeJson = await edgeHealth.json();
  assert.equal(edgeJson.ok, true);
  assert.equal(edgeJson.env, "staging");
  assert.equal(edgeJson.publicHost, "staging.ombhrum.com");
  assert.equal(edgeJson.backendMode, "origin");
  assert.equal(edgeJson.r2AssetsBound, false);
  assert.equal("originBase" in edgeJson, false);

  const asResp = await handleRequest(
    new Request("https://staging-mcp.ombhrum.com/.well-known/oauth-authorization-server"),
    mockFetch,
    null,
    stagingEnv,
  );
  assert.equal(asResp.status, 200);
  const asMeta = await asResp.json();
  assert.equal(asMeta.issuer, "https://staging-mcp.ombhrum.com");
  assert.equal(asMeta.authorization_endpoint, "https://staging-mcp.ombhrum.com/oauth/authorize");
  assert.equal(calls.length, 1);
  assert.ok(calls[0].url.startsWith("https://staging-origin.ombhrum.com/"));
});

test("Cloudflare R2 edge offload serves .fworld and /api/v1/updates with ETag/304, 206 Range, and falls back to origin on miss", async () => {
  const worldPayload = new Uint8Array([0x28, 0xb5, 0x2f, 0xfd, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06]);
  const manifestText = JSON.stringify({ worlds: [{ slug: "snow-globe", version: 2 }] });
  const r2Store = new Map([
    [
      "market_worlds/manifest.json",
      {
        bytes: new TextEncoder().encode(manifestText),
        httpEtag: '"manifest-etag-1"',
        httpMetadata: { contentType: "application/json; charset=utf-8" },
        customMetadata: { sha256: "a".repeat(64) },
      },
    ],
    [
      "market_worlds/snow-globe.fworld",
      {
        bytes: worldPayload,
        httpEtag: '"world-etag-1"',
        httpMetadata: { contentType: "application/octet-stream" },
        customMetadata: { sha256: "b".repeat(64) },
      },
    ],
    [
      "updates/assets/v3.0.0-beta.5/Fabushi-3.0.0-beta.5-arm64.dmg",
      {
        bytes: new TextEncoder().encode("0123456789ABCDEF"),
        httpEtag: '"dmg-etag-1"',
        httpMetadata: { contentType: "application/octet-stream" },
      },
    ],
  ]);

  const mockR2 = {
    async head(key) {
      const item = r2Store.get(key);
      if (!item) return null;
      return {
        size: item.bytes.byteLength,
        httpEtag: item.httpEtag,
        httpMetadata: item.httpMetadata,
        customMetadata: item.customMetadata,
      };
    },
    async get(key, opts) {
      const item = r2Store.get(key);
      if (!item) return null;
      let slice = item.bytes;
      if (opts && opts.range) {
        slice = item.bytes.slice(opts.range.offset, opts.range.offset + opts.range.length);
      }
      return {
        size: item.bytes.byteLength,
        httpEtag: item.httpEtag,
        httpMetadata: item.httpMetadata,
        customMetadata: item.customMetadata,
        body: slice,
      };
    },
  };

  let originHits = 0;
  const fallbackOrigin = async (url) => {
    originHits += 1;
    return new Response(JSON.stringify({ fallback: true, url }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const env = {
    DEPLOY_ENV: "staging",
    ORIGIN_BASE: "https://staging-origin.ombhrum.com",
    ASSETS_R2: mockR2,
  };

  // 1. Manifest hit from R2 with zero origin calls
  const manifestResp = await handleRequest(
    new Request("https://staging.ombhrum.com/api/v1/fabushi/worlds/manifest"),
    fallbackOrigin,
    null,
    env,
  );
  assert.equal(manifestResp.status, 200);
  assert.equal(manifestResp.headers.get("x-fabushi-edge-cache"), "r2");
  assert.equal(manifestResp.headers.get("x-fabushi-fworld-sha256"), "a".repeat(64));
  assert.equal(originHits, 0);

  // 2. Conditional 304 Not Modified
  const notModResp = await handleRequest(
    new Request("https://staging.ombhrum.com/api/v1/fabushi/worlds/snow-globe", {
      headers: { "if-none-match": '"world-etag-1"' },
    }),
    fallbackOrigin,
    null,
    env,
  );
  assert.equal(notModResp.status, 304);
  assert.equal(originHits, 0);

  // 3. RFC 7233 206 Partial Content Range download from R2
  const rangeResp = await handleRequest(
    new Request(
      "https://staging.ombhrum.com/api/v1/updates/assets/v3.0.0-beta.5/Fabushi-3.0.0-beta.5-arm64.dmg",
      { headers: { range: "bytes=4-9" } },
    ),
    fallbackOrigin,
    null,
    env,
  );
  assert.equal(rangeResp.status, 206);
  assert.equal(rangeResp.headers.get("content-range"), "bytes 4-9/16");
  assert.equal(await rangeResp.text(), "456789");
  assert.equal(originHits, 0);

  // 4. R2 miss transparently falls back to origin
  const missResp = await handleRequest(
    new Request("https://staging.ombhrum.com/api/v1/fabushi/worlds/not-in-r2-yet"),
    fallbackOrigin,
    null,
    env,
  );
  assert.equal(missResp.status, 200);
  assert.equal(originHits, 1);

  // 5. Blocked filename (opencode) skips R2 safely
  const blockedResp = await handleRequest(
    new Request("https://staging.ombhrum.com/api/v1/updates/assets/v3.0.0/opencode-secret.bin"),
    fallbackOrigin,
    null,
    env,
  );
  assert.equal(blockedResp.status, 200);
  assert.equal(originHits, 2);
});

test("Cloudflare Container Durable Object mode dispatches requests directly without external origin", async () => {
  const containerCalls = [];
  const env = {
    DEPLOY_ENV: "staging",
    BACKEND_MODE: "container",
    BACKEND_INSTANCE_NAME: "staging-primary",
    ORIGIN_BASE: "http://container",
    FABUSHI_BACKEND: {
      getByName(name) {
        return {
          async fetch(req) {
            containerCalls.push({ name, url: req.url, host: req.headers.get("x-forwarded-host") });
            return new Response(JSON.stringify({ status: "ready", container: name }), {
              status: 200,
              headers: { "content-type": "application/json" },
            });
          },
        };
      },
    },
  };

  const resp = await handleRequest(
    new Request("https://staging.ombhrum.com/ready"),
    async () => {
      throw new Error("external fetch must not be called in container mode");
    },
    null,
    env,
  );
  assert.equal(resp.status, 200);
  const body = await resp.json();
  assert.equal(body.status, "ready");
  assert.equal(body.container, "staging-primary");
  assert.equal(containerCalls.length, 1);
  assert.equal(containerCalls[0].host, "staging.ombhrum.com");
});

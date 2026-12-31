#!/usr/bin/env node
/**
 * Live Staging / Edge-First End-to-End Smoke Verifier
 *
 * Verifies the zero-GCP Fabushi staging deployment across Cloudflare Edge + R2 + Compute Origin:
 *   - GET /_edge/health (Cloudflare Worker edge readiness, no secret/origin URL leak)
 *   - GET /health & /ready (SQLite RW + Tantivy readiness)
 *   - GET /api/v1/status (healthy status, version, turn_provider)
 *   - GET /oauth/mcp-client.json & RFC 9728 / RFC 8414 HTTPS discovery
 *   - POST /mcp unauthenticated challenge (401 + HTTPS WWW-Authenticate)
 *   - GET /api/v1/fabushi/worlds/manifest (ETag + optional R2 edge header)
 *   - GET /miniapps/fabushi_bot/fabushi & /api/v1/fabushi-miniapp/app.wasm (0061736d magic)
 *
 * Usage:
 *   node deploy/cloud/smoke-test-staging.mjs --base-url https://staging.ombhrum.com [--edge-only]
 */

import assert from "node:assert/strict";

function parseArgs(argv) {
  const opts = {
    baseUrl: process.env.FABUSHI_STAGING_URL || "https://staging.ombhrum.com",
    mcpUrl: process.env.FABUSHI_STAGING_MCP_URL || "https://staging-mcp.ombhrum.com",
    edgeOnly: false,
    requireR2: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === "--base-url" && argv[i + 1]) {
      opts.baseUrl = argv[++i].replace(/\/+$/, "");
    } else if (a === "--mcp-url" && argv[i + 1]) {
      opts.mcpUrl = argv[++i].replace(/\/+$/, "");
    } else if (a === "--edge-only") {
      opts.edgeOnly = true;
    } else if (a === "--require-r2") {
      opts.requireR2 = true;
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: node deploy/cloud/smoke-test-staging.mjs --base-url <url> [--mcp-url <url>] [--edge-only] [--require-r2]",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  return opts;
}

async function fetchWithTimeout(url, init = {}, timeoutMs = 12_000) {
  return fetch(url, {
    ...init,
    signal: AbortSignal.timeout(timeoutMs),
  });
}

async function runCheck(name, fn) {
  const t0 = Date.now();
  await fn();
  console.log(`  [PASS] ${name} (${Date.now() - t0}ms)`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  console.log(`[smoke-test-staging] Target: ${opts.baseUrl} (edgeOnly=${opts.edgeOnly})`);

  let r2AssetsBound = false;
  await runCheck("Edge /_edge/health", async () => {
    const resp = await fetchWithTimeout(`${opts.baseUrl}/_edge/health`);
    if (resp.status === 404 && opts.baseUrl.startsWith("http://127.0.0.1")) {
      return; // Direct local Rust server without Cloudflare Worker wrapper
    }
    assert.equal(resp.status, 200, `expected 200 from /_edge/health, got ${resp.status}`);
    const data = await resp.json();
    assert.equal(data.ok, true);
    assert.equal("originBase" in data, false, "/_edge/health must never leak originBase");
    r2AssetsBound = Boolean(data.r2AssetsBound);
  });

  await runCheck("OAuth CIMD /oauth/mcp-client.json", async () => {
    const resp = await fetchWithTimeout(`${opts.baseUrl}/oauth/mcp-client.json`);
    assert.equal(resp.status, 200);
    const data = await resp.json();
    assert.equal(data.client_name, "Fabushi");
  });

  await runCheck("Unauthenticated POST /mcp returns 401 + WWW-Authenticate", async () => {
    const resp = await fetchWithTimeout(`${opts.baseUrl}/mcp`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize" }),
    });
    assert.equal(resp.status, 401);
    const www = resp.headers.get("www-authenticate") || "";
    assert.ok(www.includes("/.well-known/oauth-protected-resource"), `missing resource_metadata in ${www}`);
  });

  if (!opts.edgeOnly || opts.requireR2 || r2AssetsBound) {
    await runCheck("Market Worlds manifest & .fworld R2 range/ETag (/api/v1/fabushi/worlds/*)", async () => {
      const resp = await fetchWithTimeout(`${opts.baseUrl}/api/v1/fabushi/worlds/manifest`);
      assert.equal(resp.status, 200, `expected 200 for worlds manifest, got ${resp.status}`);
      const edgeCache = resp.headers.get("x-fabushi-edge-cache");
      if (opts.requireR2) {
        assert.equal(edgeCache, "r2", `expected x-fabushi-edge-cache: r2, got ${edgeCache}`);
      }
      const etag = resp.headers.get("etag");
      if (etag && edgeCache === "r2") {
        const notMod = await fetchWithTimeout(`${opts.baseUrl}/api/v1/fabushi/worlds/manifest`, {
          headers: { "if-none-match": etag },
        });
        assert.equal(notMod.status, 304, `expected 304 for matching ETag, got ${notMod.status}`);
      }
      const json = await resp.json();
      assert.ok(json && typeof json === "object");
      const worlds = Array.isArray(json.worlds) ? json.worlds : [];
      if (worlds.length > 0 && worlds[0].slug && edgeCache === "r2") {
        const rangeResp = await fetchWithTimeout(
          `${opts.baseUrl}/api/v1/fabushi/worlds/${worlds[0].slug}.fworld`,
          { headers: { range: "bytes=0-63" } },
        );
        assert.equal(rangeResp.status, 206, `expected 206 Partial Content, got ${rangeResp.status}`);
        assert.equal(rangeResp.headers.get("x-fabushi-edge-cache"), "r2");
        const slice = new Uint8Array(await rangeResp.arrayBuffer());
        assert.equal(slice.byteLength, 64);
      }
    });
  } else {
    console.log("  [SKIP] Market Worlds manifest (--edge-only with r2AssetsBound=false)");
  }

  if (opts.edgeOnly) {
    console.log("[smoke-test-staging] Edge-only checks PASSED.");
    return;
  }

  await runCheck("Origin liveness (/health) & readiness (/ready)", async () => {
    const h = await fetchWithTimeout(`${opts.baseUrl}/health`);
    assert.equal(h.status, 200);
    const r = await fetchWithTimeout(`${opts.baseUrl}/ready`);
    assert.equal(r.status, 200);
    const rJson = await r.json();
    assert.equal(rJson.status, "ready");
    assert.equal(rJson.checks.sqlite_rw, "ok");
    assert.equal(rJson.checks.tantivy, "ok");
  });

  await runCheck("Server status (/api/v1/status) & TURN provider reporting", async () => {
    const resp = await fetchWithTimeout(`${opts.baseUrl}/api/v1/status`);
    assert.equal(resp.status, 200);
    const data = await resp.json();
    assert.equal(data.status, "healthy");
    assert.ok(
      ["cloudflare_realtime", "coturn", "disabled"].includes(data.turn_provider),
      `unexpected turn_provider: ${data.turn_provider}`,
    );
  });

  await runCheck("OAuth 2.1 RFC 9728 & RFC 8414 discovery", async () => {
    const parsedBase = new URL(opts.baseUrl);
    const expectedCanonical = `https://${parsedBase.host}`;
    const prm = await fetchWithTimeout(`${opts.baseUrl}/.well-known/oauth-protected-resource`);
    assert.equal(prm.status, 200);
    const prmJson = await prm.json();
    assert.ok(
      prmJson.resource === `${expectedCanonical}/mcp` || prmJson.resource === `${opts.baseUrl}/mcp`,
      `unexpected resource: ${prmJson.resource}`,
    );

    const asMeta = await fetchWithTimeout(`${opts.baseUrl}/.well-known/oauth-authorization-server`);
    assert.equal(asMeta.status, 200);
    const asJson = await asMeta.json();
    assert.ok(
      asJson.issuer === expectedCanonical || asJson.issuer === opts.baseUrl,
      `unexpected issuer: ${asJson.issuer}`,
    );
    assert.equal(asJson.authorization_response_iss_parameter_supported, true);
  });

  await runCheck("Flagship MiniApp discovery, WASM binary & HTML mount", async () => {
    const metaResp = await fetchWithTimeout(`${opts.baseUrl}/.well-known/fabushi-miniapp.json`);
    assert.equal(metaResp.status, 200, `expected 200 for /.well-known/fabushi-miniapp.json, got ${metaResp.status}`);
    const metaJson = await metaResp.json();
    assert.ok(metaJson && typeof metaJson === "object");

    const wasmResp = await fetchWithTimeout(`${opts.baseUrl}/api/v1/fabushi-miniapp/app.wasm`);
    assert.equal(wasmResp.status, 200, `expected 200 for /api/v1/fabushi-miniapp/app.wasm, got ${wasmResp.status}`);
    const buf = new Uint8Array(await wasmResp.arrayBuffer());
    assert.ok(buf.byteLength > 1024, "app.wasm unexpectedly small");
    assert.deepEqual(Array.from(buf.slice(0, 4)), [0x00, 0x61, 0x73, 0x6d], "invalid WASM magic");

    const htmlResp = await fetchWithTimeout(`${opts.baseUrl}/miniapps/fabushi_bot/fabushi`);
    if (htmlResp.status === 200) {
      const html = await htmlResp.text();
      assert.ok(html.includes("com.fabushi.global-dharma"));
      assert.ok(html.includes("/api/v1/fabushi-miniapp/app.wasm"));
      assert.ok(!/<iframe[^>]*src="http:\/\//i.test(html), "mixed-content cleartext iframe detected");
    } else if (htmlResp.status === 404) {
      console.log("    (note: /miniapps/fabushi_bot/fabushi returned 404 on fresh unseeded DB; direct WASM mount OK)");
    } else {
      assert.fail(`unexpected status ${htmlResp.status} for /miniapps/fabushi_bot/fabushi`);
    }
  });

  console.log("[smoke-test-staging] ALL staging checks PASSED.");
}

main().catch((err) => {
  console.error("[smoke-test-staging] FAILED:", err);
  process.exit(1);
});

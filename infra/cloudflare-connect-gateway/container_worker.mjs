/**
 * Zero-Server Cloudflare Containers Entrypoint for Fabushi Staging / Failover
 *
 * Wraps the standard `fabushi-connect-gateway` Worker (`worker.mjs`) with a
 * Durable Object-backed Cloudflare Container (`FabushiBackendContainer`) running
 * `gpui_telegram_server` + Litestream continuous WAL replication to Cloudflare R2.
 *
 * Usage:
 *   npx wrangler@4 deploy -c wrangler.staging-container.toml
 */

import { DurableObject } from "cloudflare:workers";
import { handleRequest } from "./worker.mjs";

const DEFAULT_INACTIVITY_TIMEOUT_MS = 10 * 60 * 1000;

export class FabushiBackendContainer extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.starting = undefined;
    const container = ctx.container;
    if (container && container.running) {
      void ctx.blockConcurrencyWhile(() =>
        container.setInactivityTimeout(this.inactivityTimeoutMs()),
      );
    }
  }

  inactivityTimeoutMs() {
    const raw = Number(this.env.CONTAINER_INACTIVITY_TIMEOUT_MS || DEFAULT_INACTIVITY_TIMEOUT_MS);
    return Number.isFinite(raw) && raw >= 60_000 ? raw : DEFAULT_INACTIVITY_TIMEOUT_MS;
  }

  buildContainerEnv() {
    const forwardedKeys = [
      "PUBLIC_BASE_URL",
      "WEBAUTHN_RP_ID",
      "WEBAUTHN_ORIGIN",
      "PDS_PUBLIC_URL",
      "PDS_HOSTNAME",
      "MCP_PUBLIC_BASE_URL",
      "MCP_CLIENT_METADATA_URL",
      "FABUSHI_TANTIVY_WRITER_MB",
      "LITESTREAM_ENABLED",
      "LITESTREAM_R2_ACCOUNT_ID",
      "LITESTREAM_R2_BUCKET",
      "LITESTREAM_R2_PREFIX",
      "LITESTREAM_ACCESS_KEY_ID",
      "LITESTREAM_SECRET_ACCESS_KEY",
      "CLOUDFLARE_TURN_KEY_ID",
      "CLOUDFLARE_TURN_API_TOKEN",
      "CLOUDFLARE_TURN_TTL_SECS",
      "FABUSHI_BILLING_SECRET_KEY",
      "FABUSHI_GITHUB_CLIENT_ID",
      "FABUSHI_GITHUB_APP_SLUG",
      "FABUSHI_GITHUB_CLIENT_SECRET",
      "OPENROUTER_API_KEY",
      "DEEPSEEK_API_KEY",
      "OPENAI_API_KEY",
      "ANTHROPIC_API_KEY",
      "GEMINI_API_KEY",
      "FABUSHI_HOSTED_UPSTREAMS_JSON",
      "STRIPE_SECRET_KEY",
      "STRIPE_WEBHOOK_SECRET",
      "ALIPAY_APP_ID",
      "ALIPAY_PRIVATE_KEY",
      "ALIPAY_PUBLIC_KEY",
      "WECHAT_MCH_ID",
      "WECHAT_APP_ID",
      "WECHAT_SERIAL_NO",
      "WECHAT_PRIVATE_KEY",
      "WECHAT_API_V3_KEY",
      "WECHAT_PLATFORM_PUBLIC_KEY",
      "WECHAT_USE_LIVE_API",
    ];
    const containerEnv = {
      HOST: "0.0.0.0",
      PORT: "8080",
      DATABASE_URL: "sqlite:///data/gpui_telegram.db",
      MEDIA_STORAGE_PATH: "/data/media",
      FABUSHI_TRUST_PROXY_HEADERS: "true",
      FABUSHI_TANTIVY_WRITER_MB: "15",
      GPUI_EXPOSE_DEBUG_OTP: "false",
      SSRF_ALLOW_PRIVATE_NETS: "false",
      LOG_FORMAT: "json",
      RUST_LOG: "info",
    };
    for (const k of forwardedKeys) {
      const val = this.env[k];
      if (typeof val === "string" && val.trim()) {
        containerEnv[k] = val;
      }
    }
    return containerEnv;
  }

  async ensureRunning() {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("Cloudflare Container binding is not attached to FabushiBackendContainer");
    }
    const timeoutMs = this.inactivityTimeoutMs();
    if (!container.running) {
      container.start({
        image: container.images.base,
        instance: this.env.CONTAINER_INSTANCE_TYPE || "basic",
        enableInternet: true,
        env: this.buildContainerEnv(),
      });
    }
    await container.setInactivityTimeout(timeoutMs);

    const port = container.getTcpPort(8080);
    let lastError;
    for (let attempt = 0; attempt < 90; attempt += 1) {
      try {
        const resp = await port.fetch("http://container/ready", {
          signal: AbortSignal.timeout(1500),
        });
        await resp.body?.cancel();
        if (resp.ok) {
          return;
        }
        lastError = new Error(`/ready returned HTTP ${resp.status}`);
      } catch (err) {
        lastError = err;
      }
      await scheduler.wait(300);
    }
    throw new Error("Fabushi container failed readiness probe on port 8080", { cause: lastError });
  }

  async fetch(request) {
    this.starting ??= this.ensureRunning().finally(() => {
      this.starting = undefined;
    });
    await this.starting;

    const url = new URL(request.url);
    url.protocol = "http:";
    url.host = "container";
    const forwarded = new Request(url, request);
    forwarded.headers.delete("host");
    return this.ctx.container.getTcpPort(8080).fetch(forwarded);
  }
}

export default {
  async fetch(request, env) {
    return handleRequest(request, fetch, "http://container", {
      ...env,
      BACKEND_MODE: "container",
    });
  },
};

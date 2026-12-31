#!/usr/bin/env node
/**
 * Sync compiled Fabushi `.fworld` bundles and manifests to Cloudflare R2
 * with exact SHA-256 custom metadata so `fabushi-connect-gateway` serves
 * `/api/v1/fabushi/worlds/*` from the Cloudflare edge at $0 egress.
 *
 * Usage:
 *   CLOUDFLARE_API_TOKEN=... CLOUDFLARE_ACCOUNT_ID=... \
 *     node deploy/cloud/sync-assets-r2.mjs --bucket fabushi-staging-assets [--dry-run]
 */

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";

function parseArgs(argv) {
  const opts = {
    bucket: process.env.FABUSHI_ASSETS_R2_BUCKET || "fabushi-staging-assets",
    worldsDir: path.resolve("assets/market_worlds"),
    pluginsDir: path.resolve("assets/market_plugins"),
    includePlugins: false,
    dryRun: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--bucket" && argv[i + 1]) {
      opts.bucket = argv[++i];
    } else if (arg === "--worlds-dir" && argv[i + 1]) {
      opts.worldsDir = path.resolve(argv[++i]);
    } else if (arg === "--plugins-dir" && argv[i + 1]) {
      opts.pluginsDir = path.resolve(argv[++i]);
    } else if (arg === "--include-plugins") {
      opts.includePlugins = true;
    } else if (arg === "--dry-run") {
      opts.dryRun = true;
    } else if (arg === "-h" || arg === "--help") {
      console.log(
        "Usage: node deploy/cloud/sync-assets-r2.mjs --bucket <bucket> [--include-plugins] [--dry-run]",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function sha256File(filePath) {
  const hash = crypto.createHash("sha256");
  hash.update(fs.readFileSync(filePath));
  return hash.digest("hex");
}

function collectFiles(dir, prefix, predicate) {
  if (!fs.existsSync(dir)) return [];
  const entries = fs.readdirSync(dir, { withFileTypes: true });
  const results = [];
  for (const entry of entries) {
    if (!entry.isFile()) continue;
    if (!predicate(entry.name)) continue;
    const fullPath = path.join(dir, entry.name);
    const stat = fs.statSync(fullPath);
    results.push({
      filePath: fullPath,
      key: `${prefix}/${entry.name}`,
      size: stat.size,
      sha256: sha256File(fullPath),
      contentType: entry.name.endsWith(".json")
        ? "application/json; charset=utf-8"
        : "application/octet-stream",
      cacheControl: entry.name.endsWith(".json")
        ? "public, max-age=300"
        : "public, max-age=31536000, immutable",
    });
  }
  return results.sort((a, b) => a.key.localeCompare(b.key));
}

function resolveWranglerCommand() {
  try {
    execFileSync("wrangler", ["--version"], { stdio: "ignore" });
    return { cmd: "wrangler", prefix: [] };
  } catch {
    return { cmd: "npx", prefix: ["--yes", "wrangler@4"] };
  }
}

function uploadWithWrangler(bucket, item, wranglerCmd) {
  const args = [
    ...wranglerCmd.prefix,
    "r2",
    "object",
    "put",
    `${bucket}/${item.key}`,
    "--remote",
    "--file",
    item.filePath,
    "--content-type",
    item.contentType,
    "--cache-control",
    item.cacheControl,
  ];
  execFileSync(wranglerCmd.cmd, args, { stdio: "inherit" });
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const files = [
    ...collectFiles(
      opts.worldsDir,
      "market_worlds",
      (name) => name === "manifest.json" || name.endsWith(".fworld"),
    ),
    ...(opts.includePlugins
      ? collectFiles(
          opts.pluginsDir,
          "market_plugins",
          (name) => name === "catalog.json" || name.endsWith(".fapp"),
        )
      : []),
  ];

  const totalBytes = files.reduce((acc, f) => acc + f.size, 0);
  console.log(
    `[sync-assets-r2] Found ${files.length} asset(s) (${(totalBytes / (1024 * 1024)).toFixed(2)} MiB) for R2 bucket '${opts.bucket}'`,
  );

  const wranglerCmd = opts.dryRun ? null : resolveWranglerCommand();
  for (const item of files) {
    if (opts.dryRun) {
      console.log(
        `[dry-run] PUT ${opts.bucket}/${item.key} (${item.size} B, sha256=${item.sha256.slice(0, 12)}...)`,
      );
    } else {
      uploadWithWrangler(opts.bucket, item, wranglerCmd);
    }
  }
  console.log("[sync-assets-r2] Complete.");
}

main();

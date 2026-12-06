#!/usr/bin/env node
/**
 * Fabushi Installable Mini-App CLI (`fabushi-app`)
 *
 * Zero-dependency Node 22 CLI for scaffolding, packing, signing, verifying,
 * inspecting (with Permission Diff Gate), and locally simulating `.fapp` packages.
 */

import fs from 'node:fs';
import path from 'node:path';
import { computePermissionDiff } from '../src/manifest.ts';
import {
  generateEd25519KeyPair,
  packFappFromDir,
  scaffoldFappProject,
  startDevSimulator,
  verifyFapp,
} from '../src/packager.ts';

function parseArgs(argv) {
  const positionals = [];
  const flags = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg.startsWith('--')) {
      const eq = arg.indexOf('=');
      if (eq !== -1) {
        flags[arg.slice(2, eq)] = arg.slice(eq + 1);
      } else {
        const key = arg.slice(2);
        const next = argv[i + 1];
        if (next !== undefined && !next.startsWith('--')) {
          flags[key] = next;
          i++;
        } else {
          flags[key] = true;
        }
      }
    } else {
      positionals.push(arg);
    }
  }
  return { positionals, flags };
}

function usage() {
  console.log(`Fabushi Mini-App SDK CLI (@fabushi/app-sdk v1.0.0)

Usage:
  fabushi-app init <dir> --id <com.example.app> [--name <Name>] [--author <Author>]
  fabushi-app keygen [--out <dir>] [--key-id <id>]
  fabushi-app pack <sourceDir> --out <file.fapp> [--key <priv.pem|hex>] [--key-id <id>]
  fabushi-app verify <file.fapp> [--pubkey <64-hex>] [--require-signature] [--json]
  fabushi-app inspect <file.fapp> [--diff-from <prev.fapp>] [--json]
  fabushi-app dev-sim <sourceDir|file.fapp> [--port <port>]
`);
}

async function main() {
  const { positionals, flags } = parseArgs(process.argv.slice(2));
  const cmd = positionals[0];

  if (!cmd || cmd === 'help' || flags.help) {
    usage();
    return;
  }

  if (cmd === 'init') {
    const dir = positionals[1];
    if (!dir) throw new Error('Missing target directory: fabushi-app init <dir> --id <com.example.app>');
    const id = typeof flags.id === 'string' ? flags.id : 'com.example.hello-fabushi';
    const name = typeof flags.name === 'string' ? flags.name : 'Hello Fabushi';
    const authorName = typeof flags.author === 'string' ? flags.author : 'Fabushi Developer';
    const manifest = scaffoldFappProject(dir, { id, name, authorName });
    console.log(`Scaffolded ${manifest.id}@${manifest.version} in ${path.resolve(dir)}`);
    return;
  }

  if (cmd === 'keygen') {
    const keyId = typeof flags['key-id'] === 'string' ? flags['key-id'] : 'fabushi-dev-key-1';
    const kp = generateEd25519KeyPair(keyId);
    if (typeof flags.out === 'string') {
      fs.mkdirSync(flags.out, { recursive: true });
      fs.writeFileSync(path.join(flags.out, `${keyId}.private.pem`), kp.privateKeyPem, { mode: 0o600 });
      fs.writeFileSync(path.join(flags.out, `${keyId}.public.hex`), kp.publicKeyHex + '\n', 'utf8');
      console.log(`Wrote Ed25519 keypair (${keyId}) to ${path.resolve(flags.out)}`);
      console.log(`Public key (hex): ${kp.publicKeyHex}`);
    } else {
      console.log(JSON.stringify({ keyId: kp.keyId, publicKeyHex: kp.publicKeyHex, privateKeyHex: kp.privateKeyHex }, null, 2));
    }
    return;
  }

  if (cmd === 'pack') {
    const sourceDir = positionals[1];
    if (!sourceDir) throw new Error('Missing source directory: fabushi-app pack <sourceDir> --out <file.fapp>');
    const outFile = typeof flags.out === 'string' ? flags.out : `${path.basename(path.resolve(sourceDir))}.fapp`;
    let privateKey;
    if (typeof flags.key === 'string') {
      privateKey = fs.existsSync(flags.key) ? fs.readFileSync(flags.key, 'utf8').trim() : flags.key;
    }
    const keyId = typeof flags['key-id'] === 'string' ? flags['key-id'] : undefined;
    const res = packFappFromDir(sourceDir, { privateKey, keyId });
    fs.mkdirSync(path.dirname(path.resolve(outFile)), { recursive: true });
    fs.writeFileSync(outFile, res.bytes);
    console.log(
      JSON.stringify(
        {
          out: path.resolve(outFile),
          appId: res.manifest.id,
          version: res.manifest.version,
          fileCount: res.fileCount,
          bytes: res.bytes.length,
          packageSha256: res.packageSha256,
          signed: Boolean(res.signature),
        },
        null,
        2,
      ),
    );
    return;
  }

  if (cmd === 'verify') {
    const file = positionals[1];
    if (!file) throw new Error('Missing .fapp path: fabushi-app verify <file.fapp>');
    const raw = fs.readFileSync(file);
    const trustedPublicKeys = typeof flags.pubkey === 'string' ? [flags.pubkey] : undefined;
    const report = verifyFapp(raw, {
      trustedPublicKeys,
      requireSignature: flags['require-signature'] === true,
    });
    if (flags.json) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      console.log(
        `${report.valid ? 'PASS' : 'FAIL'} ${report.manifest?.id ?? 'unknown'}@${report.manifest?.version ?? '?'} sha256=${report.packageSha256} signed=${report.signatureVerified}`,
      );
      for (const w of report.warnings) console.warn(`  WARN: ${w}`);
      for (const e of report.errors) console.error(`  ERR:  ${e}`);
    }
    if (!report.valid) process.exitCode = 1;
    return;
  }

  if (cmd === 'inspect') {
    const file = positionals[1];
    if (!file) throw new Error('Missing .fapp path: fabushi-app inspect <file.fapp>');
    const report = verifyFapp(fs.readFileSync(file));
    let permissionDiff;
    if (typeof flags['diff-from'] === 'string') {
      const prevReport = verifyFapp(fs.readFileSync(flags['diff-from']));
      if (!prevReport.manifest || !report.manifest) {
        throw new Error('Both packages must have valid manifests to compute --diff-from');
      }
      permissionDiff = computePermissionDiff(prevReport.manifest, report.manifest);
    }
    const output = permissionDiff ? { ...report, permissionDiff } : report;
    if (flags.json) {
      console.log(JSON.stringify(output, null, 2));
    } else {
      console.log(`App: ${report.manifest?.name ?? '?'} (${report.manifest?.id ?? '?'}@${report.manifest?.version ?? '?'})`);
      console.log(`Trust: ${report.manifest?.trustTier ?? '?'} | Signed: ${report.signatureVerified} | Valid: ${report.valid}`);
      console.log(`Package SHA-256: ${report.packageSha256}`);
      console.log(`Files (${report.files.length}):`);
      for (const f of report.files) console.log(`  - ${f.path} (${f.bytes}B)`);
      if (permissionDiff) {
        console.log(`Permission Diff (${permissionDiff.fromVersion} -> ${permissionDiff.toVersion}):`);
        console.log(`  requiresUserApproval: ${permissionDiff.requiresUserApproval}`);
        if (permissionDiff.addedRequired.length) console.log(`  + required: ${permissionDiff.addedRequired.join(', ')}`);
        if (permissionDiff.addedOptional.length) console.log(`  + optional: ${permissionDiff.addedOptional.join(', ')}`);
        if (permissionDiff.addedHosts.length) console.log(`  + hosts: ${permissionDiff.addedHosts.join(', ')}`);
      }
    }
    if (!report.valid) process.exitCode = 1;
    return;
  }

  if (cmd === 'dev-sim') {
    const target = positionals[1];
    if (!target) throw new Error('Missing source directory or .fapp file: fabushi-app dev-sim <path>');
    const port = typeof flags.port === 'string' ? Number(flags.port) : 4177;
    const handle = await startDevSimulator(target, port);
    console.log(`Fabushi Dev Simulator listening on ${handle.url}`);
    if (flags.once === true) {
      await handle.close();
      return;
    }
    process.on('SIGINT', async () => {
      await handle.close();
      process.exit(0);
    });
    return;
  }

  throw new Error(`Unknown command "${cmd}". Run "fabushi-app help" for usage.`);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exitCode = 1;
});

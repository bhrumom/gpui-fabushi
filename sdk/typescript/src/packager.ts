/**
 * Pure-Node `.fapp` Archive Builder, Verifier, Signer & Dev Simulator Helpers
 *
 * Zero external dependencies — built purely on Node 22 `node:crypto`, `node:zlib`,
 * `node:fs`, `node:path`, and `node:http`.
 *
 * Conforms 1:1 to `application/vnd.fabushi.app+zip` canonical contract:
 *  - Deterministic sorted ZIP archive (POSIX UTF-8 paths, fixed timestamp)
 *  - Zip-slip, symlink, duplicate entry, CRC-32, and zip-bomb (100:1 ratio & size caps) defenses
 *  - `integrity.sha256` constant-time verification over every non-meta file
 *  - `signature.ed25519` RFC 8032 Ed25519 signature over raw `integrity.sha256` bytes
 */

import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import zlib from 'node:zlib';
import {
  FABUSHI_APP_SCHEMA_V1,
  FABUSHI_DEFAULT_HOST_API_VERSION,
  isSafeRelativeArchivePath,
  validateManifest,
  type FabushiAppManifestV1,
} from './manifest.ts';
import { createUiSchema, validateUiSchema } from './ui_schema.ts';

export const FAPP_MIME_TYPE = 'application/vnd.fabushi.app+zip' as const;
export const FAPP_INTEGRITY_PATH = 'integrity.sha256' as const;
export const FAPP_SIGNATURE_PATH = 'signature.ed25519' as const;
export const FAPP_MANIFEST_PATH = 'manifest.json' as const;

export const FAPP_LIMITS = {
  maxFiles: 1024,
  maxCompressedArchiveBytes: 64 * 1024 * 1024,
  maxUncompressedArchiveBytes: 128 * 1024 * 1024,
  maxFileBytes: 32 * 1024 * 1024,
  maxCompressionRatio: 100,
  ratioCheckThresholdBytes: 1024 * 1024,
} as const;

const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const ED25519_PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex');
const WASM_MAGIC = Buffer.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

// IEEE 802.3 CRC-32 lookup table
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let j = 0; j < 8; j++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

export function crc32(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) {
    crc = (CRC32_TABLE[(crc ^ data[i]!) & 0xff]! ^ (crc >>> 8)) >>> 0;
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export function sha256Hex(data: Uint8Array | string): string {
  return crypto.createHash('sha256').update(data).digest('hex');
}

function constantTimeHexEqual(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  return crypto.timingSafeEqual(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'));
}

function lexCompare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

export interface FappSignatureDocument {
  algorithm: 'ed25519';
  keyId: string;
  publicKey: string;
  signature: string;
  signedTarget: 'integrity.sha256';
  signedAt: string;
}

export interface Ed25519KeyPairHex {
  keyId: string;
  publicKeyHex: string;
  privateKeyHex: string;
  privateKeyPem: string;
  publicKeyPem: string;
}

export function generateEd25519KeyPair(keyId = 'fabushi-dev-key-1'): Ed25519KeyPairHex {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const spkiDer = publicKey.export({ format: 'der', type: 'spki' });
  const pkcs8Der = privateKey.export({ format: 'der', type: 'pkcs8' });
  const rawPub = spkiDer.subarray(spkiDer.length - 32);
  const rawPriv = pkcs8Der.subarray(pkcs8Der.length - 32);
  return {
    keyId,
    publicKeyHex: rawPub.toString('hex'),
    privateKeyHex: rawPriv.toString('hex'),
    privateKeyPem: privateKey.export({ format: 'pem', type: 'pkcs8' }).toString(),
    publicKeyPem: publicKey.export({ format: 'pem', type: 'spki' }).toString(),
  };
}

function loadEd25519PrivateKey(input: string | Uint8Array | crypto.KeyObject): crypto.KeyObject {
  if (input instanceof crypto.KeyObject) return input;
  if (typeof input === 'string') {
    const trimmed = input.trim();
    if (trimmed.includes('-----BEGIN')) {
      return crypto.createPrivateKey(trimmed);
    }
    if (/^[0-9a-fA-F]{64}$/.test(trimmed)) {
      const der = Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(trimmed, 'hex')]);
      return crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
    }
    throw new Error('Ed25519 private key must be PKCS#8 PEM or 64-char hex seed');
  }
  if (input.byteLength === 32) {
    const der = Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(input)]);
    return crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
  }
  return crypto.createPrivateKey({ key: Buffer.from(input), format: 'der', type: 'pkcs8' });
}

function loadEd25519PublicKeyFromHex(publicKeyHex: string): crypto.KeyObject {
  if (!/^[0-9a-fA-F]{64}$/.test(publicKeyHex)) {
    throw new Error('Ed25519 publicKey must be a 64-character hex string');
  }
  const der = Buffer.concat([ED25519_SPKI_PREFIX, Buffer.from(publicKeyHex, 'hex')]);
  return crypto.createPublicKey({ key: der, format: 'der', type: 'spki' });
}

export function signIntegrityBytes(
  integrityBytes: Uint8Array,
  privateKeyInput: string | Uint8Array | crypto.KeyObject,
  keyId: string,
  signedAt = new Date().toISOString(),
): FappSignatureDocument {
  const privKey = loadEd25519PrivateKey(privateKeyInput);
  const pubKey = crypto.createPublicKey(privKey);
  const spkiDer = pubKey.export({ format: 'der', type: 'spki' });
  const publicKeyHex = spkiDer.subarray(spkiDer.length - 32).toString('hex');
  const signatureBytes = crypto.sign(null, Buffer.from(integrityBytes), privKey);
  return {
    algorithm: 'ed25519',
    keyId,
    publicKey: publicKeyHex,
    signature: signatureBytes.toString('hex'),
    signedTarget: 'integrity.sha256',
    signedAt,
  };
}

export function verifyEd25519Signature(
  integrityBytes: Uint8Array,
  sigDoc: FappSignatureDocument,
  trustedPublicKeys?: readonly string[],
): { ok: boolean; error?: string } {
  if (sigDoc.algorithm !== 'ed25519') {
    return { ok: false, error: `Unsupported signature algorithm "${String(sigDoc.algorithm)}"` };
  }
  if (sigDoc.signedTarget !== 'integrity.sha256') {
    return { ok: false, error: `Unexpected signedTarget "${String(sigDoc.signedTarget)}"` };
  }
  if (!/^[0-9a-fA-F]{64}$/.test(sigDoc.publicKey)) {
    return { ok: false, error: 'Malformed Ed25519 publicKey hex' };
  }
  if (!/^[0-9a-fA-F]{128}$/.test(sigDoc.signature)) {
    return { ok: false, error: 'Malformed Ed25519 signature hex' };
  }
  if (trustedPublicKeys && trustedPublicKeys.length > 0) {
    const normalized = sigDoc.publicKey.toLowerCase();
    const matched = trustedPublicKeys.some((k) => k.trim().toLowerCase() === normalized);
    if (!matched) {
      return { ok: false, error: `Public key ${sigDoc.publicKey.slice(0, 16)}… is not in trusted keyring` };
    }
  }
  try {
    const pubKey = loadEd25519PublicKeyFromHex(sigDoc.publicKey);
    const ok = crypto.verify(
      null,
      Buffer.from(integrityBytes),
      pubKey,
      Buffer.from(sigDoc.signature, 'hex'),
    );
    return ok ? { ok: true } : { ok: false, error: 'Ed25519 cryptographic signature verification failed' };
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : String(err) };
  }
}

export interface ZipFileEntry {
  path: string;
  data: Uint8Array;
}

/**
 * Writes a deterministic standard ZIP archive (sorted UTF-8 POSIX paths, fixed
 * DOS epoch timestamp 1980-01-01 00:00:00, DEFLATE/STORE with IEEE CRC-32).
 */
export function buildDeterministicZip(entries: readonly ZipFileEntry[]): Buffer {
  if (entries.length > FAPP_LIMITS.maxFiles) {
    throw new Error(`Archive exceeds max file count (${FAPP_LIMITS.maxFiles})`);
  }

  const seen = new Set<string>();
  const sorted = [...entries].sort((a, b) => lexCompare(a.path, b.path));
  let totalUncompressed = 0;

  for (const entry of sorted) {
    if (!isSafeRelativeArchivePath(entry.path)) {
      throw new Error(`Unsafe archive entry path: "${entry.path}"`);
    }
    if (seen.has(entry.path)) {
      throw new Error(`Duplicate archive entry path: "${entry.path}"`);
    }
    seen.add(entry.path);
    if (entry.data.byteLength > FAPP_LIMITS.maxFileBytes) {
      throw new Error(`File "${entry.path}" exceeds max file size (${FAPP_LIMITS.maxFileBytes}B)`);
    }
    totalUncompressed += entry.data.byteLength;
    if (totalUncompressed > FAPP_LIMITS.maxUncompressedArchiveBytes) {
      throw new Error(`Archive exceeds max uncompressed size (${FAPP_LIMITS.maxUncompressedArchiveBytes}B)`);
    }
  }

  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  for (const entry of sorted) {
    const nameBuf = Buffer.from(entry.path, 'utf8');
    const rawBuf = Buffer.from(entry.data);
    const checksum = crc32(rawBuf);

    let method = 0; // STORE
    let payload = rawBuf;
    if (rawBuf.length >= 64) {
      const deflated = zlib.deflateRawSync(rawBuf, { level: 6 });
      if (deflated.length < rawBuf.length) {
        method = 8; // DEFLATE
        payload = deflated;
      }
    }

    // Local File Header (30 bytes + name)
    const lfh = Buffer.alloc(30);
    lfh.writeUInt32LE(0x04034b50, 0);
    lfh.writeUInt16LE(20, 4); // version needed 2.0
    lfh.writeUInt16LE(0x0800, 6); // UTF-8 filename flag
    lfh.writeUInt16LE(method, 8);
    lfh.writeUInt16LE(0x0000, 10); // DOS time 00:00:00
    lfh.writeUInt16LE(0x0021, 12); // DOS date 1980-01-01
    lfh.writeUInt32LE(checksum, 14);
    lfh.writeUInt32LE(payload.length, 18);
    lfh.writeUInt32LE(rawBuf.length, 22);
    lfh.writeUInt16LE(nameBuf.length, 26);
    lfh.writeUInt16LE(0, 28); // extra len

    localParts.push(lfh, nameBuf, payload);

    // Central Directory File Header (46 bytes + name)
    const cdh = Buffer.alloc(46);
    cdh.writeUInt32LE(0x02014b50, 0);
    cdh.writeUInt16LE((3 << 8) | 20, 4); // Unix, ZIP 2.0
    cdh.writeUInt16LE(20, 6);
    cdh.writeUInt16LE(0x0800, 8); // UTF-8 flag
    cdh.writeUInt16LE(method, 10);
    cdh.writeUInt16LE(0x0000, 12);
    cdh.writeUInt16LE(0x0021, 14);
    cdh.writeUInt32LE(checksum, 16);
    cdh.writeUInt32LE(payload.length, 20);
    cdh.writeUInt32LE(rawBuf.length, 24);
    cdh.writeUInt16LE(nameBuf.length, 28);
    cdh.writeUInt16LE(0, 30); // extra len
    cdh.writeUInt16LE(0, 32); // comment len
    cdh.writeUInt16LE(0, 34); // disk start
    cdh.writeUInt16LE(0, 36); // internal attrs
    cdh.writeUInt32LE((0o100644 << 16) >>> 0, 38); // regular file rw-r--r--
    cdh.writeUInt32LE(offset, 42);

    centralParts.push(cdh, nameBuf);
    offset += 30 + nameBuf.length + payload.length;
  }

  const centralDir = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(sorted.length, 8);
  eocd.writeUInt16LE(sorted.length, 10);
  eocd.writeUInt32LE(centralDir.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  const out = Buffer.concat([...localParts, centralDir, eocd]);
  if (out.byteLength > FAPP_LIMITS.maxCompressedArchiveBytes) {
    throw new Error(
      `Compressed archive exceeds max size (${FAPP_LIMITS.maxCompressedArchiveBytes}B)`,
    );
  }
  return out;
}

/**
 * Safely parses a ZIP buffer with zip-slip, symlink, duplicate entry, CRC-32,
 * and zip-bomb ratio/size defenses.
 */
export function readSafeZip(archiveBytes: Uint8Array): Map<string, Buffer> {
  const buf = Buffer.from(archiveBytes);
  if (buf.length < 22) {
    throw new Error('Invalid ZIP archive: file too small');
  }
  if (buf.length > FAPP_LIMITS.maxCompressedArchiveBytes) {
    throw new Error(
      `ZIP archive exceeds max compressed size (${FAPP_LIMITS.maxCompressedArchiveBytes}B)`,
    );
  }

  // Locate End of Central Directory (EOCD)
  const minSearch = Math.max(0, buf.length - 22 - 65535);
  let eocdOffset = -1;
  for (let i = buf.length - 22; i >= minSearch; i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      const commentLen = buf.readUInt16LE(i + 20);
      if (i + 22 + commentLen === buf.length) {
        eocdOffset = i;
        break;
      }
    }
  }
  if (eocdOffset < 0) {
    throw new Error('Invalid ZIP archive: End of Central Directory record not found');
  }

  const diskNum = buf.readUInt16LE(eocdOffset + 4);
  const cdDisk = buf.readUInt16LE(eocdOffset + 6);
  if (diskNum !== 0 || cdDisk !== 0) {
    throw new Error('Multi-disk ZIP archives are not supported');
  }

  const entryCount = buf.readUInt16LE(eocdOffset + 10);
  const cdSize = buf.readUInt32LE(eocdOffset + 12);
  const cdOffset = buf.readUInt32LE(eocdOffset + 16);

  if (entryCount > FAPP_LIMITS.maxFiles) {
    throw new Error(`ZIP archive has ${entryCount} entries, exceeding max ${FAPP_LIMITS.maxFiles}`);
  }
  if (cdOffset + cdSize > eocdOffset) {
    throw new Error('Invalid ZIP archive: Central Directory bounds exceed archive');
  }

  const files = new Map<string, Buffer>();
  let totalUncompressed = 0;
  let pos = cdOffset;

  for (let i = 0; i < entryCount; i++) {
    if (pos + 46 > cdOffset + cdSize) {
      throw new Error('Truncated Central Directory entry');
    }
    if (buf.readUInt32LE(pos) !== 0x02014b50) {
      throw new Error(`Invalid Central Directory signature at offset ${pos}`);
    }

    const versionMadeBy = buf.readUInt16LE(pos + 4);
    const flags = buf.readUInt16LE(pos + 8);
    const method = buf.readUInt16LE(pos + 10);
    const expectedCrc = buf.readUInt32LE(pos + 16);
    const compressedSize = buf.readUInt32LE(pos + 20);
    const declaredUncompressedSize = buf.readUInt32LE(pos + 24);
    const nameLen = buf.readUInt16LE(pos + 28);
    const extraLen = buf.readUInt16LE(pos + 30);
    const commentLen = buf.readUInt16LE(pos + 32);
    const externalAttrs = buf.readUInt32LE(pos + 38);
    const localHeaderOffset = buf.readUInt32LE(pos + 42);

    if ((flags & 0x0001) !== 0) {
      throw new Error('Encrypted ZIP entries are not allowed in .fapp packages');
    }

    const nameEnd = pos + 46 + nameLen;
    if (nameEnd + extraLen + commentLen > cdOffset + cdSize) {
      throw new Error('Central Directory entry length out of bounds');
    }

    const rawName = buf.subarray(pos + 46, nameEnd).toString('utf8');
    pos = nameEnd + extraLen + commentLen;

    // Reject symlinks (Unix S_IFLNK = 0o120000) regardless of creatorOs (covers Unix=3, macOS=19, etc.)
    const unixMode = (externalAttrs >>> 16) & 0o170000;
    if (unixMode === 0o120000) {
      throw new Error(`Symlink entry rejected in .fapp archive: "${rawName}"`);
    }

    // Allow empty directory marker only if its path without trailing slash is safe
    if (rawName.endsWith('/')) {
      const dirPath = rawName.slice(0, -1);
      if (!isSafeRelativeArchivePath(dirPath)) {
        throw new Error(`Unsafe directory path in .fapp archive: "${rawName}"`);
      }
      if (declaredUncompressedSize !== 0 || compressedSize !== 0) {
        throw new Error(`Non-empty directory entry rejected: "${rawName}"`);
      }
      continue;
    }

    if (!isSafeRelativeArchivePath(rawName)) {
      throw new Error(`Zip-slip or unsafe path rejected: "${rawName}"`);
    }
    if (files.has(rawName)) {
      throw new Error(`Duplicate entry rejected in .fapp archive: "${rawName}"`);
    }
    if (declaredUncompressedSize > FAPP_LIMITS.maxFileBytes) {
      throw new Error(`Entry "${rawName}" exceeds max file size (${FAPP_LIMITS.maxFileBytes}B)`);
    }
    if (
      declaredUncompressedSize > FAPP_LIMITS.ratioCheckThresholdBytes &&
      (compressedSize === 0 ||
        declaredUncompressedSize / compressedSize > FAPP_LIMITS.maxCompressionRatio)
    ) {
      throw new Error(`Entry "${rawName}" rejected: suspicious zip-bomb compression ratio`);
    }

    if (localHeaderOffset + 30 > cdOffset) {
      throw new Error(`Local header offset out of bounds for "${rawName}"`);
    }
    if (buf.readUInt32LE(localHeaderOffset) !== 0x04034b50) {
      throw new Error(`Invalid local header signature for "${rawName}"`);
    }
    const localNameLen = buf.readUInt16LE(localHeaderOffset + 26);
    const localExtraLen = buf.readUInt16LE(localHeaderOffset + 28);
    const localNameEnd = localHeaderOffset + 30 + localNameLen;
    if (localNameEnd > cdOffset) {
      throw new Error(`Local header filename out of bounds for "${rawName}"`);
    }
    const localName = buf.subarray(localHeaderOffset + 30, localNameEnd).toString('utf8');
    if (localName !== rawName) {
      throw new Error(
        `Trojan-Zip differential rejected: local header name "${localName}" != central directory name "${rawName}"`,
      );
    }

    const dataStart = localNameEnd + localExtraLen;
    const dataEnd = dataStart + compressedSize;
    if (dataEnd > cdOffset) {
      throw new Error(`Compressed data out of bounds for "${rawName}"`);
    }
    const compressedSlice = buf.subarray(dataStart, dataEnd);

    let uncompressed: Buffer;
    if (method === 0) {
      uncompressed = Buffer.from(compressedSlice);
    } else if (method === 8) {
      const remainingBudget = Math.max(0, FAPP_LIMITS.maxUncompressedArchiveBytes - totalUncompressed);
      const ratioCap = Math.max(
        FAPP_LIMITS.ratioCheckThresholdBytes,
        compressedSize * FAPP_LIMITS.maxCompressionRatio,
      );
      const tightMaxOut = Math.min(FAPP_LIMITS.maxFileBytes, remainingBudget, ratioCap);
      try {
        uncompressed = zlib.inflateRawSync(compressedSlice, {
          maxOutputLength: tightMaxOut,
        });
      } catch (err) {
        throw new Error(
          `Failed to inflate "${rawName}" (corrupt stream or zip-bomb/size cap exceeded): ${
            err instanceof Error ? err.message : String(err)
          }`,
        );
      }
    } else {
      throw new Error(`Unsupported ZIP compression method ${method} for "${rawName}"`);
    }

    if (uncompressed.length !== declaredUncompressedSize) {
      throw new Error(
        `Uncompressed size mismatch for "${rawName}": actual ${uncompressed.length} != declared ${declaredUncompressedSize}`,
      );
    }
    if (uncompressed.length > FAPP_LIMITS.maxFileBytes) {
      throw new Error(`Inflated entry "${rawName}" exceeds max file size`);
    }
    if (
      uncompressed.length > FAPP_LIMITS.ratioCheckThresholdBytes &&
      (compressedSize === 0 ||
        uncompressed.length / compressedSize > FAPP_LIMITS.maxCompressionRatio)
    ) {
      throw new Error(`Inflated entry "${rawName}" rejected: exceeds 100:1 zip-bomb ratio limit`);
    }
    totalUncompressed += uncompressed.length;
    if (totalUncompressed > FAPP_LIMITS.maxUncompressedArchiveBytes) {
      throw new Error(
        `Archive total uncompressed size exceeds ${FAPP_LIMITS.maxUncompressedArchiveBytes}B`,
      );
    }

    const actualCrc = crc32(uncompressed);
    if (actualCrc !== expectedCrc) {
      throw new Error(`CRC-32 mismatch for "${rawName}"`);
    }

    files.set(rawName, uncompressed);
  }

  return files;
}

export function generateIntegrityText(files: ReadonlyMap<string, Uint8Array>): string {
  const paths = [...files.keys()]
    .filter((p) => p !== FAPP_INTEGRITY_PATH && p !== FAPP_SIGNATURE_PATH)
    .sort(lexCompare);
  return paths.map((p) => `${sha256Hex(files.get(p)!)}  ${p}\n`).join('');
}

export function verifyIntegrityText(
  integrityText: string,
  files: ReadonlyMap<string, Uint8Array>,
): { ok: boolean; errors: string[] } {
  const errors: string[] = [];
  const expectedMap = new Map<string, string>();
  const lines = integrityText.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (line === '') continue;
    const match = /^([0-9a-f]{64})  (.+)$/.exec(line);
    if (!match) {
      errors.push(`Malformed integrity.sha256 line ${i + 1}`);
      continue;
    }
    const [, digest, relPath] = match as unknown as [string, string, string];
    if (!isSafeRelativeArchivePath(relPath)) {
      errors.push(`Unsafe path in integrity.sha256: "${relPath}"`);
      continue;
    }
    if (relPath === FAPP_INTEGRITY_PATH || relPath === FAPP_SIGNATURE_PATH) {
      errors.push(`Meta file "${relPath}" must not appear in integrity.sha256`);
      continue;
    }
    if (expectedMap.has(relPath)) {
      errors.push(`Duplicate path in integrity.sha256: "${relPath}"`);
      continue;
    }
    expectedMap.set(relPath, digest);
  }

  for (const [relPath, bytes] of files.entries()) {
    if (relPath === FAPP_INTEGRITY_PATH || relPath === FAPP_SIGNATURE_PATH) continue;
    const expected = expectedMap.get(relPath);
    if (!expected) {
      errors.push(`Archive file "${relPath}" is missing from integrity.sha256`);
      continue;
    }
    const actual = sha256Hex(bytes);
    if (!constantTimeHexEqual(actual, expected)) {
      errors.push(`SHA-256 mismatch for "${relPath}" (tampered content detected)`);
    }
  }

  for (const relPath of expectedMap.keys()) {
    if (!files.has(relPath)) {
      errors.push(`integrity.sha256 lists missing file "${relPath}"`);
    }
  }

  return { ok: errors.length === 0, errors };
}

export interface PackFappOptions {
  privateKey?: string | Uint8Array | crypto.KeyObject;
  keyId?: string;
  signedAt?: string;
}

export interface PackFappResult {
  bytes: Buffer;
  packageSha256: string;
  manifest: FabushiAppManifestV1;
  integrityText: string;
  signature?: FappSignatureDocument;
  fileCount: number;
}

function collectDirectoryFiles(rootDir: string): Map<string, Buffer> {
  const result = new Map<string, Buffer>();
  const walk = (dir: string, relPrefix: string) => {
    const entries = fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => lexCompare(a.name, b.name));
    for (const ent of entries) {
      if (ent.name === '.DS_Store' || ent.name === '.git' || ent.name === 'node_modules') continue;
      const fullPath = path.join(dir, ent.name);
      const relPath = relPrefix ? `${relPrefix}/${ent.name}` : ent.name;
      if (ent.isSymbolicLink()) {
        throw new Error(`Symlinks are forbidden inside .fapp source tree: "${relPath}"`);
      }
      if (ent.isDirectory()) {
        walk(fullPath, relPath);
      } else if (ent.isFile()) {
        if (relPath === FAPP_INTEGRITY_PATH || relPath === FAPP_SIGNATURE_PATH) continue;
        result.set(relPath, fs.readFileSync(fullPath));
      }
    }
  };
  walk(rootDir, '');
  return result;
}

function staticScanFiles(
  manifest: FabushiAppManifestV1,
  files: ReadonlyMap<string, Buffer>,
): { errors: string[]; warnings: string[] } {
  const errors: string[] = [];
  const warnings: string[] = [];

  // Ensure declared entrypoints exist
  if (manifest.entry.logicWasm) {
    const wasmBytes = files.get(manifest.entry.logicWasm);
    if (!wasmBytes) {
      errors.push(`Declared entry.logicWasm "${manifest.entry.logicWasm}" not found in package`);
    } else if (wasmBytes.length < 8 || !wasmBytes.subarray(0, 8).equals(WASM_MAGIC)) {
      errors.push(`Declared entry.logicWasm "${manifest.entry.logicWasm}" is not a valid WebAssembly binary`);
    }
  }
  if (manifest.entry.uiSchema) {
    const schemaBytes = files.get(manifest.entry.uiSchema);
    if (!schemaBytes) {
      errors.push(`Declared entry.uiSchema "${manifest.entry.uiSchema}" not found in package`);
    } else {
      try {
        const parsed = JSON.parse(schemaBytes.toString('utf8'));
        const res = validateUiSchema(parsed);
        if (!res.valid) {
          errors.push(`Invalid uiSchema "${manifest.entry.uiSchema}": ${res.errors.join('; ')}`);
        }
      } catch (err) {
        errors.push(`Invalid JSON in "${manifest.entry.uiSchema}": ${err instanceof Error ? err.message : String(err)}`);
      }
    }
  }
  if (manifest.entry.webIndex && !files.has(manifest.entry.webIndex)) {
    errors.push(`Declared entry.webIndex "${manifest.entry.webIndex}" not found in package`);
  }
  if (manifest.icon && !files.has(manifest.icon)) {
    errors.push(`Declared icon "${manifest.icon}" not found in package`);
  }
  for (const skill of manifest.contributions.skills ?? []) {
    if (!files.has(skill.path)) {
      errors.push(`Declared skill "${skill.path}" not found in package`);
    }
  }
  for (const wf of manifest.contributions.workflows ?? []) {
    const wfBytes = files.get(wf.path);
    if (!wfBytes) {
      errors.push(`Declared workflow "${wf.path}" not found in package`);
    } else {
      try {
        JSON.parse(wfBytes.toString('utf8'));
      } catch {
        errors.push(`Workflow "${wf.path}" is not valid JSON`);
      }
    }
  }

  // Scan bundled HTML and Skills for obvious unsafe patterns
  for (const [relPath, bytes] of files.entries()) {
    if (relPath.endsWith('.html') || relPath.endsWith('.htm')) {
      const html = bytes.toString('utf8');
      if (/<script[^>]+src\s*=\s*["']http:\/\//i.test(html)) {
        errors.push(`Insecure cleartext remote script in "${relPath}"`);
      }
      if (/javascript:/i.test(html)) {
        warnings.push(`Suspicious javascript: URI found in "${relPath}"`);
      }
    }
    if (relPath.startsWith('skills/') && relPath.endsWith('.md')) {
      const md = bytes
        .toString('utf8')
        .replace(/[\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g, '');
      const dangerousPatterns = [
        /ignore\s+(?:all\s+)?(?:previous|prior)\s+instructions/i,
        /(?:curl|wget)\s+[^|\n]+\|\s*(?:sh|bash|zsh|python3?)/i,
        /\/etc\/passwd\b/i,
        /(?:~\/|\.\/|\/)?\.ssh\/id_/i,
      ];
      if (dangerousPatterns.some((re) => re.test(md))) {
        errors.push(`Skill static security scan blocked unsafe content in "${relPath}"`);
      }
    }
  }

  return { errors, warnings };
}

export function packFappFromEntries(
  rawFiles: ReadonlyMap<string, Uint8Array>,
  options: PackFappOptions = {},
): PackFappResult {
  const files = new Map<string, Buffer>();
  for (const [relPath, data] of rawFiles.entries()) {
    if (relPath === FAPP_INTEGRITY_PATH || relPath === FAPP_SIGNATURE_PATH) continue;
    if (!isSafeRelativeArchivePath(relPath)) {
      throw new Error(`Unsafe relative path: "${relPath}"`);
    }
    files.set(relPath, Buffer.from(data));
  }

  const manifestBytes = files.get(FAPP_MANIFEST_PATH);
  if (!manifestBytes) {
    throw new Error(`Missing required "${FAPP_MANIFEST_PATH}" in package`);
  }

  let parsedManifest: unknown;
  try {
    parsedManifest = JSON.parse(manifestBytes.toString('utf8'));
  } catch (err) {
    throw new Error(`Invalid manifest.json: ${err instanceof Error ? err.message : String(err)}`);
  }

  const validation = validateManifest(parsedManifest);
  if (!validation.valid || !validation.manifest) {
    throw new Error(
      `Manifest validation failed:\n${validation.errors.map((e) => `  - ${e.path}: ${e.message}`).join('\n')}`,
    );
  }
  const manifest = validation.manifest;

  const scan = staticScanFiles(manifest, files);
  if (scan.errors.length > 0) {
    throw new Error(`Package static check failed:\n${scan.errors.map((e) => `  - ${e}`).join('\n')}`);
  }

  const integrityText = generateIntegrityText(files);
  const integrityBytes = Buffer.from(integrityText, 'utf8');
  files.set(FAPP_INTEGRITY_PATH, integrityBytes);

  let signature: FappSignatureDocument | undefined;
  if (options.privateKey) {
    signature = signIntegrityBytes(
      integrityBytes,
      options.privateKey,
      options.keyId ?? manifest.author.publicKeyId ?? 'default',
      options.signedAt,
    );
    files.set(FAPP_SIGNATURE_PATH, Buffer.from(JSON.stringify(signature, null, 2) + '\n', 'utf8'));
  } else if (manifest.trustTier === 'official' || manifest.trustTier === 'verified') {
    throw new Error(
      `Signing key is required for trustTier "${manifest.trustTier}" (fail-closed policy)`,
    );
  }

  const zipEntries: ZipFileEntry[] = [...files.entries()].map(([p, data]) => ({ path: p, data }));
  const bytes = buildDeterministicZip(zipEntries);
  return {
    bytes,
    packageSha256: sha256Hex(bytes),
    manifest,
    integrityText,
    ...(signature ? { signature } : {}),
    fileCount: zipEntries.length,
  };
}

export function packFappFromDir(sourceDir: string, options: PackFappOptions = {}): PackFappResult {
  const files = collectDirectoryFiles(sourceDir);
  return packFappFromEntries(files, options);
}

export interface VerifyFappOptions {
  trustedPublicKeys?: readonly string[];
  requireSignature?: boolean;
}

export interface FappInspectReport {
  valid: boolean;
  packageSha256: string;
  manifest?: FabushiAppManifestV1;
  signature?: FappSignatureDocument;
  signatureVerified: boolean;
  files: Array<{ path: string; bytes: number; sha256: string }>;
  errors: string[];
  warnings: string[];
}

export function verifyFapp(
  fappBytes: Uint8Array,
  options: VerifyFappOptions = {},
): FappInspectReport {
  const packageSha256 = sha256Hex(fappBytes);
  const errors: string[] = [];
  const warnings: string[] = [];

  let files: Map<string, Buffer>;
  try {
    files = readSafeZip(fappBytes);
  } catch (err) {
    return {
      valid: false,
      packageSha256,
      signatureVerified: false,
      files: [],
      errors: [err instanceof Error ? err.message : String(err)],
      warnings,
    };
  }

  const fileList = [...files.entries()]
    .sort((a, b) => lexCompare(a[0], b[0]))
    .map(([p, data]) => ({ path: p, bytes: data.length, sha256: sha256Hex(data) }));

  // 1. Validate manifest.json
  const manifestBuf = files.get(FAPP_MANIFEST_PATH);
  let manifest: FabushiAppManifestV1 | undefined;
  if (!manifestBuf) {
    errors.push(`Missing required "${FAPP_MANIFEST_PATH}"`);
  } else {
    try {
      const parsed = JSON.parse(manifestBuf.toString('utf8'));
      const res = validateManifest(parsed);
      for (const w of res.warnings) warnings.push(`${w.path}: ${w.message}`);
      if (!res.valid || !res.manifest) {
        for (const e of res.errors) errors.push(`manifest.${e.path}: ${e.message}`);
      } else {
        manifest = res.manifest;
      }
    } catch (err) {
      errors.push(`Invalid manifest.json: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  // 2. Verify integrity.sha256 in constant time
  const integrityBuf = files.get(FAPP_INTEGRITY_PATH);
  if (!integrityBuf) {
    errors.push(`Missing required "${FAPP_INTEGRITY_PATH}"`);
  } else {
    const intCheck = verifyIntegrityText(integrityBuf.toString('utf8'), files);
    if (!intCheck.ok) {
      errors.push(...intCheck.errors);
    }
  }

  // 3. Verify signature.ed25519
  let signature: FappSignatureDocument | undefined;
  let signatureVerified = false;
  const sigBuf = files.get(FAPP_SIGNATURE_PATH);
  const mustSign =
    options.requireSignature === true ||
    manifest?.trustTier === 'official' ||
    manifest?.trustTier === 'verified';

  if (!sigBuf) {
    if (mustSign) {
      errors.push(
        `Missing required "${FAPP_SIGNATURE_PATH}" for trustTier "${manifest?.trustTier ?? 'unknown'}"`,
      );
    }
  } else if (integrityBuf) {
    try {
      signature = JSON.parse(sigBuf.toString('utf8')) as FappSignatureDocument;
      const sigRes = verifyEd25519Signature(integrityBuf, signature, options.trustedPublicKeys);
      if (sigRes.ok) {
        signatureVerified = true;
      } else {
        errors.push(sigRes.error ?? 'Signature verification failed');
      }
    } catch (err) {
      errors.push(`Malformed signature.ed25519: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  // 4. Static asset & security scan
  if (manifest) {
    const scan = staticScanFiles(manifest, files);
    errors.push(...scan.errors);
    warnings.push(...scan.warnings);
  }

  return {
    valid: errors.length === 0,
    packageSha256,
    ...(manifest ? { manifest } : {}),
    ...(signature ? { signature } : {}),
    signatureVerified,
    files: fileList,
    errors,
    warnings,
  };
}

export interface ScaffoldOptions {
  id: string;
  slug?: string;
  name: string;
  description?: string;
  authorName?: string;
}

export function scaffoldFappProject(targetDir: string, options: ScaffoldOptions): FabushiAppManifestV1 {
  const slug = options.slug ?? options.id.split('.').pop() ?? 'my-app';
  const manifest: FabushiAppManifestV1 = {
    schema: FABUSHI_APP_SCHEMA_V1,
    id: options.id,
    slug,
    name: options.name,
    version: '0.1.0',
    description: options.description ?? `${options.name} — Fabushi installable mini-app`,
    author: { name: options.authorName ?? 'Fabushi Developer' },
    license: 'MIT',
    iconEmoji: '✨',
    category: 'utilities',
    trustTier: 'localDev',
    minHostApi: FABUSHI_DEFAULT_HOST_API_VERSION,
    targetHostApi: FABUSHI_DEFAULT_HOST_API_VERSION,
    platforms: ['desktop', 'ios', 'android', 'web', 'extension'],
    entry: {
      uiSchema: 'ui/schema.json',
      webDir: 'ui/web',
      webIndex: 'ui/web/index.html',
    },
    capabilities: {
      required: ['theme.read', 'storage.local', 'ui.toast'],
      optional: ['storage.sync', 'ai.tools', 'ui.haptics'],
    },
    network: {
      allowHosts: [],
    },
    contributions: {
      navRail: [{ id: slug, title: options.name, icon: 'sparkles', order: 50 }],
      slashCommands: [{ command: `/${slug}`, description: `Open ${options.name}`, handler: 'open' }],
      messageCards: [{ cardType: `${slug}.summary`, title: options.name, schemaPath: 'ui/schema.json' }],
      skills: [{ slug, path: 'skills/SKILL.md' }],
      workflows: [{ id: `${slug}-daily`, path: 'workflows/daily.json' }],
    },
  };

  const uiSchema = createUiSchema(options.name, manifest.description)
    .header('hdr', options.name, 'Offline-first Fabushi Mini-App')
    .badge('tier', 'Local-First', 'success')
    .metricCard('count', 'Interactions', 0, 'Saved locally')
    .button('inc', 'Increment Counter', 'increment', { variant: 'primary' })
    .mainButton('Done', 'close')
    .build();

  const html = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>${options.name}</title>
  <style>
    body { font-family: system-ui, sans-serif; margin: 0; padding: 20px; background: #0b0e14; color: #f8fafc; }
    .card { max-width: 480px; margin: 0 auto; padding: 20px; border-radius: 14px; background: #151b26; border: 1px solid #263145; }
    button { background: #3b82f6; color: #fff; border: 0; border-radius: 8px; padding: 10px 16px; cursor: pointer; font-weight: 600; }
  </style>
</head>
<body>
  <div class="card">
    <h1>${options.name}</h1>
    <p id="status">Connected via fabushi.host.v1</p>
    <button id="ping">Send Host Toast</button>
  </div>
  <script>
    document.getElementById('ping').addEventListener('click', () => {
      const req = { protocol: 'fabushi.host.v1', id: 'dev-1', appId: ${JSON.stringify(options.id)}, method: 'ui.toast', params: { message: 'Hello from ${options.name}!', level: 'success' } };
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fabushiHost) {
        window.webkit.messageHandlers.fabushiHost.postMessage(req);
      } else if (window.FabushiNativeBridge) {
        window.FabushiNativeBridge.postMessage(JSON.stringify(req));
      } else if (window.parent && window.parent !== window) {
        window.parent.postMessage(req, '*');
      }
    });
  </script>
</body>
</html>
`;

  const skillMd = `# ${options.name} Skill\n\nProvides guided assistance for \`${options.id}\`.\n`;
  const workflowJson = JSON.stringify(
    {
      id: `${slug}-daily`,
      name: `${options.name} Daily Check`,
      trigger: 'manual',
      steps: [{ id: 'notify', action: 'ui.toast', params: { message: `${options.name} workflow complete` } }],
    },
    null,
    2,
  );

  fs.mkdirSync(path.join(targetDir, 'ui', 'web'), { recursive: true });
  fs.mkdirSync(path.join(targetDir, 'skills'), { recursive: true });
  fs.mkdirSync(path.join(targetDir, 'workflows'), { recursive: true });

  fs.writeFileSync(path.join(targetDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n', 'utf8');
  fs.writeFileSync(path.join(targetDir, 'ui', 'schema.json'), JSON.stringify(uiSchema, null, 2) + '\n', 'utf8');
  fs.writeFileSync(path.join(targetDir, 'ui', 'web', 'index.html'), html, 'utf8');
  fs.writeFileSync(path.join(targetDir, 'skills', 'SKILL.md'), skillMd, 'utf8');
  fs.writeFileSync(path.join(targetDir, 'workflows', 'daily.json'), workflowJson + '\n', 'utf8');

  return manifest;
}

const MIME_BY_EXT: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.htm': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.wasm': 'application/wasm',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.csv': 'text/csv; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
};

export function mimeTypeForPath(relPath: string): string {
  const ext = path.extname(relPath).toLowerCase();
  return MIME_BY_EXT[ext] ?? 'application/octet-stream';
}

export interface DevSimulatorHandle {
  url: string;
  port: number;
  close(): Promise<void>;
}

/**
 * Starts a local loopback (`127.0.0.1`) `.fapp` simulator server serving verified
 * `ui/web/*` assets with strict CSP + a host shell that speaks `fabushi.host.v1`.
 */
export async function startDevSimulator(
  sourcePath: string,
  port = 0,
): Promise<DevSimulatorHandle> {
  const stat = fs.statSync(sourcePath);
  let files: Map<string, Buffer>;
  if (stat.isFile()) {
    const raw = fs.readFileSync(sourcePath);
    const report = verifyFapp(raw);
    if (!report.valid || !report.manifest) {
      throw new Error(`Cannot simulate invalid .fapp: ${report.errors.join('; ')}`);
    }
    files = readSafeZip(raw);
  } else {
    files = collectDirectoryFiles(sourcePath);
  }

  const manifestBuf = files.get(FAPP_MANIFEST_PATH);
  if (!manifestBuf) throw new Error('Missing manifest.json');
  const manifestRes = validateManifest(JSON.parse(manifestBuf.toString('utf8')));
  if (!manifestRes.valid || !manifestRes.manifest) {
    throw new Error(`Invalid manifest.json: ${manifestRes.errors.map((e) => e.message).join('; ')}`);
  }
  const manifest = manifestRes.manifest;
  const webRoot = (manifest.entry.webDir ?? 'ui/web').replace(/\/+$/, '');
  const indexRel = manifest.entry.webIndex ?? `${webRoot}/index.html`;
  const csp =
    "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'none'; object-src 'none'; base-uri 'none';";

  const server = http.createServer((req, res) => {
    const reqUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (reqUrl.pathname === '/__fabushi/manifest.json') {
      res.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8' });
      res.end(JSON.stringify(manifest, null, 2));
      return;
    }
    if (reqUrl.pathname === '/') {
      const escapeHtml = (s: string) =>
        s
          .replace(/&/g, '&amp;')
          .replace(/</g, '&lt;')
          .replace(/>/g, '&gt;')
          .replace(/"/g, '&quot;')
          .replace(/'/g, '&#39;');
      const safeJson = (v: unknown) => JSON.stringify(v).replace(/</g, '\\u003c');
      const safeName = escapeHtml(manifest.name);
      const safeId = escapeHtml(manifest.id);
      const safeVersion = escapeHtml(manifest.version);
      const shell = `<!doctype html>
<html><head><meta charset="utf-8"><title>Fabushi Dev Simulator — ${safeName}</title>
<style>body{margin:0;font-family:system-ui,sans-serif;background:#090d16;color:#e2e8f0;display:flex;flex-direction:column;height:100vh}header{padding:10px 16px;background:#111827;border-bottom:1px solid #1f2937;display:flex;justify-content:space-between;align-items:center}iframe{flex:1;border:0;width:100%}</style>
</head><body>
<header><strong>Fabushi Dev Simulator · ${safeName} (${safeId}@${safeVersion})</strong><span id="log">Ready</span></header>
<iframe id="app" sandbox="allow-scripts allow-forms" src="/app/"></iframe>
<script>
const store = { local: {}, sync: {} };
const iframe = document.getElementById('app');
const logEl = document.getElementById('log');
window.addEventListener('message', (ev) => {
  if (!iframe || ev.source !== iframe.contentWindow) return;
  const m = ev.data;
  if (!m || m.protocol !== 'fabushi.host.v1' || !m.method) return;
  logEl.textContent = 'RPC: ' + m.method;
  let result = {};
  if (m.method === 'host.getCapabilities') result = { protocol: 'fabushi.host.v1', hostApiVersion: '1.0.0', platform: 'web', offlineMode: true, grantedCapabilities: ${safeJson(manifest.capabilities.required.concat(manifest.capabilities.optional))}, unsupportedCapabilities: [], allowedHosts: ${safeJson(manifest.network.allowHosts)}, aiToolsEnabled: true, takeoverActive: false };
  else if (m.method === 'storage.local.set') { Object.assign(store.local, m.params.items || {}); result = { updated: Object.keys(m.params.items || {}).length }; }
  else if (m.method === 'storage.local.get') { const items = {}; for (const k of (m.params.keys || [])) items[k] = store.local[k] ?? null; result = { items }; }
  else if (m.method === 'ui.toast') { logEl.textContent = 'Toast: ' + m.params.message; result = { shown: true }; }
  iframe.contentWindow.postMessage({ protocol: 'fabushi.host.v1', id: m.id, ok: true, result }, '*');
});
</script></body></html>`;
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(shell);
      return;
    }

    if (reqUrl.pathname.startsWith('/app/')) {
      const sub = reqUrl.pathname.slice('/app/'.length);
      const targetRel = sub === '' ? indexRel : `${webRoot}/${sub}`;
      if (!isSafeRelativeArchivePath(targetRel)) {
        res.writeHead(400, { 'Content-Type': 'text/plain; charset=utf-8' });
        res.end('Unsafe path');
        return;
      }
      const asset = files.get(targetRel);
      if (!asset) {
        res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
        res.end('Not found');
        return;
      }
      res.writeHead(200, {
        'Content-Type': mimeTypeForPath(targetRel),
        'Content-Security-Policy': csp,
        'X-Content-Type-Options': 'nosniff',
      });
      res.end(asset);
      return;
    }

    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end('Not found');
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', () => resolve());
  });

  const addr = server.address();
  const actualPort = typeof addr === 'object' && addr ? addr.port : port;
  return {
    url: `http://127.0.0.1:${actualPort}`,
    port: actualPort,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
      }),
  };
}

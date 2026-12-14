/**
 * Fabushi OAuth 2.1 Browser Crypto (Split-Key V2 Argon2id + HKDF-SHA256),
 * ISO/IEC 18004 QR Code (EC Level Q, V1-V20) SVG Renderer, and Desktop-Aligned Login Controller.
 *
 * Zero external dependencies / zero third-party CDNs — runs 100% locally inside the user's browser.
 */

export function blake2b(input, outlen = 64) {
  const IV_L = new Uint32Array([
    0xf3bcc908, 0x84caa73b, 0xfe94f82b, 0x5f1d36f1,
    0xade682d1, 0x2b3e6c1f, 0xfb41bd6b, 0x137e2179,
  ]);
  const IV_H = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ]);
  const SIGMA = new Uint8Array([
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3,
    11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4,
    7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8,
    9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13,
    2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9,
    12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11,
    13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10,
    6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5,
    10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0,
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3,
  ]);
  const hL = new Uint32Array(IV_L);
  const hH = new Uint32Array(IV_H);
  hL[0] ^= 0x01010000 ^ outlen;
  const vL = new Uint32Array(16);
  const vH = new Uint32Array(16);
  const mL = new Uint32Array(16);
  const mH = new Uint32Array(16);
  const block = new Uint8Array(128);
  const dv = new DataView(block.buffer);
  let tL = 0;
  let tH = 0;

  function gMix(a, b, c, d, ix, iy) {
    let al = vL[a], ah = vH[a], bl = vL[b], bh = vH[b];
    let cl = vL[c], ch = vH[c], dl = vL[d], dh = vH[d];
    let lo = (al + bl) >>> 0;
    ah = (ah + bh + (lo < al ? 1 : 0)) >>> 0; al = lo;
    lo = (al + mL[ix]) >>> 0;
    ah = (ah + mH[ix] + (lo < al ? 1 : 0)) >>> 0; al = lo;
    dl ^= al; dh ^= ah;
    { const tmp = dl; dl = dh; dh = tmp; }
    lo = (cl + dl) >>> 0;
    ch = (ch + dh + (lo < cl ? 1 : 0)) >>> 0; cl = lo;
    bl ^= cl; bh ^= ch;
    { const nl = ((bl >>> 24) | (bh << 8)) >>> 0, nh = ((bh >>> 24) | (bl << 8)) >>> 0; bl = nl; bh = nh; }
    lo = (al + bl) >>> 0;
    ah = (ah + bh + (lo < al ? 1 : 0)) >>> 0; al = lo;
    lo = (al + mL[iy]) >>> 0;
    ah = (ah + mH[iy] + (lo < al ? 1 : 0)) >>> 0; al = lo;
    dl ^= al; dh ^= ah;
    { const nl = ((dl >>> 16) | (dh << 16)) >>> 0, nh = ((dh >>> 16) | (dl << 16)) >>> 0; dl = nl; dh = nh; }
    lo = (cl + dl) >>> 0;
    ch = (ch + dh + (lo < cl ? 1 : 0)) >>> 0; cl = lo;
    bl ^= cl; bh ^= ch;
    { const nl = ((bh >>> 31) | (bl << 1)) >>> 0, nh = ((bl >>> 31) | (bh << 1)) >>> 0; bl = nl; bh = nh; }
    vL[a] = al; vH[a] = ah; vL[b] = bl; vH[b] = bh;
    vL[c] = cl; vH[c] = ch; vL[d] = dl; vH[d] = dh;
  }

  function compress(last) {
    for (let i = 0; i < 8; i++) {
      vL[i] = hL[i]; vH[i] = hH[i];
      vL[i + 8] = IV_L[i]; vH[i + 8] = IV_H[i];
    }
    vL[12] ^= tL; vH[12] ^= tH;
    if (last) { vL[14] = ~vL[14]; vH[14] = ~vH[14]; }
    for (let i = 0; i < 16; i++) {
      mL[i] = dv.getUint32(i * 8, true);
      mH[i] = dv.getUint32(i * 8 + 4, true);
    }
    for (let r = 0; r < 12; r++) {
      const s = r * 16;
      gMix(0, 4, 8, 12, SIGMA[s], SIGMA[s + 1]);
      gMix(1, 5, 9, 13, SIGMA[s + 2], SIGMA[s + 3]);
      gMix(2, 6, 10, 14, SIGMA[s + 4], SIGMA[s + 5]);
      gMix(3, 7, 11, 15, SIGMA[s + 6], SIGMA[s + 7]);
      gMix(0, 5, 10, 15, SIGMA[s + 8], SIGMA[s + 9]);
      gMix(1, 6, 11, 12, SIGMA[s + 10], SIGMA[s + 11]);
      gMix(2, 7, 8, 13, SIGMA[s + 12], SIGMA[s + 13]);
      gMix(3, 4, 9, 14, SIGMA[s + 14], SIGMA[s + 15]);
    }
    for (let i = 0; i < 8; i++) {
      hL[i] ^= vL[i] ^ vL[i + 8];
      hH[i] ^= vH[i] ^ vH[i + 8];
    }
  }

  let off = 0;
  const len = input.length;
  if (len === 0) {
    block.fill(0);
    compress(true);
  } else {
    while (off < len) {
      const n = Math.min(128, len - off);
      block.fill(0);
      block.set(input.subarray(off, off + n));
      off += n;
      const oldL = tL;
      tL = (tL + n) >>> 0;
      if (tL < oldL) tH = (tH + 1) >>> 0;
      compress(off >= len);
    }
  }
  const out = new Uint8Array(outlen);
  const obv = new DataView(out.buffer);
  const fullWords = Math.floor(outlen / 4);
  for (let i = 0; i < fullWords; i++) {
    obv.setUint32(i * 4, (i & 1) === 0 ? hL[i >> 1] : hH[i >> 1], true);
  }
  for (let i = fullWords * 4; i < outlen; i++) {
    const word = ((i >> 2) & 1) === 0 ? hL[i >> 3] : hH[i >> 3];
    out[i] = (word >>> ((i & 3) * 8)) & 0xff;
  }
  return out;
}

export function argon2id(passwordBytes, saltBytes, mCostKiB, tCost, pCost, outLen = 32) {
  function blake2bLong(input, outlen) {
    const buf = new Uint8Array(4 + input.length);
    new DataView(buf.buffer).setUint32(0, outlen, true);
    buf.set(input, 4);
    if (outlen <= 64) return blake2b(buf, outlen);
    const out = new Uint8Array(outlen);
    let v = blake2b(buf, 64);
    out.set(v.subarray(0, 32), 0);
    let pos = 32;
    let rem = outlen - 32;
    while (rem > 64) {
      v = blake2b(v, 64);
      out.set(v.subarray(0, 32), pos);
      pos += 32;
      rem -= 32;
    }
    out.set(blake2b(v, rem), pos);
    return out;
  }
  function u32le(n) {
    const b = new Uint8Array(4);
    new DataView(b.buffer).setUint32(0, n >>> 0, true);
    return b;
  }
  function concat(...arrs) {
    let total = 0;
    for (const a of arrs) total += a.length;
    const out = new Uint8Array(total);
    let o = 0;
    for (const a of arrs) { out.set(a, o); o += a.length; }
    return out;
  }

  const lanes = Math.max(1, Math.min(8, pCost | 0));
  const mKiB = Math.max(8 * lanes, Math.min(262144, mCostKiB | 0));
  const passes = Math.max(1, Math.min(20, tCost | 0));
  const segLen = Math.max(2, Math.floor(mKiB / (4 * lanes)));
  const laneLen = segLen * 4;
  const memBlocks = laneLen * lanes;
  const memL = new Uint32Array(memBlocks * 128);
  const memH = new Uint32Array(memBlocks * 128);

  const h0 = blake2b(
    concat(
      u32le(lanes), u32le(outLen), u32le(mKiB), u32le(passes), u32le(0x13), u32le(2),
      u32le(passwordBytes.length), passwordBytes,
      u32le(saltBytes.length), saltBytes,
      u32le(0), u32le(0),
    ),
    64,
  );

  for (let l = 0; l < lanes; l++) {
    for (let i = 0; i < 2; i++) {
      const blk = blake2bLong(concat(h0, u32le(i), u32le(l)), 1024);
      const dv = new DataView(blk.buffer, blk.byteOffset, 1024);
      const base = (l * laneLen + i) * 128;
      for (let k = 0; k < 128; k++) {
        memL[base + k] = dv.getUint32(k * 8, true);
        memH[base + k] = dv.getUint32(k * 8 + 4, true);
      }
    }
  }

  const rL = new Uint32Array(128), rH = new Uint32Array(128);
  const zL = new Uint32Array(128), zH = new Uint32Array(128);
  const addrL = new Uint32Array(128), addrH = new Uint32Array(128);
  const inpL = new Uint32Array(128), inpH = new Uint32Array(128);
  const zero = new Uint32Array(128);

  function fBlaMka(a, b, c, d) {
    let al = zL[a], ah = zH[a], bl = zL[b], bh = zH[b];
    let cl = zL[c], ch = zH[c], dl = zL[d], dh = zH[d];
    let a0, a1, b0, b1, p0, p1, p2, p3, mid, ml, mh, s1, s2, nl, nh;

    a0 = al & 0xffff; a1 = al >>> 16; b0 = bl & 0xffff; b1 = bl >>> 16;
    p0 = Math.imul(a0, b0) >>> 0; p1 = Math.imul(a1, b0) >>> 0;
    p2 = Math.imul(a0, b1) >>> 0; p3 = Math.imul(a1, b1) >>> 0;
    mid = ((p0 >>> 16) + (p1 & 0xffff) + (p2 & 0xffff)) >>> 0;
    ml = ((mid << 16) | (p0 & 0xffff)) >>> 0;
    mh = (p3 + (p1 >>> 16) + (p2 >>> 16) + (mid >>> 16)) >>> 0;
    mh = ((mh << 1) | (ml >>> 31)) >>> 0; ml = (ml << 1) >>> 0;
    s1 = (al + bl) >>> 0; s2 = (s1 + ml) >>> 0;
    ah = (ah + bh + mh + (s1 < al ? 1 : 0) + (s2 < s1 ? 1 : 0)) >>> 0; al = s2;
    dl ^= al; dh ^= ah; nl = dl; dl = dh; dh = nl;

    a0 = cl & 0xffff; a1 = cl >>> 16; b0 = dl & 0xffff; b1 = dl >>> 16;
    p0 = Math.imul(a0, b0) >>> 0; p1 = Math.imul(a1, b0) >>> 0;
    p2 = Math.imul(a0, b1) >>> 0; p3 = Math.imul(a1, b1) >>> 0;
    mid = ((p0 >>> 16) + (p1 & 0xffff) + (p2 & 0xffff)) >>> 0;
    ml = ((mid << 16) | (p0 & 0xffff)) >>> 0;
    mh = (p3 + (p1 >>> 16) + (p2 >>> 16) + (mid >>> 16)) >>> 0;
    mh = ((mh << 1) | (ml >>> 31)) >>> 0; ml = (ml << 1) >>> 0;
    s1 = (cl + dl) >>> 0; s2 = (s1 + ml) >>> 0;
    ch = (ch + dh + mh + (s1 < cl ? 1 : 0) + (s2 < s1 ? 1 : 0)) >>> 0; cl = s2;
    bl ^= cl; bh ^= ch;
    nl = ((bl >>> 24) | (bh << 8)) >>> 0; nh = ((bh >>> 24) | (bl << 8)) >>> 0;
    bl = nl; bh = nh;

    a0 = al & 0xffff; a1 = al >>> 16; b0 = bl & 0xffff; b1 = bl >>> 16;
    p0 = Math.imul(a0, b0) >>> 0; p1 = Math.imul(a1, b0) >>> 0;
    p2 = Math.imul(a0, b1) >>> 0; p3 = Math.imul(a1, b1) >>> 0;
    mid = ((p0 >>> 16) + (p1 & 0xffff) + (p2 & 0xffff)) >>> 0;
    ml = ((mid << 16) | (p0 & 0xffff)) >>> 0;
    mh = (p3 + (p1 >>> 16) + (p2 >>> 16) + (mid >>> 16)) >>> 0;
    mh = ((mh << 1) | (ml >>> 31)) >>> 0; ml = (ml << 1) >>> 0;
    s1 = (al + bl) >>> 0; s2 = (s1 + ml) >>> 0;
    ah = (ah + bh + mh + (s1 < al ? 1 : 0) + (s2 < s1 ? 1 : 0)) >>> 0; al = s2;
    dl ^= al; dh ^= ah;
    nl = ((dl >>> 16) | (dh << 16)) >>> 0; nh = ((dh >>> 16) | (dl << 16)) >>> 0;
    dl = nl; dh = nh;

    a0 = cl & 0xffff; a1 = cl >>> 16; b0 = dl & 0xffff; b1 = dl >>> 16;
    p0 = Math.imul(a0, b0) >>> 0; p1 = Math.imul(a1, b0) >>> 0;
    p2 = Math.imul(a0, b1) >>> 0; p3 = Math.imul(a1, b1) >>> 0;
    mid = ((p0 >>> 16) + (p1 & 0xffff) + (p2 & 0xffff)) >>> 0;
    ml = ((mid << 16) | (p0 & 0xffff)) >>> 0;
    mh = (p3 + (p1 >>> 16) + (p2 >>> 16) + (mid >>> 16)) >>> 0;
    mh = ((mh << 1) | (ml >>> 31)) >>> 0; ml = (ml << 1) >>> 0;
    s1 = (cl + dl) >>> 0; s2 = (s1 + ml) >>> 0;
    ch = (ch + dh + mh + (s1 < cl ? 1 : 0) + (s2 < s1 ? 1 : 0)) >>> 0; cl = s2;
    bl ^= cl; bh ^= ch;
    nl = ((bh >>> 31) | (bl << 1)) >>> 0; nh = ((bl >>> 31) | (bh << 1)) >>> 0;
    bl = nl; bh = nh;

    zL[a] = al; zH[a] = ah; zL[b] = bl; zH[b] = bh;
    zL[c] = cl; zH[c] = ch; zL[d] = dl; zH[d] = dh;
  }

  function permP(v0, v1, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15) {
    fBlaMka(v0, v4, v8, v12); fBlaMka(v1, v5, v9, v13);
    fBlaMka(v2, v6, v10, v14); fBlaMka(v3, v7, v11, v15);
    fBlaMka(v0, v5, v10, v15); fBlaMka(v1, v6, v11, v12);
    fBlaMka(v2, v7, v8, v13); fBlaMka(v3, v4, v9, v14);
  }

  function compress(xL, xH, xOff, yL, yH, yOff, oL, oH, oOff, xorOut) {
    for (let i = 0; i < 128; i++) {
      const vl = xL[xOff + i] ^ yL[yOff + i];
      const vh = xH[xOff + i] ^ yH[yOff + i];
      rL[i] = vl; rH[i] = vh; zL[i] = vl; zH[i] = vh;
    }
    for (let i = 0; i < 8; i++) {
      const b = i << 4;
      permP(b, b + 1, b + 2, b + 3, b + 4, b + 5, b + 6, b + 7, b + 8, b + 9, b + 10, b + 11, b + 12, b + 13, b + 14, b + 15);
    }
    for (let i = 0; i < 8; i++) {
      const b = i << 1;
      permP(b, b + 1, b + 16, b + 17, b + 32, b + 33, b + 48, b + 49, b + 64, b + 65, b + 80, b + 81, b + 96, b + 97, b + 112, b + 113);
    }
    if (xorOut) {
      for (let i = 0; i < 128; i++) { oL[oOff + i] ^= rL[i] ^ zL[i]; oH[oOff + i] ^= rH[i] ^ zH[i]; }
    } else {
      for (let i = 0; i < 128; i++) { oL[oOff + i] = rL[i] ^ zL[i]; oH[oOff + i] = rH[i] ^ zH[i]; }
    }
  }

  for (let pass = 0; pass < passes; pass++) {
    for (let slice = 0; slice < 4; slice++) {
      for (let lane = 0; lane < lanes; lane++) {
        const dataIndep = pass === 0 && slice < 2;
        let counter = 0;
        if (dataIndep) {
          inpL.fill(0); inpH.fill(0);
          inpL[0] = pass; inpL[1] = lane; inpL[2] = slice;
          inpL[3] = memBlocks; inpL[4] = passes; inpL[5] = 2;
        }
        const startIdx = pass === 0 && slice === 0 ? 2 : 0;
        for (let idx = startIdx; idx < segLen; idx++) {
          const curIdx = slice * segLen + idx;
          const prevIdx = curIdx === 0 ? laneLen - 1 : curIdx - 1;
          let j1, j2;
          if (dataIndep) {
            if ((idx & 127) === 0 || (startIdx === 2 && idx === 2)) {
              inpL[6] = ++counter;
              compress(zero, zero, 0, inpL, inpH, 0, addrL, addrH, 0, false);
              compress(zero, zero, 0, addrL, addrH, 0, addrL, addrH, 0, false);
            }
            const pos = idx & 127;
            j1 = addrL[pos]; j2 = addrH[pos];
          } else {
            const pOff = (lane * laneLen + prevIdx) * 128;
            j1 = memL[pOff]; j2 = memH[pOff];
          }
          const refLane = pass === 0 && slice === 0 ? lane : j2 % lanes;
          let refAreaSize;
          if (pass === 0) {
            if (slice === 0) refAreaSize = idx - 1;
            else if (refLane === lane) refAreaSize = slice * segLen + idx - 1;
            else refAreaSize = slice * segLen - (idx === 0 ? 1 : 0);
          } else {
            if (refLane === lane) refAreaSize = laneLen - segLen + idx - 1;
            else refAreaSize = laneLen - segLen - (idx === 0 ? 1 : 0);
          }
          const x = Math.floor((j1 * j1) / 4294967296);
          const y = Math.floor((refAreaSize * x) / 4294967296);
          const relPos = refAreaSize - 1 - y;
          const startPos = pass !== 0 && slice !== 3 ? (slice + 1) * segLen : 0;
          const refIdx = (startPos + relPos) % laneLen;
          compress(
            memL, memH, (lane * laneLen + prevIdx) * 128,
            memL, memH, (refLane * laneLen + refIdx) * 128,
            memL, memH, (lane * laneLen + curIdx) * 128,
            pass !== 0,
          );
        }
      }
    }
  }

  const fL = new Uint32Array(128), fH = new Uint32Array(128);
  for (let l = 0; l < lanes; l++) {
    const off = (l * laneLen + (laneLen - 1)) * 128;
    for (let i = 0; i < 128; i++) { fL[i] ^= memL[off + i]; fH[i] ^= memH[off + i]; }
  }
  const finalBytes = new Uint8Array(1024);
  const fdv = new DataView(finalBytes.buffer);
  for (let i = 0; i < 128; i++) {
    fdv.setUint32(i * 8, fL[i], true);
    fdv.setUint32(i * 8 + 4, fH[i], true);
  }
  return blake2bLong(finalBytes, outLen);
}

export async function deriveSplitKeyVerifierB64(password, authSaltB64, kdfParams) {
  const rawSalt = atob(String(authSaltB64 || "").trim());
  const saltBytes = new Uint8Array(rawSalt.length);
  for (let i = 0; i < rawSalt.length; i++) saltBytes[i] = rawSalt.charCodeAt(i);
  if (saltBytes.length !== 16) {
    throw new Error("Invalid split-key salt length");
  }
  const mCost = Number(kdfParams && kdfParams.m_cost_kib) || 65536;
  const tCost = Number(kdfParams && kdfParams.t_cost) || 3;
  const pCost = Number(kdfParams && kdfParams.p_cost) || 1;
  const pwBytes = new TextEncoder().encode(password);
  const masterKey = argon2id(pwBytes, saltBytes, mCost, tCost, pCost, 32);

  const hkdfKey = await crypto.subtle.importKey("raw", masterKey, "HKDF", false, ["deriveBits"]);
  const verifierBits = await crypto.subtle.deriveBits(
    {
      name: "HKDF",
      hash: "SHA-256",
      salt: new Uint8Array(0),
      info: new TextEncoder().encode("gpui-telegram/auth-verifier/v2"),
    },
    hkdfKey,
    256,
  );
  const verifierBytes = new Uint8Array(verifierBits);
  let bin = "";
  for (let i = 0; i < verifierBytes.length; i++) bin += String.fromCharCode(verifierBytes[i]);
  return btoa(bin);
}

// ISO/IEC 18004 QR Code Model 2 (Byte mode, EC Level Q, Versions 1..20)
export function encodeQrMatrix(text) {
  // [ecBytesPerBlock, g1DataBytes, g1Blocks, g2DataBytes, g2Blocks] for EC Level Q (V1..V20)
  const EC_Q_SPECS = [
    [13, 13, 1, 0, 0],
    [22, 22, 1, 0, 0],
    [18, 17, 2, 0, 0],
    [26, 24, 2, 0, 0],
    [18, 15, 2, 16, 2],
    [24, 19, 4, 0, 0],
    [18, 14, 2, 15, 4],
    [22, 18, 4, 19, 2],
    [20, 16, 4, 17, 4],
    [24, 19, 6, 20, 2],
    [28, 22, 4, 23, 4],
    [26, 20, 4, 21, 6],
    [24, 20, 8, 21, 4],
    [20, 16, 11, 17, 5],
    [30, 24, 5, 25, 7],
    [24, 19, 15, 20, 2],
    [28, 22, 1, 23, 15],
    [28, 22, 17, 23, 1],
    [26, 21, 17, 22, 4],
    [30, 24, 15, 25, 5],
  ];
  const ALIGN_POS = [
    [],
    [6, 18], [6, 22], [6, 26], [6, 30], [6, 34],
    [6, 22, 38], [6, 24, 42], [6, 26, 46], [6, 28, 50],
    [6, 30, 54], [6, 32, 58], [6, 34, 62],
    [6, 26, 46, 66], [6, 26, 48, 70], [6, 26, 50, 74],
    [6, 30, 54, 78], [6, 30, 56, 82], [6, 30, 58, 86], [6, 34, 62, 90],
  ];

  const dataBytes = new TextEncoder().encode(String(text || ""));
  let version = 0;
  let totalDataBytes = 0;
  for (let v = 1; v <= EC_Q_SPECS.length; v++) {
    const [, d1, b1, d2, b2] = EC_Q_SPECS[v - 1];
    const capBytes = d1 * b1 + d2 * b2;
    const countBits = v < 10 ? 8 : 16;
    const neededBits = 4 + countBits + dataBytes.length * 8;
    if (neededBits <= capBytes * 8) {
      version = v;
      totalDataBytes = capBytes;
      break;
    }
  }
  if (!version) throw new Error("QR payload exceeds V20 EC-Q capacity");

  // GF(256) with primitive polynomial 0x11d
  const gfExp = new Uint8Array(512);
  const gfLog = new Uint8Array(256);
  {
    let x = 1;
    for (let i = 0; i < 255; i++) {
      gfExp[i] = x;
      gfLog[x] = i;
      x <<= 1;
      if (x & 0x100) x ^= 0x11d;
    }
    for (let i = 255; i < 512; i++) gfExp[i] = gfExp[i - 255];
  }
  function rsMul(a, b) {
    return a === 0 || b === 0 ? 0 : gfExp[gfLog[a] + gfLog[b]];
  }
  function rsGenPoly(deg) {
    let poly = new Uint8Array([1]);
    for (let i = 0; i < deg; i++) {
      const next = new Uint8Array(poly.length + 1);
      const root = gfExp[i];
      for (let j = 0; j < poly.length; j++) {
        next[j] ^= poly[j];
        next[j + 1] ^= rsMul(poly[j], root);
      }
      poly = next;
    }
    return poly;
  }
  function rsEncode(data, ecLen) {
    const gen = rsGenPoly(ecLen);
    const out = new Uint8Array(data.length + ecLen);
    out.set(data, 0);
    for (let i = 0; i < data.length; i++) {
      const factor = out[i];
      if (factor !== 0) {
        for (let j = 1; j < gen.length; j++) {
          out[i + j] ^= rsMul(gen[j], factor);
        }
      }
    }
    return out.subarray(data.length);
  }

  // Build bit buffer (Byte mode = 0b0100)
  const bits = [];
  function pushBits(val, len) {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  }
  pushBits(0b0100, 4);
  pushBits(dataBytes.length, version < 10 ? 8 : 16);
  for (let i = 0; i < dataBytes.length; i++) pushBits(dataBytes[i], 8);
  const maxBits = totalDataBytes * 8;
  const term = Math.min(4, maxBits - bits.length);
  pushBits(0, term);
  while (bits.length % 8 !== 0) bits.push(0);
  const codewords = new Uint8Array(totalDataBytes);
  for (let i = 0; i < bits.length / 8; i++) {
    let byte = 0;
    for (let b = 0; b < 8; b++) byte = (byte << 1) | bits[i * 8 + b];
    codewords[i] = byte;
  }
  const pads = [0xec, 0x11];
  for (let i = bits.length / 8, p = 0; i < totalDataBytes; i++, p ^= 1) {
    codewords[i] = pads[p];
  }

  // Split into RS blocks & interleave
  const [ecLen, d1, b1, d2, b2] = EC_Q_SPECS[version - 1];
  const dataBlocks = [];
  const ecBlocks = [];
  let offset = 0;
  for (let i = 0; i < b1; i++) {
    const blk = codewords.subarray(offset, offset + d1);
    dataBlocks.push(blk);
    ecBlocks.push(rsEncode(blk, ecLen));
    offset += d1;
  }
  for (let i = 0; i < b2; i++) {
    const blk = codewords.subarray(offset, offset + d2);
    dataBlocks.push(blk);
    ecBlocks.push(rsEncode(blk, ecLen));
    offset += d2;
  }
  const interleaved = [];
  const maxDataLen = Math.max(d1, d2);
  for (let i = 0; i < maxDataLen; i++) {
    for (const blk of dataBlocks) if (i < blk.length) interleaved.push(blk[i]);
  }
  for (let i = 0; i < ecLen; i++) {
    for (const blk of ecBlocks) interleaved.push(blk[i]);
  }

  // Construct matrix
  const size = version * 4 + 17;
  const modules = new Uint8Array(size * size);
  const isFunc = new Uint8Array(size * size);
  function setFunc(x, y, dark) {
    if (x < 0 || y < 0 || x >= size || y >= size) return;
    modules[y * size + x] = dark ? 1 : 0;
    isFunc[y * size + x] = 1;
  }
  function drawFinder(cx, cy) {
    for (let dy = -4; dy <= 4; dy++) {
      for (let dx = -4; dx <= 4; dx++) {
        const dist = Math.max(Math.abs(dx), Math.abs(dy));
        const dark = dist !== 2 && dist !== 4;
        setFunc(cx + dx, cy + dy, dark);
      }
    }
  }
  drawFinder(3, 3);
  drawFinder(size - 4, 3);
  drawFinder(3, size - 4);

  // Timing patterns
  for (let i = 8; i < size - 8; i++) {
    setFunc(i, 6, i % 2 === 0);
    setFunc(6, i, i % 2 === 0);
  }
  // Dark module
  setFunc(8, size - 8, true);

  // Alignment patterns
  const centers = ALIGN_POS[version - 1];
  for (const cy of centers) {
    for (const cx of centers) {
      if (isFunc[cy * size + cx]) continue;
      for (let dy = -2; dy <= 2; dy++) {
        for (let dx = -2; dx <= 2; dx++) {
          const dist = Math.max(Math.abs(dx), Math.abs(dy));
          setFunc(cx + dx, cy + dy, dist !== 1);
        }
      }
    }
  }

  // Reserve format info cells
  for (let i = 0; i < 9; i++) {
    if (i !== 6) {
      isFunc[8 * size + i] = 1;
      isFunc[i * size + 8] = 1;
    }
  }
  for (let i = 0; i < 8; i++) {
    isFunc[8 * size + (size - 1 - i)] = 1;
    isFunc[(size - 1 - i) * size + 8] = 1;
  }
  // Version info (>= 7)
  if (version >= 7) {
    let rem = version;
    for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const vBits = (version << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const dark = ((vBits >>> i) & 1) !== 0;
      const a = size - 11 + (i % 3);
      const b = Math.floor(i / 3);
      setFunc(a, b, dark);
      setFunc(b, a, dark);
    }
  }

  // Place data bits zig-zag
  let bitIdx = 0;
  const totalBits = interleaved.length * 8;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let vert = 0; vert < size; vert++) {
      const upward = ((right + 1) & 2) === 0;
      const y = upward ? size - 1 - vert : vert;
      for (let j = 0; j < 2; j++) {
        const x = right - j;
        if (isFunc[y * size + x]) continue;
        let dark = false;
        if (bitIdx < totalBits) {
          dark = ((interleaved[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1) !== 0;
          bitIdx++;
        }
        modules[y * size + x] = dark ? 1 : 0;
      }
    }
  }

  function applyMask(mask, target) {
    for (let y = 0; y < size; y++) {
      for (let x = 0; x < size; x++) {
        if (isFunc[y * size + x]) continue;
        let inv = false;
        switch (mask) {
          case 0: inv = (x + y) % 2 === 0; break;
          case 1: inv = y % 2 === 0; break;
          case 2: inv = x % 3 === 0; break;
          case 3: inv = (x + y) % 3 === 0; break;
          case 4: inv = (Math.floor(y / 2) + Math.floor(x / 3)) % 2 === 0; break;
          case 5: inv = ((x * y) % 2) + ((x * y) % 3) === 0; break;
          case 6: inv = (((x * y) % 2) + ((x * y) % 3)) % 2 === 0; break;
          case 7: inv = (((x + y) % 2) + ((x * y) % 3)) % 2 === 0; break;
        }
        if (inv) target[y * size + x] ^= 1;
      }
    }
  }
  function drawFormat(mask, target) {
    // EC Level Q format indicator = 0b11
    const data = (0b11 << 3) | mask;
    let rem = data;
    for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
    const fmt = ((data << 10) | rem) ^ 0x5412;
    for (let i = 0; i <= 5; i++) target[i * size + 8] = (fmt >>> i) & 1;
    target[7 * size + 8] = (fmt >>> 6) & 1;
    target[8 * size + 8] = (fmt >>> 7) & 1;
    target[8 * size + 7] = (fmt >>> 8) & 1;
    for (let i = 9; i < 15; i++) target[8 * size + (14 - i)] = (fmt >>> i) & 1;
    for (let i = 0; i < 8; i++) target[8 * size + (size - 1 - i)] = (fmt >>> i) & 1;
    for (let i = 8; i < 15; i++) target[(size - 15 + i) * size + 8] = (fmt >>> i) & 1;
    target[(size - 8) * size + 8] = 1;
  }
  function penalty(m) {
    let score = 0;
    for (let y = 0; y < size; y++) {
      let runC = m[y * size], runL = 1;
      for (let x = 1; x < size; x++) {
        const c = m[y * size + x];
        if (c === runC) { runL++; if (runL === 5) score += 3; else if (runL > 5) score++; }
        else { runC = c; runL = 1; }
      }
    }
    for (let x = 0; x < size; x++) {
      let runC = m[x], runL = 1;
      for (let y = 1; y < size; y++) {
        const c = m[y * size + x];
        if (c === runC) { runL++; if (runL === 5) score += 3; else if (runL > 5) score++; }
        else { runC = c; runL = 1; }
      }
    }
    for (let y = 0; y < size - 1; y++) {
      for (let x = 0; x < size - 1; x++) {
        const c = m[y * size + x];
        if (c === m[y * size + x + 1] && c === m[(y + 1) * size + x] && c === m[(y + 1) * size + x + 1]) {
          score += 3;
        }
      }
    }
    let dark = 0;
    for (let i = 0; i < m.length; i++) dark += m[i];
    const ratio = Math.abs(Math.floor((dark * 100) / m.length) - 50);
    score += Math.floor(ratio / 5) * 10;
    return score;
  }

  let bestMask = 0;
  let bestScore = Infinity;
  let bestModules = null;
  for (let mask = 0; mask < 8; mask++) {
    const candidate = new Uint8Array(modules);
    applyMask(mask, candidate);
    drawFormat(mask, candidate);
    const s = penalty(candidate);
    if (s < bestScore) {
      bestScore = s;
      bestMask = mask;
      bestModules = candidate;
    }
  }
  return { size, version, mask: bestMask, modules: bestModules };
}

export function renderQrSvg(text, opts = {}) {
  const { size, modules } = encodeQrMatrix(text);
  const quiet = 3;
  const total = size + quiet * 2;
  let path = "";
  for (let y = 0; y < size; y++) {
    let x = 0;
    while (x < size) {
      if (modules[y * size + x]) {
        const start = x;
        while (x < size && modules[y * size + x]) x++;
        path += `M${start + quiet} ${y + quiet}h${x - start}v1h-${x - start}z`;
      } else {
        x++;
      }
    }
  }
  const badgeText = opts.badgeText || "";
  const badgeBg = opts.badgeBg || "#1677FF";
  let badgeSvg = "";
  if (badgeText) {
    const bw = Math.round(total * 0.17 * 10) / 10;
    const bx = (total - bw) / 2;
    const inner = bw * 0.78;
    const ix = (total - inner) / 2;
    const fontSize = inner * 0.62;
    badgeSvg =
      `<rect x="${bx}" y="${bx}" width="${bw}" height="${bw}" rx="${bw * 0.22}" fill="#FFFFFF"/>` +
      `<rect x="${ix}" y="${ix}" width="${inner}" height="${inner}" rx="${inner * 0.2}" fill="${badgeBg}"/>` +
      `<text x="${total / 2}" y="${total / 2 + fontSize * 0.35}" text-anchor="middle" fill="#FFFFFF" font-family="-apple-system,BlinkMacSystemFont,PingFang SC,sans-serif" font-weight="700" font-size="${fontSize}">${badgeText}</text>`;
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" width="184" height="184" shape-rendering="crispEdges" role="img" aria-label="QR Code"><rect width="${total}" height="${total}" fill="#FFFFFF"/><path d="${path}" fill="#000000"/>${badgeSvg}</svg>`;
}

function initFabushiOAuthLoginPage() {
  const root = document.getElementById("fb-oauth-root");
  if (!root) return;

  const txId = root.dataset.txId || "";
  const csrfToken = root.dataset.csrfToken || "";
  const pairToken = root.dataset.pairToken || "";
  let currentLang = (navigator.language || "zh-CN").toLowerCase().startsWith("zh") ? "zh" : "en";

  const I18N = {
    zh: {
      badge: "授权给",
      tabPwd: "密码登录",
      tabAlipay: "支付宝扫码",
      tabQr: "客户端扫码",
      pwdTitle: "登录 Fabushi 账号",
      userPh: "用户名或邮箱",
      pwdPh: "密码",
      tfaToggleShow: "填写两步验证云密码（如已开启）",
      tfaToggleHide: "隐藏两步验证密码",
      tfaPh: "两步验证云密码",
      submitIdle: "登录并继续",
      submitKdf: "正在安全验证密钥...",
      submitPost: "正在验证账号...",
      emptyErr: "请输入用户名和密码",
      kdfErr: "密钥派生失败，请重试",
      alipayTitle: "使用支付宝扫码登录",
      alipayWait: "请使用手机支付宝 App 扫码登录",
      alipayGen: "正在生成支付宝二维码...",
      alipayConfirmed: "支付宝扫码成功，正在完成 OAuth 授权绑定...",
      alipayExpired: "二维码已过期，请点击下方刷新",
      alipayFailed: "支付宝登录未完成，请点击下方刷新重试",
      alipayCancelled: "已取消支付宝授权，请点击下方刷新重试",
      alipayErr: "获取支付宝二维码失败，请重试",
      alipayOpen: "在浏览器打开支付宝授权",
      alipayRefresh: "刷新二维码",
      qrTitle: "使用 Fabushi 客户端确认",
      qrHint: "在已登录的 Fabushi 桌面/手机端扫描二维码或确认配对码",
      qrConfirmBtn: "我已在 Fabushi 确认",
      qrCopy: "复制配对链接",
      qrCopied: "已复制",
      qrConfirmed: "客户端已确认，正在跳转授权页...",
      langBtn: "EN",
      themeToLight: "日间",
      themeToDark: "夜间",
    },
    en: {
      badge: "Authorize",
      tabPwd: "Password",
      tabAlipay: "Alipay QR",
      tabQr: "App QR",
      pwdTitle: "Sign In to Fabushi",
      userPh: "Username or Email",
      pwdPh: "Password",
      tfaToggleShow: "Add 2FA cloud password (optional)",
      tfaToggleHide: "Hide 2FA password",
      tfaPh: "2FA Cloud Password",
      submitIdle: "Sign In & Continue",
      submitKdf: "Deriving Split-Key V2...",
      submitPost: "Signing in...",
      emptyErr: "Username and password are required",
      kdfErr: "Key derivation failed, please retry",
      alipayTitle: "Log in with Alipay QR",
      alipayWait: "Scan with the Alipay mobile app to sign in",
      alipayGen: "Generating Alipay QR...",
      alipayConfirmed: "Alipay verified! Linking OAuth session...",
      alipayExpired: "QR code expired — click Refresh below",
      alipayFailed: "Alipay sign-in did not complete — click Refresh below",
      alipayCancelled: "Alipay authorization was cancelled — click Refresh below",
      alipayErr: "Failed to load Alipay QR. Please retry.",
      alipayOpen: "Open Alipay Authorization in Browser",
      alipayRefresh: "Refresh QR Code",
      qrTitle: "Confirm in Fabushi App",
      qrHint: "Scan with an authenticated Fabushi desktop/mobile app or confirm the pairing token",
      qrConfirmBtn: "I've Confirmed in Fabushi",
      qrCopy: "Copy Pairing Link",
      qrCopied: "Copied",
      qrConfirmed: "Confirmed! Continuing to consent...",
      langBtn: "中文",
      themeToLight: "Day",
      themeToDark: "Night",
    },
  };

  function tr(key) {
    return (I18N[currentLang] && I18N[currentLang][key]) || I18N.zh[key] || key;
  }

  let currentTheme = "dark";
  try {
    const saved = localStorage.getItem("fabushi_oauth_theme");
    if (saved === "light" || saved === "dark") {
      currentTheme = saved;
    } else if (window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches) {
      currentTheme = "light";
    }
  } catch (_) {}

  function applyTheme() {
    document.documentElement.setAttribute("data-theme", currentTheme);
    const themeLabel = document.getElementById("fb-theme-label");
    if (themeLabel) {
      themeLabel.textContent = tr(currentTheme === "dark" ? "themeToLight" : "themeToDark");
    }
    const sunIcon = document.getElementById("fb-icon-sun");
    const moonIcon = document.getElementById("fb-icon-moon");
    if (sunIcon) sunIcon.style.display = currentTheme === "dark" ? "inline-block" : "none";
    if (moonIcon) moonIcon.style.display = currentTheme === "dark" ? "none" : "inline-block";
  }

  function applyI18n() {
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      const k = el.getAttribute("data-i18n");
      if (k) el.textContent = tr(k);
    });
    document.querySelectorAll("[data-i18n-ph]").forEach((el) => {
      const k = el.getAttribute("data-i18n-ph");
      if (k) el.setAttribute("placeholder", tr(k));
    });
    const langBtn = document.getElementById("fb-lang-btn");
    if (langBtn) langBtn.textContent = tr("langBtn");
    applyTheme();
  }

  // Run Argon2id in a Blob Web Worker so UI stays smooth; fall back to main thread if blocked.
  function deriveInWorker(password, authSaltB64, kdfParams) {
    return new Promise((resolve, reject) => {
      try {
        const workerCode =
          blake2b.toString() +
          "\n" +
          argon2id.toString() +
          "\n" +
          deriveSplitKeyVerifierB64.toString() +
          "\nself.onmessage = async (ev) => { try { const { password, authSaltB64, kdfParams } = ev.data; const v = await deriveSplitKeyVerifierB64(password, authSaltB64, kdfParams); self.postMessage({ ok: true, verifier: v }); } catch (e) { self.postMessage({ ok: false, error: String(e && e.message || e) }); } };";
        const blobUrl = URL.createObjectURL(
          new Blob([workerCode], { type: "application/javascript" }),
        );
        const w = new Worker(blobUrl);
        w.onmessage = (ev) => {
          URL.revokeObjectURL(blobUrl);
          w.terminate();
          if (ev.data && ev.data.ok) resolve(ev.data.verifier);
          else reject(new Error((ev.data && ev.data.error) || "Worker derivation failed"));
        };
        w.onerror = () => {
          URL.revokeObjectURL(blobUrl);
          w.terminate();
          deriveSplitKeyVerifierB64(password, authSaltB64, kdfParams).then(resolve, reject);
        };
        w.postMessage({ password, authSaltB64, kdfParams });
      } catch (_) {
        deriveSplitKeyVerifierB64(password, authSaltB64, kdfParams).then(resolve, reject);
      }
    });
  }

  function showError(msg) {
    const box = document.getElementById("fb-error-box");
    const txt = document.getElementById("fb-error-text");
    if (!box || !txt) return;
    if (msg) {
      txt.textContent = msg;
      box.hidden = false;
    } else {
      box.hidden = true;
    }
  }

  // Auto-expand 2FA field if server returned a 2FA error
  const existingErr = document.getElementById("fb-error-text");
  const tfaWrap = document.getElementById("fb-tfa-wrap");
  const tfaToggle = document.getElementById("fb-tfa-toggle");
  function setTfaOpen(open) {
    if (!tfaWrap || !tfaToggle) return;
    tfaWrap.hidden = !open;
    tfaToggle.setAttribute("data-i18n", open ? "tfaToggleHide" : "tfaToggleShow");
    tfaToggle.textContent = tr(open ? "tfaToggleHide" : "tfaToggleShow");
  }
  if (existingErr && /2FA|两步验证/i.test(existingErr.textContent || "")) {
    setTfaOpen(true);
  }
  if (tfaToggle) {
    tfaToggle.addEventListener("click", () => setTfaOpen(tfaWrap && tfaWrap.hidden));
  }

  // Password visibility toggle
  const pwdVisible = document.getElementById("fb-password-visible");
  const pwdEye = document.getElementById("fb-pwd-eye");
  if (pwdVisible && pwdEye) {
    pwdEye.addEventListener("click", () => {
      const nextType = pwdVisible.type === "password" ? "text" : "password";
      pwdVisible.type = nextType;
      pwdEye.setAttribute("aria-pressed", nextType === "text" ? "true" : "false");
    });
  }

  // Tab switching (Password | Alipay QR | App QR)
  const tabs = document.querySelectorAll("[data-fb-tab]");
  const panels = document.querySelectorAll("[data-fb-panel]");
  let alipayStarted = false;
  let alipayPollTimer = null;

  function setActiveTab(tabName) {
    tabs.forEach((btn) => {
      const active = btn.getAttribute("data-fb-tab") === tabName;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    panels.forEach((panel) => {
      panel.hidden = panel.getAttribute("data-fb-panel") !== tabName;
    });
    if (tabName === "alipay" && !alipayStarted) {
      startAlipayQr();
    }
  }
  tabs.forEach((btn) => {
    btn.addEventListener("click", () => setActiveTab(btn.getAttribute("data-fb-tab")));
  });

  // Tab 1: Split-Key V2 Password Login
  const loginForm = document.getElementById("fb-login-form");
  const submitBtn = document.getElementById("fb-submit-btn");
  const submitLabel = document.getElementById("fb-submit-label");
  const userInput = document.getElementById("fb-username");
  const pwdHidden = document.getElementById("fb-password-hidden");
  const verifierHidden = document.getElementById("fb-verifier-hidden");
  let isSubmitting = false;

  if (loginForm) {
    loginForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (isSubmitting) return;
      const uname = (userInput && userInput.value ? userInput.value : "").trim();
      const rawPwd = pwdVisible && pwdVisible.value ? pwdVisible.value : "";
      if (!uname || !rawPwd) {
        showError(tr("emptyErr"));
        return;
      }
      isSubmitting = true;
      showError("");
      if (submitBtn) submitBtn.disabled = true;
      if (submitLabel) submitLabel.textContent = tr("submitKdf");

      try {
        let submitSecret = rawPwd;
        let verifierVal = "";
        try {
          const kdfResp = await fetch(
            "/api/v1/auth/kdf-params?username=" + encodeURIComponent(uname),
            { credentials: "same-origin" },
          );
          if (kdfResp.ok) {
            const kdf = await kdfResp.json();
            if (kdf && kdf.auth_version === 2 && kdf.auth_salt_b64) {
              verifierVal = await deriveInWorker(rawPwd, kdf.auth_salt_b64, kdf.kdf_params || {});
              submitSecret = verifierVal;
            }
          }
        } catch (kdfErr) {
          isSubmitting = false;
          if (submitBtn) submitBtn.disabled = false;
          if (submitLabel) submitLabel.textContent = tr("submitIdle");
          showError(tr("kdfErr"));
          return;
        }

        if (submitLabel) submitLabel.textContent = tr("submitPost");
        if (pwdVisible) pwdVisible.removeAttribute("name");
        if (pwdHidden) {
          pwdHidden.disabled = false;
          pwdHidden.value = submitSecret;
        }
        if (verifierHidden) {
          verifierHidden.disabled = !verifierVal;
          verifierHidden.value = verifierVal;
        }
        loginForm.submit();
      } catch (err) {
        isSubmitting = false;
        if (submitBtn) submitBtn.disabled = false;
        if (submitLabel) submitLabel.textContent = tr("submitIdle");
        showError(String((err && err.message) || err));
      }
    });
  }

  window.addEventListener("pageshow", () => {
    isSubmitting = false;
    if (submitBtn) submitBtn.disabled = false;
    if (submitLabel) submitLabel.textContent = tr("submitIdle");
  });

  // Tab 2: Alipay QR Login -> bridges via /api/v1/auth/pair/accept into OAuth Consent!
  const alipayQrBox = document.getElementById("fb-alipay-qr");
  const alipayStatus = document.getElementById("fb-alipay-status");
  const alipayOpenBtn = document.getElementById("fb-alipay-open");
  const alipayRefreshBtn = document.getElementById("fb-alipay-refresh");
  const qrSubmitForm = document.getElementById("fb-qr-form");
  let qrTimer = null;
  let qrSubmitted = false;

  function stopAlipayPoll() {
    if (alipayPollTimer) {
      clearInterval(alipayPollTimer);
      alipayPollTimer = null;
    }
  }

  function stopQrPoll() {
    if (qrTimer) {
      clearInterval(qrTimer);
      qrTimer = null;
    }
  }

  function submitQrAuthOnce() {
    if (qrSubmitted) return;
    qrSubmitted = true;
    stopAlipayPoll();
    stopQrPoll();
    if (qrSubmitForm) qrSubmitForm.submit();
    else window.location.reload();
  }

  async function bridgeTokenToOAuth(sessionToken) {
    if (!pairToken || !sessionToken) return false;
    stopQrPoll();
    const accResp = await fetch("/api/v1/auth/pair/accept", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + sessionToken,
      },
      body: JSON.stringify({ pair_token: pairToken }),
    });
    if (!accResp.ok) return false;
    submitQrAuthOnce();
    return true;
  }

  async function startAlipayQr() {
    alipayStarted = true;
    stopAlipayPoll();
    if (alipayStatus) alipayStatus.textContent = tr("alipayGen");
    if (alipayQrBox) alipayQrBox.innerHTML = '<div class="qr-placeholder"><span class="alipay-badge-lg">支</span></div>';
    try {
      const resp = await fetch("/api/v1/auth/alipay/start", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      if (!resp.ok) {
        let errMsg = "";
        try {
          const ej = await resp.json();
          errMsg = (ej && (ej.message || ej.error)) || "";
        } catch (_) {}
        throw new Error(errMsg || "HTTP " + resp.status);
      }
      const data = await resp.json();
      const payload = data.qr_payload || data.auth_url || "";
      if (!payload || !data.attempt_id) throw new Error("Missing Alipay QR payload");
      if (alipayQrBox) {
        alipayQrBox.innerHTML = renderQrSvg(payload, { badgeText: "支", badgeBg: "#1677FF" });
      }
      if (alipayOpenBtn) {
        alipayOpenBtn.href = data.auth_url || payload;
        alipayOpenBtn.classList.remove("is-disabled");
      }
      if (alipayStatus) alipayStatus.textContent = tr("alipayWait");

      const attemptId = data.attempt_id;
      alipayPollTimer = setInterval(async () => {
        try {
          const pr = await fetch("/api/v1/auth/alipay/poll/" + encodeURIComponent(attemptId));
          if (!pr.ok) return;
          const pj = await pr.json();
          if (pj.status === "completed" && pj.token) {
            stopAlipayPoll();
            if (alipayStatus) alipayStatus.textContent = tr("alipayConfirmed");
            const ok = await bridgeTokenToOAuth(pj.token);
            if (!ok) showError("Alipay OAuth bridge failed. Please try password login.");
          } else if (pj.status === "expired") {
            stopAlipayPoll();
            if (alipayStatus) alipayStatus.textContent = pj.message || tr("alipayExpired");
          } else if (pj.status === "cancelled" || pj.status === "canceled") {
            stopAlipayPoll();
            if (alipayStatus) alipayStatus.textContent = pj.message || tr("alipayCancelled");
          } else if (pj.status === "failed") {
            stopAlipayPoll();
            if (alipayStatus) alipayStatus.textContent = pj.message || tr("alipayFailed");
          }
        } catch (_) {}
      }, 1500);
    } catch (err) {
      if (alipayStatus) {
        const msg = err && err.message && !/^HTTP \d+$/.test(err.message) ? err.message : "";
        alipayStatus.textContent = msg || tr("alipayErr");
      }
    }
  }
  if (alipayRefreshBtn) {
    alipayRefreshBtn.addEventListener("click", () => startAlipayQr());
  }

  // Tab 3: Fabushi App Pairing QR + auto-polling
  const appQrBox = document.getElementById("fb-app-qr");
  const appCopyBtn = document.getElementById("fb-app-copy");
  const appStatus = document.getElementById("fb-app-status");
  if (pairToken && appQrBox) {
    const pairUri = "tg://login?token=" + pairToken;
    try {
      appQrBox.innerHTML = renderQrSvg(pairUri, { badgeText: "F", badgeBg: "#1E6BFF" });
    } catch (_) {}
    if (appCopyBtn) {
      appCopyBtn.addEventListener("click", async () => {
        try {
          await navigator.clipboard.writeText(pairUri);
          appCopyBtn.textContent = tr("qrCopied");
          setTimeout(() => { appCopyBtn.textContent = tr("qrCopy"); }, 1800);
        } catch (_) {}
      });
    }
    qrTimer = setInterval(async () => {
      try {
        const r = await fetch(
          "/oauth/authorize/qr-poll?tx_id=" +
            encodeURIComponent(txId) +
            "&pair_token=" +
            encodeURIComponent(pairToken),
        );
        if (!r.ok) return;
        const j = await r.json();
        if (j.status === "confirmed") {
          if (appStatus) appStatus.textContent = tr("qrConfirmed");
          submitQrAuthOnce();
        }
      } catch (_) {}
    }, 2000);
  }

  window.addEventListener("pagehide", () => {
    stopAlipayPoll();
    stopQrPoll();
  });

  // Theme & Language toggle buttons
  const themeBtn = document.getElementById("fb-theme-btn");
  if (themeBtn) {
    themeBtn.addEventListener("click", () => {
      currentTheme = currentTheme === "dark" ? "light" : "dark";
      try {
        localStorage.setItem("fabushi_oauth_theme", currentTheme);
      } catch (_) {}
      applyTheme();
    });
  }
  const langBtn = document.getElementById("fb-lang-btn");
  if (langBtn) {
    langBtn.addEventListener("click", () => {
      currentLang = currentLang === "zh" ? "en" : "zh";
      applyI18n();
    });
  }
  applyI18n();
}

export function buildOAuthClientBrowserScript() {
  return [
    "(function(){",
    '"use strict";',
    blake2b.toString(),
    argon2id.toString(),
    deriveSplitKeyVerifierB64.toString(),
    encodeQrMatrix.toString(),
    renderQrSvg.toString(),
    initFabushiOAuthLoginPage.toString(),
    'if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", initFabushiOAuthLoginPage); else initFabushiOAuthLoginPage();',
    "})();",
  ].join("\n");
}

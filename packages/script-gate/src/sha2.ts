// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Synchronous FIPS 180-4 SHA-256, SHA-384 and SHA-512 over bytes. Constructors and
// conversions are captured at module load in intrinsics.ts; no method lookup is left.

import {
  arrayPush,
  bigIntAsUintN,
  NativeBigInt,
  NativeNumber,
  NativeUint8Array,
  NativeUint32Array,
  nativeBtoa,
  stringCharAt,
  stringCharCodeAt,
  stringFromCharCode,
} from "./intrinsics.ts";

export type Sha2Algorithm = "sha256" | "sha384" | "sha512";
type Sha2Spec = [number, number, number, number, number, bigint[], bigint[], number[]];

const K256_HEX =
  "428a2f9871374491b5c0fbcfe9b5dba53956c25b59f111f1923f82a4ab1c5ed5d807aa9812835b01243185be550c7dc372be5d7480deb1fe9bdc06a7c19bf174e49b69c1efbe47860fc19dc6240ca1cc2de92c6f4a7484aa5cb0a9dc76f988da983e5152a831c66db00327c8bf597fc7c6e00bf3d5a7914706ca63511429296727b70a852e1b21384d2c6dfc53380d13650a7354766a0abb81c2c92e92722c85a2bfe8a1a81a664bc24b8b70c76c51a3d192e819d6990624f40e3585106aa07019a4c1161e376c082748774c34b0bcb5391c0cb34ed8aa4a5b9cca4f682e6ff3748f82ee78a5636f84c878148cc7020890befffaa4506cebbef9a3f7c67178f2";
const K512_HEX =
  "428a2f98d728ae227137449123ef65cdb5c0fbcfec4d3b2fe9b5dba58189dbbc3956c25bf348b53859f111f1b605d019923f82a4af194f9bab1c5ed5da6d8118d807aa98a303024212835b0145706fbe243185be4ee4b28c550c7dc3d5ffb4e272be5d74f27b896f80deb1fe3b1696b19bdc06a725c71235c19bf174cf692694e49b69c19ef14ad2efbe4786384f25e30fc19dc68b8cd5b5240ca1cc77ac9c652de92c6f592b02754a7484aa6ea6e4835cb0a9dcbd41fbd476f988da831153b5983e5152ee66dfaba831c66d2db43210b00327c898fb213fbf597fc7beef0ee4c6e00bf33da88fc2d5a79147930aa72506ca6351e003826f142929670a0e6e7027b70a8546d22ffc2e1b21385c26c9264d2c6dfc5ac42aed53380d139d95b3df650a73548baf63de766a0abb3c77b2a881c2c92e47edaee692722c851482353ba2bfe8a14cf10364a81a664bbc423001c24b8b70d0f89791c76c51a30654be30d192e819d6ef5218d69906245565a910f40e35855771202a106aa07032bbd1b819a4c116b8d2d0c81e376c085141ab532748774cdf8eeb9934b0bcb5e19b48a8391c0cb3c5c95a634ed8aa4ae3418acb5b9cca4f7763e373682e6ff3d6b2b8a3748f82ee5defb2fc78a5636f43172f6084c87814a1f0ab728cc702081a6439ec90befffa23631e28a4506cebde82bde9bef9a3f7b2c67915c67178f2e372532bca273eceea26619cd186b8c721c0c207eada7dd6cde0eb1ef57d4f7fee6ed17806f067aa72176fba0a637dc5a2c898a6113f9804bef90dae1b710b35131c471b28db77f523047d8432caab7b40c724933c9ebe0a15c9bebc431d67c49c100d4c4cc5d4becb3e42b6597f299cfc657e2a5fcb6fab3ad6faec6c44198c4a475817";
const IV256_HEX = "6a09e667bb67ae853c6ef372a54ff53a510e527f9b05688c1f83d9ab5be0cd19";
const IV384_HEX =
  "cbbb9d5dc1059ed8629a292a367cd5079159015a3070dd17152fecd8f70e593967332667ffc00b318eb44a8768581511db0c2e0d64f98fa747b5481dbefa4fa4";
const IV512_HEX =
  "6a09e667f3bcc908bb67ae8584caa73b3c6ef372fe94f82ba54ff53a5f1d36f1510e527fade682d19b05688c2b3e6c1f1f83d9abfb41bd6b5be0cd19137e2179";

const K256 = parseHexUint32(K256_HEX);
const IV256 = parseHexUint32(IV256_HEX);
const K512 = parseHexWords(K512_HEX, 16);
const S512 = [1, 8, 7, 19, 61, 6, 28, 34, 39, 14, 18, 41];
const SHA384: Sha2Spec = [64, 128, 16, 80, 48, K512, parseHexWords(IV384_HEX, 16), S512];
const SHA512: Sha2Spec = [64, 128, 16, 80, 64, K512, parseHexWords(IV512_HEX, 16), S512];

function parseHexWords(text: string, digits: number): bigint[] {
  const out: bigint[] = [];
  for (let i = 0; i < text.length; i += digits) {
    let value = 0n;
    for (let j = 0; j < digits; j++) {
      const code = stringCharCodeAt(text, i + j);
      value = (value << 4n) | NativeBigInt(code <= 57 ? code - 48 : code - 87);
    }
    arrayPush(out, value);
  }
  return out;
}

function parseHexUint32(text: string): Uint32Array {
  const words = new NativeUint32Array(text.length / 8);
  for (let i = 0; i < words.length; i++) {
    let value = 0;
    for (let j = 0; j < 8; j++) {
      const code = stringCharCodeAt(text, i * 8 + j);
      value = ((value << 4) | (code <= 57 ? code - 48 : code - 87)) >>> 0;
    }
    words[i] = value;
  }
  return words;
}

const mask = (value: bigint, bits: number): bigint => bigIntAsUintN(bits, value);
const rotr = (value: bigint, shift: number, bits: number): bigint => {
  const k = NativeBigInt(shift);
  return mask((value >> k) | (value << (NativeBigInt(bits) - k)), bits);
};
const smallSigma = (
  value: bigint,
  shifts: readonly number[],
  offset: number,
  bits: number,
): bigint => {
  const third = NativeBigInt(shifts[offset + 2]!);
  const mixed = rotr(value, shifts[offset]!, bits) ^ rotr(value, shifts[offset + 1]!, bits);
  return mask(mixed ^ (value >> third), bits);
};
const bigSigma = (value: bigint, shifts: readonly number[], offset: number, bits: number): bigint =>
  rotr(value, shifts[offset]!, bits) ^
  rotr(value, shifts[offset + 1]!, bits) ^
  rotr(value, shifts[offset + 2]!, bits);

function sha256Digest(bytes: Uint8Array): Uint8Array {
  const h = new NativeUint32Array(IV256);
  const w = new NativeUint32Array(64);
  const compress = (block: Uint8Array, offset: number): void => {
    for (let i = 0; i < 16; i++) {
      const j = offset + i * 4;
      w[i] = (block[j]! << 24) | (block[j + 1]! << 16) | (block[j + 2]! << 8) | block[j + 3]!;
    }
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15]!;
      const y = w[i - 2]!;
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) | 0;
    }
    let a = h[0]!;
    let b = h[1]!;
    let c = h[2]!;
    let d = h[3]!;
    let e = h[4]!;
    let f = h[5]!;
    let g = h[6]!;
    let hh = h[7]!;
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + S1 + ch + K256[i]! + w[i]!) | 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) | 0;
      hh = g;
      g = f;
      f = e;
      e = (d + t1) | 0;
      d = c;
      c = b;
      b = a;
      a = (t1 + t2) | 0;
    }
    h[0] = (h[0]! + a) | 0;
    h[1] = (h[1]! + b) | 0;
    h[2] = (h[2]! + c) | 0;
    h[3] = (h[3]! + d) | 0;
    h[4] = (h[4]! + e) | 0;
    h[5] = (h[5]! + f) | 0;
    h[6] = (h[6]! + g) | 0;
    h[7] = (h[7]! + hh) | 0;
  };
  const full = bytes.length - (bytes.length % 64);
  for (let offset = 0; offset < full; offset += 64) compress(bytes, offset);
  const rest = bytes.length - full;
  const tail = new NativeUint8Array(rest < 56 ? 64 : 128);
  for (let i = 0; i < rest; i++) tail[i] = bytes[full + i]!;
  tail[rest] = 0x80;
  const bits = bytes.length * 8;
  const hi = (bits / 0x100000000) >>> 0;
  const lo = bits >>> 0;
  const end = tail.length - 8;
  tail[end] = hi >>> 24;
  tail[end + 1] = (hi >>> 16) & 0xff;
  tail[end + 2] = (hi >>> 8) & 0xff;
  tail[end + 3] = hi & 0xff;
  tail[end + 4] = lo >>> 24;
  tail[end + 5] = (lo >>> 16) & 0xff;
  tail[end + 6] = (lo >>> 8) & 0xff;
  tail[end + 7] = lo & 0xff;
  for (let offset = 0; offset < tail.length; offset += 64) compress(tail, offset);
  const out = new NativeUint8Array(32);
  for (let i = 0; i < 8; i++) {
    const word = h[i]!;
    out[i * 4] = (word >>> 24) & 0xff;
    out[i * 4 + 1] = (word >>> 16) & 0xff;
    out[i * 4 + 2] = (word >>> 8) & 0xff;
    out[i * 4 + 3] = word & 0xff;
  }
  return out;
}

function hash(bytes: Uint8Array, spec: Sha2Spec): Uint8Array {
  const bits = spec[0]!;
  const blockBytes = spec[1]!;
  const lengthBytes = spec[2]!;
  const rounds = spec[3]!;
  const outBytes = spec[4]!;
  const k = spec[5]!;
  const iv = spec[6]!;
  const shifts = spec[7]!;
  const h: bigint[] = [];
  for (let i = 0; i < 8; i++) arrayPush(h, iv[i]!);
  const w: bigint[] = [];
  for (let i = 0; i < rounds; i++) arrayPush(w, 0n);
  const wordBytes = bits / 8;
  const compress = (block: Uint8Array, offset: number): void => {
    for (let i = 0; i < 16; i++) {
      let value = 0n;
      const base = offset + i * wordBytes;
      for (let j = 0; j < wordBytes; j++)
        value = (value << 8n) | NativeBigInt(block[base + j] ?? 0);
      w[i] = value;
    }
    for (let i = 16; i < rounds; i++) {
      const mixed =
        smallSigma(w[i - 15]!, shifts, 0, bits) +
        w[i - 7]! +
        smallSigma(w[i - 2]!, shifts, 3, bits);
      w[i] = mask(w[i - 16]! + mixed, bits);
    }
    const v: bigint[] = [];
    for (let i = 0; i < 8; i++) arrayPush(v, h[i]!);
    for (let i = 0; i < rounds; i++) {
      const ch = (v[4]! & v[5]!) ^ (~v[4]! & v[6]!);
      const t1 = mask(v[7]! + bigSigma(v[4]!, shifts, 9, bits) + ch + k[i]! + w[i]!, bits);
      const maj = (v[0]! & v[1]!) ^ (v[0]! & v[2]!) ^ (v[1]! & v[2]!);
      const t2 = mask(bigSigma(v[0]!, shifts, 6, bits) + maj, bits);
      for (let j = 7; j > 4; j--) v[j] = v[j - 1]!;
      v[4] = mask(v[3]! + t1, bits);
      for (let j = 3; j > 0; j--) v[j] = v[j - 1]!;
      v[0] = mask(t1 + t2, bits);
    }
    for (let i = 0; i < 8; i++) h[i] = mask(h[i]! + v[i]!, bits);
  };
  const full = bytes.length - (bytes.length % blockBytes);
  for (let offset = 0; offset < full; offset += blockBytes) compress(bytes, offset);
  const rest = bytes.length - full;
  const tailLen = rest < blockBytes - lengthBytes ? blockBytes : blockBytes * 2;
  const tail = new NativeUint8Array(tailLen);
  for (let i = 0; i < rest; i++) tail[i] = bytes[full + i] ?? 0;
  tail[rest] = 0x80;
  const bitLength = NativeBigInt(bytes.length) * 8n;
  const end = tailLen - 8;
  for (let i = 0; i < 8; i++) {
    tail[end + i] = NativeNumber((bitLength >> NativeBigInt((7 - i) * 8)) & 0xffn);
  }
  compress(tail, 0);
  if (tailLen > blockBytes) compress(tail, blockBytes);
  const out = new NativeUint8Array(outBytes);
  for (let i = 0; i < outBytes; i++) {
    const word = h[(i / wordBytes) | 0]!;
    const shift = (wordBytes - 1 - (i % wordBytes)) * 8;
    out[i] = NativeNumber(mask(word >> NativeBigInt(shift), bits) & 0xffn);
  }
  return out;
}

export function sha2Digest(algorithm: Sha2Algorithm, bytes: Uint8Array): Uint8Array {
  if (algorithm === "sha256") return sha256Digest(bytes);
  if (algorithm === "sha384") return hash(bytes, SHA384);
  return hash(bytes, SHA512);
}

export function sha2Base64(algorithm: Sha2Algorithm, bytes: Uint8Array): string {
  const digest = sha2Digest(algorithm, bytes);
  let binary = "";
  for (let i = 0; i < digest.length; i++) binary += stringFromCharCode(digest[i] ?? 0);
  return nativeBtoa(binary);
}

export function sha2Hex(algorithm: Sha2Algorithm, bytes: Uint8Array): string {
  const digest = sha2Digest(algorithm, bytes);
  const digits = "0123456789abcdef";
  let out = "";
  for (let i = 0; i < digest.length; i++) {
    const byte = digest[i] ?? 0;
    out += stringCharAt(digits, byte >> 4) + stringCharAt(digits, byte & 0xf);
  }
  return out;
}

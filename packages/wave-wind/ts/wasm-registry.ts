// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Baked-wasm content index: fast exact-bytes buckets with an edge+SHA-256 fallback.

import { base64ToBytes, bytesToBase64 } from "./base64.ts";
import {
  bakedWasm,
  manifest as wasmBakeManifest,
  emptyModule as emptyWasmModule,
} from "./__ks_wasm_registry.js";

export const WASM_SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
export const WASM_SHA256_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
export const EMPTY_WASM_BYTES = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

export interface BakedWasmIndexEntry {
  url: string;
  sha256: string;
  bytes: Uint8Array | null;
}

let bakedWasmFpIndex: Map<string, BakedWasmIndexEntry[]> | null = null;

export function wasmSha256HexSync(bytes: Uint8Array): string {
  const h = new Uint32Array(WASM_SHA256_IV);
  const w = new Uint32Array(64);
  const compress = (block: Uint8Array, offset: number): void => {
    for (let i = 0; i < 16; i++) {
      const j = offset + i * 4;
      w[i] = (block[j] << 24) | (block[j + 1] << 16) | (block[j + 2] << 8) | block[j + 3];
    }
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15];
      const y = w[i - 2];
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) | 0;
    }
    let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + S1 + ch + WASM_SHA256_K[i] + w[i]) | 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) | 0;
      hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = b; b = a; a = (t1 + t2) | 0;
    }
    h[0] = (h[0] + a) | 0; h[1] = (h[1] + b) | 0; h[2] = (h[2] + c) | 0; h[3] = (h[3] + d) | 0;
    h[4] = (h[4] + e) | 0; h[5] = (h[5] + f) | 0; h[6] = (h[6] + g) | 0; h[7] = (h[7] + hh) | 0;
  };
  const full = bytes.length - (bytes.length % 64);
  for (let offset = 0; offset < full; offset += 64) compress(bytes, offset);
  const rest = bytes.length - full;
  const tail = new Uint8Array(rest < 56 ? 64 : 128);
  tail.set(bytes.subarray(full));
  tail[rest] = 0x80;
  const bits = bytes.length * 8;
  const hi = Math.floor(bits / 0x100000000);
  const lo = bits >>> 0;
  const end = tail.length - 8;
  tail[end] = hi >>> 24; tail[end + 1] = (hi >>> 16) & 0xff;
  tail[end + 2] = (hi >>> 8) & 0xff; tail[end + 3] = hi & 0xff;
  tail[end + 4] = lo >>> 24; tail[end + 5] = (lo >>> 16) & 0xff;
  tail[end + 6] = (lo >>> 8) & 0xff; tail[end + 7] = lo & 0xff;
  for (let offset = 0; offset < tail.length; offset += 64) compress(tail, offset);
  let hex = "";
  for (let i = 0; i < 8; i++) hex += (h[i] >>> 0).toString(16).padStart(8, "0");
  return hex;
}

export function wasmBytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

export function wasmEdgeB64(bytes: Uint8Array): string {
  return bytesToBase64(bytes);
}

export function wasmFastKey(u8: Uint8Array): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < u8.length; i++) {
    const b = u8[i];
    h1 = Math.imul(h1 ^ b, 0x01000193);
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) ^ (h1 >>> 13);
  }
  return `${u8.length}:${h1 >>> 0}:${h2 >>> 0}`;
}

export function getBakedWasmIndex(): Map<string, BakedWasmIndexEntry[]> {
  if (bakedWasmFpIndex) return bakedWasmFpIndex;
  const index = new Map<string, BakedWasmIndexEntry[]>();
  bakedWasmFpIndex = index;
  if (!wasmBakeManifest || typeof wasmBakeManifest !== "object") return index;
  for (const [url, e] of Object.entries(wasmBakeManifest)) {
    const decoded = e.bytesB64 ? base64ToBytes(e.bytesB64) : null;
    const key = decoded ? wasmFastKey(decoded) : `e:${e.size}:${e.head16}:${e.tail16}`;
    const entry: BakedWasmIndexEntry = { url, sha256: e.sha256, bytes: decoded };
    const list = index.get(key);
    if (list) list.push(entry);
    else index.set(key, [entry]);
  }
  return index;
}

export function matchBakedWasmByBytes(u8: Uint8Array): WebAssembly.Module | null {
  if (u8.length === EMPTY_WASM_BYTES.length && wasmBytesEqual(u8, EMPTY_WASM_BYTES)) {
    return emptyWasmModule;
  }
  const idx = getBakedWasmIndex();
  if (idx.size === 0) return null;
  // Fast O(1) exact-bytes bucket lookup first (zero SHA-256, zero edge collisions).
  const fastCandidates = idx.get(wasmFastKey(u8));
  if (fastCandidates) {
    for (const e of fastCandidates) {
      if (e.bytes && wasmBytesEqual(e.bytes, u8)) return bakedWasm[e.url] ?? null;
    }
  }
  // Fallback for large modules baked without inline bytesB64: edge key + SHA-256.
  const head = u8.subarray(0, Math.min(16, u8.length));
  const tail = u8.subarray(Math.max(0, u8.length - 16));
  const candidates = idx.get(`e:${u8.length}:${wasmEdgeB64(head)}:${wasmEdgeB64(tail)}`);
  if (!candidates || candidates.length === 0) return null;
  const digest = wasmSha256HexSync(u8);
  for (const e of candidates) {
    if (e.sha256 !== digest) continue;
    return bakedWasm[e.url] ?? null;
  }
  return null;
}

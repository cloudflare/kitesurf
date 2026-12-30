// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Matches page WebAssembly requests to baked modules by URL or byte content.

import { bakedWasm, manifest, emptyModule } from "./__ks_wasm_registry.js";
import type { BakedWasmModule } from "./__ks_wasm_registry.js";
import { sha256HexSync } from "./sha256.ts";
import { state } from "./state.ts";
import {
  base64ToBytes as b64ToBytes,
  bytesToBase64 as bytesToB64,
  responseArrayBuffer,
  responseBodyLocked,
  responseBodyUsed,
  responseEngineUrl,
  responseHeaderGet,
  responseStatus,
} from "./native-http.ts";

const EMPTY_WASM = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

const WASM_FINGERPRINT_EDGE_BYTES = 16;

interface DecodedEntry {
  url: string;
  sha256: string;
  bytes: Uint8Array | null;
}

// Entries keyed by size and both 16-byte edges, so a compile looks up its candidates instead of
// scanning a manifest that can hold thousands of spec-test modules.
let fingerprintIndex: Map<string, DecodedEntry[]> | null = null;

function fingerprintKey(size: number, head16: string, tail16: string): string {
  return size + ":" + head16 + ":" + tail16;
}

function decodedIndex(): Map<string, DecodedEntry[]> {
  if (fingerprintIndex) return fingerprintIndex;
  fingerprintIndex = new Map();
  for (const [url, e] of Object.entries(manifest)) {
    const key = fingerprintKey(e.size, e.head16, e.tail16);
    const entry = { url, sha256: e.sha256, bytes: e.bytesB64 ? b64ToBytes(e.bytesB64) : null };
    const list = fingerprintIndex.get(key);
    if (list) list.push(entry);
    else fingerprintIndex.set(key, [entry]);
  }
  return fingerprintIndex;
}

function toU8(src: unknown): Uint8Array | null {
  if (src instanceof Uint8Array) return src;
  if (src instanceof ArrayBuffer) return new Uint8Array(src);
  if (ArrayBuffer.isView(src)) {
    const view = src as ArrayBufferView;
    return new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
  }
  return null;
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

export function matchWasmByUrl(url: unknown): BakedWasmModule | null {
  if (typeof url !== "string" || url.length === 0) return null;
  if (Object.prototype.hasOwnProperty.call(bakedWasm, url)) {
    return bakedWasm[url];
  }
  try {
    const abs = new URL(url, state.pageUrl || undefined).toString();
    if (Object.prototype.hasOwnProperty.call(bakedWasm, abs)) {
      return bakedWasm[abs];
    }
  } catch {}
  return null;
}

export function validateStreamingResponse(response: unknown): Response {
  if (typeof response !== "object" || response === null) {
    throw new TypeError("WebAssembly.compileStreaming(): argument must be a Response");
  }
  const resp = response as Response;
  let status = 0;
  try {
    status = responseStatus(resp);
  } catch {
    throw new TypeError("WebAssembly.compileStreaming(): argument must be a Response");
  }
  if (status < 200 || status > 299) {
    throw new TypeError("WebAssembly.compileStreaming(): HTTP status code is not ok");
  }
  const contentType = responseHeaderGet(resp, "content-type");
  if (typeof contentType !== "string" || contentType.trim().toLowerCase() !== "application/wasm") {
    throw new TypeError("WebAssembly.compileStreaming(): Incorrect response MIME type");
  }
  if (responseBodyUsed(resp) || responseBodyLocked(resp)) {
    throw new TypeError("WebAssembly.compileStreaming(): Response body is already used");
  }
  return resp;
}

export async function matchWasmStreaming(response: unknown): Promise<BakedWasmModule | null> {
  const resp = validateStreamingResponse(response);
  const byUrl = matchWasmByUrl(responseEngineUrl(resp));
  if (!byUrl) return null;
  await responseArrayBuffer(resp);
  return byUrl;
}

function fingerprintCandidates(u8: Uint8Array): DecodedEntry[] {
  const index = decodedIndex();
  if (index.size === 0) return [];
  const head = u8.subarray(0, Math.min(WASM_FINGERPRINT_EDGE_BYTES, u8.length));
  const tail = u8.subarray(Math.max(0, u8.length - WASM_FINGERPRINT_EDGE_BYTES));
  return index.get(fingerprintKey(u8.length, bytesToB64(head), bytesToB64(tail))) ?? [];
}

export function matchWasmByBytesSync(src: unknown): BakedWasmModule | null {
  const u8 = toU8(src);
  if (!u8) return null;
  if (u8.length === EMPTY_WASM.length && bytesEqual(u8, Uint8Array.from(EMPTY_WASM))) {
    return emptyModule;
  }
  const candidates = fingerprintCandidates(u8);
  if (candidates.length === 0) return null;
  // The prefilter shares size and both edges; confirm the complete bytes by
  // digest, which this synchronous path cannot compute with crypto.subtle.
  const digest = sha256HexSync(u8);
  for (const e of candidates) {
    if (e.bytes && !bytesEqual(e.bytes, u8)) continue;
    if (e.sha256 !== digest) continue;
    return bakedWasm[e.url] ?? null;
  }
  return null;
}

export async function matchWasmByBytes(src: unknown): Promise<BakedWasmModule | null> {
  const u8 = toU8(src);
  if (!u8) return null;
  if (u8.length === EMPTY_WASM.length && bytesEqual(u8, Uint8Array.from(EMPTY_WASM))) {
    return emptyModule;
  }
  const candidates = fingerprintCandidates(u8);
  if (candidates.length === 0) return null;
  const copy = new Uint8Array(u8);
  const digest = await crypto.subtle.digest("SHA-256", copy.buffer);
  const d8 = new Uint8Array(digest);
  const WASM_DIGEST_HEX_RADIX = 16;
  const WASM_DIGEST_HEX_BYTE_WIDTH = 2;
  let hex = "";
  for (let i = 0; i < d8.length; i++) {
    hex += d8[i].toString(WASM_DIGEST_HEX_RADIX).padStart(WASM_DIGEST_HEX_BYTE_WIDTH, "0");
  }
  for (const e of candidates) {
    if (e.sha256 === hex) return bakedWasm[e.url] ?? null;
  }
  return null;
}

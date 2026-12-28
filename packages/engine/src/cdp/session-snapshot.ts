// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Saves a drop-v8 page's live state to R2 and resumes it into a fresh isolate.

import type { Protocol } from "devtools-protocol";
import { entryToCdp, setCdpCookie } from "../cookies.ts";
import {
  createWaveWindHotSwapStub,
  exportCachedGaleShaders,
  originOf,
  recordGaleShaders,
  type PageScriptStub,
} from "../eval/page-script.ts";
import type { WasmBake, WasmBakeManifestEntry } from "../eval/prefetch-wasm.ts";
import { withTimeout } from "../eval/page-renderer.ts";
import { isRecord, isStringArray } from "../guards.ts";
import { localStorageOrigin } from "../state/local-storage.ts";
import type { LocalStorageOp } from "../state/local-storage.ts";
import { cookieKeyFor } from "./cookie-jar-registry.ts";
import type { DispatchCtx } from "./dispatch.ts";
import { makeFrameInfo } from "./frames.ts";
import { effectiveExtraHeaders } from "./network.ts";
import {
  installUpstreamEventHandler,
  recordDocumentEntry,
  retargetStorageCopiesForHotSwap,
} from "./page.ts";
import { disposeStub, retireStub } from "./page-script-generation.ts";
import { stubQueryDom } from "./page-session.ts";
import type { QueryDomResult } from "./page-session.ts";
import { wakeSceneStream } from "./scene-stream.ts";
import { jarForTarget, localStorageForTarget, sessionStorageForTarget } from "./target.ts";
import type { TargetState } from "./types.ts";

const SESSION_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const SNAPSHOT_FORMAT_VERSION = 1;
const CHUNK_BYTES = 1024 * 1024;
const RPC_TIMEOUT_MS = 15_000;

type SnapshotEnv = DispatchCtx["env"] & { SESSION_SNAPSHOTS?: R2Bucket };

interface StoredWasmSnap {
  ok: boolean;
  nextId: number;
  records: Array<Record<string, unknown>>;
  memories: Array<{ key: string; byteLength: number; resizable?: boolean }>;
  globals: Array<{ key: string; value: unknown }>;
  tables: Array<{ key: string; length: number; entries: Array<[number, unknown]> }>;
  tableFns: Array<{ id: number; tableKey: string; index: number }>;
  usedBakeUrls: string[];
  totalMemoryBytes: number;
}

interface SessionSnapshotManifest {
  version: number;
  sessionId: string;
  url: string;
  memBytes: number;
  seq: number;
  timerClockAt: number;
  smoothFrameMs: number;
  ticksSinceClockMove: number;
  width: number;
  height: number;
  galeShaders: Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }>;
  cookies: unknown[];
  localStorage: Array<[string, string]>;
  sessionStorage: Array<[string, string]>;
  wasmHandles: number;
  wasmBakeFiles: Array<{ url: string; key: string }>;
  wasmBakeManifest: Record<string, WasmBakeManifestEntry>;
  wasmSnap: StoredWasmSnap | null;
  extraModuleFiles: Array<{ key: string; r2Key: string }>;
  wasmMemFiles: Record<string, string>;
}

type ChunkReader = (
  offset: number,
  length: number,
) => Promise<{ bytes?: Uint8Array; zero?: boolean; length?: number } | null>;

export interface SaveSessionResult {
  saved: boolean;
  sessionId?: string;
  url?: string;
  memBytes?: number;
  compressedBytes?: number;
  wasmHandles?: number;
  ms: number;
  error?: string;
}

export interface ResumeSessionResult {
  resumed: boolean;
  sessionId?: string;
  url?: string;
  memBytes?: number;
  wasmHandles?: number;
  reattached?: number;
  ms: number;
  error?: string;
}

export function isValidSessionId(id: string): boolean {
  return SESSION_ID_RE.test(id);
}

function snapshotBucket(ctx: DispatchCtx): R2Bucket | undefined {
  return (ctx.env as SnapshotEnv).SESSION_SNAPSHOTS;
}

function finiteOr(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

async function collectStream(stream: ReadableStream<Uint8Array>): Promise<Uint8Array> {
  const reader = stream.getReader();
  const parts: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value && value.byteLength > 0) {
        parts.push(value);
        total += value.byteLength;
      }
    }
  } finally {
    reader.releaseLock();
  }
  const out = new Uint8Array(total);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.byteLength;
  }
  return out;
}

export async function gzipChunks(chunks: Uint8Array[]): Promise<Uint8Array> {
  const source = new ReadableStream<Uint8Array>({
    start(controller: ReadableStreamDefaultController<Uint8Array>): void {
      for (const chunk of chunks) controller.enqueue(chunk);
      controller.close();
    },
  });
  return collectStream(source.pipeThrough<Uint8Array>(new CompressionStream("gzip")));
}

export async function gunzipBytes(bytes: Uint8Array): Promise<Uint8Array> {
  const source = new ReadableStream<Uint8Array>({
    start(controller: ReadableStreamDefaultController<Uint8Array>): void {
      controller.enqueue(bytes);
      controller.close();
    },
  });
  return collectStream(source.pipeThrough<Uint8Array>(new DecompressionStream("gzip")));
}

function packSparseRecord(offset: number, bytes: Uint8Array): Uint8Array {
  const record = new Uint8Array(8 + bytes.byteLength);
  const view = new DataView(record.buffer);
  view.setUint32(0, offset, true);
  view.setUint32(4, bytes.byteLength, true);
  record.set(bytes, 8);
  return record;
}

// Streams a gzipped sparse-record R2 body directly into `onRecord` without buffering the whole
// decompressed image in the parent Worker's heap.
async function streamGunzipSparseRecords(
  obj: R2ObjectBody,
  onRecord: (offset: number, bytes: Uint8Array) => Promise<void>,
): Promise<void> {
  const source: ReadableStream<Uint8Array> =
    obj.body && typeof (obj.body as { pipeThrough?: unknown }).pipeThrough === "function"
      ? (obj.body as ReadableStream<Uint8Array>)
      : new ReadableStream<Uint8Array>({
          async start(controller) {
            controller.enqueue(new Uint8Array(await obj.arrayBuffer()));
            controller.close();
          },
        });
  const decompressed = source.pipeThrough<Uint8Array>(new DecompressionStream("gzip"));
  const reader = decompressed.getReader();
  let buf: Uint8Array = new Uint8Array(0);
  const append = (chunk: Uint8Array): void => {
    if (buf.byteLength === 0) {
      buf = chunk;
      return;
    }
    const merged = new Uint8Array(buf.byteLength + chunk.byteLength);
    merged.set(buf, 0);
    merged.set(chunk, buf.byteLength);
    buf = merged;
  };
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (value && value.byteLength > 0) append(value);
      while (buf.byteLength >= 8) {
        const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
        const offset = view.getUint32(0, true);
        const length = view.getUint32(4, true);
        if (buf.byteLength < 8 + length) break;
        const payload = buf.slice(8, 8 + length);
        buf = buf.subarray(8 + length);
        await onRecord(offset, payload);
      }
      if (done) break;
    }
    if (buf.byteLength !== 0) {
      throw new Error("truncated or trailing bytes in sparse memory stream");
    }
  } finally {
    reader.releaseLock();
  }
}

// Reads a memory in CHUNK_BYTES steps and packs each non-zero chunk as a sparse record.
async function readSparseRecords(
  byteLength: number,
  read: ChunkReader,
  label: string,
): Promise<Uint8Array[]> {
  const total = Number.isFinite(byteLength) ? Math.max(0, Math.floor(byteLength)) : 0;
  const records: Uint8Array[] = [];
  let offset = 0;
  while (offset < total) {
    const length = Math.min(CHUNK_BYTES, total - offset);
    const chunk = await read(offset, length);
    if (chunk?.zero === true) {
      const skip = typeof chunk.length === "number" && chunk.length > 0 ? chunk.length : length;
      offset += skip;
      continue;
    }
    const bytes = chunk?.bytes;
    if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
      throw new Error(`${label} returned no bytes at offset ${offset}`);
    }
    records.push(packSparseRecord(offset, bytes));
    offset += bytes.byteLength;
  }
  return records;
}

async function takeGaleEmitted(
  ps: PageScriptStub,
): Promise<Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }>> {
  try {
    const done = await withTimeout(
      stubQueryDom(ps, "takeGaleEmitted", {}),
      RPC_TIMEOUT_MS,
      "session snapshot takeGaleEmitted",
    );
    return Array.isArray(done?.emitted) ? done.emitted : [];
  } catch {
    return [];
  }
}

function storedWasmSnap(snap: QueryDomResult<"snapshotWasmState">): StoredWasmSnap {
  const memories = Array.isArray(snap.memories) ? snap.memories : [];
  return {
    ok: snap.ok === true,
    nextId: finiteOr(snap.nextId, 1),
    records: Array.isArray(snap.records) ? snap.records : [],
    memories: memories.map((m) => ({
      key: m.key,
      byteLength: finiteOr(m.byteLength, 0),
      ...(m.resizable === true ? { resizable: true } : {}),
    })),
    globals: Array.isArray(snap.globals) ? snap.globals : [],
    tables: Array.isArray(snap.tables) ? snap.tables : [],
    tableFns: Array.isArray(snap.tableFns) ? snap.tableFns : [],
    usedBakeUrls: Array.isArray(snap.usedBakeUrls) ? snap.usedBakeUrls : [],
    totalMemoryBytes: finiteOr(snap.totalMemoryBytes, 0),
  };
}

async function saveBakedWasm(
  bucket: R2Bucket,
  prefix: string,
  bake: WasmBake | null,
): Promise<Array<{ url: string; key: string }>> {
  const files: Array<{ url: string; key: string }> = [];
  if (!bake) return files;
  let i = 0;
  for (const [url, bytes] of Object.entries(bake.modules)) {
    const key = `${prefix}/wasm/bake_${i}.wasm`;
    await bucket.put(key, new Uint8Array(bytes));
    files.push({ url, key });
    i += 1;
  }
  return files;
}

async function saveWasmSnapFiles(
  bucket: R2Bucket,
  oldPs: PageScriptStub,
  prefix: string,
  wasmSnap: QueryDomResult<"snapshotWasmState">,
): Promise<{
  extraModuleFiles: Array<{ key: string; r2Key: string }>;
  wasmMemFiles: Record<string, string>;
}> {
  const extraModuleFiles: Array<{ key: string; r2Key: string }> = [];
  const extras = Array.isArray(wasmSnap.extraModules) ? wasmSnap.extraModules : [];
  for (let i = 0; i < extras.length; i += 1) {
    const entry = extras[i];
    if (!entry || !(entry.bytes instanceof Uint8Array) || entry.bytes.byteLength === 0) continue;
    const r2Key = `${prefix}/wasm/extra_${i}.wasm`;
    await bucket.put(r2Key, entry.bytes);
    extraModuleFiles.push({ key: entry.key, r2Key });
  }
  const wasmMemFiles: Record<string, string> = {};
  const memories = Array.isArray(wasmSnap.memories) ? wasmSnap.memories : [];
  for (let i = 0; i < memories.length; i += 1) {
    const mem = memories[i];
    if (!mem) continue;
    const records = await readSparseRecords(
      mem.byteLength,
      (offset, length) =>
        withTimeout(
          stubQueryDom(oldPs, "readWasmMemoryChunk", { key: mem.key, offset, length }),
          RPC_TIMEOUT_MS,
          "session snapshot readWasmMemoryChunk",
        ),
      `readWasmMemoryChunk ${mem.key}`,
    );
    const gz = await gzipChunks(records);
    const key = `${prefix}/wasm/mem_${i}.bin.gz`;
    await bucket.put(key, gz);
    wasmMemFiles[mem.key] = key;
  }
  return { extraModuleFiles, wasmMemFiles };
}

export async function saveSessionSnapshot(
  ctx: DispatchCtx,
  target: TargetState,
  opts?: { sessionId?: string },
): Promise<SaveSessionResult> {
  const started = Date.now();
  let sessionId: string | undefined;
  const fail = (error: string): SaveSessionResult => ({
    saved: false,
    ...(sessionId !== undefined ? { sessionId } : {}),
    ms: Date.now() - started,
    error,
  });
  if (ctx.env.KITESURF_DROP_V8 !== "1") return fail("KITESURF_DROP_V8 is not enabled");
  const bucket = snapshotBucket(ctx);
  if (!bucket) return fail("SESSION_SNAPSHOTS binding is not configured");
  const oldPs = target.pageScript;
  if (!oldPs) return fail("no pageScript");
  const requestedId = opts?.sessionId;
  if (requestedId !== undefined) {
    if (!isValidSessionId(requestedId)) return fail("invalid sessionId");
    sessionId = requestedId;
  } else {
    sessionId = `ks-${crypto.randomUUID().slice(0, 12)}`;
  }
  const prefix = `sessions/${sessionId}`;
  try {
    const emitted = await takeGaleEmitted(oldPs);
    const meta = await withTimeout(
      stubQueryDom(oldPs, "snapshotMemoryMeta", {}),
      RPC_TIMEOUT_MS,
      "session snapshot snapshotMemoryMeta",
    );
    const url =
      typeof meta.url === "string" && meta.url
        ? meta.url
        : (target.pageScriptUrl ?? target.url);
    const origin = originOf(url);
    if (emitted.length > 0) recordGaleShaders(origin, emitted);
    const metaWasmHandles = finiteOr(meta.wasmHandles, 0);
    const metaCryptoKeys = finiteOr(meta.cryptoKeys, 0);
    if (metaCryptoKeys > 0) return fail(`cryptoKeys=${metaCryptoKeys}`);
    if (meta.pageLoaded === false) return fail("page not loaded");
    const memBytes =
      typeof meta.memBytes === "number" && Number.isFinite(meta.memBytes)
        ? Math.max(0, Math.floor(meta.memBytes))
        : 0;
    if (memBytes <= 0) return fail("empty memory");
    let wasmSnap: QueryDomResult<"snapshotWasmState"> | null = null;
    if (metaWasmHandles > 0) {
      const snap = await withTimeout(
        stubQueryDom(oldPs, "snapshotWasmState", {}),
        RPC_TIMEOUT_MS,
        "session snapshot snapshotWasmState",
      );
      if (!snap || snap.ok !== true) return fail(`wasm: ${snap?.reason ?? "unsupported"}`);
      wasmSnap = snap;
    }
    const memChunks = await readSparseRecords(
      memBytes,
      (offset, length) =>
        withTimeout(
          stubQueryDom(oldPs, "readMemoryChunk", { offset, length }),
          RPC_TIMEOUT_MS,
          "session snapshot readMemoryChunk",
        ),
      "readMemoryChunk",
    );
    const gzMem = await gzipChunks(memChunks);
    await bucket.put(`${prefix}/mem.bin.gz`, gzMem);
    const wasmBakeFiles = await saveBakedWasm(bucket, prefix, target.pageScriptWasmBake ?? null);
    const { extraModuleFiles, wasmMemFiles } = wasmSnap
      ? await saveWasmSnapFiles(bucket, oldPs, prefix, wasmSnap)
      : { extraModuleFiles: [], wasmMemFiles: {} };
    const cookies = jarForTarget(ctx, target).getAll().map((entry) => entryToCdp(entry));
    const lsOrigin = localStorageOrigin(url);
    const localStorageEntries = lsOrigin
      ? localStorageForTarget(ctx, target).entries(lsOrigin)
      : [];
    const sessionStorageEntries =
      lsOrigin && target.sessionStorage ? target.sessionStorage.entries(lsOrigin) : [];
    const manifest: SessionSnapshotManifest = {
      version: SNAPSHOT_FORMAT_VERSION,
      sessionId,
      url,
      memBytes,
      seq: finiteOr(meta.seq, 0),
      timerClockAt: finiteOr(meta.timerClockAt, Date.now()),
      smoothFrameMs: finiteOr(meta.smoothFrameMs, 33),
      ticksSinceClockMove: finiteOr(meta.ticksSinceClockMove, 0),
      width: finiteOr(meta.width, 1280),
      height: finiteOr(meta.height, 720),
      galeShaders: exportCachedGaleShaders(origin),
      cookies,
      localStorage: localStorageEntries,
      sessionStorage: sessionStorageEntries,
      wasmHandles: metaWasmHandles,
      wasmBakeFiles,
      wasmBakeManifest: target.pageScriptWasmBake?.manifest ?? {},
      wasmSnap: wasmSnap ? storedWasmSnap(wasmSnap) : null,
      extraModuleFiles,
      wasmMemFiles,
    };
    await bucket.put(`${prefix}/manifest.json`, new TextEncoder().encode(JSON.stringify(manifest)));
    return {
      saved: true,
      sessionId,
      url,
      memBytes,
      compressedBytes: gzMem.byteLength,
      wasmHandles: metaWasmHandles,
      ms: Date.now() - started,
    };
  } catch (err) {
    return fail(err instanceof Error ? err.message : String(err));
  }
}

function readGaleShaders(
  raw: unknown,
): Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }> {
  const out: Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    const { digest, inputs, uniforms, wasmBase64 } = entry;
    if (typeof digest !== "string" || typeof wasmBase64 !== "string") continue;
    if (typeof inputs !== "number" || !Number.isFinite(inputs)) continue;
    if (typeof uniforms !== "number" || !Number.isFinite(uniforms)) continue;
    out.push({ digest, inputs, uniforms, wasmBase64 });
  }
  return out;
}

function readStorageEntries(raw: unknown): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!Array.isArray(entry)) continue;
    const pair: unknown[] = entry;
    const key = pair[0];
    const value = pair[1];
    if (typeof key === "string" && typeof value === "string") out.push([key, value]);
  }
  return out;
}

function readBakeFiles(raw: unknown): Array<{ url: string; key: string }> {
  const out: Array<{ url: string; key: string }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    if (typeof entry.url === "string" && typeof entry.key === "string") {
      out.push({ url: entry.url, key: entry.key });
    }
  }
  return out;
}

function readExtraModuleFiles(raw: unknown): Array<{ key: string; r2Key: string }> {
  const out: Array<{ key: string; r2Key: string }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    if (typeof entry.key === "string" && typeof entry.r2Key === "string") {
      out.push({ key: entry.key, r2Key: entry.r2Key });
    }
  }
  return out;
}

function readStringRecord(raw: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  if (!isRecord(raw)) return out;
  for (const [key, value] of Object.entries(raw)) {
    if (typeof value === "string") out[key] = value;
  }
  return out;
}

function readWasmRecords(raw: unknown): Array<Record<string, unknown>> {
  const out: Array<Record<string, unknown>> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (isRecord(entry)) out.push(entry);
  }
  return out;
}

function readWasmMemories(
  raw: unknown,
): Array<{ key: string; byteLength: number; resizable?: boolean }> {
  const out: Array<{ key: string; byteLength: number; resizable?: boolean }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    if (typeof entry.key !== "string") continue;
    if (typeof entry.byteLength !== "number" || !Number.isFinite(entry.byteLength)) continue;
    const mem: { key: string; byteLength: number; resizable?: boolean } = {
      key: entry.key,
      byteLength: Math.max(0, Math.floor(entry.byteLength)),
    };
    if (entry.resizable === true) mem.resizable = true;
    out.push(mem);
  }
  return out;
}

function readWasmGlobals(raw: unknown): Array<{ key: string; value: unknown }> {
  const out: Array<{ key: string; value: unknown }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry) || typeof entry.key !== "string") continue;
    out.push({ key: entry.key, value: entry.value });
  }
  return out;
}

function readWasmTables(
  raw: unknown,
): Array<{ key: string; length: number; entries: Array<[number, unknown]> }> {
  const out: Array<{ key: string; length: number; entries: Array<[number, unknown]> }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    if (typeof entry.key !== "string" || typeof entry.length !== "number") continue;
    if (!Array.isArray(entry.entries)) continue;
    const rawEntries: unknown[] = entry.entries;
    const entries: Array<[number, unknown]> = [];
    for (const pair of rawEntries) {
      if (!Array.isArray(pair)) continue;
      const slots: unknown[] = pair;
      const index = slots[0];
      if (typeof index === "number") entries.push([index, slots[1]]);
    }
    out.push({ key: entry.key, length: entry.length, entries });
  }
  return out;
}

function readWasmTableFns(
  raw: unknown,
): Array<{ id: number; tableKey: string; index: number }> {
  const out: Array<{ id: number; tableKey: string; index: number }> = [];
  if (!Array.isArray(raw)) return out;
  const items: unknown[] = raw;
  for (const entry of items) {
    if (!isRecord(entry)) continue;
    if (typeof entry.id !== "number" || typeof entry.tableKey !== "string") continue;
    if (typeof entry.index !== "number") continue;
    out.push({ id: entry.id, tableKey: entry.tableKey, index: entry.index });
  }
  return out;
}

function readStoredWasmSnap(raw: unknown): StoredWasmSnap | null {
  if (!isRecord(raw) || raw.ok !== true) return null;
  return {
    ok: true,
    nextId: finiteOr(raw.nextId, 1),
    records: readWasmRecords(raw.records),
    memories: readWasmMemories(raw.memories),
    globals: readWasmGlobals(raw.globals),
    tables: readWasmTables(raw.tables),
    tableFns: readWasmTableFns(raw.tableFns),
    usedBakeUrls: isStringArray(raw.usedBakeUrls) ? raw.usedBakeUrls : [],
    totalMemoryBytes: finiteOr(raw.totalMemoryBytes, 0),
  };
}

function parseManifest(raw: unknown): SessionSnapshotManifest {
  if (!isRecord(raw)) throw new Error("snapshot manifest is not an object");
  if (raw.version !== SNAPSHOT_FORMAT_VERSION) {
    throw new Error(`unsupported snapshot version ${String(raw.version)}`);
  }
  const url = typeof raw.url === "string" ? raw.url : "";
  if (!url) throw new Error("snapshot manifest has no url");
  const memBytes = finiteOr(raw.memBytes, 0);
  if (memBytes <= 0) throw new Error("snapshot manifest has no memory");
  return {
    version: SNAPSHOT_FORMAT_VERSION,
    sessionId: typeof raw.sessionId === "string" ? raw.sessionId : "",
    url,
    memBytes,
    seq: finiteOr(raw.seq, 0),
    timerClockAt: finiteOr(raw.timerClockAt, Date.now()),
    smoothFrameMs: finiteOr(raw.smoothFrameMs, 33),
    ticksSinceClockMove: finiteOr(raw.ticksSinceClockMove, 0),
    width: finiteOr(raw.width, 1280),
    height: finiteOr(raw.height, 720),
    galeShaders: readGaleShaders(raw.galeShaders),
    cookies: Array.isArray(raw.cookies) ? raw.cookies : [],
    localStorage: readStorageEntries(raw.localStorage),
    sessionStorage: readStorageEntries(raw.sessionStorage),
    wasmHandles: finiteOr(raw.wasmHandles, 0),
    wasmBakeFiles: readBakeFiles(raw.wasmBakeFiles),
    wasmBakeManifest: isRecord(raw.wasmBakeManifest)
      ? (raw.wasmBakeManifest as Record<string, WasmBakeManifestEntry>)
      : {},
    wasmSnap: readStoredWasmSnap(raw.wasmSnap),
    extraModuleFiles: readExtraModuleFiles(raw.extraModuleFiles),
    wasmMemFiles: readStringRecord(raw.wasmMemFiles),
  };
}

function restoreCookiesAndStorage(
  ctx: DispatchCtx,
  target: TargetState,
  manifest: SessionSnapshotManifest,
): void {
  const jar = jarForTarget(ctx, target);
  for (const cookie of manifest.cookies) setCdpCookie(jar, cookie);
  const lsOrigin = localStorageOrigin(manifest.url);
  if (!lsOrigin) return;
  const ops = (entries: Array<[string, string]>): LocalStorageOp[] =>
    entries.map(([key, value]) => ({ op: "set", key, value }));
  if (manifest.localStorage.length > 0) {
    localStorageForTarget(ctx, target).apply(lsOrigin, ops(manifest.localStorage));
  }
  if (manifest.sessionStorage.length > 0) {
    sessionStorageForTarget(ctx, target).apply(lsOrigin, ops(manifest.sessionStorage));
  }
}

async function loadWasmBake(
  bucket: R2Bucket,
  manifest: SessionSnapshotManifest,
): Promise<WasmBake | null> {
  if (manifest.wasmBakeFiles.length === 0) return null;
  const modules: Record<string, ArrayBuffer> = {};
  for (const file of manifest.wasmBakeFiles) {
    const obj = await bucket.get(file.key);
    if (!obj) throw new Error(`missing baked wasm module ${file.key}`);
    modules[file.url] = await obj.arrayBuffer();
  }
  return { modules, manifest: manifest.wasmBakeManifest, errors: {} };
}

async function loadExtraWasmModules(
  bucket: R2Bucket,
  manifest: SessionSnapshotManifest,
): Promise<Array<{ key: string; bytes: Uint8Array }>> {
  const modules: Array<{ key: string; bytes: Uint8Array }> = [];
  for (const file of manifest.extraModuleFiles) {
    const obj = await bucket.get(file.r2Key);
    if (!obj) throw new Error(`missing extra wasm module ${file.r2Key}`);
    modules.push({ key: file.key, bytes: new Uint8Array(await obj.arrayBuffer()) });
  }
  return modules;
}

async function restoreWasmSnap(
  bucket: R2Bucket,
  newPs: PageScriptStub,
  manifest: SessionSnapshotManifest,
  wasmSnap: StoredWasmSnap,
): Promise<void> {
  const began = await withTimeout(
    stubQueryDom(newPs, "beginWasmRestore", {
      nextId: wasmSnap.nextId,
      records: wasmSnap.records,
      memories: wasmSnap.memories,
      globals: wasmSnap.globals,
      tables: wasmSnap.tables,
      tableFns: wasmSnap.tableFns,
    }),
    RPC_TIMEOUT_MS,
    "session resume beginWasmRestore",
  );
  if (!began || began.ok !== true) throw new Error(began?.error || "beginWasmRestore failed");
  for (const mem of wasmSnap.memories) {
    const r2Key = manifest.wasmMemFiles[mem.key];
    if (!r2Key) throw new Error(`missing wasm memory file for ${mem.key}`);
    const obj = await bucket.get(r2Key);
    if (!obj) throw new Error(`missing wasm memory object ${r2Key}`);
    await streamGunzipSparseRecords(obj, async (offset, bytes) => {
      const written = await withTimeout(
        stubQueryDom(newPs, "writeWasmMemoryChunk", {
          key: mem.key,
          offset,
          bytes,
        }),
        RPC_TIMEOUT_MS,
        "session resume writeWasmMemoryChunk",
      );
      if (written?.ok === false) {
        throw new Error(written.error || `writeWasmMemoryChunk failed for ${mem.key}`);
      }
    });
  }
  const finished = await withTimeout(
    stubQueryDom(newPs, "finishWasmRestore", { memories: wasmSnap.memories }),
    RPC_TIMEOUT_MS,
    "session resume finishWasmRestore",
  );
  if (finished && finished.ok === false) {
    throw new Error(finished.error || "finishWasmRestore failed");
  }
}

function targetSessions(target: TargetState): Array<string | undefined> {
  const sessions = target.sessions ? Array.from(target.sessions) : [];
  return sessions.length > 0 ? sessions : [undefined];
}

function targetInfoFor(ctx: DispatchCtx, target: TargetState): Protocol.Target.TargetInfo {
  const attached =
    (target.sessions?.size ?? 0) > 0 ||
    (ctx.client?.connectionMode === "page" && target.type === "page");
  return {
    targetId: target.targetId,
    type: target.type,
    title: target.title,
    url: target.url,
    attached,
    canAccessOpener: false,
    browserContextId: target.browserContextId ?? "default",
  };
}

function emitRestoredTargetEvents(ctx: DispatchCtx, target: TargetState, url: string): void {
  if (Array.isArray(target.navigationHistory)) recordDocumentEntry(target, url);
  const frames = target.frames;
  const frame = frames?.get(target.frameId);
  if (frames && frame) {
    frame.url = url;
    frame.loaderId = target.loaderId;
    const params: Protocol.Page.FrameNavigatedEvent = {
      frame: makeFrameInfo(frame, frames, target.crossOriginIsolated === true),
      type: "Navigation",
    };
    const ts = Date.now() / 1000;
    for (const sessionId of targetSessions(target)) {
      ctx.emit({ method: "Page.frameNavigated", params, sessionId });
      ctx.emit({ method: "Page.domContentEventFired", params: { timestamp: ts }, sessionId });
      ctx.emit({ method: "Page.loadEventFired", params: { timestamp: ts }, sessionId });
    }
  }
  ctx.emit({
    method: "Target.targetInfoChanged",
    params: { targetInfo: targetInfoFor(ctx, target) },
  });
}

export async function resumeSessionSnapshot(
  ctx: DispatchCtx,
  target: TargetState,
  sessionId: string,
): Promise<ResumeSessionResult> {
  const started = Date.now();
  const fail = (error: string): ResumeSessionResult => ({
    resumed: false,
    sessionId,
    ms: Date.now() - started,
    error,
  });
  if (ctx.env.KITESURF_DROP_V8 !== "1") return fail("KITESURF_DROP_V8 is not enabled");
  const bucket = snapshotBucket(ctx);
  if (!bucket) return fail("SESSION_SNAPSHOTS binding is not configured");
  if (!isValidSessionId(sessionId)) return fail("invalid sessionId");
  const prefix = `sessions/${sessionId}`;
  const prevGeneration = target.navigateGeneration;
  const prevUrl = target.url;
  const prevPageScriptUrl = target.pageScriptUrl;
  const prevWasmBake = target.pageScriptWasmBake;
  const oldPs = target.pageScript;
  let newPs: PageScriptStub | null = null;
  let installed = false;
  try {
    const manifestObj = await bucket.get(`${prefix}/manifest.json`);
    if (!manifestObj) return fail("snapshot not found");
    const raw: unknown = JSON.parse(await manifestObj.text());
    const manifest = parseManifest(raw);
    const origin = originOf(manifest.url);
    recordGaleShaders(origin, manifest.galeShaders);
    restoreCookiesAndStorage(ctx, target, manifest);
    const wasmBake = await loadWasmBake(bucket, manifest);
    const extraModules = await loadExtraWasmModules(bucket, manifest);
    const wasmSnap = manifest.wasmSnap;
    if (wasmSnap === null && manifest.wasmHandles > 0) {
      throw new Error("snapshot has wasm handles without wasm state");
    }
    target.navigateGeneration = prevGeneration + 1;
    const generation = target.navigateGeneration;
    target.url = manifest.url;
    target.pageScriptUrl = manifest.url;
    target.pageScriptWasmBake = wasmBake;
    const created = createWaveWindHotSwapStub({
      env: ctx.env,
      ctx: ctx.ctx,
      key: {
        connectionId: ctx.connectionId,
        targetId: target.targetId,
        navigateGeneration: generation,
        cookieKey: cookieKeyFor(ctx.connectionId, target.browserContextId),
      },
      pageOrigin: origin,
      url: manifest.url,
      attributionHeaders: ctx.browser.attributionHeaders,
      mainLoaderId: target.loaderId,
      extraHeaders: effectiveExtraHeaders(target),
      capOverrides: ctx.browser.isolateCapOverrides,
      sandboxOutbound: ctx.browser.sandboxOutbound,
      wasmBake,
      hotswapWasm: wasmSnap
        ? { extraModules, stripStartBakeUrls: wasmSnap.usedBakeUrls }
        : null,
    });
    newPs = created;
    const began = await withTimeout(
      stubQueryDom(created, "beginMemoryRestore", {
        memBytes: manifest.memBytes,
        url: manifest.url,
        seq: manifest.seq,
        timerClockAt: manifest.timerClockAt,
        smoothFrameMs: manifest.smoothFrameMs,
        ticksSinceClockMove: manifest.ticksSinceClockMove,
        width: manifest.width,
        height: manifest.height,
      }),
      RPC_TIMEOUT_MS,
      "session resume beginMemoryRestore",
    );
    if (began && began.ok === false) throw new Error(began.error || "beginMemoryRestore failed");
    const memObj = await bucket.get(`${prefix}/mem.bin.gz`);
    if (!memObj) throw new Error("snapshot memory not found");
    await streamGunzipSparseRecords(memObj, async (offset, bytes) => {
      const written = await withTimeout(
        stubQueryDom(created, "writeMemoryChunk", { offset, bytes }),
        RPC_TIMEOUT_MS,
        "session resume writeMemoryChunk",
      );
      if (written && written.ok === false) {
        throw new Error(written.error || `writeMemoryChunk failed at offset ${offset}`);
      }
    });
    if (wasmSnap) await restoreWasmSnap(bucket, created, manifest, wasmSnap);
    const restored = await withTimeout(
      stubQueryDom(created, "finishMemoryRestore", {}),
      RPC_TIMEOUT_MS,
      "session resume finishMemoryRestore",
    );
    if (restored && restored.ok === false) {
      throw new Error(restored.error || "finishMemoryRestore failed");
    }
    const reattached = typeof restored?.reattached === "number" ? restored.reattached : 0;
    await withTimeout(
      stubQueryDom(created, "pumpTasks", { nowMs: Date.now() }),
      RPC_TIMEOUT_MS,
      "session resume canary pumpTasks",
    );
    if (ctx.browser.wsClosing || target.navigateGeneration !== generation) {
      throw new Error("superseded during session resume");
    }
    // DevTools may have lazily initialized an about:blank isolate while R2 streamed; retire it.
    const replacedPs = target.pageScript;
    const previousLease = target.pageScriptLease;
    target.pageScript = created;
    target.pageScriptLease = null;
    previousLease?.release();
    target.pageScriptLease = ctx.browser.workerBudget.acquire("pageScript");
    target.blankReady = null;
    installed = true;
    if (replacedPs && replacedPs !== created) {
      void retireStub(
        { pageScript: replacedPs },
        "closeTarget",
        "session-snapshot: resume",
        { budget: ctx.browser.workerBudget },
      );
    }
    if (oldPs && oldPs !== replacedPs && oldPs !== created) {
      void retireStub(
        { pageScript: oldPs },
        "closeTarget",
        "session-snapshot: resume",
        { budget: ctx.browser.workerBudget },
      );
    }
    const shared = retargetStorageCopiesForHotSwap(ctx, target, created, generation, manifest.url);
    installUpstreamEventHandler(ctx, target, created, generation, manifest.url, shared);
    const screencast = ctx.browser.screencasts.get(target.targetId);
    if (screencast) {
      screencast.lastRenderedMutationSeq = -1;
      screencast.paintDirty = true;
      screencast.wake?.();
    }
    wakeSceneStream(ctx.browser, target.targetId);
    emitRestoredTargetEvents(ctx, target, manifest.url);
    const ms = Date.now() - started;
    console.log(
      `[session-snapshot] resumed sessionId=${sessionId} url=${manifest.url} ` +
        `memMiB=${(manifest.memBytes / (1024 * 1024)).toFixed(2)} ` +
        `wasmHandles=${manifest.wasmHandles} reattached=${reattached} ms=${ms}`,
    );
    return {
      resumed: true,
      sessionId,
      url: manifest.url,
      memBytes: manifest.memBytes,
      wasmHandles: manifest.wasmHandles,
      reattached,
      ms,
    };
  } catch (err) {
    const reason = err instanceof Error ? err.message : String(err);
    console.warn(`[session-snapshot] resume failed sessionId=${sessionId}: ${reason}`);
    if (newPs && !installed) {
      try {
        await disposeStub(
          newPs,
          { unload: "background", reason: "session-snapshot: resume failed" },
          { budget: ctx.browser.workerBudget },
        );
      } catch {}
    }
    if (!installed && target.navigateGeneration === prevGeneration + 1) {
      target.navigateGeneration = prevGeneration;
      target.url = prevUrl;
      target.pageScriptUrl = prevPageScriptUrl;
      target.pageScriptWasmBake = prevWasmBake;
    }
    return fail(reason);
  }
}

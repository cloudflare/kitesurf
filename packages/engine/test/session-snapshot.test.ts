// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const spawnHotSwapMock = vi.fn<(args: unknown) => PageScriptStub>();

vi.mock("../src/eval/page-script.ts", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/eval/page-script.ts")>();
  return {
    ...actual,
    createWaveWindHotSwapStub: (args: unknown) => spawnHotSwapMock(args),
  };
});

import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import { makeMainFrameState } from "../src/cdp/frames.ts";
import {
  isValidSessionId,
  resumeSessionSnapshot,
  saveSessionSnapshot,
  type ResumeSessionResult,
  type SaveSessionResult,
} from "../src/cdp/session-snapshot.ts";
import type { CdpEvent, ScreencastState, TargetState } from "../src/cdp/types.ts";
import { createCookieJar, type CookieJar } from "../src/cookies.ts";
import { exportCachedGaleShaders, type PageScriptStub } from "../src/eval/page-script.ts";
import { DynamicWorkerBudget } from "../src/eval/worker-budget.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";

const SAMPLE_SHADER = {
  digest: "0123456789abcdef",
  inputs: 2,
  uniforms: 1,
  wasmBase64: "AGFzbQEAAAA=",
};

const WASM_MODULE_BYTES = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
const EXTRA_WASM_BYTES = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 42]);
const CHUNK_BYTES = 1024 * 1024;

function copyBuffer(bytes: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(out).set(bytes);
  return out;
}

class MockR2Bucket {
  readonly objects = new Map<string, Uint8Array>();
  readonly puts: string[] = [];

  put(key: string, value: Uint8Array | ArrayBuffer | string): Promise<{ key: string }> {
    let bytes: Uint8Array;
    if (value instanceof Uint8Array) {
      bytes = new Uint8Array(copyBuffer(value));
    } else if (value instanceof ArrayBuffer) {
      bytes = new Uint8Array(copyBuffer(new Uint8Array(value)));
    } else {
      bytes = new TextEncoder().encode(value);
    }
    this.objects.set(key, bytes);
    this.puts.push(key);
    return Promise.resolve({ key });
  }

  get(
    key: string,
  ): Promise<{ arrayBuffer(): Promise<ArrayBuffer>; text(): Promise<string> } | null> {
    const bytes = this.objects.get(key);
    if (!bytes) return Promise.resolve(null);
    return Promise.resolve({
      arrayBuffer: () => Promise.resolve(copyBuffer(bytes)),
      text: () => Promise.resolve(new TextDecoder().decode(bytes)),
    });
  }
}

interface FakeStubState {
  waveMem: Uint8Array;
  wasmMems: Map<string, Uint8Array>;
  wasmSnap: Record<string, unknown>;
  meta: Record<string, unknown>;
  emitted: Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }>;
  log: string[];
  writes: {
    wave: Array<{ offset: number; bytes: Uint8Array }>;
    wasm: Array<{ key: string; offset: number; bytes: Uint8Array }>;
  };
  beginMemoryRestore: Record<string, unknown> | null;
  beginWasmRestore: Record<string, unknown> | null;
  finishMemoryRestore: Record<string, unknown> | null;
  pumped: number;
  reattached: number;
}

function sliceMemory(
  mem: Uint8Array,
  offset: number,
  length: number,
): { bytes?: Uint8Array; zero?: boolean; length: number } {
  const start = Math.max(0, offset);
  const size = Math.max(0, Math.min(length, mem.byteLength - start));
  if (size === 0) return { zero: true, length: 0 };
  const view = mem.subarray(start, start + size);
  let allZero = true;
  for (const byte of view) {
    if (byte !== 0) {
      allZero = false;
      break;
    }
  }
  if (allZero) return { zero: true, length: size };
  return { bytes: view.slice(), length: size };
}

function makeState(url: string, overrides?: Partial<FakeStubState>): FakeStubState {
  const origin = new URL(url).origin;
  const moduleUrl = `${origin}/mod.wasm`;
  const waveMem = new Uint8Array(2 * CHUNK_BYTES + 16);
  waveMem.set([1, 2, 3, 4, 5, 6, 7, 8], 0);
  waveMem.set([42, 43], 2 * CHUNK_BYTES);
  const wasmMem = new Uint8Array(16);
  wasmMem.set([9, 8, 7, 6, 5], 0);
  return {
    waveMem,
    wasmMems: new Map([["h:1", wasmMem]]),
    wasmSnap: {
      ok: true,
      nextId: 3,
      records: [
        { kind: "memory", id: 1, desc: { initial: { t: "n", v: 1 } } },
        { kind: "module", id: 2, extraKey: "extra:2" },
      ],
      memories: [{ key: "h:1", byteLength: wasmMem.byteLength, resizable: false }],
      globals: [],
      tables: [],
      tableFns: [],
      extraModules: [{ key: "extra:2", bytes: EXTRA_WASM_BYTES }],
      usedBakeUrls: [moduleUrl],
      totalMemoryBytes: wasmMem.byteLength,
    },
    meta: {
      memBytes: waveMem.byteLength,
      url,
      seq: 7,
      timerClockAt: 12345,
      smoothFrameMs: 16,
      ticksSinceClockMove: 3,
      width: 1024,
      height: 768,
      inFlightLoads: 0,
      openSockets: 0,
      wasmHandles: 1,
      cryptoKeys: 0,
      pageLoaded: true,
    },
    emitted: [SAMPLE_SHADER],
    log: [],
    writes: { wave: [], wasm: [] },
    beginMemoryRestore: null,
    beginWasmRestore: null,
    finishMemoryRestore: null,
    pumped: 0,
    reattached: 1,
    ...overrides,
  };
}

function makeFakeStub(label: string, state: FakeStubState): PageScriptStub {
  const log = (entry: string): void => {
    state.log.push(`${label}:${entry}`);
  };
  const stub = {
    isolateStamp: `${label}-stamp`,
    async queryDom(method: string, args: Record<string, unknown>): Promise<unknown> {
      log(method);
      switch (method) {
        case "takeGaleEmitted": {
          const emitted = state.emitted.splice(0);
          return { emitted, stats: { attached: 0 } };
        }
        case "snapshotMemoryMeta":
          return state.meta;
        case "readMemoryChunk": {
          const offset = Number(args.offset) || 0;
          const length = Number(args.length) || state.waveMem.byteLength;
          return sliceMemory(state.waveMem, offset, length);
        }
        case "beginMemoryRestore":
          state.beginMemoryRestore = args;
          return { ok: true, memBytes: Number(args.memBytes) || 0 };
        case "writeMemoryChunk": {
          const offset = Number(args.offset) || 0;
          const bytes = args.bytes instanceof Uint8Array ? args.bytes : new Uint8Array(0);
          state.writes.wave.push({ offset, bytes: bytes.slice() });
          return { ok: true };
        }
        case "finishMemoryRestore":
          state.finishMemoryRestore = args;
          return { ok: true, reattached: state.reattached };
        case "pumpTasks":
          state.pumped += 1;
          return { ok: true, seq: 1, pumped: 0, idle: true };
        case "snapshotWasmState":
          return state.wasmSnap;
        case "readWasmMemoryChunk": {
          const key = String(args.key ?? "");
          const mem = state.wasmMems.get(key) ?? new Uint8Array(0);
          const offset = Number(args.offset) || 0;
          const length = Number(args.length) || mem.byteLength;
          return sliceMemory(mem, offset, length);
        }
        case "beginWasmRestore":
          state.beginWasmRestore = args;
          return { ok: true };
        case "writeWasmMemoryChunk": {
          const key = String(args.key ?? "");
          const offset = Number(args.offset) || 0;
          const bytes = args.bytes instanceof Uint8Array ? args.bytes : new Uint8Array(0);
          state.writes.wasm.push({ key, offset, bytes: bytes.slice() });
          return { ok: true };
        }
        case "finishWasmRestore":
          return { ok: true };
        default:
          return { ok: true };
      }
    },
    async unload() {
      log("unload");
      return { ok: true as const, console: [], cookieWrites: [] };
    },
    close() {
      log("close");
    },
    killIsolate() {
      log("kill");
    },
    setUpstreamHandler() {},
    setStorageBridge() {},
    async webStorage() {
      return { ok: true };
    },
  };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial PageScriptStub fixture.
  return stub as unknown as PageScriptStub;
}

interface Harness {
  ctx: DispatchCtx;
  target: TargetState;
  oldStub: PageScriptStub;
  state: FakeStubState;
  events: CdpEvent[];
  cookies: CookieJar;
  localStorage: LocalStorage;
  screencasts: Map<string, ScreencastState>;
  spawned: PageScriptStub[];
}

function makeHarness(
  url: string,
  state: FakeStubState,
  bucket?: MockR2Bucket,
  spawnState?: FakeStubState,
): Harness {
  const moduleUrl = `${new URL(url).origin}/mod.wasm`;
  const budget = new DynamicWorkerBudget();
  const targets = new Map<string, TargetState>();
  const localStorage = new LocalStorage(new MemorySessionStore());
  const cookies = createCookieJar();
  const events: CdpEvent[] = [];
  const screencasts = new Map<string, ScreencastState>();
  const oldStub = makeFakeStub("old", state);
  const spawned: PageScriptStub[] = [];
  if (spawnState) {
    spawnHotSwapMock.mockImplementation(() => {
      const fresh = makeFakeStub("new", spawnState);
      spawned.push(fresh);
      return fresh;
    });
  }
  const frame = makeMainFrameState({ frameId: "t1", loaderId: "loader-1", url });
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial TargetState fixture.
  const target = {
    targetId: "t1",
    type: "page",
    url,
    pageScriptUrl: url,
    title: "Snapshot",
    loaderId: "loader-1",
    frameId: "t1",
    frames: new Map([["t1", frame]]),
    navigateGeneration: 1,
    pageScript: oldStub,
    pageScriptLease: budget.acquire("pageScript"),
    blankReady: null,
    scriptExecutionDisabled: false,
    layoutMode: "full",
    domEnabledSessions: new Set<string>(),
    domStorageSessions: new Map(),
    extraHttpHeaders: {},
    userAgentOverride: "",
    sessions: new Set<string>(["sess-1"]),
    navigationHistory: [],
    navigationHistoryIndex: 0,
    crossOriginIsolated: false,
    docReferrerPolicy: null,
    pageScriptWasmBake: {
      modules: { [moduleUrl]: copyBuffer(WASM_MODULE_BYTES) },
      manifest: {
        [moduleUrl]: {
          size: 8,
          sha256: "sha256-fixture",
          head16: "0001020304050607",
          tail16: "08090a0b0c0d0e0f",
        },
      },
      errors: {},
    },
  } as unknown as TargetState;
  targets.set(target.targetId, target);
  const browser = {
    targets,
    contexts: new Map(),
    cookies,
    localStorage,
    workerBudget: budget,
    screencasts,
    attributionHeaders: {},
    isolateCapOverrides: undefined,
    sandboxOutbound: undefined,
    dedicatedWorkers: {
      ownerFor: () => null,
      handle: () => {},
      terminateTarget: () => {},
    },
    networkEvents: { getInFlight: () => 0 },
    wsClosing: false,
  };
  const env: Record<string, unknown> = { KITESURF_DROP_V8: "1" };
  if (bucket) env.SESSION_SNAPSHOTS = bucket;
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DispatchCtx fixture.
  const ctx = {
    connectionId: "conn-1",
    browser,
    env,
    ctx: {
      waitUntil: () => {},
      passThroughOnException: () => {},
      exports: {},
    },
    emit: (event: CdpEvent): void => {
      events.push(event);
    },
    client: { connectionMode: "browser", autoAttach: false, flatten: false },
  } as unknown as DispatchCtx;
  return { ctx, target, oldStub, state, events, cookies, localStorage, screencasts, spawned };
}

describe("session snapshot save and resume", () => {
  beforeEach(() => {
    spawnHotSwapMock.mockReset();
  });

  it("roundtrips memory, Wasm handles, cookies, storage and Gale shaders", async () => {
    const origin = "https://roundtrip.example";
    const url = `${origin}/app`;
    const moduleUrl = `${origin}/mod.wasm`;
    const bucket = new MockR2Bucket();

    const saveState = makeState(url);
    const saveHarness = makeHarness(url, saveState, bucket);
    saveHarness.cookies.setFromHeader(url, "sid=abc123; Path=/; HttpOnly");
    saveHarness.localStorage.apply(origin, [{ op: "set", key: "theme", value: "dark" }]);
    const sessionStorage = new LocalStorage(new MemorySessionStore());
    sessionStorage.apply(origin, [{ op: "set", key: "tab", value: "one" }]);
    saveHarness.target.sessionStorage = sessionStorage;

    const saved: SaveSessionResult = await saveSessionSnapshot(
      saveHarness.ctx,
      saveHarness.target,
      { sessionId: "session-1" },
    );
    expect(saved.saved).toBe(true);
    expect(saved.sessionId).toBe("session-1");
    expect(saved.url).toBe(url);
    expect(saved.memBytes).toBe(saveState.waveMem.byteLength);
    expect(saved.compressedBytes).toBeGreaterThan(0);
    expect(saved.wasmHandles).toBe(1);
    expect(saveState.log).toContain("old:takeGaleEmitted");
    expect(saveState.log).toContain("old:snapshotMemoryMeta");
    expect(saveState.log).toContain("old:snapshotWasmState");
    expect(saveState.log).toContain("old:readMemoryChunk");
    expect(saveState.log).toContain("old:readWasmMemoryChunk");

    const keys = Array.from(bucket.objects.keys());
    expect(keys).toContain("sessions/session-1/mem.bin.gz");
    expect(keys).toContain("sessions/session-1/wasm/bake_0.wasm");
    expect(keys).toContain("sessions/session-1/wasm/extra_0.wasm");
    expect(keys).toContain("sessions/session-1/wasm/mem_0.bin.gz");
    expect(bucket.puts.at(-1)).toBe("sessions/session-1/manifest.json");

    const manifestKey = "sessions/session-1/manifest.json";
    const manifestBytes = bucket.objects.get(manifestKey);
    if (!manifestBytes) throw new Error("manifest was not written");
    const manifest = JSON.parse(new TextDecoder().decode(manifestBytes)) as Record<string, unknown>;
    expect(manifest).toMatchObject({
      version: 1,
      sessionId: "session-1",
      url,
      memBytes: saveState.waveMem.byteLength,
      localStorage: [["theme", "dark"]],
      sessionStorage: [["tab", "one"]],
      wasmHandles: 1,
      wasmBakeFiles: [{ url: moduleUrl, key: "sessions/session-1/wasm/bake_0.wasm" }],
      wasmBakeManifest: {
        [moduleUrl]: {
          size: 8,
          sha256: "sha256-fixture",
          head16: "0001020304050607",
          tail16: "08090a0b0c0d0e0f",
        },
      },
      extraModuleFiles: [{ key: "extra:2", r2Key: "sessions/session-1/wasm/extra_0.wasm" }],
      wasmMemFiles: { "h:1": "sessions/session-1/wasm/mem_0.bin.gz" },
    });
    const manifestCookies = manifest.cookies as Array<{ name: string; value: string }>;
    expect(manifestCookies.some((c) => c.name === "sid" && c.value === "abc123")).toBe(true);
    const galeShaders = manifest.galeShaders as Array<{ digest: string }>;
    expect(galeShaders.map((s) => s.digest)).toContain(SAMPLE_SHADER.digest);
    expect(manifest.wasmSnap).toMatchObject({
      ok: true,
      nextId: 3,
      memories: [{ key: "h:1", byteLength: 16 }],
      usedBakeUrls: [moduleUrl],
      totalMemoryBytes: 16,
    });
    expect(manifest.wasmSnap).not.toHaveProperty("extraModules");
    expect(JSON.stringify(manifest.wasmSnap)).not.toContain("extraModules");
    expect(JSON.stringify(manifest.wasmSnap)).not.toContain("bytes");

    const resumeState = makeState(url, { emitted: [] });
    const resumeHarness = makeHarness(url, makeState(url), bucket, resumeState);
    const wake = vi.fn<() => void>();
    const screencast: Partial<ScreencastState> = {
      lastRenderedMutationSeq: 5,
      paintDirty: false,
      wake,
    };
    resumeHarness.screencasts.set(resumeHarness.target.targetId, screencast as ScreencastState);

    const resumed: ResumeSessionResult = await resumeSessionSnapshot(
      resumeHarness.ctx,
      resumeHarness.target,
      "session-1",
    );
    expect(resumed.resumed).toBe(true);
    expect(resumed.sessionId).toBe("session-1");
    expect(resumed.url).toBe(url);
    expect(resumed.memBytes).toBe(saveState.waveMem.byteLength);
    expect(resumed.wasmHandles).toBe(1);
    expect(resumed.reattached).toBe(1);
    expect(spawnHotSwapMock).toHaveBeenCalledTimes(1);
    expect(resumeHarness.target.pageScript).toBe(resumeHarness.spawned[0]);
    expect(resumeHarness.target.navigateGeneration).toBe(2);
    expect(resumeHarness.target.url).toBe(url);
    expect(resumeHarness.target.pageScriptUrl).toBe(url);

    const spawnArgs = spawnHotSwapMock.mock.calls[0]?.[0] as
      | {
          url?: string;
          pageOrigin?: string;
          wasmBake?: { modules?: Record<string, ArrayBuffer> } | null;
          hotswapWasm?: {
            extraModules?: Array<{ key: string; bytes: Uint8Array }>;
            stripStartBakeUrls?: string[];
          } | null;
        }
      | undefined;
    expect(spawnArgs?.url).toBe(url);
    expect(spawnArgs?.pageOrigin).toBe(origin);
    const spawnModule = spawnArgs?.wasmBake?.modules?.[moduleUrl];
    expect(new Uint8Array(spawnModule ?? new ArrayBuffer(0))).toEqual(WASM_MODULE_BYTES);
    const hotswapWasm = spawnArgs?.hotswapWasm;
    expect(hotswapWasm?.extraModules?.[0]?.key).toBe("extra:2");
    expect(hotswapWasm?.extraModules?.[0]?.bytes).toEqual(EXTRA_WASM_BYTES);
    expect(hotswapWasm?.stripStartBakeUrls).toEqual([moduleUrl]);

    const restoredBake = resumeHarness.target.pageScriptWasmBake;
    expect(restoredBake?.manifest).toEqual(saveHarness.target.pageScriptWasmBake?.manifest);
    const restoredModule = restoredBake?.modules[moduleUrl];
    expect(new Uint8Array(restoredModule ?? new ArrayBuffer(0))).toEqual(WASM_MODULE_BYTES);

    expect(resumeState.log).toContain("new:beginMemoryRestore");
    expect(resumeState.log).toContain("new:writeMemoryChunk");
    expect(resumeState.log).toContain("new:beginWasmRestore");
    expect(resumeState.log).toContain("new:writeWasmMemoryChunk");
    expect(resumeState.log).toContain("new:finishWasmRestore");
    expect(resumeState.log).toContain("new:finishMemoryRestore");
    expect(resumeState.log).toContain("new:pumpTasks");
    expect(resumeState.pumped).toBe(1);
    expect(resumeState.beginMemoryRestore).toMatchObject({
      memBytes: saveState.waveMem.byteLength,
      url,
      seq: 7,
      timerClockAt: 12345,
      smoothFrameMs: 16,
      ticksSinceClockMove: 3,
      width: 1024,
      height: 768,
    });
    expect(resumeState.beginWasmRestore).toMatchObject({
      nextId: 3,
      records: [
        { kind: "memory", id: 1, desc: { initial: { t: "n", v: 1 } } },
        { kind: "module", id: 2, extraKey: "extra:2" },
      ],
      memories: [{ key: "h:1", byteLength: 16 }],
    });

    expect(resumeState.writes.wave.map((w) => w.offset)).toEqual([0, 2 * CHUNK_BYTES]);
    const restoredWave = new Uint8Array(saveState.waveMem.byteLength);
    for (const write of resumeState.writes.wave) restoredWave.set(write.bytes, write.offset);
    expect(restoredWave).toEqual(saveState.waveMem);

    const wasmMem = saveState.wasmMems.get("h:1");
    if (!wasmMem) throw new Error("missing wasm memory fixture");
    const restoredWasmMem = new Uint8Array(wasmMem.byteLength);
    for (const write of resumeState.writes.wasm) {
      if (write.key === "h:1") restoredWasmMem.set(write.bytes, write.offset);
    }
    expect(restoredWasmMem).toEqual(wasmMem);

    expect(
      resumeHarness.cookies.getAll().some((c) => c.name === "sid" && c.value === "abc123"),
    ).toBe(true);
    expect(resumeHarness.localStorage.entries(origin)).toEqual([["theme", "dark"]]);
    expect(resumeHarness.target.sessionStorage?.entries(origin)).toEqual([["tab", "one"]]);
    expect(exportCachedGaleShaders(origin).map((s) => s.digest)).toContain(SAMPLE_SHADER.digest);

    const navEvent = resumeHarness.events.find((e) => e.method === "Page.frameNavigated");
    expect(navEvent).toBeDefined();
    expect(navEvent?.params).toMatchObject({ frame: { url }, type: "Navigation" });
    const infoEvent = resumeHarness.events.find((e) => e.method === "Target.targetInfoChanged");
    expect(infoEvent).toBeDefined();
    expect(infoEvent?.params).toMatchObject({
      targetInfo: { targetId: "t1", url, attached: true },
    });

    expect(screencast.lastRenderedMutationSeq).toBe(-1);
    expect(screencast.paintDirty).toBe(true);
    expect(wake).toHaveBeenCalledTimes(1);
    expect(resumeHarness.state.log).toContain("old:close");
    expect(resumeHarness.state.log).toContain("old:kill");
  });

  it("returns clean errors when the SESSION_SNAPSHOTS binding is missing", async () => {
    const url = "https://no-bucket.example/app";
    const harness = makeHarness(url, makeState(url));
    const saved = await saveSessionSnapshot(harness.ctx, harness.target, { sessionId: "s1" });
    expect(saved.saved).toBe(false);
    expect(saved.error).toMatch(/SESSION_SNAPSHOTS/);
    expect(saved.ms).toBeGreaterThanOrEqual(0);

    const resumed = await resumeSessionSnapshot(harness.ctx, harness.target, "s1");
    expect(resumed.resumed).toBe(false);
    expect(resumed.sessionId).toBe("s1");
    expect(resumed.error).toMatch(/SESSION_SNAPSHOTS/);
    expect(resumed.ms).toBeGreaterThanOrEqual(0);
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
  });

  it("validates session ids and reports missing snapshots cleanly", async () => {
    expect(isValidSessionId("ks-abc_123")).toBe(true);
    expect(isValidSessionId("bad id")).toBe(false);
    expect(isValidSessionId("")).toBe(false);
    expect(isValidSessionId("a".repeat(129))).toBe(false);

    const url = "https://validation.example/app";
    const bucket = new MockR2Bucket();
    const harness = makeHarness(url, makeState(url), bucket);

    const invalidSave = await saveSessionSnapshot(harness.ctx, harness.target, {
      sessionId: "bad id/with slash",
    });
    expect(invalidSave.saved).toBe(false);
    expect(invalidSave.error).toMatch(/sessionId/);
    expect(bucket.puts).toEqual([]);

    const invalidResume = await resumeSessionSnapshot(
      harness.ctx,
      harness.target,
      "bad id/with slash",
    );
    expect(invalidResume.resumed).toBe(false);
    expect(invalidResume.sessionId).toBe("bad id/with slash");
    expect(invalidResume.error).toMatch(/sessionId/);

    const missing = await resumeSessionSnapshot(harness.ctx, harness.target, "ks-missing");
    expect(missing.resumed).toBe(false);
    expect(missing.sessionId).toBe("ks-missing");
    expect(missing.error).toMatch(/not found/);
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
  });

  it("fails cleanly for snapshots a page cannot export", async () => {
    const url = "https://preconditions.example/app";
    const bucket = new MockR2Bucket();
    const meta = makeState(url).meta;

    const cryptoHarness = makeHarness(
      url,
      makeState(url, { meta: { ...meta, cryptoKeys: 2 } }),
      bucket,
    );
    const crypto = await saveSessionSnapshot(cryptoHarness.ctx, cryptoHarness.target);
    expect(crypto.saved).toBe(false);
    expect(crypto.error).toContain("cryptoKeys=2");

    const unloadedHarness = makeHarness(
      url,
      makeState(url, { meta: { ...meta, pageLoaded: false } }),
      bucket,
    );
    const unloaded = await saveSessionSnapshot(unloadedHarness.ctx, unloadedHarness.target);
    expect(unloaded.saved).toBe(false);
    expect(unloaded.error).toMatch(/loaded/);

    const wasmHarness = makeHarness(
      url,
      makeState(url, { wasmSnap: { ok: false, reason: "shared memory" } }),
      bucket,
    );
    const wasm = await saveSessionSnapshot(wasmHarness.ctx, wasmHarness.target);
    expect(wasm.saved).toBe(false);
    expect(wasm.error).toContain("wasm: shared memory");
    expect(bucket.puts).toEqual([]);
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const spawnHotSwapMock = vi.fn<() => PageScriptStub>();

vi.mock("../src/eval/page-script.ts", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/eval/page-script.ts")>();
  return {
    ...actual,
    createWaveWindHotSwapStub: () => spawnHotSwapMock(),
  };
});

import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import { drainGaleEmitted, hotSwapGalePageScript } from "../src/cdp/page.ts";
import type { TargetState } from "../src/cdp/types.ts";
import type { PageScriptStub } from "../src/eval/page-script.ts";
import { DynamicWorkerBudget } from "../src/eval/worker-budget.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";

interface FakeState {
  emitted: Array<{ digest: string; inputs: number; uniforms: number; wasmBase64: string }>;
  inFlightLoads: number;
  openSockets: number;
  wasmHandles: number;
  cryptoKeys: number;
  pageLoaded: boolean;
  wasmSnapshotOverride?: Record<string, unknown>;
  metaOverride?: Partial<{
    inFlightLoads: number;
    openSockets: number;
    wasmHandles: number;
    cryptoKeys: number;
    pageLoaded: boolean;
  }>;
}

const SAMPLE_SHADER = {
  digest: "0123456789abcdef",
  inputs: 2,
  uniforms: 1,
  wasmBase64: "AGFzbQEAAAA=",
};

function makeFakeStub(state: FakeState, log: string[], label: string): PageScriptStub {
  const mem = new Uint8Array(64);
  mem.set([1, 2, 3, 4], 0);
  const stub = {
    isolateStamp: `${label}-stamp`,
    async queryDom(method: string, args: Record<string, unknown>) {
      log.push(`${label}:${method}`);
      switch (method) {
        case "takeGaleEmitted": {
          const emitted = state.emitted.splice(0);
          return {
            emitted,
            stats: { attached: 0 },
            inFlightLoads: state.inFlightLoads,
            openSockets: state.openSockets,
            wasmHandles: state.wasmHandles,
            cryptoKeys: state.cryptoKeys,
            pageLoaded: state.pageLoaded,
          };
        }
        case "snapshotMemoryMeta": {
          const ov = state.metaOverride ?? {};
          return {
            memBytes: mem.byteLength,
            url: "https://gale-gate.example/",
            seq: 1,
            timerClockAt: 1000,
            smoothFrameMs: 16,
            ticksSinceClockMove: 0,
            width: 800,
            height: 600,
            inFlightLoads: ov.inFlightLoads ?? state.inFlightLoads,
            openSockets: ov.openSockets ?? state.openSockets,
            wasmHandles: ov.wasmHandles ?? state.wasmHandles,
            cryptoKeys: ov.cryptoKeys ?? state.cryptoKeys,
            pageLoaded: ov.pageLoaded ?? state.pageLoaded,
          };
        }
        case "readMemoryChunk": {
          const offset = Number(args.offset) || 0;
          const length = Number(args.length) || mem.byteLength;
          return { bytes: mem.slice(offset, offset + length) };
        }
        case "beginMemoryRestore":
          return { ok: true, memBytes: mem.byteLength };
        case "writeMemoryChunk":
          return { ok: true };
        case "snapshotWasmState":
          if (state.wasmSnapshotOverride) return state.wasmSnapshotOverride;
          return {
            ok: true,
            nextId: 3,
            records: [{ kind: "memory", id: 1, desc: { initial: { t: "n", v: 1 } } }],
            memories: [{ key: "h:1", byteLength: 64, resizable: false }],
            globals: [],
            tables: [],
            tableFns: [],
            extraModules: [],
            usedBakeUrls: [],
            totalMemoryBytes: 64,
          };
        case "readWasmMemoryChunk":
          return { bytes: new Uint8Array([9, 8, 7, 6]), length: 4 };
        case "beginWasmRestore":
          return { ok: true };
        case "writeWasmMemoryChunk":
          return { ok: true };
        case "finishWasmRestore":
          return { ok: true };
        case "finishMemoryRestore":
          return { ok: true, reattached: 1 };
        case "pumpTasks":
          return { ok: true };
        default:
          return { ok: true };
      }
    },
    async unload() {
      log.push(`${label}:unload`);
      return { ok: true as const, console: [], cookieWrites: [] };
    },
    close() {
      log.push(`${label}:close`);
    },
    killIsolate() {
      log.push(`${label}:kill`);
    },
    setUpstreamHandler() {},
    setStorageBridge() {},
  };
  return stub as unknown as PageScriptStub;
}

function makeHarness(origin: string, initial: Partial<FakeState> = {}) {
  const log: string[] = [];
  const state: FakeState = {
    emitted: [SAMPLE_SHADER],
    inFlightLoads: 0,
    openSockets: 0,
    wasmHandles: 0,
    cryptoKeys: 0,
    pageLoaded: true,
    ...initial,
  };
  let loadCount = 0;
  const oldPs = makeFakeStub(state, log, "old");
  const spawned: PageScriptStub[] = [];
  spawnHotSwapMock.mockImplementation(() => {
    loadCount += 1;
    const fresh = makeFakeStub(state, log, `new${loadCount}`);
    spawned.push(fresh);
    return fresh;
  });

  const budget = new DynamicWorkerBudget();
  const targets = new Map<string, TargetState>();
  const target = {
    targetId: "t1",
    type: "page",
    navigateGeneration: 1,
    loaderId: "loader-1",
    url: `${origin}/`,
    pageScript: oldPs,
    pageScriptUrl: `${origin}/`,
    pageScriptLoaderId: "loader-1",
    pageScriptLease: budget.acquire("pageScript"),
    blankReady: null,
    scriptExecutionDisabled: false,
    layoutMode: "full",
    domEnabledSessions: new Set<string>(),
    domStorageSessions: new Map(),
    extraHeaders: {},
  } as unknown as TargetState;
  targets.set(target.targetId, target);

  const storage = new LocalStorage(new MemorySessionStore());
  const sessionStorage = new LocalStorage(new MemorySessionStore());
  const browser = {
    targets,
    contexts: new Map(),
    localStorage: storage,
    sessionStorage,
    wsClosing: false,
    workerBudget: budget,
    attributionHeaders: {},
    screencasts: new Map(),
    sceneStreams: new Map(),
    networkEvents: { getInFlight: () => 0 },
  };

  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DispatchCtx fixture.
  const ctx = {
    connectionId: "conn-1",
    browser,
    env: { KITESURF_DROP_V8: "1" },
    ctx: {
      waitUntil: () => {},
      passThroughOnException: () => {},
    },
    emit: () => {},
  } as unknown as DispatchCtx;

  return { ctx, target, oldPs, state, log, spawned };
}

async function drainQuiet(
  h: ReturnType<typeof makeHarness>,
  origin: string,
  ticks = 5,
): Promise<void> {
  for (let i = 0; i < ticks; i += 1) {
    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 20 - i);
  }
}

describe("Gale live hot-swap safety gate", () => {
  beforeEach(() => {
    spawnHotSwapMock.mockReset();
  });

  it("swaps once quiet when no non-migratable handles are active", async () => {
    const origin = "https://gale-clean.example";
    const h = makeHarness(origin);

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    expect(spawnHotSwapMock).not.toHaveBeenCalled();

    // Five quiet ticks satisfy GALE_SETTLE_QUIET_TICKS and trigger hot-swap.
    await drainQuiet(h, origin, 5);

    expect(spawnHotSwapMock).toHaveBeenCalledTimes(1);
    expect(h.target.pageScript).toBe(h.spawned[0]);
    expect(h.log).toContain("old:snapshotMemoryMeta");
    expect(h.log).toContain("new1:beginMemoryRestore");
    expect(h.log).toContain("new1:writeMemoryChunk");
    expect(h.log).toContain("new1:finishMemoryRestore");
    expect(h.log).toContain("new1:pumpTasks");
  });

  it("defers while a WebSocket is open and resumes after it closes", async () => {
    const origin = "https://gale-ws.example";
    const h = makeHarness(origin, { openSockets: 1 });

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    await drainQuiet(h, origin, 5);
    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 1);

    expect(spawnHotSwapMock).not.toHaveBeenCalled();
    expect(h.target.pageScript).toBe(h.oldPs);

    // Once the WebSocket closes, subsequent quiet ticks complete the swap.
    h.state.openSockets = 0;
    await drainQuiet(h, origin, 5);

    expect(spawnHotSwapMock).toHaveBeenCalledTimes(1);
    expect(h.target.pageScript).toBe(h.spawned[0]);
  });

  it("catches a WebSocket opened between takeGaleEmitted and snapshotMemoryMeta", async () => {
    const origin = "https://gale-ws-race.example";
    const h = makeHarness(origin, { metaOverride: { openSockets: 1 } });

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    await drainQuiet(h, origin, 5);

    expect(h.log).toContain("old:snapshotMemoryMeta");
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
    expect(h.target.pageScript).toBe(h.oldPs);

    // Clearing the socket allows a later hot-swap attempt to succeed.
    h.state.metaOverride = undefined;
    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 10);

    expect(spawnHotSwapMock).toHaveBeenCalledTimes(1);
    expect(h.target.pageScript).toBe(h.spawned[0]);
  });

  it("migrates supported host WebAssembly handles during live hot-swap", async () => {
    const origin = "https://gale-wasm-ok.example";
    const h = makeHarness(origin, { wasmHandles: 2 });

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    await drainQuiet(h, origin, 5);

    expect(spawnHotSwapMock).toHaveBeenCalledTimes(1);
    expect(h.target.pageScript).toBe(h.spawned[0]);
    expect(h.log).toContain("old:snapshotWasmState");
    expect(h.log).toContain("new1:beginWasmRestore");
    expect(h.log).toContain("old:readWasmMemoryChunk");
    expect(h.log).toContain("new1:writeWasmMemoryChunk");
    expect(h.log).toContain("new1:finishWasmRestore");
  });

  it("skips hot-swap when host WebAssembly handles use unsupported state", async () => {
    const origin = "https://gale-wasm-unsupported.example";
    const h = makeHarness(origin, {
      wasmHandles: 1,
      wasmSnapshotOverride: { ok: false, reason: "shared memory" },
    });

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    await drainQuiet(h, origin, 5);
    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 1);
    // Even a direct hot-swap call on the same generation is skipped.
    await hotSwapGalePageScript(h.ctx, h.target, h.oldPs, origin);

    expect(h.log).toContain("old:snapshotWasmState");
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
    expect(h.target.pageScript).toBe(h.oldPs);
  });

  it("skips hot-swap permanently if a WebCrypto CryptoKey appears before snapshotMemoryMeta", async () => {
    const origin = "https://gale-crypto.example";
    const h = makeHarness(origin, { metaOverride: { cryptoKeys: 1 } });

    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 30);
    await drainQuiet(h, origin, 5);

    expect(h.log).toContain("old:snapshotMemoryMeta");
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
    expect(h.target.pageScript).toBe(h.oldPs);

    // Subsequent calls on the same generation do not retry even if override clears.
    h.state.metaOverride = undefined;
    await drainGaleEmitted(h.ctx, h.target, h.oldPs, origin, 10);
    expect(spawnHotSwapMock).not.toHaveBeenCalled();
  });
});

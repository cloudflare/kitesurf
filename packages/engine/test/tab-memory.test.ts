// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A crawl opens thousands of pages in one connection, so a tab, a session or a frame that is gone
// must leave nothing in the engine. Each test counts what is left after 100 of them.

import { describe, expect, it, vi } from "vitest";

// The engine's DOM parser needs the core wasm instance, which the unit-test embedder disallows.
// The scan only needs to describe a document with no scripts or frames.
vi.mock("../src/wasm.ts", () => ({
  scanDocument: () => ({
    title: "",
    baseHref: null,
    metaCsp: [],
    importMaps: [],
    scripts: [],
    iframes: [],
    modulePreloads: [],
  }),
  extractScriptDescriptorsFromDom: () => [],
  createDom: () => ({ free: () => {} }),
}));

// Only the isolate factory is faked, so what a navigation or a close starts and ends is what the
// engine does with a real page.
const factory = vi.hoisted(() => ({ create: (_url: string): unknown => undefined }));
vi.mock("../src/eval/page-script.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/eval/page-script.ts")>()),
  getOrCreatePageScript: (opts: { startupInput?: { url?: string | null } }) =>
    factory.create(opts.startupInput?.url ?? ""),
}));

import type { ReceivedUpstreamParams, UpstreamEventName } from "@kitesurf/jsrpc-types/page-script";
import { DedicatedWorkers } from "../src/cdp/dedicated-workers.ts";
import { dispatch, type DispatchCtx } from "../src/cdp/dispatch.ts";
import { makeChildFrameState } from "../src/cdp/frames.ts";
import { NetworkEventTracker } from "../src/cdp/network-events.ts";
import { changeLocalStorage } from "../src/cdp/storage-copies.ts";
import type { CdpRequest, TargetState } from "../src/cdp/types.ts";
import { findWheelQueues, getWheelQueue } from "../src/cdp/wheel-queue.ts";
import { createCookieJar } from "../src/cookies.ts";
import type { UpstreamEventHandler } from "../src/eval/page-script.ts";
import { DynamicWorkerBudget } from "../src/eval/worker-budget.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";
import { testClient } from "./client-state.ts";

const ROUNDS = 100;
const PAGE = "https://page.test/";
const NEXT = "https://next.test/";

// Answers every call of the engine with an empty reply, which each of them has to accept: a page
// can send anything.
function fakeIsolate(unload: () => Promise<unknown> = async () => ({})) {
  let handler: UpstreamEventHandler | null = null;
  const own: Record<string, unknown> = {
    setUpstreamEventHandler: (next: UpstreamEventHandler | null) => {
      handler = next;
    },
    unload,
  };
  const stub = new Proxy(own, {
    get: (methods, name) =>
      Reflect.get(methods, name) ?? (name === "then" ? undefined : async () => ({})),
  });
  const send = (event: UpstreamEventName, params: ReceivedUpstreamParams) =>
    handler?.(event, params);
  return { stub, send };
}

function setup() {
  const isolates = new Map<string, ReturnType<typeof fakeIsolate>>();
  const created: string[] = [];
  factory.create = (url) => {
    created.push(url);
    const isolate = isolates.get(url) ?? fakeIsolate();
    isolates.set(url, isolate);
    return isolate.stub;
  };
  const workerBudget = new DynamicWorkerBudget();
  const fetchDocument = async () =>
    new Response("<html></html>", { headers: { "content-type": "text/html" } });
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the fields these read.
  const ctx = {
    browser: {
      targets: new Map<string, TargetState>(),
      contexts: new Map(),
      screencasts: new Map(),
      sandboxOutbound: {
        external: false,
        parent: () => ({ fetch: fetchDocument }),
        loaded: () => ({ fetch: fetchDocument }),
        session: () => ({}),
        final: async () => new Response(""),
      },
      cookies: createCookieJar(),
      localStorage: new LocalStorage(new MemorySessionStore()),
      networkEvents: new NetworkEventTracker(() => {}, "tab-memory"),
      preNavScripts: new Map(),
      learnedInsertedScripts: new Map(),
      pendingBindings: new Set<string>(),
      runtimeEnabledSessions: new Set<string>(),
      execContextSeq: 3,
      workerBudget,
      dedicatedWorkers: new DedicatedWorkers(workerBudget, () => {}),
      rendererManager: null,
      rendererSessionId: null,
      engineSessionId: null,
      layoutMode: "full",
      attributionHeaders: {},
      wsClosing: false,
    },
    emit: () => {},
    env: {},
    ctx: { waitUntil: () => {} },
    connectionId: "tab-memory",
    client: testClient(),
    analytics: { now: () => 0, sessionAgeMs: () => 0, once: () => false, emit: () => {} },
  } as unknown as DispatchCtx;

  const send = async (sessionId: string | undefined, method: string, params: object = {}) => {
    const reply = await dispatch(ctx, { id: 1, sessionId, method, params } as CdpRequest);
    if ("error" in reply) throw new Error(`${method}: ${JSON.stringify(reply.error)}`);
    return reply.result as Record<string, string>;
  };
  const openTab = async () => {
    const { targetId } = await send(undefined, "Target.createTarget", { url: "about:blank" });
    const target = ctx.browser.targets.get(targetId!)!;
    return { targetId: targetId!, target, sessionId: await attach(targetId!) };
  };
  const attach = async (targetId: string) => {
    const { sessionId } = await send(undefined, "Target.attachToTarget", { targetId });
    return sessionId!;
  };
  return { ctx, send, openTab, attach, isolates, created, workerBudget };
}

const ENABLES = ["Runtime", "Network", "Log", "Debugger", "DOM", "CSS", "Fetch", "DOMStorage"];

// The entries of every Map, Set and array that the connection's state leads to. The tracker's
// list of requests has a limit of its own, and any page adds to it.
function entryCount({ browser }: DispatchCtx): number {
  const seen = new Set<unknown>();
  const queue: unknown[] = [browser];
  let count = 0;
  for (let item = queue.pop(); item !== undefined; item = queue.pop()) {
    if (typeof item !== "object" || item === null || seen.has(item)) continue;
    seen.add(item);
    if (item instanceof Map || item instanceof Set) {
      count += item.size;
      queue.push(...(item instanceof Map ? [...item].flat() : item));
      continue;
    }
    if (Array.isArray(item)) count += item.length;
    for (const [name, value] of Object.entries(item)) {
      if (name !== "records" && name !== "order") queue.push(value ?? null);
    }
  }
  return count;
}

async function countAfter(ctx: DispatchCtx, round: (index: number) => Promise<void>) {
  await round(0);
  const once = entryCount(ctx);
  for (let index = 1; index < ROUNDS; index++) await round(index);
  return { once, after: entryCount(ctx) };
}

describe("what is left in the engine", () => {
  it("is nothing of a closed tab", async () => {
    const { ctx, send, openTab, isolates, workerBudget } = setup();
    const other = await openTab(); // with Network enabled, so the engine goes on keeping bodies
    await send(other.sessionId, "Network.enable");
    const { once, after } = await countAfter(ctx, async (index) => {
      const { targetId, sessionId } = await openTab();
      for (const domain of ENABLES) await send(sessionId, `${domain}.enable`);
      await send(sessionId, "Page.navigate", { url: `https://site-${index}.test/` });
      await send(sessionId, "Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
      await send(undefined, "Target.closeTarget", { targetId });
      isolates.clear();
    });
    expect(after).toBe(once);
    expect(ctx.browser.runtimeEnabledSessions.size).toBe(0);
    expect(ctx.browser.networkEvents.retainedBodyBytes()).toBe(0);
    expect(workerBudget.live).toBe(0);
  }, 30_000);

  it("is nothing of a session that detached from a tab that stays", async () => {
    const { ctx, send, openTab, attach } = setup();
    const { targetId, sessionId: first } = await openTab();
    await send(first, "Page.navigate", { url: PAGE });
    const { once, after } = await countAfter(ctx, async () => {
      const sessionId = await attach(targetId);
      for (const domain of ENABLES) await send(sessionId, `${domain}.enable`);
      getWheelQueue(ctx.browser, targetId, sessionId);
      await send(undefined, "Target.detachFromTarget", { sessionId });
      await vi.waitFor(() => {
        expect(findWheelQueues(ctx.browser, targetId, sessionId)).toEqual([]);
      });
    });
    expect(after).toBe(once);
  }, 30_000);

  it("is nothing of a removed iframe, nor of one whose load ends later", async () => {
    const { ctx, send, openTab, isolates, workerBudget } = setup();
    const { target, sessionId } = await openTab();
    await send(sessionId, "Page.navigate", { url: PAGE });
    const page = isolates.get(PAGE)!;
    const { once, after } = await countAfter(ctx, async (index) => {
      const frameId = `frame-${index}`;
      const url = "https://frame.test/";
      page.send("kitesurf.frameAttached", { frameId, url, ownerBackendNodeId: 7 });
      const nested = makeChildFrameState({
        frameId: `nested-${index}`,
        parentFrameId: frameId,
        loaderId: "loader",
        url,
        name: "",
        ownerElementId: "",
        ownerBackendNodeId: 1,
        isCrossOrigin: true,
        delaysLoadEvent: false,
      });
      nested.pageScriptLease = workerBudget.acquire("oopif");
      nested.pageScript = fakeIsolate().stub as never;
      target.frames.set(nested.frameId, nested);
      await send(sessionId, "Page.createIsolatedWorld", { frameId, worldName: "world" });
      page.send("kitesurf.frameDetached", { frameId });
      page.send("kitesurf.frameNavigated", { frameId, url });
    });
    expect(after).toBe(once);
    expect([...target.frames.keys()]).toEqual([target.frameId]);
    expect(workerBudget.liveOf("oopif")).toBe(0);
  });

  it("is no isolate of a tab that closed while its page unloaded", async () => {
    const { ctx, send, openTab, isolates, created, workerBudget } = setup();
    for (let round = 0; round < ROUNDS; round++) {
      const { targetId, sessionId } = await openTab();
      const closing = () => send(undefined, "Target.closeTarget", { targetId });
      isolates.set(PAGE, fakeIsolate(closing));
      await send(sessionId, "Page.navigate", { url: PAGE });
      expect(await send(sessionId, "Page.navigate", { url: NEXT })).toMatchObject({
        errorText: "net::ERR_ABORTED",
      });
    }
    expect(created.filter((url) => url === NEXT)).toEqual([]);
    expect(ctx.browser.targets.size).toBe(0);
    expect(workerBudget.live).toBe(0);
  }, 30_000);

  it("is neither the scan of a loaded page nor a renderer that grew for another", async () => {
    const { ctx, send, openTab } = setup();
    const recycleIfIdle = vi.fn(() => false);
    ctx.browser.rendererManager = { recycleIfIdle } as never;
    const { target, sessionId } = await openTab();
    for (let round = 0; round < ROUNDS; round++) {
      await send(sessionId, "Page.navigate", { url: PAGE });
      expect(target.docScan).toBeNull();
    }
    expect(recycleIfIdle).toHaveBeenCalledTimes(ROUNDS);
    expect(recycleIfIdle).toHaveBeenCalledWith("wasm high-water recycle", 48 * 1024 * 1024);
  }, 30_000);

  it("is a short list of the contexts of earlier documents", async () => {
    const { send, openTab } = setup();
    const { target, sessionId } = await openTab();
    await send(sessionId, "Page.createIsolatedWorld", { worldName: "world" });
    for (let round = 0; round < 1.5 * ROUNDS; round++) {
      await send(sessionId, "Page.navigate", { url: PAGE });
    }
    expect(target.isolatedWorlds).toHaveLength(1);
    expect(target.retiredContextIds?.size).toBe(100);
  }, 30_000);
});

it("a request that never ends does not count as in flight once its record is gone", () => {
  const tracker = new NetworkEventTracker(() => {}, "never-ends");
  const begin = () =>
    tracker.beginRequest({
      url: PAGE,
      method: "GET",
      headers: {},
      type: "Fetch",
      initiator: { type: "script" },
      loaderId: "loader",
      frameId: "frame",
    });
  const endless = begin();
  expect(tracker.getInFlight()).toBe(1);
  for (let request = 0; request < 500; request++) tracker.failRequest(begin(), "net::ERR_FAILED");
  expect(tracker.knowsRequest(endless)).toBe(false);
  expect(tracker.getInFlight()).toBe(0);
  tracker.failRequest(endless, "net::ERR_ABORTED");
  expect(tracker.getInFlight()).toBe(0);
});

it("the storage of 100 origins stays under the limit, and the last ones stay", async () => {
  const { ctx } = setup();
  const storage = ctx.browser.localStorage;
  const value = "x".repeat(LOCAL_STORAGE_QUOTA_UNITS / 5);
  const origins = Array.from({ length: ROUNDS }, (_, index) => `https://site-${index}.test`);
  for (const origin of origins) {
    await changeLocalStorage(ctx, storage, origin, [{ op: "set", key: "k", value }], { url: null });
  }
  const kept = storage.origins();
  expect(kept).toEqual(origins.slice(-kept.length));
  expect(kept).toHaveLength(Math.floor(LOCAL_STORAGE_TOTAL_LIMIT_UNITS / (value.length + 257)));
});

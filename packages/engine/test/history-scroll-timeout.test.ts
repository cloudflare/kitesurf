// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The document a navigation leaves can be stuck in script. Saving its scroll position and
// restoring the destination's are both best-effort, so neither may hold the navigation open
// past the same bound the pre-navigate drain uses. Without the bound, Page.navigate waits for
// the page isolate's CPU cap (300s) instead of NAVIGATE_DRAIN_TIMEOUT_MS (1s).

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
  createDom: () => ({}),
}));

// Only the isolate factory is faked; every other page-script export stays real.
const pageScripts = vi.hoisted(() => new Map<string, unknown>());
vi.mock("../src/eval/page-script.ts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/eval/page-script.ts")>()),
  getOrCreatePageScript: (opts: { startupInput?: { url?: string | null } }) =>
    pageScripts.get(opts.startupInput?.url ?? ""),
}));

import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import { createPageTarget } from "../src/cdp/target.ts";
import { handlePage } from "../src/cdp/page.ts";
import { NetworkEventTracker } from "../src/cdp/network-events.ts";
import type { CdpRequest, TargetState } from "../src/cdp/types.ts";
import { createCookieJar } from "../src/cookies.ts";
import type { PageScriptStub, UpstreamEventHandler } from "../src/eval/page-script.ts";
import type { NavigateOptions } from "@kitesurf/jsrpc-types/page-script";
import type { SandboxOutboundOverride } from "../src/eval/outbound.ts";
import { DynamicWorkerBudget } from "../src/eval/worker-budget.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";
import { testClient } from "./client-state.ts";

const FIRST = "https://first.test/";
const NEXT = "https://next.test/";
const SID = "session-1";
const CONN = "connection-1";

// NAVIGATE_DRAIN_TIMEOUT_MS is 1s; the test's own timeout is the negative control.
const BOUNDED_WITHIN_MS = 4_000;

interface Scroll {
  scrollX: number;
  scrollY: number;
}

interface HistoryMove {
  delta: number;
  url: string;
}

function fakePageScript(
  opts: {
    scroll?: Scroll;
    state?: string;
    hangEntries?: boolean;
    evaluate?: "record" | "hang";
    traverse?: "move" | "move and hang" | "refuse" | "hang";
  } = {},
) {
  const evaluations: string[] = [];
  const moves: HistoryMove[] = [];
  const navigations: Array<NavigateOptions | undefined> = [];
  let handler: UpstreamEventHandler | null = null;
  const report = (kind: string, url: string, historyDelta?: number) =>
    handler?.("kitesurf.navigatedWithinDocument", {
      url,
      kind,
      navigationType: "historyApi",
      previousUrl: "",
      ...(historyDelta ? { historyDelta } : {}),
    });
  const askToMove = (delta: number) => handler?.("kitesurf.traverseHistory", { delta });
  // The first document is the only one these tests give a scroll position or a state.
  // Any other document's reply names a URL its entry does not have, so nothing is kept for it.
  const historyEntries = () => ({
    index: 0,
    entries: [
      {
        url: FIRST,
        state: opts.state ?? null,
        scrollX: 0,
        scrollY: 0,
        ...opts.scroll,
        scrollRestoration: "auto",
      },
    ],
  });
  const traverse = async (move: HistoryMove) => {
    moves.push(move);
    const moved = opts.traverse?.startsWith("move") === true;
    if (moved) report("traverse", move.url, move.delta);
    if (opts.traverse?.endsWith("hang")) return new Promise<never>(() => {});
    return { moved };
  };
  const stub = {
    setUpstreamEventHandler: (next: UpstreamEventHandler | null) => {
      handler = next;
    },
    navigate: async (_source: unknown, _url: string, options?: NavigateOptions) => {
      navigations.push(options);
      return {};
    },
    unload: async () => {
      script.onUnload();
      return { console: [], cookieWrites: [] };
    },
    close: () => {},
    killIsolate: () => {},
    queryDom: async (method: string, args: HistoryMove) => {
      if (method === "traverseHistory") return traverse(args);
      if (method !== "historyEntries") return {};
      if (opts.hangEntries) return new Promise<never>(() => {});
      return historyEntries();
    },
    evaluate: async (source: string) => {
      evaluations.push(source);
      if (opts.evaluate === "hang") return new Promise<never>(() => {});
      return undefined;
    },
  };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the RPC verbs this path calls.
  const pageScript = stub as unknown as PageScriptStub;
  const calls = { evaluations, moves, navigations };
  const script = { stub: pageScript, ...calls, report, askToMove, onUnload: () => {} };
  return script;
}

function setup() {
  pageScripts.clear();
  const cookies = createCookieJar();
  const emit = () => {};
  const fetchDocument = async () =>
    new Response("<html><head></head><body></body></html>", {
      headers: { "content-type": "text/html" },
    });
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only parent().fetch is used by navigate.
  const sandboxOutbound = {
    external: false,
    parent: () => ({ fetch: fetchDocument }),
    loaded: () => ({ fetch: fetchDocument }),
    session: () => ({}),
    final: async () => new Response(""),
  } as unknown as SandboxOutboundOverride;
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only fields the navigate path reads.
  const browser = {
    targets: new Map<string, TargetState>(),
    sandboxOutbound,
    cookies,
    contexts: new Map(),
    localStorage: new LocalStorage(new MemorySessionStore()),
    screencasts: new Map(),
    networkEvents: new NetworkEventTracker(emit, CONN),
    layoutMode: "full",
    cdpDebug: false,
    preNavScripts: new Map(),
    learnedInsertedScripts: new Map(),
    pendingBindings: new Set<string>(),
    execContextSeq: 1,
    workerBudget: new DynamicWorkerBudget(),
    dedicatedWorkers: {
      terminateTarget: () => {},
      terminateFrame: () => {},
      ownerFor: () => null,
    },
    skipSpeculativeRaster: false,
    fontDefer: false,
    attributionHeaders: {},
    wsClosing: false,
  } as unknown as DispatchCtx["browser"];
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only the fields dispatch reads.
  const ctx = {
    browser,
    emit,
    env: {},
    ctx: { waitUntil: () => {} },
    connectionId: CONN,
    client: testClient(),
    analytics: { now: () => 0, sessionAgeMs: () => 0, once: () => false, emit: () => {} },
  } as unknown as DispatchCtx;
  const target = createPageTarget(ctx, "about:blank");
  target.sessions.add(SID);
  const navigate = (url: string) =>
    handlePage(ctx, {
      id: 1,
      method: "Page.navigate",
      params: { url },
      sessionId: SID,
    } as CdpRequest);
  const navigateToHistoryEntry = (entryId: number) =>
    handlePage(ctx, {
      id: 2,
      method: "Page.navigateToHistoryEntry",
      params: { entryId },
      sessionId: SID,
    } as CdpRequest);
  const install = (url: string, script: ReturnType<typeof fakePageScript>) => {
    pageScripts.set(url, script.stub);
    return script;
  };
  return { ctx, target, navigate, navigateToHistoryEntry, install };
}

describe("history scroll is saved within a bound", () => {
  it("navigates away from a document that never answers historyEntries", async () => {
    const h = setup();
    h.target.pageScript = fakePageScript({ hangEntries: true }).stub;
    h.install(FIRST, fakePageScript());

    const started = Date.now();
    await h.navigate(FIRST);

    expect(Date.now() - started).toBeLessThan(BOUNDED_WITHIN_MS);
    expect(h.target.url).toBe(FIRST);
    // The unanswered read saved nothing; the navigation still committed.
    expect(h.target.navigationHistoryScroll.size).toBe(0);
  });

  it("saves the leaving document's scroll when it answers", async () => {
    const h = setup();
    h.install(FIRST, fakePageScript({ scroll: { scrollX: 10, scrollY: 20 } }));
    await h.navigate(FIRST);
    h.install(NEXT, fakePageScript());

    await h.navigate(NEXT);

    const first = h.target.navigationHistory.find((e) => e.url === FIRST);
    expect(first).toBeDefined();
    expect(h.target.navigationHistoryScroll.get(first!.id)).toEqual({ x: 10, y: 20 });
  });
});

describe("history scroll is restored within a bound", () => {
  it("restores the saved position on a history navigation", async () => {
    const h = setup();
    h.install(FIRST, fakePageScript({ scroll: { scrollX: 10, scrollY: 20 } }));
    await h.navigate(FIRST);
    h.install(NEXT, fakePageScript());
    await h.navigate(NEXT);
    const back = h.install(FIRST, fakePageScript({ evaluate: "record" }));
    const first = h.target.navigationHistory.find((e) => e.url === FIRST)!;

    await h.navigateToHistoryEntry(first.id);

    expect(back.evaluations).toEqual([expect.stringContaining("window.scrollTo(10, 20)")]);
  });

  it("returns when the restored document never answers the scroll call", async () => {
    const h = setup();
    h.install(FIRST, fakePageScript({ scroll: { scrollX: 10, scrollY: 20 } }));
    await h.navigate(FIRST);
    h.install(NEXT, fakePageScript());
    await h.navigate(NEXT);
    h.install(FIRST, fakePageScript({ evaluate: "hang" }));
    const first = h.target.navigationHistory.find((e) => e.url === FIRST)!;

    const started = Date.now();
    await h.navigateToHistoryEntry(first.id);

    expect(Date.now() - started).toBeLessThan(BOUNDED_WITHIN_MS);
    expect(h.target.url).toBe(FIRST);
  });
});

describe("a history navigation to an entry of the same document", () => {
  const ROUTE = `${FIRST}route`;
  const asked: HistoryMove[] = [{ delta: -1, url: FIRST }];

  async function goBack(traverse: "move" | "move and hang" | "refuse" | "hang", inFlight = false) {
    const h = setup();
    const page = h.install(FIRST, fakePageScript({ traverse }));
    await h.navigate(FIRST);
    page.report("pushState", ROUTE);
    expect(h.target.url).toBe(ROUTE);
    if (inFlight) h.target.loaderId = "a navigation that has not committed";
    h.install(FIRST, fakePageScript());
    const generation = h.target.navigateGeneration;

    const started = Date.now();
    await h.navigateToHistoryEntry(h.target.navigationHistory.find((e) => e.url === FIRST)!.id);

    expect(Date.now() - started).toBeLessThan(BOUNDED_WITHIN_MS);
    const current = h.target.navigationHistory[h.target.navigationHistoryIndex];
    expect([h.target.url, current?.url]).toEqual([FIRST, FIRST]);
    return { moves: page.moves, loaded: h.target.navigateGeneration !== generation };
  }

  it("keeps the document that moves", async () => {
    expect(await goBack("move")).toEqual({ moves: asked, loaded: false });
  });

  it("keeps the document that moved but whose listeners outlast the bound", async () => {
    expect(await goBack("move and hang")).toEqual({ moves: asked, loaded: false });
  });

  it.each(["refuse", "hang"] as const)("loads the entry on a %s answer", async (answer) => {
    expect(await goBack(answer)).toEqual({ moves: asked, loaded: true });
  });

  it("does not ask a document that a navigation is replacing", async () => {
    expect(await goBack("move", true)).toEqual({ moves: [], loaded: true });
  });
});

describe("a script's history navigation to another document", () => {
  async function openTwo() {
    const h = setup();
    h.install(FIRST, fakePageScript({ state: "kept text", scroll: { scrollX: 0, scrollY: 20 } }));
    await h.navigate(FIRST);
    const next = h.install(NEXT, fakePageScript());
    await h.navigate(NEXT);
    const back = h.install(FIRST, fakePageScript());
    return { ...h, next, back };
  }
  const at = ({ target }: { target: TargetState }) =>
    target.navigationHistory[target.navigationHistoryIndex]?.url;

  it("loads the entry and gives its document only its own", async () => {
    const h = await openTwo();
    expect(h.next.navigations[0]?.history).toMatchObject({
      before: 2,
      after: 0,
      entries: [{ url: NEXT, state: null }],
    });
    h.next.askToMove(-1);
    await vi.waitFor(() => expect(h.back.navigations.length).toBe(1));
    expect(h.back.navigations[0]).toMatchObject({
      navigationType: "back_forward",
      history: {
        before: 1,
        after: 1,
        index: 0,
        entries: [{ url: FIRST, state: "kept text", scrollY: 20 }],
      },
    });
    expect([h.target.url, at(h)]).toEqual([FIRST, FIRST]);
  });

  it("goes back once when the page asks again before the document is replaced", async () => {
    const h = await openTwo();
    // The unload comes after the history has moved and before the old page's events are dropped.
    // Asking from there must not count from the new entry.
    h.next.onUnload = () => void h.next.askToMove(-1);
    h.next.askToMove(-1);
    h.next.askToMove(-1);
    await vi.waitFor(() => expect(h.back.navigations.length).toBeGreaterThan(0));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect([h.target.url, at(h)]).toEqual([FIRST, FIRST]);
  });

  it("keeps the history where it is until the document commits", async () => {
    const h = await openTwo();
    h.install(FIRST, fakePageScript());
    const committed: Array<string | undefined> = [];
    const outbound = h.ctx.browser.sandboxOutbound;
    vi.spyOn(outbound, "parent").mockImplementation(() => {
      committed.push(at(h));
      throw new Error("no network");
    });
    h.next.askToMove(-1);
    await vi.waitFor(() => expect(committed).toEqual([NEXT]));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(at(h)).toBe(NEXT);
  });

  it("moves its own tab when that has no session and another tab has", async () => {
    const h = await openTwo();
    const other = createPageTarget(h.ctx, "about:blank");
    h.ctx.browser.targets.delete(h.target.targetId);
    h.ctx.browser.targets.set(h.target.targetId, h.target);
    h.target.sessions.clear();
    other.sessions.add("session-2");
    h.next.askToMove(-1);
    await vi.waitFor(() => expect(h.target.url).toBe(FIRST));
    expect(other.url).toBe("about:blank");
  });
});

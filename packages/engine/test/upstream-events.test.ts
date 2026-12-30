// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { ReceivedUpstreamParams, UpstreamEventName } from "@kitesurf/jsrpc-types/page-script";
import { makeMainFrameState } from "../src/cdp/frames.ts";
import { installUpstreamEventHandler } from "../src/cdp/page.ts";
import type { DispatchCtx } from "../src/cdp/dispatch.ts";
import type { DedicatedWorkers, WorkerOwner } from "../src/cdp/dedicated-workers.ts";
import type { CdpEvent, TargetState } from "../src/cdp/types.ts";
import { testClient } from "./client-state.ts";
import { NetworkEventTracker } from "../src/cdp/network-events.ts";
import { learnedScriptsFor, type LearnedScripts } from "../src/eval/learned-scripts.ts";
import type { PageScriptStub, UpstreamEventHandler } from "../src/eval/page-script.ts";
import type { WebStorageParams } from "@kitesurf/jsrpc-types/page-script";
import { StorageCopy } from "../src/cdp/storage-copies.ts";
import { LocalStorage } from "../src/state/local-storage.ts";
import { MemorySessionStore } from "../src/state/session-store.ts";

const BIG = 64 * 1024;

function installFor(isolateUrl: string, localStorage?: LocalStorage) {
  let handler: UpstreamEventHandler | null = null;
  const webStorageCalls: WebStorageParams[] = [];
  const stub = {
    setUpstreamEventHandler(h: UpstreamEventHandler | null) {
      handler = h;
    },
    webStorage: async (params: WebStorageParams) => {
      webStorageCalls.push(params);
      return { seq: 0 };
    },
  } as PageScriptStub;
  const targets = new Map<string, TargetState>();
  const store: LearnedScripts = new Map();
  const emitted: CdpEvent[] = [];
  const dedicatedWorkers = {
    ownerFor: (): WorkerOwner | null => null,
    terminateFrame: () => {},
  } as Partial<DedicatedWorkers>;
  const ctx = {
    browser: {
      wsClosing: false,
      learnedInsertedScripts: store,
      dedicatedWorkers,
      networkEvents: new NetworkEventTracker(() => {}, "test"),
      targets,
      contexts: new Map(),
      localStorage,
    },
    emit: (e: CdpEvent) => {
      emitted.push(e);
    },
    client: testClient(),
  } as DispatchCtx;
  const target = {
    type: "page",
    targetId: "T",
    frameId: "F",
    loaderId: "L",
    browserContextId: "",
    navigateGeneration: 1,
    url: isolateUrl,
    title: "",
    sessions: new Set<string>(),
    refetchOnPushState: false,
    navigationHistory: [{ id: 1, url: isolateUrl, userTypedURL: isolateUrl, title: "" }],
    navigationHistoryIndex: 0,
    nextNavigationHistoryId: 2,
    frames: new Map(),
    domStorageSessions: new Map(),
  } as TargetState;
  targets.set(target.targetId, target);
  const origin = localStorage ? new URL(isolateUrl).origin : "";
  const sessionStorage = localStorage?.forTab(target.targetId);
  const copyOf = (storage: LocalStorage | undefined) =>
    storage ? new StorageCopy(targets, target, 1, stub, storage, origin, isolateUrl) : undefined;
  const local = copyOf(localStorage);
  const session = copyOf(sessionStorage);
  void local?.seed();
  void session?.seed();
  installUpstreamEventHandler(ctx, target, stub, 1, isolateUrl, { local, session });
  const send = (event: UpstreamEventName, params: ReceivedUpstreamParams) =>
    handler!(event, params);
  return { store, emitted, target, send, ctx, stub, webStorageCalls, sessionStorage };
}

describe("kitesurf.insertedScriptRan", () => {
  it("files the script under the isolate's url while a navigate moved target.url", () => {
    const { store, target, send } = installFor("https://first.test/");
    target.url = "https://second.test/";
    send("kitesurf.insertedScriptRan", { url: "https://cdn.test/a.js", bytes: BIG, run: "boa" });
    expect(learnedScriptsFor(store, "https://second.test/")).toEqual([]);
    expect(learnedScriptsFor(store, "https://first.test/")).toEqual(["https://cdn.test/a.js"]);
  });
});

describe("kitesurf.localStorage", () => {
  const A = "https://a.test";

  it("applies an old document's writes after a navigation bumped the generation", () => {
    const storage = new LocalStorage(new MemorySessionStore());
    const { send, target } = installFor(`${A}/x`, storage);
    target.navigateGeneration = 2;
    send("kitesurf.localStorage", { ops: [{ op: "set", key: "k", value: "v" }, { op: "bad" }] });
    expect(storage.entries(A)).toEqual([["k", "v"]]);
  });

  it("acks the batch and reports it to the page's DOMStorage sessions", () => {
    const storage = new LocalStorage(new MemorySessionStore());
    const { send, target, emitted, webStorageCalls } = installFor(`${A}/x`, storage);
    target.domStorageSessions.set("s1", null);
    send("kitesurf.localStorage", { ops: [{ op: "set", key: "k", value: "v" }], seq: 4 });
    expect(storage.entries(A)).toEqual([["k", "v"]]);
    expect(webStorageCalls).toEqual([{ op: "apply", area: "local", ops: [], url: null, seq: 4 }]);
    const storageId = { securityOrigin: A, storageKey: `${A}/`, isLocalStorage: true };
    expect(emitted).toEqual([
      {
        method: "DOMStorage.domStorageItemAdded",
        params: { storageId, key: "k", newValue: "v" },
        sessionId: "s1",
      },
    ]);
  });

  it("keeps sessionStorage writes in the tab's area, apart from localStorage", () => {
    const storage = new LocalStorage(new MemorySessionStore());
    const { send, target, sessionStorage, webStorageCalls } = installFor(`${A}/x`, storage);
    target.domStorageSessions.set("s1", null);
    send("kitesurf.sessionStorage", { ops: [{ op: "set", key: "k", value: "v" }], seq: 2 });
    expect(sessionStorage?.entries(A)).toEqual([["k", "v"]]);
    expect(storage.entries(A)).toEqual([]);
    expect(webStorageCalls).toEqual([{ op: "apply", area: "session", ops: [], url: null, seq: 2 }]);
  });

  it("drops writes once the connection is closing", () => {
    const storage = new LocalStorage(new MemorySessionStore());
    const { send, ctx } = installFor(`${A}/x`, storage);
    ctx.browser.wsClosing = true;
    send("kitesurf.localStorage", { ops: [{ op: "set", key: "k", value: "v" }] });
    expect(storage.entries(A)).toEqual([]);
  });
});

describe("pageScriptUrl", () => {
  it("records the isolate's url, and a superseded install leaves it alone", () => {
    const { ctx, stub, target } = installFor("https://first.test/");
    expect(target.pageScriptUrl).toBe("https://first.test/");
    installUpstreamEventHandler(ctx, target, stub, 0, "https://stale.test/");
    expect(target.pageScriptUrl).toBe("https://first.test/");
  });
});

describe("kitesurf.navigatedWithinDocument", () => {
  const navigate = (isolateUrl: string, url: string, kind = "pushState") => {
    const h = installFor(isolateUrl);
    h.send("kitesurf.navigatedWithinDocument", {
      url,
      kind,
      navigationType: kind === "hash" ? "fragment" : "historyApi",
      previousUrl: isolateUrl,
    });
    return {
      url: h.target.url,
      history: h.target.navigationHistory.map((e) => e.url),
      emitted: h.emitted.flatMap((e) =>
        e.method === "Page.navigatedWithinDocument" ? [e.params.url] : [],
      ),
    };
  };

  it.each([
    ["https://a.test/x", "https://a.test/y?q#f"],
    ["data:text/html,doc", "data:text/html,doc#f"],
    ["about:blank", "about:blank#f"],
    ["file:///doc.html", "file:///doc.html?q"],
  ])("moves %s to %s", (from, to) => {
    expect(navigate(from, to)).toEqual({ url: to, history: [from, to], emitted: [to] });
  });

  it.each([
    ["https://a.test/x", "https://b.test/x"],
    ["https://a.test/x", "http://a.test/x"],
    ["https://a.test/x", "https://a.test:8443/x"],
    ["https://a.test/x", "https://user@a.test/x"],
    ["data:text/html,doc", "data:text/html,other"],
    ["about:blank", "about:srcdoc"],
    ["file:///doc.html", "file:///other.html"],
    ["https://a.test/x", "not a url"],
  ])("keeps %s when the page reports %s", (from, to) => {
    expect(navigate(from, to)).toEqual({ url: from, history: [from], emitted: [] });
    expect(navigate(from, to, "replaceState")).toEqual({ url: from, history: [from], emitted: [] });
  });
});

describe("the history that kitesurf.navigatedWithinDocument reports", () => {
  const page = "https://a.test/x";
  const report = (
    h: ReturnType<typeof installFor>,
    kind: string,
    fragment: string,
    historyDelta?: number,
  ) => {
    h.send("kitesurf.navigatedWithinDocument", {
      url: page + fragment,
      kind,
      navigationType: "fragment",
      previousUrl: h.target.url,
      ...(historyDelta ? { historyDelta } : {}),
    });
    const { navigationHistory, navigationHistoryIndex } = h.target;
    return [navigationHistory.map((e) => e.url.slice(page.length)), navigationHistoryIndex];
  };

  it("follows the page's pushes, replacements and traversals", () => {
    const h = installFor(page);
    h.target.navigationHistoryScroll = new Map();
    expect(report(h, "hash", "#a")).toEqual([["", "#a"], 1]);
    expect(report(h, "pushState", "#b")).toEqual([["", "#a", "#b"], 2]);
    expect(report(h, "traverse", "", -2)).toEqual([["", "#a", "#b"], 0]);
    expect(report(h, "traverse", "#a", 1)).toEqual([["", "#a", "#b"], 1]);
    expect(report(h, "hashReplace", "#c")).toEqual([["", "#c", "#b"], 1]);
    expect(report(h, "hash", "#d")).toEqual([["", "#c", "#d"], 2]);
  });

  it("drops earlier documents' entries first, then the ones the page drops", () => {
    const h = installFor(page);
    const { target } = h;
    target.navigationHistoryScroll = new Map([[-9, { x: 0, y: 5 }]]);
    const [own] = target.navigationHistory;
    const other = { ...own!, url: "https://b.test/" };
    const earlier = Array.from({ length: 10 }, (_, i) => ({ ...other, id: i - 9 }));
    target.navigationHistory.unshift(...earlier);
    target.navigationHistoryIndex = 10;

    for (let i = 1; i <= 45; i++) report(h, "pushState", `#${i}`);
    expect(target.navigationHistory.map((e) => e.id).slice(0, 6)).toEqual([-3, -2, -1, 0, 1, 2]);
    expect(target.navigationHistory.length).toBe(50);
    expect(target.navigationHistoryScroll.size).toBe(0);
    report(h, "traverse", "", -45);
    expect(target.navigationHistory[target.navigationHistoryIndex]).toBe(own);
    report(h, "traverse", "#45", 45);

    for (let i = 46; i <= 70; i++) report(h, "pushState", `#${i}`);
    const kept = Array.from({ length: 50 }, (_, i) => i + 21);
    expect(target.navigationHistory.map((e) => e.url)).toEqual(kept.map((i) => `${page}#${i}`));
    expect(target.navigationHistory.map((e) => e.id)).toEqual(kept.map((i) => i + 1));
    for (let i = 69; i >= 21; i--) report(h, "traverse", `#${i}`, -1);
    expect(target.navigationHistoryIndex).toBe(0);
  });

  it("lists a frame's step under the page's URL, and says nothing of it", () => {
    const h = installFor(page);
    h.target.navigationHistoryScroll = new Map();
    expect(report(h, "frameStep", "")).toEqual([["", ""], 1]);
    expect(report(h, "frameStep", "", -1)).toEqual([["", ""], 0]);
    expect(h.emitted).toEqual([]);
    expect(report(h, "replaceState", "#a")).toEqual([["#a", "#a"], 0]);
    expect(report(h, "frameStep", "#a", 1)).toEqual([["#a", "#a"], 1]);
    expect(report(h, "pushState", "#b")).toEqual([["#a", "#a", "#b"], 2]);
    expect(report(h, "replaceState", "#c")).toEqual([["#a", "#a", "#c"], 2]);
  });

  it("tells a frame's isolate the length, once for each change", () => {
    const h = installFor(page);
    h.target.navigationHistoryScroll = new Map();
    h.send("kitesurf.frameAttached", {
      frameId: "child",
      url: "https://child.test/",
      ownerBackendNodeId: 7,
    });
    const queryDom = vi.fn(async () => ({}));
    h.target.frames.get("child")!.pageScript = { queryDom } as never;
    report(h, "pushState", "#a");
    report(h, "replaceState", "#b");
    report(h, "traverse", "", -1);
    report(h, "traverse", "#b", 1);
    report(h, "frameStep", "#b");
    expect(queryDom.mock.calls).toEqual([
      ["setHistoryLength", { length: 2 }],
      ["setHistoryLength", { length: 3 }],
    ]);
  });

  it("ignores a traversal to an entry with another URL, or to none", () => {
    const h = installFor(page);
    const [entry] = h.target.navigationHistory;
    h.target.navigationHistory.unshift({ ...entry!, url: "https://b.test/" });
    h.target.navigationHistoryIndex = 1;
    report(h, "traverse", "#a", -1);
    report(h, "traverse", "#a", 9);
    expect(h.target.navigationHistoryIndex).toBe(1);
  });
});

describe("frame events while a navigate replaces the document", () => {
  const attach = (h: ReturnType<typeof installFor>, frameId: string) =>
    h.send("kitesurf.frameAttached", {
      frameId,
      url: "https://child.test/",
      ownerBackendNodeId: 7,
    });

  it("attaches a frame for the live document", () => {
    const h = installFor("https://first.test/");
    attach(h, "child");
    expect([...h.target.frames.keys()]).toEqual(["child"]);
  });

  it("drops them once Page.navigate reset the frames for the next loader", () => {
    const h = installFor("https://first.test/");
    // Page.navigate does this before the generation bump, while the isolate still runs.
    h.target.loaderId = "L2";
    h.target.url = "https://next.test/";
    h.target.frames = new Map();
    attach(h, "child");
    h.send("kitesurf.navigatedWithinDocument", {
      url: "https://first.test/pushed",
      kind: "pushState",
      navigationType: "historyApi",
      previousUrl: "https://first.test/",
    });
    expect([...h.target.frames.keys()]).toEqual([]);
    expect(h.target.url).toBe("https://next.test/");
    expect(h.emitted).toEqual([]);
  });
});

it.each([
  ["kitesurf.frameNavigated", { url: "https://attacker.test/" }],
  ["kitesurf.frameLifecycle", { name: "load" }],
  ["kitesurf.frameStoppedLoading", {}],
  ["kitesurf.frameDetached", {}],
] as const)("ignores %s naming the main frame", (event, params) => {
  const url = "https://first.test/";
  const h = installFor(url);
  const frame = makeMainFrameState({ frameId: "F", loaderId: "L", url });
  h.target.frames.set(frame.frameId, frame);
  h.target.sessions.add("client");
  // Avoid starting an OOPIF while exercising the unfixed cross-origin navigation.
  frame.oopifSpawning = true;
  h.send(event, { frameId: frame.frameId, ...params });
  expect(frame).toMatchObject({
    url,
    securityOrigin: "https://first.test",
    lifecycle: "init",
    detached: false,
  });
  expect(h.emitted).toEqual([]);
  h.send("kitesurf.frameAttached", { frameId: "child", url, ownerBackendNodeId: 7 });
  h.emitted.length = 0;
  h.send("kitesurf.frameNavigated", { frameId: "child", url: "https://first.test/next.html" });
  expect(h.target.frames.get("child")?.url).toBe("https://first.test/next.html");
  expect(
    h.emitted.some((e) => e.method === "Page.frameNavigated" && e.params.frame.id === "child"),
  ).toBe(true);
});

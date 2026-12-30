// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DocumentHistory } from "@kitesurf/jsrpc-types/shared";
import { DocumentImpl } from "../src/document.js";
import { KsHashChangeEvent, type KsPopStateEvent } from "../src/events/event.js";
import { getInternalState } from "../src/internal-state.js";
import { ksInternals } from "../src/internals.js";
import { encodeHistoryState } from "../src/util/history-state.js";
import { installWindow, location, type ShimWindow } from "../src/window.js";

interface GivenOpts {
  history: DocumentHistory;
  traverseHistory: (delta: number) => void;
  navigateFrame: (frame: object, url: string) => void;
}

const PAGE = "https://app.example/page";
const current = vi.hoisted(() => ({
  url: "",
  readyState: "complete",
  scroll: { x: 0, y: 0 },
  changes: [] as unknown[][],
  events: [] as unknown[],
  listener: null as (() => void) | null,
  opts: undefined as GivenOpts | undefined,
  framesMoved: [] as Array<[frame: object, url: string]>,
}));

vi.mock("../src/state.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/state.js")>()),
  getCurrentUrl: () => current.url,
  getDocumentUrl: () => current.url,
  get readyState() {
    return current.readyState;
  },
  get opts() {
    return current.opts;
  },
  setCurrentUrl: (url: string, kind: string, ...history: unknown[]) => {
    current.url = url;
    current.changes.push([url, kind, ...history]);
  },
}));
vi.mock("../src/layout/scroll.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/layout/scroll.js")>()),
  scrollOffset: () => current.scroll,
  setScrollOffset: (x: number, y: number) => {
    current.scroll = { x, y };
  },
}));
vi.mock("../src/events/dispatch.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/events/dispatch.js")>()),
  dispatchTrustedOnKey: (_key: unknown, event: unknown) => {
    current.events.push(event);
    current.listener?.();
    return true;
  },
}));

let history: ShimWindow["history"];

beforeEach(() => {
  vi.useFakeTimers();
  current.url = PAGE;
  current.readyState = "complete";
  current.scroll = { x: 0, y: 0 };
  current.changes = [];
  current.events = [];
  current.listener = null;
  current.opts = undefined;
  current.framesMoved = [];
  history = installWindow(new DocumentImpl()).windowObj.history;
});

afterEach(() => {
  getInternalState().frameContext = null;
  vi.useRealTimers();
});

function takeEvents(): unknown[][] {
  vi.runAllTimers();
  return current.events.splice(0).map((event) => {
    if (event instanceof KsHashChangeEvent) return ["hashchange", event.oldURL, event.newURL];
    return ["popstate", (event as KsPopStateEvent).state];
  });
}

// A move waits for a task of its own, which this runs. The events stay in current.events for
// takeEvents.
function move(delta: number): void {
  history.go(delta);
  vi.runAllTimers();
}

const NAVIGATIONS: Array<[string, () => void]> = [
  ["location.hash", () => (location.hash = "#a")],
  ["location.href", () => (location.href = "#a")],
  ["location.assign", () => location.assign(`${PAGE}#a`)],
];

it.each(NAVIGATIONS)("%s with a new fragment pushes an entry without a state", (_name, run) => {
  history.replaceState({ step: 0 }, "");
  current.changes = [];
  run();
  expect(current.changes).toEqual([[`${PAGE}#a`, "hash"]]);
  expect([history.length, history.state]).toEqual([2, null]);
  move(-1);
  expect([current.url, history.state]).toEqual([PAGE, { step: 0 }]);
});

it("a followed link pushes an entry, and following it again replaces that one", () => {
  ksInternals.enterFragment?.(`${PAGE}#a`, false);
  current.url = `${PAGE}#a`;
  ksInternals.enterFragment?.(`${PAGE}#a`, true);
  expect(history.length).toBe(2);
  move(-1);
  expect(current.url).toBe(PAGE);
});

it("an empty fragment is a fragment navigation that leaves none", () => {
  current.url = `${PAGE}#a`;
  location.hash = "";
  expect(current.changes).toEqual([[PAGE, "hash"]]);
});

it("location.replace replaces the current entry and its state", () => {
  history.pushState({ step: 1 }, "", "#a");
  location.replace("#b");
  expect(current.changes.at(-1)).toEqual([`${PAGE}#b`, "hashReplace"]);
  expect([history.length, history.state]).toEqual([2, null]);
  move(-1);
  expect(current.url).toBe(PAGE);
});

it("location.hash with the current fragment does nothing", () => {
  history.pushState({ step: 1 }, "", "#a");
  current.changes = [];
  location.hash = "#a";
  expect(current.changes).toEqual([]);
  expect([history.length, history.state]).toEqual([2, { step: 1 }]);
  expect(takeEvents()).toEqual([]);
});

it("location.href with the current fragment replaces the entry instead of loading", () => {
  history.pushState({ step: 1 }, "", "#a");
  current.changes = [];
  location.href = "#a";
  expect(current.changes).toEqual([[`${PAGE}#a`, "hashReplace"]]);
  expect([history.length, history.state]).toEqual([2, null]);
  expect(takeEvents()).toEqual([["popstate", null]]);
});

it("reload, go(0) and the current URL without a fragment load the page again", () => {
  location.href = PAGE;
  location.hash = "#a";
  location.reload();
  history.go(0);
  expect(current.changes).toEqual([
    [PAGE, "navigate", "replace"],
    [`${PAGE}#a`, "hash"],
    [`${PAGE}#a`, "navigate", "reload"],
    [`${PAGE}#a`, "navigate", "reload"],
  ]);
});

it("another page takes a new entry unless this one is replaced or still loading", () => {
  const next = "https://app.example/next";
  location.href = next;
  current.url = PAGE;
  location.replace(next);
  current.url = PAGE;
  current.readyState = "interactive";
  location.href = next;
  current.url = PAGE;
  getInternalState().dispatchingUserEvent = true;
  location.href = next;
  getInternalState().dispatchingUserEvent = false;
  expect(current.changes).toEqual([
    [next, "navigate"],
    [next, "navigate", "replace"],
    [next, "navigate", "replace"],
    [next, "navigate"],
  ]);
});

it("a fragment set while the document loads replaces the entry", () => {
  current.readyState = "interactive";
  location.hash = "#a";
  expect(current.changes).toEqual([[`${PAGE}#a`, "hashReplace"]]);
  expect(history.length).toBe(1);
});

it("traversal moves between fragment and pushState entries alike", () => {
  location.hash = "#a";
  location.hash = "#b";
  history.pushState({ step: 3 }, "", "#c");
  current.changes = [];
  move(-1);
  expect(history.state).toBe(null);
  move(-1);
  move(2);
  expect(history.state).toEqual({ step: 3 });
  move(1);
  move(-9);
  expect(current.changes).toEqual([
    [`${PAGE}#b`, "traverse", -1],
    [`${PAGE}#a`, "traverse", -1],
    [`${PAGE}#c`, "traverse", 2],
  ]);
  expect(history.length).toBe(4);
});

it("a new entry drops the ones ahead of it", () => {
  location.hash = "#a";
  location.hash = "#b";
  move(-2);
  location.hash = "#c";
  expect(history.length).toBe(2);
  move(1);
  expect(current.url).toBe(`${PAGE}#c`);
});

it("only the 50 newest entries stay, and back reaches each of them", () => {
  for (let step = 1; step <= 70; step++) history.pushState({ step }, "", `#${step}`);
  expect(history.length).toBe(50);
  current.changes = [];
  for (let moves = 0; moves < 60; moves++) move(-1);
  expect(current.changes.length).toBe(49);
  expect([current.url, history.state]).toEqual([`${PAGE}#21`, { step: 21 }]);
  move(49);
  expect([current.url, history.state]).toEqual([`${PAGE}#70`, { step: 70 }]);
  move(-1);
  location.hash = "#new";
  expect(history.length).toBe(50);
});

it("popstate comes before hashchange, which needs another fragment", () => {
  location.hash = "#a";
  expect(takeEvents()).toEqual([
    ["popstate", null],
    ["hashchange", PAGE, `${PAGE}#a`],
  ]);
  history.pushState({ step: 2 }, "", "#b");
  history.pushState({ step: 3 }, "", "/other#b");
  expect(takeEvents()).toEqual([]);
  move(-1);
  expect(takeEvents()).toEqual([["popstate", { step: 2 }]]);
  move(-1);
  expect(takeEvents()).toEqual([
    ["popstate", null],
    ["hashchange", `${PAGE}#b`, `${PAGE}#a`],
  ]);
});

it("traversal restores the scroll position unless the entry's page took it over", () => {
  current.scroll = { x: 0, y: 420 };
  location.hash = "#a";
  current.scroll = { x: 0, y: 900 };
  move(-1);
  expect(current.scroll.y).toBe(420);
  move(1);
  expect(current.scroll.y).toBe(900);
  history.scrollRestoration = "manual";
  move(-1);
  expect([current.scroll.y, history.scrollRestoration]).toEqual([420, "auto"]);
  move(1);
  expect([current.scroll.y, history.scrollRestoration]).toEqual([420, "manual"]);
});

it("a new entry starts with the scrollRestoration of the one it follows", () => {
  history.scrollRestoration = "manual";
  history.pushState(null, "", "/route");
  history.scrollRestoration = "auto";
  location.hash = "#a";
  expect(history.scrollRestoration).toBe("auto");
  move(-2);
  expect(history.scrollRestoration).toBe("manual");
});

it("a state is a copy, and one that cannot be copied adds no entry", () => {
  const state = { list: [1] };
  history.pushState(state, "", "#a");
  state.list.push(2);
  expect(history.state).toEqual({ list: [1] });
  expect(() => history.pushState({ run: () => {} }, "", "#b")).toThrow();
  expect([history.length, current.url]).toEqual([2, `${PAGE}#a`]);
});

const entry = (url: string, state: unknown) => ({
  url,
  state: encodeHistoryState(state),
  scrollX: 0,
  scrollY: 0,
  scrollRestoration: "auto" as const,
});

function openWith(given: DocumentHistory): number[] {
  const asked: number[] = [];
  current.opts = {
    history: given,
    traverseHistory: (delta) => asked.push(delta),
    navigateFrame: (frame, url) => current.framesMoved.push([frame, url]),
  };
  current.url = given.entries[given.index]!.url;
  history = installWindow(new DocumentImpl()).windowObj.history;
  return asked;
}

it("a document gets its entries back and asks the engine for the others", () => {
  const own = [entry(PAGE, { step: 0 }), entry(`${PAGE}#a`, { step: 1 })];
  const asked = openWith({ before: 2, after: 1, index: 1, entries: own });
  expect([history.length, history.state]).toEqual([5, { step: 1 }]);

  move(-1);
  expect(takeEvents()).toEqual([
    ["popstate", { step: 0 }],
    ["hashchange", `${PAGE}#a`, PAGE],
  ]);
  for (const delta of [-3, -2, 2, 3]) move(delta);
  expect([asked, current.url]).toEqual([[-2, 2], PAGE]);

  location.hash = "#b";
  expect(history.length).toBe(4);
  move(1);
  expect(asked).toEqual([-2, 2]);
});

it("the text of a state is not kept in what the engine gave", () => {
  const given = page({ page: 1 });
  openWith(given);
  expect(given.entries.map(({ state }) => state)).toEqual([null]);
  expect(history.state).toEqual({ page: 1 });
});

it("entries of earlier documents go first when the list is full", () => {
  const asked = openWith({ before: 48, after: 0, index: 0, entries: [entry(PAGE, null)] });
  for (let step = 1; step <= 3; step++) history.pushState({ step }, "", `#${step}`);
  expect(history.length).toBe(50);
  move(-3);
  expect(current.url).toBe(PAGE);
  move(-46);
  move(-47);
  expect(asked).toEqual([-46]);
});

it("the engine reads every entry with the scroll position it was left at", () => {
  current.scroll = { x: 0, y: 420 };
  history.replaceState({ step: 0 }, "");
  history.pushState({ step: 1 }, "", "#a");
  current.scroll = { x: 0, y: 7 };
  history.scrollRestoration = "manual";
  expect(ksInternals.historyEntries?.()).toEqual([
    { ...entry(PAGE, { step: 0 }), scrollY: 420 },
    { ...entry(`${PAGE}#a`, { step: 1 }), scrollY: 7, scrollRestoration: "manual" },
  ]);
});

it("the engine gets the newest states when they are too large together", () => {
  const large = "x".repeat(3 * 1024 * 1024);
  history.replaceState(large, "");
  history.pushState(large, "", "#a");
  const states = ksInternals.historyEntries?.().map(({ state }) => state?.length ?? 0);
  expect(states?.map((length) => length > 0)).toEqual([false, true]);
});

it("a move inside the document waits for a task of its own", () => {
  history.pushState({ step: 1 }, "", "#a");
  history.pushState({ step: 2 }, "", "#b");
  history.back();
  history.back();
  expect([current.url, history.state]).toEqual([`${PAGE}#b`, { step: 2 }]);
  expect(takeEvents()).toEqual([
    ["popstate", { step: 1 }],
    ["popstate", null],
    ["hashchange", `${PAGE}#b`, `${PAGE}#a`],
    ["hashchange", `${PAGE}#a`, PAGE],
  ]);
  expect(current.url).toBe(PAGE);
});

it("a frame asks for the steps past its own entries, without knowing the tab's", () => {
  const asked = openWith({ before: 0, after: 0, index: 0, entries: [entry(PAGE, null)] });
  getInternalState().frameContext = { parentOrigin: "" };
  history.pushState(null, "", "#a");
  move(-2);
  expect(current.url).toBe(`${PAGE}#a`);
  move(-1);
  expect(current.url).toBe(PAGE);
  move(-1);
  move(3);
  expect(asked).toEqual([-1, -1, 2]);
});

const page = (state: unknown) => ({
  before: 0,
  after: 0,
  index: 0,
  entries: [entry(PAGE, state)],
});

it("a navigated frame adds a step at the page's own entry", () => {
  openWith(page({ page: 1 }));
  const frame = { isConnected: true };
  ksInternals.enterFrameStep?.(frame, "/one", "/two");
  expect(current.changes).toEqual([[PAGE, "frameStep"]]);
  expect([history.length, history.state]).toEqual([2, { page: 1 }]);
  history.replaceState({ page: 2 }, "");

  move(-1);
  expect(current.changes.at(-1)).toEqual([PAGE, "frameStep", -1]);
  move(1);
  expect(current.framesMoved).toEqual([
    [frame, "/one"],
    [frame, "/two"],
  ]);
  expect([takeEvents(), history.state]).toEqual([[], { page: 2 }]);
});

it("history.length in a frame is the tab's, with the frame's own pushes on top", () => {
  openWith(page(null));
  ksInternals.setHistoryLength?.(3);
  expect(history.length).toBe(3);
  history.pushState(null, "", "#a");
  ksInternals.setHistoryLength?.(4);
  expect(history.length).toBe(5);
  ksInternals.setHistoryLength?.(50);
  expect(history.length).toBe(50);
});

it("a move over steps of the page and of frames does both", () => {
  openWith(page(null));
  const [first, second] = [{ isConnected: true }, { isConnected: true }];
  ksInternals.enterFrameStep?.(first, "/one", "/two");
  history.pushState({ page: 1 }, "", "#a");
  ksInternals.enterFrameStep?.(second, "/x", "/y");
  move(-3);
  expect(current.changes.at(-1)).toEqual([PAGE, "traverse", -3]);
  expect(current.framesMoved).toEqual([
    [first, "/one"],
    [second, "/x"],
  ]);
  expect(takeEvents()).toEqual([
    ["popstate", null],
    ["hashchange", `${PAGE}#a`, PAGE],
  ]);
});

it("a frame that left the page is dropped from the steps after it", () => {
  openWith(page(null));
  const frame = { isConnected: true };
  ksInternals.enterFrameStep?.(frame, "/one", "/two");
  frame.isConnected = false;
  history.pushState(null, "", "#a");
  expect(ksInternals.currentFrames?.().size).toBe(0);
  expect(history.length).toBe(3);
});

it("the steps of frames survive the document, for the frames of its markup", () => {
  openWith(page({ page: 1 }));
  const [markup, inserted] = [{ isConnected: true }, { isConnected: true }];
  ksInternals.adoptFrames?.([{}, markup]);
  ksInternals.enterFrameStep?.(inserted, "/x", "/y");
  ksInternals.enterFrameStep?.(markup, "/one", "/two");
  const entries = ksInternals.historyEntries?.() ?? [];
  const same = { ...entry(PAGE, null), continues: true };
  expect(entries).toEqual([
    { ...entry(PAGE, { page: 1 }), frames: [[1, "/one"]] },
    { ...same, frames: [[1, "/one"]] },
    { ...same, frames: [[1, "/two"]] },
  ]);

  openWith({ before: 0, after: 0, index: 2, entries });
  const again = { isConnected: true };
  ksInternals.adoptFrames?.([{}, again]);
  expect([...(ksInternals.currentFrames?.() ?? [])]).toEqual([[again, "/two"]]);
  expect([history.length, history.state]).toEqual([3, { page: 1 }]);
  move(-1);
  expect(current.framesMoved).toEqual([[again, "/one"]]);
  expect(takeEvents()).toEqual([]);
});

it("the scroll position is restored between popstate and hashchange", () => {
  current.scroll = { x: 0, y: 420 };
  location.hash = "#a";
  takeEvents();
  current.scroll = { x: 0, y: 900 };
  const seen: number[] = [];
  current.listener = () => {
    seen.push(current.scroll.y);
    current.scroll = { x: 0, y: 7 };
    history.replaceState({ rendered: true }, "");
  };
  move(-1);
  expect(takeEvents().map(([type]) => type)).toEqual(["popstate", "hashchange"]);
  expect(seen).toEqual([900, 420]);
});

it("a popstate listener that adds an entry keeps the scroll position it set", () => {
  current.scroll = { x: 0, y: 420 };
  history.pushState({ step: 1 }, "", "/route");
  current.listener = () => {
    history.pushState({ step: 2 }, "", "/next");
    current.scroll = { x: 0, y: 7 };
  };
  move(-1);
  expect(takeEvents()).toEqual([["popstate", null]]);
  expect(current.scroll.y).toBe(7);
});

it("the engine moves the page only to an entry it holds, named by distance and URL", () => {
  const route = "https://app.example/route";
  history.pushState({ step: 1 }, "", "#a");
  history.pushState({ step: 2 }, "", route);
  current.changes = [];
  const ask = (delta: number, url: string) => ksInternals.traverseHistory?.(delta, url);
  const refused = [ask(-3, PAGE), ask(-1, PAGE), ask(1, route), ask(0, route)];
  expect(refused).toEqual([false, false, false, false]);
  expect([current.changes, takeEvents()]).toEqual([[], []]);

  expect(ask(-1, `${PAGE}#a`)).toBe(true);
  expect(current.changes).toEqual([[`${PAGE}#a`, "traverse", -1]]);
  expect(history.state).toEqual({ step: 1 });
  expect(takeEvents()).toEqual([
    ["popstate", { step: 1 }],
    ["hashchange", route, `${PAGE}#a`],
  ]);
});

it.each(["assign", "replace"] as const)("location.%s without a URL throws and stays", (method) => {
  expect(location[method]).toHaveLength(1);
  expect(() => Reflect.apply(location[method], location, [])).toThrow(TypeError);
  expect(current.changes).toEqual([]);
  Reflect.apply(location[method], location, [undefined]);
  expect(current.url).toBe("https://app.example/undefined");
});

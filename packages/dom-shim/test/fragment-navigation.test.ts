// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DocumentImpl } from "../src/document.js";
import { KsHashChangeEvent, type KsPopStateEvent } from "../src/events/event.js";
import { ksInternals } from "../src/internals.js";
import { installWindow, location, type ShimWindow } from "../src/window.js";

const PAGE = "https://app.example/page";
const current = vi.hoisted(() => ({
  url: "",
  readyState: "complete",
  scroll: { x: 0, y: 0 },
  changes: [] as unknown[][],
  events: [] as unknown[],
  listener: null as (() => void) | null,
}));

vi.mock("../src/state.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/state.js")>()),
  getCurrentUrl: () => current.url,
  getDocumentUrl: () => current.url,
  get readyState() {
    return current.readyState;
  },
  setCurrentUrl: (url: string, kind: string, ...delta: number[]) => {
    current.url = url;
    current.changes.push([url, kind, ...delta]);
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
  history = installWindow(new DocumentImpl()).windowObj.history;
});

afterEach(() => {
  vi.useRealTimers();
});

function takeEvents(): unknown[][] {
  vi.runAllTimers();
  return current.events.splice(0).map((event) => {
    if (event instanceof KsHashChangeEvent) return ["hashchange", event.oldURL, event.newURL];
    return ["popstate", (event as KsPopStateEvent).state];
  });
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
  history.back();
  expect([current.url, history.state]).toEqual([PAGE, { step: 0 }]);
});

it("a followed link pushes an entry, and following it again replaces that one", () => {
  ksInternals.enterFragment?.(`${PAGE}#a`, false);
  current.url = `${PAGE}#a`;
  ksInternals.enterFragment?.(`${PAGE}#a`, true);
  expect(history.length).toBe(2);
  history.back();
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
  history.back();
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

it("reload, and the current URL when it has no fragment, load the page again", () => {
  location.href = PAGE;
  location.hash = "#a";
  location.reload();
  expect(current.changes).toEqual([
    [PAGE, "navigate"],
    [`${PAGE}#a`, "hash"],
    [`${PAGE}#a`, "navigate"],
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
  history.back();
  expect(history.state).toBe(null);
  history.back();
  history.go(2);
  expect(history.state).toEqual({ step: 3 });
  history.forward();
  history.go(-9);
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
  history.go(-2);
  location.hash = "#c";
  expect(history.length).toBe(2);
  history.forward();
  expect(current.url).toBe(`${PAGE}#c`);
});

it("only the 50 newest entries stay, and back reaches each of them", () => {
  for (let step = 1; step <= 70; step++) history.pushState({ step }, "", `#${step}`);
  expect(history.length).toBe(50);
  current.changes = [];
  for (let moves = 0; moves < 60; moves++) history.back();
  expect(current.changes.length).toBe(49);
  expect([current.url, history.state]).toEqual([`${PAGE}#21`, { step: 21 }]);
  history.go(49);
  expect([current.url, history.state]).toEqual([`${PAGE}#70`, { step: 70 }]);
  history.back();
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
  history.back();
  expect(takeEvents()).toEqual([["popstate", { step: 2 }]]);
  history.back();
  expect(takeEvents()).toEqual([
    ["popstate", null],
    ["hashchange", `${PAGE}#b`, `${PAGE}#a`],
  ]);
});

it("traversal restores the scroll position unless the page took it over", () => {
  current.scroll = { x: 0, y: 420 };
  location.hash = "#a";
  current.scroll = { x: 0, y: 900 };
  history.back();
  expect(current.scroll.y).toBe(420);
  history.forward();
  expect(current.scroll.y).toBe(900);
  history.scrollRestoration = "manual";
  history.back();
  expect(current.scroll.y).toBe(900);
});

it("the scroll position is restored again between popstate and hashchange", () => {
  current.scroll = { x: 0, y: 420 };
  location.hash = "#a";
  takeEvents();
  const seen: number[] = [];
  current.listener = () => {
    seen.push(current.scroll.y);
    current.scroll = { x: 0, y: 7 };
    history.replaceState({ rendered: true }, "");
  };
  history.back();
  expect(takeEvents().map(([type]) => type)).toEqual(["popstate", "hashchange"]);
  expect(seen).toEqual([420, 420]);
});

it("a popstate listener that adds an entry keeps the scroll position it set", () => {
  current.scroll = { x: 0, y: 420 };
  history.pushState({ step: 1 }, "", "/route");
  current.listener = () => {
    history.pushState({ step: 2 }, "", "/next");
    current.scroll = { x: 0, y: 7 };
  };
  history.back();
  expect(takeEvents()).toEqual([["popstate", null]]);
  expect(current.scroll.y).toBe(7);
});

it("the engine moves the page only to an entry it holds, named by distance and URL", () => {
  const route = "https://app.example/route";
  history.pushState({ step: 1 }, "", "#a");
  history.pushState({ step: 2 }, "", route);
  current.changes = [];
  const move = (delta: number, url: string) => ksInternals.traverseHistory?.(delta, url);
  const refused = [move(-3, PAGE), move(-1, PAGE), move(1, route), move(0, route)];
  expect(refused).toEqual([false, false, false, false]);
  expect([current.changes, takeEvents()]).toEqual([[], []]);

  expect(move(-1, `${PAGE}#a`)).toBe(true);
  expect(current.changes).toEqual([[`${PAGE}#a`, "traverse", -1]]);
  expect(history.state).toEqual({ step: 1 });
  expect(takeEvents()).toEqual([
    ["popstate", { step: 1 }],
    ["hashchange", route, `${PAGE}#a`],
  ]);
});

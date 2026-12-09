// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// MediaQueryList is an EventTarget that dispatches change when its matches flip.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("MediaQueryList extends EventTarget and dispatches change on viewport change", async ({
  page,
}) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const initial = await page.evaluate(() => {
    const list = matchMedia("(min-width: 600px)");
    const changes: Array<Record<string, unknown>> = [];
    (globalThis as typeof globalThis & { __mql: MediaQueryList }).__mql = list;
    (globalThis as typeof globalThis & { __changes: Array<Record<string, unknown>> }).__changes =
      changes;
    list.addEventListener("change", (event) => {
      const change = event as MediaQueryListEvent;
      changes.push({
        via: "listener",
        media: change.media,
        matches: change.matches,
        isMediaQueryListEvent: event instanceof MediaQueryListEvent,
      });
    });
    list.onchange = (event) => {
      changes.push({ via: "onchange", matches: event.matches });
    };
    return {
      matches: list.matches,
      media: list.media,
      isMediaQueryList: list instanceof MediaQueryList,
      isEventTarget: list instanceof EventTarget,
      hasOnchange: typeof list.onchange === "function",
      addListener: typeof list.addListener === "function",
      removeListener: typeof list.removeListener === "function",
    };
  });
  expect(initial).toEqual({
    matches: true,
    media: "(min-width: 600px)",
    isMediaQueryList: true,
    isEventTarget: true,
    hasOnchange: true,
    addListener: true,
    removeListener: true,
  });

  await page.setViewport({ width: 400, height: 300 });
  const narrow = await page.evaluate(() => {
    const scope = globalThis as typeof globalThis & {
      __mql: MediaQueryList;
      __changes: Array<Record<string, unknown>>;
    };
    return { matches: scope.__mql.matches, changes: scope.__changes.slice() };
  });
  expect(narrow).toEqual({
    matches: false,
    changes: [
      {
        via: "listener",
        media: "(min-width: 600px)",
        matches: false,
        isMediaQueryListEvent: true,
      },
      { via: "onchange", matches: false },
    ],
  });

  await page.setViewport({ width: 800, height: 600 });
  const wide = await page.evaluate(() => {
    const scope = globalThis as typeof globalThis & {
      __mql: MediaQueryList;
      __changes: Array<Record<string, unknown>>;
    };
    return { matches: scope.__mql.matches, changes: scope.__changes.slice() };
  });
  expect(wide.matches).toBe(true);
  expect(wide.changes).toHaveLength(4);
  expect(wide.changes[2]).toEqual({
    via: "listener",
    media: "(min-width: 600px)",
    matches: true,
    isMediaQueryListEvent: true,
  });
  expect(wide.changes[3]).toEqual({ via: "onchange", matches: true });

  // Removing every listener/handler stops change notifications; re-subscribing resumes them.
  await page.evaluate(() => {
    const scope = globalThis as typeof globalThis & {
      __mql: MediaQueryList;
      __onceCount: number;
      __abortCount: number;
    };
    scope.__mql.onchange = null;
    scope.__onceCount = 0;
    scope.__abortCount = 0;
    const onceList = matchMedia("(min-width: 600px)");
    onceList.addEventListener("change", () => scope.__onceCount++, { once: true });
    // A { once: true } listener skipped by stopImmediatePropagation stays tracked for next change.
    const blockedOnceList = matchMedia("(min-width: 600px)");
    blockedOnceList.addEventListener(
      "change",
      (event) => {
        event.stopImmediatePropagation();
      },
      { once: true },
    );
    blockedOnceList.addEventListener("change", () => scope.__onceCount++, { once: true });
    const abortController = new AbortController();
    const abortList = matchMedia("(min-width: 600px)");
    abortList.addEventListener("change", () => scope.__abortCount++, {
      signal: abortController.signal,
    });
    abortController.abort();
  });

  await page.setViewport({ width: 400, height: 300 });
  await page.setViewport({ width: 800, height: 600 });
  const afterUnsub = await page.evaluate(() => {
    const scope = globalThis as typeof globalThis & {
      __changes: Array<Record<string, unknown>>;
      __onceCount: number;
      __abortCount: number;
    };
    return {
      // Only the permanent listener fired twice (onchange was cleared to null).
      onchangeCount: scope.__changes.filter((entry) => entry.via === "onchange").length,
      listenerCount: scope.__changes.filter((entry) => entry.via === "listener").length,
      onceCount: scope.__onceCount,
      abortCount: scope.__abortCount,
    };
  });
  expect(afterUnsub).toEqual({
    onchangeCount: 2,
    listenerCount: 4,
    onceCount: 2,
    abortCount: 0,
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// performance.eventCounts: RUM libraries read the EventCounts maplike on their event-timing
// path, and crash or skip it when the property is undefined.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// TypeScript's lib.dom declares only forEach on EventCounts, though the maplike exposes the rest.
interface EventCountsMaplike extends Iterable<[string, number]> {
  readonly size: number;
  get(type: string): number | undefined;
  has(type: string): boolean;
  entries(): IterableIterator<[string, number]>;
  keys(): IterableIterator<string>;
  values(): IterableIterator<number>;
  forEach(callback: (value: number, key: string) => void, thisArg?: unknown): void;
}

test("performance.eventCounts counts events dispatched through EventTarget", async ({ page }) => {
  await setContent(page, "<button id=b>b</button>");
  const result = await page.evaluate(() => {
    const counts = performance.eventCounts as EventCountsMaplike;
    const initialSize = counts.size;
    const initialEntries = [...counts];
    const initialHasClick = counts.has("click");
    const initialHasKeydown = counts.has("keydown");
    const initialClick = counts.get("click");
    const initialKeydown = counts.get("keydown");
    const hasLoad = counts.has("load");
    const getLoad = counts.get("load");
    const body = document.body;
    body.dispatchEvent(new Event("click"));
    body.dispatchEvent(new Event("keydown"));
    const clickBeforeElementClick = counts.get("click");
    const button = document.getElementById("b") as HTMLButtonElement;
    button.click();
    const byForEach: [string, number][] = [];
    counts.forEach((value, key) => {
      byForEach.push([key, value]);
    });
    let constructError = "";
    try {
      new EventCounts();
    } catch (error) {
      constructError = (error as Error).name;
    }
    const mutators = ["set", "clear", "delete"].filter(
      (name) => Reflect.get(counts, name) !== undefined,
    );
    return {
      isInstance: counts instanceof EventCounts,
      tag: Object.prototype.toString.call(counts),
      initialSize,
      initialEntries,
      initialHasClick,
      initialHasKeydown,
      initialClick,
      initialKeydown,
      hasLoad,
      getLoad,
      size: counts.size,
      click: counts.get("click"),
      clickBeforeElementClick,
      keydown: counts.get("keydown"),
      hasClick: counts.has("click"),
      hasUnknown: counts.has("nope"),
      entries: [...counts],
      keys: [...counts.keys()],
      values: [...counts.values()],
      byForEach,
      mutators,
      constructError,
    };
  });
  expect(result.isInstance).toBe(true);
  expect(result.tag).toBe("[object EventCounts]");
  // The spec seeds every supported Event Timing type at 0. Load/pageshow are not in that set.
  expect(result.initialSize).toBe(36);
  expect(result.initialSize).toBe(result.initialEntries.length);
  expect(result.initialHasClick).toBe(true);
  expect(result.initialHasKeydown).toBe(true);
  expect(result.initialClick).toBe(0);
  expect(result.initialKeydown).toBe(0);
  expect(result.hasLoad).toBe(false);
  expect(result.getLoad).toBeUndefined();
  const click = result.click ?? 0;
  const clickBeforeElementClick = result.clickBeforeElementClick ?? 0;
  expect(click).toBeGreaterThanOrEqual(1);
  expect(clickBeforeElementClick).toBeGreaterThanOrEqual(1);
  // element.click() dispatches one click at the element, which bubbles as one count.
  expect(click).toBe(clickBeforeElementClick + 1);
  expect(result.keydown).toBeGreaterThanOrEqual(1);
  expect(result.hasClick).toBe(true);
  expect(result.hasUnknown).toBe(false);
  expect(result.size).toBe(result.entries.length);
  expect(result.entries).toContainEqual(["click", click]);
  expect(result.keys).toEqual(expect.arrayContaining(["click", "keydown"]));
  expect(result.values).toEqual(result.entries.map(([, count]) => count));
  expect(result.byForEach).toEqual(result.entries);
  expect(result.mutators).toEqual([]);
  expect(result.constructError).toBe("TypeError");
});

test("marks and measures still work with eventCounts installed", async ({ page }) => {
  await setContent(page, "<p>marks</p>");
  const result = await page.evaluate(() => {
    performance.mark("x");
    performance.measure("x");
    const counts = performance.eventCounts as EventCountsMaplike;
    return {
      marks: performance.getEntriesByName("x", "mark").length,
      measures: performance.getEntriesByName("x", "measure").length,
      count: counts.get("x"),
    };
  });
  expect(result).toEqual({ marks: 1, measures: 1, count: undefined });
});

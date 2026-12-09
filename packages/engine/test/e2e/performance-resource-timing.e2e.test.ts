// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// PerformanceResourceTiming entries are recorded for page fetches, and the resource/longtask
// entry types are observable. Long tasks have no source in the engine, so the class exists but
// no longtask entry is produced.
import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

declare const PerformanceLongTaskTiming: unknown;
declare const TaskAttributionTiming: unknown;

type ResourceEntry = PerformanceEntry & {
  initiatorType: string;
  responseEnd: number;
};

const FIXTURE_URL = "http://127.0.0.1:8787/__fixtures/accessibility.html";

async function openFixture(page: Page): Promise<void> {
  await page.goto(FIXTURE_URL, { waitUntil: "load" });
}

test("resource and longtask interfaces are exposed (boa)", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => ({
    resource: typeof PerformanceResourceTiming,
    longTask: typeof PerformanceLongTaskTiming,
    taskAttribution: typeof TaskAttributionTiming,
    supported: PerformanceObserver.supportedEntryTypes,
  }));
  expect(result.resource).toBe("function");
  expect(result.longTask).toBe("function");
  expect(result.taskAttribution).toBe("function");
  expect(result.supported).toContain("resource");
  expect(result.supported).toContain("longtask");
}, 120_000);

test("a page fetch records a resource timing entry (boa)", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    const url = new URL(`/__fixtures/accessibility.html?rt=${Date.now()}`, location.href).href;
    const before = performance.getEntriesByType("resource").length;
    await fetch(url, { cache: "no-store" });
    const entries = performance.getEntriesByType("resource");
    const last = entries[entries.length - 1] as ResourceEntry | undefined;
    return {
      before,
      after: entries.length,
      tag: last ? Object.prototype.toString.call(last) : "",
      initiatorType: last ? last.initiatorType : "",
      nameMatches: last ? last.name.indexOf("rt=") >= 0 : false,
      hasDuration: last ? typeof last.duration === "number" : false,
      responseEnd: last ? typeof last.responseEnd : "",
    };
  });
  expect(result.after).toBe(result.before + 1);
  expect(result.tag).toBe("[object PerformanceResourceTiming]");
  expect(result.initiatorType).toBe("fetch");
  expect(result.nameMatches).toBe(true);
  expect(result.hasDuration).toBe(true);
  expect(result.responseEnd).toBe("number");
}, 120_000);

// Negative control: marks and the navigation entry are unchanged by resource recording.
test("marks and navigation entries are not resource entries (boa)", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => {
    const mark = performance.mark("rt-negative");
    const resource = performance.getEntriesByType("resource");
    return {
      markType: mark.entryType,
      resourceHasMark: resource.some((entry) => entry.name === "rt-negative"),
      navigation: performance.getEntriesByType("navigation").length,
    };
  });
  expect(result.markType).toBe("mark");
  expect(result.resourceHasMark).toBe(false);
  expect(result.navigation).toBe(1);
}, 120_000);

test("resource timing buffer caps at 250, fires resourcetimingbufferfull, and respects resize", async ({
  page,
}) => {
  await openFixture(page);
  const result = await page.evaluate(async () => {
    performance.clearResourceTimings();
    let fullEvents = 0;
    let onFullEvents = 0;
    performance.addEventListener("resourcetimingbufferfull", () => {
      fullEvents++;
    });
    performance.onresourcetimingbufferfull = () => {
      onFullEvents++;
    };
    let observedCount = 0;
    const observer = new PerformanceObserver((list) => {
      observedCount += list.getEntries().length;
    });
    observer.observe({ type: "resource" });

    // Run 255 fetches in small batches to exceed the default 250-entry buffer limit.
    for (let batch = 0; batch < 255; batch += 15) {
      const requests: Array<Promise<Response>> = [];
      for (let i = batch; i < Math.min(255, batch + 15); i++) {
        requests.push(fetch(`/__fixtures/accessibility.html?cap=${i}`, { cache: "no-store" }));
      }
      const responses = await Promise.all(requests);
      await Promise.all(responses.map((response) => response.text()));
    }
    const cappedLength = performance.getEntriesByType("resource").length;
    const eventsAtCap = { fullEvents, onFullEvents };

    // Raising the limit allows more entries and re-arms resourcetimingbufferfull at the new cap.
    performance.setResourceTimingBufferSize(252);
    for (let i = 0; i < 4; i++) {
      const response = await fetch(`/__fixtures/accessibility.html?grow=${i}`, {
        cache: "no-store",
      });
      await response.text();
    }
    const afterGrowLength = performance.getEntriesByType("resource").length;
    const eventsAfterGrow = { fullEvents, onFullEvents };

    // clearResourceTimings empties the buffer and allows recording again.
    performance.clearResourceTimings();
    const afterClearLength = performance.getEntriesByType("resource").length;
    const response = await fetch("/__fixtures/accessibility.html?after-clear=1", {
      cache: "no-store",
    });
    await response.text();
    await new Promise((resolve) => setTimeout(resolve, 20));
    observedCount += observer.takeRecords().length;
    observer.disconnect();
    return {
      cappedLength,
      eventsAtCap,
      afterGrowLength,
      eventsAfterGrow,
      afterClearLength,
      afterClearFetchLength: performance.getEntriesByType("resource").length,
      observedCount,
    };
  });
  expect(result.cappedLength).toBe(250);
  expect(result.eventsAtCap).toEqual({ fullEvents: 5, onFullEvents: 5 });
  expect(result.afterGrowLength).toBe(252);
  expect(result.eventsAfterGrow).toEqual({ fullEvents: 7, onFullEvents: 7 });
  expect(result.afterClearLength).toBe(0);
  expect(result.afterClearFetchLength).toBe(1);
  // Negative control: observers still receive entries even after the buffer is full.
  expect(result.observedCount).toBe(260);
}, 120_000);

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

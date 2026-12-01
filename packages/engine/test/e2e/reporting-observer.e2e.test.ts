// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ReportingObserver exposes the interface and receives a csp-violation report for a script the
// gate refuses. Reports are queued and delivered on a later task, like Chrome's.
import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ORIGIN = "https://ks.invalid";

async function openPolicyDoc(page: Page, params: Record<string, string>): Promise<void> {
  const url = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  await page.goto(url.toString(), { waitUntil: "load" });
}

async function waitForReports(page: Page): Promise<unknown[]> {
  await page
    .waitForFunction(() => ((window as { __reports?: unknown[] }).__reports ?? []).length > 0, {
      timeout: 10_000,
    })
    .catch(() => {});
  return page.evaluate(() => (window as { __reports?: unknown[] }).__reports ?? []) as Promise<
    unknown[]
  >;
}

test("ReportingObserver has the expected shape and lifecycle (boa)", async ({ page }) => {
  await setContent(page, "<!doctype html><title>reporting observer</title>");
  const result = await page.evaluate(() => {
    const outcome = (fn: () => unknown): string => {
      try {
        fn();
        return "did-not-throw";
      } catch (error) {
        return (error as Error).name;
      }
    };
    const observer = new ReportingObserver(() => {}, { types: ["csp-violation"] });
    const initial = observer.takeRecords().length;
    observer.observe();
    observer.disconnect();
    return {
      tag: Object.prototype.toString.call(observer),
      badCallback: outcome(() => Reflect.construct(ReportingObserver, [1])),
      initial,
      afterDisconnect: observer.takeRecords().length,
      reportConstructor: outcome(() => new Report()),
    };
  });
  expect(result).toEqual({
    tag: "[object ReportingObserver]",
    badCallback: "TypeError",
    initial: 0,
    afterDisconnect: 0,
    reportConstructor: "TypeError",
  });
}, 120_000);

// A parser script is gated while the document is parsed, before page script can register an
// observer, so the observer inserts a script itself and the runtime gate queues the report.
function observerBody(disconnect = false, block = true): string {
  return (
    `<script nonce="n0nce">` +
    `window.__reports = [];` +
    `window.__observer = new ReportingObserver(function (records) {` +
    `window.__reports = records.map(function (record) {` +
    `return { type: record.type, directive: record.body.effectiveDirective, disposition: record.body.disposition };` +
    `});` +
    `}, { types: ["csp-violation"] });` +
    `window.__observer.observe();` +
    (disconnect ? `window.__observer.disconnect();` : "") +
    `var s = document.createElement("script");` +
    `s.textContent = ${JSON.stringify(block ? "window.__blocked = true;" : "window.__ran = true;")};` +
    `document.head.appendChild(s);` +
    `</script>`
  );
}

test("a blocked script queues a csp-violation report", async ({ page }) => {
  await openPolicyDoc(page, { csp: "script-src 'nonce-n0nce'", body: observerBody() });
  expect(await waitForReports(page)).toEqual([
    { type: "csp-violation", directive: "script-src", disposition: "enforce" },
  ]);
}, 120_000);

test("a report-only policy delivers a report and still runs the script", async ({ page }) => {
  await openPolicyDoc(page, {
    cspReportOnly: "script-src 'none'",
    body: observerBody(false, false),
  });
  const reports = await waitForReports(page);
  const ran = await page.evaluate(() => (window as { __ran?: boolean }).__ran === true);
  expect(reports).toEqual([
    { type: "csp-violation", directive: "script-src", disposition: "report" },
  ]);
  expect(ran).toBe(true);
}, 120_000);

test("disconnect stops delivery", async ({ page }) => {
  await openPolicyDoc(page, {
    csp: "script-src 'nonce-n0nce'",
    body: observerBody(true),
  });
  await new Promise((resolve) => setTimeout(resolve, 500));
  const reports = await page.evaluate(() => (window as { __reports?: unknown[] }).__reports ?? []);
  expect(reports).toEqual([]);
}, 120_000);

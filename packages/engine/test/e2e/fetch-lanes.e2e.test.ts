// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { env } from "cloudflare:test";
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const PAGE = "http://127.0.0.1:8787/__fixtures/xhr-boot.html";
const SLOW_BODY = "window.__slowScriptRan = true;";

interface LaneRun {
  elapsed: number;
  abortName: string;
  statuses: number[];
  bodies: string[];
}

const probeScript = (withAbort: boolean) => `(async () => {
  const slow = (query, init) =>
    fetch("/__fixtures/slow-script?ms=1000&" + query, { cache: "no-store", ...init });
  const started = performance.now();
  const results = await Promise.all(
    Array.from({ length: 24 }, (_, i) =>
      slow("i=" + i).then(async (res) => ({
        status: res.status,
        body: await res.text(),
      })),
    ),
  );
  const elapsed = performance.now() - started;
  let abortName = "";
  if (${withAbort}) {
    const holders = Array.from({ length: 6 }, (_, i) =>
      slow("hold=" + i).then((res) => res.text()),
    );
    const ctrl = new AbortController();
    const aborted = slow("abort=1", { signal: ctrl.signal }).then(
      () => "resolved",
      (e) => e && e.name,
    );
    setTimeout(() => ctrl.abort(), 50);
    abortName = await aborted;
    await Promise.all(holders);
  }
  return {
    elapsed,
    abortName,
    statuses: results.map((r) => r.status),
    bodies: results.map((r) => r.body),
  };
})()`;

async function probe(page: Page, withAbort: boolean): Promise<LaneRun> {
  await page.goto(PAGE, { waitUntil: "domcontentloaded", timeout: 30000 });
  return (await page.evaluate(probeScript(withAbort))) as LaneRun;
}

test("24 concurrent page fetches finish in one slow wave and abort while slots are held", async ({
  page,
}) => {
  const got = await probe(page, true);
  expect(got.statuses).toEqual(Array.from({ length: 24 }, () => 200));
  expect(got.bodies).toEqual(Array.from({ length: 24 }, () => SLOW_BODY));
  expect(got.abortName).toBe("AbortError");
  expect(got.elapsed).toBeLessThan(3000);
});

test("KITESURF_FETCH_LANES=0 limits 24 page fetches to four slow rounds", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_NO_FETCH_LANES });
  const page = await browser.newPage();
  try {
    const got = await probe(page, false);
    expect(got.statuses).toEqual(Array.from({ length: 24 }, () => 200));
    expect(got.bodies).toEqual(Array.from({ length: 24 }, () => SLOW_BODY));
    expect(got.elapsed).toBeGreaterThanOrEqual(3900);
  } finally {
    await page.close();
  }
});

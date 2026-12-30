// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parser script order in the source pipeline (an OOPIF child has no parent bundle): async
// scripts run when their bytes arrive, between or after the ordered deferred and module scripts.
// Expected orders are measured in Chrome with the same response delays.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const FRAME = "https://ks-other.invalid";
const HOST = "https://ks.invalid/__fixtures/lifecycle.html";

const RECORDER = `<script>
globalThis.__order = [];
document.addEventListener("DOMContentLoaded", () => __order.push("DCL"));
addEventListener("load", () => {
  __order.push("LOAD");
  parent.postMessage(JSON.stringify(__order), "*");
});
</script>`;

const classic = (tag: string, ms: number): string =>
  `${FRAME}/__fixtures/order-script.js?tag=${tag}&ms=${ms}`;
const moduleScript = (tag: string, ms: number): string =>
  `${FRAME}/__fixtures/order-module.js?tag=${tag}&ms=${ms}`;

async function orderOf(page: Page, body: string): Promise<string[]> {
  await page.goto(HOST, { waitUntil: "load" });
  await page.evaluate(
    `window.__childOrder = null;
     addEventListener("message", (e) => { window.__childOrder = String(e.data); });`,
  );
  const src = `${FRAME}/__fixtures/policy-doc.html?body=${encodeURIComponent(RECORDER + body)}`;
  await page.evaluate((url) => {
    const frame = document.createElement("iframe");
    frame.src = url;
    document.body.appendChild(frame);
  }, src);
  await expect.poll(() => page.evaluate("window.__childOrder"), { timeout: 20_000 }).not.toBeNull();
  return JSON.parse(String(await page.evaluate("window.__childOrder")));
}

test("an async script that arrives first runs before a slow deferred and module script", async ({
  page,
}) => {
  const body =
    `<script async src="${classic("A", 50)}"></script>` +
    `<script defer src="${classic("D", 400)}"></script>` +
    `<script type="module" src="${moduleScript("M", 450)}"></script>` +
    `<script>__order.push("inline")</script>`;
  expect(await orderOf(page, body)).toEqual(["inline", "A", "D", "M", "DCL", "LOAD"]);
});

test("an async script that arrives late runs after DOMContentLoaded", async ({ page }) => {
  const body =
    `<script async src="${classic("A", 500)}"></script>` +
    `<script defer src="${classic("D", 50)}"></script>` +
    `<script type="module" src="${moduleScript("M", 100)}"></script>` +
    `<script>__order.push("inline")</script>`;
  expect(await orderOf(page, body)).toEqual(["inline", "D", "M", "DCL", "A", "LOAD"]);
});

test("deferred and module scripts run in document order, each waiting for its own bytes", async ({
  page,
}) => {
  const body =
    `<script defer src="${classic("D1", 100)}"></script>` +
    `<script type="module" src="${moduleScript("M1", 250)}"></script>` +
    `<script defer src="${classic("D2", 50)}"></script>` +
    `<script type="module" src="${moduleScript("M2", 50)}"></script>`;
  expect(await orderOf(page, body)).toEqual(["D1", "M1", "D2", "M2", "DCL", "LOAD"]);
});

test("an async script runs between deferred scripts when it arrives between them", async ({
  page,
}) => {
  const body =
    `<script defer src="${classic("D1", 100)}"></script>` +
    `<script async src="${classic("A", 180)}"></script>` +
    `<script defer src="${classic("D2", 350)}"></script>`;
  expect(await orderOf(page, body)).toEqual(["D1", "A", "D2", "DCL", "LOAD"]);
});

test("a module async script runs when its bytes arrive, before or after a slow module", async ({
  page,
}) => {
  const fast =
    `<script type="module" async src="${moduleScript("MA", 50)}"></script>` +
    `<script type="module" src="${moduleScript("M", 400)}"></script>` +
    `<script>__order.push("inline")</script>`;
  expect(await orderOf(page, fast)).toEqual(["inline", "MA", "M", "DCL", "LOAD"]);
  const slow =
    `<script type="module" async src="${moduleScript("MA", 600)}"></script>` +
    `<script type="module" src="${moduleScript("M", 50)}"></script>` +
    `<script>__order.push("inline")</script>`;
  expect(await orderOf(page, slow)).toEqual(["inline", "M", "DCL", "MA", "LOAD"]);
});

test("an async script runs while a slow parser-blocking script is still fetching", async ({
  page,
}) => {
  const body =
    `<script async src="${classic("A", 50)}"></script>` +
    `<script src="${classic("R", 300)}"></script>` +
    `<script>__order.push("inline")</script>`;
  expect(await orderOf(page, body)).toEqual(["A", "R", "inline", "DCL", "LOAD"]);
});

test("an inline module with async runs before a slow deferred script", async ({ page }) => {
  const body =
    `<script type="module" async>__order.push("IMA")</script>` +
    `<script defer src="${classic("D", 150)}"></script>`;
  expect(await orderOf(page, body)).toEqual(["IMA", "D", "DCL", "LOAD"]);
});

test("a script-inserted external script runs after DOMContentLoaded and before load", async ({
  page,
}) => {
  const body =
    `<script>
__order.push("inline1");
var s = document.createElement("script");
s.src = ${JSON.stringify(classic("I", 100))};
document.head.appendChild(s);
__order.push("inserted-sync-return");
</script>` + `<script>__order.push("inline2")</script>`;
  expect(await orderOf(page, body)).toEqual([
    "inline1",
    "inserted-sync-return",
    "inline2",
    "DCL",
    "I",
    "LOAD",
  ]);
});

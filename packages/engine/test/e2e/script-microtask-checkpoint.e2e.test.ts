// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Classic scripts run as separate tasks, so each one ends with a microtask checkpoint.
// https://html.spec.whatwg.org/multipage/webappapis.html#perform-a-microtask-checkpoint

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PROMISE_ORDER_MARKUP = `<script>
  window.log = [];
  Promise.resolve().then(() => window.log.push("micro1"));
  window.log.push("sync1");
</script>
<script>
  window.logAtSecond = window.log.slice();
  window.log.push("sync2");
</script>`;

test("a promise callback from one classic script runs before the next script", async ({ page }) => {
  await setContent(page, PROMISE_ORDER_MARKUP);

  const report = await page.evaluate(() => {
    const scope = window as typeof window & { log: string[]; logAtSecond: string[] };
    return { log: scope.log, logAtSecond: scope.logAtSecond };
  });

  expect(report.logAtSecond).toEqual(["sync1", "micro1"]);
  expect(report.log).toEqual(["sync1", "micro1", "sync2"]);
});

const SLOTCHANGE_ORDER_MARKUP = `<custom-el><span>hi</span></custom-el>
<script>
  window.log = [];
  customElements.define("custom-el", class extends HTMLElement {
    constructor() {
      super();
      const root = this.attachShadow({ mode: "open" });
      root.innerHTML = "<slot></slot>";
      root.querySelector("slot").addEventListener("slotchange", () => {
        window.log.push("slotchange");
      });
    }
  });
</script>
<script>
  window.logAtSecond = window.log.slice();
  window.log.push("sync2");
</script>`;

test("an upgrade's slotchange fires before the next classic script", async ({ page }) => {
  await setContent(page, SLOTCHANGE_ORDER_MARKUP);

  const report = await page.evaluate(() => {
    const scope = window as typeof window & { log: string[]; logAtSecond: string[] };
    return { log: scope.log, logAtSecond: scope.logAtSecond };
  });

  expect(report.logAtSecond).toEqual(["slotchange"]);
  expect(report.log).toEqual(["slotchange", "sync2"]);
});

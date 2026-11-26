// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML's "already started" flag belongs to the script element, not its URL, and scripts inside
// a shadow root run when the host connects, without document.currentScript.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("two script elements for one URL both run; re-inserting one does not", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
      window.__runs = 0;
      window.__loads = 0;
      var src = "data:text/javascript,window.__runs%2B%2B";
      var first = document.createElement("script");
      first.src = src;
      first.onload = function () { window.__loads++; };
      var second = document.createElement("script");
      second.src = src;
      second.onload = function () { window.__loads++; };
      document.head.appendChild(first);
      document.head.appendChild(second);
      window.__reinsert = function () { document.head.appendChild(first); };
    </script>`,
  );

  await page.waitForFunction(() => Reflect.get(globalThis, "__loads") === 2, { timeout: 30_000 });
  expect(await page.evaluate(() => Reflect.get(globalThis, "__runs"))).toBe(2);

  await page.evaluate(() => Reflect.get(globalThis, "__reinsert")());
  await new Promise((resolve) => setTimeout(resolve, 500));
  expect(
    await page.evaluate(() => ({
      runs: Reflect.get(globalThis, "__runs"),
      loads: Reflect.get(globalThis, "__loads"),
    })),
  ).toEqual({ runs: 2, loads: 2 });
});

test("an external script removed before its fetch completes still runs", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
      window.__removedRuns = 0;
      var script = document.createElement("script");
      script.src = "data:text/javascript,window.__removedRuns%2B%2B";
      document.head.appendChild(script);
      script.parentNode.removeChild(script);
    </script>`,
  );

  await page.waitForFunction(() => Reflect.get(globalThis, "__removedRuns") === 1, {
    timeout: 30_000,
  });
});

test("a script in a detached shadow root runs when its host connects, without currentScript", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><body><script>
      window.__shadowRuns = [];
      window.__restored = [];
      var modes = ["open", "closed"];
      for (var i = 0; i < modes.length; i++) {
        var host = document.createElement("div");
        var root = host.attachShadow({ mode: modes[i] });
        var script = document.createElement("script");
        script.textContent = "window.__shadowRuns.push(document.currentScript === null);";
        root.appendChild(script);
        var before = document.currentScript;
        document.body.appendChild(host);
        window.__restored.push(document.currentScript === before);
      }
    </script></body>`,
  );

  await page.waitForFunction(() => Reflect.get(globalThis, "__shadowRuns").length === 2, {
    timeout: 30_000,
  });
  expect(await page.evaluate(() => Reflect.get(globalThis, "__shadowRuns"))).toEqual([true, true]);
  // The enclosing script's document.currentScript comes back after each shadow script.
  expect(await page.evaluate(() => Reflect.get(globalThis, "__restored"))).toEqual([true, true]);
});

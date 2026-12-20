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

test("an inserted classic script parses a long leading-dot decimal", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      var script = document.createElement("script");
      script.textContent = "document.body.dataset.result = .12345678912345678;";
      document.head.appendChild(script);
    </script></body>`,
  );

  expect(await page.evaluate(() => document.body.dataset.result)).toBe("0.12345678912345678");
});

test("a script in a detached shadow root runs when its host connects, without currentScript", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><body><script>
       window.__shadowRuns = [];
       window.__restored = [];
       window.__beforeConnect = [];
      var modes = ["open", "closed"];
      for (var i = 0; i < modes.length; i++) {
        var host = document.createElement("div");
        var root = host.attachShadow({ mode: modes[i] });
        var script = document.createElement("script");
         script.textContent = "window.__shadowRuns.push(document.currentScript === null);";
         root.appendChild(script);
         window.__beforeConnect.push(window.__shadowRuns.length);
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
  expect(await page.evaluate(() => Reflect.get(globalThis, "__beforeConnect"))).toEqual([0, 1]);
  // The enclosing script's document.currentScript comes back after each shadow script.
  expect(await page.evaluate(() => Reflect.get(globalThis, "__restored"))).toEqual([true, true]);
});

test("connecting a shadow host does not call its overridden selector method", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    Reflect.set(globalThis, "__shadowOverrideRuns", 0);
    const host = document.createElement("div");
    const root = host.attachShadow({ mode: "closed" });
    const script = document.createElement("script");
    script.textContent = "globalThis.__shadowOverrideRuns++";
    root.appendChild(script);
    host.querySelectorAll = () => {
      throw new Error("page override");
    };
    document.body.appendChild(host);
    return Reflect.get(globalThis, "__shadowOverrideRuns");
  });
  expect(result).toBe(1);
});

test("connecting a host runs nested shadow scripts in shadow-including order", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    Reflect.set(globalThis, "__shadowOrder", []);
    const script = (name: string) => {
      const el = document.createElement("script");
      el.textContent = `globalThis.__shadowOrder.push("${name}")`;
      return el;
    };
    const host = document.createElement("div");
    const shadow = host.attachShadow({ mode: "closed" });
    const nested = document.createElement("div");
    nested.attachShadow({ mode: "open" }).appendChild(script("nested-shadow"));
    nested.appendChild(script("nested-light"));
    shadow.append(script("shadow-first"), nested, script("shadow-last"));
    host.appendChild(script("light"));
    document.body.appendChild(host);
    return Reflect.get(globalThis, "__shadowOrder");
  });
  expect(result).toEqual(["shadow-first", "nested-shadow", "nested-light", "shadow-last", "light"]);
});

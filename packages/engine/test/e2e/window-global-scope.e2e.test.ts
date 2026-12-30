// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("replacing a host method on the global replaces it on the window", async ({ page }) => {
  await setContent(page, "<p>global scope</p>");
  expect(
    await page.evaluate(() => {
      const original = queueMicrotask;
      const readers = () => [queueMicrotask, globalThis.queueMicrotask, window.queueMicrotask];
      const replacement = () => {};
      globalThis.queueMicrotask = replacement;
      const replaced = readers().map((value) => value === replacement);
      globalThis.queueMicrotask = original;
      return { replaced, restored: readers().map((value) => value === original) };
    }),
  ).toEqual({ replaced: [true, true, true], restored: [true, true, true] });
});

test("assigning window.globalThis keeps the realm global and window working", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__r = {};
      window.globalThis = window;
      __r.windowGlobalThis = window.globalThis === window;
      __r.storeIsWindow = globalThis.window === window;
      __r.missingInWindow = "missingGlobalThisProbe" in window;
      __r.missingInGlobal = "missingGlobalThisProbe" in globalThis;
      window.normalMirrorProbe = 7;
      __r.mirrored = normalMirrorProbe === 7;
    </script>`,
    { waitUntil: "domcontentloaded" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    windowGlobalThis: true,
    storeIsWindow: true,
    missingInWindow: false,
    missingInGlobal: false,
    mirrored: true,
  });
});

test("assigning an unforgeable window property no-ops instead of throwing", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__r = {};
      try { window.document = 5; __r.sloppy = "no-op"; }
      catch (e) { __r.sloppy = "throw: " + e.message; }
      try { window.window = 5; __r.sloppyWindow = "no-op"; }
      catch (e) { __r.sloppyWindow = "throw: " + e.message; }
      __r.documentIntact = !!(window.document && window.document.getElementById);
      __r.windowIntact = window.window === window;
      (function () {
        "use strict";
        try { window.document = 5; __r.strict = "no throw"; }
        catch (e) { __r.strict = e.constructor.name; }
      })();
    </script>`,
    { waitUntil: "domcontentloaded" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    sloppy: "no-op",
    sloppyWindow: "no-op",
    documentIntact: true,
    windowIntact: true,
    strict: "TypeError",
  });
});

test("an accessor defined on window is readable as a bare global", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__r = {};
      var backing = { n: 1 };
      Object.defineProperty(window, "liveHandle", {
        configurable: true,
        get: function () { return backing; },
      });
      __r.viaWindow = window.liveHandle.n;
      try { __r.bare = liveHandle.n; } catch (e) { __r.bare = "throw: " + e.message; }
      // Live, not a snapshot taken at define time.
      backing = { n: 2 };
      try { __r.bareAfterSwap = liveHandle.n; } catch (e) { __r.bareAfterSwap = "throw: " + e.message; }
       // A getter with no setter stays read-only on both sides.
       window.liveHandle = { n: 99 };
       __r.afterAssign = window.liveHandle.n;
       (function () {
         "use strict";
         try { window.liveHandle = { n: 99 }; __r.strictAssign = "no throw"; }
         catch (e) { __r.strictAssign = e.constructor.name; }
       })();
    </script>
    <script>
      // A separate, later-parsed script: issue 3 in the report.
      try { window.__r.bareFromNextScript = liveHandle.n; }
      catch (e) { window.__r.bareFromNextScript = "throw: " + e.message; }
    </script>`,
    { waitUntil: "domcontentloaded" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    viaWindow: 1,
    bare: 1,
    bareAfterSwap: 2,
    afterAssign: 2,
    strictAssign: "TypeError",
    bareFromNextScript: 2,
  });
});

test("install(window) publishes both accessors and values to bare scope", async ({ page }) => {
  await setContent(
    page,
    `<script>
      var lib = {
        document: document,
        window: window,
        Path: function Path() {},
        settings: { applyMatrix: true },
      };
      Object.defineProperty(lib, "view", {
        enumerable: true,
        get: function () { return { pixelRatio: 2 }; },
      });

      function install(scope) {
        ["view"].forEach(function (key) {
          Object.defineProperty(scope, key, {
            configurable: true,
            get: function () { return lib[key]; },
          });
        });
        for (var key in lib) if (lib[key]) scope[key] = lib[key];
      }

      window.__r = {};
      try { install(window); __r.install = "ok"; }
      catch (e) { __r.install = "throw: " + e.message; }
      __r.bareView = typeof view === "object" && view.pixelRatio;
      __r.barePath = typeof Path;
      __r.bareSettings = settings.applyMatrix;
      // The unforgeable names the copy loop walked over are untouched.
      __r.documentIntact = !!document.getElementById;
    </script>`,
    { waitUntil: "domcontentloaded" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    install: "ok",
    bareView: 2,
    barePath: "function",
    bareSettings: true,
    documentIntact: true,
  });
});

test("engine-synthesized events survive a page overwriting window.Event", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__r = { fired: [] };
      document.addEventListener("DOMContentLoaded", function () { __r.fired.push("DOMContentLoaded"); });
      window.addEventListener("load", function () { __r.fired.push("load"); });
      function LibEvent(type) { this.type = type; }
      window.Event = LibEvent;
      __r.globalEventIsLibs = Event === LibEvent;
    </script>`,
    { waitUntil: "load" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    fired: ["DOMContentLoaded", "load"],
    globalEventIsLibs: true,
  });
});

test("CDP input and history survive a page overwriting the event globals", async ({ page }) => {
  await setContent(
    page,
    `<input id="t" type="text">
     <script>
       window.__r = { seen: [] };
       ["MouseEvent","PointerEvent","WheelEvent","InputEvent","KeyboardEvent","HashChangeEvent","PopStateEvent"]
         .forEach(function (n) { window[n] = function Hijacked() {}; });
       __r.hijacked = typeof MouseEvent === "function" && MouseEvent.name === "Hijacked";
       ["click","input","popstate","hashchange"].forEach(function (t) {
         (t === "popstate" || t === "hashchange" ? window : document)
           .addEventListener(t, function () { __r.seen.push(t); });
       });
     </script>`,
    { waitUntil: "load" },
  );

  await page.click("#t");
  await page.type("#t", "hi");
  await page.evaluate(() => {
    history.pushState({ a: 1 }, "", location.href + "#one");
    history.back();
  });
  await new Promise((r) => setTimeout(r, 300));

  const { out, value } = await page.evaluate(() => ({
    out: (globalThis as any).__r,
    value: (document.getElementById("t") as HTMLInputElement).value,
  }));
  expect(out.hijacked).toBe(true);
  expect(out.seen).toContain("click");
  expect(out.seen).toContain("input");
  expect(value).toBe("hi");
});

test("an inserted script reads the page's global screen and navigator", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const script = document.createElement("script");
    script.textContent = `window.__windGlobals = JSON.stringify({
      orientation: typeof screen.orientation,
      listener: typeof screen.orientation.addEventListener,
      same: screen === globalThis.screen,
      windowSame: window === globalThis.window,
      navigatorSame: navigator === globalThis.navigator,
    });`;
    document.body.appendChild(script);
    return {
      ...JSON.parse(String(Reflect.get(globalThis, "__windGlobals"))),
      onePageScreen: window.screen === screen && window.screen === window.screen,
    };
  });
  expect(result).toEqual({
    onePageScreen: true,
    orientation: "object",
    listener: "function",
    same: true,
    windowSame: true,
    navigatorSame: true,
  });
});

test("inherited object methods and touch detection work through the window", async ({ page }) => {
  const source = `(function () {
    var nodes = document.querySelectorAll("p");
    window.ownPageValue = 1;
    return [
      hasOwnProperty.call(nodes, "0"), hasOwnProperty.call({ a: 1 }, "a"),
      hasOwnProperty.call({}, "document"), window.hasOwnProperty("ownPageValue"),
      window.hasOwnProperty("missingPageValue"), propertyIsEnumerable.call({ a: 1 }, "a"),
      "ontouchstart" in window, "ontouchstart" in globalThis, "ontouchstart" in document,
      "ontouchstart" in document.body, "onclick" in window, "onclick" in document.body
    ].join();
  })()`;
  await setContent(page, "<p>one</p>");
  const result = await page.evaluate((text) => {
    const script = document.createElement("script");
    script.textContent = `window.__inserted = ${text};`;
    document.body.appendChild(script);
    return [(0, eval)(text), Reflect.get(window, "__inserted")];
  }, source);
  const expected = "true,true,false,true,false,true,false,false,false,false,true,true";
  expect(result).toEqual([expected, expected]);
});

test("a write to a shim-owned window getter still lands", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__r = {};
      var real = window.fetch;
      var calls = 0;
      window.fetch = function (input, init) { calls++; return real(input, init); };
      __r.replaced = window.fetch !== real;
      // The name resolves bare too, which is the store page code
      // actually reaches for.
      __r.bareReplaced = fetch !== real;
      fetch("data:text/plain,ok");
      __r.calls = calls;
    </script>`,
    { waitUntil: "domcontentloaded" },
  );

  expect(await page.evaluate(() => (globalThis as any).__r)).toEqual({
    replaced: true,
    bareReplaced: true,
    calls: 1,
  });
});

test("worker scope constructors are not globals on a window", async ({ page }) => {
  await setContent(page, "<p>scope</p>");
  expect(
    await page.evaluate(() => ({
      bare: [
        typeof WorkerGlobalScope,
        typeof DedicatedWorkerGlobalScope,
        typeof SharedWorkerGlobalScope,
        typeof ServiceWorkerGlobalScope,
      ],
      onWindow: [typeof window.WorkerGlobalScope, typeof window.DedicatedWorkerGlobalScope],
      // Negative control: the page keeps its own window-scope globals.
      worker: typeof Worker,
      self: typeof self,
    })),
  ).toEqual({
    bare: ["undefined", "undefined", "undefined", "undefined"],
    onWindow: ["undefined", "undefined"],
    worker: "function",
    self: "object",
  });
});

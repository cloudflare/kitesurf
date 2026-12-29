// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page code must not see or change V8's language built-ins through the global prototype.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("replacing Uint8Array on the global prototype does not intercept script bytes", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      globalThis.__replacementCalls = 0;
      globalThis.__insertedScript = "pending";
      (function () {
        var proto = Object.getPrototypeOf(globalThis);
        try {
          proto.Uint8Array = function () {
            globalThis.__replacementCalls++;
            return new Uint8Array(0);
          };
        } catch (e) {}
        var s = document.createElement("script");
        s.src = "https://ks.invalid/__fixtures/corp-script.js?probe=" + Date.now();
        s.onload = function () { globalThis.__insertedScript = "load"; };
        s.onerror = function () { globalThis.__insertedScript = "error"; };
        document.head.appendChild(s);
        setTimeout(function () {
          if (globalThis.__insertedScript === "pending") globalThis.__insertedScript = "timeout";
        }, 8000);
      })();
    </script></body>`,
    { waitUntil: "domcontentloaded" },
  );
  await page.waitForFunction(
    () => (globalThis as { __insertedScript?: string }).__insertedScript !== "pending",
    { timeout: 20_000 },
  );
  const out = await page.evaluate(`({
    state: globalThis.__insertedScript,
    calls: globalThis.__replacementCalls,
  })`);
  expect(out).toEqual({ state: "load", calls: 0 });
}, 60_000);

test("nulling V8 built-ins on the global prototype leaves the page working", async ({ page }) => {
  await setContent(page, "<!doctype html><body><main></main></body>");
  const out = await page.evaluate(`(async () => {
    const proto = Object.getPrototypeOf(globalThis);
    for (const name of ["Date", "Map", "Symbol", "TypeError", "Uint8Array"]) {
      try { proto[name] = null; } catch (e) {}
    }
    const el = document.createElement("div");
    el.setAttribute("data-k", "v");
    document.body.appendChild(el);
    const found = document.querySelector("[data-k]") === el;
    const ticked = await new Promise((resolve) => { setTimeout(() => resolve(7), 0); });
    const now = new Date().getTime();
    return { found, ticked, dateOk: typeof now === "number" && now > 0 };
  })()`);
  expect(out).toEqual({ found: true, ticked: 7, dateOk: true });
}, 60_000);

test("the global prototype exposes no Date or Uint8Array", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const proto = Object.getPrototypeOf(globalThis);
    const names = ["Date", "Uint8Array"];
    return {
      own: names.filter((name) => Object.prototype.hasOwnProperty.call(proto, name)),
      keys: Object.getOwnPropertyNames(proto).filter((name) => names.includes(name)),
      present: names.filter((name) => name in proto || proto[name] !== undefined),
    };
  })()`);
  expect(out).toEqual({ own: [], keys: [], present: [] });
}, 60_000);

test("a Promise polyfill still installs after deleting the global one", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const polyfill = function Polyfill() {};
    const saved = Object.getOwnPropertyDescriptor(globalThis, "Promise");
    delete globalThis.Promise;
    globalThis.Promise = polyfill;
    const sloppy = globalThis.Promise === polyfill;
    delete globalThis.Promise;
    Promise = polyfill;
    const bare = Promise === polyfill;
    delete globalThis.Promise;
    (function () { "use strict"; globalThis.Promise = polyfill; })();
    const strict = globalThis.Promise === polyfill;
    delete globalThis.Promise;
    Object.defineProperty(globalThis, "Promise", {
      value: polyfill,
      writable: true,
      configurable: true,
    });
    const data = globalThis.Promise === polyfill;
    delete globalThis.Promise;
    const getter = function () { return polyfill; };
    Object.defineProperty(globalThis, "Promise", { get: getter, configurable: true });
    const accessor = globalThis.Promise === polyfill;
    Object.defineProperty(globalThis, "Promise", saved);
    return { sloppy, bare, strict, data, accessor };
  })()`);
  expect(out).toEqual({ sloppy: true, bare: true, strict: true, data: true, accessor: true });
  await page.evaluate("delete globalThis.Promise; 0");
  const declared = await page.evaluate(
    "var Promise = function VarPolyfill() {}; [Promise === globalThis.Promise, typeof Promise].join()",
  );
  expect(declared).toBe("true,function");
}, 60_000);

test("a computed key cannot reach a V8 language built-in on the global prototype", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const proto = Object.getPrototypeOf(globalThis);
    const name = "Uint8" + "Array";
    const hidden = proto[name] === undefined && !(name in proto);
    const replacement = function Replacement() {};
    proto[name] = replacement;
    const ownWrite = proto[name] === replacement;
    proto[name] = null;
    const nulled = proto[name] === null;
    const builtin = new Uint8Array([1, 2, 3]).join();
    delete proto[name];
    const removed = proto[name] === undefined && !(name in proto);
    return { hidden, ownWrite, nulled, builtin, removed };
  })()`);
  // Window.prototype is an ordinary object: the page sees its own writes, never V8's built-in.
  expect(out).toEqual({
    hidden: true,
    ownWrite: true,
    nulled: true,
    builtin: "1,2,3",
    removed: true,
  });
}, 60_000);

test("inherited platform names stay visible and replaceable", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(async () => {
    const names = ["fetch", "setTimeout", "navigator", "document"];
    const missing = names.filter((name) => globalThis[name] === undefined);
    const original = globalThis.fetch;
    const replacement = function replacement() { return "replaced"; };
    globalThis.fetch = replacement;
    const replaced = globalThis.fetch === replacement && fetch === replacement;
    globalThis.fetch = original;
    const restored = globalThis.fetch === original;
    const ticked = await new Promise((resolve) => { setTimeout(() => resolve(1), 0); });
    return { missing, replaced, restored, ticked };
  })()`);
  expect(out).toEqual({ missing: [], replaced: true, restored: true, ticked: 1 });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A page can replace a platform global through any of its names, and every name sees it.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SOURCE = `(function () {
  var out = {};
  var names = ["fetch", "innerWidth", "screen", "length", "opener"];
  var writers = {
    globalThis: function (v) { "use strict"; globalThis.fetch = v; },
    bare: function (v) { "use strict"; fetch = v; },
    window: function (v) { "use strict"; window.fetch = v; },
    computed: function (v) { "use strict"; globalThis["fe" + "tch"] = v; },
    reflect: function (v) { Reflect.set(globalThis, "fetch", v); }
  };
  var original = fetch;
  Object.keys(writers).forEach(function (name) {
    var next = function () { return name; };
    try {
      writers[name](next);
      out[name] = [fetch === next, globalThis.fetch === next, window.fetch === next].join();
    } catch (e) { out[name] = String(e); }
    window.fetch = original;
  });
  out.restored = fetch === original;
  out.strict = names.map(function (name) {
    try { (function () { "use strict"; globalThis[name] = globalThis[name]; })(); return "ok"; }
    catch (e) { return name + ":" + e.message; }
  }).join();
  ["getComputedStyle", "requestAnimationFrame", "setTimeout", "alert"].forEach(function (name) {
    var before = window[name], next = function () {};
    globalThis[name] = next;
    out[name] = [globalThis[name] === next, window[name] === next].join();
    globalThis[name] = before;
  });
  ["fetch", "requestAnimationFrame", "getComputedStyle", "outerWidth"].forEach(function (name) {
    var heir = Object.create(window), before = window[name], next = function () {};
    try {
      (function () { "use strict"; heir[name] = next; })();
      out["heir " + name] = [
        Object.prototype.hasOwnProperty.call(heir, name), heir[name] === next, window[name] === before
      ].join();
    } catch (e) { out["heir " + name] = e.name; }
  });
  var member = Object.getOwnPropertyDescriptor(window, "fetch");
  out.descriptor = [member.value === window.fetch, member.writable, member.enumerable, member.configurable].join();
  Object.defineProperty(window, "pageOnly", { get: function () { return 1; }, configurable: true });
  try { (function () { "use strict"; pageOnly = 2; })(); out.pageGetter = "written"; }
  catch (e) { out.pageGetter = e.name + ":" + pageOnly; }
  return JSON.stringify(out);
})()`;

const EXPECTED = {
  globalThis: "true,true,true",
  bare: "true,true,true",
  window: "true,true,true",
  computed: "true,true,true",
  reflect: "true,true,true",
  restored: true,
  strict: "ok,ok,ok,ok,ok",
  getComputedStyle: "true,true",
  requestAnimationFrame: "true,true",
  setTimeout: "true,true",
  alert: "true,true",
  "heir fetch": "true,true,true",
  "heir requestAnimationFrame": "true,true,true",
  "heir getComputedStyle": "true,true,true",
  "heir outerWidth": "TypeError",
  descriptor: "true,true,true,true",
  pageGetter: "TypeError:1",
};

test("replacing a platform global is visible through every name", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>window.__out = (0, eval)(${JSON.stringify(SOURCE)});</script>`,
  );
  expect(JSON.parse(String(await page.evaluate("window.__out")))).toEqual(EXPECTED);
});

const INTRINSICS = `(function () {
  var out = {
    json: window.JSON === JSON,
    math: window.Math === Math,
    jsonParse: Object.getPrototypeOf(window.JSON.parse('{"a":1}')) === Object.prototype
  };
  var original = window.JSON;
  var custom = { parse: function () { return "custom"; } };
  window.JSON = custom;
  out.override = window.JSON === custom && window.JSON.parse("{}") === "custom";
  window.JSON = original;
  out.restored = window.JSON === JSON && window.JSON.parse('{"b":2}').b === 2;
  return JSON.stringify(out);
})()`;

test("window exposes the realm's JSON and Math intrinsics", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>window.__out = (0, eval)(${JSON.stringify(INTRINSICS)});</script>`,
  );
  expect(JSON.parse(String(await page.evaluate("window.__out")))).toEqual({
    json: true,
    math: true,
    jsonParse: true,
    override: true,
    restored: true,
  });
});

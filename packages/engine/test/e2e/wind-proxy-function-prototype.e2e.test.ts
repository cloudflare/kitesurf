// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reading a page function proxy through the window proxy binds it with Function.prototype.bind,
// so the V8 bridge proxy must report the Wind proxy's target prototype rather than the proxy's own.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a function proxy read through the window keeps Function.prototype", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__r = {};
      var current;
      function wrap(fn) {
        if (typeof fn !== "function" || fn.__shxTrack) return fn;
        return new Proxy(fn, {
          apply: function (target, self, args) { return Reflect.apply(target, self, args); },
          get: function (target, key) { return key === "__shxTrack" ? true : Reflect.get(target, key); },
        });
      }
      Object.defineProperty(window, "wrapped", {
        configurable: true,
        enumerable: true,
        get: function () { return current; },
        set: function (fn) { current = wrap(fn); },
      });
      window.wrapped = function (value) { return "stub:" + value; };
      __r.bind = typeof window.wrapped.bind;
      __r.apply = typeof window.wrapped.apply;
      __r.proto = Object.getPrototypeOf(window.wrapped) === Function.prototype;
      window.wrapped = window.wrapped || {};
      __r.afterBind = typeof window.wrapped.bind;
      __r.result = window.wrapped("ok");
    </script>`,
    { waitUntil: "load" },
  );

  expect(await page.evaluate(() => (globalThis as { __r?: unknown }).__r)).toEqual({
    bind: "function",
    apply: "function",
    proto: true,
    afterBind: "function",
    result: "stub:ok",
  });
});

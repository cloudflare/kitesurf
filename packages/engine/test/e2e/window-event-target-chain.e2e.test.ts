// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Window extends EventTarget, as in Chrome; the webcomponents polyfill relies on `window`
// inheriting EventTarget.prototype.__shady_native_addEventListener.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Window.prototype inherits EventTarget.prototype and window events use WINDOW_KEY", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      var result = {
        chain: Object.getPrototypeOf(Window.prototype) === EventTarget.prototype,
        inherited: "addEventListener" in Window.prototype,
        instance: window instanceof EventTarget,
        native: "undefined",
        fired: 0,
      };
      var names = ["addEventListener", "removeEventListener"];
      for (var i = 0; i < names.length; i++) {
        var d = Object.getOwnPropertyDescriptor(EventTarget.prototype, names[i]);
        Object.defineProperty(EventTarget.prototype, "__shady_native_" + names[i], d);
      }
      result.native = typeof window.__shady_native_addEventListener;
      if (result.native === "function") {
        var onTest = function () { result.fired++; };
        window.__shady_native_addEventListener("ks-chain-test", onTest, false);
        window.dispatchEvent(new Event("ks-chain-test"));
        window.__shady_native_removeEventListener("ks-chain-test", onTest, false);
        window.dispatchEvent(new Event("ks-chain-test"));
      }
      window.__ksChainResult = result;
    </script>`,
  );
  expect(await page.evaluate("window.__ksChainResult")).toEqual({
    chain: true,
    inherited: true,
    instance: true,
    native: "function",
    fired: 1,
  });
}, 60_000);

test("EventTarget methods called with undefined this target the window", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      var result = {
        instance: window instanceof EventTarget,
        bareSloppy: 0,
        bareSloppyAfterRemove: -1,
        bareStrict: 0,
        bareStrictAfterRemove: -1,
        protoSloppy: 0,
        protoSloppyAfterRemove: -1,
        protoStrict: 0,
        protoStrictAfterRemove: -1,
        once: 0,
        strictRef: "none",
      };

      function bareSloppy() { result.bareSloppy++; }
      addEventListener("ks-bare-sloppy", bareSloppy, false);
      window.dispatchEvent(new Event("ks-bare-sloppy"));
      removeEventListener("ks-bare-sloppy", bareSloppy, false);
      window.dispatchEvent(new Event("ks-bare-sloppy"));
      result.bareSloppyAfterRemove = result.bareSloppy;

      function protoSloppy() { result.protoSloppy++; }
      EventTarget.prototype.addEventListener.call(undefined, "ks-proto-sloppy", protoSloppy, false);
      window.dispatchEvent(new Event("ks-proto-sloppy"));
      window.removeEventListener("ks-proto-sloppy", protoSloppy, false);
      window.dispatchEvent(new Event("ks-proto-sloppy"));
      result.protoSloppyAfterRemove = result.protoSloppy;

      function onceListener() { result.once++; }
      addEventListener("ks-once", onceListener, false);
      EventTarget.prototype.addEventListener.call(undefined, "ks-once", onceListener, false);
      window.dispatchEvent(new Event("ks-once"));

      var strictCounts = { bare: 0, bareAfterRemove: -1, proto: 0, protoAfterRemove: -1 };
      (function () {
        "use strict";
        function strictBare() { strictCounts.bare++; }
        addEventListener("ks-strict-bare", strictBare, false);
        window.dispatchEvent(new Event("ks-strict-bare"));
        EventTarget.prototype.removeEventListener.call(undefined, "ks-strict-bare", strictBare, false);
        window.dispatchEvent(new Event("ks-strict-bare"));
        strictCounts.bareAfterRemove = strictCounts.bare;

        function strictProto() { strictCounts.proto++; }
        EventTarget.prototype.addEventListener.call(undefined, "ks-strict-proto", strictProto, false);
        window.dispatchEvent(new Event("ks-strict-proto"));
        EventTarget.prototype.removeEventListener.call(undefined, "ks-strict-proto", strictProto, false);
        window.dispatchEvent(new Event("ks-strict-proto"));
        strictCounts.protoAfterRemove = strictCounts.proto;

        try { __ksUndefinedNamedProperty__; }
        catch (e) { result.strictRef = e.constructor.name; }
      })();
      result.bareStrict = strictCounts.bare;
      result.bareStrictAfterRemove = strictCounts.bareAfterRemove;
      result.protoStrict = strictCounts.proto;
      result.protoStrictAfterRemove = strictCounts.protoAfterRemove;
      window.__ksChainExtra = result;
    </script>`,
  );
  expect(await page.evaluate("window.__ksChainExtra")).toEqual({
    instance: true,
    bareSloppy: 1,
    bareSloppyAfterRemove: 1,
    bareStrict: 1,
    bareStrictAfterRemove: 1,
    protoSloppy: 1,
    protoSloppyAfterRemove: 1,
    protoStrict: 1,
    protoStrictAfterRemove: 1,
    once: 1,
    strictRef: "ReferenceError",
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const METHODS = {
  WeakSet: ["has", "add"],
  WeakMap: ["get", "set", "has"],
  Map: ["get", "set", "has"],
  Set: ["has", "add"],
};

test("collections that reach the page are the page's own", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>window.result = (async () => {
      const { port1, port2 } = new MessageChannel();
      const received = new Promise((done) => { port2.onmessage = (event) => done(event.data); });
      port1.postMessage({ map: new Map([["a", new Set([1])]]) });
      const { map } = await received;
      const clone = structuredClone(new Map([["b", new Set([2])]]));
      return [
        Object.getPrototypeOf(map) === Map.prototype,
        Object.getPrototypeOf(map.get("a")) === Set.prototype,
        map.get("a").has(1),
        Object.getPrototypeOf(clone) === Map.prototype,
        clone.get("b").has(2),
        Object.getPrototypeOf(Highlight.prototype) === Set.prototype,
        CSS.highlights instanceof Map,
      ].join();
    })()</script>`,
  );
  expect(await page.evaluate("result")).toBe("true,true,true,true,true,true,true");
}, 60_000);

for (const [type, methods] of Object.entries(METHODS)) {
  for (const method of methods) {
    test(`a page that breaks ${type}.prototype.${method} still loads`, async ({ page }) => {
      await setContent(
        page,
        `<!doctype html><script>
          window.seen = [];
          addEventListener("load", () => { seen[seen.length] = "load"; });
          addEventListener("ping", () => { seen[seen.length] = "ping"; });
          ${type}.prototype.${method} = function () {
            throw new Error("replaced");
          };
        </script>`,
      );
      expect(await page.evaluate("1 + 1")).toBe(2);
      await page.evaluate("dispatchEvent(new Event('ping'))");
      await page.evaluate(
        "new Promise((done) => setTimeout(() => { seen[seen.length] = 'timer'; done(); }, 0))",
      );
      expect(await page.evaluate("seen.join()")).toBe("load,ping,timer");
      expect(await page.evaluate("document.body.localName")).toBe("body");
    }, 60_000);
  }
}

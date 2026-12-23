// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("the window works after a page replaces hasOwnProperty", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    var original = Object.prototype.hasOwnProperty;
    var r = {};
    Object.prototype.hasOwnProperty = null;
    try {
      r.defined = Reflect.defineProperty(window, "added", { value: 7, configurable: true });
      r.value = window.added;
      r.global = typeof added;
      r.constructorProto = typeof self.Function.prototype;
    } catch (error) {
      r.error = String(error);
    }
    Object.prototype.hasOwnProperty = original;
    document.title = JSON.stringify(r);
  </script>`,
  );
  expect(JSON.parse(await page.title())).toEqual({
    defined: true,
    value: 7,
    global: "number",
    constructorProto: "function",
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The wasm-bindgen glue must call captured Reflect intrinsics, not the page's own Reflect methods.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = `<!doctype html>
<html>
<body>
<script>
  window.__reflectCalls = { construct: 0, apply: 0, get: 0, set: 0 };
  ["construct", "apply", "get", "set"].forEach(function (name) {
    var original = Reflect[name];
    Reflect[name] = function () {
      // Only count calls made directly by wasm-bindgen glue, not dom-shim or page-runtime calls.
      var caller = String(new Error().stack).split("\\n")[2] || "";
      if (caller.indexOf("wasm-glue.js") !== -1) window.__reflectCalls[name]++;
      return original.apply(this, arguments);
    };
  });
</script>
</body>
</html>`;

test("wasm-bindgen glue bypasses page replacements of Reflect methods", async ({ page }) => {
  await setContent(page, PAGE);
  const out = await page.evaluate(`(function () {
    var pathname = new URL("https://a.test/b").pathname;
    var type = new Event("x").type;
    var tagName = document.body.tagName;
    document.body.id = "q";
    return JSON.stringify({
      pathname: pathname,
      type: type,
      tagName: tagName,
      id: document.body.id,
      calls: [
        window.__reflectCalls.construct,
        window.__reflectCalls.apply,
        window.__reflectCalls.get,
        window.__reflectCalls.set,
      ],
    });
  })()`);

  expect(JSON.parse(out as string)).toEqual({
    pathname: "/b",
    type: "x",
    tagName: "BODY",
    id: "q",
    calls: [0, 0, 0, 0],
  });
});

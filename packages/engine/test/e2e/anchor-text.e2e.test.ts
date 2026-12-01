// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLAnchorElement.text aliases textContent, including a null setter that
// stores the string "null".
// https://html.spec.whatwg.org/#dom-anchor-text
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (function () {
    var a = document.createElement("a");
    a.text = "hello";
    var setText = a.textContent;
    a.textContent = "world";
    var aliased = a.text;
    a.text = null;
    var nullText = a.textContent;
    var descriptor = Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, "text");
    globalThis.__anchorReport = JSON.stringify({
      setText: setText,
      aliased: aliased,
      nullText: nullText,
      accessor: !!descriptor && typeof descriptor.get === "function" && typeof descriptor.set === "function",
      enumerable: !!descriptor && descriptor.enumerable === true,
    });
  })();
</script>`;

test("HTMLAnchorElement.text reads and writes textContent", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__anchorReport")).toEqual({
    setText: "hello",
    aliased: "world",
    nullText: "null",
    accessor: true,
    enumerable: true,
  });
}, 60_000);

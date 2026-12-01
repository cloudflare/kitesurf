// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// elementsFromPoint returns the hit element and its ancestor chain. The wasm
// hit test reports only the topmost element, so the shim walks parentElement.
// https://drafts.csswg.org/cssom-view/#dom-document-elementsfrompoint
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const html = `<!doctype html><style>body { margin: 0 }</style>
<div id="outer" style="position: absolute; left: 10px; top: 20px; width: 200px; height: 100px">
  <span id="inner" style="display: block; width: 50px; height: 50px">x</span>
</div>`;

test("elementsFromPoint returns the hit element and its ancestors", async ({ page }) => {
  await page.setViewport({ width: 600, height: 300 });
  await setContent(page, html, { waitUntil: "load" });

  const report = await page.evaluate(() => {
    const inner = document.getElementById("inner")!;
    const rect = inner.getBoundingClientRect();
    const at = (x: number, y: number) =>
      document.elementsFromPoint(x, y).map((el) => el.id || el.localName);
    const descriptor = Object.getOwnPropertyDescriptor(Document.prototype, "elementsFromPoint");
    return {
      chain: at(rect.x + 5, rect.y + 5),
      top: document.elementFromPoint(rect.x + 5, rect.y + 5)?.id,
      own: !!descriptor && typeof descriptor.value === "function",
      empty: document.elementsFromPoint(-10, -10).length,
    };
  });

  expect(report.chain.slice(0, 2)).toEqual(["inner", "outer"]);
  expect(report.chain).toContain("body");
  expect(report.chain).toContain("html");
  expect(report.top).toBe("inner");
  expect(report.own).toBe(true);
  expect(report.empty).toBe(0);
}, 60_000);

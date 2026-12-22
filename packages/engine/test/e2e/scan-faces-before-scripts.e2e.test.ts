// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parsing does not wait for the faces the source scan wants beyond the UA core. A parser script
// must still measure text with them, so navigation holds its scripts until they register.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MEASURE = `["ko", "ar", "zh"].map(
  (id) => document.getElementById(id).getBoundingClientRect().width,
)`;

test("a parser script measures scanned non-Latin text in its own faces", async ({ page }) => {
  await setContent(
    page,
    `<style>p { margin: 0; font: 40px/60px sans-serif; white-space: nowrap; }</style>
    <p lang=ko><span id=ko>대한민국</span></p>
    <p lang=ar><span id=ar>العربية</span></p>
    <p lang=zh><span id=zh>中文字体</span></p>
    <script>window.parserWidths = ${MEASURE};</script>`,
  );

  const parserWidths: unknown = await page.evaluate("window.parserWidths");
  expect(parserWidths).toEqual(await page.evaluate(MEASURE));
  // Noto Sans KR draws these four syllables at 0.92em each. Without a face each one takes a
  // full 1em, so a narrower span shows that the parser script measured the face.
  expect(Array.isArray(parserWidths) && parserWidths[0]).toBeGreaterThanOrEqual(4 * 40 * 0.8);
  expect(Array.isArray(parserWidths) && parserWidths[0]).toBeLessThan(4 * 40);
});

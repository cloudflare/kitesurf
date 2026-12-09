// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A member chain a million levels deep, next to a wasm string literal. A parser that recurses on
// it overflowed the engine's wasm stack, and every later navigation failed with that instance.
const DEEP =
  "<!doctype html><script>function m() {} function never() { return WebAssembly" +
  ".a".repeat(1_000_000) +
  String.raw`; } m("\0asm\x01\0\0\0");</script>`;

test("a deep expression chain next to a wasm string literal leaves the engine usable", async ({
  page,
}) => {
  await setContent(page, DEEP, { timeout: 60_000 });
  await setContent(page, "<!doctype html><p id=p>after</p>");
  expect(await page.evaluate(() => document.getElementById("p")?.textContent)).toBe("after");
  expect((await page.screenshot()).length).toBeGreaterThan(0);
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Errors raised by Wind must report the Wind source location, not the wasm-glue frame.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Wind eval errors carry a Wind source location", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      var out = {};
      try { window.eval("null.x"); } catch (e) { out.nullX = String(e.stack); }
      try { window.eval("throw new Error('boom')"); } catch (e) { out.thrown = String(e.stack); }
      window.__ksWindStacks = out;
    </script>`,
  );
  const deadline = Date.now() + 15_000;
  let out: Record<string, string> | undefined;
  for (;;) {
    const raw = await page.evaluate("JSON.stringify(globalThis.__ksWindStacks)");
    if (typeof raw === "string" && raw.startsWith("{")) {
      out = JSON.parse(raw) as Record<string, string>;
      break;
    }
    if (Date.now() > deadline) throw new Error("timed out waiting for __ksWindStacks");
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  expect(out.nullX).toMatch(/^TypeError: [^\n]+\n    at <anonymous>:1:6/);
  expect(out.nullX).not.toContain("wasm-glue.js");
  expect(out.thrown).toContain("Error: boom");
  expect(out.thrown).toMatch(/\n    at <anonymous>:1:7/);
  expect(out.thrown).not.toContain("wasm-glue.js");
}, 60_000);

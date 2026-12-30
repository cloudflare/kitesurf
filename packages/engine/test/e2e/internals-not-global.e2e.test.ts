// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The engine's in-isolate hooks live on one internals record that only module imports and
// explicit Wasm initialization reach (page-script/src/internal-state.ts). Pin that the page
// cannot reach the record at all, by symbol or by name, and sees no stray `__ks*` names.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Called by name from the engine's rewritten module code, so they are still page globals.
const REMAINING_GLOBALS = ["__ks_import", "__ks_resolve_import_map"];

test("engine hooks are not page globals", async ({ page }) => {
  // An inline script runs in the page's own realm, which is where a page would look.
  await setContent(
    page,
    `<script>
      const prefix = /^__(ks|KS|Ks|memprof)/;
      const key = Symbol.for("kitesurf.internals");
      const descriptor = Object.getOwnPropertyDescriptor(globalThis, key);
      const record = globalThis[key];
      const proto = Object.getPrototypeOf(globalThis);
      document.body.dataset.out = JSON.stringify({
        globals: Object.getOwnPropertyNames(globalThis).filter((n) => prefix.test(n)).sort(),
        windowKeys: Object.keys(window).filter((n) => prefix.test(n)),
        symbols: Object.getOwnPropertySymbols(globalThis).filter(
          (s) => s === key || Symbol.keyFor(s) === "kitesurf.internals",
        ).length,
        descriptor: descriptor === undefined,
        record: typeof record,
        protoRecord: typeof proto[key],
        hookOnRecord: record === undefined ? "absent" : typeof record.pumpDueTimers,
      });
    </script>`,
  );
  const out = JSON.parse(await page.evaluate(() => document.body.dataset.out ?? "null"));
  expect(out.globals).toEqual(REMAINING_GLOBALS);
  expect(out.windowKeys).toEqual([]);
  expect(out.symbols).toBe(0);
  expect(out.descriptor).toBe(true);
  expect(out.record).toBe("undefined");
  expect(out.protoRecord).toBe("undefined");
  expect(out.hookOnRecord).toBe("absent");
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Values must keep their type and identity when they pass between V8 and Wind.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("values keep type and identity between V8 and Wind", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const run = window.eval;
      const echo = run("(value) => value");
      const symbol = Symbol("page");
      const values = {
        undefined: undefined, null: null, true: true, false: false, zero: 0, negativeZero: -0,
        nan: NaN, infinity: -Infinity, fraction: 0.1, big: 2 ** 31 + 1, max: 2 ** 53 - 1,
        empty: "", latin: "caf\\u00e9", halfPair: "a\\ud800b", pair: "\\ud83d\\ude00",
        bigint: -(2n ** 70n), symbol, registered: Symbol.for("k"), iterator: Symbol.iterator,
        body: document.body,
      };
      window.changed = Object.keys(values).filter((k) => !Object.is(echo(values[k]), values[k]));
      window.fromWind = [
        Object.is(run("-0"), -0), Number.isNaN(run("0/0")), run("2147483649"), run("'a\\\\ud800b'.length"),
        run("'\\\\ud800'").charCodeAt(0), String(run("-(2n ** 70n)")), run("undefined") === undefined,
        run("Symbol.for('k')") === Symbol.for("k"), run("document.body") === document.body,
        run("globalThis.s = Symbol('s')") === run("globalThis.s"),
      ].join();
    </script>`,
  );
  expect(await page.evaluate("window.changed.join()")).toBe("");
  expect(await page.evaluate("window.fromWind")).toBe(
    "true,true,2147483649,3,55296,-1180591620717411303424,true,true,true,true",
  );
}, 60_000);

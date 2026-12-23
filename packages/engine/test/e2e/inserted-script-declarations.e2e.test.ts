// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What an inserted classic script declares must be on `window` at once, as in Chrome.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Each script reports through `out`; a parser script reads the same names afterwards.
const SCRIPTS: readonly (readonly [name: string, source: string, expected: string])[] = [
  [
    "block var",
    "if (true) { var inBlock = { v: 1 }; } out.push(window.inBlock && window.inBlock.v);",
    "1",
  ],
  ["loop var", "for (var li = 0; li < 3; li++) {} out.push(window.li);", "3"],
  ["function first", "out.push(typeof window.early); function early() {}", "function"],
  [
    "function replaced",
    "function swap() { return 1; } swap = function () { return 2; }; out.push(window.swap());",
    "2",
  ],
  [
    "function read back",
    "function back() { return 1; } window.back = function () { return 2; }; out.push(back());",
    "2",
  ],
  [
    "require",
    "var require = function () { return 'mine'; }; out.push(window.require && window.require());",
    "mine",
  ],
  [
    "multi-line var",
    "var m1 = 1,\n  m2 = function () {\n return 1 }\n, m3 = 3\nout.push([window.m1, typeof window.m2, window.m3]);",
    "1,function,3",
  ],
  ["implicit", "implicit = 4; out.push(window.implicit);", "4"],
  ["this", "this.viaThis = 5; out.push(window.viaThis);", "5"],
  [
    "umd",
    "(function (root) { root.umd = 6; })(this); out.push(window.umd, typeof umd);",
    "6,number",
  ],
  ["later write", "var late = 1; window.late = 7; out.push(late);", "7"],
  ["closure write", "var cw = 1; (function () { cw = 8; })(); out.push(window.cw);", "8"],
  [
    "strict",
    "'use strict'; var sv = 9; out.push(window.sv, (function () { return this; })());",
    "9,",
  ],
  ["keeps value", "var kept; out.push(kept);", "from page"],
  ["implicit later write", "imp2 = 1; window.imp2 = 7; out.push(imp2);", "7"],
  ["read-only attribute", "var screen = { mine: 1 }; out.push(window.screen.mine);", "1"],
  ["self", "var self = this, window = window || self; out.push(typeof window.document);", "object"],
  [
    "indirect eval",
    "(0, eval)('var ev = 1; function ef() {}'); out.push(window.ev, typeof window.ef);",
    "1,function",
  ],
  ["class", "class Klass {} out.push(typeof Klass);", "function"],
];

test("globals of inserted scripts are on window at once", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      window.kept = "from page";
      window.results = ${JSON.stringify(SCRIPTS.map(([, source]) => source))}.map(function (source) {
        window.out = [];
        window.onerror = function (message) { window.out.push("error " + message); };
        var script = document.createElement("script");
        script.textContent = source;
        document.body.appendChild(script);
        return window.out.join();
      });
    </script></body>`,
  );
  const results = await page.evaluate(() => Reflect.get(globalThis, "results") as string[]);
  expect(Object.fromEntries(SCRIPTS.map(([name], i) => [name, results[i]]))).toEqual(
    Object.fromEntries(SCRIPTS.map(([name, , expected]) => [name, expected])),
  );
}, 60_000);

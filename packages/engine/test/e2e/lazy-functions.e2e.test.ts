// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Large deferred functions compiled through window.eval keep their metadata and run on first call.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAD = `/*${"p".repeat(600)}*/`;

const SYNC_LINES = [
  "(function () {",
  "  var results = {};",
  "  function makeCounter(start, step = 2, ...rest) {",
  `    ${PAD}`,
  "    var count = start;",
  "    return function (a, b) {",
  `      ${PAD}`,
  "      count += step;",
  "      return [count, arguments.length, rest.length, a, b].join(',');",
  "    };",
  "  }",
  "  var inc = makeCounter(1);",
  "  results.closure = inc(5, 6) + '|' + inc(7);",
  "  function factorial(n) {",
  `    ${PAD}`,
  "    if (n <= 1) return 1;",
  "    return n * factorial(n - 1);",
  "  }",
  "  results.recursion = String(factorial(6));",
  "  function Box(value) {",
  `    ${PAD}`,
  "    this.value = value;",
  "    this.isNewTarget = new.target === Box;",
  "    this.readThis = () => {",
  `      ${PAD}`,
  "      return this.value;",
  "    };",
  "    this.readNewTarget = () => {",
  `      ${PAD}`,
  "      return new.target === Box;",
  "    };",
  "  }",
  "  var box = new Box(9);",
  "  results.this = box.readThis() + '|' + box.isNewTarget + '|' + box.readNewTarget();",
  "  class Base { get value() { return 12; } }",
  "  class Child extends Base {",
  "    read() {",
  "      var arrow = () => {",
  `        ${PAD}`,
  "        return super.value + this.marker;",
  "      };",
  "      return arrow();",
  "    }",
  "  }",
  "  Child.prototype.marker = 3;",
  "  results.superArrow = String(new Child().read());",
  "  function defaults(a, b = 4, { c = 5 } = {}) {",
  `    ${PAD}`,
  "    return a + b + c;",
  "  }",
  "  results.defaults = defaults(1) + '|' + defaults(1, 2, { c: 3 });",
  "  function namedFn(a, b = 1, ...rest) {",
  `    ${PAD}`,
  "    return a + b + rest.length;",
  "  }",
  "  results.meta = [namedFn.name, namedFn.length, String(namedFn)].join('|');",
  "  return results;",
  "})()",
];

const ERROR_LINES = [
  "function lazyThrower() {",
  `  ${PAD}`,
  "  return null.x;",
  "}",
  "lazyThrower();",
];
const THROW_LINE = ERROR_LINES.indexOf("  return null.x;") + 1;

const LISTENER_SOURCE = `(function (ev) { ${PAD} document.body.setAttribute("data-lazy-event", ev.type); })`;
const PROMISE_SOURCE = `(function (value) { ${PAD} document.body.setAttribute("data-lazy-promise", "value:" + value); return value; })`;

test("deferred functions through window.eval match eager behavior", async ({ page }) => {
  await setContent(page, `<!doctype html><html><body></body></html>`);
  const sync = (await page.evaluate(
    (source) => window.eval(source),
    SYNC_LINES.join("\n"),
  )) as Record<string, string>;
  expect(sync).toMatchObject({
    closure: "3,2,0,5,6|5,1,0,7,",
    recursion: "720",
    this: "9|true|true",
    superArrow: "15",
    defaults: "10|6",
    meta: `namedFn|1|function namedFn(a, b = 1, ...rest) {\n    ${PAD}\n    return a + b + rest.length;\n  }`,
  });

  const error = await page.evaluate((source) => {
    try {
      window.eval(source);
      return { ok: true, stack: "" };
    } catch (e) {
      return { ok: false, stack: e instanceof Error ? String(e.stack) : String(e) };
    }
  }, ERROR_LINES.join("\n"));
  expect(error.ok).toBe(false);
  expect(error.stack).toContain(`<anonymous>:${THROW_LINE}:15`);
  expect(error.stack).not.toContain("wasm-glue.js");

  const callbacks = await page.evaluate(
    async ({ listenerSource, promiseSource }) => {
      const listener = window.eval(listenerSource);
      document.addEventListener("lazy-event", listener);
      document.dispatchEvent(new Event("lazy-event"));
      const promiseCallback = window.eval(promiseSource);
      await Promise.resolve(41).then(promiseCallback);
      return {
        event: document.body.getAttribute("data-lazy-event"),
        promise: document.body.getAttribute("data-lazy-promise"),
      };
    },
    { listenerSource: LISTENER_SOURCE, promiseSource: PROMISE_SOURCE },
  );
  expect(callbacks).toEqual({
    event: "lazy-event",
    promise: "value:41",
  });
}, 60_000);

const EVAL_SHIM_SOURCE = `(function () {
  var out = {};
  out.same = eval === window.eval;
  function local() {
    var secret = 1;
    var direct = eval("secret = 2; secret");
    var indirect = (0, eval)("var ksIndirectGlobal = 7; typeof secret");
    return [direct, secret, indirect].join(",");
  }
  out.locals = local();
  out.global = String(globalThis.ksIndirectGlobal);
  try {
    window.eval("throw new TypeError('ks-eval-type')");
    out.typeError = false;
  } catch (e) {
    out.typeError = e instanceof TypeError;
  }
  out.toString = Function.prototype.toString.call(eval);
  return JSON.stringify(out);
})()`;

test("window.eval runs the page eval shim", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>window.__out = window.eval(${JSON.stringify(EVAL_SHIM_SOURCE)});</script>`,
  );
  const raw = await page.evaluate("String(window.__out)");
  // Bare eval and window.eval are the same object here, as in Chrome; the behavior below matches it.
  expect(JSON.parse(String(raw))).toEqual({
    same: true,
    locals: "2,2,undefined",
    global: "7",
    typeError: true,
    toString: "function eval() { [native code] }",
  });
}, 60_000);

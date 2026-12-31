// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wind values read from V8 must stay rooted across bridge conversions, and bridge conversion must
// not run a page getter installed on Function.prototype.call.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP = `<!doctype html><script>
  window.__v8Read = function (fn, obj, proxy) {
    const sin = obj.sin;
    const desc = Object.getOwnPropertyDescriptor(proxy, "x");
    return {
      fnType: typeof fn,
      sinType: typeof sin,
      sameSin: desc.get === sin,
      setType: typeof desc.set,
      setValue: typeof desc.set === "function" ? desc.set() : null,
      sinZero: sin(0),
    };
  };
</script><body></body>`;

test("bridge conversion keeps Wind descriptor values and skips a page call getter", async ({
  page,
}) => {
  await setContent(page, MARKUP);
  const out = await page.evaluate(`(() => {
    let getterRuns = 0;
    const sin = Math.sin;
    Object.defineProperty(Function.prototype, "call", {
      configurable: true,
      get() {
        getterRuns++;
        const junk = [];
        for (let i = 0; i < 50000; i++) junk.push({ i: i, s: "x" + i });
        return function () {};
      },
    });
    try {
      const fn = function () {};
      const obj = { sin: sin };
      const proxy = new Proxy({}, {
        getOwnPropertyDescriptor() {
          return { get: sin, set: function () { return 42; }, configurable: true };
        },
      });
      const result = window.__v8Read(fn, obj, proxy);
      return { result: result, getterRuns: getterRuns };
    } finally {
      delete Function.prototype.call;
    }
  })()`);
  expect(out).toEqual({
    result: {
      fnType: "function",
      sinType: "function",
      sameSin: true,
      setType: "function",
      setValue: 42,
      sinZero: 0,
    },
    getterRuns: 0,
  });
}, 60_000);

test("setting through a prototype proxy completes on the V8 receiver", async ({ page }) => {
  await setContent(page, `<!doctype html><body></body>`);
  const out = await page.evaluate(`(() => {
    const gopdOnly = (() => {
      const o = {};
      const el = document.createElement("div");
      let traps = 0;
      Object.setPrototypeOf(o, new Proxy({}, {
        getOwnPropertyDescriptor() {
          traps++;
          Object.setPrototypeOf(o, null);
          const junk = [];
          for (let i = 0; i < 1e5; i++) junk.push({ i: i, s: "x" + i });
        },
      }));
      Object.setPrototypeOf(el, o);
      el.x = 1;
      return {
        value: el.x,
        own: Object.prototype.hasOwnProperty.call(el, "x"),
        detached: Object.getPrototypeOf(o) === null,
        traps: traps,
      };
    })();

    const runSetTrap = function (makeValue) {
      const o = {};
      const el = document.createElement("div");
      let traps = 0;
      Object.setPrototypeOf(o, new Proxy({}, {
        set(target, key, value, receiver) {
          traps++;
          Object.setPrototypeOf(o, null);
          const junk = [];
          for (let i = 0; i < 1e5; i++) junk.push({ i: i, s: "x" + i });
          return Reflect.set(target, key, value, receiver);
        },
      }));
      Object.setPrototypeOf(el, o);
      el.x = makeValue();
      return {
        value: el.x,
        own: Object.prototype.hasOwnProperty.call(el, "x"),
        detached: Object.getPrototypeOf(o) === null,
        traps: traps,
      };
    };

    return {
      gopdOnly: gopdOnly,
      setPrimitive: runSetTrap(() => 1),
      setObject: runSetTrap(() => ({ tag: ["kept", 2].join("-"), n: 2 })),
    };
  })()`);
  expect(out).toEqual({
    gopdOnly: { value: 1, own: true, detached: false, traps: 0 },
    setPrimitive: { value: 1, own: true, detached: true, traps: 1 },
    setObject: { value: { tag: "kept-2", n: 2 }, own: true, detached: true, traps: 1 },
  });
}, 60_000);

test("an awaited value stays rooted while its then getter runs", async ({ page, cdpSession }) => {
  await setContent(page, `<!doctype html><body></body>`);
  const response = await cdpSession.send("Runtime.evaluate", {
    expression: `Object.defineProperty({}, "then", {
      get: (() => {
        for (let i = 0; i < 1e5; i++) ({});
        return (resolve) => resolve(1);
      }).bind(null),
    })`,
    awaitPromise: true,
    returnByValue: true,
  });
  expect(response.exceptionDetails).toBeUndefined();
  expect(response.result.value).toBe(1);
}, 60_000);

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

test("Wind Date preserves identity, own properties, and live mutations across V8", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      const run = window.eval;
      const echo = run("(value) => value");
      const d = run(\`(() => {
        const d = new Date(1000);
        d.tag = "wind";
        globalThis.__windDate = d;
        return d;
      })()\`);
      const ref1 = echo(d);
      const ref2 = echo(d);
      const initial = {
        same: ref1 === ref2,
        instance: ref1 instanceof Date,
        proto: Object.getPrototypeOf(ref1) === Date.prototype,
        ctor: ref1.constructor === Date,
        tag: ref1.tag,
        keys: Object.keys(ref1).join(","),
        windEcho: run("(fn, value) => fn(value) === value")(echo, d),
      };
      ref1.fromV8 = 42;
      ref1.setTime(5000);
      const afterV8 = run(\`(() => {
        const d = globalThis.__windDate;
        return [d.fromV8, d.getTime(), d.toISOString()].join(",");
      })()\`);
      run(\`(() => {
        const d = globalThis.__windDate;
        d.tag = "updated";
        delete d.fromV8;
        d.setTime(9000);
      })()\`);
      const expectedLocale = new Date(9000).toLocaleString("en-US", { timeZone: "UTC" });
      const afterWind = {
        tag: ref1.tag,
        hasFromV8: "fromV8" in ref1,
        time: ref1.getTime(),
        iso: ref1.toISOString(),
        json: JSON.stringify({ d: ref1 }),
        locale: ref1.toLocaleString("en-US", { timeZone: "UTC" }),
        expectedLocale,
      };
      const inv = run(\`(() => {
        const d = new Date(NaN);
        globalThis.__invDate = d;
        return d;
      })()\`);
      const inv1 = echo(inv);
      const invalid = {
        nan: Number.isNaN(inv1.getTime()),
        locale: inv1.toLocaleString(),
        json: JSON.stringify({ d: inv1 }),
      };
      inv1.setTime(1234);
      invalid.windTime = run("globalThis.__invDate.getTime()");
      const sub = run(\`(() => {
        class SubDate extends Date { bump() { return this.getTime() + 1; } }
        const sub = new SubDate(1000);
        sub.tag = "sub";
        globalThis.__subDate = sub;
        globalThis.__SubDate = SubDate;
        return sub;
      })()\`);
      const sub1 = echo(sub);
      const SubDateV8 = run("globalThis.__SubDate");
      const subCheck = run(\`(value) => {
        const SubDate = globalThis.__SubDate;
        return [value === globalThis.__subDate, value instanceof Date,
          value instanceof SubDate, value.bump(), value.tag].join(",");
      }\`);
      const subBefore = subCheck(sub1);
      sub1.tag = "sub-v8";
      sub1.setTime(2000);
      const subAfter = subCheck(sub1);
      const subV8 = {
        same: sub1 === sub,
        instanceDate: sub1 instanceof Date,
        instanceSub: sub1 instanceof SubDateV8,
        bump: sub1.bump(),
        tag: sub1.tag,
      };
      const savedDate = window.Date;
      const savedConstruct = Reflect.construct;
      let localeAfterOverride;
      try {
        window.Date = class Fake {};
        Reflect.construct = null;
        localeAfterOverride = ref1.toLocaleString("en-US", { timeZone: "UTC" });
      } finally {
        window.Date = savedDate;
        Reflect.construct = savedConstruct;
      }
      window.__dateTest = JSON.stringify({
        initial, afterV8, afterWind, invalid, subBefore, subAfter, subV8,
        localeAfterOverride, expectedLocale,
      });
    </script>`,
  );
  const result = JSON.parse(String(await page.evaluate("window.__dateTest")));
  expect(result.initial).toEqual({
    same: true,
    instance: true,
    proto: true,
    ctor: true,
    tag: "wind",
    keys: "tag",
    windEcho: true,
  });
  expect(result.afterV8).toBe("42,5000,1970-01-01T00:00:05.000Z");
  expect(result.afterWind).toEqual({
    tag: "updated",
    hasFromV8: false,
    time: 9000,
    iso: "1970-01-01T00:00:09.000Z",
    json: '{"d":"1970-01-01T00:00:09.000Z"}',
    locale: result.expectedLocale,
    expectedLocale: result.expectedLocale,
  });
  expect(result.invalid).toEqual({
    nan: true,
    locale: "Invalid Date",
    json: '{"d":null}',
    windTime: 1234,
  });
  expect(result.subBefore).toBe("true,true,true,1001,sub");
  expect(result.subAfter).toBe("true,true,true,2001,sub-v8");
  expect(result.subV8).toEqual({
    same: true,
    instanceDate: true,
    instanceSub: true,
    bump: 2001,
    tag: "sub-v8",
  });
  expect(result.localeAfterOverride).toBe(result.expectedLocale);
  const meta = await page.evaluate(`JSON.stringify((() => {
    const out = {};
    for (const name of ["toLocaleString", "toLocaleDateString", "toLocaleTimeString"]) {
      const fn = Date.prototype[name];
      const desc = Object.getOwnPropertyDescriptor(Date.prototype, name);
      let newThrows = false;
      try { new fn(); } catch (e) { newThrows = e instanceof TypeError; }
      let callThrows = false;
      try { fn.call({}); } catch (e) { callThrows = e instanceof TypeError; }
      out[name] = [fn.name, fn.length, desc.writable, desc.enumerable,
        desc.configurable, newThrows, callThrows].join(",");
    }
    return out;
  })())`);
  expect(JSON.parse(String(meta))).toEqual({
    toLocaleString: "toLocaleString,0,true,false,true,true,true",
    toLocaleDateString: "toLocaleDateString,0,true,false,true,true,true",
    toLocaleTimeString: "toLocaleTimeString,0,true,false,true,true,true",
  });
}, 60_000);

test("V8 Date preserves identity, own properties, and live mutations across Wind", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      const run = window.eval;
      const echo = run("(value) => value");
      const v8d = new Date(2000);
      v8d.mark = "v8";
      const expectedLocale = v8d.toLocaleString("en-US", { timeZone: "UTC" });
      const windCheck = run(\`(a, b) => {
        globalThis.__v8Date = a;
        return JSON.stringify({
          same: a === b,
          instance: a instanceof Date,
          mark: a.mark,
          time: a.getTime(),
          locale: a.toLocaleString("en-US", { timeZone: "UTC" }),
        });
      }\`);
      const first = JSON.parse(windCheck(v8d, v8d));
      first.localeMatches = first.locale === expectedLocale;
      const fromWind = run(\`(value) => {
        value.fromWind = 7;
        value.setTime(6000);
        return value;
      }\`);
      fromWind(v8d);
      const afterWind = {
        fromWind: v8d.fromWind,
        time: v8d.getTime(),
        echoSame: echo(v8d) === v8d,
      };
      v8d.setTime(8000);
      v8d.mark = "v8-2";
      const windAfter = JSON.parse(run(
        "JSON.stringify([globalThis.__v8Date.getTime(), globalThis.__v8Date.mark])"
      ));
      window.__v8DateTest = JSON.stringify({ first, afterWind, windAfter });
    </script>`,
  );
  const result = JSON.parse(String(await page.evaluate("window.__v8DateTest")));
  expect(result.first).toMatchObject({
    same: true,
    instance: true,
    mark: "v8",
    time: 2000,
    localeMatches: true,
  });
  expect(result.afterWind).toEqual({ fromWind: 7, time: 6000, echoSame: true });
  expect(result.windAfter).toEqual([8000, "v8-2"]);
}, 60_000);

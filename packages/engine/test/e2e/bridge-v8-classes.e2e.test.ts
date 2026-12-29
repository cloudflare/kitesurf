// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The inline script runs natively, so `made` holds V8's own instances of each class. The
// evaluated code runs in the page engine, whose globals of the same names are not V8's.
const NATIVE = `<!doctype html><script>
  const made = {
    Date: new Date(1234),
    Map: new Map([["a", 1]]),
    Set: new Set([1, 2]),
    Promise: Promise.resolve(5),
    RegExp: /a(b)/g,
    WeakMap: new WeakMap(),
    WeakSet: new WeakSet(),
    WeakRef: new WeakRef(document),
    FinalizationRegistry: new FinalizationRegistry(() => {}),
    AggregateError: new AggregateError([], "all"),
    Number: new Number(1),
    String: new String("s"),
    Boolean: new Boolean(true),
  };
  const ctors = Object.fromEntries(Object.keys(made).map((k) => [k, made[k].constructor]));
  globalThis.native = {
    made,
    ctors,
    isValue: (k, v) => made[k] === v,
    isCtor: (k, v) => ctors[k] === v,
    isProto: (k, v) => ctors[k].prototype === v,
    plain: { array: [1], error: new TypeError("t") },
    LateDate: class LateDate extends Date { later() { return this.getTime() + 1; } },
    SizedMap: class SizedMap extends Map { sized() { return this.size; } },
  };
<\/script>`;

const evaluate = `const { made, ctors, isValue, isCtor, isProto } = native;`;

test("V8 instances match the page's own classes and keep their identity", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = (await page.evaluate(`(() => {
    ${evaluate}
    const out = {};
    for (const name of Object.keys(made)) {
      const value = made[name];
      const Class = globalThis[name];
      out[name] = {
        instance: value instanceof Class,
        proto: Object.getPrototypeOf(value) === Class.prototype,
        ctor: value.constructor === Class,
        tag: Object.prototype.toString.call(value),
        sameHere: made[name] === value,
        sameThere: isValue(name, value) && isCtor(name, ctors[name]) &&
          isProto(name, Object.getPrototypeOf(value)),
      };
    }
    return out;
  })()`)) as Record<string, unknown>;
  const names = Object.keys(out);
  expect(names).toHaveLength(13);
  for (const name of names) {
    // Only these keep their class name out of the tag: errors share one tag.
    const tag = `[object ${name === "AggregateError" ? "Error" : name}]`;
    expect(out[name], name).toEqual({
      instance: true,
      proto: true,
      ctor: true,
      tag,
      sameHere: true,
      sameThere: true,
    });
  }
});

test("a date held by a handle is still a date when it comes back", async ({ page }) => {
  await setContent(page, NATIVE);
  const handle = await page.evaluateHandle(() => new Date("2017-09-26T00:00:00.123Z"));
  const out = await page.evaluate(
    (date) => [
      date instanceof Date,
      Object.prototype.toString.call(date),
      date.toJSON(),
      JSON.stringify({ date }),
      new Date(date).getTime() === date.getTime(),
    ],
    handle,
  );
  const iso = "2017-09-26T00:00:00.123Z";
  expect(out).toEqual([true, "[object Date]", iso, JSON.stringify({ date: iso }), true]);
});

test("the page's built-in methods work on V8 receivers", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = await page.evaluate(`(() => {
    ${evaluate}
    const { Date: date, Map: map, Set: set, RegExp: regexp, WeakMap: weak } = made;
    const getter = (Class, key) => Object.getOwnPropertyDescriptor(Class.prototype, key).get;
    const fails = (f) => { try { f(); return "no error"; } catch (e) { return e instanceof TypeError; } };
    const key = {};
    const seen = [];
    Map.prototype.forEach.call(map, function (value, name, self) {
      seen.push(value, name, self === map, this === key);
    }, key);
    Date.prototype.setTime.call(date, 5678);
    WeakMap.prototype.set.call(weak, key, 4);
    return {
      date: [date.getTime(), Date.prototype.getTime.call(date), Object.getPrototypeOf(date).toISOString.call(date)],
      map: [Map.prototype.get.call(map, "a"), getter(Map, "size").call(map), [...Map.prototype.entries.call(map)]],
      chained: Map.prototype.set.call(map, key, key) === map && map.get(key) === key,
      seen,
      set: [Set.prototype.has.call(set, 2), [...Set.prototype.union.call(set, new Set([7]))]],
      regexp: [RegExp.prototype.exec.call(regexp, "xab")[1], getter(RegExp, "global").call(regexp)],
      weak: [weak.get(key), WeakMap.prototype.has.call(weak, {})],
      boxed: [Number.prototype.valueOf.call(made.Number), String.prototype.valueOf.call(made.String)],
      wrongReceiver: [
        fails(() => Date.prototype.getTime.call(map)),
        fails(() => Map.prototype.get.call(native, "a")),
      ],
    };
  })()`);
  expect(out).toEqual({
    date: [5678, 5678, "1970-01-01T00:00:05.678Z"],
    map: [1, 1, [["a", 1]]],
    chained: true,
    seen: [1, "a", true, true],
    set: [true, [1, 2, 7]],
    regexp: ["b", true],
    weak: [4, false],
    boxed: [1, "s"],
    wrongReceiver: [true, true],
  });
});

test("a V8 promise settles through the page's own Promise methods", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = await page.evaluate(`(async () => {
    const promise = native.made.Promise;
    const chained = promise.then((value) => value + 1);
    return {
      awaited: await promise,
      chained: [chained instanceof Promise, await chained],
      called: await Promise.prototype.then.call(promise, (value) => value + 2),
      settled: await Promise.prototype.finally.call(promise, () => {}),
      all: await Promise.all([promise, 1]),
      rejected: await Promise.prototype.catch.call(
        promise.then(() => { throw new Error("no"); }),
        (error) => error.message,
      ),
    };
  })()`);
  expect(out).toEqual({
    awaited: 5,
    chained: [true, 6],
    called: 7,
    settled: 5,
    all: [5, 1],
    rejected: "no",
  });
});

test("subclasses of a V8 class reach the shared prototype", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = await page.evaluate(`(() => {
    const { LateDate, SizedMap } = native;
    const late = new LateDate(7);
    // Its override calls the page's Map method, which must not call the override again.
    class Counted extends SizedMap {
      get(key) { return Map.prototype.get.call(this, key) + super.get(key); }
    }
    const counted = new Counted([["k", 2]]);
    return {
      late: [late instanceof Date, late instanceof LateDate, late.later(), Object.getPrototypeOf(LateDate) === Date],
      counted: [counted instanceof Map, counted instanceof SizedMap, counted instanceof Counted, counted.get("k"), counted.sized()],
    };
  })()`);
  expect(out).toEqual({
    late: [true, true, 8, true],
    counted: [true, true, true, 4, 1],
  });
});

test("replacing a global does not change what a V8 instance is", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = await page.evaluate(`(() => {
    const Original = Date;
    globalThis.Date = class Fake {};
    try {
      const date = native.made.Date;
      return [date instanceof Original, date.constructor === Original, date instanceof Date];
    } finally {
      globalThis.Date = Original;
    }
  })()`);
  expect(out).toEqual([true, true, false]);
});

test("other V8 values report V8's own class tag", async ({ page }) => {
  await setContent(page, NATIVE);
  const out = await page.evaluate(`[native.plain.array, native.plain.error, document.createElement]
    .map((value) => Object.prototype.toString.call(value))`);
  expect(out).toEqual(["[object Array]", "[object Error]", "[object Function]"]);
});

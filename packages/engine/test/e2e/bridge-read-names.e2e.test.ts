// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// V8 reads Wind objects by property name number. Each test makes the object in Wind and reads it
// through functions defined by the page's V8 script.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const READERS = `<!doctype html><script>
  globalThis.__ksRead = function (o, k) { return o[k]; };
  globalThis.__ksDesc = function (o, k) {
    var d = Object.getOwnPropertyDescriptor(o, k);
    if (!d) return "none";
    return JSON.stringify({
      value: d.value,
      writable: d.writable,
      enumerable: d.enumerable,
      configurable: d.configurable,
      hasGet: typeof d.get === "function",
    });
  };
  globalThis.__ksChild = function (o) {
    var c = Object.create(o);
    c.own = "from-v8";
    return [c.inherited, c.own, c.both];
  };
  globalThis.__ksManyReads = function (o, n) {
    var bad = [];
    for (var i = 0; i < n; i++) {
      if (o["k" + i] !== "v" + i) bad.push(i);
    }
    for (var i = 0; i < 100; i++) {
      if (o["k" + i] !== "v" + i) bad.push("r" + i);
    }
    return bad.length === 0 ? o.k0 + "," + o.k1024 + "," + o.k1499 : bad.slice(0, 5).join(",");
  };
  globalThis.__ksManyDescs = function (o, n) {
    var bad = [];
    for (var i = 0; i < n; i++) {
      var d = Object.getOwnPropertyDescriptor(o, "k" + i);
      if (!d || d.value !== "v" + i || d.writable !== true ||
          d.enumerable !== true || d.configurable !== true) bad.push(i);
    }
    for (var i = 0; i < 100; i++) {
      var d = Object.getOwnPropertyDescriptor(o, "k" + i);
      if (!d || d.value !== "v" + i || d.writable !== true ||
          d.enumerable !== true || d.configurable !== true) bad.push("r" + i);
    }
    return bad.length === 0 ? "ok" : bad.slice(0, 5).join(",");
  };
  globalThis.__ksHold = function (o) { globalThis.__ksHeld = o; };
  globalThis.__ksReadHeld = function (k) { return globalThis.__ksHeld[k]; };
  globalThis.__ksDescHeld = function (k) {
    var d = Object.getOwnPropertyDescriptor(globalThis.__ksHeld, k);
    return d ? d.value : "none";
  };
  globalThis.__ksGarbage = function (n) {
    var a = [];
    for (var i = 0; i < n; i++) a.push({ s: "g" + i });
    return a.length;
  };
  globalThis.__ksMapThrowingRead = function (o, n) {
    var get = Map.prototype.get;
    var set = Map.prototype.set;
    var clear = Map.prototype.clear;
    var calls = 0;
    Map.prototype.get = function () { calls++; throw new Error("Map.get"); };
    Map.prototype.set = function () { calls++; throw new Error("Map.set"); };
    Map.prototype.clear = function () { calls++; throw new Error("Map.clear"); };
    var bad = 0;
    try {
      for (var i = 0; i < n; i++) {
        if (o["p" + i] !== i) bad++;
      }
      for (var i = 0; i < 8; i++) {
        if (o["p" + i] !== i) bad++;
      }
    } finally {
      Map.prototype.get = get;
      Map.prototype.set = set;
      Map.prototype.clear = clear;
    }
    return bad + "," + calls;
  };
</script>`;

test("V8 reads array indexes, length and non-index names", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const a = ["zero", "one"];
    a["01"] = "zero-one";
    a["-0"] = "neg-zero";
    a["1.5"] = "one-five";
    const read = globalThis.__ksRead;
    const desc = globalThis.__ksDesc;
    return [
      read(a, "0"),
      read(a, "1"),
      read(a, "length"),
      read(a, "01"),
      read(a, "-0"),
      read(a, "1.5"),
      desc(a, "length"),
      desc(a, "01"),
    ].join("|");
  })()`);
  expect(out).toBe(
    [
      "zero|one|2|zero-one|neg-zero|one-five",
      '{"value":2,"writable":true,"enumerable":false,"configurable":false,"hasGet":false}',
      '{"value":"zero-one","writable":true,"enumerable":true,"configurable":true,"hasGet":false}',
    ].join("|"),
  );
}, 60_000);

test("V8 reads an inherited getter with the right receiver and Object.create", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const proto = { get label() { return this.tag; } };
    const obj = Object.create(proto);
    obj.tag = "wind";
    const read = globalThis.__ksRead;
    const inherited = read(obj, "label");
    const wind = {
      inherited: "from-wind",
      get both() { return this.own + ":" + this.inherited; },
    };
    return inherited + "|" + globalThis.__ksChild(wind).join(",");
  })()`);
  expect(out).toBe("wind|from-wind,from-v8,from-v8:from-wind");
}, 60_000);

test("V8 reads 1,500 names and reads and describes the first ones again", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const o = {};
    for (let i = 0; i < 1500; i++) o["k" + i] = "v" + i;
    const reads = globalThis.__ksManyReads(o, 1500);
    const descs = globalThis.__ksManyDescs(o, 1500);
    return reads + "|" + descs;
  })()`);
  expect(out).toBe("v0,v1024,v1499|ok");
}, 60_000);

test("a name works again after many evaluations and much garbage", async ({ page }) => {
  await setContent(page, READERS);
  const first = await page.evaluate(`(() => {
    const o = { keep: "kept", other: "still" };
    globalThis.__ksHold(o);
    return globalThis.__ksRead(o, "keep");
  })()`);
  expect(first).toBe("kept");
  for (let i = 0; i < 40; i++) {
    await page.evaluate(`(() => {
      const trash = [];
      for (let j = 0; j < 200; j++) trash.push({ s: "g" + j, a: [j, j + 1] });
      return trash.length;
    })()`);
  }
  const out = await page.evaluate(`(() => {
    globalThis.__ksGarbage(20000);
    return globalThis.__ksReadHeld("keep") + "," + globalThis.__ksReadHeld("other");
  })()`);
  expect(out).toBe("kept,still");
}, 60_000);

test("reads work while Map.prototype.get, set and clear throw", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const o = {};
    for (let i = 0; i < 1100; i++) o["p" + i] = i;
    return globalThis.__ksMapThrowingRead(o, 1100);
  })()`);
  expect(out).toBe("0,0");
}, 60_000);

test("a getter that deletes or changes the property being read", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const o = {
      get selfDelete() {
        delete this.selfDelete;
        return "deleted";
      },
      get rewrite() {
        Object.defineProperty(this, "rewrite", {
          value: "replaced",
          writable: true,
          enumerable: true,
          configurable: true,
        });
        return "before";
      },
    };
    const read = globalThis.__ksRead;
    return [
      read(o, "selfDelete"),
      read(o, "selfDelete"),
      read(o, "rewrite"),
      read(o, "rewrite"),
    ].join(",");
  })()`);
  expect(out).toBe("deleted,,before,replaced");
}, 60_000);

test("a getter reads another Wind object by the same name through V8", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const read = globalThis.__ksRead;
    const inner = { name: "inner" };
    const outer = {
      name: "outer",
      get nested() { return read(inner, "name"); },
    };
    return read(outer, "nested") + "," + read(outer, "name");
  })()`);
  expect(out).toBe("inner,outer");
}, 60_000);

// A frame without scripts shares the page's isolate and has its own Wind realm.
test("a frame with its own Wind realm keeps its names apart", async ({ page }) => {
  await setContent(page, READERS + '<iframe id="f"></iframe>');
  await expect.poll(() => page.frames().length).toBe(2);
  const child = page.frames().find((frame) => frame !== page.mainFrame());
  if (!child) throw new Error("child frame missing from page.frames()");
  expect(
    await child.evaluate(`(() => {
      const o = { other: "child-only", same: "child" };
      parent.__ksHold(o);
      return parent.__ksRead(o, "other") + "," + parent.__ksRead(o, "same");
    })()`),
  ).toBe("child-only,child");
  expect(
    await page.evaluate(`(() => {
      const o = { same: "parent", other: "parent-only" };
      return [__ksRead(o, "same"), __ksRead(o, "other"), __ksReadHeld("same"),
        __ksReadHeld("other"), __ksDescHeld("same")].join();
    })()`),
  ).toBe("parent,parent-only,child,child-only,child");
  // Reading an object of a removed frame must not disturb the page's own names.
  expect(
    await page.evaluate(`(() => {
      document.getElementById("f").remove();
      try { __ksReadHeld("same"); __ksReadHeld("fresh"); } catch {}
      return [__ksRead({ same: 1 }, "same"), __ksRead({ fresh: 2 }, "fresh")].join();
    })()`),
  ).toBe("1,2");
}, 60_000);

test("V8 reads names of 64 and 65 characters, constructor and a symbol", async ({ page }) => {
  await setContent(page, READERS);
  const out = await page.evaluate(`(() => {
    const n64 = "a".repeat(64);
    const n65 = "a".repeat(65);
    const sym = Symbol("s");
    const o = {
      [n64]: "v64",
      [n65]: "v65",
      constructor: "ctor",
      [sym]: "sym",
    };
    const read = globalThis.__ksRead;
    return [
      read(o, n64),
      read(o, n65),
      read(o, "constructor"),
      read(o, sym),
    ].join(",");
  })()`);
  expect(out).toBe("v64,v65,ctor,sym");
}, 60_000);

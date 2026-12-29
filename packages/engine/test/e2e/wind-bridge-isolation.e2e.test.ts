// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Values that cross the V8<->Wind bridge must present the page's own prototypes, so page code
// cannot reach V8's shared builtins and change them for other frames or the engine.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ORIGIN = "https://ks.invalid";
const docUrl = (body: string): string => {
  const url = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
};

test("raw V8 bound functions expose the page's own Function prototype", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const format = new Intl.NumberFormat("en").format;
    const proto = Object.getPrototypeOf(format);
    return {
      ownProto: proto === Function.prototype,
      ownProtoViaBracket: format.__proto__ === Function.prototype,
      constructor: format.constructor === Function,
      callType: typeof format.call,
      applyType: typeof format.apply,
      bindType: typeof format.bind,
    };
  })()`);
  expect(out).toEqual({
    ownProto: true,
    ownProtoViaBracket: true,
    constructor: true,
    callType: "function",
    applyType: "function",
    bindType: "function",
  });
}, 60_000);

test("a marker on the format prototype is not seen by an iframe or the engine", async ({
  page,
}) => {
  await page.goto(
    docUrl(`<iframe id=f srcdoc="<p>child</p>"></iframe>`),
    { waitUntil: "load" },
  );
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const mutated = await page.evaluate(`(() => {
    const format = new Intl.NumberFormat("en").format;
    const proto = Object.getPrototypeOf(format);
    proto.__ksProtoMarker = "main";
    format.__proto__.__ksProtoMarkerViaBracket = "main";
    const hits = (globalThis.__ksProtoHits = []);
    const reflectApply = Reflect.apply;
    for (const key of ["call", "apply", "bind"]) {
      const orig = proto[key];
      proto[key] = function (...args) { hits.push(key); return reflectApply(orig, this, args); };
    }
    return { marker: proto.__ksProtoMarker, viaBracket: format.__proto__.__ksProtoMarkerViaBracket };
  })()`);
  expect(mutated).toEqual({ marker: "main", viaBracket: "main" });
  const childView = await child.evaluate(`(() => {
    const format = new Intl.NumberFormat("en").format;
    const proto = Object.getPrototypeOf(format);
    return {
      marker: proto.__ksProtoMarker === undefined ? "absent" : proto.__ksProtoMarker,
      viaBracket: format.__proto__.__ksProtoMarkerViaBracket === undefined
        ? "absent" : format.__proto__.__ksProtoMarkerViaBracket,
      ownProto: proto === Function.prototype,
      ownConstructor: format.constructor === Function,
    };
  })()`);
  expect(childView).toEqual({
    marker: "absent",
    viaBracket: "absent",
    ownProto: true,
    ownConstructor: true,
  });
  const engineView = await page.evaluate(`(async () => {
    const el = document.createElement("div");
    el.setAttribute("data-k", "v");
    document.body.appendChild(el);
    const found = document.querySelector("[data-k]") === el;
    const ticked = await new Promise((resolve) => { setTimeout(() => resolve(7), 0); });
    const res = await fetch("/__fixtures/module-registry-config.json");
    const json = await res.json();
    return {
      found,
      ticked,
      jsonOk: typeof json === "object" && json !== null,
      hits: globalThis.__ksProtoHits.slice(),
    };
  })()`);
  expect(engineView).toEqual({
    found: true,
    ticked: 7,
    jsonOk: true,
    hits: [],
  });
}, 60_000);

test(
  "a 33554433-unit string crosses the bridge and the page keeps working",
  { timeout: 300_000 },
  async ({ page }) => {
    await setContent(page, "<main></main>");
    const out = await page
      .evaluate(`(() => {
        globalThis.caught = false;
        globalThis.after = false;
        try { document.querySelector("main").textContent = "x".repeat(33554433); }
        catch (e) { globalThis.caught = true; }
        globalThis.after = true;
      })()`)
      .then(
        () => "ok",
        (error: unknown) => String(error instanceof Error ? error.message : error),
      );
    expect(out).toBe("ok");
    const next = await page.evaluate(`({
      caught: globalThis.caught,
      after: globalThis.after,
      sum: 1 + 1,
      length: document.querySelector("main").textContent.length,
    })`);
    expect(next).toEqual({ caught: false, after: true, sum: 2, length: 33554433 });
  },
);

test(
  "symbol identity survives after 9000 unregistered symbols cross the bridge",
  { timeout: 120_000 },
  async ({ page }) => {
    await setContent(
      page,
      `<!doctype html><script>
        const heldV8 = Symbol("v8-held");
        window.__v8 = {
          touch: function (sym) { return typeof sym; },
          pass: function (sym) { return sym; },
          store: function (obj, key, value) { obj[key] = value; return obj[key]; },
          read: function (obj, key) { return obj[key]; },
          makeObject: function () { return {}; },
          heldSymbol: function () { return heldV8; },
        };
      </script><body></body>`,
    );
    const out = await page.evaluate(`(() => {
      const v8 = window.__v8;
      let last = null;
      for (let i = 0; i < 9000; i++) {
        last = Symbol("wind-" + i);
        v8.touch(last);
      }
      const a = v8.pass(last);
      const b = v8.pass(last);
      const hostObject = v8.makeObject();
      v8.store(hostObject, last, 42);
      const v8a = v8.heldSymbol();
      const v8b = v8.heldSymbol();
      const windObject = {};
      windObject[v8a] = 7;
      return {
        windToV8Same: a === b && a === last,
        windToV8Property: v8.read(hostObject, last),
        v8ToWindSame: v8a === v8b,
        v8ToWindProperty: windObject[v8b],
      };
    })()`);
    expect(out).toEqual({
      windToV8Same: true,
      windToV8Property: 42,
      v8ToWindSame: true,
      v8ToWindProperty: 7,
    });
  },
);

test("descriptor getters on Object.prototype do not run during bridge DOM reads", async ({
  page,
}) => {
  let installed = false;
  try {
    await setContent(
      page,
      `<!doctype html><body><main></main></body><script>
        const hits = (window.__ksProtoHits = { get: 0, set: 0, value: 0, writable: 0 });
        const names = ["get", "set", "value", "writable"];
        window.__ksInstallProtoGetters = function () {
          for (const name of names) {
            const desc = Object.create(null);
            desc.configurable = true;
            desc.get = function () { hits[name]++; return undefined; };
            desc.set = function () {};
            Object.defineProperty(Object.prototype, name, desc);
          }
        };
        window.__ksRemoveProtoGetters = function () {
          for (const name of names) delete Object.prototype[name];
        };
        window.__ksReadProtoHits = function () {
          return [hits.get, hits.set, hits.value, hits.writable].join(",");
        };
      </script>`,
    );
    installed = true;
    const out = await page.evaluate(`(() => {
      const el = document.createElement("div");
      document.body.appendChild(el);
      globalThis.__ksInstallProtoGetters();
      el.id = "alpha";
      const id = el.id;
      el.id = "beta";
      const changed = el.id;
      el.setAttribute("data-k", "v");
      const attr = el.getAttribute("data-k");
      return {
        hits: globalThis.__ksReadProtoHits(),
        id,
        changed,
        attr,
      };
    })()`);
    expect(out).toEqual({
      hits: "0,0,0,0",
      id: "alpha",
      changed: "beta",
      attr: "v",
    });
  } finally {
    if (installed) await page.evaluate("globalThis.__ksRemoveProtoGetters()");
  }
}, 60_000);

test("descriptor fields on Object.prototype do not fake bridge property flags", async ({
  page,
}) => {
  let installed = false;
  try {
    await setContent(
      page,
      `<!doctype html><body><main></main></body><script>
        const hits = (window.__ksFlagHits = { get: 0, set: 0, value: 0, writable: 0 });
        const names = ["get", "set", "value", "writable"];
        const values = {
          get: function () { return undefined; },
          set: function () {},
          value: "fake",
          writable: true,
        };
        const pageCalls = (window.__ksPageCalls = { get: 0, set: 0 });
        const pageObject = (window.__ksPageObject = {});
        let pageAcc = "page-acc";
        Object.defineProperty(pageObject, "dataProp", {
          value: "page-data",
          writable: true,
          enumerable: true,
          configurable: true,
        });
        Object.defineProperty(pageObject, "roProp", {
          value: "page-ro",
          writable: false,
          enumerable: true,
          configurable: true,
        });
        Object.defineProperty(pageObject, "accProp", {
          get: function () { pageCalls.get++; return pageAcc; },
          set: function (value) { pageCalls.set++; pageAcc = value; },
          enumerable: true,
          configurable: true,
        });
        window.__ksInstallProtoFlagData = function () {
          for (const name of names) {
            const desc = Object.create(null);
            desc.configurable = true;
            desc.writable = true;
            desc.value = values[name];
            Object.defineProperty(Object.prototype, name, desc);
          }
        };
        window.__ksInstallProtoFlagGetters = function () {
          for (const name of names) {
            const desc = Object.create(null);
            desc.configurable = true;
            desc.get = function () { hits[name]++; return values[name]; };
            Object.defineProperty(Object.prototype, name, desc);
          }
        };
        window.__ksRemoveProtoFlags = function () {
          for (const name of names) delete Object.prototype[name];
        };
        window.__ksFlagHitsText = function () {
          return [hits.get, hits.set, hits.value, hits.writable].join(",");
        };
      </script>`,
    );
    installed = true;
    const out = await page.evaluate(`(() => {
      const el = document.createElement("div");
      document.body.appendChild(el);
      const elCalls = { get: 0, set: 0 };
      let elAcc = "el-acc";
      Object.defineProperty(el, "dataProp", {
        value: "el-data",
        writable: true,
        enumerable: true,
        configurable: true,
      });
      Object.defineProperty(el, "roProp", {
        value: "el-ro",
        writable: false,
        enumerable: true,
        configurable: true,
      });
      Object.defineProperty(el, "accProp", {
        get: function () { elCalls.get++; return elAcc; },
        set: function (value) { elCalls.set++; elAcc = value; },
        enumerable: true,
        configurable: true,
      });
      const pageObject = globalThis.__ksPageObject;
      const pageCalls = globalThis.__ksPageCalls;
      const summarize = function (target) {
        const data = Object.getOwnPropertyDescriptor(target, "dataProp");
        const ro = Object.getOwnPropertyDescriptor(target, "roProp");
        const acc = Object.getOwnPropertyDescriptor(target, "accProp");
        return {
          data: [data.value, data.writable, data.enumerable, data.configurable].join(","),
          ro: [ro.value, ro.writable, ro.enumerable, ro.configurable].join(","),
          acc: [typeof acc.get, typeof acc.set, acc.enumerable, acc.configurable].join(","),
        };
      };
      const exercise = function (target, prefix) {
        target.dataProp = prefix + "-changed";
        const other = target.roProp;
        const after = target.dataProp;
        const roWrite = Reflect.set(target, "roProp", prefix + "-nope");
        const roAfter = target.roProp;
        const accBefore = target.accProp;
        target.accProp = prefix + "-acc-next";
        const accAfter = target.accProp;
        return {
          after,
          other,
          roWrite,
          roAfter,
          accBefore,
          accAfter,
          desc: summarize(target),
        };
      };
      const elBefore = el.dataProp;
      const pageBefore = pageObject.dataProp;
      const modes = {};
      for (const mode of ["data", "getters"]) {
        globalThis.__ksRemoveProtoFlags();
        if (mode === "data") globalThis.__ksInstallProtoFlagData();
        else globalThis.__ksInstallProtoFlagGetters();
        const elOut = exercise(el, "el");
        const pageOut = exercise(pageObject, "page");
        modes[mode] = {
          el: elOut,
          page: pageOut,
          elGets: elCalls.get,
          elSets: elCalls.set,
          pageGets: pageCalls.get,
          pageSets: pageCalls.set,
          hits: globalThis.__ksFlagHitsText(),
        };
        elCalls.get = 0;
        elCalls.set = 0;
        pageCalls.get = 0;
        pageCalls.set = 0;
      }
      globalThis.__ksRemoveProtoFlags();
      return { elBefore, pageBefore, modes };
    })()`);
    const expectedMode = {
      el: {
        after: "el-changed",
        other: "el-ro",
        roWrite: false,
        roAfter: "el-ro",
        accAfter: "el-acc-next",
        desc: {
          data: "el-changed,true,true,true",
          ro: "el-ro,false,true,true",
          acc: "function,function,true,true",
        },
      },
      page: {
        after: "page-changed",
        other: "page-ro",
        roWrite: false,
        roAfter: "page-ro",
        accAfter: "page-acc-next",
        desc: {
          data: "page-changed,true,true,true",
          ro: "page-ro,false,true,true",
          acc: "function,function,true,true",
        },
      },
      elGets: 2,
      elSets: 1,
      pageGets: 2,
      pageSets: 1,
      hits: "0,0,0,0",
    };
    const expectedData = {
      ...expectedMode,
      el: { ...expectedMode.el, accBefore: "el-acc" },
      page: { ...expectedMode.page, accBefore: "page-acc" },
    };
    const expectedGetters = {
      ...expectedMode,
      el: { ...expectedMode.el, accBefore: "el-acc-next" },
      page: { ...expectedMode.page, accBefore: "page-acc-next" },
    };
    expect(out).toEqual({
      elBefore: "el-data",
      pageBefore: "page-data",
      modes: { data: expectedData, getters: expectedGetters },
    });
  } finally {
    if (installed) await page.evaluate("globalThis.__ksRemoveProtoFlags()");
  }
}, 60_000);

test("freezing a Proxy through the bridge keeps its own keys after garbage", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__v8 = {
        freezeKeys: function (obj) {
          Object.freeze(obj);
          return Object.keys(obj).sort().join(",");
        },
      };
    </script><body></body>`,
  );
  const out = await page.evaluate(`(() => {
    const target = {};
    for (let i = 0; i < 6; i++) target["k" + i] = i;
    const proxy = new Proxy(target, {
      ownKeys: function () {
        const keys = [];
        for (let i = 0; i < 6; i++) keys.push("k" + i);
        return keys;
      },
      getOwnPropertyDescriptor: function (t, key) {
        let sink = 0;
        for (let i = 0; i < 12000; i++) {
          const g = { a: i, b: "garbage-" + i + "-" + key, c: [i, i + 1] };
          sink += g.a;
        }
        if (sink < 0) return undefined;
        return Reflect.getOwnPropertyDescriptor(t, key);
      },
    });
    const keys = window.__v8.freezeKeys(proxy);
    return { keys, frozen: Object.isFrozen(proxy) };
  })()`);
  expect(out).toEqual({ keys: "k0,k1,k2,k3,k4,k5", frozen: true });
}, 60_000);

test("a prototype setter on an argument index does not run for a host call with eight arguments", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body><main></main></body>");
  const out = await page.evaluate(`(() => {
    const hits = { object: 0, array: 0 };
    const desc = { configurable: true, set: function () { hits.object++; } };
    Object.defineProperty(Object.prototype, "4", desc);
    Object.defineProperty(Array.prototype, "4", {
      configurable: true,
      set: function () { hits.array++; },
    });
    const el = document.createElement("div", 1, 2, 3, 4, 5, 6, 7);
    const many = Reflect.apply(document.createElement, document, [
      "div", 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
    ]);
    delete Object.prototype[4];
    delete Array.prototype[4];
    return { tag: el.tagName, manyTag: many.tagName, object: hits.object, array: hits.array };
  })()`);
  expect(out).toEqual({ tag: "DIV", manyTag: "DIV", object: 0, array: 0 });
}, 60_000);

test("a prototype setter on an argument index does not run for a host constructor with eight or twelve arguments", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__v8 = {
        ArgCtor: function () {
          let text = "";
          for (let i = 0; i < arguments.length; i++) {
            if (i > 0) text += ",";
            text += arguments[i];
          }
          return { length: arguments.length, values: text };
        },
      };
    </script><body><main></main></body>`,
  );
  const out = await page.evaluate(`(() => {
    const hits = { object: 0, array: 0 };
    for (const index of ["4", "9"]) {
      Object.defineProperty(Object.prototype, index, {
        configurable: true,
        set: function () { hits.object++; },
      });
      Object.defineProperty(Array.prototype, index, {
        configurable: true,
        set: function () { hits.array++; },
      });
    }
    const eight = new window.__v8.ArgCtor(1, 2, 3, 4, 5, 6, 7, 8);
    const twelve = new window.__v8.ArgCtor(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12);
    for (const index of ["4", "9"]) {
      delete Object.prototype[index];
      delete Array.prototype[index];
    }
    return {
      eight: { length: eight.length, values: eight.values },
      twelve: { length: twelve.length, values: twelve.values },
      object: hits.object,
      array: hits.array,
    };
  })()`);
  expect(out).toEqual({
    eight: { length: 8, values: "1,2,3,4,5,6,7,8" },
    twelve: { length: 12, values: "1,2,3,4,5,6,7,8,9,10,11,12" },
    object: 0,
    array: 0,
  });
}, 60_000);

test("freezing a bridged constructor keeps its prototype value and descriptor", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__v8 = {
        freezeConstructor: function (fn) {
          const before = fn.prototype;
          Object.freeze(fn);
          const d = Object.getOwnPropertyDescriptor(fn, "prototype");
          return {
            frozen: Object.isFrozen(fn),
            valueSame: d !== undefined && d.value === before,
            writable: d === undefined ? "missing" : d.writable,
            enumerable: d === undefined ? "missing" : d.enumerable,
            configurable: d === undefined ? "missing" : d.configurable,
            readSame: fn.prototype === before,
          };
        },
        describePrototypeTwice: function (fn) {
          const summarize = function (d) {
            if (d === undefined) return "missing";
            return [
              d.value === undefined ? "undefined" : "other",
              d.writable,
              d.enumerable,
              d.configurable,
            ].join(",");
          };
          const first = Object.getOwnPropertyDescriptor(fn, "prototype");
          const second = Object.getOwnPropertyDescriptor(fn, "prototype");
          return {
            first: summarize(first),
            second: summarize(second),
            read: fn.prototype === undefined ? "undefined" : "other",
          };
        },
      };
    </script><body></body>`,
  );
  const out = await page.evaluate(`(() => {
    function Ctor() {}
    return {
      frozen: window.__v8.freezeConstructor(Ctor),
      arrow: window.__v8.describePrototypeTwice(() => 1),
    };
  })()`);
  expect(out).toEqual({
    frozen: {
      frozen: true,
      valueSame: true,
      writable: false,
      enumerable: false,
      configurable: false,
      readSame: true,
    },
    arrow: {
      first: "undefined,false,false,false",
      second: "undefined,false,false,false",
      read: "undefined",
    },
  });
}, 60_000);

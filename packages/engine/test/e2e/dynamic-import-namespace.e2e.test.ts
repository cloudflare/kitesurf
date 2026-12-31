// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";
const LIB = "/__fixtures/module-registry-lib.js";
const CONFIG = "/__fixtures/module-registry-config.json";

const COUNTER_SOURCE = `export let count = 0;
export function inc() { count += 1; }
export let obj = { n: 1 };
export function swap() { obj = { n: 2 }; }`;

const docUrl = (body: string): string => {
  const url = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
};

async function settled(page: Page, expression: () => unknown): Promise<void> {
  await page.waitForFunction(expression, { timeout: 20_000 });
}

const V8_SCRIPT = `
const make = (text) => URL.createObjectURL(new Blob([text], { type: "text/javascript" }));
const counterUrl = make(${JSON.stringify(COUNTER_SOURCE)});
const emptyUrl = make("export {};");
const reexportSource =
  "export { count, inc } from " + JSON.stringify(counterUrl) + ";" +
  "export * as ns from " + JSON.stringify(counterUrl) + ";";
const reexportUrl = make(reexportSource);
const libUrl = ${JSON.stringify(LIB)};
const missingUrl = "/__fixtures/missing-dyn-ns.js";
const m = await import(counterUrl);
const empty = await import(emptyUrl);
m.inc();
const initialLive = m.count === 1;
const protoBefore = Object.getPrototypeOf(m) === null;
const extensible = Object.isExtensible(m);
const keys = Reflect.ownKeys(m);
const keyNames = keys.map((k) => (typeof k === "symbol" ? "tag" : k)).join(",");
const tagKey = keys[4] === Symbol.toStringTag;
const protoAfter = Object.getPrototypeOf(m) === null;
const protoNullSet = Reflect.setPrototypeOf(m, null);
const protoObjectSet = Reflect.setPrototypeOf(m, {});
m.inc();
const liveAfterClosure = m.count === 2;
const liveDesc = Object.getOwnPropertyDescriptor(m, "count").value === 2;
m.swap();
const objLive = m.obj.n === 2;
const tagDesc = Object.getOwnPropertyDescriptor(m, Symbol.toStringTag);
const tagDescOk =
  tagDesc.value === "Module" &&
  tagDesc.writable === false &&
  tagDesc.enumerable === false &&
  tagDesc.configurable === false;
const strictSetCount = (() => {
  "use strict";
  try { m.count = 99; return false; } catch (e) { return e instanceof TypeError; }
})();
const strictAdd = (() => {
  "use strict";
  try { m.added = 1; return false; } catch (e) { return e instanceof TypeError; }
})();
const strictDeleteCount = (() => {
  "use strict";
  try { delete m.count; return false; } catch (e) { return e instanceof TypeError; }
})();
const strictDeleteTag = (() => {
  "use strict";
  try { delete m[Symbol.toStringTag]; return false; }
  catch (e) { return e instanceof TypeError; }
})();
const strictDeleteMissing = (() => {
  "use strict";
  return delete m.nonexistent;
})();
const child = Object.create(m);
const childStrictSet = (() => {
  "use strict";
  try { child.count = 99; return false; } catch (e) { return e instanceof TypeError; }
})();
const childReflectSet = Reflect.set(m, "count", 99, child);
const childHasCount = Object.hasOwn(child, "count");
const again = await import(counterUrl);
const [libA, libB] = await Promise.all([import(libUrl), import(libUrl)]);
const libInitial = libA.count;
libA.incrementCount();
const libAfter = libA.count;
const libLive = libB.count;
const reexport = await import(reexportUrl);
const reexportNsSame = reexport.ns === m;
reexport.inc();
const reexportLive = reexport.count === 3 && m.count === 3;
let missingName = null;
try {
  await import(missingUrl);
} catch (error) {
  missingName = error?.constructor?.name ?? String(error);
}
globalThis.__result = {
  identity: m === again,
  initialLive,
  protoBefore,
  extensible,
  keyNames,
  tagKey,
  protoAfter,
  protoNullSet,
  protoObjectSet,
  liveAfterClosure,
  liveDesc,
  objLive,
  toString: Object.prototype.toString.call(m),
  tag: m[Symbol.toStringTag],
  tagDescOk,
  sealed: Object.isSealed(m),
  frozen: Object.isFrozen(m),
  emptyFrozen: Object.isFrozen(empty),
  instanceOfObject: m instanceof Object,
  hasToString: "toString" in m,
  toStringUndefined: m.toString === undefined,
  strictSetCount,
  strictAdd,
  strictDeleteCount,
  strictDeleteTag,
  strictDeleteMissing,
  strictSetCountValue: Reflect.set(m, "count", 99),
  deleteCount: Reflect.deleteProperty(m, "count"),
  defineCountValue: Reflect.defineProperty(m, "count", { value: 99 }),
  defineCountReadonly: Reflect.defineProperty(m, "count", { value: 2, writable: false }),
  defineExtra: Reflect.defineProperty(m, "extra", { value: 1 }),
  defineTag: Reflect.defineProperty(m, Symbol.toStringTag, { value: "Module" }),
  childStrictSet,
  childReflectSet,
  childHasCount,
  libSame: libA === libB,
  libInitial,
  libAfter,
  libLive,
  reexportNsSame,
  reexportLive,
  missingName,
};
`;

test("V8 module dynamic import exposes live Wind namespace invariants", async ({ page }) => {
  await page.goto(docUrl(`<script type="module">${V8_SCRIPT}</script>`), {
    waitUntil: "load",
  });
  await settled(page, () => (globalThis as { __result?: unknown }).__result !== undefined);
  const result = await page.evaluate(
    () => (globalThis as { __result?: Record<string, unknown> }).__result,
  );
  expect(result).toEqual({
    identity: true,
    initialLive: true,
    protoBefore: true,
    extensible: false,
    keyNames: "count,inc,obj,swap,tag",
    tagKey: true,
    protoAfter: true,
    protoNullSet: true,
    protoObjectSet: false,
    liveAfterClosure: true,
    liveDesc: true,
    objLive: true,
    toString: "[object Module]",
    tag: "Module",
    tagDescOk: true,
    sealed: true,
    frozen: false,
    emptyFrozen: true,
    instanceOfObject: false,
    hasToString: false,
    toStringUndefined: true,
    strictSetCount: true,
    strictAdd: true,
    strictDeleteCount: true,
    strictDeleteTag: true,
    strictDeleteMissing: true,
    strictSetCountValue: false,
    deleteCount: false,
    defineCountValue: false,
    defineCountReadonly: false,
    defineExtra: false,
    defineTag: true,
    childStrictSet: true,
    childReflectSet: false,
    childHasCount: false,
    libSame: true,
    libInitial: 0,
    libAfter: 1,
    libLive: 1,
    reexportNsSame: true,
    reexportLive: true,
    missingName: "TypeError",
  });
}, 60_000);

const WIND_SCRIPT = `
const source = ${JSON.stringify(COUNTER_SOURCE)};
const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
const ns = await import(url);
globalThis.__counterUrl = url;
globalThis.__v8Ns = ns;
globalThis.__ready = true;
`;

test("Wind dynamic import matches the V8 namespace of the same module", async ({ page }) => {
  await page.goto(docUrl(`<script type="module">${WIND_SCRIPT}</script>`), {
    waitUntil: "load",
  });
  await settled(page, () => (globalThis as { __ready?: boolean }).__ready === true);
  const result = await page.evaluate(`(async () => {
    const windNs = await import(globalThis.__counterUrl);
    const v8Ns = globalThis.__v8Ns;
    const strictSet = (() => {
      try {
        (function () { "use strict"; windNs.count = 99; })();
        return false;
      } catch (e) { return e instanceof TypeError; }
    })();
    const strictDelete = (() => {
      try {
        (function () { "use strict"; delete windNs.count; })();
        return false;
      } catch (e) { return e instanceof TypeError; }
    })();
    windNs.inc();
    return {
      same: windNs === v8Ns,
      toString: Object.prototype.toString.call(windNs),
      protoNull: Object.getPrototypeOf(windNs) === null,
      extensible: Object.isExtensible(windNs),
      strictSet,
      strictDelete,
      windCount: windNs.count,
      v8Count: globalThis.__v8Ns.count,
    };
  })()`);
  expect(result).toEqual({
    same: true,
    toString: "[object Module]",
    protoNull: true,
    extensible: false,
    strictSet: true,
    strictDelete: true,
    windCount: 1,
    v8Count: 1,
  });
}, 60_000);

const BAKED_SCRIPT = `
import * as staticLib from ${JSON.stringify(LIB)};
const libSpec = ${JSON.stringify(LIB)};
const dynLib = await import(libSpec);
const libSame = dynLib === staticLib;
staticLib.incrementCount();
const libCount = dynLib.count;
const configSpec = ${JSON.stringify(CONFIG)};
const textSpec = ${JSON.stringify("/__fixtures/policy-script.js?ct=text/plain&tag=ns-text")};
const jsonNs = await import(configSpec, { with: { type: "json" } });
const jsonNsAgain = await import(configSpec, { with: { type: "json" } });
const textNs = await import(textSpec, { with: { type: "text" } });
const textNsAgain = await import(textSpec, { with: { type: "text" } });
const tag = Symbol.toStringTag;
const check = (ns) => {
  const keys = Reflect.ownKeys(ns);
  return {
    toString: Object.prototype.toString.call(ns),
    protoNull: Object.getPrototypeOf(ns) === null,
    extensible: Object.isExtensible(ns),
    setDefault: Reflect.set(ns, "default", 1),
    deleteDefault: Reflect.deleteProperty(ns, "default"),
    keysOk: keys.length === 2 && keys[0] === "default" && keys[1] === tag,
  };
};
globalThis.__result = {
  libSame,
  libCount,
  json: check(jsonNs),
  jsonSame: jsonNs === jsonNsAgain,
  text: check(textNs),
  textSame: textNs === textNsAgain,
};
`;

test("baked static imports and typed dynamic imports keep namespace identity", async ({ page }) => {
  await page.goto(docUrl(`<script type="module">${BAKED_SCRIPT}</script>`), {
    waitUntil: "load",
  });
  await settled(page, () => (globalThis as { __result?: unknown }).__result !== undefined);
  const result = await page.evaluate(
    () => (globalThis as { __result?: Record<string, unknown> }).__result,
  );
  const invariants = {
    toString: "[object Module]",
    protoNull: true,
    extensible: false,
    setDefault: false,
    deleteDefault: false,
    keysOk: true,
  };
  expect(result).toEqual({
    libSame: true,
    libCount: 1,
    json: invariants,
    jsonSame: true,
    text: invariants,
    textSame: true,
  });
}, 60_000);

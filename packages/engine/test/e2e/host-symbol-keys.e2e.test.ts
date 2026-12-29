// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Symbol-keyed writes on host objects work in Wind, keep symbol identity across the
// bridge, and follow strict/sloppy assignment rules.
import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const V8_HELPERS = `<!doctype html><body><script>
window.__v8 = {
  makeSymbol: function () { return Symbol("v8-made"); },
  makeObject: function () { return {}; },
  read: function (obj, key) { return obj[key]; },
  write: function (obj, key, value) { obj[key] = value; return obj[key]; },
  readRegistered: function (obj, name) { return obj[Symbol.for(name)]; },
  writeRegistered: function (obj, name, value) {
    obj[Symbol.for(name)] = value;
    return obj[Symbol.for(name)];
  },
  readIterator: function (obj) { return obj[Symbol.iterator]; },
  writeIterator: function (obj, value) { obj[Symbol.iterator] = value; return obj[Symbol.iterator]; },
  findSymbol: function (obj, description) {
    var list = Object.getOwnPropertySymbols(obj);
    for (var i = 0; i < list.length; i++) {
      if (String(list[i].description) === description) return list[i];
    }
    return null;
  },
  ownSymbol: function (obj) {
    var list = Object.getOwnPropertySymbols(obj);
    return list.length === 0 ? null : list[list.length - 1];
  },
  same: function (a, b) { return a === b; },
  falseProxy: function () { return new Proxy({}, { set: function () { return false; } }); }
};
window.__out = window.eval(SOURCE_PLACEHOLDER);
</script>`;

async function runWind(page: Page, source: string): Promise<unknown> {
  const html = V8_HELPERS.replace("SOURCE_PLACEHOLDER", JSON.stringify(source));
  await setContent(page, html);
  const raw = await page.evaluate("String(window.__out)");
  if (typeof raw !== "string") throw new Error(`window.__out was ${String(raw)}`);
  return JSON.parse(raw);
}

const IDENTITY_SOURCE = `(function () {
  var out = {};
  var el = document.createElement("div");
  var windSym = Symbol("wind-made");
  el[windSym] = 11;
  out.windToV8 = window.__v8.read(el, windSym);
  window.__v8.write(el, windSym, 12);
  out.v8ToWindWindSym = el[windSym];
  out.windSymIdentity = window.__v8.same(window.__v8.ownSymbol(el), windSym);
  var reg = Symbol.for("ks.registered");
  el[reg] = 21;
  out.regToV8 = window.__v8.readRegistered(el, "ks.registered");
  window.__v8.writeRegistered(el, "ks.registered", 22);
  out.v8ToWindReg = el[reg];
  out.regIdentity = window.__v8.same(reg, Symbol.for("ks.registered"));
  var iterator = Symbol.iterator;
  var host = window.__v8.makeObject();
  host[iterator] = 31;
  out.wellKnownToV8 = window.__v8.readIterator(host);
  window.__v8.writeIterator(host, 32);
  out.wellKnownToWind = host[iterator];
  out.wellKnownIdentity = window.__v8.same(iterator, Symbol.iterator);
  var v8Sym = window.__v8.makeSymbol();
  window.__v8.write(el, v8Sym, 41);
  out.v8SymToWind = el[v8Sym];
  el[v8Sym] = 42;
  out.v8SymRoundTrip = window.__v8.read(el, v8Sym);
  out.v8SymIdentity = window.__v8.same(window.__v8.findSymbol(el, "v8-made"), v8Sym);
  return JSON.stringify(out);
})()`;

test("symbol identity holds between Wind and V8 in both directions", async ({ page }) => {
  expect(await runWind(page, IDENTITY_SOURCE)).toEqual({
    windToV8: 11,
    v8ToWindWindSym: 12,
    windSymIdentity: true,
    regToV8: 21,
    v8ToWindReg: 22,
    regIdentity: true,
    wellKnownToV8: 31,
    wellKnownToWind: 32,
    wellKnownIdentity: true,
    v8SymToWind: 41,
    v8SymRoundTrip: 42,
    v8SymIdentity: true,
  });
}, 60_000);

const OPS_BODY = `
  var out = {};
  var el = document.createElement("div");
  el[s] = 1;
  out.read = el[s];
  out.in = s in el;
  out.delete = delete el[s];
  out.afterDelete = s in el;
  Object.defineProperty(el, s, { value: 2, writable: true, enumerable: true, configurable: true });
  out.defineRead = el[s];
  var desc = Object.getOwnPropertyDescriptor(el, s);
  out.desc = desc ? [desc.value, desc.writable, desc.enumerable, desc.configurable].join(",") : "none";
  out.symbols = Object.getOwnPropertySymbols(el).indexOf(s) >= 0;
  out.ownKeys = Reflect.ownKeys(el).indexOf(s) >= 0;
  var recv = {};
  var ok = Reflect.set(el, s, 3, recv);
  out.reflectSet = ok + ":" + recv[s] + ":" + el[s];
  var absent = Symbol("absent");
  var recv2 = {};
  var ok2 = Reflect.set(el, absent, 4, recv2);
  out.reflectAbsent = ok2 + ":" + recv2[absent];
  var assignEl = document.createElement("div");
  var src = {};
  src[s] = 5;
  Object.assign(assignEl, src);
  out.assign = assignEl[s];
  var incEl = document.createElement("div");
  incEl[s] = 1;
  incEl[s] += 4;
  out.add = incEl[s];
  incEl[s]++;
  out.inc = incEl[s];
  var nullEl = document.createElement("div");
  nullEl[s] = undefined;
  nullEl[s] ??= 7;
  out.nullish = nullEl[s];
  var keepEl = document.createElement("div");
  keepEl[s] = 2;
  keepEl[s] ??= 9;
  out.nullishKeep = keepEl[s];
  var callEl = document.createElement("div");
  callEl[s] = function (x) { return (this === callEl ? "this" : "other") + ":" + x; };
  out.call = callEl[s](1);
  var child = Object.create(document.body);
  child[s] = 8;
  out.childOwn = Object.prototype.hasOwnProperty.call(child, s);
  out.childVal = child[s];
  out.bodyVal = typeof document.body[s];
  class FieldEl extends HTMLElement { [s] = "field"; }
  customElements.define("host-sym-field-" + tag, FieldEl);
  var fieldEl = document.createElement("host-sym-field-" + tag);
  out.field = fieldEl[s];
  class CtorEl extends HTMLElement { constructor() { super(); this[s] = "ctor"; } }
  customElements.define("host-sym-ctor-" + tag, CtorEl);
  var ctorEl = document.createElement("host-sym-ctor-" + tag);
  out.ctor = ctorEl[s];
  var globalSym = Symbol.for("ks.global." + tag);
  window[globalSym] = 61;
  out.windowWrite = window[globalSym];
  out.globalSeesWindow = globalThis[globalSym];
  globalThis[globalSym] = 62;
  out.globalWrite = globalThis[globalSym];
  out.windowSeesGlobal = window[globalSym];
  return out;
`;

const OPS_SOURCE = `(function () {
  function sloppy(s, tag) { ${OPS_BODY} }
  function strict(s, tag) { "use strict"; ${OPS_BODY} }
  var result = {
    sloppy: sloppy(Symbol.for("ks.sloppy-ops"), "sloppy"),
    strict: strict(Symbol.for("ks.strict-ops"), "strict")
  };
  return JSON.stringify(result);
})()`;

const EXPECTED_OPS = {
  read: 1,
  in: true,
  delete: true,
  afterDelete: false,
  defineRead: 2,
  desc: "2,true,true,true",
  symbols: true,
  ownKeys: true,
  reflectSet: "true:3:2",
  reflectAbsent: "true:4",
  assign: 5,
  add: 5,
  inc: 6,
  nullish: 7,
  nullishKeep: 2,
  call: "this:1",
  childOwn: true,
  childVal: 8,
  bodyVal: "undefined",
  field: "field",
  ctor: "ctor",
  windowWrite: 61,
  globalSeesWindow: 61,
  globalWrite: 62,
  windowSeesGlobal: 62,
};

test("symbol operations work on page objects in strict and sloppy code", async ({ page }) => {
  const result = (await runWind(page, OPS_SOURCE)) as {
    sloppy: Record<string, unknown>;
    strict: Record<string, unknown>;
  };
  expect(result.sloppy).toEqual(EXPECTED_OPS);
  expect(result.strict).toEqual(EXPECTED_OPS);
}, 60_000);

const FAILED_WRITES_BODY = `
  var out = {};
  function attempt(fn) {
    try { fn(); return "ok"; } catch (e) { return "throw:" + e.name; }
  }
  var frozen = Object.freeze({});
  out.frozenSloppy = attempt(function () { frozen[s] = 1; }) + ":" + String(frozen[s]);
  var strictFrozen = Object.freeze({});
  out.frozenStrict = attempt(function () { "use strict"; strictFrozen[s] = 1; }) + ":" + String(strictFrozen[s]);
  var accessor = document.createElement("div");
  Object.defineProperty(accessor, s, { get: function () { return 7; }, configurable: true });
  out.accessorSloppy = attempt(function () { accessor[s] = 1; }) + ":" + accessor[s];
  var strictAccessor = document.createElement("div");
  Object.defineProperty(strictAccessor, s, { get: function () { return 8; }, configurable: true });
  out.accessorStrict = attempt(function () { "use strict"; strictAccessor[s] = 1; }) + ":" + strictAccessor[s];
  var proxy = window.__v8.falseProxy();
  out.proxySloppy = attempt(function () { proxy[s] = 1; }) + ":" + String(proxy[s]);
  var strictProxy = window.__v8.falseProxy();
  out.proxyStrict = attempt(function () { "use strict"; strictProxy[s] = 1; }) + ":" + String(strictProxy[s]);
  return JSON.stringify(out);
`;

const FAILED_WRITES_SOURCE = `(function () {
  var s = Symbol("ks.failed-writes");
  ${FAILED_WRITES_BODY}
})()`;

test("failed symbol writes throw only in strict code", async ({ page }) => {
  expect(await runWind(page, FAILED_WRITES_SOURCE)).toEqual({
    frozenSloppy: "ok:undefined",
    frozenStrict: "throw:TypeError:undefined",
    accessorSloppy: "ok:7",
    accessorStrict: "throw:TypeError:8",
    proxySloppy: "ok:undefined",
    proxyStrict: "throw:TypeError:undefined",
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A V8 error a Wind callback rethrows must reach V8 as the same object, with its own properties.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SOURCE = `(function () {
  var out = {};
  var v8Error;
  try { document.createElement("div").appendChild(null); } catch (e) { v8Error = e; }
  var mark = Symbol("ks.callback-mark");
  Object.defineProperty(v8Error, mark, { value: 1 });
  var entryTypes = {};
  entryTypes[Symbol.iterator] = function () { throw v8Error; };
  try {
    new PerformanceObserver(function () {}).observe({ entryTypes: entryTypes });
  } catch (e) {
    out.same = e === v8Error;
    out.marked = mark in e;
    out.name = e && e.name;
    out.hasMessage = typeof (e && e.message) === "string" && e.message.length > 0;
  }
  var primitiveTypes = {};
  primitiveTypes[Symbol.iterator] = function () { throw "ks-primitive"; };
  try {
    new PerformanceObserver(function () {}).observe({ entryTypes: primitiveTypes });
  } catch (e) {
    out.primitive = typeof e + ":" + String(e);
  }
  var windError = new Error("ks-wind-error");
  var windTypes = {};
  windTypes[Symbol.iterator] = function () { throw windError; };
  try {
    new PerformanceObserver(function () {}).observe({ entryTypes: windTypes });
  } catch (e) {
    out.windError = e.name + ":" + e.message;
  }
  var sameMessage = new Error(v8Error.message);
  var sameTypes = {};
  sameTypes[Symbol.iterator] = function () { throw sameMessage; };
  try {
    new PerformanceObserver(function () {}).observe({ entryTypes: sameTypes });
  } catch (e) {
    out.sameMessage = e !== v8Error && e.name === "Error" && e.message === v8Error.message;
  }
  var primitiveSame = {};
  primitiveSame[Symbol.iterator] = function () { throw String(v8Error.message); };
  try {
    new PerformanceObserver(function () {}).observe({ entryTypes: primitiveSame });
  } catch (e) {
    out.primitiveSame = typeof e === "string" && e === v8Error.message;
  }
  return JSON.stringify(out);
})()`;

test("a Wind callback rethrows a V8 error as the same object", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>window.__out = window.eval(${JSON.stringify(SOURCE)});</script>`,
  );
  const raw = await page.evaluate("String(window.__out)");
  expect(JSON.parse(String(raw))).toEqual({
    same: true,
    marked: true,
    name: "TypeError",
    hasMessage: true,
    primitive: "string:ks-primitive",
    windError: "Error:ks-wind-error",
    sameMessage: true,
    primitiveSame: true,
  });
}, 60_000);

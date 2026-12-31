// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A method called without its object must not find it again: `const go = location.assign; go(url)`
// throws in browsers. Functions of the window, namespaces and static methods work that way.

import { expect, test } from "./harness";

const PROBE = `(() => {
  const out = {};
  const call = (name, object, key, ...args) => {
    const fn = object[key];
    try {
      fn(...args);
      out[name] = "ok";
    } catch (error) {
      out[name] = error instanceof TypeError ? "TypeError" : String(error);
    }
  };
  const root = document.documentElement;
  call("window.setTimeout", window, "setTimeout", () => {}, 0);
  call("window.addEventListener", window, "addEventListener", "test", () => {});
  call("window.getComputedStyle", window, "getComputedStyle", root);
  call("window.matchMedia", window, "matchMedia", "print");
  call("window.requestAnimationFrame", window, "requestAnimationFrame", () => {});
  call("window.atob", window, "atob", "YQ==");
  call("window.queueMicrotask", window, "queueMicrotask", () => {});
  call("console.log", console, "log", "bare call");
  call("URL.createObjectURL", URL, "createObjectURL", new Blob([""]));
  call("CSS.supports", CSS, "supports", "color", "red");
  call("AbortSignal.timeout", AbortSignal, "timeout", 1000);
  call("Response.json", Response, "json", {});
  call("location.assign", location, "assign", "#moved");
  call("location.toString", location, "toString");
  call("document.querySelector", document, "querySelector", "a");
  call("document.createElement", document, "createElement", "a");
  call("element.getAttribute", root, "getAttribute", "id");
  call("performance.now", performance, "now");
  call("headers.get", new Headers(), "get", "a");
  call("params.get", new URLSearchParams(), "get", "a");
  call("blob.slice", new Blob([""]), "slice");
  out.hash = location.hash;
  const heard = [];
  const listen = root.addEventListener;
  listen("bare", (event) => heard.push(event.currentTarget === window ? "window" : "other"));
  root.dispatchEvent(new Event("bare"));
  window.dispatchEvent(new Event("bare"));
  out.heard = heard.join();
  return out;
})()`;

test("a method called without its object does not find it again", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/events.html", { waitUntil: "domcontentloaded" });
  expect(await page.evaluate(PROBE)).toEqual({
    "window.setTimeout": "ok",
    "window.addEventListener": "ok",
    "window.getComputedStyle": "ok",
    "window.matchMedia": "ok",
    "window.requestAnimationFrame": "ok",
    "window.atob": "ok",
    "window.queueMicrotask": "ok",
    "console.log": "ok",
    "URL.createObjectURL": "ok",
    "CSS.supports": "ok",
    "AbortSignal.timeout": "ok",
    "Response.json": "ok",
    "location.assign": "TypeError",
    "location.toString": "TypeError",
    "document.querySelector": "TypeError",
    "document.createElement": "TypeError",
    "element.getAttribute": "TypeError",
    "performance.now": "TypeError",
    "headers.get": "TypeError",
    "params.get": "TypeError",
    "blob.slice": "TypeError",
    hash: "",
    heard: "window",
  });
}, 60_000);

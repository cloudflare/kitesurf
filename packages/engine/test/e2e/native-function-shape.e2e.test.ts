// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { waitForTitle } from "./waits";

test("engine functions stringify as native code under their own names", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    var F = Function.prototype.toString;
    function pageFn(a) { return a + 1; }
    async function pageAsync() { return pageAsync.name; }
    var d = Object.getOwnPropertyDescriptor(Node.prototype, "firstChild");
    document.title = JSON.stringify({
      timeout: F.call(setTimeout),
      timeoutName: setTimeout.name,
      rafViaWindow: F.call(window.requestAnimationFrame),
      createElement: F.call(document.createElement),
      getter: F.call(d.get),
      fn: [Function.name, F.call(Function)],
      toStringItself: F.call(F),
      page: F.call(pageFn),
      pageAsync: [pageAsync.name, F.call(pageAsync)],
      pageArrow: String(() => 1),
    });
  </script>`,
  );
  expect(JSON.parse(await page.title())).toEqual({
    timeout: "function setTimeout() { [native code] }",
    timeoutName: "setTimeout",
    rafViaWindow: "function requestAnimationFrame() { [native code] }",
    createElement: "function createElement() { [native code] }",
    getter: "function get firstChild() { [native code] }",
    fn: ["Function", "function Function() { [native code] }"],
    toStringItself: "function toString() { [native code] }",
    page: "function pageFn(a) { return a + 1; }",
    pageAsync: ["pageAsync", "async function pageAsync() { return pageAsync.name; }"],
    pageArrow: "() => 1",
  });
}, 60_000);

test("every interface attribute accessor has distinct function objects", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    var seenPrototypes = new WeakSet([Function.prototype]);
    var seenFunctions = new WeakMap();
    var duplicates = [];
    function check(fn, label) {
      if (seenFunctions.has(fn)) duplicates.push(label + " == " + seenFunctions.get(fn));
      else seenFunctions.set(fn, label);
    }
    for (var windowKey of Object.getOwnPropertyNames(window)) {
      var windowValue = window[windowKey];
      if (typeof windowValue !== "function") continue;
      var prototype = windowValue.prototype;
      if (!prototype || seenPrototypes.has(prototype)) continue;
      seenPrototypes.add(prototype);
      for (var key of Object.getOwnPropertyNames(prototype)) {
        var desc = Object.getOwnPropertyDescriptor(prototype, key);
        if (desc.get) check(desc.get, windowKey + "." + key + ".get");
        if (desc.set) check(desc.set, windowKey + "." + key + ".set");
      }
    }
    document.title = JSON.stringify(duplicates);
  </script>`,
  );
  expect(JSON.parse(await page.title())).toEqual([]);
}, 60_000);

test("WebIDL prototypes, patched globals, and ES intrinsics stringify as native code", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    var F = Function.prototype.toString;
    var target = Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, "target");
    var onclick = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "onclick");
    var fillStyle = Object.getOwnPropertyDescriptor(CanvasRenderingContext2D.prototype, "fillStyle");
    var blobType = Object.getOwnPropertyDescriptor(Blob.prototype, "type");
    var div = document.createElement("div");
    document.title = JSON.stringify({
      elGetAttr: F.call(Element.prototype.getAttribute),
      htmlClick: F.call(HTMLElement.prototype.click),
      htmlCtor: F.call(HTMLElement.prototype.constructor),
      divProtoCtor: F.call(Object.getPrototypeOf(div).constructor),
      targetGet: F.call(target.get),
      targetSet: F.call(target.set),
      onclickGet: F.call(onclick.get),
      onclickSet: F.call(onclick.set),
      canvasFillRect: F.call(CanvasRenderingContext2D.prototype.fillRect),
      canvasFillStyleGet: F.call(fillStyle.get),
      canvasFillStyleSet: F.call(fillStyle.set),
      blobTypeGet: F.call(blobType.get),
      docBodyGet: F.call(Object.getOwnPropertyDescriptor(Document.prototype, "body").get),
    });
  </script>`,
  );
  expect(JSON.parse(await page.title())).toEqual({
    elGetAttr: "function getAttribute() { [native code] }",
    htmlClick: "function click() { [native code] }",
    htmlCtor: "function HTMLElement() { [native code] }",
    divProtoCtor: "function HTMLDivElement() { [native code] }",
    targetGet: "function get target() { [native code] }",
    targetSet: "function set target() { [native code] }",
    onclickGet: "function get onclick() { [native code] }",
    onclickSet: "function set onclick() { [native code] }",
    canvasFillRect: "function fillRect() { [native code] }",
    canvasFillStyleGet: "function get fillStyle() { [native code] }",
    canvasFillStyleSet: "function set fillStyle() { [native code] }",
    blobTypeGet: "function get type() { [native code] }",
    docBodyGet: "function get body() { [native code] }",
  });
}, 60_000);

test("a Blob worker built from a function's source runs", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    function workerMain() { onmessage = (e) => postMessage(e.data * 2); }
    const src = "(" + workerMain.toString() + ")();";
    const w = new Worker(URL.createObjectURL(new Blob([src], { type: "text/javascript" })));
    w.onmessage = (e) => { document.title = String(e.data); };
    w.postMessage(21);
  </script>`,
  );
  expect(await waitForTitle(page, "42", { timeout: 20_000 })).toBe("42");
}, 60_000);

test("DOM operations and setters are methods, not constructors", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title><script>
    var F = Function.prototype.toString;
    function shape(fn) {
      var constructible = true;
      try { Reflect.construct(Object, [], fn); } catch (e) { constructible = false; }
      return [fn.name, fn.length, Object.hasOwn(fn, "prototype"), constructible, F.call(fn)];
    }
    function setter(name) {
      for (var p = HTMLElement.prototype; p; p = Object.getPrototypeOf(p)) {
        var d = Object.getOwnPropertyDescriptor(p, name);
        if (d) return d.set;
      }
    }
    document.title = JSON.stringify([
      shape(Node.prototype.appendChild),
      shape(Element.prototype.replaceWith),
      shape(CharacterData.prototype.replaceWith),
      shape(Document.prototype.adoptNode),
      shape(setter("textContent")),
      shape(setter("innerText")),
    ]);
  </script>`,
  );
  const method = (name: string, length: number) => [
    name,
    length,
    false,
    false,
    `function ${name}() { [native code] }`,
  ];
  expect(JSON.parse(await page.title())).toEqual([
    method("appendChild", 1),
    method("replaceWith", 0),
    method("replaceWith", 0),
    method("adoptNode", 1),
    method("set textContent", 1),
    method("set innerText", 1),
  ]);
}, 60_000);

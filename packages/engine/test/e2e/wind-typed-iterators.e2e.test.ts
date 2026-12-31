// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Iterators over V8-backed typed arrays must be Wind's own, so page code cannot reach V8's
// Array Iterator prototype.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a V8-backed typed array iterator uses the page Array Iterator prototype", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const arrayIteratorProto = Object.getPrototypeOf([].values());
    const bytes = new TextEncoder().encode("abc");
    return {
      values: Object.getPrototypeOf(bytes.values()) === arrayIteratorProto,
      keys: Object.getPrototypeOf(bytes.keys()) === arrayIteratorProto,
      entries: Object.getPrototypeOf(bytes.entries()) === arrayIteratorProto,
    };
  })()`);
  expect(out).toEqual({ values: true, keys: true, entries: true });
}, 60_000);

test("iterators over a V8-backed typed array read its length and elements", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(() => {
    const bytes = new TextEncoder().encode("abc");
    const loop = [];
    for (const value of bytes) loop.push(value);
    const detached = new TextEncoder().encode("ab");
    detached.buffer.transfer();
    const detachedErrors = {};
    for (const name of ["keys", "values", "entries"]) {
      try {
        detached[name]();
        detachedErrors[name] = "none";
      } catch (error) {
        detachedErrors[name] = error.constructor.name;
      }
    }
    let spreadDetached = "none";
    try {
      [...detached];
    } catch (error) {
      spreadDetached = error.constructor.name;
    }
    const source = new ArrayBuffer(8, { maxByteLength: 16 });
    const buffer = structuredClone(source, { transfer: [source] });
    const view = new Uint8Array(buffer, 4, 4);
    buffer.resize(2);
    let resized = "none";
    try {
      view.values();
    } catch (error) {
      resized = error.constructor.name;
    }
    return {
      keys: Array.from(bytes.keys()),
      values: Array.from(bytes.values()),
      entries: Array.from(bytes.entries()),
      from: Array.from(bytes),
      loop,
      spread: [...bytes],
      detachedErrors,
      spreadDetached,
      resized,
    };
  })()`);
  expect(out).toEqual({
    keys: [0, 1, 2],
    values: [97, 98, 99],
    entries: [
      [0, 97],
      [1, 98],
      [2, 99],
    ],
    from: [97, 98, 99],
    loop: [97, 98, 99],
    spread: [97, 98, 99],
    detachedErrors: { keys: "TypeError", values: "TypeError", entries: "TypeError" },
    spreadDetached: "TypeError",
    resized: "TypeError",
  });
}, 60_000);

test("replacing next on that prototype does not change V8 array iteration in the engine", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><body><main><p id="old">old</p></main></body>`);
  const out = await page.evaluate(`(() => {
    const proto = Object.getPrototypeOf(new TextEncoder().encode("a").values());
    const original = proto.next;
    let calls = 0;
    proto.next = function () {
      calls++;
      return { done: true, value: undefined };
    };
    let replaced = false;
    try {
      const main = document.querySelector("main");
      const span = document.createElement("span");
      span.id = "fresh";
      main.replaceChildren(span);
      replaced = document.querySelector("#fresh") === span && document.querySelector("#old") === null;
    } finally {
      proto.next = original;
    }
    return { replaced, calls };
  })()`);
  expect(out).toEqual({ replaced: true, calls: 0 });
}, 60_000);

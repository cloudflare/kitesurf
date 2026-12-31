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

test("destructuring and iteration forms read real elements from V8-backed typed arrays", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body></body>");
  const out = await page.evaluate(`(async () => {
    const extBuf = async (typed) =>
      await new Blob([
        new Uint8Array(typed.buffer, typed.byteOffset, typed.byteLength),
      ]).arrayBuffer();
    const norm = (value) =>
      value === undefined ? "undefined" : typeof value === "bigint" ? \`\${value}n\` : value;
    const normList = (list) => list.map(norm);
    const normEntries = (list) => list.map(([key, value]) => [key, norm(value)]);
    const run = (fn) => {
      try {
        return fn();
      } catch (error) {
        return "THROW " + error.constructor.name;
      }
    };
    const collect = (...args) => normList(args);
    const check = (view) => ({
      destructure: run(() => {
        const [a, b, c] = view;
        return normList([a, b, c]);
      }),
      values: run(() => normList(Object.values(view))),
      entries: run(() => normEntries(Object.entries(view))),
      spreadCall: run(() => collect(...view)),
      spreadArray: run(() => normList([...view])),
      concat: run(() => {
        const joined = [].concat(view);
        return { len: joined.length, same: joined[0] === view };
      }),
      apply: run(() => collect.apply(null, view)),
      sliceCall: run(() => normList(Array.prototype.slice.call(view))),
      fromMapper: run(() => normList(Array.from(view, (x) => x))),
      fromPlain: run(() => normList(Array.from(view))),
    });
    const encoded = new TextEncoder().encode("abc");
    const u8 = new Uint8Array(await extBuf(new Uint8Array([1, 2, 3, 4])));
    const i32 = new Int32Array(await extBuf(new Int32Array([1, -2, 300000])));
    const f64 = new Float64Array(await extBuf(new Float64Array([1.5, -0.25, 3])));
    const big = new BigInt64Array(await extBuf(new BigInt64Array([1n, -2n, 3000000000n])));
    const offsetU8 = new Uint8Array(await extBuf(new Uint8Array([0, 1, 2, 3, 4])), 1, 3);
    const offsetI32 = new Int32Array(await extBuf(new Int32Array([99, 1, -2, 4])), 4, 2);
    const shortU8 = new Uint8Array(await extBuf(new Uint8Array([7, 8])));
    const shortI32 = new Int32Array(await extBuf(new Int32Array([7, 8])));
    const detached = new TextEncoder().encode("ab");
    detached.buffer.transfer();
    return {
      encoded: check(encoded),
      u8: check(u8),
      i32: check(i32),
      f64: check(f64),
      big: check(big),
      offsetU8: check(offsetU8),
      offsetI32: check(offsetI32),
      shortU8: check(shortU8),
      shortI32: check(shortI32),
      detached: check(detached),
    };
  })()`);
  const sameRow = (elems: unknown[], destructure = elems.slice(0, 3)) => ({
    destructure,
    values: elems,
    entries: elems.map((value, index) => [String(index), value]),
    spreadCall: elems,
    spreadArray: elems,
    concat: { len: 1, same: true },
    apply: elems,
    sliceCall: elems,
    fromMapper: elems,
    fromPlain: elems,
  });
  expect(out).toEqual({
    encoded: sameRow([97, 98, 99]),
    u8: sameRow([1, 2, 3, 4], [1, 2, 3]),
    i32: sameRow([1, -2, 300000]),
    f64: sameRow([1.5, -0.25, 3]),
    big: sameRow(["1n", "-2n", "3000000000n"]),
    offsetU8: sameRow([1, 2, 3]),
    offsetI32: sameRow([1, -2], [1, -2, "undefined"]),
    shortU8: sameRow([7, 8], [7, 8, "undefined"]),
    shortI32: sameRow([7, 8], [7, 8, "undefined"]),
    detached: {
      destructure: "THROW TypeError",
      values: [],
      entries: [],
      spreadCall: "THROW TypeError",
      spreadArray: "THROW TypeError",
      concat: { len: 1, same: true },
      apply: [],
      sliceCall: [],
      fromMapper: "THROW TypeError",
      fromPlain: "THROW TypeError",
    },
  });
}, 60_000);

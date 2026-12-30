// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Binary data crosses the bridge with stable identity, bounded byte windows, and captured
// V8 built-ins that survive page tampering.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

async function evalWind(page: Page, source: string): Promise<unknown> {
  const text = await page.evaluate(`JSON.stringify(${source})`);
  if (typeof text !== "string") throw new Error(`Wind result was ${String(text)}`);
  return JSON.parse(text);
}

async function compareWithV8(page: Page, source: string, setup = ""): Promise<unknown> {
  const html = `<!doctype html><script>${setup}
    window.__binaryV8Expected = JSON.stringify((0, eval)(${JSON.stringify(source)}));
  </script>`;
  await setContent(page, html);
  const wind = await evalWind(page, source);
  const expectedText = await page.evaluate("window.__binaryV8Expected");
  if (typeof expectedText !== "string") throw new Error("missing V8 expected value");
  expect(wind).toEqual(JSON.parse(expectedText));
  return wind;
}

test("crypto.getRandomValues keeps typed array identity and fills bytes", async ({ page }) => {
  const source = `(() => {
    const a = new Uint8Array(32);
    const result = crypto.getRandomValues(a);
    let nonzero = false;
    for (let i = 0; i < a.length; i++) if (a[i] !== 0) nonzero = true;
    return [result === a, result instanceof Uint8Array, nonzero, a.length];
  })()`;
  expect(await compareWithV8(page, source)).toEqual([true, true, true, 32]);
});

test("TextEncoder and TextDecoder round-trip bytes with Wind arrays", async ({ page }) => {
  const source = `(() => {
    const encoded = new TextEncoder().encode("hé");
    const decoded = new TextDecoder().decode(new Uint8Array([104, 195, 169]));
    return [Array.from(encoded), encoded instanceof Uint8Array, decoded];
  })()`;
  expect(await compareWithV8(page, source)).toEqual([[104, 195, 169], true, "hé"]);
});

test("typed arrays keep identity and changes across Wind and V8", async ({ page }) => {
  const setup = `
    window.__holder = { bytes: null };
    window.__v8Mutate = function () {
      window.__holder.bytes[1] = 20;
      return window.__holder.bytes[0] + "," + window.__holder.bytes[1];
    };
    window.__v8WriteNew = function () {
      window.__holder.bytes = new Uint8Array([7, 8]);
    };
    window.__v8Read = function () {
      const bytes = window.__holder.bytes;
      return [bytes[0], bytes[1], bytes[2]].join(",");
    };
  `;
  const source = `(() => {
    const a = new Uint8Array([1, 2, 3]);
    window.__holder.bytes = a;
    const afterV8Mutate = window.__v8Mutate();
    const windSeesMutate = [a[0], a[1], a[2]].join(",");
    window.__v8WriteNew();
    const next = window.__holder.bytes;
    const windSeesNew = [next[0], next[1]].join(",");
    const b = new Uint8Array([4, 5, 6]);
    window.__holder.bytes = b;
    b[0] = 9;
    const v8ReadsWindChange = window.__v8Read();
    return [afterV8Mutate, windSeesMutate, windSeesNew, v8ReadsWindChange];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual(["1,20", "1,20,3", "7,8", "9,5,6"]);
});

test("views on one buffer keep one buffer identity in Wind and V8", async ({ page }) => {
  const setup = `
    window.__sharedBuf = new ArrayBuffer(8);
    window.__makeV8View = function () { return new Uint8Array(window.__sharedBuf); };
    window.__v8Same = function (a, b) { return a.buffer === b.buffer; };
  `;
  const source = `(() => {
    const v1 = window.__makeV8View();
    const v2 = window.__makeV8View();
    const c = new Uint8Array(v1.buffer);
    const d = new Uint8Array(v2.buffer);
    const windBuffer = new ArrayBuffer(8);
    const w1 = new Uint8Array(windBuffer);
    const w2 = new Uint8Array(windBuffer);
    return [
      v1.buffer === v2.buffer,
      v1.buffer === c.buffer,
      c.buffer === d.buffer,
      window.__v8Same(v1, v2),
      w1.buffer === w2.buffer,
      window.__v8Same(w1, w2),
    ];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([true, true, true, true, true, true]);
});

test("tampered byteLength and prototype set do not affect Wind buffer operations", async ({
  page,
}) => {
  const clean = `(() => {
    const a = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const b = a.buffer;
    a.set(new Uint8Array([11, 12]), 1);
    const view = new DataView(b);
    return JSON.stringify([a.length, a.byteLength, a[0], a[1], a[2], a[7], view.getUint8(1)]);
  })()`;
  const setup = `
    window.__binaryV8Expected = (0, eval)(${JSON.stringify(clean)});
    window.__tamperedBuffer = new ArrayBuffer(8);
    window.__tamperedArray = new Uint8Array(window.__tamperedBuffer);
    window.__tamperedArray.set([1, 2, 3, 4, 5, 6, 7, 8]);
    Object.defineProperty(window.__tamperedArray, "byteLength", { value: 1e9, configurable: true });
    Object.defineProperty(window.__tamperedBuffer, "byteLength", { value: 1e9, configurable: true });
    Uint8Array.prototype.set = function () { throw new Error("tampered set"); };
  `;
  await setContent(page, `<!doctype html><script>${setup}</script>`);
  const windSource = `(() => {
    const a = window.__tamperedArray;
    const b = a.buffer;
    a.set(new Uint8Array([11, 12]), 1);
    const view = new DataView(b);
    return JSON.stringify([a.length, a.byteLength, a[0], a[1], a[2], a[7], view.getUint8(1)]);
  })()`;
  const wind = await page.evaluate(windSource);
  const expected = await page.evaluate("window.__binaryV8Expected");
  expect(JSON.parse(String(wind))).toEqual(JSON.parse(String(expected)));
});

test("WebAssembly.Memory.grow detaches old views and exposes the new buffer", async ({ page }) => {
  const setup = `window.__makeMemory = function (initial) {
    return new WebAssembly.Memory({ initial });
  };`;
  const source = `(() => {
    const memory = window.__makeMemory(1);
    const before = memory.buffer;
    const oldView = new Uint32Array(before);
    const heap = new Uint32Array(memory.buffer);
    heap[0] = 11;
    const read = new Uint32Array(memory.buffer)[0];
    heap[1] = 22;
    const read2 = new Uint32Array(memory.buffer)[1];
    const beforeLength = before.byteLength;
    memory.grow(1);
    const after = memory.buffer;
    const newView = new Uint32Array(after);
    return [
      beforeLength,
      oldView.length,
      before.byteLength,
      after.byteLength,
      newView.length,
      read,
      read2,
      newView[0],
      newView[1],
    ];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    65536, 0, 0, 131072, 32768, 11, 22, 11, 22,
  ]);
});

test("ArrayBuffer resize updates a length-tracking view and keeps bytes", async ({ page }) => {
  const setup = `window.__makeResizable = function () {
    const rb = new ArrayBuffer(8, { maxByteLength: 16 });
    return { rb, rv: new Uint8Array(rb) };
  };`;
  const source = `(() => {
    const { rb, rv } = window.__makeResizable();
    const out = [rv.length, rb.byteLength, rv.byteOffset];
    rb.resize(12);
    out.push(rv.length, rb.byteLength, rv.byteOffset);
    rv[1] = 7;
    rv[10] = 8;
    rb.resize(4);
    out.push(rv.length, rv.byteLength, rb.byteLength, rv[1] === undefined, rv[10] === undefined);
    rb.resize(16);
    out.push(rv.length, rv.byteLength, rv.byteOffset);
    rv[0] = 5;
    return out.concat([rv[0], rb.byteLength]);
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    8,
    8,
    0,
    12,
    12,
    0,
    4,
    4,
    4,
    false,
    true,
    16,
    16,
    0,
    5,
    16,
  ]);
});

test("structuredClone transfer leaves the source buffer detached", async ({ page }) => {
  const setup = `window.__transferClone = function (b) {
    return structuredClone(b, { transfer: [b] });
  };`;
  const source = `(() => {
    const b = new ArrayBuffer(8);
    const v = new Uint8Array(b);
    v[0] = 7;
    const clone = window.__transferClone(b);
    const cv = new Uint8Array(clone);
    return [b.byteLength, b.detached, v.length, clone.byteLength, cv[0]];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([0, true, 0, 8, 7]);
});

test("external array methods match V8 results", async ({ page }) => {
  const setup = `
    window.__makeExternalData = function () { return new Uint8Array([5, 3, 1, 4, 2, 6]); };
  `;
  const source = `(() => {
    const a = window.__makeExternalData();
    const sub = a.subarray(1, 4);
    const sliced = a.slice(1, 4);
    a.set(new Uint8Array([9, 8]), 0);
    a.fill(7, 2, 4);
    a.copyWithin(4, 0, 2);
    const sorted = a.slice().sort();
    const reversed = a.slice().reverse();
    return [
      sub.join(","),
      sliced.join(","),
      a.join(","),
      sorted.join(","),
      reversed.join(","),
      a.indexOf(7),
      a.includes(8),
      a.at(2),
      a.lastIndexOf(7),
    ];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    "8,7,7",
    "3,1,4",
    "9,8,7,7,9,8",
    "7,7,8,8,9,9",
    "8,9,7,7,8,9",
    2,
    true,
    7,
    3,
  ]);
});

test("external Uint32Array methods and DataView scalar writes match V8", async ({ page }) => {
  const setup = `
    window.__makeExternalU32 = function () {
      const buffer = new ArrayBuffer(4096);
      return { buffer, view: new Uint32Array(buffer) };
    };
    window.__readU32 = function (buffer, index) {
      return new Uint32Array(buffer)[index];
    };
  `;
  const source = `(() => {
    const { buffer, view } = window.__makeExternalU32();
    view.set([1, 2, 3], 4);
    view.fill(7, 8, 10);
    view.copyWithin(12, 8, 10);
    new DataView(buffer).setUint32(64, 0x11223344, true);
    const second = new Uint32Array(buffer);
    return [
      view[4],
      view[5],
      view[6],
      view[8],
      view[9],
      view[12],
      view[13],
      second[16],
      window.__readU32(buffer, 16),
      view.buffer === second.buffer,
      new DataView(buffer).getUint32(64, true),
    ];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    1,
    2,
    3,
    7,
    7,
    7,
    7,
    287454020,
    287454020,
    true,
    287454020,
  ]);
});

test("external typed array callbacks and iterators match V8", async ({ page }) => {
  const setup = `
    window.__makeExternalBytes = function () {
      return new Uint8Array([5, 3, 1, 4, 2]);
    };
  `;
  const source = `(() => {
    const a = window.__makeExternalBytes();
    const mapped = a.map((v, i) => v * 2 + i);
    const filtered = a.filter((v) => v > 2);
    const reduced = a.reduce((sum, v) => sum + v, 0);
    const reducedRight = a.reduceRight((acc, v) => acc + String(v), "");
    let seen = "";
    a.forEach((v, i) => { seen += v + ":" + i + " "; });
    return [
      mapped.join(","),
      filtered.join(","),
      reduced,
      reducedRight,
      seen.trim(),
      a.every((v) => v > 0),
      a.some((v) => v === 4),
      a.find((v) => v > 3),
      a.findIndex((v) => v === 1),
      a.findLast((v) => v < 4),
      a.findLastIndex((v) => v < 4),
      a.slice().sort((x, y) => y - x).join(","),
      a.at(-1),
      a.toSorted((x, y) => x - y).join(","),
      a.toReversed().join(","),
      a.with(0, 9).join(","),
      Array.from(a.keys()).join(","),
      Array.from(a.values()).join(","),
      Array.from(a.entries()).map((e) => e[0] + ":" + e[1]).join(","),
      a.join("-"),
      a.toLocaleString(),
      a.includes(4),
      a.lastIndexOf(4),
    ];
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    "10,7,4,11,8",
    "5,3,4",
    15,
    "24135",
    "5:0 3:1 1:2 4:3 2:4",
    true,
    true,
    5,
    2,
    2,
    4,
    "5,4,3,2,1",
    2,
    "1,2,3,4,5",
    "2,4,1,3,5",
    "9,3,1,4,2",
    "0,1,2,3,4",
    "5,3,1,4,2",
    "0:5,1:3,2:1,3:4,4:2",
    "5-3-1-4-2",
    "5,3,1,4,2",
    true,
    3,
  ]);
});

test("external resizable views and transfer update immediately", async ({ page }) => {
  const setup = `
    window.__makeResizablePair = function () {
      const buffer = new ArrayBuffer(8, { maxByteLength: 16 });
      const view = new Uint8Array(buffer);
      view[0] = 3;
      return { buffer, view };
    };
    window.__makePlainBuffer = function () {
      return new ArrayBuffer(8);
    };
  `;
  const source = `(() => {
    const { buffer, view } = window.__makeResizablePair();
    const out = [];
    buffer.resize(12);
    view[10] = 8;
    out.push(buffer.byteLength, view.length, view[10], new Uint8Array(buffer)[10]);
    const second = new Uint8Array(buffer);
    second.set([4, 5], 1);
    buffer.resize(16);
    second.set([6, 7], 13);
    out.push(second.length, second[1], second[13], new Uint8Array(buffer)[13]);
    buffer.resize(8);
    const sub = view.subarray(0, 4);
    out.push(view.length, view[2], sub.length);
    buffer.resize(12);
    const fillView = new Uint8Array(buffer);
    fillView.fill(9, 0, 2);
    out.push(fillView[0], fillView[11]);
    const b2 = window.__makePlainBuffer();
    const v2 = new Uint8Array(b2);
    v2[0] = 5;
    const t2 = b2.transfer(4);
    out.push(b2.byteLength, v2.length, new Uint8Array(t2).length, new Uint8Array(t2)[0]);
    const b3 = window.__makePlainBuffer();
    const v3 = new Uint8Array(b3);
    v3[0] = 5;
    const t3 = b3.transfer();
    v3[1] = 7;
    out.push(v3.length, t3.byteLength);
    return out;
  })()`;
  expect(await compareWithV8(page, source, setup)).toEqual([
    12, 12, 8, 8, 16, 4, 6, 6, 8, 5, 4, 9, 0, 0, 0, 4, 5, 0, 8,
  ]);
});

test("negative control: internal buffers resize, transfer and methods still work", async ({
  page,
}) => {
  const source = `(() => {
    const rb = new ArrayBuffer(8, { maxByteLength: 16 });
    const rv = new Uint8Array(rb);
    rv[0] = 3;
    rb.resize(12);
    rv[10] = 8;
    rb.resize(4);
    const out = [rv.length, rv.byteLength, rv[10] === undefined];
    rb.resize(16);
    out.push(rv.length, rv[0]);
    const moved = rb.transfer(8);
    out.push(rb.byteLength, rb.detached, rv.length, moved.byteLength, new Uint8Array(moved)[0]);
    const typed = new Uint8Array([5, 3, 1, 4, 2]);
    typed.set([9, 8], 0);
    typed.fill(7, 2, 4);
    typed.copyWithin(4, 0, 2);
    out.push(typed.join(","), typed.slice(1, 3).join(","), typed.subarray(0, 2).join(","));
    return out;
  })()`;
  expect(await compareWithV8(page, source)).toEqual([
    4,
    4,
    true,
    16,
    3,
    0,
    true,
    0,
    8,
    3,
    "9,8,7,7,9",
    "8,7",
    "9,8",
  ]);
});

test("buffers and ordinary objects from V8 keep their kind", async ({ page }) => {
  await setContent(
    page,
    `<div id="box" style="color: red"></div><script>
      window.sub = new (class Sub extends ArrayBuffer {})(4);
      window.plain = { byteLength: 3 };
      window.fake = Object.create(ArrayBuffer.prototype);
      window.looped = new Proxy({}, {
        getPrototypeOf() { return window.protoFromWind ? window.protoFromWind() : null; },
      });
    </script>`,
    { waitUntil: "load" },
  );
  const result = await page.evaluate(
    `JSON.stringify((0, eval)(${JSON.stringify(`(() => {
    let calls = 0;
    window.protoFromWind = () => { calls++; return Object.prototype; };
    const kinds = [];
    for (let i = 0; i < 3; i++) {
      const color = document.getElementById("box").style.color;
      kinds.push([
        color, new Uint8Array(window.sub).length, window.plain.byteLength,
        typeof window.fake, typeof window.looped,
      ].join());
    }
    let fakeError = "";
    try { void window.fake.byteLength; } catch (e) { fakeError = e.name; }
    return [new Set(kinds).size, kinds[0], fakeError, calls > 0];
  })()`)}))`,
  );
  expect(JSON.parse(String(result))).toEqual([1, "red,4,3,object,object", "TypeError", true]);
});

test("structuredClone copies the built-in objects of a script in Wind", async ({ page }) => {
  const source = `(() => {
    const refuses = (value) => {
      try { structuredClone(value); return "no error"; } catch (e) { return e.name; }
    };
    const shared = { n: 1 };
    const loop = new Map([[1, 2], [shared, new Set(["a", shared])]]);
    loop.set("self", loop);
    const map = structuredClone({ m: loop }).m;
    const key = [...map.keys()][1];
    const re = structuredClone([/a+/gi])[0];
    const error = structuredClone(new RangeError("far", { cause: new Map([[1, 2]]) }));
    return [
      map instanceof Map, map !== loop, map.size, map.get(1), map.get("self") === map,
      key !== shared, key.n, map.get(key).has("a"), map.get(key).has(key),
      re instanceof RegExp, String(re), re.lastIndex,
      error instanceof RangeError, error.message, error.cause.get(1),
      Object.keys(structuredClone(new (class A { x = 1 })())).join(),
      refuses(new WeakMap()), refuses(new Map([[1, () => 1]])),
    ];
  })()`;
  const result = await compareWithV8(page, source);
  expect(result).toHaveLength(18);
});

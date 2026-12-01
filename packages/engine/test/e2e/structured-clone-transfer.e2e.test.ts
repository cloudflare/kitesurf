// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// structuredClone's options dictionary and transfer list cross the boa bridge as proxies, which
// the native clone rejects as "not of type 'Array'". The wrapper materializes the value and the
// options into V8 values first. A page's own buffer source must also stay a buffer instead of
// collapsing to a plain object during that materialization.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

// Plain ES2015 so boa parses it unchanged: no optional chaining, no class, no spread.
const PROBE = `(function () {
  function bytesOf(view) {
    var out = [];
    for (var i = 0; i < view.length; i++) out.push(view[i]);
    return out;
  }
  function thrown(fn) {
    try {
      fn();
      return null;
    } catch (error) {
      return error && error.name ? error.name : String(error);
    }
  }
  // A V8 ArrayBuffer reaches boa as a proxy without the internal slot its Uint8Array constructor
  // reads, so the byte view is only meaningful in V8; byteLength crosses the bridge.
  function bytesIfViewable(buffer) {
    var view = new Uint8Array(buffer);
    return view.length === buffer.byteLength ? bytesOf(view) : null;
  }
  var buffer = new ArrayBuffer(4);
  new Uint8Array(buffer).set([1, 2, 3, 4]);
  var clone = structuredClone(buffer, { transfer: [buffer] });
  var sourceLength = buffer.byteLength;

  var inheritedBuffer = new ArrayBuffer(2);
  new Uint8Array(inheritedBuffer).set([7, 8]);
  var inheritedOptions = Object.create({ transfer: [inheritedBuffer] });
  var inheritedClone = structuredClone(inheritedBuffer, inheritedOptions);

  var setBuffer = new ArrayBuffer(1);
  new Uint8Array(setBuffer)[0] = 9;
  var setClone = structuredClone(setBuffer, { transfer: new Set([setBuffer]) });

  var geometry = new ArrayBuffer(8);
  new Uint8Array(geometry).set([0, 1, 2, 3, 4, 5, 6, 7]);
  var subview = new Uint8Array(geometry, 2, 3);
  var clonedSubview = structuredClone(subview);
  var pair = structuredClone({ buf: geometry, view: subview });
  var dataView = new DataView(geometry, 4, 2);
  var clonedDataView = structuredClone(dataView);
  var duplicateBuffer = new ArrayBuffer(2);
  var duplicate = thrown(function () {
    structuredClone(duplicateBuffer, { transfer: [duplicateBuffer, duplicateBuffer] });
  });

  return {
    cloneBytes: bytesIfViewable(clone),
    cloneLength: clone.byteLength,
    sourceLength: sourceLength,
    inheritedBytes: bytesIfViewable(inheritedClone),
    inheritedLength: inheritedClone.byteLength,
    setBytes: bytesIfViewable(setClone),
    setLength: setClone.byteLength,
    viewOffset: clonedSubview.byteOffset,
    viewLength: clonedSubview.byteLength,
    viewBytes: Array.prototype.slice.call(clonedSubview),
    pairShares: pair.view.buffer === pair.buf,
    dataViewOffset: clonedDataView.byteOffset,
    duplicate: duplicate,
    duplicateSourceLength: duplicateBuffer.byteLength,
    nullOptions: structuredClone(1, null),
    badOptions: thrown(function () { structuredClone(1, 42); }),
  };
})()`;

const GEOMETRY_EXPECTED = {
  viewOffset: 2,
  viewLength: 3,
  viewBytes: [2, 3, 4],
  pairShares: true,
  dataViewOffset: 4,
  duplicate: "DataCloneError",
  duplicateSourceLength: 0,
};

const V8_EXPECTED = {
  cloneBytes: [1, 2, 3, 4],
  cloneLength: 4,
  sourceLength: 0,
  inheritedBytes: [7, 8],
  inheritedLength: 2,
  setBytes: [9],
  setLength: 1,
  ...GEOMETRY_EXPECTED,
  nullOptions: 1,
  badOptions: "TypeError",
};

// A V8 buffer reaches boa as a proxy, so the byte view stays null; length and geometry cross.
const BOA_EXPECTED = {
  cloneBytes: null,
  cloneLength: 4,
  sourceLength: 0,
  inheritedBytes: null,
  inheritedLength: 2,
  setBytes: null,
  setLength: 1,
  ...GEOMETRY_EXPECTED,
  nullOptions: 1,
  badOptions: "TypeError",
};

test("transfer options work for inline scripts (V8)", async ({ page, cdpSession }) => {
  const html = `<!doctype html><script>globalThis.__scReport = JSON.stringify(${PROBE});</script>`;
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__scReport")).toEqual(V8_EXPECTED);
}, 120_000);

test("transfer options work for page.evaluate (boa)", async ({ page }) => {
  await setContent(page, "<!doctype html><title>structured clone transfer</title>");
  expect(await page.evaluate(PROBE)).toEqual(BOA_EXPECTED);
}, 120_000);

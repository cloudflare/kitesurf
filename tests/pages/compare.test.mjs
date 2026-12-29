// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import test from "node:test";
import zlib from "node:zlib";
import { comparePair, judgePage, LIMITS } from "./compare.mjs";
import { decodePng } from "./lib/png.mjs";

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c ^= buf[i];
    for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
  }
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}

function encodePng(w, h, bpp, fill) {
  const stride = w * bpp;
  const raw = Buffer.alloc(h * (stride + 1));
  for (let y = 0; y < h; y++) {
    const row = y * (stride + 1);
    for (let x = 0; x < w; x++) {
      const px = fill(x, y);
      for (let c = 0; c < bpp; c++) raw[row + 1 + x * bpp + c] = px[c] ?? 255;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;
  ihdr[9] = bpp === 4 ? 6 : 2;
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(raw)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

const solid = (w, h, rgb, bpp = 3) => encodePng(w, h, bpp, () => rgb);
const el = (depth, tag, id, display, visibility, x, y, w, h) => [
  "e",
  depth,
  tag,
  id,
  display,
  visibility,
  x,
  y,
  w,
  h,
];
const txt = (depth, text, lineCount, x, y, w, h) => ["t", depth, text, lineCount, x, y, w, h];
const cloneNodes = (nodes) => nodes.map((node) => [...node]);
const run = (nodes, png, ok = true) => ({ ok, error: ok ? null : "failed", nodes, png });

const baseNodes = [
  el(0, "html", "", "block", "visible", 0, 0, 1280, 720),
  el(1, "body", "", "block", "visible", 0, 0, 1280, 720),
  el(2, "div", "main", "block", "visible", 0, 0, 100, 50),
  txt(3, "hello", 1, 0, 0, 40, 16),
];
const basePng = solid(40, 40, [255, 255, 255]);

test("the cause is the innermost box that resized, not the ancestors it stretched", () => {
  const taller = cloneNodes(baseNodes);
  taller[1][9] = 740;
  taller[2][9] = 70;
  taller.push(el(2, "footer", "", "block", "visible", 0, 90, 1280, 40));
  const short = [...cloneNodes(baseNodes), el(2, "footer", "", "block", "visible", 0, 70, 1280, 20)];
  const result = comparePair(run(taller), run(short), basePng, basePng);
  assert.equal(result.first.tag, "body");
  assert.equal(result.cause.tag, "div");
});

test("LIMITS is frozen with the agreed thresholds", () => {
  assert.equal(Object.isFrozen(LIMITS), true);
  assert.deepEqual(LIMITS, { boxPx: 1, channel: 48, pixelShare: 0.001 });
});

test("decodePng decodes RGB and RGBA images", () => {
  const rgb = decodePng(solid(2, 2, [1, 2, 3]));
  assert.equal(rgb.bpp, 3);
  assert.deepEqual([...rgb.data.subarray(0, 3)], [1, 2, 3]);
  const rgba = decodePng(solid(2, 2, [4, 5, 6, 7], 4));
  assert.equal(rgba.bpp, 4);
  assert.deepEqual([...rgba.data.subarray(0, 4)], [4, 5, 6, 7]);
});

test("an equal pair matches with no differences", () => {
  const cmp = comparePair(baseNodes, baseNodes, basePng, basePng);
  assert.equal(cmp.equal, true);
  assert.equal(cmp.first, null);
  assert.deepEqual(cmp.counts, { dom: 0, box: 0, text: 0, style: 0, pixels: 0 });
  assert.equal(cmp.pixelShare, 0);
});

test("a shifted box reports moved x", () => {
  const moved = cloneNodes(baseNodes);
  moved[2][6] = 10;
  const cmp = comparePair(baseNodes, moved, basePng, basePng);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "moved");
  assert.equal(cmp.first.field, "x");
  assert.equal(cmp.first.chrome, 0);
  assert.equal(cmp.first.kitesurf, 10);
  assert.equal(cmp.first.tag, "div");
  assert.equal(cmp.first.path, "html>body");
  assert.equal(cmp.counts.box, 1);
});

test("one inserted node does not make later nodes differ", () => {
  const extra = cloneNodes(baseNodes);
  extra.splice(3, 0, el(3, "span", "", "inline", "visible", 0, 0, 10, 10));
  const cmp = comparePair(baseNodes, extra, basePng, basePng);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "dom");
  assert.equal(cmp.first.tag, "span");
  assert.equal(cmp.counts.dom, 1);
  assert.deepEqual(cmp.counts, { dom: 1, box: 0, text: 0, style: 0, pixels: 0 });
});

test("a text line count difference is reported", () => {
  const wrapped = cloneNodes(baseNodes);
  wrapped[3][3] = 2;
  const cmp = comparePair(baseNodes, wrapped, basePng, basePng);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "text");
  assert.equal(cmp.first.field, "lineCount");
  assert.equal(cmp.first.chrome, 1);
  assert.equal(cmp.first.kitesurf, 2);
  assert.equal(cmp.counts.text, 1);
});

test("a pixel change over the share limit fails with its bounding box", () => {
  const pngA = solid(10, 10, [255, 255, 255]);
  const pngB = encodePng(10, 10, 3, (x, y) => (x === 5 && y === 5 ? [0, 0, 0] : [255, 255, 255]));
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
  assert.equal(cmp.counts.pixels, 1);
  assert.equal(cmp.pixelShare, 1 / 100);
  assert.deepEqual(cmp.pixelBox, { x: 5, y: 5, w: 1, h: 1 });
});

test("antialiasing noise and sub-threshold pixels pass", () => {
  const pngA = solid(40, 40, [255, 255, 255]);
  const pngB = encodePng(40, 40, 3, (x, y) => {
    if (x === 1 && y === 1) return [235, 235, 235];
    if (x === 30 && y === 30) return [0, 0, 0];
    return [255, 255, 255];
  });
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.counts.pixels, 1);
  assert.equal(cmp.pixelShare, 1 / 1600);
  assert.equal(cmp.equal, true);
});

test("unstable Chrome runs are never a match", () => {
  const moved = cloneNodes(baseNodes);
  moved[2][6] = 10;
  const result = judgePage({
    chromeRuns: [run(baseNodes, basePng), run(moved, basePng)],
    kitesurf: run(baseNodes, basePng),
    archive: { id: "unstable-page", visibleFeatures: [] },
  });
  assert.equal(result.verdict, "unstable");
});

test("visible features mark the page out of scope", () => {
  const result = judgePage({
    chromeRuns: [],
    kitesurf: null,
    archive: { id: "webgl-page", visibleFeatures: ["webgl"] },
  });
  assert.equal(result.verdict, "out-of-scope");
});

test("a missing Kitesurf file is an error verdict", () => {
  const result = judgePage({
    chromeRuns: [run(baseNodes, basePng)],
    kitesurf: null,
    archive: { id: "missing-page", visibleFeatures: [] },
  });
  assert.equal(result.verdict, "error");
});

test("matching Kitesurf equals the first Chrome run", () => {
  const same = judgePage({
    chromeRuns: [run(baseNodes, basePng), run(baseNodes, basePng)],
    kitesurf: run(baseNodes, basePng),
    archive: { id: "same-page", visibleFeatures: [] },
  });
  assert.equal(same.verdict, "match");
  const moved = cloneNodes(baseNodes);
  moved[2][6] = 10;
  const differ = judgePage({
    chromeRuns: [run(baseNodes, basePng)],
    kitesurf: run(moved, basePng),
    archive: { id: "diff-page", visibleFeatures: [] },
  });
  assert.equal(differ.verdict, "differ");
  assert.equal(differ.first.kind, "moved");
});

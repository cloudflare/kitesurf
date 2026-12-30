// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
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
const texture = (w, h, shift = 0) =>
  encodePng(w, h, 3, (x, y) => [
    200 + (x % 2) + shift,
    200 + (y % 2) + shift,
    200 + ((x + y) % 2) + shift,
  ]);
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
const run = (nodes, png, ok = true, scroll = { w: 1280, h: 720 }) => ({
  ok,
  error: ok ? null : "failed",
  nodes,
  png,
  scroll,
});

const baseNodes = [
  el(0, "html", "", "block", "visible", 0, 0, 1280, 720),
  el(1, "body", "", "block", "visible", 0, 0, 1280, 720),
  el(2, "div", "main", "block", "visible", 0, 0, 100, 50),
  txt(3, "hello", 1, 0, 0, 40, 16),
];
const basePng = texture(40, 40);

function glyphImage(stroke, aa) {
  return encodePng(12, 12, 3, (x, y) => {
    if (y < 2 || y > 9) return [255, 255, 255];
    if (x === 4) return [stroke, stroke, stroke];
    if (x === 5) return [aa, aa, aa];
    return [255, 255, 255];
  });
}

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
  assert.deepEqual(LIMITS, {
    boxPx: 1,
    channel: 3,
    edgeChannel: 48,
    edgeContrast: 32,
    pixelShare: 0.001,
    flatRegionPx: 64,
    scrollPx: 1,
  });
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
  const pngA = texture(10, 10);
  const pngB = encodePng(10, 10, 3, (x, y) => {
    const px = [200 + (x % 2), 200 + (y % 2), 200 + ((x + y) % 2)];
    if (x === 5 && y === 5) px[0] += 20;
    return px;
  });
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
  assert.equal(cmp.counts.pixels, 1);
  assert.equal(cmp.pixelShare, 1 / 100);
  assert.deepEqual(cmp.pixelBox, { x: 5, y: 5, w: 1, h: 1 });
});

test("away from edges a pixel within 3 passes and a difference of 4 fails", () => {
  const pngA = texture(10, 10);
  const near = encodePng(10, 10, 3, (x, y) => {
    const px = [200 + (x % 2), 200 + (y % 2), 200 + ((x + y) % 2)];
    if (x === 5 && y === 5) px[0] += 3;
    return px;
  });
  const over = encodePng(10, 10, 3, (x, y) => {
    const px = [200 + (x % 2), 200 + (y % 2), 200 + ((x + y) % 2)];
    if (x === 5 && y === 5) px[0] += 4;
    return px;
  });
  assert.equal(comparePair(baseNodes, baseNodes, pngA, near).equal, true);
  const cmp = comparePair(baseNodes, baseNodes, pngA, over);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
  assert.equal(cmp.first.x, 5);
  assert.equal(cmp.first.y, 5);
});

test("a wrong flat background differing by 48 fails", () => {
  const pngA = texture(20, 20);
  const pngB = texture(20, 20, 48);
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
  assert.equal(cmp.counts.pixels, 400);
});

test("antialiased text shifted by less than a pixel passes", () => {
  const pngA = glyphImage(0, 180);
  const pngB = glyphImage(20, 160);
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.equal, true);
  assert.equal(cmp.counts.pixels, 0);
});

test("edge tolerance needs high contrast in both images", () => {
  const pngA = glyphImage(0, 180);
  const pngB = encodePng(12, 12, 3, (x, y) => [128 + (x % 2), 128 + (y % 2), 128]);
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
});

test("a flat region of 72 connected pixels fails even below the share limit", () => {
  const pngA = texture(300, 300);
  const pngB = encodePng(300, 300, 3, (x, y) => {
    const inside = x >= 10 && x < 19 && y >= 10 && y < 18;
    const shift = inside ? 4 : 0;
    return [200 + (x % 2) + shift, 200 + (y % 2) + shift, 200 + ((x + y) % 2) + shift];
  });
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.pixelShare, 72 / 90000);
  assert.equal(cmp.pixelRegion, 72);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
});

test("a flat region of exactly 64 connected pixels is allowed below the share limit", () => {
  const pngA = texture(300, 300);
  const pngB = encodePng(300, 300, 3, (x, y) => {
    const inside = x >= 10 && x < 18 && y >= 10 && y < 18;
    const shift = inside ? 4 : 0;
    return [200 + (x % 2) + shift, 200 + (y % 2) + shift, 200 + ((x + y) % 2) + shift];
  });
  const cmp = comparePair(baseNodes, baseNodes, pngA, pngB);
  assert.equal(cmp.pixelShare, 64 / 90000);
  assert.equal(cmp.pixelRegion, 64);
  assert.equal(cmp.equal, true);
});

test("scroll width and height are compared within 1 px", () => {
  const png = texture(20, 20);
  const pass = comparePair(
    run(baseNodes, png, true, { w: 100, h: 200 }),
    run(baseNodes, png, true, { w: 101, h: 201 }),
    png,
    png,
  );
  assert.equal(pass.equal, true);
  const wide = comparePair(
    run(baseNodes, png, true, { w: 100, h: 200 }),
    run(baseNodes, png, true, { w: 102, h: 200 }),
    png,
    png,
  );
  assert.equal(wide.equal, false);
  assert.equal(wide.first.kind, "scroll");
  assert.equal(wide.first.field, "w");
  assert.equal(wide.first.path, "scroll");
  const tall = comparePair(
    run(baseNodes, png, true, { w: 100, h: 200 }),
    run(baseNodes, png, true, { w: 100, h: 202 }),
    png,
    png,
  );
  assert.equal(tall.equal, false);
  assert.equal(tall.first.field, "h");
});

test("a solid capture fails when Chrome has text or a visible box", () => {
  const blank = solid(40, 40, [255, 255, 255]);
  const cmp = comparePair(baseNodes, baseNodes, blank, blank);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.blank, true);
  assert.equal(cmp.first.kind, "blank");
  assert.equal(cmp.first.path, "capture");
  const oneSide = comparePair(baseNodes, baseNodes, basePng, blank);
  assert.equal(oneSide.equal, false);
  assert.equal(oneSide.blank, true);
});

test("a solid capture passes when Chrome has no text and no visible box", () => {
  const blank = solid(40, 40, [255, 255, 255]);
  const empty = [el(0, "html", "", "block", "visible", 0, 0, 0, 0)];
  const emptyRun = run(empty, blank, true, { w: 0, h: 0 });
  const cmp = comparePair(emptyRun, emptyRun, blank, blank);
  assert.equal(cmp.equal, true);
  assert.equal(cmp.blank, false);
  const textOnly = run([txt(0, "hello", 1, 0, 0, 10, 10)], blank, true, { w: 0, h: 0 });
  assert.equal(comparePair(textOnly, textOnly, blank, blank).equal, false);
  const boxOnly = run([el(0, "div", "", "block", "visible", 0, 0, 10, 10)], blank, true, {
    w: 0,
    h: 0,
  });
  assert.equal(comparePair(boxOnly, boxOnly, blank, blank).equal, false);
});

test("a missing node list fails", () => {
  const missing = { ok: true, error: null, scroll: { w: 1280, h: 720 }, png: basePng };
  const cmp = comparePair(baseNodes, missing, basePng, basePng);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "missing");
  assert.equal(cmp.first.field, "nodes");
  assert.equal(cmp.first.path, "capture");
  const other = comparePair(missing, baseNodes, basePng, basePng);
  assert.equal(other.equal, false);
  assert.equal(other.first.kind, "missing");
});

test("an incomplete text or box list fails", () => {
  const badText = cloneNodes(baseNodes);
  badText[3] = ["t", 3, "", 1, 0, 0, 40, 16];
  const textCmp = comparePair(baseNodes, badText, basePng, basePng);
  assert.equal(textCmp.equal, false);
  assert.equal(textCmp.first.kind, "missing");
  const badBox = cloneNodes(baseNodes);
  badBox[2] = ["e", 2, "div", "main", "block", "visible", 0, 0, 100];
  const boxCmp = comparePair(baseNodes, badBox, basePng, basePng);
  assert.equal(boxCmp.equal, false);
  assert.equal(boxCmp.first.kind, "missing");
});

test("each result carries the page, commit, Chrome version and first place", () => {
  const archive = {
    id: "meta-page",
    userAgent: "Mozilla/5.0 Chrome/159.0.8154.113 Safari/537.36",
    visibleFeatures: [],
  };
  const moved = cloneNodes(baseNodes);
  moved[2][6] = 10;
  const result = judgePage({
    chromeRuns: [run(baseNodes, basePng)],
    kitesurf: run(moved, basePng),
    archive,
    commit: "abc123",
  });
  assert.equal(result.id, "meta-page");
  assert.equal(result.commit, "abc123");
  assert.equal(result.chromeVersion, "159.0.8154.113");
  assert.equal(result.first.kind, "moved");
  assert.equal(result.first.path, "html>body");
  assert.equal(result.first.tag, "div");
  const missing = judgePage({
    chromeRuns: [run(baseNodes, basePng)],
    kitesurf: null,
    archive,
    commit: "abc123",
  });
  assert.equal(missing.verdict, "error");
  assert.equal(missing.id, "meta-page");
  assert.equal(missing.commit, "abc123");
  assert.equal(missing.chromeVersion, "159.0.8154.113");
  assert.ok("first" in missing);
});

test("a page with missing captures is reported, never left out silently", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "compare-test-"));
  const chromeDir = path.join(tmp, "chrome");
  const kitesurfDir = path.join(tmp, "kitesurf");
  fs.mkdirSync(chromeDir);
  fs.mkdirSync(kitesurfDir);
  const archiveFile = path.join(tmp, "orphan-page.page.gz");
  const archive = { v: 1, id: "orphan-page", visibleFeatures: [], responses: [] };
  fs.writeFileSync(archiveFile, zlib.gzipSync(Buffer.from(JSON.stringify(archive))));
  const outFile = path.join(tmp, "report.json");
  const script = fileURLToPath(new URL("./compare.mjs", import.meta.url));
  const res = spawnSync(
    process.execPath,
    [
      script,
      "--chrome",
      chromeDir,
      "--kitesurf",
      kitesurfDir,
      "--archive",
      archiveFile,
      "--out",
      outFile,
      "--commit",
      "abc123",
      "--chrome-version",
      "159.0.8154.113",
    ],
    { encoding: "utf8" },
  );
  assert.equal(res.status, 0, res.stderr);
  const report = JSON.parse(fs.readFileSync(outFile, "utf8"));
  assert.equal(report.commit, "abc123");
  assert.equal(report.chromeVersion, "159.0.8154.113");
  assert.equal(report.pages.length, 1);
  const page = report.pages[0];
  assert.equal(page.id, "orphan-page");
  assert.equal(page.verdict, "error");
  assert.equal(page.commit, "abc123");
  assert.equal(page.chromeVersion, "159.0.8154.113");
  assert.equal(page.first, null);
});

test("the gate fails when an archive has no page report", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "compare-gate-"));
  const archiveFile = path.join(tmp, "orphan-page.page.gz");
  const archive = { v: 1, id: "orphan-page", visibleFeatures: [], responses: [] };
  fs.writeFileSync(archiveFile, zlib.gzipSync(Buffer.from(JSON.stringify(archive))));
  const reportFile = path.join(tmp, "report.json");
  const report = {
    limits: LIMITS,
    commit: "abc123",
    chromeVersion: "159.0.8154.113",
    expected: 1,
    archiveCount: 1,
    totals: { pages: 0, match: 0, differ: 0, unstable: 0, error: 0, outOfScope: 0 },
    pages: [],
    groups: [],
  };
  fs.writeFileSync(reportFile, JSON.stringify(report));
  const script = fileURLToPath(new URL("./compare.mjs", import.meta.url));
  const res = spawnSync(
    process.execPath,
    [script, "--gate", "--expect", "1", "--archive", archiveFile, "--report", reportFile],
    { encoding: "utf8" },
  );
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /orphan-page: missing page report/);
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

test("a missing screenshot never matches", () => {
  const cmp = comparePair(baseNodes, baseNodes, basePng, null);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.first.kind, "pixels");
  assert.equal(cmp.pixelShare, 1);
});

test("an alpha-only change is a difference", () => {
  const opaque = solid(10, 10, [0, 0, 0, 255], 4);
  const clear = solid(10, 10, [0, 0, 0, 0], 4);
  const cmp = comparePair(baseNodes, baseNodes, opaque, clear);
  assert.equal(cmp.equal, false);
  assert.equal(cmp.counts.pixels, 100);
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { readArchive } from "./lib/archive.mjs";
import { decodePng } from "./lib/png.mjs";

export const LIMITS = Object.freeze({ boxPx: 1, channel: 48, pixelShare: 0.001 });

/** @typedef {{ w: number, h: number, bpp: number, data: Buffer }} Img */
/** @typedef {{ kind: string, index: number, path: string, field: string,
 * chrome: unknown, kitesurf: unknown, tag: string, display: string }} Diff */
/** @typedef {{ dom: number, box: number, text: number, style: number, pixels: number }} Counts */
/** @typedef {{ equal: boolean, first: Diff | null, cause: Diff | null,
 * counts: Counts, pixelShare: number, pixelBox: object | null }} CompareResult */
/** @typedef {{ json?: string, png?: string }} RunFiles */
/** @typedef {Map<string, Map<number, RunFiles>>} RunIndex */

/** @param {unknown} png @returns {Img | null} */
function imageOf(png) {
  if (!png) return null;
  return Buffer.isBuffer(png) || png instanceof Uint8Array ? decodePng(Buffer.from(png)) : png;
}

/** @param {unknown[]} node @returns {string} */
function nodeKey(node) {
  return node[0] === "e" ? `e|${node[1]}|${node[2]}|${node[3]}` : `t|${node[1]}|${node[2]}`;
}

/** @param {unknown[][]} nodes @param {number} index @returns {string} */
function pathOf(nodes, index) {
  const node = nodes[index];
  if (!node) return "";
  let depth = node[1];
  const parts = [];
  for (let k = index - 1; k >= 0 && parts.length < 4; k--) {
    const n = nodes[k];
    if (n[1] >= depth) continue;
    depth = n[1];
    parts.push(n[0] === "e" ? `${n[2]}${n[3] ? `#${n[3]}` : ""}` : "#text");
  }
  return parts.reverse().join(">");
}

/** @param {unknown[] | null | undefined} node @returns {{ tag: string, display: string }} */
function tagDisplay(node) {
  if (!node) return { tag: "", display: "" };
  if (node[0] === "e") return { tag: String(node[2]), display: String(node[4]) };
  return { tag: "#text", display: "" };
}

/** @param {Img} img @param {number} x @param {number} y @returns {number[]} */
function pixelAt(img, x, y) {
  const i = (y * img.w + x) * img.bpp;
  return [img.data[i], img.data[i + 1], img.data[i + 2]];
}

/** @param {Img} a @param {Img} b @param {number} x @param {number} y @returns {boolean} */
function near(a, b, x, y) {
  const ai = (y * a.w + x) * a.bpp;
  for (let ny = Math.max(0, y - 1); ny <= Math.min(b.h - 1, y + 1); ny++) {
    for (let nx = Math.max(0, x - 1); nx <= Math.min(b.w - 1, x + 1); nx++) {
      const bi = (ny * b.w + nx) * b.bpp;
      if (
        Math.abs(a.data[ai] - b.data[bi]) <= LIMITS.channel &&
        Math.abs(a.data[ai + 1] - b.data[bi + 1]) <= LIMITS.channel &&
        Math.abs(a.data[ai + 2] - b.data[bi + 2]) <= LIMITS.channel
      ) {
        return true;
      }
    }
  }
  return false;
}

/**
 * Count pixels that differ outside the 3x3 channel neighbourhood in both directions.
 * @param {unknown} pngA @param {unknown} pngB
 * @returns {{ diffCount: number, share: number, box: object | null, first: object | null }}
 */
function comparePixels(pngA, pngB) {
  const a = imageOf(pngA);
  const b = imageOf(pngB);
  if (!a || !b) return { diffCount: 0, share: 0, box: null, first: null };
  if (a.w !== b.w || a.h !== b.h) {
    const w = Math.max(a.w, b.w),
      h = Math.max(a.h, b.h);
    const box = { x: 0, y: 0, w, h };
    return { diffCount: w * h, share: 1, box, first: { x: 0, y: 0, a: [0, 0, 0], b: [0, 0, 0] } };
  }
  let diffCount = 0;
  const bounds = { minX: a.w, minY: a.h, maxX: -1, maxY: -1 };
  let first = null;
  for (let y = 0; y < a.h; y++) {
    for (let x = 0; x < a.w; x++) {
      if (near(a, b, x, y) && near(b, a, x, y)) continue;
      diffCount++;
      if (x < bounds.minX) bounds.minX = x;
      if (y < bounds.minY) bounds.minY = y;
      if (x > bounds.maxX) bounds.maxX = x;
      if (y > bounds.maxY) bounds.maxY = y;
      if (!first) first = { x, y, a: pixelAt(a, x, y), b: pixelAt(b, x, y) };
    }
  }
  const area = a.w * a.h;
  const box = diffCount
    ? {
        x: bounds.minX,
        y: bounds.minY,
        w: bounds.maxX - bounds.minX + 1,
        h: bounds.maxY - bounds.minY + 1,
      }
    : null;
  return { diffCount, share: area ? diffCount / area : 0, box, first };
}

/**
 * Compare two capture states and their screenshots.
 * @param {unknown} a @param {unknown} b @param {unknown} pngA @param {unknown} pngB
 * @returns {CompareResult}
 */
export function comparePair(a, b, pngA, pngB) {
  const nodesA = Array.isArray(a) ? a : a && Array.isArray(a.nodes) ? a.nodes : [];
  const nodesB = Array.isArray(b) ? b : b && Array.isArray(b.nodes) ? b.nodes : [];
  const counts = { dom: 0, box: 0, text: 0, style: 0, pixels: 0 };
  let first = null;
  let cause = null;
  let causeDepth = 0;
  let inCause = false;

  /** @param {string} cat @param {string} kind @param {string} field @param {number} i
   * @param {string} p @param {unknown} a @param {unknown} b @param {unknown[]} n @returns {Diff} */
  function record(cat, kind, field, i, p, a, b, n) {
    const diff = { kind, index: i, path: p, field, chrome: a, kitesurf: b, ...tagDisplay(n) };
    counts[cat]++;
    if (!first) first = diff;
    // A box resizes its ancestors, which come first, so the cause is the innermost of the chain.
    if (kind !== "moved" && (!cause || inCause)) {
      cause = diff;
      causeDepth = n[1];
      inCause = true;
    }
    return diff;
  }

  /** @param {unknown[][]} nodes @param {number} i @param {unknown[]} a @param {unknown[]} b */
  function addDom(nodes, i, a, b) {
    record("dom", "dom", "node", i, pathOf(nodes, i), a, b, a || b);
  }

  /** @param {unknown[]} a @param {unknown[]} b @param {number} o @param {number} i
   * @param {string} c @param {string} p */
  function compareRect(a, b, o, i, c, p) {
    const d = [0, 1, 2, 3].map((k) => Math.abs(a[o + k] - b[o + k]) > LIMITS.boxPx);
    if (!d.some(Boolean)) return;
    const resized = d[2] || d[3];
    const field = resized ? (d[2] ? "w" : "h") : d[0] ? "x" : "y";
    const idx = o + ["x", "y", "w", "h"].indexOf(field);
    const kind = c === "text" ? "text" : resized ? "resized" : "moved";
    record(c, kind, field, i, p, a[idx], b[idx], a);
  }

  let i = 0;
  let j = 0;
  const lenA = nodesA.length;
  const lenB = nodesB.length;
  while (i < lenA && j < lenB) {
    const na = nodesA[i];
    const nb = nodesB[j];
    if (na[1] <= causeDepth) inCause = false;
    if (nodeKey(na) === nodeKey(nb)) {
      const p = pathOf(nodesA, i);
      if (na[0] === "e") {
        if (na[4] !== nb[4]) record("style", "style", "display", i, p, na[4], nb[4], na);
        if (na[5] !== nb[5]) record("style", "style", "visibility", i, p, na[5], nb[5], na);
        compareRect(na, nb, 6, i, "box", p);
      } else {
        if (na[3] !== nb[3]) record("text", "text", "lineCount", i, p, na[3], nb[3], na);
        compareRect(na, nb, 4, i, "text", p);
      }
      i++;
      j++;
      continue;
    }
    let shiftA = 0;
    let shiftB = 0;
    for (let k = 1; k <= 200; k++) {
      if (!shiftA && i + k < lenA && nodeKey(nodesA[i + k]) === nodeKey(nb)) shiftA = k;
      if (!shiftB && j + k < lenB && nodeKey(na) === nodeKey(nodesB[j + k])) shiftB = k;
      if (shiftA && shiftB) break;
    }
    if (shiftA && (!shiftB || shiftA <= shiftB)) {
      for (let k = 0; k < shiftA; k++) addDom(nodesA, i + k, nodesA[i + k], null);
      i += shiftA;
    } else if (shiftB) {
      for (let k = 0; k < shiftB; k++) addDom(nodesB, j + k, null, nodesB[j + k]);
      j += shiftB;
    } else {
      addDom(nodesA, i, na, nb);
      i++;
      j++;
    }
  }
  while (i < lenA) addDom(nodesA, i, nodesA[i++], null);
  while (j < lenB) addDom(nodesB, j, null, nodesB[j++]);

  const px = comparePixels(pngA, pngB);
  counts.pixels = px.diffCount;
  const equal =
    counts.dom === 0 &&
    counts.box === 0 &&
    counts.text === 0 &&
    counts.style === 0 &&
    px.share <= LIMITS.pixelShare;
  let firstResult = null;
  if (!equal && first) firstResult = first;
  else if (!equal && px.first) {
    firstResult = {
      kind: "pixels",
      index: 0,
      path: "",
      field: "pixel",
      tag: "pixels",
      display: "",
    };
    firstResult.chrome = px.first.a;
    firstResult.kitesurf = px.first.b;
  }
  const result = { equal, first: firstResult, cause: equal ? null : cause, counts };
  result.pixelShare = px.share;
  result.pixelBox = px.box;
  return result;
}

/**
 * Decide one page's verdict from its Chrome runs, Kitesurf run and archive.
 * @param {{ chromeRuns?: unknown[], kitesurf?: unknown, archive?: unknown }} options
 * @returns {object}
 */
export function judgePage({ chromeRuns, kitesurf, archive } = {}) {
  const id = archive && archive.id != null ? archive.id : null;
  const visible = archive && Array.isArray(archive.visibleFeatures) ? archive.visibleFeatures : [];
  if (visible.length > 0) return { id, verdict: "out-of-scope", visibleFeatures: visible };
  const runs = Array.isArray(chromeRuns) ? chromeRuns : [];
  if (runs.length === 0) return { id, verdict: "error", error: "no Chrome run" };
  if (runs.some((r) => !r || !r.ok)) {
    return { id, verdict: "error", error: "Chrome run missing or failed" };
  }
  if (!kitesurf || !kitesurf.ok) {
    const reason = kitesurf && kitesurf.error ? kitesurf.error : "Kitesurf run missing or failed";
    return { id, verdict: "error", error: reason };
  }
  for (let i = 0; i < runs.length; i++) {
    for (let j = i + 1; j < runs.length; j++) {
      const cmp = comparePair(runs[i], runs[j], runs[i].png ?? null, runs[j].png ?? null);
      if (!cmp.equal) {
        return { id, verdict: "unstable", pair: [i, j], ...cmp };
      }
    }
  }
  const cmp = comparePair(runs[0], kitesurf, runs[0].png ?? null, kitesurf.png ?? null);
  return { id, verdict: cmp.equal ? "match" : "differ", ...cmp, chromeRuns: runs.length };
}

/** @param {object} page @returns {string} */
function signatureOf(page) {
  const diff = page.cause || page.first;
  if (!diff) return `${page.verdict || "unknown"} none`;
  return [diff.kind, diff.field, diff.tag, diff.display].filter(Boolean).join(" ");
}

/** @param {string} dir @returns {RunIndex} */
function indexDir(dir) {
  const map = new Map();
  for (const file of fs.readdirSync(dir)) {
    const m = /^(.*)\.(\d+)\.(json|png)$/.exec(file);
    if (!m) continue;
    const [, id, runStr, ext] = m;
    let entry = map.get(id);
    if (!entry) map.set(id, (entry = new Map()));
    let pair = entry.get(Number(runStr));
    if (!pair) entry.set(Number(runStr), (pair = {}));
    pair[ext] = path.join(dir, file);
  }
  return map;
}

/** @param {RunFiles | undefined} pair @param {string} label @returns {object} */
function loadRun(pair, label) {
  if (!pair || !pair.json) throw new Error(`missing ${label} capture`);
  if (!pair.png) throw new Error(`missing ${label} screenshot`);
  const run = JSON.parse(fs.readFileSync(pair.json, "utf8"));
  run.png = decodePng(fs.readFileSync(pair.png));
  return run;
}

/** @param {RunIndex} index @param {string} id @param {string} label @returns {object[]} */
function loadRuns(index, id, label) {
  const entry = index.get(id);
  if (!entry || entry.size === 0) throw new Error(`missing ${label} capture for ${id}`);
  return [...entry.keys()]
    .sort((a, b) => a - b)
    .map((n) => loadRun(entry.get(n), `${label} run ${n}`));
}

function main() {
  const args = process.argv.slice(2);
  let chromeDir = "",
    kitesurfDir = "",
    archivesDir = "",
    outFile = "";
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--chrome") chromeDir = args[++i] || "";
    else if (arg === "--kitesurf") kitesurfDir = args[++i] || "";
    else if (arg === "--archives") archivesDir = args[++i] || "";
    else if (arg === "--out") outFile = args[++i] || "";
  }
  if (!chromeDir || !kitesurfDir || !archivesDir || !outFile) {
    console.error(
      "usage: node tests/pages/compare.mjs --chrome <dir> --kitesurf <dir> --archives <dir> --out <report.json>",
    );
    process.exit(2);
  }
  const chromeIndex = indexDir(chromeDir);
  const kitesurfIndex = indexDir(kitesurfDir);
  const archiveFiles = fs
    .readdirSync(archivesDir)
    .filter((f) => f.endsWith(".page.gz"))
    .sort();
  const pages = [];
  for (const file of archiveFiles) {
    let archive;
    try {
      archive = readArchive(path.join(archivesDir, file));
    } catch (err) {
      const id = file.replace(/\.page\.gz$/, "");
      pages.push({ id, verdict: "error", error: String(err.message || err) });
      continue;
    }
    const id = archive.id || file.replace(/\.page\.gz$/, "");
    try {
      const chromeRuns = loadRuns(chromeIndex, id, "Chrome");
      const kitesurfRuns = loadRuns(kitesurfIndex, id, "Kitesurf");
      pages.push(judgePage({ chromeRuns, kitesurf: kitesurfRuns[0], archive }));
    } catch (err) {
      pages.push({ id, verdict: "error", error: String(err.message || err) });
    }
  }
  const totals = { pages: pages.length, match: 0, differ: 0, unstable: 0, error: 0, outOfScope: 0 };
  for (const page of pages) {
    if (page.verdict === "out-of-scope") totals.outOfScope++;
    else if (totals[page.verdict] !== undefined) totals[page.verdict]++;
  }
  const groupMap = new Map();
  for (const page of pages) {
    if (page.verdict !== "differ" && page.verdict !== "unstable") continue;
    const signature = signatureOf(page);
    let group = groupMap.get(signature);
    if (!group) groupMap.set(signature, (group = { signature, count: 0, ids: [] }));
    group.count++;
    group.ids.push(page.id);
  }
  const groups = [...groupMap.values()].sort(
    (a, b) => b.count - a.count || a.signature.localeCompare(b.signature),
  );
  for (const group of groups) group.ids.sort();
  const report = { limits: LIMITS, totals, pages, groups };
  fs.mkdirSync(path.dirname(outFile), { recursive: true });
  fs.writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
  console.log(
    `pages ${totals.pages}: match ${totals.match}, differ ${totals.differ}, unstable ${totals.unstable}, error ${totals.error}, out-of-scope ${totals.outOfScope}`,
  );
  for (const group of groups.slice(0, 20)) {
    console.log(`${group.count} ${group.signature} (${group.ids.slice(0, 3).join(", ")})`);
  }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) main();

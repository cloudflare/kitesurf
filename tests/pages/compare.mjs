// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { readArchive } from "./lib/archive.mjs";
import { decodePng } from "./lib/png.mjs";

export const LIMITS = Object.freeze({
  boxPx: 1,
  channel: 3,
  edgeChannel: 48,
  edgeContrast: 32,
  pixelShare: 0.001,
  flatRegionPx: 64,
  scrollPx: 1,
});

/** @typedef {{ w: number, h: number, bpp: number, data: Buffer }} Img */
/** @typedef {{ kind: string, index: number, path: string, field: string,
 * chrome: unknown, kitesurf: unknown, tag: string, display: string,
 * x?: number, y?: number }} Diff */
/** @typedef {{ dom: number, box: number, text: number, style: number, pixels: number }} Counts */
/** @typedef {{ equal: boolean, first: Diff | null, cause: Diff | null,
 * counts: Counts, pixelShare: number, pixelBox: object | null, pixelRegion: number,
 * blank: boolean, scrollEqual: boolean }} CompareResult */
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

/** @param {Img} a @param {Img} b @param {number} ai @param {number} bi
 * @param {number} limit @returns {boolean} */
function channelsWithin(a, b, ai, bi, limit) {
  for (let c = 0; c < 3; c++) {
    if (Math.abs(a.data[ai + c] - b.data[bi + c]) > limit) return false;
  }
  const alphaA = a.bpp === 4 ? a.data[ai + 3] : 255;
  const alphaB = b.bpp === 4 ? b.data[bi + 3] : 255;
  return Math.abs(alphaA - alphaB) <= limit;
}

/** @param {Img} img @param {number} x @param {number} y @returns {number} */
function localContrast(img, x, y) {
  const lo = [255, 255, 255];
  const hi = [0, 0, 0];
  for (let ny = Math.max(0, y - 1); ny <= Math.min(img.h - 1, y + 1); ny++) {
    for (let nx = Math.max(0, x - 1); nx <= Math.min(img.w - 1, x + 1); nx++) {
      const i = (ny * img.w + nx) * img.bpp;
      for (let c = 0; c < 3; c++) {
        const v = img.data[i + c];
        if (v < lo[c]) lo[c] = v;
        if (v > hi[c]) hi[c] = v;
      }
    }
  }
  let contrast = 0;
  for (let c = 0; c < 3; c++) contrast = Math.max(contrast, hi[c] - lo[c]);
  return contrast;
}

/** @param {Img} a @param {Img} b @param {number} x @param {number} y @returns {boolean} */
function isEdgeLike(a, b, x, y) {
  return (
    localContrast(a, x, y) >= LIMITS.edgeContrast &&
    localContrast(b, x, y) >= LIMITS.edgeContrast
  );
}

/** @param {Img} a @param {Img} b @param {number} x @param {number} y
 * @param {number} limit @returns {boolean} */
function nearLimit(a, b, x, y, limit) {
  const ai = (y * a.w + x) * a.bpp;
  for (let ny = Math.max(0, y - 1); ny <= Math.min(b.h - 1, y + 1); ny++) {
    for (let nx = Math.max(0, x - 1); nx <= Math.min(b.w - 1, x + 1); nx++) {
      if (channelsWithin(a, b, ai, (ny * b.w + nx) * b.bpp, limit)) return true;
    }
  }
  return false;
}

/** @param {Img} img @returns {{ uniform: boolean, color: number[] | null }} */
function imageUniform(img) {
  const first = [...img.data.subarray(0, img.bpp)];
  for (let i = img.bpp; i < img.data.length; i += img.bpp) {
    for (let c = 0; c < img.bpp; c++) {
      if (img.data[i + c] !== first[c]) return { uniform: false, color: null };
    }
  }
  return { uniform: true, color: first.slice(0, 3) };
}

/**
 * Compare pixels with a tight tolerance away from edges and a wide one at edges.
 * @param {unknown} pngA @param {unknown} pngB
 * @returns {{ diffCount: number, share: number, box: object | null, first: object | null,
 * maxRegion: number, uniformA: boolean, uniformB: boolean,
 * colorA: number[] | null, colorB: number[] | null }}
 */
function comparePixels(pngA, pngB) {
  const a = imageOf(pngA);
  const b = imageOf(pngB);
  if (!a || !b) {
    return {
      diffCount: 1,
      share: 1,
      box: null,
      first: { x: 0, y: 0, a: a ? pixelAt(a, 0, 0) : null, b: b ? pixelAt(b, 0, 0) : null },
      maxRegion: 0,
      uniformA: false,
      uniformB: false,
      colorA: null,
      colorB: null,
    };
  }
  const uniformA = imageUniform(a);
  const uniformB = imageUniform(b);
  if (a.w !== b.w || a.h !== b.h) {
    const w = Math.max(a.w, b.w);
    const h = Math.max(a.h, b.h);
    const box = { x: 0, y: 0, w, h };
    return {
      diffCount: w * h,
      share: 1,
      box,
      first: { x: 0, y: 0, a: [0, 0, 0], b: [0, 0, 0] },
      maxRegion: w * h,
      uniformA: uniformA.uniform,
      uniformB: uniformB.uniform,
      colorA: uniformA.color,
      colorB: uniformB.color,
    };
  }
  const total = a.w * a.h;
  const mask = new Uint8Array(total);
  let diffCount = 0;
  const bounds = { minX: a.w, minY: a.h, maxX: -1, maxY: -1 };
  let first = null;
  for (let y = 0; y < a.h; y++) {
    for (let x = 0; x < a.w; x++) {
      const ai = (y * a.w + x) * a.bpp;
      const bi = (y * b.w + x) * b.bpp;
      if (channelsWithin(a, b, ai, bi, LIMITS.channel)) continue;
      if (
        isEdgeLike(a, b, x, y) &&
        nearLimit(a, b, x, y, LIMITS.edgeChannel) &&
        nearLimit(b, a, x, y, LIMITS.edgeChannel)
      ) {
        continue;
      }
      mask[y * a.w + x] = 1;
      diffCount++;
      if (x < bounds.minX) bounds.minX = x;
      if (y < bounds.minY) bounds.minY = y;
      if (x > bounds.maxX) bounds.maxX = x;
      if (y > bounds.maxY) bounds.maxY = y;
      if (!first) first = { x, y, a: pixelAt(a, x, y), b: pixelAt(b, x, y) };
    }
  }
  let maxRegion = 0;
  if (diffCount > 0) {
    const seen = new Uint8Array(total);
    const queue = new Int32Array(total);
    for (let start = 0; start < total; start++) {
      if (!mask[start] || seen[start]) continue;
      let head = 0;
      let tail = 0;
      queue[tail++] = start;
      seen[start] = 1;
      let size = 0;
      while (head < tail) {
        const idx = queue[head++];
        size++;
        const x = idx % a.w;
        const y = (idx / a.w) | 0;
        if (x > 0 && mask[idx - 1] && !seen[idx - 1]) {
          seen[idx - 1] = 1;
          queue[tail++] = idx - 1;
        }
        if (x + 1 < a.w && mask[idx + 1] && !seen[idx + 1]) {
          seen[idx + 1] = 1;
          queue[tail++] = idx + 1;
        }
        if (y > 0 && mask[idx - a.w] && !seen[idx - a.w]) {
          seen[idx - a.w] = 1;
          queue[tail++] = idx - a.w;
        }
        if (y + 1 < a.h && mask[idx + a.w] && !seen[idx + a.w]) {
          seen[idx + a.w] = 1;
          queue[tail++] = idx + a.w;
        }
      }
      if (size > maxRegion) maxRegion = size;
    }
  }
  const box = diffCount
    ? {
        x: bounds.minX,
        y: bounds.minY,
        w: bounds.maxX - bounds.minX + 1,
        h: bounds.maxY - bounds.minY + 1,
      }
    : null;
  return {
    diffCount,
    share: total ? diffCount / total : 0,
    box,
    first,
    maxRegion,
    uniformA: uniformA.uniform,
    uniformB: uniformB.uniform,
    colorA: uniformA.color,
    colorB: uniformB.color,
  };
}

/** @param {unknown} value @returns {{ nodes: unknown[] | null, scroll: unknown,
 * hasNodes: boolean, isObject: boolean }} */
function captureOf(value) {
  if (Array.isArray(value)) {
    return { nodes: value, scroll: null, hasNodes: true, isObject: false };
  }
  if (value && typeof value === "object") {
    const obj = /** @type {{ nodes?: unknown, scroll?: unknown }} */ (value);
    return {
      nodes: Array.isArray(obj.nodes) ? obj.nodes : null,
      scroll: obj.scroll,
      hasNodes: Array.isArray(obj.nodes),
      isObject: true,
    };
  }
  return { nodes: null, scroll: null, hasNodes: false, isObject: true };
}

/** @param {unknown} node @returns {boolean} */
function isNodeComplete(node) {
  if (!Array.isArray(node)) return false;
  if (node[0] === "e") {
    return (
      node.length >= 10 &&
      typeof node[2] === "string" &&
      typeof node[4] === "string" &&
      typeof node[5] === "string" &&
      [1, 6, 7, 8, 9].every((i) => typeof node[i] === "number")
    );
  }
  if (node[0] === "t") {
    return (
      node.length >= 8 &&
      typeof node[2] === "string" &&
      node[2].length > 0 &&
      [1, 3, 4, 5, 6, 7].every((i) => typeof node[i] === "number")
    );
  }
  return false;
}

/** @param {unknown[] | null} nodes @returns {boolean} */
function nodeListComplete(nodes) {
  return Array.isArray(nodes) && nodes.every(isNodeComplete);
}

/** @param {unknown} scroll @returns {boolean} */
function validScroll(scroll) {
  if (!scroll || typeof scroll !== "object") return false;
  const s = /** @type {{ w?: unknown, h?: unknown }} */ (scroll);
  return Number.isFinite(s.w) && Number.isFinite(s.h);
}

/** @param {unknown[]} nodes @returns {boolean} */
function hasVisibleContent(nodes) {
  for (const node of nodes) {
    if (!Array.isArray(node)) continue;
    if (node[0] === "t" && typeof node[2] === "string" && node[2].length > 0) return true;
    if (
      node[0] === "e" &&
      node[4] !== "none" &&
      node[5] === "visible" &&
      Number(node[8]) > 0 &&
      Number(node[9]) > 0
    ) {
      return true;
    }
  }
  return false;
}

/**
 * Compare two capture states and their screenshots.
 * @param {unknown} a @param {unknown} b @param {unknown} pngA @param {unknown} pngB
 * @returns {CompareResult}
 */
export function comparePair(a, b, pngA, pngB) {
  const capA = captureOf(a);
  const capB = captureOf(b);
  const listOkA = capA.hasNodes && nodeListComplete(capA.nodes);
  const listOkB = capB.hasNodes && nodeListComplete(capB.nodes);
  const nodesA = listOkA ? capA.nodes : [];
  const nodesB = listOkB ? capB.nodes : [];
  const counts = { dom: 0, box: 0, text: 0, style: 0, pixels: 0 };
  let first = null;
  let cause = null;
  let causeDepth = 0;
  let inCause = false;

  /** @param {string} cat @param {string} kind @param {string} field @param {number} i
   * @param {string} p @param {unknown} a @param {unknown} b @param {unknown[] | null} n
   * @returns {Diff} */
  function record(cat, kind, field, i, p, a, b, n) {
    const diff = { kind, index: i, path: p, field, chrome: a, kitesurf: b, ...tagDisplay(n) };
    counts[cat]++;
    if (!first) first = diff;
    // A box resizes its ancestors, which come first, so the cause is the innermost of the chain.
    if (kind !== "moved" && (!cause || inCause)) {
      cause = diff;
      causeDepth = Array.isArray(n) ? n[1] : 0;
      inCause = Array.isArray(n);
    }
    return diff;
  }

  /** @param {string} cat @param {string} kind @param {string} field @param {string} place
   * @param {unknown} a @param {unknown} b @returns {Diff} */
  function recordPlace(cat, kind, field, place, a, b) {
    const diff = {
      kind,
      index: 0,
      path: place,
      field,
      chrome: a,
      kitesurf: b,
      tag: kind,
      display: place,
    };
    counts[cat]++;
    if (!first) first = diff;
    if (!cause) {
      cause = diff;
      causeDepth = 0;
      inCause = false;
    }
    return diff;
  }

  if (!listOkA) recordPlace("dom", "missing", "nodes", "capture", "missing", listOkB ? "present" : "missing");
  if (!listOkB) recordPlace("dom", "missing", "nodes", "capture", listOkA ? "present" : "missing", "missing");

  /** @param {unknown[][]} nodes @param {number} i @param {unknown[] | null} a
   * @param {unknown[] | null} b */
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

  if (listOkA && listOkB) {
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
  }

  let scrollEqual = true;
  const hasScrollA = capA.isObject && capA.scroll != null;
  const hasScrollB = capB.isObject && capB.scroll != null;
  if (hasScrollA || hasScrollB) {
    if (!validScroll(capA.scroll) || !validScroll(capB.scroll)) {
      scrollEqual = false;
      recordPlace(
        "box",
        "missing",
        "scroll",
        "scroll",
        validScroll(capA.scroll) ? capA.scroll : null,
        validScroll(capB.scroll) ? capB.scroll : null,
      );
    } else {
      const sa = /** @type {{ w: number, h: number }} */ (capA.scroll);
      const sb = /** @type {{ w: number, h: number }} */ (capB.scroll);
      for (const key of ["w", "h"]) {
        if (Math.abs(sa[key] - sb[key]) > LIMITS.scrollPx) {
          scrollEqual = false;
          recordPlace("box", "scroll", key, "scroll", sa[key], sb[key]);
        }
      }
    }
  }

  const px = comparePixels(pngA, pngB);
  counts.pixels = px.diffCount;
  const blankBad = (px.uniformA || px.uniformB) && hasVisibleContent(nodesA);
  const equal =
    listOkA &&
    listOkB &&
    scrollEqual &&
    counts.dom === 0 &&
    counts.box === 0 &&
    counts.text === 0 &&
    counts.style === 0 &&
    px.share <= LIMITS.pixelShare &&
    px.maxRegion <= LIMITS.flatRegionPx &&
    !blankBad;
  let firstResult = null;
  if (!equal && first) firstResult = first;
  else if (!equal && blankBad) {
    firstResult = {
      kind: "blank",
      index: 0,
      path: "capture",
      field: "color",
      tag: "capture",
      display: "capture",
      chrome: px.uniformA ? px.colorA : null,
      kitesurf: px.uniformB ? px.colorB : null,
    };
  } else if (!equal && px.first) {
    const x = px.first.x;
    const y = px.first.y;
    firstResult = {
      kind: "pixels",
      index: 0,
      path: `pixel (${x},${y})`,
      field: "pixel",
      tag: "pixel",
      display: `${x},${y}`,
      x,
      y,
      chrome: px.first.a,
      kitesurf: px.first.b,
    };
  }
  const result = { equal, first: firstResult, cause: equal ? null : cause, counts };
  result.pixelShare = px.share;
  result.pixelBox = px.box;
  result.pixelRegion = px.maxRegion;
  result.blank = blankBad;
  result.scrollEqual = scrollEqual;
  return result;
}

const CHROME_VERSION_RE = /Chrome\/([\d.]+)/;
let cachedCommit = null;

/** @returns {string} */
function defaultCommit() {
  if (cachedCommit !== null) return cachedCommit;
  const env = process.env.KITESURF_COMMIT || process.env.GIT_COMMIT || process.env.BUILD_SCM_REVISION;
  if (env) {
    cachedCommit = env.trim();
    return cachedCommit;
  }
  try {
    const out = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: path.dirname(fileURLToPath(import.meta.url)),
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    cachedCommit = out.trim() || "unknown";
  } catch {
    cachedCommit = "unknown";
  }
  return cachedCommit;
}

/** @param {unknown} archive @param {string | undefined} explicit @returns {string} */
function chromeVersionOf(archive, explicit) {
  if (explicit) return explicit;
  if (archive && typeof archive === "object") {
    const obj = /** @type {{ chromeVersion?: unknown, userAgent?: unknown }} */ (archive);
    if (typeof obj.chromeVersion === "string" && obj.chromeVersion) return obj.chromeVersion;
    if (typeof obj.userAgent === "string") {
      const m = CHROME_VERSION_RE.exec(obj.userAgent);
      if (m) return m[1];
    }
  }
  return "unknown";
}

/**
 * Decide one page's verdict from its Chrome runs, Kitesurf run and archive.
 * @param {{ chromeRuns?: unknown[], kitesurf?: unknown, archive?: unknown,
 * commit?: string, chromeVersion?: string }} options
 * @returns {object}
 */
export function judgePage({ chromeRuns, kitesurf, archive, commit, chromeVersion } = {}) {
  const id = archive && archive.id != null ? archive.id : null;
  const archiveCommit =
    archive && typeof archive === "object" && typeof archive.commit === "string"
      ? archive.commit
      : null;
  const meta = {
    commit: archiveCommit || commit || defaultCommit(),
    chromeVersion: chromeVersionOf(archive, chromeVersion),
  };
  const visible = archive && Array.isArray(archive.visibleFeatures) ? archive.visibleFeatures : [];
  if (visible.length > 0) {
    return { id, ...meta, verdict: "out-of-scope", visibleFeatures: visible, first: null };
  }
  const runs = Array.isArray(chromeRuns) ? chromeRuns : [];
  if (runs.length === 0) return { id, ...meta, verdict: "error", error: "no Chrome run", first: null };
  if (runs.some((r) => !r || !r.ok)) {
    const bad = runs.find((r) => !r || !r.ok);
    const reason = bad && bad.error ? String(bad.error) : "Chrome run missing or failed";
    return { id, ...meta, verdict: "error", error: reason, first: null };
  }
  if (!kitesurf || !kitesurf.ok) {
    const reason = kitesurf && kitesurf.error ? kitesurf.error : "Kitesurf run missing or failed";
    return { id, ...meta, verdict: "error", error: reason, first: null };
  }
  for (let i = 0; i < runs.length; i++) {
    for (let j = i + 1; j < runs.length; j++) {
      const cmp = comparePair(runs[i], runs[j], runs[i].png ?? null, runs[j].png ?? null);
      if (!cmp.equal) {
        return { id, ...meta, verdict: "unstable", pair: [i, j], ...cmp };
      }
    }
  }
  const cmp = comparePair(runs[0], kitesurf, runs[0].png ?? null, kitesurf.png ?? null);
  return { id, ...meta, verdict: cmp.equal ? "match" : "differ", ...cmp, chromeRuns: runs.length };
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

/** @param {object} diff @returns {string} */
function describeDiff(diff) {
  const kind = [diff.kind, diff.field].filter(Boolean).join(" ");
  const where = diff.path ? ` at ${diff.path}` : "";
  const tag = diff.tag ? ` <${diff.tag}${diff.display ? ` ${diff.display}` : ""}>` : "";
  return `${kind}${where}${tag} chrome=${JSON.stringify(diff.chrome)} kitesurf=${JSON.stringify(diff.kitesurf)}`;
}

/** @param {object} page @returns {string} */
function formatPage(page) {
  const diff = page.first || page.cause;
  const detail = diff ? describeDiff(diff) : page.error || "";
  const verdict =
    page.verdict === "unstable" && page.pair
      ? `unstable (Chrome runs ${page.pair[0]} and ${page.pair[1]})`
      : page.verdict;
  return `${page.id}: ${verdict}${detail ? `: ${detail}` : ""}`;
}

/** @param {string[]} reportFiles @param {string[]} archiveFiles @param {number | null} expected */
function gateMain(reportFiles, archiveFiles, expected) {
  const pages = new Map();
  const failures = [];
  for (const file of reportFiles) {
    let report;
    try {
      report = JSON.parse(fs.readFileSync(file, "utf8"));
    } catch (err) {
      failures.push(`report ${file}: ${err.message || err}`);
      continue;
    }
    for (const page of report.pages || []) {
      if (pages.has(page.id)) failures.push(`${page.id}: duplicate page in reports`);
      else pages.set(page.id, page);
    }
    if (report.expected != null && report.totals && report.totals.pages < report.expected) {
      failures.push(`report ${file}: expected ${report.expected} archives, got ${report.totals.pages}`);
    }
  }
  const archiveIds = [];
  for (const file of archiveFiles) {
    try {
      const archive = readArchive(file);
      archiveIds.push(archive.id || path.basename(file).replace(/\.page\.gz$/, ""));
    } catch (err) {
      failures.push(`${path.basename(file)}: unreadable archive: ${err.message || err}`);
    }
  }
  if (expected != null) {
    if (archiveFiles.length > 0 && archiveFiles.length < expected) {
      failures.push(`expected ${expected} archives, found ${archiveFiles.length}`);
    } else if (pages.size < expected) {
      failures.push(`expected ${expected} archives, got ${pages.size} pages`);
    }
  }
  for (const id of archiveIds) if (!pages.has(id)) failures.push(`${id}: missing page report`);
  const archiveSet = new Set(archiveIds);
  if (archiveIds.length > 0) {
    for (const id of pages.keys()) if (!archiveSet.has(id)) failures.push(`${id}: report has no archive`);
  }
  for (const page of pages.values()) {
    if (page.verdict === "match" || page.verdict === "out-of-scope") continue;
    failures.push(formatPage(page));
  }
  if (failures.length > 0) {
    console.error(`pages gate: ${failures.length} problem(s)`);
    for (const line of failures) console.error(`  ${line}`);
    process.exit(1);
  }
  console.log(`pages gate: ${pages.size} pages, ${expected ?? pages.size} expected`);
}

function main() {
  const args = process.argv.slice(2);
  let chromeDir = "",
    kitesurfDir = "",
    archivesDir = "",
    outFile = "",
    expected = null,
    commitArg = "",
    commitFile = "",
    chromeVersionArg = "",
    gate = false;
  const archiveArgs = [];
  const reportFiles = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--chrome") chromeDir = args[++i] || "";
    else if (arg === "--kitesurf") kitesurfDir = args[++i] || "";
    else if (arg === "--archives") archivesDir = args[++i] || "";
    else if (arg === "--archive") archiveArgs.push(args[++i] || "");
    else if (arg === "--report") reportFiles.push(args[++i] || "");
    else if (arg === "--out") outFile = args[++i] || "";
    else if (arg === "--expect") expected = Number(args[++i]);
    else if (arg === "--commit") commitArg = args[++i] || "";
    else if (arg === "--commit-file") commitFile = args[++i] || "";
    else if (arg === "--chrome-version") chromeVersionArg = args[++i] || "";
    else if (arg === "--gate") gate = true;
  }
  if (gate) {
    gateMain(reportFiles, archiveArgs, expected);
    return;
  }
  if (!chromeDir || !kitesurfDir || !outFile || (!archivesDir && archiveArgs.length === 0)) {
    console.error(
      "usage: node tests/pages/compare.mjs --chrome <dir> --kitesurf <dir> (--archives <dir> | --archive <file>) --out <report.json>",
    );
    process.exit(2);
  }
  const chromeIndex = indexDir(chromeDir);
  const kitesurfIndex = indexDir(kitesurfDir);
  const archiveFiles = archivesDir
    ? fs
        .readdirSync(archivesDir)
        .filter((f) => f.endsWith(".page.gz"))
        .sort()
        .map((f) => path.join(archivesDir, f))
    : archiveArgs;
  let fileCommit = "";
  if (!commitArg && commitFile) {
    try {
      fileCommit = fs.readFileSync(commitFile, "utf8").trim();
    } catch {
      fileCommit = "";
    }
  }
  const reportCommit = commitArg || fileCommit || defaultCommit();
  let reportChromeVersion = chromeVersionArg;
  if (!reportChromeVersion) {
    const versionFile = path.join(chromeDir, "chrome-version.txt");
    try {
      if (fs.existsSync(versionFile)) {
        reportChromeVersion = fs.readFileSync(versionFile, "utf8").trim();
      }
    } catch {
      reportChromeVersion = "";
    }
  }
  const pages = [];
  for (const file of archiveFiles) {
    let archive;
    try {
      archive = readArchive(file);
    } catch (err) {
      const id = path.basename(file).replace(/\.page\.gz$/, "");
      pages.push({
        id,
        commit: reportCommit,
        chromeVersion: chromeVersionOf(null, reportChromeVersion || undefined),
        verdict: "error",
        error: String(err.message || err),
        first: null,
      });
      continue;
    }
    const id = archive.id || path.basename(file).replace(/\.page\.gz$/, "");
    try {
      const chromeRuns = loadRuns(chromeIndex, id, "Chrome");
      const kitesurfRuns = loadRuns(kitesurfIndex, id, "Kitesurf");
      pages.push(
        judgePage({
          chromeRuns,
          kitesurf: kitesurfRuns[0],
          archive,
          commit: reportCommit,
          chromeVersion: reportChromeVersion || undefined,
        }),
      );
    } catch (err) {
      pages.push({
        id,
        commit: reportCommit,
        chromeVersion: chromeVersionOf(archive, reportChromeVersion || undefined),
        verdict: "error",
        error: String(err.message || err),
        first: null,
      });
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
  const reportChrome =
    reportChromeVersion ||
    pages.find((page) => page.chromeVersion && page.chromeVersion !== "unknown")?.chromeVersion ||
    "unknown";
  const report = {
    limits: LIMITS,
    commit: reportCommit,
    chromeVersion: reportChrome,
    expected: expected ?? archiveFiles.length,
    archiveCount: archiveFiles.length,
    totals,
    pages,
    groups,
  };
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

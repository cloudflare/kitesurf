// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { Replay, readArchive } from "./lib/archive.mjs";
import { connect } from "./lib/cdp.mjs";
import { openPage, waitUntilQuiet } from "./lib/page-setup.mjs";

const PAGE_LIMIT_MS = 60000;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// Runs inside the page and returns the layout state as a JSON string.
function collectState() {
  const r64 = (v) => Math.round(v * 64) / 64;
  const skipContent = new Set(["head", "script", "style", "template", "noscript"]);
  const sx = window.scrollX;
  const sy = window.scrollY;
  const nodes = [];
  const collapse = (s) => s.replace(/\s+/g, " ").trim();

  function addElement(el, depth) {
    const tag = el.tagName.toLowerCase();
    const style = getComputedStyle(el);
    const box = el.getBoundingClientRect();
    const rect = [box.left + sx, box.top + sy, box.width, box.height].map(r64);
    nodes.push(["e", depth, tag, el.id || "", style.display, style.visibility, ...rect]);
    if (!skipContent.has(tag)) walkChildren(el, depth + 1);
  }

  function addText(node, depth) {
    const text = collapse(node.nodeValue || "");
    if (!text) return;
    const range = document.createRange();
    range.selectNodeContents(node);
    const lines = range.getClientRects().length;
    const box = range.getBoundingClientRect();
    const rect = lines
      ? [box.left + sx, box.top + sy, box.width, box.height].map(r64)
      : [0, 0, 0, 0];
    nodes.push(["t", depth, text.slice(0, 40), lines, ...rect]);
  }

  function walkChildren(parent, depth) {
    for (let child = parent.firstChild; child; child = child.nextSibling) {
      if (child.nodeType === 1) addElement(child, depth);
      else if (child.nodeType === 3) addText(child, depth);
    }
  }

  if (document.documentElement) addElement(document.documentElement, 0);
  const doc = document.documentElement;
  const scroll = { w: doc ? doc.scrollWidth : 0, h: doc ? doc.scrollHeight : 0 };
  return JSON.stringify({ scroll, nodes });
}

const STATE_SCRIPT = `(${collectState.toString()})()`;

async function answerPaused(cdp, sessionId, params, replay) {
  const { requestId, request: req = {} } = params;
  const url = req.url || "";
  if (/^(data|blob):/.test(url)) {
    await cdp.send("Fetch.continueRequest", { requestId }, sessionId);
    return;
  }
  const postData = req.postData == null ? null : req.postData;
  const res = replay.answer({ method: req.method || "GET", url, postData });
  if (!res) {
    await cdp.send("Fetch.failRequest", { requestId, errorReason: "Failed" }, sessionId);
    return;
  }
  const responseHeaders = (res.headers || []).map((h) => ({ name: h.name, value: h.value }));
  const responseCode = res.status || 200;
  const body = { requestId, responseCode, responseHeaders, body: res.body || "" };
  await cdp.send("Fetch.fulfillRequest", body, sessionId);
}

function emptyResult(id, run, error) {
  const base = { id, run, ok: false, error, ms: 0, loaded: false, idle: false };
  return Object.assign(base, { misses: [], exceptions: [], scroll: { w: 0, h: 0 }, nodes: [] });
}

function writeResult(out, id, run, result) {
  fs.writeFileSync(path.join(out, `${id}.${run}.json`), JSON.stringify(result));
  return result;
}

async function captureRun({ endpoint, archive, id, out, run }) {
  const start = Date.now();
  const replay = new Replay(archive);
  const result = emptyResult(id, run, null);
  let cdp = null;
  let page = null;
  let timer = null;
  let inFlight = 0;
  const offs = [];
  const evaluate = (expression) =>
    cdp.send("Runtime.evaluate", { expression, returnByValue: true }, page.sessionId);

  const work = async () => {
    cdp = await connect(endpoint);
    page = await openPage(cdp, { epochMs: archive.epochMs || Date.now() });
    const sessionId = page.sessionId;
    const onException = (params, sid) => {
      const d = params.exceptionDetails || {};
      if (sid !== sessionId || result.exceptions.length >= 5) return;
      const desc = d.exception && d.exception.description;
      result.exceptions.push(String(desc || d.text || "exception"));
    };
    const onPaused = (params, sid) => {
      if (sid !== sessionId) return;
      inFlight++;
      answerPaused(cdp, sessionId, params, replay)
        .catch(() => {})
        .finally(() => inFlight--);
    };
    offs.push(cdp.on("Runtime.exceptionThrown", onException));
    offs.push(cdp.on("Fetch.requestPaused", onPaused));
    await cdp.send("Fetch.enable", { patterns: [{ urlPattern: "*" }] }, sessionId);
    await cdp.send("Page.navigate", { url: archive.url }, sessionId);
    Object.assign(result, await waitUntilQuiet(cdp, sessionId, { pending: () => inFlight }));
    await sleep(1000);
    const stateRes = await evaluate(STATE_SCRIPT);
    Object.assign(result, JSON.parse(stateRes.result.value));
    const shot = await cdp.send("Page.captureScreenshot", { format: "png" }, sessionId);
    fs.writeFileSync(path.join(out, `${id}.${run}.png`), Buffer.from(shot.data, "base64"));
    result.ok = true;
  };

  const limit = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("page limit 60s exceeded")), PAGE_LIMIT_MS);
  });
  try {
    await Promise.race([work(), limit]);
  } catch (err) {
    result.error = String(err && err.message ? err.message : err);
  } finally {
    clearTimeout(timer);
    offs.forEach((off) => off());
    Object.assign(result, { misses: replay.misses, ms: Date.now() - start });
    if (page) await page.close();
    if (cdp) cdp.close();
    writeResult(out, id, run, result);
  }
  return result;
}

/** @param {{ endpoint: string, files: string[], out: string, runs?: number }} options @returns {Promise<object[]>} */
export async function captureAll({ endpoint, files, out, runs = 1 }) {
  fs.mkdirSync(out, { recursive: true });
  const results = [];
  for (const file of files) {
    let archive;
    try {
      archive = readArchive(file);
    } catch (err) {
      const id = path.basename(file).replace(/\.page\.gz$/, "");
      for (let run = 0; run < runs; run++) {
        results.push(writeResult(out, id, run, emptyResult(id, run, String(err.message || err))));
      }
      continue;
    }
    for (let run = 0; run < runs; run++) {
      results.push(await captureRun({ endpoint, archive, id: archive.id, out, run }));
    }
  }
  return results;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const opt = { type: "string" };
  const options = { endpoint: opt, out: opt, runs: opt };
  const { values, positionals } = parseArgs({ allowPositionals: true, options });
  const endpoint = values.endpoint || "";
  const out = values.out || "";
  const runs = Number(values.runs) || 1;
  if (!endpoint || !out || !positionals.length) {
    console.error("usage: capture.mjs --endpoint <ws> --out <dir> [--runs N] <archive>...");
    process.exit(2);
  }
  const results = await captureAll({ endpoint, files: positionals, out, runs });
  const failed = results.filter((r) => !r.ok).length;
  console.log(`${results.length} captures, ${failed} failed`);
  process.exit(failed ? 1 : 0);
}

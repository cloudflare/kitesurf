// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Record public pages into gzip archives for offline replay: one fresh page per
// URL, every response body captured, bot walls and empty shells rejected.

import { createHash } from "node:crypto";
import fs from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { writeArchive } from "./lib/archive.mjs";
import { connect } from "./lib/cdp.mjs";
import { USER_AGENT, VIEWPORT, openPage, waitUntilQuiet } from "./lib/page-setup.mjs";

const PAGE_LIMIT_MS = 60000;
const FEATURES =
  "webgl webgpu smil syncXhr serviceWorker webAudio webRtc sharedWorker moduleWorker".split(" ");
const DROP_HEADERS = new Set(
  "content-encoding content-length transfer-encoding alt-svc strict-transport-security".split(" "),
);
const BOT_RE =
  /just a moment|attention required|access denied|captcha|verify you are human|unusual traffic/i;
const BLOCK = { errorReason: "BlockedByClient" };

const PROBE = `(() => {
  const p = Object.fromEntries(${JSON.stringify(FEATURES)}.map((k) => [k, false])); window.__ksProbe = p;
  const gc = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (t, ...r) {
    if (t === 'webgl' || t === 'experimental-webgl' || t === 'webgl2') { p.webgl = true; this.__ksCtx = 'webgl'; }
    if (t === 'webgpu') { p.webgpu = true; this.__ksCtx = 'webgpu'; }
    return gc.call(this, t, ...r);
  };
  const wrap = (n, k, on) => { const O = window[n]; if (typeof O !== 'function') return;
    window[n] = class extends O { constructor(...a) { super(...a); if (!on || on(a)) p[k] = true; } }; };
  for (const [n, k] of [['SharedWorker', 'sharedWorker'], ['AudioContext', 'webAudio'], ['webkitAudioContext', 'webAudio'], ['RTCPeerConnection', 'webRtc']]) wrap(n, k);
  wrap('Worker', 'moduleWorker', (a) => !!a[1] && a[1].type === 'module');
  const sw = navigator.serviceWorker;
  if (sw && sw.register) { const reg = sw.register.bind(sw); sw.register = (...a) => { p.serviceWorker = true; return reg(...a); }; }
  const xo = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (m, u, a, ...r) { if (a === false) p.syncXhr = true; return xo.call(this, m, u, a, ...r); };
})();`;
const EVAL = `JSON.stringify((() => {
  const p = window.__ksProbe || {};
  const inView = (el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && r.right > 0 && r.bottom > 0 && r.left < ${VIEWPORT.width} && r.top < ${VIEWPORT.height}; };
  const vis = [], add = (n) => { if (!vis.includes(n)) vis.push(n); };
  for (const c of document.querySelectorAll('canvas')) if (inView(c) && c.__ksCtx) add(c.__ksCtx);
  for (const s of document.querySelectorAll('animate,animateTransform,animateMotion,set')) if (inView(s)) { add('smil'); break; }
  if (p.syncXhr) add('syncXhr');
  const text = document.body ? document.body.innerText : '';
  return { title: document.title, finalUrl: location.href, text, elements: document.querySelectorAll('*').length, features: p, visibleFeatures: vis };
})())`;

const sha256 = (text) => createHash("sha256").update(text).digest("hex");

const stripHash = (url) => {
  const u = new URL(url);
  u.hash = "";
  return u.href;
};

function pageId(url) {
  const u = new URL(url);
  const clean = `${u.hostname}${u.pathname}`.toLowerCase().replace(/[^a-z0-9]+/g, "-");
  return `${clean.replace(/^-+|-+$/g, "").slice(0, 48)}-${sha256(url).slice(0, 6)}`;
}

function readRows(file) {
  const rows = [];
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    const [rank, kind, url] = line.split("\t");
    if (url && Number.isInteger(Number(rank)))
      rows.push({ rank: Number(rank), kind, url: stripHash(url) });
  }
  return rows;
}

function rejectReason(main, state) {
  if (!main) return "no main document response";
  if (main.status !== 200) return `status ${main.status}`;
  const ct = main.headers.find((h) => h.name.toLowerCase() === "content-type");
  if (!ct || !/text\/html|application\/xhtml\+xml/i.test(ct.value))
    return `content-type ${ct?.value}`;
  if (state.elements < 30) return `elements ${state.elements}`;
  const text = state.text.replace(/\s+/g, " ").trim();
  if (text.length < 200) return `text ${text.length}`;
  return BOT_RE.test(state.title) || BOT_RE.test(text) ? "bot check" : null;
}

async function recordPage(cdp, row, outDir) {
  const page = await openPage(cdp, { epochMs: Date.now() });
  const { sessionId } = page;
  const send = (method, params) => cdp.send(method, params, sessionId);
  const responses = [];
  let inflight = 0;
  let off = () => {};
  const paused = async (params) => {
    const { requestId, request, responseStatusCode, responseHeaders, resourceType } = params;
    if (resourceType === "EventSource" || resourceType === "Media") {
      await send("Fetch.failRequest", { requestId, ...BLOCK }).catch(() => {});
      return;
    }
    const slot = responses.length;
    responses.push(null);
    const status = responseStatusCode ?? 0;
    const headers = (responseHeaders ?? [])
      .filter((h) => !DROP_HEADERS.has(h.name.toLowerCase()))
      .map((h) => ({ name: h.name, value: h.value }));
    let body = "";
    if (!(status >= 300 && status < 400)) {
      try {
        const r = await send("Fetch.getResponseBody", { requestId });
        body = r.base64Encoded ? r.body : Buffer.from(r.body ?? "", "utf8").toString("base64");
      } catch {
        body = "";
      }
    }
    const postHash = request.postData ? sha256(request.postData) : null;
    const entry = { method: request.method, url: request.url, postHash, status, headers, body };
    responses[slot] = { ...entry, type: resourceType };
    const cont = await send("Fetch.continueResponse", { requestId }).catch(() => null);
    if (cont === null) await send("Fetch.continueRequest", { requestId }).catch(() => {});
  };
  const work = (async () => {
    await send("Page.addScriptToEvaluateOnNewDocument", { source: PROBE });
    await send("Fetch.enable", { patterns: [{ urlPattern: "*", requestStage: "Response" }] });
    off = cdp.on("Fetch.requestPaused", (params, sid) => {
      if (sid !== sessionId) return;
      inflight++;
      void paused(params)
        .finally(() => inflight--)
        .catch(() => {});
    });
    await send("Page.navigate", { url: row.url });
    await waitUntilQuiet(cdp, sessionId, { pending: () => inflight });
    const res = await send("Runtime.evaluate", { expression: EVAL, returnByValue: true });
    if (typeof res.result?.value !== "string") throw new Error("state evaluation failed");
    const state = JSON.parse(res.result.value);
    const done = responses.filter(Boolean);
    const docs = done.filter((r) => r.type === "Document" && !(r.status >= 300 && r.status < 400));
    const reason = rejectReason(docs[docs.length - 1] ?? null, state);
    const id = pageId(row.url);
    if (reason) {
      fs.appendFileSync(join(outDir, "rejected.tsv"), `${id}\t${row.url}\t${reason}\n`);
      return false;
    }
    const features = Object.fromEntries(FEATURES.map((n) => [n, !!state.features?.[n]]));
    const path = join(outDir, `${id}.page.gz`);
    const archive = { v: 1, id, url: row.url };
    archive.finalUrl = stripHash(state.finalUrl);
    archive.userAgent = USER_AGENT;
    archive.epochMs = Date.now();
    archive.title = state.title;
    archive.features = features;
    archive.visibleFeatures = state.visibleFeatures;
    archive.responses = done;
    writeArchive(path, archive);
    const on = FEATURES.filter((n) => features[n]).join(",");
    const vis = FEATURES.filter((n) => state.visibleFeatures.includes(n)).join(",");
    const bytes = fs.statSync(path).size;
    const rowOut = [id, row.url, row.kind, row.rank, bytes, done.length, on, vis].join("\t");
    fs.appendFileSync(join(outDir, "index.tsv"), `${rowOut}\n`);
    return true;
  })();
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("page limit 60s")), PAGE_LIMIT_MS);
  });
  try {
    return await Promise.race([work, timeout]);
  } catch (error) {
    work.catch(() => {});
    const id = pageId(row.url);
    fs.appendFileSync(join(outDir, "rejected.tsv"), `${id}\t${row.url}\terror ${error.message}\n`);
    return false;
  } finally {
    clearTimeout(timer);
    off();
    await page.close().catch(() => {});
  }
}

async function main() {
  const str = { type: "string" };
  const opts = { endpoint: str, urls: str, out: str, count: str, concurrency: str };
  const { values } = parseArgs({ options: opts });
  const count = Number(values.count);
  const concurrency = Number(values.concurrency ?? 6);
  if (!values.endpoint || !values.urls || !values.out || !Number.isInteger(count) || count < 1) {
    throw new Error("usage: node record.mjs --endpoint <ws> --urls urls.tsv --out <dir> --count N");
  }
  const outDir = values.out;
  fs.mkdirSync(outDir, { recursive: true });
  let recorded = fs.readdirSync(outDir).filter((f) => f.endsWith(".page.gz")).length;
  const exists = (row) => fs.existsSync(join(outDir, `${pageId(row.url)}.page.gz`));
  const queue = readRows(values.urls).filter((row) => !exists(row));
  const cdp = await connect(values.endpoint);
  let next = 0;
  const worker = async () => {
    while (recorded < count && next < queue.length) {
      const row = queue[next++];
      if (exists(row)) continue;
      recorded++;
      if (await recordPage(cdp, row, outDir)) console.log(`ok ${row.url} (${recorded}/${count})`);
      else recorded--;
    }
  };
  try {
    await Promise.all(Array.from({ length: Math.min(concurrency, queue.length || 1) }, worker));
  } finally {
    await cdp.close();
  }
  console.log(`done: ${recorded} archives in ${outDir}`);
}

await main();

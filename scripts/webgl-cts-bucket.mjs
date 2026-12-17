// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hermetic Khronos WebGL CTS bucket runner for Bazel and bazelflare.
// Emits deterministic JSON (sorted by test path, without timings, ports, or host paths).

import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, extname, posix, relative, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

import { startEngine } from "../packages/engine-server/server.mjs";
import { expandTestList, selectBucketTests, withWebglVersion } from "./webgl-cts-shared.mjs";

const MIME = {
  ".bin": "application/octet-stream",
  ".css": "text/css; charset=utf-8",
  ".gif": "image/gif",
  ".html": "text/html; charset=utf-8",
  ".jpeg": "image/jpeg",
  ".jpg": "image/jpeg",
  ".js": "application/javascript; charset=utf-8",
  ".json": "application/json",
  ".mjs": "application/javascript; charset=utf-8",
  ".mp4": "video/mp4",
  ".ogv": "video/ogg",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".test": "text/plain; charset=utf-8",
  ".txt": "text/plain; charset=utf-8",
  ".vert": "text/plain; charset=utf-8",
  ".frag": "text/plain; charset=utf-8",
  ".webm": "video/webm",
};

const SYNC_TEXT_EXTS = new Set([".frag", ".glsl", ".test", ".txt", ".vert"]);

const HARNESS_HOOK = `(() => {
  const res = (window.__cts = { pass: 0, fail: 0, skip: 0, done: false, fails: [], errs: [] });
  window.addEventListener("error", (e) => {
    if (res.errs.length < 8) res.errs.push(String(e.message || e).slice(0, 180));
  });
  window.addEventListener("unhandledrejection", (e) => {
    if (res.errs.length < 8) res.errs.push(("rej:" + String(e.reason || e)).slice(0, 180));
  });
  window.webglTestHarness = {
    reportResults(type, success, msg, skipped) {
      if (skipped) { res.skip++; return; }
      if (success) { res.pass++; return; }
      res.fail++;
      if (res.fails.length < 8) res.fails.push(String(msg || "").slice(0, 180));
    },
    notifyFinished() {
      res.done = true;
    },
  };
  // Bridge sync XHR (unsupported in workerd) for preloaded CTS shader/test text assets.
  const NativeXHR = window.XMLHttpRequest;
  if (NativeXHR) {
    const origOpen = NativeXHR.prototype.open;
    const origSend = NativeXHR.prototype.send;
    NativeXHR.prototype.open = function(method, url, async) {
      this.__ctsSyncUrl = async === false ? String(url || "") : null;
      return origOpen.apply(this, arguments);
    };
    NativeXHR.prototype.send = function() {
      const files = window.__ctsSyncFiles;
      if (this.__ctsSyncUrl && files) {
        let key = this.__ctsSyncUrl;
        try { key = new URL(key, location.href).pathname; } catch {}
        if (Object.prototype.hasOwnProperty.call(files, key)) {
          const text = files[key];
          Object.defineProperty(this, "readyState", { configurable: true, value: 4 });
          Object.defineProperty(this, "status", { configurable: true, value: 200 });
          Object.defineProperty(this, "responseText", { configurable: true, value: text });
          Object.defineProperty(this, "response", { configurable: true, value: text });
          return;
        }
      }
      return origSend.apply(this, arguments);
    };
  }
})();`;

const STATE_EXPR =
  "JSON.stringify(window.__cts ? { ...window.__cts, done: window.__cts.done || !!window._didNotifyFinishedToHarness } : null)";

function parseArgs(argv) {
  const opts = {
    bucket: "bucket",
    ctsRoot: "",
    dist: "",
    engines: 2,
    out: "",
    prefixes: [],
    restartEvery: 40,
    shard: "0/1",
    timeoutMs: 10_000,
    version: 2,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = () => argv[++i];
    if (arg === "--cts-list") opts.ctsRoot = dirname(resolve(next()));
    else if (arg === "--cts-root") opts.ctsRoot = resolve(next());
    else if (arg === "--dist") opts.dist = resolve(next());
    else if (arg === "--out") opts.out = resolve(next());
    else if (arg === "--bucket") opts.bucket = next();
    else if (arg === "--version") opts.version = Number.parseInt(next(), 10);
    else if (arg === "--prefix") opts.prefixes.push(next());
    else if (arg === "--shard") opts.shard = next();
    else if (arg === "--timeout") opts.timeoutMs = Number.parseInt(next(), 10);
    else if (arg === "--restart-every") opts.restartEvery = Number.parseInt(next(), 10);
    else if (arg === "-j" || arg === "--engines") opts.engines = Number.parseInt(next(), 10);
    else throw new Error(`unknown option: ${arg}`);
  }
  if (!opts.ctsRoot || !opts.dist || !opts.out) {
    throw new Error("required: --cts-list/--cts-root, --dist, and --out");
  }
  return opts;
}

function loadClosureGraph(ctsRoot) {
  const provideToPath = new Map();
  const pathToDeps = new Map();
  const depFiles = [
    resolve(ctsRoot, "closure-library/closure/goog/deps.js"),
    resolve(ctsRoot, "deqp/deqp-deps.js"),
  ];
  const googBase = "closure-library/closure/goog";
  const lineRe = /goog\.addDependency\(\s*'([^']+)'\s*,\s*\[([^\]]*)\]\s*,\s*\[([^\]]*)\]/g;
  const parseList = (raw) => [...raw.matchAll(/'([^']+)'/g)].map((m) => m[1]);
  for (const depFile of depFiles) {
    if (!existsSync(depFile)) continue;
    const text = readFileSync(depFile, "utf8");
    for (const m of text.matchAll(lineRe)) {
      const urlPath = "/" + posix.normalize(posix.join(googBase, m[1]));
      const provides = parseList(m[2]);
      const requires = parseList(m[3]);
      for (const sym of provides) provideToPath.set(sym, urlPath);
      pathToDeps.set(urlPath, requires);
    }
  }
  return { pathToDeps, provideToPath };
}

function resolveClosureScripts(html, graph) {
  const needed = [...html.matchAll(/goog\.require\(\s*['"]([^'"]+)['"]\s*\)/g)].map((m) => m[1]);
  if (needed.length === 0) return [];
  const visited = new Set();
  const ordered = [];
  const visit = (sym) => {
    const path = graph.provideToPath.get(sym);
    if (!path || visited.has(path)) return;
    visited.add(path);
    for (const dep of graph.pathToDeps.get(path) || []) visit(dep);
    ordered.push(path);
  };
  for (const sym of needed) visit(sym);
  return ordered;
}

function collectTextAssets(dir, ctsRoot, out) {
  if (!existsSync(dir)) return;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isFile()) continue;
    if (!SYNC_TEXT_EXTS.has(extname(entry.name).toLowerCase())) continue;
    const full = resolve(dir, entry.name);
    if (statSync(full).size > 512 * 1024) continue;
    const urlPath = "/" + relative(ctsRoot, full).replaceAll("\\", "/");
    out[urlPath] = readFileSync(full, "utf8");
  }
}

function loadSharedResources(ctsRoot) {
  const out = {};
  collectTextAssets(resolve(ctsRoot, "resources"), ctsRoot, out);
  return out;
}

function buildPageHtml(filePath, ctsRoot, sharedResources, closureGraph) {
  const html = readFileSync(filePath, "utf8");
  const syncFiles = { ...sharedResources };
  collectTextAssets(dirname(filePath), ctsRoot, syncFiles);
  const preload = JSON.stringify(syncFiles).replace(/</g, "\\u003c");
  const headScript = `<script>window.__ctsSyncFiles=${preload};${HARNESS_HOOK}</script>`;
  let patched = /<head[^>]*>/i.test(html)
    ? html.replace(/<head[^>]*>/i, (match) => match + headScript)
    : headScript + html;
  const closureScripts = resolveClosureScripts(patched, closureGraph);
  if (closureScripts.length > 0) {
    const tags = closureScripts.map((src) => `<script src="${src}"></script>`).join("\n");
    patched = patched.replace(
      /<script[^>]*>\s*goog\.require\([^)]*\)\s*;?\s*<\/script>/i,
      (match) => `${tags}\n${match}`,
    );
  }
  return patched;
}

function startStaticServer(ctsRoot) {
  const sharedResources = loadSharedResources(ctsRoot);
  const closureGraph = loadClosureGraph(ctsRoot);
  const server = createServer((req, res) => {
    const rawUrl = (req.url || "/").split("?")[0];
    let decoded = rawUrl;
    try {
      decoded = decodeURIComponent(rawUrl);
    } catch {
      res.writeHead(400);
      res.end("bad request");
      return;
    }
    const filePath = resolve(ctsRoot, `.${decoded}`);
    if (
      !filePath.startsWith(ctsRoot) ||
      !existsSync(filePath) ||
      statSync(filePath).isDirectory()
    ) {
      res.writeHead(404);
      res.end("not found");
      return;
    }
    const ext = extname(filePath).toLowerCase();
    res.writeHead(200, {
      "Access-Control-Allow-Origin": "*",
      "Content-Type": MIME[ext] || "application/octet-stream",
    });
    if (ext === ".html") {
      res.end(buildPageHtml(filePath, ctsRoot, sharedResources, closureGraph));
      return;
    }
    res.end(readFileSync(filePath));
  });
  return new Promise((resolveServer, rejectServer) => {
    server.once("error", rejectServer);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        rejectServer(new Error("failed to bind CTS HTTP server"));
        return;
      }
      resolveServer({ port: addr.port, server });
    });
  });
}

function connectCdp(wsUrl, onEvent) {
  return new Promise((resolveConn, rejectConn) => {
    const ws = new WebSocket(wsUrl);
    let nextId = 1;
    const pending = new Map();
    const openTimer = setTimeout(() => rejectConn(new Error("ws-open-timeout")), 10_000);
    ws.addEventListener("open", () => {
      clearTimeout(openTimer);
      resolveConn({
        close() {
          try {
            ws.close();
          } catch {}
        },
        send(method, params = {}, timeoutMs = 15_000) {
          return new Promise((resolveCmd, rejectCmd) => {
            const id = nextId++;
            const timer = setTimeout(() => {
              pending.delete(id);
              rejectCmd(new Error(`timeout:${method}`));
            }, timeoutMs);
            pending.set(id, {
              reject: (err) => {
                clearTimeout(timer);
                rejectCmd(err);
              },
              resolve: (val) => {
                clearTimeout(timer);
                resolveCmd(val);
              },
            });
            ws.send(JSON.stringify({ id, method, params }));
          });
        },
      });
    });
    ws.addEventListener("error", (err) => {
      clearTimeout(openTimer);
      rejectConn(err);
    });
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.method && onEvent) {
        onEvent(msg);
        return;
      }
      if (!msg.id || !pending.has(msg.id)) return;
      const entry = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) entry.reject(new Error(msg.error.message));
      else entry.resolve(msg.result);
    });
  });
}

async function pollHarness(cdp, timeoutMs, cdpErrors) {
  let state = null;
  let lastCount = -1;
  let lastChange = Date.now();
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ev = await cdp
      .send("Runtime.evaluate", { expression: STATE_EXPR, returnByValue: true }, 4000)
      .catch(() => null);
    if (ev?.result?.value) {
      state = JSON.parse(ev.result.value);
      if (state?.done) return state;
      const count = (state?.pass || 0) + (state?.fail || 0) + (state?.skip || 0);
      if (count !== lastCount) {
        lastCount = count;
        lastChange = Date.now();
      }
      if (cdpErrors.length > 0 && Date.now() - lastChange > 800) return state;
    }
    await sleep(50);
  }
  return state;
}

function sanitizeMessage(text) {
  return String(text || "")
    .replace(/http:\/\/127\.0\.0\.1:\d+/g, "http://127.0.0.1:PORT")
    .slice(0, 180);
}

function toRecord(testPath, state, cdpErrors) {
  const errs = [...(state?.errs || []), ...cdpErrors].map(sanitizeMessage).slice(0, 8);
  if (!state || !state.done) {
    return {
      errs,
      fail: state?.fail || 0,
      fails: (state?.fails || []).map(sanitizeMessage),
      pass: state?.pass || 0,
      skip: state?.skip || 0,
      status: errs.length > 0 ? "fail" : "timeout",
      test: testPath,
    };
  }
  if (state.fail === 0 && errs.length === 0) {
    return {
      pass: state.pass,
      skip: state.skip,
      status: "pass",
      test: testPath,
    };
  }
  return {
    errs,
    fail: state.fail,
    fails: state.fails.map(sanitizeMessage),
    pass: state.pass,
    skip: state.skip,
    status: "fail",
    test: testPath,
  };
}

async function launchEngine(dist) {
  return startEngine({
    dist,
    port: 0,
    vars: {
      KITESURF_ALLOW_PRIVATE_NETWORK: "1",
      KITESURF_NATIVE_EVAL: "1",
    },
  });
}

async function runPage(enginePort, httpPort, testPath, pageId, opts) {
  const url = `http://127.0.0.1:${httpPort}/${withWebglVersion(testPath, opts.version)}`;
  const cdpErrors = [];
  const cdp = await connectCdp(`ws://127.0.0.1:${enginePort}/devtools/page/${pageId}`, (msg) => {
    if (msg.method !== "Runtime.exceptionThrown") return;
    const details = msg.params?.exceptionDetails;
    const desc = details?.exception?.description || details?.text || "uncaught page exception";
    if (cdpErrors.length < 8) cdpErrors.push(String(desc).split("\n")[0]);
  });
  try {
    await cdp.send("Runtime.enable");
    await cdp.send("Page.enable");
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      deviceScaleFactor: 1,
      height: 512,
      mobile: false,
      width: 512,
    });
    await cdp.send("Page.navigate", { url }, opts.timeoutMs);
    const state = await pollHarness(cdp, opts.timeoutMs, cdpErrors);
    return toRecord(testPath, state, cdpErrors);
  } finally {
    cdp.close();
  }
}

async function runWorker(workerId, queue, httpPort, opts, results) {
  let engine = await launchEngine(opts.dist);
  let ran = 0;
  try {
    while (queue.length > 0) {
      const testPath = queue.shift();
      if (ran > 0 && opts.restartEvery > 0 && ran % opts.restartEvery === 0) {
        await engine.miniflare.dispose().catch(() => {});
        engine = await launchEngine(opts.dist);
      }
      ran++;
      try {
        const record = await runPage(
          Number(engine.url.port),
          httpPort,
          testPath,
          `cts-${workerId}-${ran}`,
          opts,
        );
        results.push(record);
      } catch (err) {
        results.push({
          error: sanitizeMessage(err?.message || err),
          status: "error",
          test: testPath,
        });
        await engine.miniflare.dispose().catch(() => {});
        engine = await launchEngine(opts.dist);
      }
    }
  } finally {
    await engine.miniflare.dispose().catch(() => {});
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const [shardIdx, shardCount] = opts.shard.split("/").map((n) => Number.parseInt(n, 10));
  const allTests = expandTestList(opts.ctsRoot, "00_test_list.txt", opts.version);
  const tests = selectBucketTests(allTests, opts.prefixes, shardIdx, shardCount);

  const { port: httpPort, server } = await startStaticServer(opts.ctsRoot);
  const results = [];
  try {
    const queue = [...tests];
    const workerCount = Math.max(1, Math.min(opts.engines, tests.length || 1));
    await Promise.all(
      Array.from({ length: workerCount }, (_, id) => runWorker(id, queue, httpPort, opts, results)),
    );
  } finally {
    server.close();
  }

  results.sort((a, b) => a.test.localeCompare(b.test));
  const summary = {
    bucket: opts.bucket,
    error: 0,
    failed: 0,
    passed: 0,
    results,
    subFail: 0,
    subPass: 0,
    timeout: 0,
    total: results.length,
    version: opts.version,
  };
  for (const r of results) {
    if (r.status === "pass") summary.passed++;
    else if (r.status === "fail") summary.failed++;
    else if (r.status === "timeout") summary.timeout++;
    else summary.error++;
    summary.subPass += r.pass || 0;
    summary.subFail += r.fail || 0;
  }

  mkdirSync(dirname(opts.out), { recursive: true });
  writeFileSync(opts.out, JSON.stringify(summary, null, 2) + "\n");
}

await main();

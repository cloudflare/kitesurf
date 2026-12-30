// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { availableParallelism, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { getHeapSpaceStatistics } from "node:v8";
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";

const METRICS = [
  "wrapper",
  "attributes",
  "classList",
  "children",
  "childNodes",
  "dataset",
  "styleRead",
  "styleWritten",
  "onclick",
  "listener",
];
const DEFAULT_COUNT = 2000;
const MAX_WORKERS = 4;

// Exclude read-only, code and trusted spaces so JIT code never inflates element sizes.
function dataHeapUsed() {
  let bytes = 0;
  for (const space of getHeapSpaceStatistics()) {
    if (
      space.space_name === "read_only_space" ||
      /^(?:shared_)?(?:code|trusted)_/.test(space.space_name)
    ) {
      continue;
    }
    bytes += space.space_used_size;
  }
  return bytes;
}

async function settle() {
  globalThis.gc();
  await new Promise((r) => setImmediate(r));
  globalThis.gc();
  await new Promise((r) => setImmediate(r));
  globalThis.gc();
  return dataHeapUsed();
}

function parseCli(args) {
  let count = DEFAULT_COUNT;
  const rest = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--count") {
      count = Number(args[++i]);
      if (!Number.isInteger(count) || count <= 0) {
        throw new Error(`invalid --count: ${args[i]}`);
      }
    } else {
      rest.push(args[i]);
    }
  }
  if (rest.length !== 2) {
    throw new Error("usage: shim-bytes.mjs [--count N] <coreDir> <shimDir>");
  }
  return { count, coreDir: rest[0], shimDir: rest[1] };
}

async function runWorker({ metric, count, staged, wasmModule }) {
  if (typeof globalThis.gc !== "function") throw new Error("run with node --expose-gc");
  if (!METRICS.includes(metric)) throw new Error(`unknown metric ${metric}`);
  const core = await import(pathToFileURL(join(staged, "core.js")).href);
  const shim = await import(pathToFileURL(join(staged, "dom-shim.js")).href);
  core.initSync({ module: wasmModule });
  const doc = new core.DomHandle("<!doctype html><div id='stage'></div>", "https://example.test/");
  const built = shim.buildDocument(doc, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
  });
  const { document } = built;
  const stage = document.getElementById("stage");

  let handlerCalls = 0;
  function sharedHandler() {
    handlerCalls += 1;
  }

  const metrics = {
    wrapper: {
      prepare: null,
      touch: null,
      verify({ root, n }) {
        if (root.childElementCount !== 2 * n) throw new Error("wrapper: wrong child count");
      },
    },
    attributes: {
      prepare(el) {
        el.setAttribute("data-a", "1");
        el.setAttribute("title", "x");
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].attributes.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== 2 * n) throw new Error("attributes: wrong count");
      },
    },
    classList: {
      prepare(el) {
        el.setAttribute("class", "a b");
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].classList.contains("a") ? 1 : 0;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== n) throw new Error("classList: wrong count");
      },
    },
    children: {
      prepare(el) {
        el.appendChild(document.createElement("span"));
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].children.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== n) throw new Error("children: wrong count");
      },
    },
    childNodes: {
      prepare(el) {
        el.appendChild(document.createTextNode("x"));
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].childNodes.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== n) throw new Error("childNodes: wrong count");
      },
    },
    dataset: {
      prepare(el) {
        el.setAttribute("data-a", "1");
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].dataset.a.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== n) throw new Error("dataset: wrong count");
      },
    },
    styleRead: {
      prepare(el) {
        el.setAttribute("style", "color: red");
      },
      touch(els, start, end) {
        let sum = 0;
        for (let i = start; i < end; i++) sum += els[i].style.color.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== 3 * n) throw new Error("styleRead: wrong count");
      },
    },
    styleWritten: {
      prepare: null,
      touch(els, start, end) {
        for (let i = start; i < end; i++) els[i].style.color = "blue";
      },
      verify({ els, n }) {
        if (els[n].style.color !== "blue") throw new Error("styleWritten: wrong color");
      },
    },
    onclick: {
      prepare: null,
      touch(els, start, end) {
        for (let i = start; i < end; i++) els[i].onclick = sharedHandler;
      },
      verify({ els, n }) {
        if (els[n].onclick !== sharedHandler) throw new Error("onclick: wrong handler");
      },
    },
    listener: {
      prepare: null,
      touch(els, start, end) {
        for (let i = start; i < end; i++) els[i].addEventListener("click", sharedHandler);
      },
      verify({ els, n }) {
        const before = handlerCalls;
        els[n].dispatchEvent(new built.Event("click"));
        if (handlerCalls !== before + 1) throw new Error("listener: handler not called");
      },
    },
  };

  const root = document.createElement("div");
  stage.appendChild(root);
  const els = new Array(2 * count).fill(null);
  const def = metrics[metric];
  let before;
  let after;
  let sum;
  // Measure the settled n-to-2n live delta so warm-up metadata and Map growth stay steady.
  if (metric === "wrapper") {
    for (let i = 0; i < count; i++) {
      const el = document.createElement("div");
      root.appendChild(el);
      els[i] = el;
    }
    before = await settle();
    for (let i = count; i < 2 * count; i++) {
      const el = document.createElement("div");
      root.appendChild(el);
      els[i] = el;
    }
    after = await settle();
  } else {
    for (let i = 0; i < 2 * count; i++) {
      const el = document.createElement("div");
      def.prepare?.(el);
      root.appendChild(el);
      els[i] = el;
    }
    def.touch(els, 0, count);
    before = await settle();
    sum = def.touch(els, count, 2 * count);
    after = await settle();
  }
  def.verify({ sum, els, root, n: count });
  const bytes = Math.round(((after - before) / count) * 10) / 10;
  doc.free();
  parentPort.postMessage(bytes);
}

async function runMain(args) {
  if (typeof globalThis.gc !== "function") throw new Error("run with node --expose-gc");
  const { count, coreDir, shimDir } = parseCli(args);
  for (const file of [
    resolve(coreDir, "kitesurf_core_bg.wasm"),
    resolve(coreDir, "kitesurf_core.glue.js"),
    resolve(shimDir, "dom-shim.js"),
  ]) {
    if (!existsSync(file)) throw new Error(`missing ${file}`);
  }
  const staged = mkdtempSync(join(process.env.TEST_TMPDIR || tmpdir(), "kitesurf-shim-bytes-"));
  try {
    writeFileSync(join(staged, "package.json"), '{"type":"module"}');
    copyFileSync(resolve(coreDir, "kitesurf_core.glue.js"), join(staged, "core.js"));
    copyFileSync(resolve(shimDir, "dom-shim.js"), join(staged, "dom-shim.js"));
    copyFileSync(
      resolve(import.meta.dirname, "shim-internal-state.mjs"),
      join(staged, "internal-state.js"),
    );
    const wasmModule = new WebAssembly.Module(
      readFileSync(resolve(coreDir, "kitesurf_core_bg.wasm")),
    );
    const concurrency = Math.min(MAX_WORKERS, Math.max(1, availableParallelism()));
    const results = {};
    let next = 0;
    async function workerLoop() {
      while (next < METRICS.length) {
        const metric = METRICS[next++];
        results[metric] = await new Promise((resolveMetric, rejectMetric) => {
          const worker = new Worker(new URL(import.meta.url), {
            workerData: { metric, count, staged, wasmModule },
          });
          let value;
          worker.on("message", (v) => {
            value = v;
          });
          worker.on("error", rejectMetric);
          worker.on("exit", (code) => {
            if (code !== 0) {
              rejectMetric(new Error(`shim-bytes probe failed for ${metric} (exit ${code})`));
            } else if (value === undefined) {
              rejectMetric(new Error(`shim-bytes probe returned no result for ${metric}`));
            } else {
              resolveMetric(value);
            }
          });
        });
      }
    }
    await Promise.all(Array.from({ length: concurrency }, workerLoop));
    const ordered = Object.fromEntries(METRICS.map((m) => [m, results[m]]));
    console.log(JSON.stringify(ordered));
  } finally {
    rmSync(staged, { recursive: true, force: true });
  }
}

if (!isMainThread) {
  await runWorker(workerData);
} else {
  await runMain(process.argv.slice(2));
}

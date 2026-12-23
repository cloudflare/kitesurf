// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { getHeapStatistics } from "node:v8";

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
const WARMUP = 32;
const COUNT = 2000;

function runParent(coreDir, shimDir) {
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
    const results = {};
    for (const metric of METRICS) {
      const child = spawnSync(
        process.execPath,
        [
          "--expose-gc",
          resolve(import.meta.dirname, "shim-bytes.mjs"),
          "--metric",
          metric,
          coreDir,
          staged,
        ],
        { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
      );
      if (child.error) throw child.error;
      if (child.stderr) process.stderr.write(child.stderr);
      if (child.status !== 0) throw new Error(`shim-bytes probe failed for ${metric}`);
      results[metric] = JSON.parse(child.stdout);
    }
    console.log(JSON.stringify(results));
  } finally {
    rmSync(staged, { recursive: true, force: true });
  }
}

async function runChild(metric, coreDir, staged) {
  if (typeof globalThis.gc !== "function") throw new Error("run with node --expose-gc");
  if (!METRICS.includes(metric)) throw new Error(`unknown metric ${metric}`);
  const core = await import(pathToFileURL(join(staged, "core.js")).href);
  const shim = await import(pathToFileURL(join(staged, "dom-shim.js")).href);
  core.initSync({
    module: new WebAssembly.Module(readFileSync(resolve(coreDir, "kitesurf_core_bg.wasm"))),
  });
  const doc = new core.DomHandle("<!doctype html><div id='stage'></div>", "https://example.test/");
  const built = shim.buildDocument(doc, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
  });
  const { document } = built;
  const stage = document.getElementById("stage");

  async function settle() {
    globalThis.gc();
    await new Promise((r) => setImmediate(r));
    globalThis.gc();
    await new Promise((r) => setImmediate(r));
    globalThis.gc();
    return getHeapStatistics().used_heap_size;
  }

  let handlerCalls = 0;
  function sharedHandler() {
    handlerCalls += 1;
  }
  function roundTenth(delta) {
    return Math.round((delta / COUNT) * 10) / 10;
  }

  const metrics = {
    wrapper: {
      prepare: null,
      touch: null,
      verify({ root, n }) {
        if (root.childElementCount !== n) throw new Error("wrapper: wrong child count");
      },
    },
    attributes: {
      prepare(el) {
        el.setAttribute("data-a", "1");
        el.setAttribute("title", "x");
      },
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].attributes.length;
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
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].classList.contains("a") ? 1 : 0;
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
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].children.length;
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
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].childNodes.length;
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
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].dataset.a.length;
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
      touch(els) {
        let sum = 0;
        for (let i = 0; i < els.length; i++) sum += els[i].style.color.length;
        return sum;
      },
      verify({ sum, n }) {
        if (sum !== 3 * n) throw new Error("styleRead: wrong count");
      },
    },
    styleWritten: {
      prepare: null,
      touch(els) {
        for (let i = 0; i < els.length; i++) els[i].style.color = "blue";
      },
      verify({ els }) {
        if (els[0].style.color !== "blue") throw new Error("styleWritten: wrong color");
      },
    },
    onclick: {
      prepare: null,
      touch(els) {
        for (let i = 0; i < els.length; i++) els[i].onclick = sharedHandler;
      },
      verify({ els }) {
        if (els[0].onclick !== sharedHandler) throw new Error("onclick: wrong handler");
      },
    },
    listener: {
      prepare: null,
      touch(els) {
        for (let i = 0; i < els.length; i++) els[i].addEventListener("click", sharedHandler);
      },
      verify({ els }) {
        const before = handlerCalls;
        els[0].dispatchEvent(new built.Event("click"));
        if (handlerCalls !== before + 1) throw new Error("listener: handler not called");
      },
    },
  };

  async function measure(metric, n) {
    const root = document.createElement("div");
    stage.appendChild(root);
    const els = new Array(n).fill(null);
    const def = metrics[metric];
    let before;
    let after;
    if (metric === "wrapper") {
      before = await settle();
      for (let i = 0; i < n; i++) {
        const el = document.createElement("div");
        root.appendChild(el);
        els[i] = el;
      }
      after = await settle();
      def.verify({ root, els, n });
    } else {
      for (let i = 0; i < n; i++) {
        const el = document.createElement("div");
        def.prepare?.(el);
        root.appendChild(el);
        els[i] = el;
      }
      before = await settle();
      const sum = def.touch(els);
      after = await settle();
      def.verify({ sum, els, root, n });
    }
    const bytes = roundTenth(after - before);
    if (root.parentNode === stage) stage.removeChild(root);
    els.length = 0;
    shim.sweepDetachedWrappers();
    await settle();
    return bytes;
  }

  await measure(metric, WARMUP);
  const bytes = await measure(metric, COUNT);
  doc.free();
  console.log(JSON.stringify(bytes));
}

const args = process.argv.slice(2);
if (args[0] === "--metric") {
  const [, metric, coreDir, staged] = args;
  await runChild(metric, coreDir, staged);
} else {
  const [coreDir, shimDir] = args;
  runParent(coreDir, shimDir);
}

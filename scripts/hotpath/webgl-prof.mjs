// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import inspector from "node:inspector/promises";
import { registerHooks } from "node:module";
import os from "node:os";
import { dirname, join, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { pathToFileURL } from "node:url";

const ENFORCE_FLAG = "--wasm-enforce-bounds-checks";

function respawnWithEnforcedBounds() {
  if (process.execArgv.includes(ENFORCE_FLAG)) return false;
  const res = spawnSync(
    process.execPath,
    [ENFORCE_FLAG, ...process.execArgv, ...process.argv.slice(1)],
    { stdio: "inherit" },
  );
  process.exit(res.status ?? 1);
}

function probePerfStat() {
  const res = spawnSync("perf", ["stat", "-e", "cycles,instructions", "true"], {
    encoding: "utf8",
  });
  return {
    available: res.status === 0,
    stderr: (res.stderr || "").trim().slice(0, 240),
  };
}

function summarizeProfile(profile, totalMs) {
  const nodes = new Map(profile.nodes.map((node) => [node.id, node]));
  const selfHits = new Map();
  let totalHits = 0;
  for (const id of profile.samples || []) {
    totalHits++;
    const node = nodes.get(id);
    if (!node) continue;
    const name = node.callFrame.functionName || "(anonymous)";
    const url = node.callFrame.url || "";
    const key = url.startsWith("wasm://") ? name : `[js] ${name}`;
    selfHits.set(key, (selfHits.get(key) || 0) + 1);
  }
  const top = [...selfHits.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 15)
    .map(([name, hits]) => ({
      name,
      hits,
      pct: totalHits ? (100 * hits) / totalHits : 0,
      ms: totalHits ? (totalMs * hits) / totalHits : 0,
    }));
  return { totalHits, top };
}

async function profileCase(session, entry, warmupMs, sampleMs) {
  const state = entry.setup();
  const warmEnd = performance.now() + warmupMs;
  let warmIters = 0;
  while (warmIters < 3 || performance.now() < warmEnd) {
    entry.run(state);
    warmIters++;
  }
  if (state.verify) state.verify();

  await session.post("Profiler.start");
  const t0 = performance.now();
  const sampleEnd = t0 + sampleMs;
  let iters = 0;
  while (iters < 5 || performance.now() < sampleEnd) {
    entry.run(state);
    iters++;
  }
  const elapsedMs = performance.now() - t0;
  const { profile } = await session.post("Profiler.stop");
  if (entry.verify) entry.verify(state);
  const msPerIter = elapsedMs / iters;
  const { totalHits, top } = summarizeProfile(profile, msPerIter);
  return { name: entry.name, warmIters, iters, elapsedMs, msPerIter, totalHits, top };
}

async function main() {
  respawnWithEnforcedBounds();
  const [wasmArg, filterArg] = process.argv.slice(2);
  if (!wasmArg) throw new Error("usage: webgl-prof.mjs <kitesurf_core_bg.wasm> [case-substr]");
  const wasmPath = resolve(wasmArg);
  const gluePath = join(dirname(wasmPath), "kitesurf_core.glue.js");
  globalThis.__ks_state = {
    fetchResource() {},
    cancelResource() {},
    consoleLog() {},
  };
  const glueUrl = pathToFileURL(gluePath).href;
  registerHooks({
    resolve(specifier, context, nextResolve) {
      if (specifier === "./core.js") return { url: glueUrl, shortCircuit: true };
      return nextResolve(specifier, context);
    },
  });
  const core = await import(glueUrl);
  const exports = core.initSync({ module: new WebAssembly.Module(readFileSync(wasmPath)) });
  const { registerWebglCases } = await import("./webgl-cases.mjs");

  const cases = [];
  registerWebglCases({
    run(name, fn, opts) {
      if (!filterArg || name.includes(filterArg)) {
        cases.push({ name, run: fn, setup: opts.setup, verify: opts.verify });
      }
    },
  });

  const session = new inspector.Session();
  session.connect();
  await session.post("Profiler.enable");
  await session.post("Profiler.setSamplingInterval", { interval: 100 });

  const results = [];
  for (const entry of cases) {
    const row = await profileCase(session, entry, 200, 600);
    results.push(row);
    const topStr = row.top
      .slice(0, 4)
      .map((item) => `${item.name.replace(/^wasm-function\[\d+\]:/, "")}:${item.pct.toFixed(1)}%`)
      .join(", ");
    console.log(
      `${row.name.padEnd(26)} ${row.msPerIter.toFixed(2).padStart(7)} ms/it (${String(row.iters).padStart(4)} it) | ${topStr}`,
    );
  }
  session.disconnect();

  const globalMs = new Map();
  const globalCases = new Map();
  let totalCaseMs = 0;
  for (const row of results) {
    totalCaseMs += row.msPerIter;
    for (const item of row.top) {
      globalMs.set(item.name, (globalMs.get(item.name) || 0) + item.ms);
      globalCases.set(item.name, (globalCases.get(item.name) || 0) + 1);
    }
  }
  const globalTop = [...globalMs.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 40)
    .map(([name, ms]) => ({
      name,
      ms,
      pctOfCorpus: totalCaseMs ? (100 * ms) / totalCaseMs : 0,
      cases: globalCases.get(name) || 0,
    }));

  const report = {
    environment: {
      cpuModel: os.cpus()[0]?.model || "unknown",
      arch: process.arch,
      v8Version: process.versions.v8,
      nodeVersion: process.versions.node,
      execArgv: process.execArgv,
      wasmBytes: readFileSync(wasmPath).byteLength,
      peakWasmMemBytes: exports.memory?.buffer?.byteLength ?? 0,
      perfStat: probePerfStat(),
    },
    totalCaseMs,
    globalTop,
    cases: results,
  };
  if (process.env.TEST_UNDECLARED_OUTPUTS_DIR) {
    writeFileSync(
      join(process.env.TEST_UNDECLARED_OUTPUTS_DIR, "webgl-prof.json"),
      JSON.stringify(report, null, 2),
    );
  }
  console.log(`\nCPU: ${report.environment.cpuModel} | V8: ${report.environment.v8Version}`);
  console.log(
    `Wasm: ${(report.environment.wasmBytes / 1048576).toFixed(2)} MiB | Peak linear mem: ${(report.environment.peakWasmMemBytes / 1048576).toFixed(2)} MiB`,
  );
  console.log(
    `perf stat available: ${report.environment.perfStat.available} (${report.environment.perfStat.stderr})`,
  );
  console.log(`\nTOP 25 GLOBAL SELF-TIME FUNCTIONS (corpus sum ${totalCaseMs.toFixed(2)} ms):`);
  for (const item of globalTop.slice(0, 25)) {
    console.log(
      `${item.ms.toFixed(2).padStart(7)} ms (${item.pctOfCorpus.toFixed(1).padStart(4)}%, ${String(item.cases).padStart(2)}c)  ${item.name}`,
    );
  }
}

await main();

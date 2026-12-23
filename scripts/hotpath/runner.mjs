// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, symlinkSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, matchesGlob, resolve } from "node:path";
import { median } from "./compare.mjs";

const fromServer = createRequire(
  new URL("../../packages/engine-server/server.mjs", import.meta.url),
);
const workerd = createRequire(fromServer.resolve("miniflare"))("workerd").default;

export const core = resolve(import.meta.dirname, "../../packages/core/pkg");
export const shim = resolve(import.meta.dirname, "../../packages/dom-shim/dist");

function sha256(file) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

/** @param {string} dir
 * @returns {string} */
export function shimDirFor(dir) {
  if (dir === core || dir === resolve(core, "hotpath")) return shim;
  if (!existsSync(resolve(dir, "dom-shim.js"))) {
    throw new Error(
      `baseline ${dir} is missing dom-shim.js; clear stale ~/.cache/kitesurf/bench-core entries or choose a revision with packages/dom-shim`,
    );
  }
  return dir;
}

function artifacts(dir) {
  return {
    wasm: sha256(resolve(dir, "kitesurf_core_bg.wasm")),
    glue: sha256(resolve(dir, "kitesurf_core.glue.js")),
    shim: sha256(resolve(shimDirFor(dir), "dom-shim.js")),
  };
}

/** @param {string} baseline
 * @returns {object} */
export function comparisonInputs(baseline) {
  // The same commit can have different local edits. Hash the actual runfiles,
  // including the fixtures and fonts embedded by the current workload.
  const config = readFileSync(resolve(import.meta.dirname, "plain.capnp"), "utf8");
  const hash = createHash("sha256").update(config);
  for (const [, file] of config.matchAll(/embed "([^/][^"]*)"/g)) {
    hash.update(sha256(resolve(import.meta.dirname, file)));
  }
  hash.update(sha256(resolve(import.meta.dirname, "shim-bytes.mjs")));
  const candidate = artifacts(core);
  return {
    workload: hash.digest("hex"),
    baseline: baseline === core ? candidate : artifacts(baseline),
    candidate,
  };
}

function withImportDir(mode, dir, fn) {
  if (mode === "counters" || mode === "phases") return fn(dir, null);
  const shimDir = shimDirFor(dir);
  if (shimDir === dir) return fn(dir, shimDir);
  const staged = mkdtempSync(join(process.env.TEST_TMPDIR || tmpdir(), "kitesurf-hotpath-"));
  try {
    symlinkSync(resolve(dir, "kitesurf_core.glue.js"), join(staged, "kitesurf_core.glue.js"));
    symlinkSync(resolve(dir, "kitesurf_core_bg.wasm"), join(staged, "kitesurf_core_bg.wasm"));
    symlinkSync(resolve(shimDir, "dom-shim.js"), join(staged, "dom-shim.js"));
    return fn(staged, shimDir);
  } finally {
    rmSync(staged, { recursive: true, force: true });
  }
}

function measureShimBytes(coreDir, shimDir) {
  const result = spawnSync(
    process.execPath,
    ["--expose-gc", resolve(import.meta.dirname, "shim-bytes.mjs"), coreDir, shimDir],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
  );
  if (result.error) throw result.error;
  if (result.stderr) process.stderr.write(result.stderr);
  if (result.status !== 0) throw new Error("shim bytes probe failed");
  return JSON.parse(result.stdout);
}

function printShimBytes(bytesPerElement) {
  console.log("shim.bytes: retained JS bytes per element:");
  for (const [name, value] of Object.entries(bytesPerElement)) {
    console.log(`  ${name}  ${value}`);
  }
}

/** @param {string} mode @param {string} dir
 * @returns {object | undefined} */
export function run(mode, dir, { profiler, filter, quick, json, capture = json }) {
  return withImportDir(mode, dir, (importDir, shimDir) => {
    const flags = ["--import-path", importDir];
    if (quick) flags.push("--quick");
    if (capture || mode === "profile") flags.push("--format=json");
    const { status, stdout, stderr, error } = spawnSync(
      resolve(profiler),
      [workerd, mode, ...flags, mode + ".capnp", "core/" + filter],
      {
        cwd: import.meta.dirname,
        env: { ...process.env, HOTPATH_OUTPUT_FORMAT: json ? "json" : "table" },
        stdio: ["ignore", capture ? "pipe" : "inherit", "pipe"],
        encoding: "utf8",
      },
    );
    if (error) throw error;
    const counts = new Map();
    const deltas = [];
    for (const line of stderr.trimEnd().split("\n")) {
      if (mode === "counters" && line.startsWith("BOA_COUNTS:")) {
        const [name, metrics] = JSON.parse(line.slice("BOA_COUNTS:".length));
        if (counts.has(name)) throw new Error("duplicate counters for " + name);
        counts.set(name, metrics);
        continue;
      }
      const match = /^DETACHED_BYTES:(-?\d+)$/.exec(line);
      if (match) deltas.push(Number(match[1]));
      else if (line) console.error(line);
    }
    if (status !== 0) throw new Error(`workerd benchmark failed (${mode})`);
    const report = capture ? JSON.parse(stdout) : undefined;
    if (mode === "counters" || mode === "phases") {
      const group = report.groups[0];
      if (group?.error || !group?.cases?.length)
        throw new Error(group?.error ?? "no matching benchmarks");
      for (const c of group.cases) {
        if (c.status !== "ok") throw new Error(c.name + ": " + (c.error ?? c.status));
      }
      if (mode === "counters") {
        const cases = group.cases.map(({ name }) => {
          const metrics = counts.get(name);
          if (!metrics) throw new Error("missing counters for " + name);
          counts.delete(name);
          return { name, counts: metrics };
        });
        if (counts.size) throw new Error("unmatched counters");
        return { environment: report.environment, cases };
      }
    }
    if (mode === "plain") {
      const detached = report?.groups[0].cases.find((c) => c.name === "memory.detached");
      if (detached && detached.wallNs.samples.length !== deltas.length)
        throw new Error("missing detached subtree memory samples");
      if (detached) detached.liveBytesDelta = median(deltas);
      else if (deltas.length)
        console.log(`memory.detached: median live byte change per batch: ${median(deltas)}`);
      const shimBytes = report?.groups[0].cases.find((c) => c.name === "shim.bytes");
      if (shimBytes || (!capture && matchesGlob("shim.bytes", filter))) {
        const bytesPerElement = measureShimBytes(dir, shimDir);
        if (shimBytes) shimBytes.bytesPerElement = bytesPerElement;
        else printShimBytes(bytesPerElement);
      }
    }
    return report;
  });
}

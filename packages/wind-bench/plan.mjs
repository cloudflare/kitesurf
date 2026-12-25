// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reads JetStream's own list of benchmarks and turns each one into scripts that a shell can run.

import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { inflateSync } from "node:zlib";

// These need workers, or WebAssembly, which would measure the host instead of Wind.
const SKIPPED = /wasm|^bomb-workers$|^segmentation$|^source-map-wtb$/i;

/** Reads a JetStream file, which the repository may only have in compressed form.
 * @param {string} path
 * @returns {Buffer} */
export function readResource(path) {
  const packed = path.endsWith(".z") ? path : path + ".z";
  if (path !== packed && existsSync(path)) return readFileSync(path);
  return inflateSync(readFileSync(packed));
}

function between(text, start, end) {
  const from = text.indexOf(start);
  const to = text.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error(`JetStreamDriver.js changed: no "${start}"`);
  return text.slice(from, to);
}

function benchmarks(driver) {
  const kinds = [...driver.matchAll(/^class (\w+Benchmark) extends/gm)].map((match) => match[1]);
  const classes = kinds.map((kind) =>
    kind === "GroupedBenchmark"
      ? `class ${kind} { constructor(plan, group) { this.group = group; } }`
      : `class ${kind} { constructor(plan) { Object.assign(this, plan, { kind: "${kind}" }); } }`,
  );
  const list = between(driver, "let BENCHMARKS = [", "const benchmarksByName");
  const constants = "const defaultIterationCount = 120, defaultWorstCaseCount = 4;";
  const helper = "const dotnetPreloads = () => ({});";
  const source = [constants, helper, ...classes, list, "return BENCHMARKS;"].join("\n");
  return new Function(source)().flatMap((entry) => entry.group ?? [entry]);
}

function runner({ kind, iterations, args, deterministicRandom }) {
  const options = JSON.stringify({ ...args, iterationCount: iterations });
  if (kind === "WSLBenchmark") {
    return `(function () {
      const benchmark = new Benchmark(${options});
      const start = __now();
      benchmark.buildStdlib();
      const middle = __now();
      benchmark.run();
      __print(JSON.stringify({ times: [middle - start, __now() - middle] }));
    })();`;
  }
  const wait = kind === "AsyncBenchmark" ? "await " : "";
  return `(${wait && "async "}function () {
    const benchmark = new Benchmark(${options});
    ${wait}benchmark.init?.();
    const times = [];
    for (let i = 0; i < ${iterations}; i++) {
      ${wait}benchmark.prepareForNextIteration?.();
      ${deterministicRandom ? "Math.random.__resetSeed();" : ""}
      const start = __now();
      ${wait}benchmark.runIteration(i);
      times.push(__now() - start);
    }
    benchmark.validate?.(${iterations});
    __print(JSON.stringify({ times }));
  })()${wait && ".catch((error) => __print(JSON.stringify({ error: `${error}\\n${error?.stack}` })))"};`;
}

/** @param {string} name micro-<group>, a file of the micro folder
 * @param {string} only one operation of the group, or "" for all of them
 * @returns {{url: string, source: () => string}[]} */
export function micro(name, only = "") {
  const read = (path) => ({
    url: path,
    source: () => readFileSync(resolve(import.meta.dirname, path), "utf8"),
  });
  const failed = "(error) => __print(JSON.stringify({ error: `${error}\\n${error?.stack}` }))";
  const start = `__runOps(${JSON.stringify(only)}).catch(${failed});`;
  const group = name.slice("micro-".length);
  const files = ["prelude.js", "micro/harness.js", `micro/${group}.js`].map(read);
  return [...files, { url: "runner.js", source: () => start }];
}

/** @param {string} root JetStream's directory
 * @param {number} iterations upper bound; every run of a workload does the same work
 * @returns {Map<string, {url: string, source: () => string}[]>} */
export function plan(root, iterations = 3) {
  const driver = readFileSync(resolve(root, "JetStreamDriver.js"), "utf8");
  const seeded = between(driver, "(() => {\n            const initialSeed", "`);");
  const workloads = new Map();
  for (const entry of benchmarks(driver)) {
    if (SKIPPED.test(entry.name)) continue;
    const bounded = { ...entry, iterations: Math.min(iterations, entry.iterations ?? iterations) };
    const preload = Object.fromEntries(
      Object.entries(entry.preload ?? {}).map(([name, file]) => [name, resolve(root, file)]),
    );
    const setup = `JetStream.preload = ${JSON.stringify(preload)};\n`;
    const inline = (url, source) => ({ url, source: () => source });
    workloads.set(entry.name, [
      {
        url: "prelude.js",
        source: () => readFileSync(import.meta.dirname + "/prelude.js", "utf8"),
      },
      inline("setup.js", setup + (entry.deterministicRandom ? seeded : "")),
      ...entry.files.map((file) => ({
        url: file,
        source: () => readResource(resolve(root, file)).toString(),
      })),
      inline("runner.js", runner(bounded)),
    ]);
  }
  return workloads;
}

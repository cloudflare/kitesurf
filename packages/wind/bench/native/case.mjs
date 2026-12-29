// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { plan, readResource } from "../plan.mjs";
import { rows } from "../workerd/rows.mjs";
import { STEPS } from "../workerd/steps.mjs";
import { readPeakRssBytes, startNativeVm } from "./vm.mjs";

const [binaryPath, sourcePath, kind, name, files, against = ""] = process.argv.slice(2);
if (against !== "" && against !== "v8") throw new Error(`unknown comparison mode: ${against}`);
const candidate = resolve(binaryPath);
const baseline = join(import.meta.dirname, "baseline", "wind_bench_native");
const root = dirname(resolve(sourcePath));

function readWorkload() {
  if (kind !== "jetstream") {
    const scripts = files
      .split(",")
      .map((url) => ({ url, text: readFileSync(join(root, url), "utf8") }));
    return { scripts, preloadFiles: [] };
  }
  const scripts = plan(root).get(name);
  const { benchmark } = scripts.pop();
  const preloadFiles = Object.entries(benchmark.preload ?? {}).map(([key, file]) => {
    const source = resolve(root, file);
    return { key, path: relative(root, source), content: readResource(source) };
  });
  return {
    benchmark,
    scripts: scripts.map(({ url, source }) => ({ url, text: source() })),
    preloadFiles,
  };
}

function stage(workload, directory) {
  const preload = {};
  for (const { key, path, content } of workload.preloadFiles) {
    const dest = join(directory, path);
    mkdirSync(dirname(dest), { recursive: true });
    writeFileSync(dest, content);
    preload[key] = path;
  }
  const scripts = workload.scripts.map((script) =>
    script.url === "setup.js"
      ? { ...script, text: script.text + `\nJetStream.preload = ${JSON.stringify(preload)};\n` }
      : script,
  );
  return { ...workload, scripts };
}

function readV8Version(scriptPath) {
  const child = spawnSync(process.execPath, ["--jitless", scriptPath, "--version"], {
    encoding: "utf8",
  });
  if (child.error) throw child.error;
  if (child.status !== 0 || !child.stdout.trim()) {
    throw new Error(`v8 --version failed (${child.status ?? child.signal}): ${child.stderr}`);
  }
  return child.stdout.trim();
}

function measure(engine, workload) {
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "wind-native-"));
  let vm;
  let closedCleanly = false;
  try {
    const staged = stage(workload, directory);
    vm = startNativeVm(engine.binary, directory, engine.args);
    const samples = new Map();
    for (const step of STEPS[kind](vm, staged)) {
      step.setup?.();
      const times = [];
      for (let i = 0; i < step.samples; i++) {
        vm.resetStepNs();
        step.run();
        times.push(vm.takeStepNs());
      }
      step.teardown?.();
      samples.set(step.name, times);
    }
    const peakRssBytes = engine.recordMemory ? readPeakRssBytes(vm.pid) : undefined;
    vm.close();
    closedCleanly = true;
    return rows({
      kind,
      name,
      samples,
      reports: vm.reports,
      ...(peakRssBytes === undefined ? {} : { peakRssBytes }),
    });
  } finally {
    if (!closedCleanly && vm) {
      try {
        vm.close();
      } catch (closeError) {
        void closeError;
      }
    }
    rmSync(directory, { recursive: true, force: true });
  }
}

const workload = readWorkload();
const engines = [["candidate", { binary: candidate, args: [], recordMemory: true }]];
let v8Version;
if (against === "v8") {
  const v8Script = join(import.meta.dirname, "v8.mjs");
  v8Version = readV8Version(v8Script);
  engines.unshift([
    "baseline",
    { binary: process.execPath, args: ["--jitless", v8Script], recordMemory: false },
  ]);
} else if (existsSync(baseline)) {
  engines.unshift(["baseline", { binary: baseline, args: [], recordMemory: true }]);
}
if (Number(process.env.TEST_RUN_NUMBER ?? 1) % 2 === 0) engines.reverse();
const sides = Object.fromEntries(
  engines.map(([side, engine]) => [side, measure(engine, workload)]),
);
if (sides.baseline) {
  const baseNames = sides.baseline.rows.map((row) => row.name);
  const candNames = sides.candidate.rows.map((row) => row.name);
  if (
    baseNames.length !== candNames.length ||
    baseNames.some((rowName, index) => rowName !== candNames[index])
  ) {
    throw new Error(
      `row mismatch: baseline=${baseNames.join(",")} candidate=${candNames.join(",")}`,
    );
  }
}
const result = {
  kind,
  name,
  mode: "native",
  ...(v8Version ? { v8: v8Version } : {}),
  cpu: cpus()[0].model,
  ...sides,
};
console.log("WIND_BENCH:" + JSON.stringify(result));

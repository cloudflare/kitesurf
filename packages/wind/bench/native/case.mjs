// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { plan, readResource } from "../plan.mjs";
import { rows } from "../workerd/rows.mjs";
import { STEPS } from "../workerd/steps.mjs";
import { readPeakRssBytes, startNativeVm } from "./vm.mjs";

const [binaryPath, sourcePath, kind, name, files] = process.argv.slice(2);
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

function measure(binary, workload) {
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "wind-native-"));
  let vm;
  try {
    const staged = stage(workload, directory);
    vm = startNativeVm(binary, directory);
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
    const peakRssBytes = readPeakRssBytes(vm.pid);
    return rows({
      kind,
      name,
      samples,
      reports: vm.reports,
      ...(peakRssBytes === undefined ? {} : { peakRssBytes }),
    });
  } finally {
    try {
      vm?.close();
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }
}

const workload = readWorkload();
const engines = [["candidate", candidate]];
if (existsSync(baseline)) engines.unshift(["baseline", baseline]);
if (Number(process.env.TEST_RUN_NUMBER ?? 1) % 2 === 0) engines.reverse();
const sides = Object.fromEntries(engines.map(([side, path]) => [side, measure(path, workload)]));
const result = { kind, name, mode: "native", cpu: cpus()[0].model, ...sides };
console.log("WIND_BENCH:" + JSON.stringify(result));

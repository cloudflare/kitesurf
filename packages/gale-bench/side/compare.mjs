// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Compares V8's code for scripts with Gale's: compiles, measures and pairs the functions.

import fs from "node:fs";
import path from "node:path";

import { compileScript } from "./gale.mjs";
import { GaleMeasurement, V8Measurement } from "./measurement.mjs";
import { splitByOrigin } from "./origins.mjs";
import { buildImage, checkDisk, fetchNode, makeWorkFolder, runInLinux } from "./setup.mjs";

const LOG_FLAGS = (jobs) => [
  "--log-code",
  "--no-logfile-per-isolate",
  `--logfile=/work/${jobs}.log`,
];
// Earlier than usual and in the foreground, because QEMU is slow. The code is the same.
const V8_FLAGS = [
  "--no-concurrent-recompilation",
  "--print-opt-code",
  "--invocation-count-for-maglev=20",
  "--invocation-count-for-turbofan=60",
];
const GALE_FLAGS = ["--wasm-tiering-budget=100000", "--no-wasm-inlining"];
const DESCRIBE_FLAGS = ["--no-liftoff", "--no-wasm-lazy-compilation", "--no-wasm-inlining"];

/** Processes for each side. More need more memory, and each writes a log of its own. */
const GROUPS = 2;

/** The name of a function that begins at a place in the source. @returns {string} */
export function nameAt(source, from) {
  const own = /^(?:async )?(?:function\*?\s+|static |get |set )?([\w$]+)\s*\(/;
  const name = own.exec(source.slice(from, from + 80))?.[1];
  if (name && name !== "function" && name !== "async") return name;
  const before = source.slice(Math.max(0, from - 80), from);
  const assigned = /([\w$.]+)\s*[=:]\s*\(?$/.exec(before)?.[1];
  return assigned?.split(".").slice(-2).join(".") ?? `at ${from}`;
}

// `key` is the script's name in V8, where two files can have the same name.
function readScript(file, id) {
  const source = `${fs.readFileSync(file, "utf8")}\n`;
  const key = `${id}-${path.basename(file)}`;
  return { id, file, key, source, nameAt: (from) => nameAt(source, from), errors: [] };
}

/** One comparison of several scripts, with its files in `folder`. */
class Comparison {
  constructor(files, builds, wanted, setup) {
    this.scripts = files.map(readScript);
    this.builds = builds;
    this.wanted = wanted;
    this.setup = setup;
    this.code = builds.map((build) => this.scripts.map((script) => tryCompile(build, script)));
  }

  /** @returns {Promise<void>} */
  async measure() {
    this.builds.forEach((build, b) => fs.copyFileSync(build, this.#path(`${b}.wasm`)));
    const jobs = [];
    for (let group = 0; group < Math.min(GROUPS, this.scripts.length); group++) {
      const scripts = this.scripts.filter(({ id }) => id % GROUPS === group);
      jobs.push(this.#runV8(scripts, `v8-${group}`));
      this.builds.forEach((_, b) => jobs.push(this.#runGale(scripts, b, `gale-${b}-${group}`)));
    }
    await Promise.all(jobs);
  }

  #path(name) {
    return path.join(this.setup.folder, name);
  }

  #writeJobs(name, jobs) {
    fs.writeFileSync(this.#path(name), JSON.stringify(jobs));
  }

  async #runV8(group, jobs) {
    const scripts = group.map(({ id, key, source }) => {
      const compileRun = this.code.some((code) => code[id].compileRun);
      return { key, source, compileRun, folder: `/work/${jobs}-files` };
    });
    this.#writeJobs(jobs, { side: "v8", scripts });
    try {
      await this.#run("measure.mjs", jobs, V8_FLAGS);
      const measurement = new V8Measurement(this.#path(jobs));
      for (const script of group) {
        try {
          script.v8 = measurement.analyze(script);
        } catch (error) {
          script.errors.push(`V8: ${error.message}`);
        }
      }
    } catch (error) {
      for (const script of group) script.errors.push(`V8: ${error.message}`);
    }
  }

  async #runGale(group, b, jobs) {
    const usable = group.filter(({ id }) => !this.code[b][id].error);
    if (!usable.length) return;
    const scripts = usable.map(({ id, key, source }) => {
      const code = `${b}-${id}`;
      fs.writeFileSync(this.#path(`${code}.wasm`), this.code[b][id].wasm);
      fs.writeFileSync(this.#path(`${code}.link`), this.code[b][id].link);
      return { key, source, code: `/work/${code}`, folder: `/work/${jobs}-files` };
    });
    this.#writeJobs(jobs, { side: "gale", engine: `/work/${b}.wasm`, scripts });
    try {
      await this.#run("measure.mjs", jobs, GALE_FLAGS);
      const measurement = new GaleMeasurement(this.#path(jobs));
      await this.#describe(usable, b, jobs, measurement);
      for (const script of usable) {
        const code = this.code[b][script.id];
        const graphs = this.#path(`${b}-${script.id}-graphs`);
        try {
          code.result = measurement.analyze(script, code, graphs);
        } catch (error) {
          code.error = error.message;
        }
      }
    } catch (error) {
      for (const script of usable) this.code[b][script.id].error = error.message;
    }
  }

  /** Has V8 describe the hot functions of each script. */
  async #describe(scripts, b, jobs, measurement) {
    const modules = [];
    for (const script of scripts) {
      const { id, key } = script;
      if (measurement.answers.get(key)?.error) continue;
      const wasm = `${b}-${id}-hot.wasm`;
      const module = measurement.describedModule(script, this.code[b][id], this.wanted);
      fs.writeFileSync(this.#path(wasm), module);
      modules.push({ wasm: `/work/${wasm}`, folder: `/work/${b}-${id}-graphs` });
    }
    this.#writeJobs(`${jobs}-graphs`, modules);
    await this.#run("graphs.mjs", `${jobs}-graphs`, DESCRIBE_FLAGS, false);
  }

  #run(program, jobs, flags, counts = true) {
    return runInLinux({
      ...this.setup,
      program,
      argument: jobs,
      flags: counts ? [...LOG_FLAGS(jobs), ...flags] : flags,
      blocks: counts ? `${jobs}.blocks` : null,
    });
  }

  /** @returns {any[]} */
  results() {
    return this.scripts.map(({ id, file, source, errors, v8 }) => {
      if (v8 && v8.answer.first !== v8.answer.last) {
        errors.push("run() gives another result in later calls, so the counts mean little");
      }
      const builds = this.builds.map((build, b) => {
        const { error, result, functions, compileRun } = this.code[b][id];
        const label = path.basename(build);
        if (!result) {
          errors.push(`${label}: ${error ?? "no result"}`);
          return { build: label, error: error ?? "no result" };
        }
        if (v8 && result.answer.last !== v8.answer.last) {
          errors.push(`${label}: another result than V8: ${result.answer.last?.slice(0, 80)}`);
        }
        return { build: label, compileRun, ...result, ...pair(result.functions, v8, functions) };
      });
      return { file, source, errors, v8, builds };
    });
  }
}

function tryCompile(build, { source, id }) {
  try {
    return compileScript(build, source, id);
  } catch (error) {
    return { error: String(error.message ?? error).slice(0, 300) };
  }
}

/** A function has the same place in the script on both sides. V8 may have none of its own. */
function pair(functions, v8, compiled) {
  if (!v8) return { pairs: functions.map((gale) => ({ gale, v8: null })), onlyV8: [] };
  const pairs = functions.map((gale) => {
    const inner = compiled.filter(
      ({ from, to }) => from >= gale.from && to <= gale.to && from + to !== gale.from + gale.to,
    );
    const isInside = ({ from, to }, position) => position >= from && position < to;
    const match = v8.functions.find(
      ({ calls, position }) =>
        calls && isInside(gale, position) && !inner.some((other) => isInside(other, position)),
    );
    return match ? { gale, v8: match, ...splitByOrigin(gale, match) } : { gale, v8: null };
  });
  const matched = new Set(pairs.map((one) => one.v8));
  return { pairs, onlyV8: v8.functions.filter((one) => !matched.has(one)) };
}

// `builds` are files of the engine, `v8` the first digits of a version in `setup.mjs`, and `wanted`
// a function that is looked at even when it is not hot.

/** @returns {Promise<{results: any[], folder: string}>} */
export async function compare(files, { builds, v8, wanted } = {}) {
  checkDisk();
  const image = await buildImage();
  const node = await fetchNode(v8);
  const folder = makeWorkFolder();
  const comparison = new Comparison(files, builds, wanted, { image, node, folder });
  await comparison.measure();
  return { results: comparison.results(), folder };
}

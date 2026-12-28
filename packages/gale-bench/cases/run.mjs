// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Small scripts in V8, in the interpreter, and compiled from what a first run learned must agree.
// `node cases/run.mjs [FILTER]` runs one process per case, so a crash costs one case, and exits
// with an error on any difference, crash or timeout, or when compiled code hardly ran.

// ENGINE is the engine's Wasm file, BITS the option sets and STRESS seeds of random fallbacks. LAZY
// is from how many bytes on functions are compiled at their first call: by default all, then none.
// TIMEOUT_S is the time for each case in seconds.

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

import {
  ALL_FUNCTIONS,
  ALL_LAZY,
  compile,
  Engine,
  load,
  NEVER_LAZY,
  RANDOM_FALLBACKS,
} from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";
import { cases, windDiffers } from "./scripts.mjs";

const OPTION_SETS = (process.env.BITS ?? "0,1,3,7,15").split(",").map(Number);
const SEEDS = (process.env.STRESS ?? "0").split(",").map(Number);
const LAZY = (process.env.LAZY ?? `${ALL_LAZY},${NEVER_LAZY}`).split(",").map(Number);
const TIMEOUT_MS = Number(process.env.TIMEOUT_S ?? 120) * 1000;
// Scripts about exceptions, generators and the like leave little to compile, and Wind compiles
// methods right away.
const LEAST_SHARE = 0.85;

const attempt = (run) => {
  try {
    return run();
  } catch (error) {
    return `throws ${error.message.slice(0, 1000)}`;
  }
};

function start(module, options) {
  const engine = new Engine(module);
  engine.page();
  engine.realm(options);
  return engine;
}

const inEngine = (engine, scripts) => scripts.map((source) => engine.eval(source)).at(-1);

function inV8(scripts) {
  const context = vm.createContext({}, { microtaskMode: "afterEvaluate" });
  return String(scripts.map((source) => vm.runInContext(source, context)).at(-1));
}

function check(name) {
  const module = new WebAssembly.Module(fs.readFileSync(enginePath()));
  const scripts = [cases[name]].flat();
  const problems = [];
  const v8 = attempt(() => inV8(scripts));
  if (v8.startsWith("throws ")) problems.push(`the script itself fails: ${v8}`);
  let want = v8;
  let entered = 0;
  let putOff = 0;
  for (const lazy of LAZY) {
    const mode = lazy === ALL_LAZY ? "all lazy" : `lazy ${lazy}`;
    const plain = start(module, { lazy });
    const wind = attempt(() => inEngine(plain, scripts));
    if (lazy === ALL_LAZY) putOff = plain.lazyStats().created;
    if ((wind !== v8) !== Object.hasOwn(windDiffers, name)) {
      problems.push(`${mode}: Wind ${wind.slice(0, 300)}\n  V8 ${v8.slice(0, 300)}`);
    }
    if (Object.hasOwn(windDiffers, name)) want = wind;
    const learner = start(module, { learn: true, lazy });
    const learned = attempt(() => inEngine(learner, scripts));
    if (learned !== want) problems.push(`${mode}: learning differs: ${learned} / ${want}`);
    const record = learner.record();
    for (const bits of OPTION_SETS) {
      for (const stress of SEEDS) {
        const got = attempt(() => {
          const all = bits >>> 20 ? 0 : ALL_FUNCTIONS;
          const options = bits | all | (stress ? RANDOM_FALLBACKS : 0);
          const out = compile(module, "", [record], options, lazy);
          const lost = /, (\d+) not found in the source/.exec(out.log)[1];
          // `eval` and `Function` make scripts that no record has.
          if (lost !== "0" && !/eval|Function/.test(scripts.join())) {
            problems.push(`${mode} bits ${bits}: ${lost} functions not found again`);
          }
          const engine = start(module, { code: load(out), stress, lazy });
          const value = inEngine(engine, scripts);
          entered += Number(/entered (\d+)/.exec(engine.stats())[1]);
          return value;
        });
        if (got !== want) {
          problems.push(
            `${mode} bits ${bits} seed ${stress}:\n  got  ${got}\n  want ${want.slice(0, 300)}`,
          );
        }
      }
    }
  }
  return { problems, entered, putOff };
}

async function one(name) {
  const child = spawn(
    process.execPath,
    [`--stack-size=${process.env.STACK ?? 7000}`, fileURLToPath(import.meta.url), "--case", name],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let text = "";
  child.stdout.on("data", (chunk) => (text += chunk));
  child.stderr.on("data", (chunk) => (text += chunk));
  const timer = setTimeout(() => child.kill("SIGKILL"), TIMEOUT_MS);
  const [code, signal] = await new Promise((done) => child.on("close", (...how) => done(how)));
  clearTimeout(timer);
  const line = text.split("\n").find((l) => l.startsWith("RESULT "));
  if (code !== 0 || !line) {
    return { problems: [`exit ${code} ${signal ?? ""}\n${text.slice(0, 900)}`], entered: 0 };
  }
  return JSON.parse(line.slice(7));
}

/** @returns {Promise<boolean>} */
export async function runCases(filter = "") {
  const names = Object.keys(cases).filter((name) => name.includes(filter));
  const failed = [];
  let compiled = 0;
  let lazy = 0;
  let next = 0;
  const worker = async () => {
    while (next < names.length) {
      const name = names[next++];
      const result = await one(name);
      if (result.entered) compiled++;
      if (result.putOff) lazy++;
      if (result.problems.length) {
        failed.push(name);
        console.log(`=== ${name}\n${result.problems.join("\n")}`);
      }
    }
  };
  const jobs = Number(process.env.JOBS ?? Math.min(6, os.cpus().length));
  await Promise.all(Array.from({ length: jobs }, worker));
  const least = names.length * LEAST_SHARE;
  const enough =
    filter !== "" || (compiled >= least && (lazy >= least || !LAZY.includes(ALL_LAZY)));
  console.log(
    `${names.length - failed.length}/${names.length} scripts agree, ${compiled} ran compiled code, ` +
      `${lazy} had functions compiled at their first call`,
  );
  if (!enough) console.log("too few scripts ran what this is about");
  return names.length > 0 && failed.length === 0 && enough;
}

if (process.argv[2] === "--case") {
  console.log(`RESULT ${JSON.stringify(check(process.argv[3]))}`);
} else if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exitCode = (await runCases(process.argv[2])) ? 0 : 1;
}

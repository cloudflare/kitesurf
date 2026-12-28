// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Has Gale learn a script and compile it, on this machine, as a page's visits do.

import { createHash } from "node:crypto";
import fs from "node:fs";

import { buildOf, compile, Engine } from "../lib/engine.mjs";
import { readModule, rename } from "./wasm.mjs";

// After few calls the record is not that of a page that has been open for a while: the first
// objects of a class have more room than later ones, and that counts as another shape.
const LEARN_MS = 1500;
const MIN_RUNS = 5;
const MAX_RUNS = 100;
/** `run()` stays interpreted when it does less than this share of the work itself. */
const OWN_WORK = 0.03;

const RECORDED = /^F \d+ \d+ (?<hash>[0-9a-f]+) [0-9a-f]+ \d+ (?<weight>\d+) .*?(?<name>\S+)$/;
// Gale's log has a line for each function of the module, in order, also for one that it gave up.
const COMPILED = /^(?<name>.*) \[(?<from>\d+)\.\.(?<to>\d+)\] weight \d+ bytes (?<bytes>\d+) /;
const GIVEN_UP = / not compiled: /;

const engines = new Map();

function openEngine(file) {
  if (!engines.has(file)) {
    const bytes = fs.readFileSync(file);
    engines.set(file, { module: new WebAssembly.Module(bytes), build: buildOf(bytes) });
  }
  return engines.get(file);
}

/** Share of the recorded work that functions of this name do themselves. @returns {number} */
export function shareOfWork(profile, name) {
  const functions = profile.split("\n").flatMap((line) => RECORDED.exec(line)?.groups ?? []);
  const sum = (list) => list.reduce((total, { weight }) => total + Number(weight), 0);
  return sum(functions.filter((one) => one.name === name)) / (sum(functions) || 1);
}

// Others refer to these functions by their number, so they stay in the list, but with another hash:
// Gale does not find them in the source then.

/** The record without functions of this name. @returns {string} */
export function leaveOut(profile, name) {
  return profile
    .split("\n")
    .map((line) => {
      const found = RECORDED.exec(line)?.groups;
      if (found?.name !== name) return line;
      const [first, ...rest] = found.hash;
      const other = [first === "1" ? "2" : "1", ...rest].join("");
      return line.replace(` ${found.hash} `, ` ${other} `);
    })
    .join("\n");
}

/** What the interpreter records about a script. @returns {any} */
export function learn(engineFile, source) {
  const { module, build } = openEngine(engineFile);
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ learn: true });
  engine.x.js_budget?.();
  engine.eval(`${source}\nvoid 0;`);
  const until = performance.now() + LEARN_MS;
  for (let runs = 0; runs < MIN_RUNS || (runs < MAX_RUNS && performance.now() < until); runs++) {
    engine.eval("JSON.stringify(run())");
  }
  return engine.record();
}

/** Gale counts the bytes of the source, V8 its UTF-16 units. */
function positionsInUnits(source) {
  if (Buffer.byteLength(source) === source.length) return (byte) => byte;
  const units = [];
  let at = 0;
  for (const character of source) {
    for (let i = Buffer.byteLength(character); i > 0; i--) units.push(at);
    at += character.length;
  }
  units.push(at);
  return (byte) => units[Math.min(byte, units.length - 1)];
}

// The names of the functions say which `script` they belong to and their number, so that they can
// be found in V8's log. `compileRun` tells whether `run()` has code.

/** Gale's code for a script. @returns {any} */
export function compileScript(engineFile, source, script) {
  const { module: engine, build } = openEngine(engineFile);
  const record = learn(engineFile, source);
  const compileRun = shareOfWork(record.profile, "run") > OWN_WORK;
  if (!compileRun) record.profile = leaveOut(record.profile, "run");
  const { wasm, link, log } = compile(engine, build, [record]);
  const module = readModule(Buffer.from(wasm));
  const unit = positionsInUnits(source);
  const functions = log
    .split("\n")
    .filter((line) => COMPILED.test(line) || GIVEN_UP.test(line))
    .map((line, i) => ({ ...COMPILED.exec(line)?.groups, index: module.imports.length + i }))
    .filter(({ bytes }) => bytes)
    .map(({ index, name, from, to, bytes }) => ({
      index,
      name: name === "-" ? "" : name,
      from: unit(Number(from)),
      to: unit(Number(to)),
      bytes: Number(bytes),
    }));
  const names = new Map(module.names);
  for (const { index } of module.functions) names.set(index, `enter:${script}_#${index}`);
  for (const { index, name, from } of functions) {
    const label = (name || `at ${from}`).replace(/[^\w$ ]/g, "_");
    names.set(index, `js:${script}_${label}#${index}`);
  }
  const inOrder = new Map([...names].sort(([a], [b]) => a - b));
  const mark = createHash("sha256").update(source).digest("hex").slice(0, 12);
  return { wasm: rename(module, inOrder, mark), link, functions, compileRun };
}

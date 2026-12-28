// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wind gives the first instances of a class more room than later ones. A visit that made few of
// them must give code that still fits when a page makes many. `node cases/sizes.mjs` exits with an
// error when that code falls back again and again, or when the result differs.

import fs from "node:fs";

import { buildOf, compile, Engine, load } from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";

const bytes = fs.readFileSync(enginePath());
const module = new WebAssembly.Module(bytes);
const build = buildOf(bytes);
const [FEW, MANY] = [5, 500];

const SCRIPT = `
  class Point { constructor(x) { this.x = x; this.y = 0; this.n = 0 } step() { this.n++; return this.x + this.y } }
  function Old(x) { this.x = x; this.y = 1 } Old.prototype.sum = function () { return this.x + this.y };
  function use(p) { var t = 0; for (var i = 0; i < 9; i++) t += p.step() + p.n; return t }
  function make(i) { var p = new Point(i), o = new Old(i); return use(p) + o.sum() }`;

/** Calls `make` as the interpreter would, which has no code of its own for the calls. */
function run(options, calls) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm(options);
  engine.eval(SCRIPT);
  let text = "";
  for (let i = 0; i < calls; i++) text = `${engine.eval(`make(${i})`)} ${text.length}`;
  return { text, engine };
}

const record = run({ learn: true }, FEW).engine.record();
// `make` stays in the interpreter, so that Wind chooses the size of the instances.
record.profile = record.profile.replace(/^(F .*? )\d+ \d+( \d+ \d+ make)$/m, "$10 0$2");
const code = load(compile(module, build, [record], 15));
const [wind, gale] = [run({}, MANY), run({ code }, MANY)];
const stats = gale.engine.stats();
const [, entered, fallbacks] = /entered (\d+) .*?fallbacks (\d+)/.exec(stats).map(Number);

const problems = [];
if (gale.text !== wind.text) problems.push(`the result is ${gale.text}, not ${wind.text}`);
if (entered < MANY) problems.push("compiled code hardly ran");
if (fallbacks > MANY / 10) problems.push(`${fallbacks} fallbacks in ${MANY} calls\n${stats}`);
if (problems.length > 0) {
  console.error(problems.join("\n").slice(0, 2000));
  process.exit(1);
}
console.log(`ok: ${fallbacks} fallbacks with ${MANY} instances after a visit with ${FEW}`);

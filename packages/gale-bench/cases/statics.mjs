// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A page may keep a variable in a property of a constructor, as Vue does with `Dep.target`.
// Writing it must not empty the caches of compiled code. `node cases/statics.mjs` exits with an
// error when it does, or when the result differs from the interpreter's.

import fs from "node:fs";

import { ALL_FUNCTIONS, buildOf, compile, Engine, load } from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";

const bytes = fs.readFileSync(enginePath());
const module = new WebAssembly.Module(bytes);
const build = buildOf(bytes);
const ROUNDS = 5000;

const SCRIPT = `
  var Dep = function (id) { this.id = id };
  Dep.prototype.depend = function (n) { return Dep.target ? this.id + n : n };
  Dep.prototype.twice = function (n) { return this.depend(n) * 2 };
  var KEEP
  function visit(i) {
    Dep.target = i % 3 ? KEEP : null;
    var dep = new Dep(i);
    var sum = dep.depend(1) + dep.twice(2) + list.map(half).length;
    Dep.target = null;
    return sum;
  }
  var half = function (n) { return n / 2 }, list = [1, 2, 3], total = 0;
  KEEP = {};
  for (var i = 0; i < ${ROUNDS}; i++) total += visit(i);
  var old = Dep.prototype;
  Dep.prototype = { depend: function () { return 1000 }, twice: function () { return 1 } };
  total += visit(1);
  Dep.prototype = old;
  total + visit(1)`;

function run(options) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm(options);
  return { text: engine.eval(SCRIPT), engine };
}

const wind = run({ learn: true });
const code = compile(module, build, [wind.engine.record()], 15 | ALL_FUNCTIONS);
const gale = run({ code: load(code) });
const stats = gale.engine.stats();
const calls = JSON.parse(/^helpers (\[.*\])$/m.exec(stats)[1]);
const [reads, constructors] = [calls[3], calls[6]];
const entered = Number(/entered (\d+)/.exec(stats)[1]);

const problems = [];
if (gale.text !== wind.text) problems.push(`the result is ${gale.text}, not ${wind.text}`);
if (entered === 0) problems.push("compiled code did not run");
for (const [what, n] of Object.entries({ reads, constructors })) {
  if (n > ROUNDS / 10) problems.push(`${n} caches of ${what} filled in ${ROUNDS} rounds`);
}
if (problems.length > 0) {
  console.error(problems.join("\n"));
  process.exit(1);
}
console.log(`ok: caches filled ${reads} times for reads, ${constructors} for constructors`);

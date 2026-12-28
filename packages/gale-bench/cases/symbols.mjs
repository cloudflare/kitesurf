// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Objects with properties named by symbols, in a visit that makes the symbols in the recorded order
// and in one that does not. `node cases/symbols.mjs` exits with an error when a result differs from
// V8's, or when compiled code asks the engine for the properties of such objects.

import fs from "node:fs";
import vm from "node:vm";

import { ALL_FUNCTIONS, buildOf, compile, Engine, load, RANDOM_FALLBACKS } from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";

const bytes = fs.readFileSync(enginePath());
const module = new WebAssembly.Module(bytes);
const build = buildOf(bytes);
const ROUNDS = 3000;

const SCRIPT = `
  var made = {}, order = globalThis.swapped ? ['last', 'mark', 'state'] : ['state', 'mark', 'last'];
  for (var name of order) made[name] = Symbol(name === 'last' ? 'state' : name);
  var STATE = made.state, MARK = made.mark, LAST = made.last;
  var NONE = Symbol(), SHARED = Symbol.for('shared'), OTHER = Symbol('shared');
  class Node { constructor(type, start) { this[STATE] = start; this.type = type; this[SHARED] = 1; this.start = start; this[NONE] = 2; this.end = 0 } }
  class Leaf extends Node { constructor(start) { super('leaf', start); this[MARK] = true; this[LAST] = start * 2; this.size = 3 } }
  function finish(node, end) { node.end = end; node.start += 1; return node.type.length + node.start + node.end }
  function read(node) { return node.size + node.end + node.start }
  var total = 0, kept = [];
  for (var i = 0; i < ${ROUNDS}; i++) {
    var node = i & 1 ? new Leaf(i) : new Node('branch', i);
    total += finish(node, i * 2);
    if (i & 1) total += read(node);
    if (i % 500 < 2) kept.push(node);
  }
  var late = []; for (var k = 0; k < 40; k++) late.push(Symbol('state'));
  [total, kept.map((n) => Object.getOwnPropertySymbols(n).map((s) => String(s.description)).join('+') + n[STATE] + n[SHARED] + n[NONE] + n[LAST]).join(),
   STATE === LAST, SHARED === Symbol.for('shared'), OTHER === SHARED, Symbol.keyFor(SHARED), Symbol.keyFor(OTHER), String(NONE), NONE.description,
   new Set([STATE, MARK, LAST, NONE, SHARED, OTHER].concat(late)).size, Object.keys(kept[1]).join(), JSON.stringify(kept[0])].join('|')`;

const flag = (swapped) => `globalThis.swapped = ${swapped}`;
function run(options, swapped) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm(options);
  engine.eval(flag(swapped));
  return { text: engine.eval(SCRIPT), engine };
}
function inV8(swapped) {
  const context = vm.createContext({});
  vm.runInContext(flag(swapped), context);
  return String(vm.runInContext(SCRIPT, context));
}

const problems = [];
const record = run({ learn: true }, false).engine.record();
let asked = 0;
for (const swapped of [false, true]) {
  for (const stress of [0, 1, 2]) {
    const bits = 15 | ALL_FUNCTIONS | (stress ? RANDOM_FALLBACKS : 0);
    const { text, engine } = run(
      { code: load(compile(module, build, [record], bits)), stress },
      swapped,
    );
    const want = inV8(swapped);
    if (text !== want)
      problems.push(`swapped ${swapped}, seed ${stress}:\n  got  ${text}\n  want ${want}`);
    const stats = engine.stats();
    if (Number(/entered (\d+)/.exec(stats)[1]) === 0) problems.push("compiled code did not run");
    if (!swapped && !stress) asked = JSON.parse(/^helpers (\[.*\])$/m.exec(stats)[1])[2];
  }
}
if (asked > 2 * ROUNDS) problems.push(`asked the engine ${asked} times in ${ROUNDS} rounds`);
if (problems.length > 0) {
  console.error(problems.join("\n"));
  process.exit(1);
}
console.log(`ok: asked the engine ${asked} times in ${ROUNDS} rounds`);

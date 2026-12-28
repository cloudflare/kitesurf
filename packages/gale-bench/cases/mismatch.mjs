// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Saved code that does not fit must not change what a page does. `node cases/mismatch.mjs` exits
// with an error when a visit with such code differs from the interpreter, or when code that has to
// be refused is not.

import fs from "node:fs";

import {
  ALL_FUNCTIONS,
  ALL_LAZY,
  buildOf,
  compile,
  DEFAULT_BITS,
  Engine,
  load,
  NEVER_LAZY,
} from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";

const bytes = fs.readFileSync(enginePath());
const module = new WebAssembly.Module(bytes);
const build = buildOf(bytes);

const SCRIPT = `
  var makePoint = function (x, y) { return { x: x, y: y, sum: function () { return this.x + this.y } } };
  var weight = function (point) { return point.sum() * 3 };
  var total = 0, list = [];
  for (var i = 0; i < 3000; i++) { var p = makePoint(i, i % 7); list.push(weight(p)); total += list[i]; }
  [total, list.length, list.map(function (n) { return n % 11 }).filter(function (n) { return n > 4 }).length].join()`;

// Each line that a visit can change means something else to the functions below it, whose own text
// stays the same.
const NESTED = `
  var made = (function () {
    'use sloppy';
    var one = 1, two = 2;
    var limit = 7;
    function read(i) { return one * 10 + two + i }
    function keep(i) { if (i > limit) return limit; return i }
    function name() { return typeof ping }
    var ping = 0;
    return { read: read, keep: keep, name: name, self: function () { return this === undefined } };
  })();
  var out = 0, self = made.self;
  for (var i = 0; i < 3000; i++) out += made.read(i % 5) + made.keep(i % 11) + made.name().length;
  [out, made.name(), self(), made.read.toString().length].join()`;

function run(sources, code, lazy = ALL_LAZY) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ code, lazy });
  const results = sources.map((source) => {
    try {
      return engine.eval(source);
    } catch (error) {
      return `throws ${error.message}`;
    }
  });
  const entered = code && !engine.refused ? Number(/entered (\d+)/.exec(engine.stats())[1]) : 0;
  return { text: results.join("\n"), entered, refused: engine.refused };
}

function learn(script, lazy = ALL_LAZY) {
  const learner = new Engine(module, {}, build);
  learner.page();
  learner.realm({ learn: true, lazy });
  learner.eval(script);
  return learner.record();
}
const record = learn(SCRIPT);
const saved = compile(module, build, [record], DEFAULT_BITS | ALL_FUNCTIONS, ALL_LAZY);
const code = load(saved);
const nested = load(
  compile(module, build, [learn(NESTED)], DEFAULT_BITS | ALL_FUNCTIONS, ALL_LAZY),
);
const eager = compile(
  module,
  build,
  [learn(NESTED, NEVER_LAZY)],
  DEFAULT_BITS | ALL_FUNCTIONS,
  NEVER_LAZY,
);
// What changed in NESTED, of the same length.
const changed = (from, to) => {
  if (from.length !== to.length || !NESTED.includes(from)) throw new Error(`no such line: ${from}`);
  return [NESTED.replace(from, to)];
};

const otherFingerprint = Uint8Array.from(saved.link);
otherFingerprint[0] ^= 1;

// Each entry: the scripts of the visit, the code, and whether compiled functions may, must or must
// not run.
const visits = {
  "the same script": [[SCRIPT], code, "must"],
  "another number in one function": [[SCRIPT.replace("* 3", "* 5")], code, "must"],
  "everything moved by one character": [[` ${SCRIPT}`], code, "never"],
  "another script first": [["var other = [1, 2, 3].map(String).join()", SCRIPT], code, "must"],
  "the script twice": [[SCRIPT, SCRIPT], code, "must"],
  "push replaced before": [
    ["Array.prototype.push = function (v) { this[this.length] = v + 1; return 0 }", SCRIPT],
    code,
    "may",
  ],
  "a getter on Object.prototype before": [
    ["Object.defineProperty(Object.prototype, 'sum', { get: function () { return 1 } })", SCRIPT],
    code,
    "may",
  ],
  "a setter for x before": [
    [
      "Object.defineProperty(Object.prototype, 'x', { set: function (v) {}, get: function () { return 9 } })",
      SCRIPT,
    ],
    code,
    "may",
  ],
  "map replaced before": [
    ["Array.prototype.map = function () { return [5, 6] }", SCRIPT],
    code,
    "may",
  ],
  "functions that were put off": [[NESTED], nested, "must"],
  "functions that were not": [[NESTED], load(eager), "must"],
  "another order of variables": [changed("one = 1, two = 2", "two = 1, one = 2"), nested, "may"],
  "a block variable around it": [changed("var limit = 7", "let limit = 7"), nested, "may"],
  "a variable in its dead zone": [changed("var ping = 0", "let ping = 0"), nested, "may"],
  "strict mode around it": [changed("'use sloppy'", "'use strict'"), nested, "may"],
  "another value around it": [changed("limit = 7", "limit = 3"), nested, "must"],
  "code of another engine build": [[SCRIPT], { ...code, build: "another" }, "refused"],
  "code of an engine with other addresses": [
    [SCRIPT],
    { ...code, link: otherFingerprint },
    "refused",
  ],
};

let failures = 0;
const fail = (name, why) => {
  failures++;
  console.log(`${name}: ${why}`);
};
for (const [name, [sources, given, rule]] of Object.entries(visits)) {
  const want = run(sources).text;
  const got = run(sources, given);
  if (want.includes("throws ")) fail(name, `the script itself fails: ${want}`);
  if (got.text !== want) fail(name, `${got.text} instead of ${want}`);
  if (rule === "must" && !got.entered) fail(name, `no compiled code ran (${got.refused})`);
  if (rule === "never" && got.entered) fail(name, "compiled code ran");
  if (rule === "refused" && !got.refused) fail(name, "not refused");
}
try {
  compile(module, build, [{ ...record, build: "another" }]);
  fail("a record of another engine build", "was compiled");
} catch {}
console.log(`${Object.keys(visits).length + 1} mismatches tried, ${failures} failures`);
process.exit(failures ? 1 : 0);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Leaving `run()` out must not damage the record: other functions refer to it by its number. With a
// damaged record Gale guesses wrong, switches functions off, and all counts are wrong.

import assert from "node:assert/strict";
import fs from "node:fs";
import { test } from "node:test";

import { buildOf, Engine, load } from "../../lib/engine.mjs";
import { enginePath } from "../../lib/files.mjs";
import { nameAt } from "../compare.mjs";
import { learn, leaveOut, shareOfWork } from "../gale.mjs";
import { readableName } from "../names.mjs";
import { compiled, SCRIPT } from "./compiled.mjs";

test("only the hash of the function that is left out changes", () => {
  const { profile } = learn(enginePath(), SCRIPT);
  const before = profile.split("\n");
  const after = leaveOut(profile, "run").split("\n");
  assert.equal(after.length, before.length);
  const changed = before.flatMap((line, i) => (line === after[i] ? [] : [[line, after[i]]]));
  assert.equal(changed.length, 1);
  const [old, now] = changed[0].map((line) => line.split(" "));
  assert.equal(old.at(-1), "run");
  assert.notEqual(old[3], now[3]);
  assert.equal(old[3].length, now[3].length);
  assert.deepEqual(old.toSpliced(3, 1), now.toSpliced(3, 1));
});

test("the rest compiles and fits", () => {
  const { wasm, link, functions, compileRun } = compiled();
  assert.equal(compileRun, false);
  const names = functions.map(({ name }) => name);
  assert.ok(names.includes("sum") && names.includes("addAll"), names.join());
  assert.ok(!names.includes("run"));

  const bytes = fs.readFileSync(enginePath());
  const build = buildOf(bytes);
  const engine = new Engine(new WebAssembly.Module(bytes), {}, build);
  engine.page();
  engine.realm({ code: load({ build, wasm, link }) });
  assert.equal(engine.refused, null);
  engine.eval(`${SCRIPT}\nvoid 0;`);
  let answer;
  for (let i = 0; i < 20; i++) answer = engine.eval("JSON.stringify(run())");
  assert.equal(answer, new Function(`${SCRIPT}; return JSON.stringify(run())`)());
  const [, entered, refused] = /entered (\d+) refused (\d+)/.exec(engine.stats()).map(Number);
  assert.ok(entered >= 40, engine.stats());
  assert.equal(refused, 0);
  assert.match(engine.stats(), /\boff 0\b/);
});

test("places are those of V8 behind text that is not ASCII", () => {
  const { functions } = compiled();
  for (const name of ["sum", "addAll"]) {
    const { from, to } = functions.find((one) => one.name === name);
    assert.equal(nameAt(SCRIPT, from), name);
    assert.equal(SCRIPT.slice(to - 3, to), ";\n}");
  }
});

test("a function that does work of its own is recognized", () => {
  const { profile } = learn(
    enginePath(),
    "function run() { var n = 0; for (var i = 0; i < 1000; i++) n += i; return n; }",
  );
  assert.ok(shareOfWork(profile, "run") > 0.5);
});

test("names", () => {
  assert.equal(readableName("h_char_code"), "h_char_code");
  assert.equal(
    readableName("_RNvMs_NtCs3uKaj_4wind6stringNtB5_11StringArena9find_unit"),
    "StringArena::find_unit",
  );
  assert.equal(nameAt("a.b.make = function (x) {}", 11), "b.make");
  assert.equal(nameAt("var f = (x) => x", 8), "f");
  assert.equal(nameAt("class A { static of(x) {} }", 10), "of");
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { stripWorkerNames } from "./engine-deploy.mjs";
import { functionNames, splitNames, symbolize } from "./wasm-names.mjs";

const HEADER = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
const string = (value) => [value.length, ...Buffer.from(value)];
const section = (id, body) => [id, body.length, ...body];
// One exported function, `answer`, that returns 42.
const CODE = [
  ...section(1, [1, 0x60, 0, 1, 0x7f]),
  ...section(3, [1, 0]),
  ...section(7, [1, ...string("answer"), 0, 0]),
  ...section(10, [1, 4, 0, 0x41, 42, 0x0b]),
];
const PRODUCERS = section(0, [...string("producers"), 0]);
const NAMES = section(0, [...string("name"), ...section(1, [1, 0, ...string("core::answer")])]);
const NAMED = Buffer.from([...HEADER, ...CODE, ...NAMES, ...PRODUCERS]);
const UNNAMED = Buffer.from([...HEADER, ...CODE, ...PRODUCERS]);

test("only the name section is removed and the module still runs", () => {
  const { stripped } = splitNames(NAMED);
  assert.deepEqual(stripped, UNNAMED);
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(stripped)).exports.answer(), 42);
  assert.deepEqual(splitNames(UNNAMED).stripped, UNNAMED);
});

test("a stack trace gets its names back from the named module", () => {
  const names = functionNames(NAMED);
  assert.equal(
    symbolize("at wasm-function[0]:0x1f\nat wasm-function[9]:0x2", names),
    "at core::answer (wasm-function[0]):0x1f\nat wasm-function[9]:0x2",
  );
  assert.equal(functionNames(UNNAMED).size, 0);
});

test("truncated and foreign files are rejected", () => {
  assert.throws(() => splitNames(NAMED.subarray(0, NAMED.length - 1)), /ends inside a section/);
  assert.throws(() => splitNames(Buffer.from("not wasm at all")), /not a wasm module/);
});

test("a deploy strips the worker's modules and keeps the named ones", (t) => {
  const root = mkdtempSync(join(tmpdir(), "kitesurf-wasm-names-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const worker = join(root, "worker");
  const symbols = join(root, "symbols");
  mkdirSync(worker);
  writeFileSync(join(worker, "core.wasm"), NAMED);
  writeFileSync(join(worker, "plain.wasm"), UNNAMED);
  writeFileSync(join(worker, "index.js"), "export default {};");

  stripWorkerNames(worker, symbols);

  assert.deepEqual(readFileSync(join(worker, "core.wasm")), UNNAMED);
  assert.deepEqual(readFileSync(join(symbols, "core.wasm")), NAMED);
  assert.deepEqual(readFileSync(join(worker, "plain.wasm")), UNNAMED);
  assert.equal(existsSync(join(symbols, "plain.wasm")), false);
  assert.equal(readFileSync(join(worker, "index.js"), "utf8"), "export default {};");
});

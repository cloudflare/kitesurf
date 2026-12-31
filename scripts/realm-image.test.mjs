// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tests the image writer on small modules, and the image that ships as the core Wasm.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { setImmediate } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { writeRealmImage } from "./realm-image.mjs";

const WASM = "kitesurf_core_bg.wasm";
const PKG = resolve(import.meta.dirname, "../packages/core/pkg");
const STACK_TOP = 1024;

const text = (value) => [value.length, ...Buffer.from(value)];
const section = (id, ...body) => [id, body.length, ...body];
const RETURN_ONE = [0x41, 1];
// i32.store8 of 7 at address 2000, which no segment of the module covers.
const STORE = [0x41, 0xd0, 0x0f, 0x41, 7, 0x3a, 0, 0];

/** A module with the parts of the core Wasm that the writer looks at. `code` prepares it. */
function moduleWith({ code = [...STORE, ...RETURN_ONE], start = [], passive = [] } = {}) {
  const body = [0, ...code, 0x0b];
  const segments = passive.length > 0 ? 2 : 1;
  return Buffer.from([
    ...[0, 0x61, 0x73, 0x6d, 1, 0, 0, 0],
    // The types are () -> () and () -> i32.
    ...section(1, 2, 0x60, 0, 0, 0x60, 0, 1, 0x7f),
    ...section(2, 1, ...text("env"), ...text("log"), 0, 0),
    ...section(3, 1, 1),
    ...section(4, 1, 0x70, 0, 1),
    ...section(5, 1, 0, 1),
    ...section(6, 1, 0x7f, 1, 0x41, 0x80, 0x08, 0x0b),
    ...section(
      7,
      3,
      ...[...text("memory"), 2, 0],
      ...[...text("table"), 1, 0],
      ...[...text("ks_prepare_realm"), 0, 1],
    ),
    ...start,
    ...section(9, 1, 3, 0, 1, 1),
    ...section(12, segments),
    ...section(10, 1, body.length, ...body),
    // One active segment with the byte 5 at STACK_TOP.
    ...section(11, segments, 0, 0x41, 0x80, 0x08, 0x0b, 1, 5, ...passive),
  ]);
}

function memoryOf(wasm) {
  const imports = { env: { log() {} } };
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(wasm), imports);
  return new Uint8Array(exports.memory.buffer);
}

test("an image starts with the memory that the preparation left", () => {
  const wasm = moduleWith();
  assert.equal(memoryOf(wasm)[2000], 0);
  const memory = memoryOf(writeRealmImage(wasm).image);
  assert.equal(memory[2000], 7);
  assert.equal(memory[STACK_TOP], 5);
});

test("an image leaves out what the preparation left on the stack", () => {
  const storeOnStack = [0x41, 16, 0x41, 7, 0x3a, 0, 0];
  const { image } = writeRealmImage(moduleWith({ code: [...storeOnStack, ...RETURN_ONE] }));
  assert.equal(memoryOf(image)[16], 0);
});

test("an image keeps the memory that the preparation added", () => {
  const grow = [0x41, 2, 0x40, 0, 0x1a];
  const { image } = writeRealmImage(moduleWith({ code: [...grow, ...RETURN_ONE] }));
  assert.equal(memoryOf(image).length, 3 * 65536);
});

test("a short run of zeros does not split a segment", () => {
  // The two bytes of the module's memory have 975 zeros between them.
  assert.equal(writeRealmImage(moduleWith(), 974).segments, 2);
  assert.equal(writeRealmImage(moduleWith(), 975).segments, 1);
});

const REFUSED = [
  ["an import call", { code: [0x10, 0, ...RETURN_ONE] }, /called the import log/],
  ["a failed preparation", { code: [0x41, 0] }, /did not build a realm/],
  ["a moved stack pointer", { code: [0x41, 0, 0x24, 0, ...RETURN_ONE] }, /stack pointer/],
  ["a changed table", { code: [0x41, 0, 0xd2, 1, 0x26, 0, ...RETURN_ONE] }, /changed a table/],
  ["a passive segment", { passive: [1, 1, 9] }, /passive data segment/],
  ["a start function", { start: section(8, 0) }, /start function/],
];
for (const [name, parts, message] of REFUSED) {
  test(`the writer refuses ${name}`, () => {
    const wasm = moduleWith(parts);
    assert.ok(WebAssembly.validate(wasm));
    assert.throws(() => writeRealmImage(wasm), message);
  });
}

test("two processes write the image that ships", (t) => {
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "realm-image-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const shipped = readFileSync(join(PKG, WASM));
  for (const name of ["first", "second"]) {
    const outDir = join(directory, name);
    const script = resolve(import.meta.dirname, "realm-image.mjs");
    const args = [script, "--from", join(PKG, "unprepared"), "--out-dir", outDir];
    const child = spawnSync(process.execPath, [...process.execArgv, ...args], { encoding: "utf8" });
    assert.equal(child.status, 0, child.stderr);
    assert.ok(shipped.equals(readFileSync(join(outDir, WASM))), `the ${name} image differs`);
  }
});

test("the shipped Wasm starts with the real glue and runs scripts in the prepared realm", async () => {
  const glue = await import(pathToFileURL(join(PKG, "kitesurf_core.js")).href);
  glue.initSync({ module: new WebAssembly.Module(readFileSync(join(PKG, WASM))) });
  const liveBytes = () => JSON.parse(glue.ks_swap_alloc_stats()).liveBytes;
  const atStart = liveBytes();
  const source = "[1, 2, 3].map((x) => x * 2).join()";

  assert.equal(glue.ks_eval_page(source), "2,4,6");
  // One allocator slab can land in the first evaluation with no second realm, so allow up to
  // double; a second realm would add about a realm's worth again on the repeated evaluation.
  assert.ok(liveBytes() < atStart * 2, `${atStart} bytes grew to ${liveBytes()}`);
  const afterFirst = liveBytes();
  assert.equal(glue.ks_eval_page(source), "2,4,6");
  const repeated = liveBytes() - afterFirst;
  assert.ok(repeated < 64 * 1024, `repeated evaluation added ${repeated} bytes`);

  // The realm has no console of its own, so a page gets the one of V8.
  console.madeByV8 = "yes";
  for (const [source, expected] of [
    ["class A { #n = 4; get n() { return this.#n } } class B extends A {} new B().n", 4],
    ["/(b+)c/.exec('abbc')[1] + 'x-y'.replace(/-/g, '+')", "bbx+y"],
    ["[...(function* () { yield 1; yield* [2, 3] })()].join('')", "123"],
    ["var seen = 0; Promise.resolve(5).then((n) => { seen = n }); seen", 0],
    ["Object.hasOwn(globalThis, 'console') + typeof console.log", "truefunction"],
    ["console.madeByV8", "yes"],
  ]) {
    assert.equal(glue.ks_eval_page(source), expected, source);
  }
  // The page's jobs run from V8's microtask queue.
  await setImmediate();
  assert.equal(glue.ks_eval_page("seen"), 5);
});

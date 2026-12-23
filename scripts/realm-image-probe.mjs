#!/usr/bin/env node
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node realm-image-probe.mjs <pkg directory> [image.wasm]: runs ks_prepare_realm on the finished
// core Wasm with imports that throw, and reports what a saved image of its memory would hold.
// Prints one JSON object. It fails when the preparation calls an import.

import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const PAGE = 65536;
const SECTION = { memory: 5, global: 6, export: 7, start: 8, code: 10, data: 11, dataCount: 12 };
const I32 = 0x7f;
const OP = { end: 0x0b, i32Const: 0x41 };
const GLOBAL_EXPORT = "__image_global_";
// A segment costs about 8 bytes of header, so a shorter run of zeros is cheaper to store.
const MIN_ZERO_RUN = 8;
// How far the second run moves the stack, to find the words that depend on its address.
const STACK_SHIFT = 4096;

class Reader {
  /** @param {Uint8Array} bytes */
  constructor(bytes) {
    this.bytes = bytes;
    this.at = 0;
  }
  /** @returns {number} */
  byte() {
    if (this.at >= this.bytes.length) throw new Error("unexpected end of Wasm");
    return this.bytes[this.at++];
  }
  /** @returns {number} */
  u32() {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = this.byte();
      value += (byte & 0x7f) * 2 ** shift;
      if (byte < 0x80) return value;
    }
  }
  /** @returns {number} */
  s32() {
    let value = 0;
    for (let shift = 0; ;) {
      const byte = this.byte();
      value |= (byte & 0x7f) << shift;
      shift += 7;
      if (byte < 0x80) return shift < 32 && byte & 0x40 ? value | (-1 << shift) : value;
    }
  }
  /** @param {number} length @returns {Uint8Array} */
  take(length) {
    if (this.at + length > this.bytes.length) throw new Error("unexpected end of Wasm");
    return this.bytes.subarray(this.at, (this.at += length));
  }
  /** @returns {number} */
  i32Const() {
    if (this.byte() !== OP.i32Const) throw new Error("expected an i32.const initializer");
    const value = this.s32();
    if (this.byte() !== OP.end) throw new Error("expected a constant initializer");
    return value;
  }
}

function u32(value) {
  const out = [];
  do {
    const rest = Math.floor(value / 128);
    out.push((value % 128) | (rest > 0 ? 0x80 : 0));
    value = rest;
  } while (value > 0);
  return Buffer.from(out);
}

function i32Const(value) {
  const out = [OP.i32Const];
  for (let rest = value | 0; ;) {
    const byte = rest & 0x7f;
    rest >>= 7;
    const last = (rest === 0 && !(byte & 0x40)) || (rest === -1 && byte & 0x40);
    out.push(last ? byte : byte | 0x80);
    if (last) break;
  }
  return Buffer.from([...out, OP.end]);
}

function readSections(wasm) {
  const reader = new Reader(wasm);
  reader.take(8);
  const sections = [];
  while (reader.at < wasm.length) {
    const id = reader.byte();
    sections.push({ id, body: reader.take(reader.u32()) });
  }
  return sections;
}

function writeSections(wasm, sections) {
  const parts = [wasm.subarray(0, 8)];
  for (const { id, body } of sections) parts.push(Buffer.from([id]), u32(body.length), body);
  return Buffer.concat(parts);
}

function sectionBody(sections, id) {
  const section = sections.find((candidate) => candidate.id === id);
  if (!section) throw new Error(`the module has no section ${id}`);
  return section.body;
}

/** Replaces the bodies of the sections named in `bodies`, a map from id to body. */
function replaceSections(sections, bodies) {
  return sections.map(({ id, body }) => ({ id, body: bodies.get(id) ?? body }));
}

function readGlobals(body) {
  const reader = new Reader(body);
  return Array.from({ length: reader.u32() }, () => {
    const type = reader.byte();
    const mutable = reader.byte() === 1;
    if (type !== I32) throw new Error("a global is not an i32");
    return { mutable, init: reader.i32Const() };
  });
}

function writeGlobals(globals) {
  const entries = globals.map(({ mutable, init }) =>
    Buffer.concat([Buffer.from([I32, mutable ? 1 : 0]), i32Const(init)]),
  );
  return Buffer.concat([u32(globals.length), ...entries]);
}

/** Reads the active segments. A passive one would have to stay, so it is refused. */
function readSegments(body) {
  const reader = new Reader(body);
  return Array.from({ length: reader.u32() }, () => {
    if (reader.u32() !== 0) throw new Error("the module has a passive data segment");
    const offset = reader.i32Const() >>> 0;
    return { offset, bytes: reader.take(reader.u32()) };
  });
}

function writeSegments(segments) {
  const parts = [u32(segments.length)];
  for (const { offset, bytes } of segments) {
    parts.push(u32(0), i32Const(offset), u32(bytes.length), bytes);
  }
  return Buffer.concat(parts);
}

function segmentsOf(memory) {
  const segments = [];
  let at = 0;
  while (at < memory.length) {
    if (memory[at] === 0) {
      at += 1;
      continue;
    }
    const offset = at;
    let end = at;
    for (; at < memory.length && at - end < MIN_ZERO_RUN; at += 1) {
      if (memory[at] !== 0) end = at + 1;
    }
    segments.push({ offset, bytes: memory.subarray(offset, end) });
  }
  return segments;
}

/** Exports each mutable global, which is the only way to read one from outside the module. */
function exportGlobals(wasm, sections, globals) {
  const reader = new Reader(sectionBody(sections, SECTION.export));
  const count = reader.u32();
  const added = globals.flatMap(({ mutable }, index) => {
    if (!mutable) return [];
    const name = Buffer.from(GLOBAL_EXPORT + index);
    return [Buffer.concat([u32(name.length), name, Buffer.from([3]), u32(index)])];
  });
  const body = Buffer.concat([
    u32(count + added.length),
    reader.bytes.subarray(reader.at),
    ...added,
  ]);
  return writeSections(wasm, replaceSections(sections, new Map([[SECTION.export, body]])));
}

function throwingImports(module, calls) {
  const imports = {};
  for (const { module: from, name, kind } of WebAssembly.Module.imports(module)) {
    imports[from] ??= {};
    if (kind === "tag") {
      imports[from][name] = new WebAssembly.Tag({ parameters: ["externref"] });
    } else if (kind === "function") {
      imports[from][name] = () => {
        const error = new Error(`the preparation called the import ${name}`);
        calls.push({ name, stack: error.stack });
        throw error;
      };
    } else {
      throw new Error(`the module imports the ${kind} ${name}`);
    }
  }
  return imports;
}

/** Builds the realm in a new instance and copies out everything the call changed. */
function prepare(module, globals, stackShift = 0) {
  const calls = [];
  const { exports } = new WebAssembly.Instance(module, throwingImports(module, calls));
  const tables = Object.entries(exports).filter(([, value]) => value instanceof WebAssembly.Table);
  const before = Buffer.from(exports.memory.buffer.slice(0));
  const tablesBefore = tables.map(([, table]) => tableEntries(table));
  for (const [index, { mutable }] of globals.entries()) {
    if (mutable) exports[GLOBAL_EXPORT + index].value -= stackShift;
  }

  const prepared = exports.ks_prepare_realm() === 1;
  // The Wasm can catch what a stub throws, so the record decides, not the exception.
  if (calls.length > 0) throw new Error(calls.map(({ stack }) => stack).join("\n"));
  if (!prepared) throw new Error("ks_prepare_realm did not build a realm");

  return {
    before,
    after: Buffer.from(exports.memory.buffer.slice(0)),
    globals: globals.map(({ mutable, init }, index) =>
      mutable ? { mutable, init: exports[GLOBAL_EXPORT + index].value } : { mutable, init },
    ),
    tables: tables.map(([name, table], index) => {
      const entries = tableEntries(table);
      const old = tablesBefore[index];
      const same = entries.length === old.length && entries.every((entry, i) => entry === old[i]);
      return { name, length: entries.length, changed: !same };
    }),
  };
}

function tableEntries(table) {
  return Array.from({ length: table.length }, (_, index) => table.get(index));
}

function writeImage(wasm, sections, memory, globals) {
  const segments = segmentsOf(memory);
  const limits = new Reader(sectionBody(sections, SECTION.memory));
  if (limits.u32() !== 1 || limits.byte() !== 0) {
    throw new Error("expected one memory without a maximum size");
  }
  const bodies = new Map([
    [SECTION.memory, Buffer.concat([u32(1), Buffer.from([0]), u32(memory.length / PAGE)])],
    [SECTION.global, writeGlobals(globals)],
    [SECTION.dataCount, u32(segments.length)],
    [SECTION.data, writeSegments(segments)],
  ]);
  return { segments, image: writeSections(wasm, replaceSections(sections, bodies)) };
}

function nonZero(bytes) {
  let count = 0;
  for (const byte of bytes) if (byte !== 0) count += 1;
  return count;
}

function sizes(wasm) {
  const params = {
    [constants.BROTLI_PARAM_QUALITY]: 11,
    [constants.BROTLI_PARAM_LGWIN]: 24,
    [constants.BROTLI_PARAM_SIZE_HINT]: wasm.length,
  };
  return {
    raw: wasm.length,
    gzip9: gzipSync(wasm, { level: 9 }).length,
    brotli11: brotliCompressSync(wasm, { params }).length,
  };
}

/** The addresses of the aligned words outside the stack that differ between two memories. */
function changedWords(a, b, from) {
  const words = [];
  for (let at = from; at + 4 <= Math.min(a.length, b.length); at += 4) {
    const [first, second] = [a.readUInt32LE(at), b.readUInt32LE(at)];
    if (first !== second) words.push({ at, first, second });
  }
  return words;
}

/** Starts the module with the real glue and evaluates a script in the page realm. */
async function boot(directory, wasm, label) {
  const url = pathToFileURL(resolve(directory, "kitesurf_core.js"));
  const glue = await import(`${url.href}?${label}`);
  const { memory } = glue.initSync({ module: new WebAssembly.Module(wasm) });
  const started = { memoryBytes: memory.buffer.byteLength, alloc: glue.ks_swap_alloc_stats() };
  const source = "[1, 2, 3].map((n) => n * 2).join() + /b+/.exec('abbc')[0] + typeof Iterator";
  const value = glue.ks_eval_page(source);
  return {
    started,
    value,
    evaluated: { memoryBytes: memory.buffer.byteLength, alloc: glue.ks_swap_alloc_stats() },
  };
}

const [directory, output] = process.argv.slice(2);
if (!directory) throw new Error("usage: realm-image-probe.mjs <pkg directory> [image.wasm]");
const wasm = readFileSync(resolve(directory, "kitesurf_core_bg.wasm"));
const sections = readSections(wasm);
const globals = readGlobals(sectionBody(sections, SECTION.global));
const module = new WebAssembly.Module(exportGlobals(wasm, sections, globals));

const run = prepare(module, globals);
const [stack, ...others] = run.globals.filter(({ mutable }) => mutable);
if (!stack || others.length > 0) throw new Error("expected one mutable global, the stack pointer");
const stackTop = stack.init;
const usedStack = nonZero(run.after.subarray(0, stackTop));
// Everything below the stack pointer is dead once the call has returned.
const memory = Buffer.from(run.after);
memory.fill(0, 0, stackTop);
const { segments, image } = writeImage(wasm, sections, memory, run.globals);

const again = prepare(module, globals);
const shifted = prepare(module, globals, STACK_SHIFT);
const imageModule = new WebAssembly.Module(image);
const loaded = new WebAssembly.Instance(imageModule, throwingImports(imageModule, []));

const report = {
  sections: Object.fromEntries(
    Object.entries(SECTION).map(([name, id]) => [
      name,
      sections.find((section) => section.id === id)?.body.length ?? null,
    ]),
  ),
  globals: { before: globals, after: run.globals },
  tables: run.tables,
  memory: {
    bytesBefore: run.before.length,
    bytesAfter: run.after.length,
    nonZeroBefore: nonZero(run.before),
    nonZeroAfter: nonZero(memory),
    nonZeroStack: usedStack,
    dataChangedInPlace: changedWords(run.before, memory, stackTop).length,
  },
  data: {
    segmentsBefore: readSegments(sectionBody(sections, SECTION.data)).length,
    segmentsAfter: segments.length,
    bytesAfter: segments.reduce((total, { bytes }) => total + bytes.length, 0),
  },
  sameEveryRun: again.after.equals(run.after),
  imageLoadsBack: Buffer.from(loaded.exports.memory.buffer).equals(memory),
  stackDependentWords: changedWords(run.after, shifted.after, stackTop),
  image: { sha256: createHash("sha256").update(image).digest("hex") },
  sizes: { before: sizes(wasm), after: sizes(image) },
};
if (output) writeFileSync(output, image);
report.boot = {
  before: await boot(directory, wasm, "before"),
  after: await boot(directory, image, "after"),
};
console.log(JSON.stringify(report, null, 2));

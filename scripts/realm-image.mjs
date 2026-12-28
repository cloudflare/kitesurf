#!/usr/bin/env node
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node realm-image.mjs --from <pkg> --out-dir <pkg> [--without-image]: copies the finished core
// package and replaces its Wasm by one whose memory already holds a page realm. It runs
// ks_prepare_realm here, once, and saves the memory as the data segments of the same code.

import { copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";

const WASM = "kitesurf_core_bg.wasm";
const PAGE = 65536;
const SECTION = {
  custom: 0,
  table: 4,
  memory: 5,
  global: 6,
  export: 7,
  start: 8,
  data: 11,
  dataCount: 12,
};
const I32 = 0x7f;
const OP = { end: 0x0b, i32Const: 0x41 };
const EXPORT_GLOBAL = 3;
const STACK_POINTER_EXPORT = "__image_stack_pointer";
// The subsection of the "name" section that names the data segments, which the image replaces.
const DATA_SEGMENT_NAMES = 9;
// Zeros between two segments up to this many are stored, because a segment has a cost as well:
// up to 10 bytes in the file, and a copy each time an instance starts.
const MAX_STORED_ZEROS = 128;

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

/** Splits `bytes` into entries of an id, a size and a body, as sections and subsections are. */
function readEntries(bytes) {
  const reader = new Reader(bytes);
  const entries = [];
  while (reader.at < bytes.length) {
    const id = reader.byte();
    entries.push({ id, body: reader.take(reader.u32()) });
  }
  return entries;
}

function writeEntries(head, entries) {
  const parts = [head];
  for (const { id, body } of entries) parts.push(Buffer.from([id]), u32(body.length), body);
  return Buffer.concat(parts);
}

function replaceSections(wasm, sections, bodies) {
  const replaced = sections.map(({ id, body }) => ({ id, body: bodies.get(id) ?? body }));
  return writeEntries(wasm.subarray(0, 8), replaced);
}

function sectionReader(sections, id) {
  const section = sections.find((candidate) => candidate.id === id);
  if (!section) throw new Error(`the module has no section ${id}`);
  return new Reader(section.body);
}

/** Finds the only mutable global. The image would lose the value of any other one. */
function readStackPointer(sections) {
  const reader = sectionReader(sections, SECTION.global);
  const mutable = [];
  for (let index = 0, count = reader.u32(); index < count; index += 1) {
    if (reader.byte() !== I32) throw new Error("a global is not an i32");
    const isMutable = reader.byte() === 1;
    const init = reader.i32Const();
    if (isMutable) mutable.push({ index, init });
  }
  if (mutable.length !== 1) throw new Error(`expected 1 mutable global, found ${mutable.length}`);
  return mutable[0];
}

/** Checks that the image can replace every segment, and that none is below the stack's top. */
function checkSegments(sections, stackTop) {
  const reader = sectionReader(sections, SECTION.data);
  for (let count = reader.u32(); count > 0; count -= 1) {
    if (reader.u32() !== 0) throw new Error("the module has a passive data segment");
    if (reader.i32Const() >>> 0 < stackTop) throw new Error("a data segment is inside the stack");
    reader.take(reader.u32());
  }
}

function checkMemory(sections) {
  const reader = sectionReader(sections, SECTION.memory);
  if (reader.u32() !== 1 || reader.byte() !== 0) {
    throw new Error("expected one memory without a maximum size");
  }
}

function withExportedStackPointer(wasm, sections, index) {
  const reader = sectionReader(sections, SECTION.export);
  const count = reader.u32();
  const name = Buffer.from(STACK_POINTER_EXPORT);
  const body = Buffer.concat([
    u32(count + 1),
    reader.bytes.subarray(reader.at),
    u32(name.length),
    name,
    Buffer.from([EXPORT_GLOBAL]),
    u32(index),
  ]);
  return replaceSections(wasm, sections, new Map([[SECTION.export, body]]));
}

function withoutSegmentNames(sections) {
  const name = Buffer.concat([u32(4), Buffer.from("name")]);
  return sections.map((section) => {
    const { id, body } = section;
    if (id !== SECTION.custom || !name.equals(body.subarray(0, name.length))) return section;
    const kept = readEntries(body.subarray(name.length)).filter(
      (entry) => entry.id !== DATA_SEGMENT_NAMES,
    );
    return { id, body: writeEntries(name, kept) };
  });
}

/** Imports that throw. The Wasm can catch what they throw, so `calls` records it as well. */
function throwingImports(module, calls) {
  const imports = {};
  for (const { module: from, name, kind } of WebAssembly.Module.imports(module)) {
    imports[from] ??= {};
    if (kind === "tag") {
      imports[from][name] = new WebAssembly.Tag({ parameters: ["externref"] });
    } else if (kind === "function") {
      imports[from][name] = () => {
        const error = new Error(`the preparation called the import ${name}`);
        calls.push(error);
        throw error;
      };
    } else {
      throw new Error(`the module imports the ${kind} ${name}`);
    }
  }
  return imports;
}

function tableEntries(table) {
  return Array.from({ length: table.length }, (_, index) => table.get(index));
}

function sameEntries(table, before) {
  const after = tableEntries(table);
  return after.length === before.length && after.every((entry, index) => entry === before[index]);
}

/** Builds the realm in a new instance and returns its memory, without the dead stack. */
function prepare(module, tableCount, stackTop, prepareExport) {
  const calls = [];
  const { exports } = new WebAssembly.Instance(module, throwingImports(module, calls));
  const tables = Object.values(exports).filter((value) => value instanceof WebAssembly.Table);
  if (tables.length !== tableCount) throw new Error("the module has a table it does not export");
  const before = tables.map(tableEntries);

  let prepared = false;
  try {
    const fn = prepareExport
      ? exports[prepareExport]
      : (exports.ks_prepare_realm ?? exports.ww_prepare_realm);
    if (typeof fn !== "function") {
      throw new Error(`missing prepare export ${prepareExport ?? "ks_prepare_realm"}`);
    }
    prepared = fn() === 1;
  } catch (error) {
    throw calls[0] ?? error;
  }
  if (calls.length > 0) throw calls[0];
  if (!prepared) throw new Error("prepare export did not build a realm");
  if (exports[STACK_POINTER_EXPORT].value !== stackTop) {
    throw new Error("the stack pointer is not back where it started");
  }
  if (!tables.every((table, index) => sameEntries(table, before[index]))) {
    throw new Error("the preparation changed a table");
  }

  const memory = Buffer.from(exports.memory.buffer.slice(0));
  memory.fill(0, 0, stackTop);
  return memory;
}

function writeSegments(memory, maxStoredZeros) {
  const parts = [];
  let count = 0;
  for (let at = 0; at < memory.length; at += 1) {
    if (memory[at] === 0) continue;
    const start = at;
    let end = at + 1;
    for (; at < memory.length && at - end <= maxStoredZeros; at += 1) {
      if (memory[at] !== 0) end = at + 1;
    }
    // The byte that ended the run has not been looked at yet.
    at -= 1;
    parts.push(u32(0), i32Const(start), u32(end - start), memory.subarray(start, end));
    count += 1;
  }
  return { count, body: Buffer.concat([u32(count), ...parts]) };
}

function checkImage(image, memory) {
  if (!WebAssembly.validate(image)) throw new Error("the image is not a valid module");
  const module = new WebAssembly.Module(image);
  const { exports } = new WebAssembly.Instance(module, throwingImports(module, []));
  if (!memory.equals(Buffer.from(exports.memory.buffer))) {
    throw new Error("the image does not start with the prepared memory");
  }
}

function withoutNameSection(sections) {
  const name = Buffer.concat([u32(4), Buffer.from("name")]);
  return sections.filter(
    (section) =>
      section.id !== SECTION.custom || !name.equals(section.body.subarray(0, name.length)),
  );
}

/** Writes a module with the code of `wasm` whose memory holds a prepared page realm.
 * @param {Uint8Array} wasm
 * @param {number | { maxStoredZeros?: number, prepareExport?: string, stripName?: boolean }} [opts]
 * @returns {{ image: Buffer, segments: number }} */
export function writeRealmImage(wasm, opts = MAX_STORED_ZEROS) {
  const maxStoredZeros =
    typeof opts === "number" ? opts : (opts?.maxStoredZeros ?? MAX_STORED_ZEROS);
  const prepareExport = typeof opts === "object" ? opts?.prepareExport : undefined;
  const stripName = typeof opts === "object" && Boolean(opts?.stripName);
  const sections = readEntries(wasm.subarray(8));
  if (sections.some(({ id }) => id === SECTION.start)) {
    throw new Error("the module has a start function, which would run on the prepared memory");
  }
  const stackPointer = readStackPointer(sections);
  checkSegments(sections, stackPointer.init);
  checkMemory(sections);

  const exported = withExportedStackPointer(wasm, sections, stackPointer.index);
  const tableCount = sectionReader(sections, SECTION.table).u32();
  const memory = prepare(
    new WebAssembly.Module(exported),
    tableCount,
    stackPointer.init,
    prepareExport,
  );

  const segments = writeSegments(memory, maxStoredZeros);
  const pages = Buffer.concat([u32(1), Buffer.from([0]), u32(memory.length / PAGE)]);
  const bodies = new Map([
    [SECTION.memory, pages],
    [SECTION.dataCount, u32(segments.count)],
    [SECTION.data, segments.body],
  ]);
  const kept = stripName ? withoutNameSection(sections) : withoutSegmentNames(sections);
  const image = replaceSections(wasm, kept, bodies);
  checkImage(image, memory);
  return { image, segments: segments.count };
}

function main() {
  const { values } = parseArgs({
    options: {
      in: { type: "string" },
      out: { type: "string" },
      export: { type: "string" },
      "strip-name": { type: "boolean", default: false },
      from: { type: "string" },
      "out-dir": { type: "string" },
      "without-image": { type: "boolean", default: false },
    },
  });
  if (values.in || values.out) {
    if (!values.in || !values.out) throw new Error("realm-image.mjs needs both --in and --out");
    const wasm = readFileSync(values.in);
    const { image, segments } = writeRealmImage(wasm, {
      prepareExport: values.export,
      stripName: values["strip-name"],
    });
    writeFileSync(values.out, image);
    console.log(`[realm-image] ${wasm.length} -> ${image.length} bytes, ${segments} segments`);
    return;
  }
  const { from, "out-dir": outDir, "without-image": withoutImage } = values;
  if (!from || !outDir) throw new Error("realm-image.mjs needs --from and --out-dir");

  mkdirSync(outDir, { recursive: true });
  for (const name of readdirSync(from)) {
    if (name !== WASM || withoutImage) copyFileSync(join(from, name), join(outDir, name));
  }
  if (withoutImage) return;
  const wasm = readFileSync(join(from, WASM));
  const { image, segments } = writeRealmImage(wasm, {
    prepareExport: values.export,
    stripName: values["strip-name"],
  });
  writeFileSync(join(outDir, WASM), image);
  console.log(`[realm-image] ${wasm.length} -> ${image.length} bytes, ${segments} segments`);
}

if (import.meta.main) main();

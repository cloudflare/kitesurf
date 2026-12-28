// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One instance of the engine: Wind and the DOM in one Wasm module. The engine stores nothing. A
// visit takes saved code in and hands a record out, `compile` turns records into code, and keeping
// both is the embedder's work: per customer, because a record can tell what a page did.

import { createHash } from "node:crypto";

const encoder = new TextEncoder();
const decoder = new TextDecoder();
// In V8 a page shares this global object and replaces parts of it, so keep the originals.
const clock = performance.now.bind(performance);

/** Compiler options, see `Options::from_bits`. */
export const DEFAULT_BITS = 15;
export const RANDOM_FALLBACKS = 16;
/** Compiles only the `count` hottest functions, or all with 0. @returns {number} */
export const top = (count) => count << 20;
/** Compiles functions that do not pay too, for tests. */
export const ALL_FUNCTIONS = top(4091);

/** Production compiles functions of this size when they are first called. */
export const LAZY_BYTES = 512;
/** Puts off every function that Wind can put off. */
export const ALL_LAZY = 0;
export const NEVER_LAZY = 0xffffffff;

export class PageError extends Error {}

const hashOf = (data) => createHash("sha256").update(data).digest("hex");

/** Names an engine binary. Records and code fit exactly one. @returns {string} */
export const buildOf = (bytes) => hashOf(bytes);

const NO_HOST = {
  now: () => Date.now(),
  perf: () => clock(),
  random: () => Math.random(),
  host_call: () => 0,
};

export class Engine {
  /** `host` holds the module's imports; `host_call` answers questions of the page. */
  constructor(module, host = {}, build = "") {
    const instance = new WebAssembly.Instance(module, { env: { ...NO_HOST, ...host } });
    this.x = { ...instance.exports };
    this.module = module;
    this.host = host;
    this.linkMs = 0;
    this.build = build;
    this.sources = [];
    this.files = new Map();
    /** Why saved code was not used. The page then runs without it. */
    this.refused = null;
  }

  /** A blank instance with untouched linear memory, for `hotSwap` to restore into. */
  static blank(module, host = {}, build = "") {
    return new Engine(module, host, build);
  }

  /** @returns {[number, number]} */
  put(value) {
    const bytes = typeof value === "string" ? encoder.encode(value) : value;
    const at = this.x.alloc(bytes.length);
    new Uint8Array(this.x.memory.buffer, at, bytes.length).set(bytes);
    return [at, bytes.length];
  }

  /** @returns {Uint8Array} */
  bytes() {
    return new Uint8Array(this.x.memory.buffer, this.x.out_ptr(), this.x.out_len()).slice();
  }

  /** @returns {string} */
  reply() {
    return decoder.decode(this.bytes());
  }

  /**
   * Parses the document. Comes before the realm and before V8 code uses the DOM.
   * @returns {void}
   */
  page(html = "<html><body></body></html>") {
    this.x.page(...this.put(html), 0, 0);
  }

  // `learn` records what scripts do, `code` runs compiled functions, and `stress` is a seed for
  // fallbacks at random points in code built with `RANDOM_FALLBACKS`.

  /** Creates Wind's realm. @returns {void} */
  realm({ learn = false, code, stress = 0, lazy = LAZY_BYTES, files = [] } = {}) {
    if (this.x.js_new()) throw new Error(this.reply());
    // Engines from before Wind could put functions off have no such switch.
    this.x.js_lazy?.(lazy);
    this.openFiles(files);
    if (learn) this.x.gale_learn();
    if (code) this.link(code, stress);
  }

  /**
   * Functions that were put off, those compiled at a call, and the bytes of source of the latter.
   * @returns {{created: number, compiled: number, bytes: number}}
   */
  lazyStats() {
    if (!this.x.js_lazy_stats) return { created: 0, compiled: 0, bytes: 0 };
    this.x.js_lazy_stats();
    const [created, compiled, bytes] = this.reply().split(" ").map(Number);
    return { created, compiled, bytes };
  }

  /** @returns {void} */
  link(code, stress = 0) {
    if (code.build !== this.build) {
      this.refused = "code of another engine build";
      return;
    }
    const start = clock();
    const { memory, __indirect_function_table: table } = this.x;
    const base = table.grow(code.entries);
    const env = { memory, table, base: new WebAssembly.Global({ value: "i32" }, base) };
    for (const { name } of WebAssembly.Module.imports(code.module)) env[name] ??= this.x[name];
    new WebAssembly.Instance(code.module, { env });
    if (this.x.gale_link(...this.put(code.link), base, stress)) this.refused = this.reply();
    this.linkMs = clock() - start;
  }

  /** Compiles the live realm's hot functions for `hotSwap`. @returns {any} */
  compileLive(bits = DEFAULT_BITS) {
    if (this.x.gale_compile_live(bits)) throw new Error(`compileLive: ${this.reply()}`);
    const part = (which) => {
      this.x.gale_result(which);
      return this.bytes();
    };
    const wasm = part(0);
    const link = part(1);
    const log = decoder.decode(part(2));
    let code;
    try {
      code = load({ build: this.build, wasm, link });
    } finally {
      this.x.gale_clear_compiled();
    }
    return { ...code, wasm, log };
  }

  /** Compiles the live realm and restores its memory into a fresh instance. @returns {any} */
  hotSwap(bits = DEFAULT_BITS, stress = 0) {
    const start = clock();
    const code = this.compileLive(bits);
    const next = Engine.blank(this.module, this.host, this.build);
    const { memory, __indirect_function_table: table } = next.x;
    const base = table.grow(code.entries);
    const env = { memory, table, base: new WebAssembly.Global({ value: "i32" }, base) };
    for (const { name } of WebAssembly.Module.imports(code.module)) env[name] ??= next.x[name];
    new WebAssembly.Instance(code.module, { env });
    const { copiedBytes, totalBytes } = copyMemory(this.x.memory, next.x.memory);
    const linkStart = clock();
    if (next.x.gale_link_live(...next.put(code.link), base, stress))
      next.refused = next.reply();
    next.linkMs = clock() - linkStart;
    next.sources = [...this.sources];
    next.build = this.build;
    return { engine: next, code, copiedBytes, totalBytes, swapMs: clock() - start };
  }

  /** Makes the stored functions of scripts available, from `loadFiles`. @returns {void} */
  openFiles(files) {
    this.files = new Map();
    const start = clock();
    const { memory, __indirect_function_table: table } = this.x;
    for (const { source, hash, module, size } of files) {
      const at = table.grow(1);
      table.set(at, new WebAssembly.Instance(module, { env: { memory } }).exports.take);
      const [digest] = this.put(hash);
      this.files.set(source, this.x.stored_add(at, size, digest));
    }
    this.filesMs = clock() - start;
  }

  /** The file of a script, or null when it cannot be stored. @returns {Uint8Array | null} */
  write(source, hash) {
    const failed = this.x.stored_write(...this.put(source), this.put(hash)[0]);
    return failed ? null : this.bytes();
  }

  /** @returns {string} */
  eval(source) {
    this.sources.push(source);
    const file = this.files.get(source);
    const [at, length] = this.put(source);
    const run = () => (file ? this.x.js_eval_stored(at, length, file) : this.x.js_eval(at, length));
    const failed = this.guard(run);
    this.x.dealloc(at, length);
    const text = this.reply();
    if (failed) throw new PageError(text.slice(0, 2000));
    return text;
  }

  /** Calls a function that the page's environment registered. @returns {number} */
  hook(name, argument = "") {
    const a = this.put(name);
    const b = this.put(argument);
    const result = this.guard(() => this.x.js_hook(...a, ...b));
    this.x.dealloc(...a);
    this.x.dealloc(...b);
    if (result === Infinity) throw new PageError(this.reply().slice(0, 2000));
    return result;
  }

  // A trap in the engine: the panic message is in the reply.
  /** @returns {any} */
  guard(run) {
    try {
      return run();
    } catch (error) {
      const frames = error.stack.split("\n").slice(1, 12).join("\n");
      throw new Error(`${error.message} / ${this.reply().slice(0, 300)}\n${frames}`);
    }
  }

  /**
   * What this visit learned, for `compile`.
   * @returns {{build: string, sources: string[], profile: string}}
   */
  record() {
    this.x.gale_profile();
    return { build: this.build, sources: this.sources, profile: this.reply() };
  }

  /**
   * First line: calls into compiled code and fallbacks. Then the sites that fell back most.
   * @returns {string}
   */
  stats() {
    this.x.gale_stats();
    return this.reply();
  }
}

const PAGE_BYTES = 65536;
const CHUNK_WORDS = (1 << 20) / 4;

/**
 * Grows `to` to cover `from`, then copies its non-zero 1 MiB chunks.
 * @returns {{ copiedBytes: number, totalBytes: number }}
 */
function copyMemory(from, to) {
  const totalBytes = from.buffer.byteLength;
  const missing = totalBytes - to.buffer.byteLength;
  if (missing > 0) to.grow(Math.ceil(missing / PAGE_BYTES));
  const oldWords = new Uint32Array(from.buffer);
  const newWords = new Uint32Array(to.buffer);
  let copiedBytes = 0;
  for (let start = 0; start < oldWords.length; start += CHUNK_WORDS) {
    const end = Math.min(start + CHUNK_WORDS, oldWords.length);
    let at = start;
    while (at < end && oldWords[at] === 0) at++;
    if (at === end) continue;
    const chunk = oldWords.subarray(start, end);
    newWords.set(chunk, start);
    copiedBytes += chunk.length * 4;
  }
  return { copiedBytes, totalBytes };
}

function varint(bytes, state) {
  let value = 0;
  for (let shift = 0; ; shift += 7) {
    const byte = bytes[state.at++];
    value |= (byte & 127) << shift;
    if (!(byte & 128)) return value >>> 0;
  }
}

/**
 * Saved code as `Engine` takes it. Compiles the Wasm, which a process needs only once.
 * @returns {{build: string, module: WebAssembly.Module, link: Uint8Array, entries: number}}
 */
export function load({ build, wasm, link }) {
  const state = { at: 0 };
  // The engine's check that the code fits, then the number of entry points.
  for (let i = 0; i < 2; i++) varint(link, state);
  return { build, module: new WebAssembly.Module(wasm), link, entries: varint(link, state) };
}

// A function is known by its place in a script and by its content, so code also fits visits that
// load other scripts as well.

/** Compiles the hot functions of one or more records, in a fresh instance. @returns {any} */
export function compile(module, build, records, bits, lazy = LAZY_BYTES, files = []) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ lazy, files });
  const usable = records.filter((record) => record.build === build);
  if (!usable.length) throw new Error("compile: no record of this engine build");
  const sources = new Set(usable.flatMap((record) => record.sources));
  for (const source of sources) {
    engine.x.gale_source(...engine.put(source), engine.files.get(source) ?? 0);
  }
  const input = engine.put(usable.map((record) => record.profile).join(""));
  const start = clock();
  if (engine.x.gale_compile(...input, bits ?? DEFAULT_BITS))
    throw new Error(`compile: ${engine.reply()}`);
  const ms = clock() - start;
  const part = (which) => {
    engine.x.gale_result(which);
    return engine.bytes();
  };
  return {
    build,
    scripts: [...sources].map(hashOf),
    wasm: part(0),
    link: part(1),
    log: decoder.decode(part(2)),
    ms,
    memory: engine.x.memory.buffer.byteLength,
  };
}

// ---- stored functions ----
const leb = (value) => {
  const out = [];
  for (; value > 127; value = Math.floor(value / 128)) out.push((value & 127) | 128);
  return [...out, value];
};
const name = (text) => [text.length, ...encoder.encode(text)];
const section = (id, bytes) => [id, ...leb(bytes.length), ...bytes];

/** A module with `data` in a passive segment and `take(to, from, length)` to copy parts of it. */
function carrier(data) {
  const body = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xfc, 8, 0, 0, 0x0b];
  const segment = [1, 1, ...leb(data.length)];
  const head = [
    ...[0, 97, 115, 109, 1, 0, 0, 0],
    ...section(1, [1, 0x60, 3, 0x7f, 0x7f, 0x7f, 0]),
    ...section(2, [1, ...name("env"), ...name("memory"), 2, 0, 1]),
    ...section(3, [1, 0]),
    ...section(7, [1, ...name("take"), 0, 0]),
    ...section(12, [1]),
    ...section(10, [1, body.length, ...body]),
    ...[11, ...leb(segment.length + data.length)],
    ...segment,
  ];
  return new WebAssembly.Module(Buffer.concat([Buffer.from(head), data]));
}

/** Writes the file of each script that can be stored. @returns {any[]} */
export function writeFiles(module, sources) {
  const files = [];
  for (const source of sources) {
    const engine = new Engine(module);
    engine.page();
    engine.realm();
    const hash = createHash("sha256").update(source).digest();
    const bytes = engine.write(source, hash);
    if (bytes) files.push({ source, hash, bytes });
  }
  return files;
}

/**
 * Files as `realm` takes them. Makes their modules, which a process needs only once.
 * @returns {{ source: string, hash: Buffer, size: number, module: WebAssembly.Module }[]}
 */
export const loadFiles = (files) =>
  files.map(({ source, hash, bytes }) => ({
    source,
    hash,
    size: bytes.length,
    module: carrier(bytes),
  }));

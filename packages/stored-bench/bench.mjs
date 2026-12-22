// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Compares loading the stored functions of a page with compiling them. Production runs without
// the trap handler: node --disable-wasm-trap-handler bench.mjs <bench.wasm> <page.record>...
// A record has the scripts of a page and the functions that ran in them.

import fs from "node:fs";
import { basename } from "node:path";
import { gzipSync } from "node:zlib";

const [wasm, ...records] = process.argv.slice(2);
const module = new WebAssembly.Module(fs.readFileSync(wasm));
const RUNS = Number(process.env.RUNS ?? 15);
// The first runs are slower, because V8 has not optimized the engine yet.
const WARMUP = 5;
/** Lengths of the setup scripts that recordings contain and pages do not. */
const SETUP = new Set([20892, 72324]);
const HEADER = 27;
const RECORD = 19;
const encoder = new TextEncoder();
const median = (list) => list.toSorted((a, b) => a - b)[list.length >> 1];

class Engine {
  constructor() {
    this.x = new WebAssembly.Instance(module, {}).exports;
    this.x.page();
  }

  /** Copies bytes or text into the engine. @returns {[number, number]} */
  put(value) {
    const bytes = typeof value === "string" ? encoder.encode(value) : value;
    const at = this.x.alloc(bytes.length);
    new Uint8Array(this.x.memory.buffer, at, bytes.length).set(bytes);
    return [at, bytes.length];
  }

  /** @returns {Uint8Array} */
  out() {
    return new Uint8Array(this.x.memory.buffer, this.x.out_ptr(), this.x.out_len()).slice();
  }

  /** @returns {string} */
  text() {
    return Buffer.from(this.out()).toString();
  }

  /** @returns {number} */
  ok(status, what) {
    if (status < 0) throw new Error(`${what}: ${this.text().slice(0, 300)}`);
    return status;
  }

  /** @returns {void} */
  want(script) {
    const put = this.put(script.want);
    this.x.want(...put);
    this.x.dealloc(...put);
  }
}

const leb = (value) => {
  const out = [];
  for (; value > 127; value = Math.floor(value / 128)) out.push((value & 127) | 128);
  return [...out, value];
};
const name = (text) => [text.length, ...Buffer.from(text)];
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

const wordsOf = (bytes) =>
  new Uint32Array(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + (bytes.length & ~3)));

/** Finds the functions that ran, and those around them, which had to run too. */
function match(script, ran) {
  const words = wordsOf(script.file);
  const count = words[19];
  const at = (index, field) => words[HEADER + index * RECORD + field];
  const parent = new Int32Array(count).fill(-1);
  for (let i = 0; i < count; i++) for (let k = 0; k < at(i, 14); k++) parent[at(i, 13) + k] = i;
  const used = new Set([0]);
  for (let i = 1; i < count; i++) {
    const key = `${at(i, 15)}-${at(i, 16)}`;
    if (!ran.has(key)) continue;
    script.matched.add(key);
    for (let up = i; up > 0; up = parent[up]) used.add(up);
  }
  const spans = [...used].filter((i) => i).map((i) => [at(i, 15), at(i, 16)]);
  spans.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  script.functions = count - 1;
  script.used = spans.length;
  script.want = new Uint8Array(new Uint32Array(spans.flat()).buffer);
}

function read(path) {
  const { sources, profile } = JSON.parse(fs.readFileSync(path, "utf8"));
  const ran = new Set();
  for (const line of profile.split("\n")) {
    const [tag, start, end, , calls, steps] = line.split(" ");
    if (tag === "F" && (+calls > 0 || +steps > 0)) ran.add(`${start}-${end}`);
  }
  const engine = new Engine();
  const scripts = [];
  for (const [index, source] of sources.entries()) {
    if (SETUP.has(source.length)) continue;
    const text = encoder.encode(source);
    const put = engine.put(text);
    if (engine.x.write_file(...put, 0) < 0) {
      console.log(`  not a classic script: ${text.length} bytes, ${engine.text().slice(0, 90)}`);
      continue;
    }
    const url = encoder.encode(`https://example.test/assets/script-${index}.js`);
    const script = { text, url, file: engine.out(), matched: new Set() };
    match(script, ran);
    script.carrier = carrier(script.file);
    scripts.push(script);
  }
  const matched = new Set(scripts.flatMap((script) => [...script.matched]));
  return { scripts, ran: ran.size, matched: matched.size };
}

function timed(times, key, run) {
  const start = performance.now();
  const result = run();
  times[key] = (times[key] ?? 0) + performance.now() - start;
  return result;
}

/** Starts a page and does `top` and then the functions that ran for each script. */
function visit(scripts, defer, top) {
  const engine = new Engine();
  if (!defer) engine.x.defer_nothing();
  const before = engine.x.memory.buffer.byteLength;
  const times = {};
  let called = 0;
  for (const script of scripts) {
    engine.want(script);
    const [text, url] = [engine.put(script.text), engine.put(script.url)];
    top(engine, times, script, [...text, ...url]);
    engine.x.dealloc(...text);
    const status = timed(times, "rest", () => engine.x.rest());
    called += engine.ok(status, "rest");
  }
  const grew = engine.x.memory.buffer.byteLength - before;
  engine.x.stats();
  return { times, grew, called, stats: JSON.parse(engine.text()) };
}

const compile = (engine, times, script, source) =>
  engine.ok(
    timed(times, "top", () => engine.x.compile_top(...source)),
    "compile",
  );

function load(engine, times, script, source) {
  const take = timed(times, "link", () => link(engine, script));
  const top = () => engine.x.load_top(...source, take, script.file.length);
  engine.ok(timed(times, "top", top), "load");
}

function link(engine, script) {
  const { memory, __indirect_function_table: table } = engine.x;
  const { take } = new WebAssembly.Instance(script.carrier, { env: { memory } }).exports;
  const index = table.grow(1);
  table.set(index, take);
  return index;
}

/** Whether the loaded functions that ran are those that a complete compilation makes. */
function same(scripts) {
  let functions = 0;
  for (const script of scripts) {
    const [left, right] = [new Engine(), new Engine()];
    for (const engine of [left, right]) engine.want(script);
    left.x.defer_nothing();
    const source = (engine) => [...engine.put(script.text), ...engine.put(script.url)];
    compile(left, {}, script, source(left));
    load(right, {}, script, source(right));
    right.ok(right.x.rest(), "rest");
    const lists = [left, right].map((engine) => {
      engine.x.digests();
      return [...new BigUint64Array(engine.out().buffer)].map(String).toSorted();
    });
    if (lists[0].join() !== lists[1].join()) return `NO, script of ${script.text.length} bytes`;
    functions += lists[0].length;
  }
  return `yes, ${functions} functions`;
}

function repeat(run) {
  const all = Array.from({ length: RUNS + WARMUP }, run);
  const rest = all.slice(WARMUP);
  const times = {};
  for (const key of Object.keys(all[0].times)) times[key] = median(rest.map((r) => r.times[key]));
  times.total = median(rest.map((r) => r.times.top + r.times.rest));
  const first = all[0].times.top + all[0].times.rest;
  return { ...all[0], times, first };
}

const mb = (bytes) => (bytes / 1e6).toFixed(2);
const ms = (times) =>
  Object.entries(times)
    .map(([key, value]) => `${key} ${value.toFixed(2)}`)
    .join("  ");

function sizes(scripts) {
  const engine = new Engine();
  const rows = {};
  const add = (key, bytes) => {
    rows[key] ??= [0, 0];
    rows[key][0] += bytes.length;
    rows[key][1] += gzipSync(bytes, { level: 9 }).length;
  };
  for (const script of scripts) {
    add("source", script.text);
    add("all functions", script.file);
    engine.want(script);
    const put = engine.put(script.text);
    engine.ok(engine.x.write_file(...put, 1), "write");
    add("functions that ran", engine.out());
    engine.x.dealloc(...put);
  }
  return rows;
}

for (const path of records) {
  console.log(`\n${basename(path, ".record")}`);
  const { scripts, ran, matched } = read(path);
  const total = (key) => scripts.reduce((sum, script) => sum + script[key], 0);
  console.log(`  ${scripts.length} scripts, ${total("functions")} functions, ${total("used")} ran`);
  console.log(`  the record has ${ran} that ran, ${matched} of them in these scripts`);
  console.log(`  loaded functions equal compiled ones: ${same(scripts)}`);
  if (process.env.ONLY === "same") continue;
  const arms = {
    "Wind today": repeat(() => visit(scripts, true, compile)),
    "Wind without deferring": repeat(() => visit(scripts, false, compile)),
    stored: repeat(() => visit(scripts, true, load)),
  };
  for (const [name, { times, first, grew, called, stats }] of Object.entries(arms)) {
    console.log(`  ${name}, ms: ${ms(times)}  first run ${first.toFixed(2)}`);
    const live = mb(stats.heap.liveBytes);
    console.log(`    ${called} first calls, memory grew ${mb(grew)} MB, live ${live} MB`);
  }
  for (const [key, [raw, zip]] of Object.entries(sizes(scripts)))
    console.log(`  size ${key.padEnd(18)} ${mb(raw)} MB, gzip ${mb(zip)} MB`);
}

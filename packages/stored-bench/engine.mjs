// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What both benchmarks share: an engine with a page, carriers for files, and timing.

const RUNS = Number(process.env.RUNS ?? 15);
// The first runs are slower, because V8 has not optimized the engine yet.
const WARMUP = 5;
export const encoder = new TextEncoder();
const median = (list) => list.toSorted((a, b) => a - b)[list.length >> 1];

export class Engine {
  constructor(module) {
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

  /** The digests of chunks, sorted, because the order of chunks can differ. @returns {string[]} */
  digests(all) {
    this.x.digests(all);
    return [...new BigUint64Array(this.out().buffer)].map(String).toSorted();
  }
}

const leb = (value) => {
  const out = [];
  for (; value > 127; value = Math.floor(value / 128)) out.push((value & 127) | 128);
  return [...out, value];
};
const name = (text) => [text.length, ...Buffer.from(text)];
const section = (id, bytes) => [id, ...leb(bytes.length), ...bytes];

/**
 * A module with `data` in a passive segment and `take(to, from, length)` to copy parts of it.
 * @returns {WebAssembly.Module}
 */
export function carrier(data) {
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

/** Puts the function of a carrier into the engine's table. @returns {number} */
export function link(engine, carrier) {
  const { memory, __indirect_function_table: table } = engine.x;
  const { take } = new WebAssembly.Instance(carrier, { env: { memory } }).exports;
  const index = table.grow(1);
  table.set(index, take);
  return index;
}

/** Runs `run` and adds its time to `times[key]`. @returns {any} */
export function timed(times, key, run) {
  const start = performance.now();
  const result = run();
  times[key] = (times[key] ?? 0) + performance.now() - start;
  return result;
}

/** The first result of many runs, with the median times of all. @returns {any} */
export function repeat(run) {
  const all = Array.from({ length: RUNS + WARMUP }, run);
  const rest = all.slice(WARMUP);
  const total = ({ times }) => Object.values(times).reduce((sum, time) => sum + time, 0);
  const times = {};
  for (const key of Object.keys(all[0].times)) times[key] = median(rest.map((r) => r.times[key]));
  return { ...all[0], times: { ...times, total: median(rest.map(total)) }, first: total(all[0]) };
}

/** @returns {string} */
export const mb = (bytes) => (bytes / 1e6).toFixed(2);
/** @returns {string} */
export const ms = (times) =>
  Object.entries(times)
    .map(([key, value]) => `${key} ${value.toFixed(2)}`)
    .join("  ");

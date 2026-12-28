// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Joins the machine code of a page's functions with a trace: how often each instruction ran, and
// how much work was done in what each function calls.

import { effectOf } from "./purposes.mjs";
import { WINDOW_MARK } from "./trace.mjs";

/** How many calls a function can leave open by an exception or a jump before we stop looking. */
const OPEN_CALLS = 60;
// Where Linux puts V8's own C++ code, which has no entry in V8's log.
const NATIVE = [0x555555554000, 0x555570000000];

const add = (map, key, count) => map.set(key, (map.get(key) ?? 0) + count);
const nameOf = (address, region) => {
  if (region) return region.name.split(",")[0];
  return address >= NATIVE[0] && address < NATIVE[1] ? "V8's own C++" : "unknown";
};

/** Instructions by whose code they are, the most first. @returns {[string, number][]} */
export function workByRegion({ blocks }, regions) {
  const work = new Map();
  for (const { times, addresses } of blocks) {
    const name = nameOf(addresses[0], regions.at(addresses[0]));
    add(work, name, times * addresses.length);
  }
  return [...work].sort((a, b) => b[1] - a[1]);
}

/**
 * Follows the order of the blocks. What runs between a call and the return to the place behind it
 * belongs to the calling line. Code of the page that is not among `functions` counts for itself.
 */
class Follower {
  constructor(functions, regions, isPage) {
    this.regions = regions;
    this.isPage = isPage;
    this.lines = new Map();
    for (const { lines } of functions) {
      lines.forEach((line, i) => this.lines.set(line.address, { line, next: lines[i + 1] }));
    }
    /** Work in what each line calls, by name. */
    this.outside = new Map();
    this.others = new Map();
    this.open = [];
    this.other = null;
  }

  /** @returns {any} */
  describe({ addresses }) {
    const first = this.lines.get(addresses[0])?.line;
    const last = this.lines.get(addresses.at(-1));
    const region = this.regions.at(addresses[0]);
    return {
      address: addresses[0],
      length: addresses.length,
      name: nameOf(addresses[0], region),
      isKnown: first !== undefined,
      call: last && effectOf(last.line.text).call ? last.line : null,
      back: last?.next?.address,
      other: !first && region && this.isPage(region) ? region : null,
    };
  }

  /** @returns {void} */
  forget() {
    this.open.length = 0;
    this.other = null;
  }

  /** @returns {void} */
  step(block) {
    if (block.isKnown) {
      this.other = null;
      this.#close(block.address);
      if (block.call) this.open.push({ line: block.call, back: block.back });
    } else if (block.other) {
      this.other = this.others.get(block.other) ?? { name: block.name, own: 0, outside: 0 };
      this.others.set(block.other, this.other);
      this.other.own += block.length;
    } else if (this.other) this.other.outside += block.length;
    else if (this.open.length) {
      const { line } = this.open.at(-1);
      if (!this.outside.has(line)) this.outside.set(line, new Map());
      add(this.outside.get(line), block.name, block.length);
    }
  }

  #close(address) {
    const oldest = Math.max(0, this.open.length - OPEN_CALLS);
    for (let i = this.open.length - 1; i >= oldest; i--) {
      if (this.open[i].back === address) {
        this.open.length = i;
        return;
      }
    }
  }
}

/** Only windows of the order are known, so what is called is scaled up. */
function follow({ blocks, steps }, functions, regions, isPage) {
  const follower = new Follower(functions, regions, isPage);
  const described = blocks.map((block) => follower.describe(block));
  let seen = 0;
  // A window begins somewhere in the middle. Whose work it is shows when the page's code runs.
  let lost = true;
  for (const number of steps) {
    if (number === WINDOW_MARK) {
      follower.forget();
      lost = true;
      continue;
    }
    const block = described[number];
    if (lost && !block.isKnown && !block.other) continue;
    lost = false;
    seen++;
    follower.step(block);
  }
  const all = blocks.reduce((total, { times }) => total + times, 0);
  return { ...follower, scale: seen ? Math.max(1, all / seen) : 1 };
}

// A function has `lines`, the address `start` of its first one, and `classify`, which says what
// each line is for once the lines are counted.

/**
 * Numbers for each call of each function, and the rest of the page's code.
 * @returns {{functions: any[], others: any[]}}
 */
export function attribute(trace, functions, regions, isPage) {
  for (const { lines } of functions) {
    for (const line of lines) line.count = trace.counts.get(line.address) ?? 0;
  }
  const { outside, others, scale } = follow(trace, functions, regions, isPage);
  return {
    functions: functions
      .map((code) => summarize(code, trace.counts.get(code.start) ?? 0, outside, scale))
      .sort((a, b) => b.total * b.calls - a.total * a.calls),
    others: [...others.values()]
      .map(({ name, ...work }) => ({
        name,
        own: work.own * scale,
        outside: work.outside * scale,
      }))
      .sort((a, b) => b.own + b.outside - a.own - a.outside),
  };
}

function summarize(code, calls, outside, scale) {
  const result = { ...code, calls, own: 0, outside: 0, by: {}, again: {}, checks: {}, helpers: {} };
  const effects = { load: 0, store: 0, branch: 0, call: 0, stack: 0 };
  const put = (table, key, count) => {
    if (count) table[key] = (table[key] ?? 0) + count;
  };
  // The code of a loop can start in its middle, and then the function has no calls of its own.
  const divisor = Math.max(1, calls);
  result.purposes = code.classify();
  code.lines.forEach((line, i) => {
    if (!line.count) return;
    const times = line.count / divisor;
    const effect = effectOf(line.text);
    const { purpose, again = 0 } = result.purposes[i];
    result.own += times;
    for (const kind of Object.keys(effects)) if (effect[kind]) effects[kind] += times;
    put(result.by, purpose, times);
    put(result.again, purpose, times * again);
    if (effect.branch && !line.text.startsWith("jmp")) put(result.checks, purpose, times);
    for (const [name, work] of outside.get(line) ?? []) {
      result.outside += (work * scale) / divisor;
      put(result.helpers, name, (work * scale) / divisor);
    }
  });
  return { ...result, effects, total: result.own + result.outside };
}

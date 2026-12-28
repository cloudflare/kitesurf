// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reads what `linux/blocks.c` counted, and V8's log, which says whose code is at an address.

import fs from "node:fs";

/** Stands in front of each window of steps. The steps between two windows are not known. */
export const WINDOW_MARK = 0xffffffff;

// `blocks` are the kinds of blocks, `steps` their numbers in the order in which they ran, and
// `counts` says how often the instruction at each address ran.

/**
 * One entry for each traced call of `run()`.
 * @returns {{blocks: any[], steps: Uint32Array, counts: Map<number, number>}[]}
 */
export function readTraces(file) {
  const bytes = fs.readFileSync(file);
  const traces = [];
  for (let at = 0; at < bytes.length;) {
    if (bytes.toString("latin1", at, at + 4) !== "BLKS") throw new Error(`${file} is damaged`);
    const blocks = Array(bytes.readUInt32LE(at + 4));
    at += 8;
    for (let i = 0; i < blocks.length; i++) {
      blocks[i] = readBlock(bytes, at);
      at += 20 + 2 * blocks[i].addresses.length;
    }
    const steps = new Uint32Array(Number(bytes.readBigUInt64LE(at)));
    at += 8;
    for (let i = 0; i < steps.length; i++) steps[i] = bytes.readUInt32LE(at + 4 * i);
    at += 4 * steps.length;
    traces.push({ blocks, steps, counts: countAddresses(blocks) });
  }
  return traces;
}

function readBlock(bytes, at) {
  const start = Number(bytes.readBigUInt64LE(at));
  const times = Number(bytes.readBigUInt64LE(at + 8));
  const addresses = Array(bytes.readUInt32LE(at + 16));
  for (let i = 0; i < addresses.length; i++) {
    addresses[i] = start + bytes.readUInt16LE(at + 20 + 2 * i);
  }
  return { times, addresses };
}

// The same instruction can be in several blocks, because a jump can lead into the middle of one.
function countAddresses(blocks) {
  const counts = new Map();
  for (const { times, addresses } of blocks) {
    for (const address of addresses) counts.set(address, (counts.get(address) ?? 0) + times);
  }
  return counts;
}

/** All instructions of a trace. @returns {number} */
export const instructionsOf = ({ blocks }) =>
  blocks.reduce((total, { times, addresses }) => total + times * addresses.length, 0);

// V8's numbers for kinds of code, `CodeKind` in src/objects/code-kind.h.
const KINDS = {
  3: "builtin",
  4: "regexp",
  5: "wasm",
  10: "ignition",
  11: "sparkplug",
  12: "maglev",
  13: "turbofan",
};

/** V8's code by address, from `--log-code`. @returns {Regions} */
export function readRegions(file) {
  const regions = [];
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    const fields = line.split(",");
    if (fields[0] === "code-move") {
      const moved = regions.findLast(({ from }) => from === Number(fields[1]));
      if (moved) regions.push({ ...moved, from: Number(fields[2]) });
    }
    if (fields[0] !== "code-creation") continue;
    const [, , kind, , from, size, ...name] = fields;
    if (!Number(from) || !Number(size)) continue;
    regions.push({
      from: Number(from),
      size: Number(size),
      kind: KINDS[kind] ?? kind,
      name: name.join(","),
    });
  }
  return new Regions(regions.filter(({ kind }) => kind !== "ignition"));
}

export class Regions {
  /** `regions` are in the order in which V8 made them. A later one replaces what was there. */
  constructor(regions) {
    this.all = regions.map((region, order) => ({ ...region, order }));
    this.byAddress = [...this.all].sort((a, b) => a.from - b.from || a.order - b.order);
    this.found = new Map();
  }

  /** @returns {any} */
  at(address) {
    if (!this.found.has(address)) this.found.set(address, this.#search(address));
    return this.found.get(address);
  }

  #search(address) {
    let low = 0;
    let high = this.byAddress.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      if (this.byAddress[middle].from <= address) low = middle + 1;
      else high = middle;
    }
    // Old code can reach into newer code, but not by many regions.
    return this.byAddress
      .slice(Math.max(0, low - 40), low)
      .filter(({ from, size }) => from + size > address)
      .reduce((best, region) => (best && best.order > region.order ? best : region), undefined);
  }
}

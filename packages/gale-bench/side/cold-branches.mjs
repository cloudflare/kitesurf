// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finds the branches of Gale's Wasm that are checks: one of their two ways surely ends in code that
// is hardly ever needed. It is read from the calls in the code, so that it works for any build.

import { OP } from "./wasm.mjs";

// Helpers that run once for each place, or when a guess was wrong. A helper such as `h_call` is the
// normal way of some instructions.
const COLD_HELPER =
  /^h_(deopt|failed|unwind|fill_\w+|gc|wrote\w*|global|cell_written|grow\w*|toint32)$/;
const MAX_DEPTH = 60;

const opens = ({ op }) => op === OP.BLOCK || op === OP.LOOP || op === OP.IF;

/** @returns {boolean} */
export const isColdHelper = (module, index) =>
  index < module.imports.length && COLD_HELPER.test(module.imports[index].name);

/** For each `block`, `loop` and `if`, where it ends and where its `else` is. */
function matchBlocks(code) {
  const ends = new Map();
  const elses = new Map();
  const open = [];
  code.forEach((instruction, i) => {
    if (opens(instruction)) open.push(i);
    else if (instruction.op === OP.ELSE) elses.set(open.at(-1), i);
    else if (instruction.op === OP.END && open.length) ends.set(open.pop(), i);
  });
  return { ends, elses };
}

/** Where each `br` and `br_if` goes. A loop's label is at its beginning. */
function branchTargets(code, ends) {
  const targets = new Map();
  const open = [];
  code.forEach((instruction, i) => {
    if (opens(instruction)) open.push(i);
    if (instruction.label !== undefined) {
      const block = open.at(-1 - instruction.label);
      const loop = block !== undefined && code[block].op === OP.LOOP;
      targets.set(i, loop ? block : (ends.get(block) ?? code.length));
    }
    if (instruction.op === OP.END) open.pop();
  });
  return targets;
}

class ColdCode {
  constructor(module, code) {
    this.module = module;
    this.code = code;
    Object.assign(this, matchBlocks(code));
    this.targets = branchTargets(code, this.ends);
    this.known = new Map();
  }

  /** Whether going on from `i` surely meets a cold call before a loop begins. @returns {boolean} */
  isCold(i, depth = 0) {
    if (depth > MAX_DEPTH) return false;
    if (!this.known.has(i)) {
      this.known.set(i, false);
      this.known.set(i, this.follow(i, depth + 1));
    }
    return this.known.get(i);
  }

  /** @returns {boolean} */
  follow(from, depth) {
    for (let i = from; i < this.code.length; i++) {
      const { op, callee } = this.code[i];
      if (op === OP.UNREACHABLE) return true;
      if (callee !== undefined && isColdHelper(this.module, callee)) return true;
      if (op === OP.RETURN || op === OP.BR_TABLE || op === OP.LOOP) return false;
      if (op === OP.BR) return this.targets.get(i) > i && this.isCold(this.targets.get(i), depth);
      if (op === OP.BR_IF && !this.isCold(this.targets.get(i), depth)) return false;
      if (op === OP.IF) {
        if (!this.isCold(i + 1, depth)) return false;
        const other = this.elses.get(i) ?? this.ends.get(i);
        if (this.isCold(other + 1, depth)) return true;
        i = other;
      } else if (op === OP.ELSE) i = this.endOf(i);
    }
    return false;
  }

  /** The end of the `if` that an `else` belongs to. @returns {number} */
  endOf(other) {
    for (const [block, at] of this.elses) if (at === other) return this.ends.get(block);
    return other;
  }
}

/** The offsets of all branches with exactly one cold way. @returns {Set<number>} */
export function coldBranches(module, code) {
  const cold = new ColdCode(module, code);
  const found = new Set();
  code.forEach(({ op, at }, i) => {
    if (op !== OP.BR_IF && op !== OP.IF) return;
    const other = cold.elses.get(i) ?? cold.ends.get(i);
    const taken = cold.isCold(op === OP.IF ? i + 1 : cold.targets.get(i));
    const passed = cold.isCold(op === OP.IF ? other + 1 : i + 1);
    if (op === OP.IF ? taken !== passed : taken || passed) found.add(at);
  });
  return found;
}

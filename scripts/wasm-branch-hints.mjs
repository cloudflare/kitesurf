#!/usr/bin/env node
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const HINT_SECTION = "metadata.code.branch_hint";
const RUN_U32 = /(?:^|::)vm::Vm>?::run_u32$/;
const BLOCK_TYPES = new Set([0x40, 0x7f, 0x7e, 0x7d, 0x7c, 0x7b, 0x70, 0x6f, 0x69]);
const BLOCK_KIND = new Map([
  [0x02, "block"],
  [0x03, "loop"],
  [0x04, "if"],
  [0x1f, "try_table"],
]);
const NON_COLD_CALL_PATTERNS = [
  "vm::ext::exec$",
  "vm::upvalue::create::new_closure_fast_slot$",
  "vm::ext::fast::new_const_array_fast$",
  "vm::ext::fast::new_array_direct$",
  "vm::iter::builtin::fast::step_array_iter$",
  "vm::iter::resume::object::step_object_iter$",
  "vm::iter::for_in::for_in_fast$",
  "vm::ic_cold::elements::get_elem_by_name$",
  "vm::ic_cold::elements::set_elem_by_name$",
  "vm::packed::get_elem_slow$",
  "vm::packed::set_elem_slow$",
  "vm::indexed_ops::get_at_rest$",
  "vm::indexed_ops::set_at_rest$",
  "vm::dispatch_cold::typed_get_view$",
  "vm::dispatch_cold::typed_set_view$",
  "vm::fast_ops::append_array_element$",
  "vm::fast_ops::set_lone_element$",
  "ElementsKind>>::record_write_at$",
  "vm::ic::proto_cache::inherited$",
  "vm::call::call_known(?:_slot)?$",
  "vm::call::call_leaf_slot$",
  "vm::call::call_map_slot$",
  "vm::call::spread::push_apply_arguments_fast(?:_slot)?$",
  "vm::call::enter::push_fn_call_fast(?:_slot)?$",
  "vm::call::leaf::run_leaf_proto$",
  "vm::call::leaf::run_leaf_call$",
  "vm::call_cold::return_value$",
  "vm::call::leave::finish_trap_unusual$",
  "vm::instance_of::instance_of_function$",
];
const NON_COLD_CALL_RULES = NON_COLD_CALL_PATTERNS.map((pattern) => ({
  pattern,
  re: new RegExp(pattern),
}));
const NON_COLD_CALL = new RegExp(NON_COLD_CALL_PATTERNS.join("|"));

class Reader {
  /** @param {Uint8Array} bytes */
  constructor(bytes) {
    this.bytes = bytes;
    this.at = 0;
  }

  /** @returns {boolean} */
  get eof() {
    return this.at >= this.bytes.length;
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

  /** @returns {void} */
  sleb() {
    for (let count = 0; count < 10; count += 1) {
      if (this.byte() < 0x80) return;
    }
    throw new Error("invalid signed LEB128");
  }

  /** @returns {void} */
  skipUleb() {
    for (let count = 0; count < 10; count += 1) {
      if (this.byte() < 0x80) return;
    }
    throw new Error("invalid unsigned LEB128");
  }

  /** @param {number} length @returns {void} */
  skip(length) {
    if (this.at + length > this.bytes.length) throw new Error("unexpected end of Wasm");
    this.at += length;
  }

  /** @param {number} length @returns {Uint8Array} */
  take(length) {
    const out = this.bytes.subarray(this.at, this.at + length);
    this.skip(length);
    return out;
  }
}

function readString(reader) {
  const length = reader.u32();
  return Buffer.from(reader.take(length)).toString("utf8");
}

function skipString(reader) {
  reader.skip(reader.u32());
}

function readValType(reader) {
  const type = reader.byte();
  if (type === 0x63 || type === 0x64) reader.sleb();
  return type;
}

function skipLimits(reader) {
  const flags = reader.u32();
  const is64 = (flags & 0x04) !== 0;
  if (is64) reader.skipUleb();
  else reader.u32();
  if ((flags & 0x01) !== 0) {
    if (is64) reader.skipUleb();
    else reader.u32();
  }
}

function skipImportDescriptor(reader, kind) {
  if (kind === 0x00) {
    reader.u32();
    return true;
  }
  if (kind === 0x01) {
    readValType(reader);
    skipLimits(reader);
  } else if (kind === 0x02) {
    skipLimits(reader);
  } else if (kind === 0x03) {
    readValType(reader);
    reader.byte();
  } else if (kind === 0x04) {
    reader.byte();
    reader.u32();
  } else {
    throw new Error(`unknown import kind 0x${kind.toString(16)}`);
  }
  return false;
}

function countImportedFunctions(sections) {
  const section = sections.find((candidate) => candidate.id === 2);
  if (!section) return 0;
  const reader = new Reader(section.body);
  const count = reader.u32();
  let functions = 0;
  for (let i = 0; i < count; i += 1) {
    skipString(reader);
    skipString(reader);
    if (skipImportDescriptor(reader, reader.byte())) functions += 1;
  }
  return functions;
}

function parseNameSubsections(reader, names) {
  while (!reader.eof) {
    const id = reader.byte();
    const size = reader.u32();
    const sub = new Reader(reader.take(size));
    if (id !== 1) continue;
    const count = sub.u32();
    for (let i = 0; i < count; i += 1) {
      const index = sub.u32();
      names.set(index, readString(sub));
    }
  }
}

function parseFunctionNames(sections) {
  let found = false;
  const names = new Map();
  for (const section of sections) {
    if (section.id !== 0) continue;
    const reader = new Reader(section.body);
    if (readString(reader) !== "name") continue;
    found = true;
    parseNameSubsections(reader, names);
  }
  if (!found) throw new Error("wasm-branch-hints: missing name section for run_u32");
  return names;
}

function stripHash(name) {
  return name.replace(/\[[0-9a-f]+\]/g, "");
}

function findRunU32(names) {
  const matches = [];
  for (const [index, raw] of names) {
    const stripped = stripHash(raw);
    if (RUN_U32.test(stripped) || RUN_U32.test(raw)) matches.push(index);
  }
  if (matches.length === 0) {
    throw new Error("wasm-branch-hints: expected 1 run_u32 function, found 0");
  }
  if (matches.length > 1) {
    throw new Error(
      `wasm-branch-hints: expected 1 run_u32 function, found ${matches.length} (multiple)`,
    );
  }
  return matches[0];
}

function parseSections(wasm) {
  const header = Buffer.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
  if (wasm.length < 8 || !header.equals(Buffer.from(wasm.subarray(0, 8)))) {
    throw new Error("not a WebAssembly module");
  }
  const reader = new Reader(wasm.subarray(8));
  const sections = [];
  while (!reader.eof) {
    const id = reader.byte();
    const body = reader.take(reader.u32());
    sections.push({ id, body });
  }
  return sections;
}

function extractFunctionBody(sections, funcIndex, importCount) {
  const code = sections.find((section) => section.id === 10);
  if (!code) throw new Error("wasm-branch-hints: module has no Code section");
  const definedIndex = funcIndex - importCount;
  if (definedIndex < 0) {
    throw new Error(
      `wasm-branch-hints: run_u32 index ${funcIndex} is below import count ${importCount}`,
    );
  }
  const reader = new Reader(code.body);
  const count = reader.u32();
  if (definedIndex >= count) {
    throw new Error(
      `wasm-branch-hints: run_u32 index ${funcIndex} is out of range of Code section`,
    );
  }
  for (let i = 0; i < definedIndex; i += 1) reader.skip(reader.u32());
  return reader.take(reader.u32());
}

function skipLocals(reader) {
  const groups = reader.u32();
  for (let i = 0; i < groups; i += 1) {
    reader.u32();
    readValType(reader);
  }
}

function readBlockType(reader) {
  const type = reader.byte();
  if (!BLOCK_TYPES.has(type)) {
    reader.at -= 1;
    reader.sleb();
  }
}

function readMemArg(reader) {
  const align = reader.u32();
  if ((align & 0x40) !== 0) reader.u32();
  reader.u32();
}

function readTryTable(reader) {
  readBlockType(reader);
  const count = reader.u32();
  for (let i = 0; i < count; i += 1) {
    const kind = reader.byte();
    if (kind === 0 || kind === 1) {
      reader.u32();
      reader.u32();
    } else if (kind === 2 || kind === 3) {
      reader.u32();
    } else {
      throw new Error(`unknown try_table catch kind 0x${kind.toString(16)}`);
    }
  }
}

function readMiscOp(reader, off) {
  const sub = reader.u32();
  if (sub <= 7) return;
  if (sub === 9 || sub === 11 || sub === 13 || sub === 15 || sub === 16 || sub === 17) {
    reader.u32();
    return;
  }
  if (sub === 8 || sub === 10 || sub === 12 || sub === 14) {
    reader.u32();
    reader.u32();
    return;
  }
  throw new Error(`unknown 0xfc opcode 0x${sub.toString(16)} at byte ${off}`);
}

function readSimdOp(reader) {
  const sub = reader.u32();
  if (sub <= 11 || (sub >= 92 && sub <= 93)) {
    readMemArg(reader);
  } else if (sub === 12 || sub === 13) {
    reader.skip(16);
  } else if (sub >= 21 && sub <= 34) {
    reader.skip(1);
  } else if (sub >= 84 && sub <= 91) {
    readMemArg(reader);
    reader.skip(1);
  }
}

function isNoImmediate(op) {
  return (
    op === 0x00 ||
    op === 0x01 ||
    op === 0x05 ||
    op === 0x0a ||
    op === 0x0b ||
    op === 0x0f ||
    op === 0x1a ||
    op === 0x1b ||
    (op >= 0x45 && op <= 0xc4) ||
    op === 0xd1
  );
}

function readImmediate(reader, op, off) {
  if (isNoImmediate(op)) return null;
  if (op === 0x02 || op === 0x03 || op === 0x04) {
    readBlockType(reader);
    return null;
  }
  if (op === 0x1f) {
    readTryTable(reader);
    return null;
  }
  if (op === 0x0e) {
    const count = reader.u32();
    const labels = [];
    for (let i = 0; i <= count; i += 1) labels.push(reader.u32());
    return labels;
  }
  if (op === 0x11 || op === 0x13) {
    reader.u32();
    reader.u32();
    return null;
  }
  if (op === 0x14 || op === 0x15) {
    reader.u32();
    return null;
  }
  if (op === 0x1c) {
    const count = reader.u32();
    for (let i = 0; i < count; i += 1) readValType(reader);
    return null;
  }
  if (op >= 0x28 && op <= 0x3e) {
    readMemArg(reader);
    return null;
  }
  if (op === 0x41 || op === 0x42) {
    reader.sleb();
    return null;
  }
  if (op === 0x43) {
    reader.skip(4);
    return null;
  }
  if (op === 0x44) {
    reader.skip(8);
    return null;
  }
  if (op === 0xd0) {
    reader.sleb();
    return null;
  }
  if (op === 0xd5 || op === 0xd6) {
    reader.u32();
    return null;
  }
  if (op === 0xfc) {
    readMiscOp(reader, off);
    return null;
  }
  if (op === 0xfd) {
    readSimdOp(reader);
    return null;
  }
  const singleU32 =
    op === 0x08 ||
    op === 0x0c ||
    op === 0x0d ||
    op === 0x10 ||
    op === 0x12 ||
    (op >= 0x20 && op <= 0x26) ||
    op === 0x3f ||
    op === 0x40 ||
    op === 0xd2;
  if (singleU32) return reader.u32();
  throw new Error(`unknown Wasm opcode 0x${op.toString(16)} at byte ${off}`);
}

function walkBody(body) {
  const reader = new Reader(body);
  skipLocals(reader);
  const ops = [];
  while (!reader.eof) {
    const off = reader.at;
    const op = reader.byte();
    ops.push({ off, op, imm: readImmediate(reader, op, off) });
  }
  return ops;
}

function resolveBranchDepth(stack, depth) {
  if (depth >= stack.length) return -1;
  return stack[stack.length - 1 - depth].start;
}

function innermostLoop(stack) {
  for (let i = stack.length - 1; i >= 0; i -= 1) {
    if (stack[i].kind === "loop") return stack[i].start;
  }
  return null;
}

function buildControlFlow(ops) {
  const stack = [];
  const blockByStart = new Map();
  const elseBlock = new Map();
  const brTarget = new Array(ops.length);
  const brTableTargets = new Array(ops.length);
  const dispatchLoop = new Array(ops.length);
  for (let i = 0; i < ops.length; i += 1) {
    const { op, imm } = ops[i];
    if (BLOCK_KIND.has(op)) {
      const block = { kind: BLOCK_KIND.get(op), start: i, elseIdx: null, endIdx: null };
      stack.push(block);
      blockByStart.set(i, block);
      continue;
    }
    if (op === 0x05) {
      const top = stack[stack.length - 1];
      if (top) {
        top.elseIdx = i;
        elseBlock.set(i, top);
      }
      continue;
    }
    if (op === 0x0b) {
      const top = stack.pop();
      if (top) top.endIdx = i;
      continue;
    }
    if (op === 0x0c || op === 0x0d) {
      brTarget[i] = resolveBranchDepth(stack, imm);
    } else if (op === 0x0e) {
      brTableTargets[i] = imm.map((depth) => resolveBranchDepth(stack, depth));
      dispatchLoop[i] = innermostLoop(stack);
    }
  }
  return { blockByStart, elseBlock, brTarget, brTableTargets, dispatchLoop };
}

function dispatchLoopStarts(ops, flow) {
  const tables = [];
  for (let i = 0; i < ops.length; i += 1) {
    if (ops[i].op === 0x0e) tables.push(i);
  }
  let selected = tables.filter((i) => ops[i].imm.length >= 32);
  if (selected.length === 0) {
    const candidates = tables.filter((i) => ops[i].imm.length >= 2);
    if (candidates.length === 0) {
      throw new Error("wasm-branch-hints: run_u32 has no br_table dispatch loop");
    }
    let best = candidates[0];
    for (const i of candidates) {
      if (ops[i].imm.length > ops[best].imm.length) best = i;
    }
    selected = [best];
  }
  const loops = [];
  for (const i of selected) {
    const loop = flow.dispatchLoop[i];
    if (loop !== null && !loops.includes(loop)) loops.push(loop);
  }
  if (loops.length === 0) {
    throw new Error("wasm-branch-hints: run_u32 has no br_table dispatch loop");
  }
  return loops;
}

function makeTargetOp(ops, blockByStart) {
  return (start) => {
    if (start === -1) return ops.length;
    const block = blockByStart.get(start);
    if (!block) throw new Error(`wasm-branch-hints: unknown branch target ${start}`);
    if (block.kind === "loop") return block.start;
    return block.endIdx === null ? ops.length : block.endIdx + 1;
  };
}

function pushUnique(list, value) {
  if (!list.includes(value)) list.push(value);
}

function addBrTableSuccs(out, targets, targetOp) {
  for (const target of targets) pushUnique(out, targetOp(target));
}

function addCallSucc(out, i, imm, funcNames) {
  const name = stripHash(funcNames.get(imm) ?? "");
  if (NON_COLD_CALL.test(name)) out.push(i + 1);
}

function addIfSuccs(out, i, flow, ops) {
  const block = flow.blockByStart.get(i);
  const end = block.endIdx === null ? ops.length : block.endIdx + 1;
  out.push(i + 1);
  out.push(block.elseIdx !== null ? block.elseIdx + 1 : end);
}

function addOpSuccs(out, i, ops, flow, funcNames, targetOp) {
  const { op, imm } = ops[i];
  if (op === 0x00 || op === 0x08 || op === 0x0a || op === 0x0f) return;
  if (op === 0x10) {
    addCallSucc(out, i, imm, funcNames);
    return;
  }
  if (op === 0x11 || op === 0x12 || op === 0x13 || op === 0x14 || op === 0x15) return;
  if (op === 0x0c) {
    out.push(targetOp(flow.brTarget[i]));
    return;
  }
  if (op === 0x0d) {
    out.push(i + 1);
    out.push(targetOp(flow.brTarget[i]));
    return;
  }
  if (op === 0x0e) {
    addBrTableSuccs(out, flow.brTableTargets[i], targetOp);
    return;
  }
  if (op === 0x04) {
    addIfSuccs(out, i, flow, ops);
    return;
  }
  if (op === 0x05) {
    const block = flow.elseBlock.get(i);
    out.push(block && block.endIdx !== null ? block.endIdx + 1 : i + 1);
    return;
  }
  out.push(i + 1);
}

function buildSuccessors(ops, flow, funcNames, targetOp) {
  const succs = Array.from({ length: ops.length + 1 }, () => []);
  for (let i = 0; i < ops.length; i += 1) {
    addOpSuccs(succs[i], i, ops, flow, funcNames, targetOp);
  }
  return succs;
}

function hotFrom(succs, seeds) {
  const count = succs.length;
  const preds = Array.from({ length: count }, () => []);
  for (let i = 0; i < count; i += 1) {
    for (const dest of succs[i]) preds[dest].push(i);
  }
  const hot = new Uint8Array(count);
  const queue = [];
  for (const seed of seeds) {
    if (!hot[seed]) {
      hot[seed] = 1;
      queue.push(seed);
    }
  }
  for (let q = 0; q < queue.length; q += 1) {
    const node = queue[q];
    for (const pred of preds[node]) {
      if (!hot[pred]) {
        hot[pred] = 1;
        queue.push(pred);
      }
    }
  }
  return hot;
}

function collectHints(ops, flow, hot, targetOp) {
  const hints = [];
  for (let i = 0; i < ops.length; i += 1) {
    const { off, op } = ops[i];
    if (op === 0x04) {
      const block = flow.blockByStart.get(i);
      const end = block.endIdx === null ? ops.length : block.endIdx + 1;
      const elseStart = block.elseIdx !== null ? block.elseIdx + 1 : end;
      const thenHot = hot[i + 1] === 1;
      const elseHot = hot[elseStart] === 1;
      if (thenHot !== elseHot) hints.push([off, thenHot ? 1 : 0]);
    } else if (op === 0x0d) {
      const takenHot = hot[targetOp(flow.brTarget[i])] === 1;
      const fallHot = hot[i + 1] === 1;
      if (takenHot !== fallHot) hints.push([off, takenHot ? 1 : 0]);
    }
  }
  hints.sort((a, b) => a[0] - b[0]);
  if (hints.length === 0) {
    throw new Error("wasm-branch-hints: run_u32 produced no branch hints");
  }
  return hints;
}

function validateNonColdCalls(ops, funcNames) {
  const called = new Set();
  for (const { op, imm } of ops) {
    if (op === 0x10) called.add(stripHash(funcNames.get(imm) ?? ""));
  }
  const unmatched = [];
  for (const { pattern, re } of NON_COLD_CALL_RULES) {
    let matched = false;
    for (const name of called) {
      if (re.test(name)) {
        matched = true;
        break;
      }
    }
    if (!matched) unmatched.push(pattern);
  }
  if (unmatched.length > 0) {
    throw new Error(
      `wasm-branch-hints: unmatched NON_COLD_CALL pattern(s) in run_u32: ${unmatched.join(", ")}`,
    );
  }
}

function analyzeRunU32(body, funcNames, strict) {
  const ops = walkBody(body);
  if (strict) validateNonColdCalls(ops, funcNames);
  const flow = buildControlFlow(ops);
  const targetOp = makeTargetOp(ops, flow.blockByStart);
  const loops = dispatchLoopStarts(ops, flow);
  const succs = buildSuccessors(ops, flow, funcNames, targetOp);
  const hot = hotFrom(succs, loops);
  return collectHints(ops, flow, hot, targetOp);
}

function u32(value) {
  const out = [];
  let rest = value;
  do {
    const next = Math.floor(rest / 128);
    out.push((rest % 128) | (next > 0 ? 0x80 : 0));
    rest = next;
  } while (rest > 0);
  return Buffer.from(out);
}

function isHintSection(section) {
  if (section.id !== 0) return false;
  const reader = new Reader(section.body);
  return readString(reader) === HINT_SECTION;
}

function encodeHintSection(funcIndex, hints) {
  const parts = [];
  const name = Buffer.from(HINT_SECTION);
  parts.push(u32(name.length), name, u32(1), u32(funcIndex), u32(hints.length));
  for (const [off, value] of hints) parts.push(u32(off), Buffer.from([0x01, value]));
  return Buffer.concat(parts);
}

function writeSections(sections) {
  const parts = [Buffer.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0])];
  for (const { id, body } of sections) {
    parts.push(Buffer.from([id]), u32(body.length), body);
  }
  return Buffer.concat(parts);
}

/** @param {Uint8Array} wasm @param {{ strict?: boolean }} [options]
 * @returns {{ wasm: Buffer, funcIndex: number, hintCount: number, addedBytes: number }} */
export function addRunU32BranchHints(wasm, options = {}) {
  const strict = options.strict === true;
  const sections = parseSections(wasm);
  const importCount = countImportedFunctions(sections);
  const funcNames = parseFunctionNames(sections);
  const funcIndex = findRunU32(funcNames);
  const body = extractFunctionBody(sections, funcIndex, importCount);
  const hints = analyzeRunU32(body, funcNames, strict);
  const filtered = sections.filter((section) => !isHintSection(section));
  const hintSection = { id: 0, body: encodeHintSection(funcIndex, hints) };
  const codeIndex = filtered.findIndex((section) => section.id === 10);
  if (codeIndex < 0) throw new Error("wasm-branch-hints: module has no Code section");
  filtered.splice(codeIndex, 0, hintSection);
  const output = writeSections(filtered);
  if (!WebAssembly.validate(output)) {
    throw new Error("branch-hinted Wasm failed WebAssembly.validate");
  }
  return {
    wasm: output,
    funcIndex,
    hintCount: hints.length,
    addedBytes: output.length - wasm.length,
  };
}

function main() {
  const { values, positionals } = parseArgs({
    args: process.argv.slice(2),
    allowPositionals: true,
    options: {
      out: { type: "string" },
      strict: { type: "boolean", default: false },
    },
  });
  const input = positionals[0];
  if (!input || positionals.length > 1) {
    throw new Error("usage: wasm-branch-hints.mjs <input.wasm> [--out <output.wasm>] [--strict]");
  }
  const inputPath = resolve(input);
  const outputPath = values.out ? resolve(values.out) : inputPath;
  const result = addRunU32BranchHints(readFileSync(inputPath), { strict: values.strict });
  writeFileSync(outputPath, result.wasm);
  console.log(
    `[branch-hints] run_u32 (#${result.funcIndex}): ${result.hintCount} hints (+${result.addedBytes} B)`,
  );
}

if (import.meta.main) main();

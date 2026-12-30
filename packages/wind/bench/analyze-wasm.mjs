// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes a Wasm module into per-function and data-section measurements.

import { execFileSync } from "node:child_process";

const decoder = new TextDecoder();
const DEALLOC = /__rust_dealloc|drop_in_place|drop_glue/;
const PANIC = /core::panicking|slice_index|unwrap_failed/;
const FMT = /core::fmt|alloc::fmt/;
const ALLOC_LOOP = /__rust_alloc|__rust_realloc|RawVec.*grow|finish_grow/;
const COPY_LOOP = /memcpy|memmove/;
const U128 = /__multi3|__udivti3|__umodti3|__divti3|__modti3/;
const COLD_FIELD = { d: "deallocs", p: "panics", f: "fmtCalls" };
const ZERO_RUN = 16;
const PATH_MIN = 8;
const DUP_MIN = 32;
const STRING_MIN = 64;
const STRING_PREVIEW = 80;
const NATURAL_ALIGN = [2, 3, 2, 3, 0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 2, 3, 2, 3, 0, 1, 0, 1, 2];
const BASE0 = {
  insns: 0,
  stackBytes: 0,
  spMemOps: 0,
  memOps: 0,
  callIndirect: 0,
  tryTables: 0,
};
const LOOP0 = {
  allocInLoop: 0,
  boundsInLoop: 0,
  divInLoop: 0,
  u128Emulated: 0,
  copyInLoop: 0,
  byteLoadsInLoop: 0,
  simdOps: 0,
  reinterpretOps: 0,
  unalignedMemInLoop: 0,
  globalOpsInLoop: 0,
  largeValueCopies: 0,
  maxCopyBytes: 0,
};
const FLOW0 = {
  loops: 0,
  maxLoopDepth: 0,
  branches: 0,
  maxBrTable: 0,
  maxBranchChain: 0,
  branchDensity: 0,
  traps: 0,
};
const COLD0 = { deallocs: 0, panics: 0, fmtCalls: 0 };
const OP_KIND = new Uint8Array(256);

// Matches profile.mjs so names join across the two reports.
const clean = (name) =>
  name.replace(/^wind_bench\.wasm\./, "").replace(/\[[0-9a-f]+\]|::h[0-9a-f]{16}$/g, "");

for (const op of [0x01, 0x05, 0x0a, 0x0f, 0x19, 0x1a, 0x1b, 0xd1, 0xd3, 0xd4]) OP_KIND[op] = 1;
for (const op of [0x07, 0x08, 0x09, 0x14, 0x15, 0x25, 0x26, 0x3f, 0x40, 0xd2, 0xd5, 0xd6])
  OP_KIND[op] = 2;
for (let op = 0x20; op <= 0x24; op++) OP_KIND[op] = 3;

function u32(bytes, c) {
  let value = 0;
  let shift = 0;
  for (;;) {
    const byte = bytes[c.at++];
    value |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) return value >>> 0;
    shift += 7;
  }
}

function s32(bytes, c) {
  let value = 0;
  let shift = 0;
  let byte;
  do {
    byte = bytes[c.at++];
    value |= (byte & 0x7f) << shift;
    shift += 7;
  } while (byte & 0x80);
  if (shift < 32 && byte & 0x40) value |= -1 << shift;
  return value;
}

function skipLeb(bytes, c) {
  let byte;
  do byte = bytes[c.at++];
  while (byte & 0x80);
}

function memarg(bytes, c) {
  const align = u32(bytes, c);
  u32(bytes, c);
  return align;
}

function skipLimits(bytes, c) {
  const flags = u32(bytes, c);
  u32(bytes, c);
  if (flags & 1) u32(bytes, c);
}

function parseImports(bytes, c) {
  let functions = 0;
  for (let i = u32(bytes, c); i > 0; i--) {
    for (let j = 0; j < 2; j++) {
      const length = u32(bytes, c);
      c.at += length;
    }
    const kind = bytes[c.at++];
    if (kind === 0) {
      u32(bytes, c);
      functions++;
    } else if (kind === 1) c.at++;
    else if (kind === 3) c.at += 2;
    else if (kind === 4) c.at++;
    if (kind === 1 || kind === 2) skipLimits(bytes, c);
    else if (kind === 4) u32(bytes, c);
  }
  return functions;
}

function parseExports(bytes, c, exported) {
  for (let count = u32(bytes, c); count > 0; count--) {
    const length = u32(bytes, c);
    c.at += length;
    const kind = bytes[c.at++];
    const index = u32(bytes, c);
    if (kind === 0) exported.add(index);
  }
}

function parseNameSection(bytes, c, end, names) {
  while (c.at < end) {
    const id = bytes[c.at++];
    const size = u32(bytes, c);
    const next = c.at + size;
    if (id === 1) {
      for (let i = u32(bytes, c); i > 0; i--) {
        const index = u32(bytes, c);
        const length = u32(bytes, c);
        names.set(index, clean(decoder.decode(bytes.subarray(c.at, c.at + length))));
        c.at += length;
      }
    }
    c.at = next;
  }
}

function skipExpr(bytes, c, refs) {
  let value = 0;
  for (;;) {
    const op = bytes[c.at++];
    if (op === 0x0b) return value;
    if (op === 0x41) value = s32(bytes, c);
    else if (op === 0x42) skipLeb(bytes, c);
    else if (op === 0x23) u32(bytes, c);
    else if (op === 0xd0) skipLeb(bytes, c);
    else if (op === 0xd2) {
      value = u32(bytes, c);
      if (refs) refs.add(value);
    } else throw new Error("unsupported const expr opcode 0x" + op.toString(16));
  }
}

function parseData(bytes, c) {
  const segments = [];
  for (let count = u32(bytes, c); count > 0; count--) {
    const flags = u32(bytes, c);
    if (flags === 2) u32(bytes, c);
    const offset = flags === 1 ? 0 : skipExpr(bytes, c);
    const size = u32(bytes, c);
    if (flags !== 1) segments.push({ offset, bytes: bytes.subarray(c.at, c.at + size) });
    c.at += size;
  }
  return segments;
}

function parseTables(bytes, c) {
  let tables = 0;
  for (let count = u32(bytes, c); count > 0; count--) {
    c.at++;
    skipLimits(bytes, c);
    tables++;
  }
  return tables;
}

function parseElem(bytes, c, elem, end) {
  for (let count = u32(bytes, c); count > 0; count--) {
    const flags = u32(bytes, c);
    if (flags > 7) {
      c.at = end;
      return;
    }
    const passive = flags === 1 || flags === 5;
    const declarative = flags === 3 || flags === 7;
    if (passive) elem.passive++;
    else if (declarative) elem.declarative++;
    else elem.active++;
    if (flags === 2 || flags === 6) u32(bytes, c);
    if (!passive && !declarative) skipExpr(bytes, c);
    if (flags !== 0 && flags !== 4) c.at++;
    const refExpr = flags >= 4;
    for (let n = u32(bytes, c); n > 0; n--) {
      if (refExpr) skipExpr(bytes, c, elem.functions);
      else elem.functions.add(u32(bytes, c));
    }
  }
}

const isPathChar = (code) =>
  (code >= 48 && code <= 57) ||
  (code >= 65 && code <= 90) ||
  (code >= 97 && code <= 122) ||
  code === 95 ||
  code === 47 ||
  code === 46 ||
  code === 45;

function countPaths(text, audit) {
  let at = 0;
  while (at < text.length) {
    const needle = text.startsWith("packages/", at) ? 8 : text.startsWith("src/", at) ? 4 : 0;
    if (!needle) {
      at++;
      continue;
    }
    let end = at + needle;
    let last = -1;
    while (end < text.length && isPathChar(text.charCodeAt(end))) {
      if (
        text.charCodeAt(end) === 46 &&
        text.charCodeAt(end + 1) === 114 &&
        text.charCodeAt(end + 2) === 115
      )
        last = end + 3;
      end++;
    }
    if (last > at + needle + 3) {
      audit.paths++;
      audit.pathBytes += last - at;
      at = end;
    } else if (last < 0) break;
    else at += needle;
  }
}

function addRun(audit, slice, offset, runs) {
  if (slice.length < PATH_MIN) return;
  const text = decoder.decode(slice);
  countPaths(text, audit);
  if (slice.length >= DUP_MIN) runs.set(text, (runs.get(text) ?? 0) + 1);
  if (slice.length < STRING_MIN) return;
  audit.strings.push({ offset, length: slice.length, text: text.slice(0, STRING_PREVIEW) });
}

function auditData(segments) {
  const audit = {
    total: 0,
    activeSegments: segments.length,
    zeroRun: 0,
    printable: 0,
    binaryTableBytes: 0,
    paths: 0,
    pathBytes: 0,
    strings: [],
  };
  const runs = new Map();
  for (const { offset, bytes } of segments) {
    audit.total += bytes.length;
    let start = -1;
    let zeros = 0;
    for (let i = 0; i < bytes.length; i++) {
      const byte = bytes[i];
      if (byte === 0) zeros++;
      else {
        if (zeros >= ZERO_RUN) audit.zeroRun += zeros;
        zeros = 0;
      }
      if ((byte >= 0x20 && byte <= 0x7e) || byte === 9 || byte === 10 || byte === 13) {
        audit.printable++;
        if (start < 0) start = i;
      } else if (start >= 0) {
        if (i - start >= PATH_MIN) addRun(audit, bytes.subarray(start, i), offset + start, runs);
        start = -1;
      }
    }
    if (zeros >= ZERO_RUN) audit.zeroRun += zeros;
    if (start >= 0 && bytes.length - start >= PATH_MIN)
      addRun(audit, bytes.subarray(start), offset + start, runs);
  }
  const dupTop = [];
  let count = 0,
    wastedBytes = 0;
  for (const [text, copies] of runs) {
    if (copies < 2) continue;
    const bytes = text.length;
    count++;
    wastedBytes += (copies - 1) * bytes;
    dupTop.push({ bytes, copies, preview: text.slice(0, STRING_PREVIEW) });
  }
  dupTop.sort((a, b) => (b.copies - 1) * b.bytes - (a.copies - 1) * a.bytes);
  dupTop.splice(10);
  audit.duplicateStrings = { count, wastedBytes, top: dupTop };
  audit.binaryTableBytes = audit.total - audit.printable - audit.zeroRun;
  audit.strings.sort((a, b) => b.length - a.length);
  audit.strings.splice(10);
  return audit;
}

function skipLocals(bytes, c) {
  let locals = 0;
  for (let groups = u32(bytes, c); groups > 0; groups--) {
    locals += u32(bytes, c);
    c.at++;
  }
  return locals;
}

function skipTryTable(bytes, c, fn, blocks) {
  fn.tryTables++;
  skipLeb(bytes, c);
  blocks.push(false);
  for (let i = u32(bytes, c); i > 0; i--) {
    const catchKind = bytes[c.at++];
    if (catchKind <= 1) u32(bytes, c);
    u32(bytes, c);
  }
}

function decodePrefixed(op, bytes, c, fn, loopDepth, prevConst) {
  if (op === 0xfc) {
    const sub = u32(bytes, c);
    if (sub === 10 || sub === 11) {
      if (loopDepth > 0) fn.copyInLoop++;
      if (sub === 10 && prevConst >= 32) {
        fn.largeValueCopies++;
        if (prevConst > fn.maxCopyBytes) fn.maxCopyBytes = prevConst;
      }
    }
    if (sub === 8 || sub === 10 || sub === 12 || sub === 14) {
      u32(bytes, c);
      u32(bytes, c);
    } else if (sub === 9 || sub === 11 || sub === 13 || (sub >= 15 && sub <= 17)) u32(bytes, c);
    return;
  }
  if (op === 0xfd) {
    const sub = u32(bytes, c);
    fn.simdOps++;
    if (sub <= 11 || (sub >= 84 && sub <= 93)) {
      const align = memarg(bytes, c);
      if (sub >= 84 && sub <= 91) c.at++;
      fn.memOps++;
      if (loopDepth > 0 && (sub === 0 || sub === 11) && align < 4) fn.unalignedMemInLoop++;
    } else if (sub <= 13) c.at += 16;
    else if (sub >= 21 && sub <= 34) c.at++;
    return;
  }
  if (u32(bytes, c) === 3) c.at++;
  else {
    memarg(bytes, c);
    fn.memOps++;
  }
}

function decodeFunction(bytes, c, end, index) {
  const fn = {
    index,
    locals: skipLocals(bytes, c),
    calls: [],
    loopCalls: [],
    ...BASE0,
    ...LOOP0,
    ...FLOW0,
    ...COLD0,
  };
  const prologue = [];
  const blocks = [];
  let loopDepth = 0;
  let spLocal = -1;
  let prevGet = -1;
  let prevConst = -1;
  let branchChain = 0;
  while (c.at < end) {
    const op = bytes[c.at++];
    fn.insns++;
    let imm = 0;
    const kind = OP_KIND[op];
    if (op >= 0x28 && op <= 0x3e) {
      const align = memarg(bytes, c);
      fn.memOps++;
      if (prevGet >= 0 && prevGet === spLocal) fn.spMemOps++;
      if (loopDepth > 0 && align < NATURAL_ALIGN[op - 0x28]) fn.unalignedMemInLoop++;
    } else if (kind === 2) {
      u32(bytes, c);
    } else if (kind === 3) {
      imm = u32(bytes, c);
      if (loopDepth > 0 && (op === 0x23 || op === 0x24) && imm !== 0) fn.globalOpsInLoop++;
    } else if (kind === 0 && (op < 0x45 || op > 0xc4)) {
      if (op === 0x00) fn.traps++;
      else if ((op >= 0x02 && op <= 0x04) || op === 0x06) {
        if (op === 0x06) fn.tryTables++;
        skipLeb(bytes, c);
        blocks.push(op === 0x03);
        if (op === 0x03) {
          fn.loops++;
          fn.maxLoopDepth = Math.max(fn.maxLoopDepth, ++loopDepth);
        }
      } else if (op === 0x0b || op === 0x18) {
        if (op === 0x18) u32(bytes, c);
        if (blocks.pop()) loopDepth--;
      } else if (op === 0x0c || op === 0x0d) {
        u32(bytes, c);
        fn.branches++;
      } else if (op === 0x0e) {
        const count = u32(bytes, c);
        for (let i = 0; i <= count; i++) u32(bytes, c);
        fn.branches++;
        if (count + 1 > fn.maxBrTable) fn.maxBrTable = count + 1;
      } else if (op === 0x10 || op === 0x12) {
        imm = u32(bytes, c);
        fn.calls.push(imm);
        if (loopDepth > 0) fn.loopCalls.push(imm);
      } else if (op === 0x11 || op === 0x13) {
        u32(bytes, c);
        u32(bytes, c);
        fn.callIndirect++;
      } else if (op === 0x1c) {
        const count = u32(bytes, c);
        c.at += count;
      } else if (op === 0x1f) {
        skipTryTable(bytes, c, fn, blocks);
      } else if (op === 0x41) {
        imm = s32(bytes, c);
      } else if (op === 0x42 || op === 0xd0) {
        skipLeb(bytes, c);
      } else if (op === 0x43 || op === 0x44) {
        c.at += op === 0x43 ? 4 : 8;
      } else if (op === 0xfc || op === 0xfd || op === 0xfe) {
        decodePrefixed(op, bytes, c, fn, loopDepth, prevConst);
      } else {
        throw new Error("unknown opcode 0x" + op.toString(16) + " in function " + index);
      }
    }
    if (loopDepth > 0) {
      if ((op >= 0x6d && op <= 0x70) || (op >= 0x7f && op <= 0x82)) fn.divInLoop++;
      if (op === 0x2c || op === 0x2d || op === 0x3a) fn.byteLoadsInLoop++;
    }
    if (op === 0xbd || op === 0xbf) fn.reinterpretOps++;
    if (op === 0x41) prevConst = imm;
    if (op === 0x0d) {
      branchChain++;
      if (branchChain > fn.maxBranchChain) fn.maxBranchChain = branchChain;
    } else if (
      op === 0x10 ||
      op === 0x11 ||
      op === 0x12 ||
      op === 0x13 ||
      op === 0x03 ||
      op === 0x0e
    ) {
      branchChain = 0;
    }
    if (prologue.length < 5) {
      prologue.push([op, imm]);
      if (prologue.length === 5) {
        const [g, k, arith, local, set] = prologue;
        const amount = arith[0] === 0x6b ? k[1] : arith[0] === 0x6a ? -k[1] : 0;
        const isSp = g[0] === 0x23 && g[1] === 0 && k[0] === 0x41 && amount > 0;
        const stored = (local[0] === 0x22 || local[0] === 0x21) && set[0] === 0x24;
        if (isSp && stored && set[1] === 0) {
          fn.stackBytes = amount;
          spLocal = local[1];
        }
      }
    }
    prevGet = op === 0x20 ? imm : -1;
  }
  fn.branchDensity = fn.insns ? Math.round((fn.branches * 10000) / fn.insns) / 100 : 0;
  return fn;
}

/** Decodes a Wasm module and returns section, function, table, and data audits.
 * @param {Uint8Array} wasm @returns {object} */
export function analyzeWasm(wasm) {
  const magic = wasm.length >= 8 && wasm[0] === 0 && wasm[1] === 0x61 && wasm[2] === 0x73;
  if (!magic || wasm[3] !== 0x6d) throw new Error("not a Wasm module");
  const c = { at: 8 };
  const names = new Map();
  const exported = new Set();
  const functions = [];
  const elem = { active: 0, passive: 0, declarative: 0, tables: 0, functions: new Set() };
  let segments = [];
  const sections = { code: 0, data: 0, customName: 0, customOther: 0 };
  let imported = 0;
  while (c.at < wasm.length) {
    const id = wasm[c.at++];
    const size = u32(wasm, c);
    const end = c.at + size;
    if (id === 2) imported = parseImports(wasm, c);
    else if (id === 4) elem.tables = parseTables(wasm, c);
    else if (id === 7) parseExports(wasm, c, exported);
    else if (id === 9) {
      try {
        parseElem(wasm, c, elem, end);
      } catch {
        c.at = end;
      }
    } else if (id === 10) {
      sections.code += size;
      for (let i = u32(wasm, c); i > 0; i--) {
        const bodySize = u32(wasm, c);
        const bodyEnd = c.at + bodySize;
        const fn = decodeFunction(wasm, c, bodyEnd, imported + functions.length);
        fn.bodyBytes = bodySize;
        functions.push(fn);
        c.at = bodyEnd;
      }
    } else if (id === 11) {
      sections.data += size;
      segments = parseData(wasm, c);
    } else if (id === 0) {
      const length = u32(wasm, c);
      const name = decoder.decode(wasm.subarray(c.at, c.at + length));
      c.at += length;
      if (name === "name") {
        sections.customName += size;
        parseNameSection(wasm, c, end, names);
      } else sections.customOther += size;
    }
    c.at = end;
  }
  const cold = new Map();
  for (const [index, name] of names) {
    cold.set(index, DEALLOC.test(name) ? "d" : PANIC.test(name) ? "p" : FMT.test(name) ? "f" : "");
  }
  const callers = new Map();
  for (const fn of functions) {
    fn.name = names.get(fn.index) ?? "func_" + fn.index;
    fn.exported = exported.has(fn.index);
    fn.inTable = elem.functions.has(fn.index);
    for (const callee of fn.calls) callers.set(callee, (callers.get(callee) ?? 0) + 1);
  }
  for (const fn of functions) {
    fn.fanIn = callers.get(fn.index) ?? 0;
    fn.pinned = !fn.exported && fn.fanIn === 0;
    for (const callee of fn.calls) {
      const field = COLD_FIELD[cold.get(callee)];
      if (field) fn[field]++;
      if (U128.test(names.get(callee) ?? "")) fn.u128Emulated++;
    }
    for (const callee of fn.loopCalls) {
      const name = names.get(callee) ?? "";
      if (ALLOC_LOOP.test(name)) fn.allocInLoop++;
      if (PANIC.test(name)) fn.boundsInLoop++;
      if (COPY_LOOP.test(name)) fn.copyInLoop++;
    }
  }
  const elemSummary = {
    active: elem.active,
    passive: elem.passive,
    declarative: elem.declarative,
    tables: elem.tables,
    entries: elem.functions.size,
  };
  return {
    totalBytes: wasm.length,
    sections,
    elem: elemSummary,
    functions,
    data: auditData(segments),
  };
}

/** Parses `rustc -Zprint-type-sizes` output into per-type byte and padding records.
 * @param {string} text @returns {object[]} */
export function parseTypeSizes(text) {
  const types = [];
  let cur = null;
  for (const line of text.split("\n")) {
    const head = line.match(/^print-type-size type: `(.+)`: (\d+) bytes, alignment: (\d+) bytes/);
    if (head) {
      cur = { name: head[1], bytes: Number(head[2]), align: Number(head[3]), padding: 0 };
      types.push(cur);
      continue;
    }
    const pad = line.match(/^print-type-size\s+padding: (\d+) bytes/);
    if (pad && cur) cur.padding += Number(pad[1]);
  }
  return types;
}

function parseCodePrint(text) {
  const blocks = [];
  let cur = null;
  for (const line of text.split("\n")) {
    if (line.startsWith("--- WebAssembly code ---")) {
      cur = { name: "", index: -1, size: 0, spills: 0 };
      blocks.push(cur);
      continue;
    }
    if (!cur) continue;
    if (line.startsWith("name: ")) cur.name = clean(line.slice(6).trim());
    else if (line.startsWith("index: ")) cur.index = Number(line.slice(7));
    else {
      const size = line.match(/^Instructions \(size = (\d+)\)/);
      if (size) cur.size = Number(size[1]);
    }
    cur.spills += (line.match(/\[rbp-|\[rsp\+/g) ?? []).length;
  }
  return blocks;
}

/** Runs V8 TurboFan disassembly on `wasmPath` and counts native x86_64 stack spills.
 * @param {string} wasmPath @returns {{command: string, blocks: object[], error: string | null}} */
export function probeX86Spills(wasmPath) {
  const script = "const fs=require('fs');new WebAssembly.Module(fs.readFileSync(process.argv[1]));";
  const args = ["--no-liftoff", "--print-wasm-code", "-e", script, wasmPath];
  const command = `node --no-liftoff --print-wasm-code -e '${script}' ${wasmPath}`;
  try {
    const stdout = execFileSync(process.execPath, args, {
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
      timeout: 120000,
    });
    if (!stdout) return { command, blocks: [], error: "no output" };
    return { command, blocks: parseCodePrint(stdout), error: null };
  } catch (error) {
    return { command, blocks: [], error: error.message };
  }
}

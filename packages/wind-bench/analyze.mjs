// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses a Wasm module and reports its static shape and microarchitecture suspects.

import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import { average } from "./profile.mjs";

const decoder = new TextDecoder();
const DEALLOC = /__rust_dealloc|drop_in_place|drop_glue/;
const PANIC = /core::panicking|slice_index|unwrap_failed/;
const FMT = /core::fmt|alloc::fmt/;
const ALLOC_CPU = /__rust_(alloc|realloc|dealloc)|dlmalloc/;
const COLD_FIELD = { d: "deallocs", p: "panics", f: "fmtCalls" };
const BASE0 = { insns: 0, stackBytes: 0, spMemOps: 0, memOps: 0, callIndirect: 0 };
const FLOW0 = { loops: 0, maxLoopDepth: 0, branches: 0, traps: 0 };
const COLD0 = { deallocs: 0, panics: 0, fmtCalls: 0 };
const MIB = 1048576;
const OP_KIND = new Uint8Array(256);

// Matches profile.mjs so names join across the two reports.
const clean = (name) =>
  name.replace(/^wind_bench\.wasm\./, "").replace(/\[[0-9a-f]+\]|::h[0-9a-f]{16}$/g, "");
const signed = (value) => (value > 0 ? "+" + value : String(value));
const pad = (value, width) => String(value).padStart(width);

for (const op of [0x01, 0x05, 0x0a, 0x0f, 0x19, 0x1a, 0x1b, 0xd1, 0xd3, 0xd4]) OP_KIND[op] = 1;
for (const op of [0x07, 0x08, 0x09, 0x14, 0x15, 0x25]) OP_KIND[op] = 2;
for (const op of [0x26, 0x3f, 0x40, 0xd2, 0xd5, 0xd6]) OP_KIND[op] = 2;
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
  u32(bytes, c);
  u32(bytes, c);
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

function skipLocals(bytes, c) {
  let locals = 0;
  for (let groups = u32(bytes, c); groups > 0; groups--) {
    locals += u32(bytes, c);
    c.at++;
  }
  return locals;
}

function decodeFunction(bytes, c, end, index) {
  const fn = { index, locals: skipLocals(bytes, c), calls: [], ...BASE0, ...FLOW0, ...COLD0 };
  const prologue = [];
  const blocks = [];
  let loopDepth = 0;
  let spLocal = -1;
  let prevGet = -1;
  while (c.at < end) {
    const op = bytes[c.at++];
    fn.insns++;
    let imm = 0;
    const kind = OP_KIND[op];
    if (op >= 0x28 && op <= 0x3e) {
      memarg(bytes, c);
      fn.memOps++;
      if (prevGet >= 0 && prevGet === spLocal) fn.spMemOps++;
    } else if (kind === 2) {
      u32(bytes, c);
    } else if (kind === 3) {
      imm = u32(bytes, c);
    } else if (kind === 0 && (op < 0x45 || op > 0xc4)) {
      if (op === 0x00) fn.traps++;
      else if ((op >= 0x02 && op <= 0x04) || op === 0x06) {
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
      } else if (op === 0x10 || op === 0x12) {
        imm = u32(bytes, c);
        fn.calls.push(imm);
      } else if (op === 0x11 || op === 0x13) {
        u32(bytes, c);
        u32(bytes, c);
        fn.callIndirect++;
      } else if (op === 0x1c) {
        const count = u32(bytes, c);
        c.at += count;
      } else if (op === 0x1f) {
        skipLeb(bytes, c);
        blocks.push(false);
        for (let i = u32(bytes, c); i > 0; i--) {
          const catchKind = bytes[c.at++];
          if (catchKind <= 1) u32(bytes, c);
          u32(bytes, c);
        }
      } else if (op === 0x41) {
        imm = s32(bytes, c);
      } else if (op === 0x42 || op === 0xd0) {
        skipLeb(bytes, c);
      } else if (op === 0x43 || op === 0x44) {
        c.at += op === 0x43 ? 4 : 8;
      } else if (op === 0xfc) {
        const sub = u32(bytes, c);
        if (sub === 8 || sub === 10 || sub === 12 || sub === 14) {
          u32(bytes, c);
          u32(bytes, c);
        } else if (sub === 9 || sub === 11 || sub === 13 || (sub >= 15 && sub <= 17)) u32(bytes, c);
      } else if (op === 0xfd) {
        const sub = u32(bytes, c);
        if (sub <= 11 || (sub >= 84 && sub <= 93)) {
          memarg(bytes, c);
          if (sub >= 84 && sub <= 91) c.at++;
          fn.memOps++;
        } else if (sub <= 13) c.at += 16;
        else if (sub >= 21 && sub <= 34) c.at++;
      } else if (op === 0xfe) {
        if (u32(bytes, c) === 3) c.at++;
        else {
          memarg(bytes, c);
          fn.memOps++;
        }
      } else {
        throw new Error("unknown opcode 0x" + op.toString(16) + " in function " + index);
      }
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
  return fn;
}

export function analyzeWasm(wasm) {
  const magic = wasm.length >= 8 && wasm[0] === 0 && wasm[1] === 0x61 && wasm[2] === 0x73;
  if (!magic || wasm[3] !== 0x6d) throw new Error("not a Wasm module");
  const c = { at: 8 };
  const names = new Map();
  const functions = [];
  const sections = { code: 0, data: 0, customName: 0, customOther: 0 };
  let imported = 0;
  while (c.at < wasm.length) {
    const id = wasm[c.at++];
    const size = u32(wasm, c);
    const end = c.at + size;
    if (id === 2) imported = parseImports(wasm, c);
    else if (id === 10) {
      sections.code += size;
      for (let i = u32(wasm, c); i > 0; i--) {
        const bodySize = u32(wasm, c);
        const bodyEnd = c.at + bodySize;
        const fn = decodeFunction(wasm, c, bodyEnd, imported + functions.length);
        fn.bodyBytes = bodySize;
        functions.push(fn);
        c.at = bodyEnd;
      }
    } else if (id === 11) sections.data += size;
    else if (id === 0) {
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
  for (const fn of functions) {
    fn.name = names.get(fn.index) ?? "func_" + fn.index;
    for (const callee of fn.calls) {
      const field = COLD_FIELD[cold.get(callee)];
      if (field) fn[field]++;
    }
  }
  return { totalBytes: wasm.length, sections, functions };
}

function family(name) {
  let out = name;
  while (out.includes("<")) out = out.replace(/<[^<>]*>/g, "");
  return out.replace(/\{\{closure\}\}/g, "").replace(/::+/g, "::").replace(/::+$/, "");
}

export function formatAnalysis({ current, baseline, profileResults }) {
  const cur = current.functions ? current : analyzeWasm(current);
  const base = baseline ? (baseline.functions ? baseline : analyzeWasm(baseline)) : null;
  const out = [];
  const delta = (now, before) => {
    if (!base) return "";
    const change = now - before;
    const ratio = before > 0 ? ", " + signed(((change / before) * 100).toFixed(1)) + "%" : "";
    return " (" + signed(change) + " B" + ratio + ")";
  };
  out.push("Binary and section summary");
  out.push("  Total: " + cur.totalBytes + " bytes" + delta(cur.totalBytes, base?.totalBytes ?? 0));
  const labels = { code: "Code", data: "Data", customName: "Custom name", customOther: "Other" };
  for (const [key, bytes] of Object.entries(cur.sections)) {
    const before = base?.sections[key] ?? 0;
    out.push(`  ${labels[key].padEnd(12)}: ${bytes} bytes${delta(bytes, before)}`);
  }
  const hot = Boolean(profileResults?.length);
  const cpu = new Map(hot ? average(profileResults.map((r) => r.cpu), "self") : []);
  const rank = hot ? (fn) => cpu.get(fn.name) ?? 0 : (fn) => fn.bodyBytes;
  const ranked = [...cur.functions].sort((a, b) => rank(b) - rank(a));
  const top = ranked.filter((fn) => !hot || (cpu.get(fn.name) ?? 0) > 0).slice(0, 25);
  const issues = (fn) => {
    const tags = [];
    if (fn.locals > 48) tags.push("SPILL_LOCALS");
    if (fn.stackBytes >= 256) tags.push("BIG_STACK");
    if (fn.spMemOps >= 12) tags.push("STACK_SPILLS");
    if (fn.bodyBytes >= 4000) tags.push("BLOAT");
    if (fn.callIndirect > 0) tags.push("CALL_INDIRECT");
    if (fn.panics > 0) tags.push("BOUNDS_PANIC");
    if (fn.deallocs > 0) tags.push("HOT_DEALLOC");
    if (fn.fmtCalls > 0) tags.push("HOT_FMT");
    return tags.join(",") || "-";
  };
  const cpuText = (fn) => (cpu.has(fn.name) ? cpu.get(fn.name).toFixed(2) + "%" : "-");
  out.push("", hot ? "Hot-function microarchitecture scorecard" : "Largest-function scorecard");
  out.push("   CPU%    Bytes    Insns Locals  StackB SpillOps IndCall Panics Dealloc Issues                         Function");
  for (const fn of top) {
    out.push(`${pad(cpuText(fn), 7)} ${pad(fn.bodyBytes, 8)} ${pad(fn.insns, 8)} ${pad(fn.locals, 6)} ${pad(fn.stackBytes, 7)} ${pad(fn.spMemOps, 8)} ${pad(fn.callIndirect, 7)} ${pad(fn.panics, 6)} ${pad(fn.deallocs, 7)} ${issues(fn).padEnd(30)} ${fn.name.slice(0, 120)}`);
  }
  const pressure = (fn) => {
    if (hot) return (cpu.get(fn.name) ?? 0) * (fn.locals + fn.spMemOps);
    return fn.spMemOps * 64 + fn.locals * 16 + fn.stackBytes;
  };
  const suspects = [...cur.functions].filter((fn) => pressure(fn) > 0);
  suspects.sort((a, b) => pressure(b) - pressure(a));
  suspects.splice(15);
  out.push("", "Top register-pressure and spilling suspects");
  out.push("    Score    CPU% Locals SpillOps  StackB Function");
  for (const fn of suspects) {
    out.push(`  ${pad(pressure(fn).toFixed(1), 7)} ${pad(cpuText(fn), 7)} ${pad(fn.locals, 6)} ${pad(fn.spMemOps, 8)} ${pad(fn.stackBytes, 7)} ${fn.name.slice(0, 120)}`);
  }
  if (!suspects.length) out.push("  (none)");
  const families = new Map();
  for (const fn of cur.functions) {
    const key = family(fn.name);
    const entry = families.get(key) ?? { bytes: 0, count: 0 };
    entry.bytes += fn.bodyBytes;
    entry.count++;
    families.set(key, entry);
  }
  const bloat = [...families].sort((a, b) => b[1].bytes - a[1].bytes).slice(0, 15);
  out.push("", "Monomorphization bloat leaderboard");
  out.push("    Bytes Insts Family");
  for (const [key, entry] of bloat) {
    out.push(`${pad(entry.bytes, 9)} ${pad(entry.count, 5)} ${key.slice(0, 120)}`);
  }
  if (hot) {
    const allocTax = [...cpu]
      .filter(([name]) => ALLOC_CPU.test(name))
      .reduce((sum, [, pct]) => sum + pct, 0);
    out.push("", "Memory and allocation bottlenecks");
    out.push("  Allocator CPU tax: " + allocTax.toFixed(2) + "%");
    out.push("                        Workload Peak MiB Alloc MiB Churn Wasm MiB Headroom GCs Flags");
    for (const result of profileResults) {
      const { peakBytes, memoryBytes, total } = result.memory;
      const churn = peakBytes ? total.total / peakBytes : 0;
      const headroom = peakBytes ? memoryBytes / peakBytes : 0;
      const flags = [];
      if (churn >= 5) flags.push("HIGH_CHURN");
      if (headroom >= 1.5) flags.push("HIGH_HEADROOM");
      if (result.collections >= 50) flags.push("HIGH_GC");
      out.push(`  ${result.name.slice(0, 30).padEnd(30)} ${pad((peakBytes / MIB).toFixed(1), 8)} ${pad((total.total / MIB).toFixed(1), 9)} ${pad(churn.toFixed(2), 5)} ${pad((memoryBytes / MIB).toFixed(1), 8)} ${pad(headroom.toFixed(2), 8)} ${pad(result.collections, 3)} ${flags.join(",") || "-"}`);
    }
    const allocated = average(profileResults.map((r) => r.memory.total), "owner");
    const live = new Map(average(profileResults.map((r) => r.memory.peak), "owner"));
    const transient = [];
    for (const [name, allocPct] of allocated) {
      const livePct = live.get(name) ?? 0;
      if (allocPct > livePct) transient.push({ name, allocPct, livePct, diff: allocPct - livePct });
    }
    transient.sort((a, b) => b.diff - a.diff);
    transient.splice(15);
    out.push("", "Top transient allocators");
    out.push(" Alloc%  Live% Transient% Function");
    for (const entry of transient) {
      out.push(`${pad(entry.allocPct.toFixed(2), 7)} ${pad(entry.livePct.toFixed(2), 6)} ${pad(entry.diff.toFixed(2), 10)} ${entry.name.slice(0, 120)}`);
    }
    if (!transient.length) out.push("  (none)");
  }
  if (base) {
    const now = new Map(cur.functions.map((fn) => [fn.name, fn]));
    const before = new Map(base.functions.map((fn) => [fn.name, fn]));
    const deltas = [];
    for (const [name, fn] of now) {
      deltas.push({ name, change: fn.bodyBytes - (before.get(name)?.bodyBytes ?? 0) });
    }
    for (const [name, fn] of before) {
      if (!now.has(name)) deltas.push({ name, change: -fn.bodyBytes });
    }
    const growing = deltas.filter((d) => d.change > 0).sort((a, b) => b.change - a.change);
    const shrinking = deltas.filter((d) => d.change < 0).sort((a, b) => a.change - b.change);
    out.push("", "Baseline codegen diff");
    const show = (title, items) => {
      out.push("  " + title);
      for (const item of items.slice(0, 10)) {
        out.push(`    ${pad(signed(item.change), 8)} B  ${item.name.slice(0, 120)}`);
      }
      if (!items.length) out.push("    (none)");
    };
    show("Top growing functions", growing);
    show("Top shrinking functions", shrinking);
    const regressions = [];
    for (const fn of top) {
      const old = before.get(fn.name);
      const reasons = [];
      const bytes = fn.bodyBytes - (old?.bodyBytes ?? 0);
      if (bytes >= 256) reasons.push("bytes +" + bytes + " B");
      const locals = fn.locals - (old?.locals ?? 0);
      if (locals >= 8) reasons.push("locals +" + locals);
      const stack = fn.stackBytes - (old?.stackBytes ?? 0);
      if (stack >= 32) reasons.push("stack +" + stack + " B");
      for (const key of ["deallocs", "panics", "fmtCalls"]) {
        const growth = fn[key] - (old?.[key] ?? 0);
        if (growth > 0) reasons.push(key + " +" + growth);
      }
      if (reasons.length) regressions.push({ name: fn.name, reasons: reasons.join(", ") });
    }
    out.push("  Hot-function regressions");
    for (const item of regressions) {
      out.push(`    ${item.reasons}  ${item.name.slice(0, 120)}`);
    }
    if (!regressions.length) out.push("    (none)");
  }
  return out.join("\n");
}

function main() {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: { baseline: { type: "string" }, "profile-json": { type: "string" } },
  });
  const root = resolve(import.meta.dirname, "../..");
  const path = positionals[0] ?? join(root, "bazel-bin/packages/wind-bench/pkg/wind_bench_bg.wasm");
  const baselinePath = values.baseline ?? join(import.meta.dirname, "baseline/wind_bench_bg.wasm");
  const current = readFileSync(path);
  const baseline = values.baseline || existsSync(baselinePath) ? readFileSync(baselinePath) : null;
  const profileJson = values["profile-json"];
  const profileResults = profileJson ? JSON.parse(readFileSync(profileJson, "utf8")) : null;
  console.log(formatAnalysis({ current, baseline, profileResults }));
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main();

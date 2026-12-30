// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reports a Wasm module's static shape, microarchitecture and code-budget suspects.

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import { analyzeWasm, parseTypeSizes, probeX86Spills } from "./analyze-wasm.mjs";
import { average } from "./profile.mjs";

const ALLOC_CPU = /__rust_(alloc|realloc|dealloc)|dlmalloc/;
const UNWIND_MIN = 10;
const UNWIND_CASCADE = 20;
const STACK_MIN = 512;
const STACK_BOMB = 4096;
const RECURSIVE_STACK = 256;
const RECURSIVE_AREA = /::parser::|::compiler::|::vm::|::gc::|collect_garbage/;
const CLOSURE = /\{\{closure\}\}|closure#\d+/;
const CLOSURE_ALL = /\{\{closure\}\}|closure#\d+/g;
const PART_TARGET_KB = 32;
const INLINE_MIN = 80;
const INLINE_MAX = 220;
const MIB = 1048576;
const L1I_THRESHOLDS = [50, 80, 90, 95];
const L1I_KB = 32;
const L1I_SCALE = 3;
const SLOW_PATH =
  /(_slow|_cold|_miss|::cold_ops|::property_cold|::ic_cold|::dispatch_cold|::call_cold|host_)/;
const UNROLLED_SKIP = /run_u32|drop_glue|install_all/;
const TINY_SKIP = /panic|error|throw/i;
const PAD_WASTE = 15;

const signed = (value) => (value > 0 ? "+" + value : String(value));
const pad = (value, width) => String(value).padStart(width);

function family(name) {
  let out = name;
  while (out.includes("<")) out = out.replace(/<[^<>]*>/g, "");
  return out
    .replace(/\{\{closure\}\}/g, "")
    .replace(/::+/g, "::")
    .replace(/::+$/, "");
}

// Mirrors profile.mjs AREAS so code size and CPU join by part, then splits its "other".
const PART_AREAS = [
  ["drop_glue", /drop_in_place|drop_glue|__rust_dealloc/],
  ["wasm-bindgen", /wasm_bindgen|__wbg_/],
  ["gc", /::gc::|collect_garbage/],
  ["regexp", /^regress::|::regexp/],
  ["json", /::json/],
  ["parser", /::parser::/],
  ["compiler", /::compiler::|::code_store::/],
  ["install/realm", /::realm::|::install/],
  ["bigint", /bigint/i],
  ["proxy", /::proxy/],
  ["async", /::promise|::async_gen/],
  ["generator", /::generator|::iter_gen/],
  ["collections", /::collections|::ordered/],
  ["typed array", /::typed_array|::array_buffer|::data_view/],
  ["array", /::builtins::(array|sort)/],
  ["string", /::builtins::string|::string::/],
  ["object", /::builtins::(object|reflect)/],
  ["other builtins", /::builtins::/],
  ["shape", /::shape::/],
  ["property", /::vm::(property|ic|inherited|global)/],
  ["call", /::vm::(call|frame|construct)/],
  ["heap", /::heap::/],
  ["interpreter", /::vm::/],
  ["sort", /::sort|driftsort/],
  ["hashbrown/clone", /hashbrown|::clone::|Clone::clone/],
  ["other core/std", /^<?(core|std|alloc)\b|__rust|^__rdl|^mem(cpy|set|move)$|^hooked_/],
];

function partOf(name) {
  for (const [part, pattern] of PART_AREAS) {
    if (pattern.test(name)) return part;
  }
  return "other";
}

function recommendation(kb, cpuPct) {
  if (cpuPct === null) return kb >= PART_TARGET_KB ? "SIZE_OPT_TARGET" : "-";
  if (cpuPct >= 5) return "KEEP_-O3";
  if (kb >= PART_TARGET_KB && cpuPct < 1) return "SIZE_OPT_TARGET";
  return cpuPct < 0.5 ? "COLD_ZERO_CPU" : "-";
}

function partStats(functions, cpu) {
  const totals = new Map();
  for (const fn of functions) {
    const part = partOf(fn.name);
    const entry = totals.get(part) ?? { bytes: 0, funcs: 0 };
    entry.bytes += fn.bodyBytes;
    entry.funcs++;
    totals.set(part, entry);
  }
  const cpuByPart = new Map();
  for (const [name, pct] of cpu ?? []) {
    const part = partOf(name);
    cpuByPart.set(part, (cpuByPart.get(part) ?? 0) + pct);
  }
  const rows = [...totals].map(([part, entry]) => ({
    part,
    bytes: entry.bytes,
    kb: Math.round((entry.bytes / 1024) * 10) / 10,
    funcs: entry.funcs,
    cpuPct: cpu ? Math.round((cpuByPart.get(part) ?? 0) * 100) / 100 : null,
  }));
  return rows.sort((a, b) => b.bytes - a.bytes);
}

function unwindCascades(functions) {
  return functions
    .filter((fn) => fn.tryTables >= UNWIND_MIN)
    .sort((a, b) => b.tryTables - a.tryTables || b.bodyBytes - a.bodyBytes)
    .slice(0, 12);
}

function isRecursiveFrame(fn) {
  return fn.stackBytes >= RECURSIVE_STACK && RECURSIVE_AREA.test(fn.name);
}

function stackFrames(functions) {
  const wanted = (fn) => fn.stackBytes >= STACK_MIN || isRecursiveFrame(fn);
  return functions
    .filter(wanted)
    .sort((a, b) => b.stackBytes - a.stackBytes)
    .slice(0, 15);
}

function stackFlags(fn) {
  const flags = [];
  if (fn.stackBytes >= STACK_BOMB) flags.push("STACK_BOMB");
  if (isRecursiveFrame(fn)) flags.push("RECURSIVE_FRAME");
  return flags.join(",") || "-";
}

function closureDupes(functions) {
  const groups = new Map();
  for (const fn of functions) {
    if (!CLOSURE.test(fn.name)) continue;
    const key = fn.name.replace(CLOSURE_ALL, "closure");
    const entry = groups.get(key) ?? { copies: 0, bytes: 0 };
    entry.copies++;
    entry.bytes += fn.bodyBytes;
    groups.set(key, entry);
  }
  return [...groups]
    .filter(([, entry]) => entry.copies >= 2)
    .map(([container, entry]) => ({ container, copies: entry.copies, bytes: entry.bytes }))
    .sort((a, b) => b.bytes - a.bytes)
    .slice(0, 12);
}

function familyTotals(functions) {
  const families = new Map();
  for (const fn of functions) {
    const key = family(fn.name);
    const entry = families.get(key) ?? { bytes: 0, count: 0 };
    entry.bytes += fn.bodyBytes;
    entry.count++;
    families.set(key, entry);
  }
  return families;
}

function absorbedCallees(fn, old, diff) {
  const { now, before, curNames, baseNames } = diff;
  const called = new Set(fn.calls.map((index) => curNames.get(index)));
  const absorbed = new Set();
  for (const index of old?.calls ?? []) {
    const callee = baseNames.get(index);
    if (!callee) continue;
    const target = now.get(callee);
    const shrink = target ? (before.get(callee)?.bodyBytes ?? 0) - target.bodyBytes : 0;
    if (!target || !called.has(callee) || shrink >= 1024) absorbed.add(callee);
  }
  return [...absorbed].slice(0, 3);
}

function isInlineCliff(fn) {
  return fn.fanIn === 1 && fn.insns >= INLINE_MIN && fn.insns <= INLINE_MAX;
}

function signalTags(fn) {
  const tags = [];
  if (fn.allocInLoop > 0) tags.push("ALLOC_IN_LOOP");
  if (fn.boundsInLoop > 0) tags.push("BOUNDS_IN_LOOP");
  if (fn.divInLoop > 0) tags.push("DIV_IN_LOOP");
  if (fn.u128Emulated > 0) tags.push("U128_EMULATED");
  if (fn.copyInLoop > 0) tags.push("COPY_IN_LOOP");
  if (fn.byteLoadsInLoop >= 2 && fn.simdOps === 0) tags.push("SCALAR_BYTE_LOOP");
  if (fn.reinterpretOps >= 16) tags.push("BOX_CHURN");
  if (isInlineCliff(fn)) tags.push("INLINE_CLIFF");
  if (fn.maxBranchChain >= 8) tags.push("BRANCH_CHAIN");
  if (fn.unalignedMemInLoop > 0) tags.push("UNALIGNED_MEM");
  if (fn.globalOpsInLoop >= 4) tags.push("GLOBAL_IN_LOOP");
  if (fn.largeValueCopies > 0) tags.push("LARGE_VALUE_COPY");
  return tags;
}

function cpuMap(profileResults) {
  const cpu = profileResults?.filter((r) => r.cpu) ?? [];
  return cpu.length
    ? new Map(
        average(
          cpu.map((r) => r.cpu),
          "self",
        ),
      )
    : null;
}

function l1iWorkingSet(functions, cpu) {
  const byName = new Map(functions.map((fn) => [fn.name, fn]));
  const out = [];
  let pct = 0,
    bytes = 0,
    count = 0,
    next = 0;
  for (const [name, share] of [...cpu].sort((a, b) => b[1] - a[1])) {
    pct += share;
    bytes += byName.get(name)?.bodyBytes ?? 0;
    count++;
    while (next < L1I_THRESHOLDS.length && pct >= L1I_THRESHOLDS[next])
      out.push({
        target: L1I_THRESHOLDS[next++],
        funcs: count,
        wasmKb: bytes / 1024,
        x86Kb: (bytes * L1I_SCALE) / 1024,
      });
  }
  return out;
}

function tablePinned(functions) {
  const wanted = (fn) => fn.pinned && fn.inTable;
  return functions
    .filter(wanted)
    .sort((a, b) => b.bodyBytes - a.bodyBytes)
    .slice(0, 10);
}

function unrolledCold(functions, cpu) {
  const wanted = (fn) =>
    fn.bodyBytes >= 4096 &&
    fn.insns >= 1500 &&
    !UNROLLED_SKIP.test(fn.name) &&
    (!cpu || (cpu.get(fn.name) ?? 0) < 0.05);
  return functions
    .filter(wanted)
    .sort((a, b) => b.bodyBytes - a.bodyBytes)
    .slice(0, 10);
}

function slowPathTax(cpu) {
  const leaks = [...cpu].filter(([name]) => SLOW_PATH.test(name)).sort((a, b) => b[1] - a[1]);
  const total = leaks.reduce((sum, [, pct]) => sum + pct, 0);
  return { total, leaks: leaks.slice(0, 8) };
}

function underInlinedHot(functions, cpu) {
  const byIndex = new Map(functions.map((fn) => [fn.index, fn]));
  const byName = new Map(functions.map((fn) => [fn.name, fn]));
  const found = new Map();
  for (const [name, callerPct] of [...cpu].sort((a, b) => b[1] - a[1]).slice(0, 15)) {
    for (const index of byName.get(name)?.calls ?? []) {
      const callee = byIndex.get(index);
      if (!callee || callee.insns <= 0 || callee.insns > 25 || TINY_SKIP.test(callee.name))
        continue;
      if ((found.get(callee.name)?.callerCpu ?? -1) < callerPct)
        found.set(callee.name, {
          callerCpu: callerPct,
          insns: callee.insns,
          fanIn: callee.fanIn,
          name: callee.name,
        });
    }
  }
  return [...found.values()].sort((a, b) => b.callerCpu - a.callerCpu).slice(0, 10);
}

const SMALL_CLASSES = 3;
const JUMBO_CLASS = 9;
const SMALL_STORM_MIN = 100000;
const SMALL_STORM_SHARE = 0.5;
const JUMBO_CHURN_SHARE = 1.5;
const REALLOC_STORM_SHARE = 0.08;
const REALLOC_MOVED_MIN = 10000;
const SHRINK_COPY_MIN = MIB;
const ZEROED_OVERHEAD_SHARE = 0.25;
const HEADER_TAX_SHARE = 0.1;
const EPHEMERAL_CHURN_SHARE = 0.4;
const SCRATCH_THRASH_SHARE = 0.15;
const MONOTONE_LEAK_SHARE = 0.85;
const PEAK_SPIKE_RATIO = 2.5;
const ALLOC_FRAME = /alloc|raw_vec|__rust|dlmalloc|reserve|grow_amortized/i;

function auditFlags(memory) {
  const flags = [];
  const exact = memory?.exact;
  if (!exact) return flags;
  const classes = exact.sizeClasses ?? [];
  const smallCount = classes.slice(0, SMALL_CLASSES).reduce((sum, entry) => sum + entry.count, 0);
  const smallShare = exact.allocCount ? smallCount / exact.allocCount : 0;
  if (smallCount >= SMALL_STORM_MIN && smallShare >= SMALL_STORM_SHARE)
    flags.push("SMALL_ALLOC_STORM");
  const jumboBytes = classes[JUMBO_CLASS]?.bytes ?? 0;
  if (exact.peakBytes > 0 && jumboBytes / exact.peakBytes >= JUMBO_CHURN_SHARE)
    flags.push("JUMBO_ALLOC_CHURN");
  const copiedShare = exact.allocBytes ? exact.reallocCopiedBytes / exact.allocBytes : 0;
  if (copiedShare >= REALLOC_STORM_SHARE || exact.reallocMovedCount >= REALLOC_MOVED_MIN)
    flags.push("REALLOC_STORM");
  if (exact.reallocShrinkMovedCount > 0 && exact.reallocShrinkCopiedBytes >= SHRINK_COPY_MIN)
    flags.push("SHRINK_DOUBLE_BUFFER");
  const zeroedShare = exact.allocBytes ? exact.zeroedAllocBytes / exact.allocBytes : 0;
  if (zeroedShare >= ZEROED_OVERHEAD_SHARE) flags.push("ZEROED_OVERHEAD");
  const headerTax = exact.peakLiveCount * 8;
  if (exact.peakBytes > 0 && headerTax / exact.peakBytes >= HEADER_TAX_SHARE)
    flags.push("HEADER_TAX");
  const buckets = memory?.lifetimeBuckets ?? [];
  const freedCount = buckets.slice(0, 4).reduce((sum, entry) => sum + entry.count, 0);
  const ephemeralShare = freedCount ? (buckets[0]?.count ?? 0) / freedCount : 0;
  if (freedCount > 0 && ephemeralShare >= EPHEMERAL_CHURN_SHARE) flags.push("EPHEMERAL_CHURN");
  const reuseShare = exact.allocCount ? exact.immediateReuseCount / exact.allocCount : 0;
  if (reuseShare >= SCRATCH_THRASH_SHARE) flags.push("SCRATCH_THRASH");
  if (exact.peakBytes > 0 && exact.endLiveBytes / exact.peakBytes >= MONOTONE_LEAK_SHARE)
    flags.push("MONOTONE_LEAK");
  if (exact.peakBytes / Math.max(exact.endLiveBytes, 1) >= PEAK_SPIKE_RATIO)
    flags.push("UNRETURNED_PEAK_SPIKE");
  return flags;
}

function ownerTable(summaries) {
  const rows = new Map();
  for (const summary of summaries) {
    if (!summary) continue;
    for (const [name, bytes] of Object.entries(summary.owner)) {
      rows.set(name, (rows.get(name) ?? 0) + bytes / summaries.length);
    }
  }
  const total = [...rows.values()].reduce((sum, bytes) => sum + bytes, 0) || 1;
  return [...rows]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 10)
    .map(([name, bytes]) => ({ name, bytes, pct: (100 * bytes) / total }));
}

function siteLabel(stack) {
  return stack.find((name) => !ALLOC_FRAME.test(name)) ?? stack[0] ?? "(none)";
}

function peakPhase(exact) {
  if (!exact.allocCount) return "n/a";
  const share = exact.peakAtAllocSeq / exact.allocCount;
  if (share < 0.2) return "early";
  if (share < 0.8) return "mid";
  return "late";
}

function memoryAudit(profileResults) {
  const results = profileResults.filter(
    (r) => r.memory?.exact || r.memory?.endLive || r.memory?.reallocs,
  );
  if (!results.length) return [];
  const out = ["", "Deterministic Memory & Allocator Audit"];
  const exactResults = results.filter((r) => r.memory.exact);
  if (exactResults.length) {
    out.push(
      "  Workload                      Allocs   AvgB ExactPeak WasmMiB Headroom EndLive Reallocs Moved% CopiedMiB Flags",
    );
    for (const result of exactResults) {
      const exact = result.memory.exact;
      const avgAlloc = exact.allocCount ? exact.allocBytes / exact.allocCount : 0;
      const wasmMiB = result.memory.memoryBytes / MIB;
      const headroomMiB = (result.memory.memoryBytes - exact.peakBytes) / MIB;
      const movedPct = exact.reallocCount
        ? (100 * exact.reallocMovedCount) / exact.reallocCount
        : 0;
      const copiedMiB = exact.reallocCopiedBytes / MIB;
      const flags = auditFlags(result.memory);
      out.push(
        `  ${result.name.slice(0, 28).padEnd(28)} ${pad(exact.allocCount, 8)}` +
          ` ${pad(avgAlloc.toFixed(1), 6)} ${pad((exact.peakBytes / MIB).toFixed(2), 9)}` +
          ` ${pad(wasmMiB.toFixed(1), 7)} ${pad(headroomMiB.toFixed(2), 8)}` +
          ` ${pad((exact.endLiveBytes / MIB).toFixed(2), 7)} ${pad(exact.reallocCount, 8)}` +
          ` ${pad(movedPct.toFixed(1), 6)} ${pad(copiedMiB.toFixed(2), 9)}` +
          ` ${flags.join(",") || "-"}`,
      );
    }
    out.push("", "  Allocator Detail");
    for (const result of exactResults) {
      const exact = result.memory.exact;
      const headerMiB = (exact.peakLiveCount * 8) / MIB;
      const peakShare = exact.allocCount
        ? ((100 * exact.peakAtAllocSeq) / exact.allocCount).toFixed(1)
        : "0.0";
      out.push(`  ${result.name.slice(0, 40)}:`);
      out.push(
        `    frees=${exact.freeCount} (${(exact.freeBytes / MIB).toFixed(2)} MiB)` +
          ` live objects peak=${exact.peakLiveCount} end=${exact.endLiveCount}` +
          ` header tax=${headerMiB.toFixed(2)} MiB`,
      );
      out.push(
        `    shrink=${exact.reallocShrinkCount} shrinkMoved=${exact.reallocShrinkMovedCount}` +
          ` shrinkCopied=${(exact.reallocShrinkCopiedBytes / MIB).toFixed(2)} MiB` +
          ` zeroed=${exact.zeroedAllocCount} (${(exact.zeroedAllocBytes / MIB).toFixed(2)} MiB)` +
          ` overAligned=${exact.overAlignedCount}` +
          ` (${(exact.overAlignedBytes / MIB).toFixed(2)} MiB)`,
      );
      out.push(
        `    immediateReuse=${exact.immediateReuseCount}` +
          ` (${(exact.immediateReuseBytes / MIB).toFixed(2)} MiB)` +
          ` peakAtSeq=${exact.peakAtAllocSeq} (${peakShare}% of allocs, ${peakPhase(exact)})` +
          ` peakAtAllocBytes=${exact.peakAtAllocBytes}`,
      );
    }
    const classLabels = exactResults[0].memory.exact.sizeClasses.map((entry) => entry.label);
    const classCounts = classLabels.map(() => 0);
    const classBytes = classLabels.map(() => 0);
    for (const result of exactResults) {
      result.memory.exact.sizeClasses.forEach((entry, i) => {
        classCounts[i] += entry.count;
        classBytes[i] += entry.bytes;
      });
    }
    const totalCount = classCounts.reduce((sum, value) => sum + value, 0) || 1;
    const totalBytes = classBytes.reduce((sum, value) => sum + value, 0) || 1;
    out.push(
      "",
      "  Size-Class Histogram (exact)",
      "    Bucket        Count  %Count     MiB  %Bytes",
    );
    classLabels.forEach((label, i) => {
      out.push(
        `  ${label.padEnd(10)} ${pad(classCounts[i], 12)}` +
          ` ${pad(((100 * classCounts[i]) / totalCount).toFixed(2), 7)}%` +
          ` ${pad((classBytes[i] / MIB).toFixed(2), 7)}` +
          ` ${pad(((100 * classBytes[i]) / totalBytes).toFixed(2), 7)}%`,
      );
    });
    const bucketSource = results.find((r) => r.memory.lifetimeBuckets?.length);
    if (bucketSource) {
      const labels = bucketSource.memory.lifetimeBuckets.map((entry) => entry.label);
      const counts = labels.map(() => 0);
      const bytes = labels.map(() => 0);
      for (const result of results) {
        (result.memory.lifetimeBuckets ?? []).forEach((entry, i) => {
          if (i >= labels.length) return;
          counts[i] += entry.count;
          bytes[i] += entry.bytes;
        });
      }
      const lifetimeTotal = counts.reduce((sum, value) => sum + value, 0) || 1;
      const lifetimeBytes = bytes.reduce((sum, value) => sum + value, 0) || 1;
      out.push(
        "",
        "  Lifetime Buckets (sampled allocSeq age)",
        "    Bucket            Count  %Count     MiB  %Bytes",
      );
      labels.forEach((label, i) => {
        out.push(
          `  ${label.padEnd(16)} ${pad(counts[i], 12)}` +
            ` ${pad(((100 * counts[i]) / lifetimeTotal).toFixed(2), 7)}%` +
            ` ${pad((bytes[i] / MIB).toFixed(2), 7)}` +
            ` ${pad(((100 * bytes[i]) / lifetimeBytes).toFixed(2), 7)}%`,
        );
      });
    }
    const small = new Map();
    for (const result of results) {
      for (const site of result.memory.smallSites ?? []) {
        const name = siteLabel(site.stack);
        const entry = small.get(name) ?? { count: 0, bytes: 0 };
        entry.count += site.count;
        entry.bytes += site.bytes;
        small.set(name, entry);
      }
    }
    const smallRows = [...small].sort((a, b) => b[1].count - a[1].count).slice(0, 15);
    out.push(
      "",
      "  Small-Alloc Sites (avg <= 64 B, sorted by count)",
      "       Count   AvgB     MiB Function",
    );
    for (const [name, entry] of smallRows) {
      const avg = entry.count ? entry.bytes / entry.count : 0;
      out.push(
        `  ${pad(entry.count, 11)} ${pad(avg.toFixed(1), 6)}` +
          ` ${pad((entry.bytes / MIB).toFixed(2), 7)} ${name.slice(0, 120)}`,
      );
    }
    if (!smallRows.length) out.push("  (none)");
  }
  const ownerSection = (title, key) => {
    const summaries = results.map((result) => result.memory[key]).filter(Boolean);
    if (!summaries.length) return;
    const rows = ownerTable(summaries);
    out.push("", title, "     MiB      % Function");
    for (const row of rows) {
      out.push(
        `  ${pad((row.bytes / MIB).toFixed(2), 6)} ${pad(row.pct.toFixed(2), 6)}` +
          ` ${row.name.slice(0, 120)}`,
      );
    }
    if (!rows.length) out.push("  (none)");
  };
  ownerSection("Top Peak-Live Retainers (sampled live bytes at peak)", "peak");
  ownerSection("Top End-Live Survivors (bytes retained at benchmark exit)", "endLive");
  ownerSection("Top Realloc Movers (callsites copying bytes on growth)", "reallocs");
  ownerSection("Top Shrink Movers (callsites copying bytes on shrink_to_fit)", "shrinkMoves");
  return out;
}

function metricsFor(cur, profileResults) {
  const profiles = profileResults?.length ? profileResults : null;
  const cpu = cpuMap(profileResults);
  const families = familyTotals(cur.functions);
  const duplicateBytes = [...families]
    .filter(([, entry]) => entry.count >= 2)
    .reduce((sum, [, entry]) => sum + entry.bytes, 0);
  const pick = (keys) => (fn) => Object.fromEntries(keys.map((key) => [key, fn[key]]));
  const branchiness = { maxBrTable: 0, maxBranchChain: 0, maxBranchDensity: 0 };
  const loopSignals = {
    unalignedMemInLoop: 0,
    globalOpsInLoop: 0,
    largeValueCopies: 0,
    maxCopyBytes: 0,
  };
  const extra = [
    "maxBrTable",
    "maxBranchChain",
    "branchDensity",
    "unalignedMemInLoop",
    "globalOpsInLoop",
    "largeValueCopies",
    "maxCopyBytes",
    "inTable",
  ];
  const signals = [];
  for (const fn of cur.functions) {
    branchiness.maxBrTable = Math.max(branchiness.maxBrTable, fn.maxBrTable);
    branchiness.maxBranchChain = Math.max(branchiness.maxBranchChain, fn.maxBranchChain);
    branchiness.maxBranchDensity = Math.max(branchiness.maxBranchDensity, fn.branchDensity);
    loopSignals.unalignedMemInLoop += fn.unalignedMemInLoop;
    loopSignals.globalOpsInLoop += fn.globalOpsInLoop;
    loopSignals.largeValueCopies += fn.largeValueCopies;
    loopSignals.maxCopyBytes = Math.max(loopSignals.maxCopyBytes, fn.maxCopyBytes);
    const tags = signalTags(fn);
    if (tags.length) signals.push({ name: fn.name, bytes: fn.bodyBytes, tags, ...pick(extra)(fn) });
  }
  const pinned = cur.functions.filter((fn) => fn.pinned);
  return {
    totalBytes: cur.totalBytes,
    sections: cur.sections,
    elem: cur.elem,
    rodata: cur.data,
    branchiness,
    loopSignals,
    parts: partStats(cur.functions, cpu),
    unwindCascades: unwindCascades(cur.functions).map(pick(["name", "tryTables", "bodyBytes"])),
    stackBombs: stackFrames(cur.functions).map(pick(["name", "stackBytes", "bodyBytes"])),
    inlineCliff: cur.functions.filter(isInlineCliff).map(pick(["name", "insns", "bodyBytes"])),
    pinned: { count: pinned.length, bytes: pinned.reduce((sum, fn) => sum + fn.bodyBytes, 0) },
    tablePinned: tablePinned(cur.functions).map(pick(["name", "bodyBytes"])),
    unrolledCold: unrolledCold(cur.functions, cpu).map(pick(["name", "bodyBytes", "insns"])),
    l1i: cpu ? l1iWorkingSet(cur.functions, cpu) : null,
    slowPathTax: cpu ? slowPathTax(cpu) : null,
    underInlinedHot: cpu ? underInlinedHot(cur.functions, cpu) : null,
    gcYield: profiles
      ? profiles.map((r) => {
          const allocMiB = r.memory.total.total / MIB;
          return {
            name: r.name,
            gcs: r.collections,
            allocMiB,
            mibPerGc: r.collections ? allocMiB / r.collections : 0,
          };
        })
      : null,
    memory: profiles
      ? profiles.map((r) => ({
          name: r.name,
          peakBytes: r.memory.peakBytes,
          memoryBytes: r.memory.memoryBytes,
          exact: r.memory.exact ?? null,
          endLive: r.memory.endLive ?? null,
          reallocs: r.memory.reallocs ?? null,
          shrinkMoves: r.memory.shrinkMoves ?? null,
          smallSites: r.memory.smallSites ?? null,
          lifetimeBuckets: r.memory.lifetimeBuckets ?? null,
          flags: auditFlags(r.memory),
        }))
      : null,
    signals,
    monomorph: { duplicateBytes, closureDupes: closureDupes(cur.functions) },
  };
}

/** Formats the static and dynamic Wasm bottleneck report as plain text.
 * @param {object} options @returns {string} */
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
  const rodata = cur.data;
  out.push("", "Data section .rodata audit");
  out.push(
    `  Active bytes: ${rodata.total}, zero-run padding: ${rodata.zeroRun}, printable ASCII: ${rodata.printable}`,
  );
  out.push(`  Embedded source paths: ${rodata.paths} matches, ${rodata.pathBytes} bytes`);
  out.push("  Largest printable runs (>= 64 bytes)");
  out.push("       Bytes  Offset Preview");
  for (const entry of rodata.strings) {
    out.push(`  ${pad(entry.length, 9)} ${pad(entry.offset, 7)} ${entry.text}`);
  }
  if (!rodata.strings.length) out.push("  (none)");
  const hot = Boolean(profileResults?.length);
  const cpu = cpuMap(profileResults) ?? new Map();
  const rank = hot ? (fn) => cpu.get(fn.name) ?? 0 : (fn) => fn.bodyBytes;
  const ranked = [...cur.functions].sort((a, b) => rank(b) - rank(a));
  const top = ranked.filter((fn) => !hot || (cpu.get(fn.name) ?? 0) > 0).slice(0, 25);
  const issues = (fn) => {
    const tags = [];
    if (fn.locals > 48) tags.push("SPILL_LOCALS");
    if (fn.stackBytes >= 256) tags.push("BIG_STACK");
    if (fn.spMemOps >= 12) tags.push("STACK_SPILLS");
    if (fn.bodyBytes >= 4000) tags.push("BLOAT");
    if (fn.tryTables >= UNWIND_CASCADE) tags.push("UNWIND_CASCADE");
    if (fn.callIndirect > 0) tags.push("CALL_INDIRECT");
    if (fn.panics > 0) tags.push("BOUNDS_PANIC");
    if (fn.deallocs > 0) tags.push("HOT_DEALLOC");
    if (fn.fmtCalls > 0) tags.push("HOT_FMT");
    for (const tag of signalTags(fn)) tags.push(tag);
    return tags.join(",") || "-";
  };
  const cpuText = (fn) => (cpu.has(fn.name) ? cpu.get(fn.name).toFixed(2) + "%" : "-");
  out.push("", hot ? "Hot-function microarchitecture scorecard" : "Largest-function scorecard");
  out.push(
    "   CPU%    Bytes    Insns Locals  StackB SpillOps IndCall Panics Dealloc Issues                         Function",
  );
  for (const fn of top) {
    out.push(
      `${pad(cpuText(fn), 7)} ${pad(fn.bodyBytes, 8)} ${pad(fn.insns, 8)} ${pad(fn.locals, 6)} ${pad(fn.stackBytes, 7)} ${pad(fn.spMemOps, 8)} ${pad(fn.callIndirect, 7)} ${pad(fn.panics, 6)} ${pad(fn.deallocs, 7)} ${issues(fn).padEnd(30)} ${fn.name.slice(0, 120)}`,
    );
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
    out.push(
      `  ${pad(pressure(fn).toFixed(1), 7)} ${pad(cpuText(fn), 7)} ${pad(fn.locals, 6)} ${pad(fn.spMemOps, 8)} ${pad(fn.stackBytes, 7)} ${fn.name.slice(0, 120)}`,
    );
  }
  if (!suspects.length) out.push("  (none)");
  const cascades = unwindCascades(cur.functions);
  out.push("", "Quadratic unwind / try_table bloat");
  out.push("  TryTables    Bytes    Insns Function");
  for (const fn of cascades) {
    out.push(
      `  ${pad(fn.tryTables, 8)} ${pad(fn.bodyBytes, 8)} ${pad(fn.insns, 8)} ${fn.name.slice(0, 120)}`,
    );
  }
  if (!cascades.length) out.push("  (none)");
  const frames = stackFrames(cur.functions);
  out.push("", "Largest shadow-stack frames (all functions, >= 512 B)");
  out.push("  StackB SpillOps    Bytes " + "Flags".padEnd(24) + " Function");
  for (const fn of frames) {
    out.push(
      `  ${pad(fn.stackBytes, 6)} ${pad(fn.spMemOps, 8)} ${pad(fn.bodyBytes, 8)} ${stackFlags(fn).padEnd(24)} ${fn.name.slice(0, 120)}`,
    );
  }
  if (!frames.length) out.push("  (none)");
  const byIndex = new Map(cur.functions.map((fn) => [fn.index, fn]));
  const cliff = new Map();
  for (const fn of top) {
    for (const index of fn.calls) {
      const callee = byIndex.get(index);
      if (callee && isInlineCliff(callee)) cliff.set(callee.name, callee);
    }
  }
  const cliffList = [...cliff.values()].sort((a, b) => b.insns - a.insns).slice(0, 15);
  const pinned = cur.functions.filter((fn) => fn.pinned);
  const pinnedBytes = pinned.reduce((sum, fn) => sum + fn.bodyBytes, 0);
  out.push("", "One-caller inline-cliff suspects");
  out.push("   Insns    Bytes FanIn Flag         Function");
  for (const fn of cliffList) {
    out.push(
      `  ${pad(fn.insns, 6)} ${pad(fn.bodyBytes, 8)} ${pad(fn.fanIn, 5)} INLINE_CLIFF ${fn.name.slice(0, 120)}`,
    );
  }
  if (!cliffList.length) out.push("  (none)");
  out.push(
    `  Non-exported fanIn 0 (table/call_indirect-pinned): ${pinned.length} functions, ${pinnedBytes} bytes`,
  );
  const pinnedTable = tablePinned(cur.functions);
  out.push(
    "",
    "Largest table-pinned functions (hidden vtable/closure bloat)",
    "     Bytes Function",
  );
  for (const fn of pinnedTable) out.push(`  ${pad(fn.bodyBytes, 8)} ${fn.name.slice(0, 120)}`);
  if (!pinnedTable.length) out.push("  (none)");
  const unrolled = unrolledCold(cur.functions, hot ? cpu : null);
  out.push(
    "",
    "UNROLLED_COLD candidates (size-opt targets)",
    "     Bytes    Insns    CPU% Function",
  );
  for (const fn of unrolled)
    out.push(
      `  ${pad(fn.bodyBytes, 8)} ${pad(fn.insns, 8)} ${pad(hot ? cpuText(fn) : "-", 7)} ${fn.name.slice(0, 120)}`,
    );
  if (!unrolled.length) out.push("  (none)");
  const families = familyTotals(cur.functions);
  const bloat = [...families].sort((a, b) => b[1].bytes - a[1].bytes).slice(0, 15);
  out.push("", "Monomorphization bloat leaderboard");
  out.push("    Bytes Insts Family");
  for (const [key, entry] of bloat) {
    out.push(`${pad(entry.bytes, 9)} ${pad(entry.count, 5)} ${key.slice(0, 120)}`);
  }
  const dupes = closureDupes(cur.functions);
  out.push("", "Duplicate closure monomorphs (easy dedup targets)");
  out.push("  Copies    Bytes Container");
  for (const entry of dupes) {
    out.push(`  ${pad(entry.copies, 6)} ${pad(entry.bytes, 8)} ${entry.container.slice(0, 120)}`);
  }
  if (!dupes.length) out.push("  (none)");
  const stats = partStats(cur.functions, hot ? cpu : null);
  const codeTotal = stats.reduce((sum, entry) => sum + entry.bytes, 0) || 1;
  out.push("", "Code size vs CPU budget by part");
  out.push("  Part                 Code KB % Code Funcs    CPU% KB/1%CPU Recommendation");
  for (const entry of stats) {
    const pct = entry.cpuPct === null ? "-" : entry.cpuPct.toFixed(2) + "%";
    const perPct = entry.cpuPct ? (entry.kb / entry.cpuPct).toFixed(1) : "-";
    const share = ((entry.bytes / codeTotal) * 100).toFixed(1) + "%";
    out.push(
      `  ${entry.part.padEnd(20)} ${pad(entry.kb.toFixed(1), 7)} ${pad(share, 6)} ${pad(entry.funcs, 5)} ${pad(pct, 7)} ${pad(perPct, 9)} ${recommendation(entry.kb, entry.cpuPct)}`,
    );
  }
  if (hot) {
    out.push("", "Hot L1i working-set footprint (32 KB EPYC L1i)");
    out.push("  CPU%  Funcs  Wasm KB Est x86_64 KB vs 32 KB");
    for (const row of l1iWorkingSet(cur.functions, cpu)) {
      const x86 = row.x86Kb;
      out.push(
        `  ${pad(row.target + "%", 5)} ${pad(row.funcs, 5)} ${pad(row.wasmKb.toFixed(1), 8)} ${pad(x86.toFixed(1), 13)} ${pad((x86 / L1I_KB).toFixed(1) + "x", 8)}`,
      );
    }
    const allocTax = [...cpu]
      .filter(([name]) => ALLOC_CPU.test(name))
      .reduce((sum, [, pct]) => sum + pct, 0);
    out.push("", "Memory and allocation bottlenecks");
    out.push("  Allocator CPU tax: " + allocTax.toFixed(2) + "%");
    out.push(
      "                        Workload Peak MiB Alloc MiB Churn Wasm MiB Headroom GCs MiB/GC Flags",
    );
    for (const result of profileResults) {
      const { peakBytes, memoryBytes, total } = result.memory;
      const allocMiB = total.total / MIB;
      const gcYield = result.collections ? allocMiB / result.collections : 0;
      const churn = peakBytes ? total.total / peakBytes : 0;
      const headroom = peakBytes ? memoryBytes / peakBytes : 0;
      const flags = [];
      if (churn >= 5) flags.push("HIGH_CHURN");
      if (headroom >= 1.5) flags.push("HIGH_HEADROOM");
      if (result.collections >= 50) flags.push("HIGH_GC");
      if (result.collections >= 50 && gcYield < 2.5) flags.push("LOW_GC_YIELD");
      out.push(
        `  ${result.name.slice(0, 30).padEnd(30)} ${pad((peakBytes / MIB).toFixed(1), 8)} ${pad(allocMiB.toFixed(1), 9)} ${pad(churn.toFixed(2), 5)} ${pad((memoryBytes / MIB).toFixed(1), 8)} ${pad(headroom.toFixed(2), 8)} ${pad(result.collections, 3)} ${pad(gcYield.toFixed(2), 6)} ${flags.join(",") || "-"}`,
      );
    }
    const allocated = average(
      profileResults.map((r) => r.memory.total),
      "owner",
    );
    const live = new Map(
      average(
        profileResults.map((r) => r.memory.peak),
        "owner",
      ),
    );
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
      out.push(
        `${pad(entry.allocPct.toFixed(2), 7)} ${pad(entry.livePct.toFixed(2), 6)} ${pad(entry.diff.toFixed(2), 10)} ${entry.name.slice(0, 120)}`,
      );
    }
    if (!transient.length) out.push("  (none)");
    out.push(...memoryAudit(profileResults));
    const slow = slowPathTax(cpu);
    out.push(
      "",
      "Slow-path CPU tax",
      "  Total slow-path CPU: " + slow.total.toFixed(2) + "%",
      "    CPU% Function",
    );
    for (const [name, pct] of slow.leaks)
      out.push(`  ${pad(pct.toFixed(2) + "%", 6)} ${name.slice(0, 120)}`);
    if (!slow.leaks.length) out.push("  (none)");
    const tiny = underInlinedHot(cur.functions, cpu);
    out.push("", "Under-inlined hot callees (<= 25 insns)", "  Caller%  Insns FanIn Function");
    for (const entry of tiny)
      out.push(
        `  ${pad(entry.callerCpu.toFixed(2) + "%", 7)} ${pad(entry.insns, 6)} ${pad(entry.fanIn, 5)} ${entry.name.slice(0, 120)}`,
      );
    if (!tiny.length) out.push("  (none)");
  }
  if (base) {
    const now = new Map(cur.functions.map((fn) => [fn.name, fn]));
    const before = new Map(base.functions.map((fn) => [fn.name, fn]));
    const curNames = new Map(cur.functions.map((fn) => [fn.index, fn.name]));
    const baseNames = new Map(base.functions.map((fn) => [fn.index, fn.name]));
    const diff = { now, before, curNames, baseNames };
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
      if (bytes >= 1024 || locals >= 8) {
        for (const callee of absorbedCallees(fn, old, diff)) reasons.push("inlined? " + callee);
      }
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

function extractX86Flag(argv) {
  const index = argv.findIndex((a) => a === "--x86-spills" || a.startsWith("--x86-spills="));
  if (index < 0) return { count: 0, argv };
  const token = argv[index];
  const inline = token.includes("=") ? token.split("=")[1] : "";
  const next = argv[index + 1];
  const numericNext = /^\d+$/.test(next ?? "");
  const count = /^\d+$/.test(inline) ? Number(inline) : numericNext ? Number(next) : 10;
  const dropNext = !inline && numericNext;
  return { count, argv: argv.filter((_, i) => i !== index && (!dropNext || i !== index + 1)) };
}

function formatTypeSizes(text) {
  const types = parseTypeSizes(text);
  const out = [
    "",
    "Largest Rust types (rustc -Zprint-type-sizes)",
    "     Bytes Align Padding Type",
  ];
  for (const t of [...types].sort((a, b) => b.bytes - a.bytes).slice(0, 20))
    out.push(
      `  ${pad(t.bytes, 8)} ${pad(t.align, 5)} ${pad(t.padding, 7)} ${t.name.slice(0, 120)}`,
    );
  const padded = types
    .map((t) => ({ ...t, waste: t.bytes ? (t.padding * 100) / t.bytes : 0 }))
    .filter((t) => t.waste > PAD_WASTE)
    .sort((a, b) => b.padding - a.padding)
    .slice(0, 20);
  out.push("", "Types with >15% padding waste", "  Waste% Padding     Bytes Type");
  for (const t of padded)
    out.push(
      `  ${pad(t.waste.toFixed(1) + "%", 6)} ${pad(t.padding, 7)} ${pad(t.bytes, 8)} ${t.name.slice(0, 120)}`,
    );
  if (!padded.length) out.push("  (none)");
  return out.join("\n");
}

function formatX86Spills(wasmPath, profileResults, count) {
  const probe = probeX86Spills(wasmPath);
  const out = ["", `x86_64 spill probe (top ${count} hot functions)`];
  if (probe.error) return [...out, "  probe failed: " + probe.error].join("\n");
  const blocks = new Map(probe.blocks.map((b) => [b.name, b]));
  const cpu = cpuMap(profileResults);
  if (!cpu) return [...out, "  (needs --profile-json)"].join("\n");
  out.push("    CPU% NativeB Spills Function");
  for (const [name, pct] of [...cpu].sort((a, b) => b[1] - a[1]).slice(0, count)) {
    const block = blocks.get(name);
    if (block)
      out.push(
        `  ${pad(pct.toFixed(2) + "%", 6)} ${pad(block.size, 7)} ${pad(block.spills, 6)} ${name.slice(0, 120)}`,
      );
  }
  return out.join("\n");
}

function main() {
  const x86 = extractX86Flag(process.argv.slice(2));
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    args: x86.argv,
    options: {
      baseline: { type: "string" },
      "profile-json": { type: "string" },
      json: { type: "string" },
      "type-sizes": { type: "string" },
    },
  });
  const root = resolve(import.meta.dirname, "../../..");
  const path = positionals[0] ?? join(root, "bazel-bin/packages/wind/bench/pkg/wind_bench_bg.wasm");
  const baselinePath = values.baseline ?? join(import.meta.dirname, "baseline/wind_bench_bg.wasm");
  const current = readFileSync(path);
  const baseline = values.baseline || existsSync(baselinePath) ? readFileSync(baselinePath) : null;
  const profileJson = values["profile-json"];
  const profileResults = profileJson ? JSON.parse(readFileSync(profileJson, "utf8")) : null;
  console.log(formatAnalysis({ current, baseline, profileResults }));
  if (values["type-sizes"])
    console.log(formatTypeSizes(readFileSync(values["type-sizes"], "utf8")));
  if (x86.count > 0) console.log(formatX86Spills(path, profileResults, x86.count));
  if (values.json) {
    const analysis = analyzeWasm(current);
    writeFileSync(values.json, JSON.stringify(metricsFor(analysis, profileResults), null, 2));
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main();

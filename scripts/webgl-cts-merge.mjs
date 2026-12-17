// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Merges WebGL CTS bucket JSON reports, verifies complete test coverage, and writes a summary.

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

import { expandTestList } from "./webgl-cts-shared.mjs";

function parseArgs(argv) {
  const opts = { buckets: [], ctsRoot: "", outJson: "", outSummary: "", versions: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = () => argv[++i];
    if (arg === "--cts-list") opts.ctsRoot = dirname(resolve(next()));
    else if (arg === "--out-json") opts.outJson = resolve(next());
    else if (arg === "--out-summary") opts.outSummary = resolve(next());
    else if (arg === "--version") opts.versions.push(Number.parseInt(next(), 10));
    else if (arg === "--bucket") opts.buckets.push(resolve(next()));
    else throw new Error(`unknown option: ${arg}`);
  }
  if (!opts.ctsRoot || !opts.outJson || !opts.outSummary) {
    throw new Error("required: --cts-list, --out-json, --out-summary");
  }
  return opts;
}

function verifyCoverage(ctsRoot, versions, byVersion) {
  const problems = [];
  for (const version of versions) {
    const expected = expandTestList(ctsRoot, "00_test_list.txt", version);
    const seen = new Map();
    for (const r of byVersion.get(version) || []) {
      seen.set(r.test, (seen.get(r.test) || 0) + 1);
    }
    const missing = expected.filter((t) => !seen.has(t));
    const dupes = [...seen.entries()].filter(([, n]) => n > 1).map(([t]) => t);
    if (missing.length > 0) {
      problems.push(`WebGL ${version}: ${missing.length} missing tests (first: ${missing[0]})`);
    }
    if (dupes.length > 0) {
      problems.push(`WebGL ${version}: ${dupes.length} duplicate tests (first: ${dupes[0]})`);
    }
  }
  if (problems.length > 0) {
    throw new Error(`WebGL CTS bucket coverage mismatch:\n${problems.join("\n")}`);
  }
}

function formatSummary(report) {
  const lines = [];
  const pct = report.total > 0 ? ((report.passed * 100) / report.total).toFixed(1) : "0.0";
  lines.push(
    `WebGL CTS TOTAL: ${report.passed}/${report.total} PASS (${pct}%) | fail=${report.failed} timeout=${report.timeout} error=${report.error} | subtests=${report.subPass} pass / ${report.subFail} fail`,
  );
  lines.push("");
  for (const [ver, stats] of Object.entries(report.byVersion)) {
    const vPct = stats.total > 0 ? ((stats.passed * 100) / stats.total).toFixed(1) : "0.0";
    lines.push(
      `=== WebGL ${ver}: ${stats.passed}/${stats.total} PASS (${vPct}%) | fail=${stats.failed} timeout=${stats.timeout} error=${stats.error} ===`,
    );
    for (const [cat, c] of Object.entries(stats.categories)) {
      lines.push(
        `  ${cat.padEnd(34)} ${String(c.pass).padStart(4)}/${String(c.total).padStart(4)}  fail=${String(c.fail).padStart(3)}  to=${String(c.timeout).padStart(2)}  err=${String(c.error).padStart(2)}`,
      );
    }
    lines.push("");
  }
  lines.push("=== Top Failure Signatures ===");
  for (const [sig, count] of report.topFailures.slice(0, 40)) {
    lines.push(`  ${String(count).padStart(4)}x  ${sig}`);
  }
  return lines.join("\n") + "\n";
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const byVersion = new Map();
  const allResults = [];

  for (const file of opts.buckets) {
    const data = JSON.parse(readFileSync(file, "utf8"));
    const ver = data.version;
    if (!byVersion.has(ver)) byVersion.set(ver, []);
    for (const r of data.results) {
      const item = { version: ver, ...r };
      byVersion.get(ver).push(item);
      allResults.push(item);
    }
  }

  const versions = opts.versions.length > 0 ? opts.versions : [...byVersion.keys()].sort();
  verifyCoverage(opts.ctsRoot, versions, byVersion);

  allResults.sort((a, b) => a.version - b.version || a.test.localeCompare(b.test));
  const failCounts = new Map();
  const byVersionSummary = {};
  let passed = 0;
  let failed = 0;
  let timeout = 0;
  let error = 0;
  let subPass = 0;
  let subFail = 0;

  for (const ver of versions) {
    const list = (byVersion.get(ver) || []).sort((a, b) => a.test.localeCompare(b.test));
    const cats = new Map();
    const vStats = {
      categories: {},
      error: 0,
      failed: 0,
      passed: 0,
      timeout: 0,
      total: list.length,
    };
    for (const r of list) {
      const cat = r.test.split("/").slice(0, 2).join("/");
      if (!cats.has(cat)) cats.set(cat, { error: 0, fail: 0, pass: 0, timeout: 0, total: 0 });
      const c = cats.get(cat);
      c.total++;
      c[r.status]++;
      if (r.status === "pass") {
        vStats.passed++;
        passed++;
      } else if (r.status === "fail") {
        vStats.failed++;
        failed++;
      } else if (r.status === "timeout") {
        vStats.timeout++;
        timeout++;
      } else {
        vStats.error++;
        error++;
      }
      subPass += r.pass || 0;
      subFail += r.fail || 0;
      if (r.status !== "pass") {
        const sig = r.fails?.[0] || r.errs?.[0] || r.error || r.status;
        failCounts.set(sig, (failCounts.get(sig) || 0) + 1);
      }
    }
    for (const cat of [...cats.keys()].sort()) vStats.categories[cat] = cats.get(cat);
    byVersionSummary[String(ver)] = vStats;
  }

  const topFailures = [...failCounts.entries()].sort(
    (a, b) => b[1] - a[1] || a[0].localeCompare(b[0]),
  );
  const report = {
    byVersion: byVersionSummary,
    error,
    failed,
    passed,
    results: allResults,
    subFail,
    subPass,
    timeout,
    topFailures,
    total: allResults.length,
  };

  mkdirSync(dirname(opts.outJson), { recursive: true });
  writeFileSync(opts.outJson, JSON.stringify(report, null, 2) + "\n");
  mkdirSync(dirname(opts.outSummary), { recursive: true });
  writeFileSync(opts.outSummary, formatSummary(report));
}

main();

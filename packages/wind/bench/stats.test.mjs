// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  confirmedRegression,
  flaggedMeasures,
  instructionVerdict,
  medianInterval,
  pairCountFor,
  summarizeRows,
  verdict,
} from "./stats.mjs";

function ranksFor(n) {
  return medianInterval(Array.from({ length: n }, (_, i) => i + 1));
}

test("medianInterval ranks and confidence follow the sign test", () => {
  assert.deepEqual([ranksFor(8).low, ranksFor(8).high], [1, 8]);
  assert.ok(Math.abs(ranksFor(8).confidence - (1 - 2 / 2 ** 8)) < 1e-12);
  assert.deepEqual([ranksFor(12).low, ranksFor(12).high], [2, 11]);
  assert.ok(Math.abs(ranksFor(12).confidence - (1 - 26 / 2 ** 12)) < 1e-12);
  assert.deepEqual([ranksFor(20).low, ranksFor(20).high], [4, 17]);
  assert.ok(Math.abs(ranksFor(20).confidence - (1 - 2702 / 2 ** 20)) < 1e-12);
  assert.throws(() => ranksFor(7), /medianInterval/);
});

test("an outlier does not hide a regression", () => {
  const changes = [-40, ...Array.from({ length: 19 }, (_, i) => 4 + (i % 5) * 0.5)];
  assert.equal(verdict(medianInterval(changes)), "regressed");
  // The old min/max rule required every change to be positive, so it would miss this.
  assert.ok(Math.min(...changes) < 0);
});

test("mirrored values are improved", () => {
  const changes = [-40, ...Array.from({ length: 19 }, (_, i) => 4 + (i % 5) * 0.5)].map(
    (value) => -value,
  );
  assert.equal(verdict(medianInterval(changes)), "improved");
});

test("instructions need a 0.5% median change to count", () => {
  const steady = (value) => instructionVerdict({ low: value, high: value }, value);
  assert.equal(steady(0), "unchanged");
  assert.equal(steady(0.01), "unchanged");
  assert.equal(steady(0.49), "unchanged");
  assert.equal(steady(-0.49), "unchanged");
  assert.equal(steady(0.5), "regressed");
  assert.equal(steady(3), "regressed");
  assert.equal(steady(-0.5), "improved");
  assert.equal(steady(-3), "improved");
  assert.equal(instructionVerdict({ low: 0.4, high: 0.9 }, 0.65), "regressed");
  assert.equal(instructionVerdict({ low: 0.1, high: 0.9 }, 0.45), "unchanged");
  assert.equal(instructionVerdict({ low: -20, high: 20 }, 0.1), "unresolved");
});

test("alternating noise is unchanged or unresolved, never a false verdict", () => {
  const small = Array.from({ length: 20 }, (_, i) => (i % 2 === 0 ? -1 : 1));
  assert.equal(verdict(medianInterval(small)), "unchanged");
  const large = Array.from({ length: 20 }, (_, i) => (i % 2 === 0 ? -20 : 20));
  assert.equal(verdict(medianInterval(large)), "unresolved");
  assert.notEqual(verdict(medianInterval(large)), "unchanged");
});

test("pairCountFor clamps to the 8..12 range", () => {
  assert.equal(pairCountFor(1000, 600000), 12);
  assert.equal(pairCountFor(50000, 600000), 12);
  assert.equal(pairCountFor(200000, 600000), 8);
});

test("a seeded A/A simulation with 18% noise rarely calls a change", () => {
  let seed = 0x5eed1234;
  const next = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  let wrong = 0;
  for (let trial = 0; trial < 2000; trial++) {
    const changes = Array.from({ length: 20 }, () => (next() * 2 - 1) * 18);
    const result = verdict(medianInterval(changes));
    if (result === "regressed" || result === "improved") wrong += 1;
  }
  assert.ok(wrong <= 20, `called ${wrong} of 2000 A/A trials`);
});

test("a row is confirmed only when the same measure regresses in both passes", () => {
  const cpu = { cpu: "regressed", instructions: "unchanged" };
  const instructions = { cpu: "unchanged", instructions: "regressed" };
  assert.deepEqual(flaggedMeasures(cpu), ["CPU"]);
  assert.deepEqual(flaggedMeasures(instructions), ["instructions"]);
  assert.equal(confirmedRegression(cpu, cpu), true);
  assert.equal(confirmedRegression(instructions, instructions), true);
  assert.equal(confirmedRegression(cpu, instructions), false);
  const clean = { cpu: "unresolved", instructions: "unchanged" };
  assert.deepEqual(flaggedMeasures(clean), []);
  assert.equal(confirmedRegression(clean, clean), false);
});

test("missing instructions fall back to CPU", () => {
  const regressed = { cpu: "regressed", instructions: null };
  const clean = { cpu: "unchanged", instructions: null };
  assert.deepEqual(flaggedMeasures(regressed), ["CPU"]);
  assert.equal(confirmedRegression(regressed, regressed), true);
  assert.deepEqual(flaggedMeasures(clean), []);
  assert.equal(confirmedRegression(clean, clean), false);
});

test("summarizeRows counts verdicts and averages ratios", () => {
  const rows = [
    { name: "a", verdict: "regressed", ratio: 1.1 },
    { name: "b", verdict: "unresolved", ratio: 1.0 },
    { name: "c", verdict: "unresolved", ratio: 0.9 },
    { name: "d", verdict: "improved", ratio: 0.5 },
  ];
  const summary = summarizeRows(rows);
  assert.equal(summary.counts.regressed, 1);
  assert.equal(summary.counts.unresolved, 2);
  assert.equal(summary.counts.improved, 1);
  assert.equal(summary.counts.unchanged, 0);
  assert.deepEqual(summary.unresolved, ["b", "c"]);
  assert.ok(Math.abs(summary.geomean - (1.1 * 1 * 0.9 * 0.5) ** 0.25) < 1e-12);
});

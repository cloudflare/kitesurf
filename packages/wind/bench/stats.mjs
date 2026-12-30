// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Sign-test statistics for paired bench runs. Pure functions; no I/O.

/** @param {number} pairMs @param {number} budgetMs @returns {number} */
export function pairCountFor(pairMs, budgetMs) {
  if (!Number.isFinite(pairMs) || pairMs <= 0 || !Number.isFinite(budgetMs) || budgetMs <= 0) {
    throw new Error(`pairCountFor: invalid pairMs ${pairMs} or budgetMs ${budgetMs}`);
  }
  return Math.min(12, Math.max(8, Math.floor(budgetMs / pairMs)));
}

/** @param {number[]} changes @param {number} maxError
 * @returns {{low: number, high: number, confidence: number}} */
export function medianInterval(changes, maxError = 0.01) {
  if (!Array.isArray(changes) || changes.length === 0) {
    throw new Error("medianInterval: changes must be a non-empty array");
  }
  for (const change of changes) {
    if (!Number.isFinite(change)) throw new Error(`medianInterval: change ${change} is not finite`);
  }
  if (!Number.isFinite(maxError) || maxError <= 0 || maxError >= 1) {
    throw new Error(`medianInterval: maxError ${maxError} must be between 0 and 1`);
  }
  const sorted = [...changes].sort((a, b) => a - b);
  const n = sorted.length;
  const total = 2 ** n;
  let k = 0;
  let term = 1;
  let cumulative = 1;
  let error = (2 * cumulative) / total;
  if (error > maxError) {
    throw new Error(`medianInterval: ${n} changes are too few for maxError ${maxError}`);
  }
  while (2 * (k + 1) < n) {
    const nextTerm = (term * (n - k)) / (k + 1);
    const nextCumulative = cumulative + nextTerm;
    const nextError = (2 * nextCumulative) / total;
    if (nextError > maxError) break;
    k += 1;
    term = nextTerm;
    cumulative = nextCumulative;
    error = nextError;
  }
  return { low: sorted[k], high: sorted[n - 1 - k], confidence: 1 - error };
}

// Instruction changes count only when the median change reaches this percent; a smaller
// change is unchanged, not unresolved.
export const INSTRUCTION_MIN_EFFECT_PCT = 0.5;

/** @param {{low: number, high: number}} interval @param {number} tolerancePct
 * @returns {"regressed" | "improved" | "unchanged" | "unresolved"} */
export function verdict({ low, high }, tolerancePct = 3) {
  if (!Number.isFinite(low) || !Number.isFinite(high) || low > high) {
    throw new Error(`verdict: invalid interval ${low} to ${high}`);
  }
  if (low > 0) return "regressed";
  if (high < 0) return "improved";
  if (low >= -tolerancePct && high <= tolerancePct) return "unchanged";
  return "unresolved";
}

/** @param {{low: number, high: number}} interval @param {number} medianPct
 * @returns {"regressed" | "improved" | "unchanged" | "unresolved"} */
export function instructionVerdict(interval, medianPct) {
  if (!Number.isFinite(medianPct)) {
    throw new Error(`instructionVerdict: invalid median ${medianPct}`);
  }
  const found = verdict(interval, 1);
  if (Math.abs(medianPct) < INSTRUCTION_MIN_EFFECT_PCT && found !== "unresolved") {
    return "unchanged";
  }
  return found;
}

/** @param {{cpu?: string | null, instructions?: string | null}} row
 * @returns {string[]} the measures that call the row regressed */
export function flaggedMeasures(row) {
  if (!row || typeof row !== "object") throw new Error("flaggedMeasures: row required");
  const measures = [];
  if (row.cpu === "regressed") measures.push("CPU");
  if (row.instructions === "regressed") measures.push("instructions");
  return measures;
}

/** @param {{cpu?: string | null, instructions?: string | null}} first
 * @param {{cpu?: string | null, instructions?: string | null}} second
 * @returns {boolean} whether the same measure regressed in both passes */
export function confirmedRegression(first, second) {
  const firstMeasures = flaggedMeasures(first);
  const secondMeasures = flaggedMeasures(second);
  return firstMeasures.some((measure) => secondMeasures.includes(measure));
}

/** @param {{name: string, verdict: string, ratio: number | null}[]} rows
 * @returns {{counts: Record<string, number>, geomean: number | null, unresolved: string[]}} */
export function summarizeRows(rows) {
  const counts = { regressed: 0, improved: 0, unchanged: 0, unresolved: 0 };
  const unresolved = [];
  let logSum = 0;
  let measured = 0;
  for (const row of rows) {
    counts[row.verdict] = (counts[row.verdict] ?? 0) + 1;
    if (row.verdict === "unresolved") unresolved.push(row.name);
    if (Number.isFinite(row.ratio) && row.ratio > 0) {
      logSum += Math.log(row.ratio);
      measured += 1;
    }
  }
  let geomean = null;
  if (measured > 0) geomean = Math.exp(logSum / measured);
  return { counts, geomean, unresolved };
}

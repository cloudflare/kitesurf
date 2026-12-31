// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Turns the timed steps of a workload into rows, and the rows of many runs into a
// comparison. It has no other imports, so that its rule can be tested alone.

const mean = (values) => values.reduce((sum, value) => sum + value, 0) / values.length;
const geomean = (values) => Math.exp(mean(values.map(Math.log)));

/** @param {number[]} values
 * @returns {number} */
export function median(values) {
  const sorted = values.toSorted((a, b) => a - b);
  const middle = sorted.length >> 1;
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

function octaneTimes({ samples, reports }) {
  const { name, reference, parts, runs } = reports.suite;
  if (name === "Splay") {
    const all = [...samples.get("setup"), ...samples.get("Splay")];
    const latency = Math.sqrt(mean(all.map((ns) => ns * ns)));
    return [
      { name, ns: mean(samples.get("Splay")), reference: reference[0] },
      // Octane multiplies the milliseconds of this score by 10,000 and those of others by
      // 1,000, so its reference has to shrink by the difference.
      { name: "SplayLatency", ns: latency, reference: reference[1] / 10 },
    ];
  }
  const times = parts.map((part) => samples.get(part)[0] / runs[part]);
  return [{ name, ns: geomean(times), reference: reference[0] }];
}

/** Octane's rows carry its score beside the nanoseconds that every row has.
 * @returns {{rows: {name: string, ns: number, score?: number}[], memory: object}} */
export function rows({ kind, name, samples, reports, ...memory }) {
  if (kind === "octane") {
    const times = octaneTimes({ samples, reports });
    const scored = times.map(({ reference, ...row }) => ({
      ...row,
      score: (100 * reference * 1000) / row.ns,
    }));
    return { rows: scored, memory };
  }
  if (kind === "jetstream") {
    const ns = [...samples.values()].reduce((sum, [sample]) => sum + sample, 0);
    return { rows: [{ name, ns }], memory };
  }
  const best = ([operation, times]) => ({
    name: operation,
    ns: Math.min(...times) / reports.counts[operation],
  });
  return { rows: [...samples].map(best), memory };
}

/** A build compared with itself had 69 of 629 rows with 5% and 6 of 8 pairs, only by chance.
 * @returns {"" | "faster" | "SLOWER"} */
export function verdict({ change, wins, pairs }) {
  if (pairs < 24 || Math.abs(change) < 0.05) return "";
  if (change > 0) return wins >= 0.75 * pairs ? "faster" : "";
  return wins <= 0.25 * pairs ? "SLOWER" : "";
}

/** Only times of the same run are divided, because machines differ more than engines do.
 * @returns {object[]} */
export function compare(results) {
  const byRow = new Map();
  for (const { kind, baseline, candidate } of results) {
    for (const [index, row] of candidate.rows.entries()) {
      const key = kind + " " + row.name;
      if (!byRow.has(key))
        byRow.set(key, { kind, name: row.name, before: [], after: [], ratios: [] });
      const entry = byRow.get(key);
      entry.after.push(row.score ?? row.ns);
      if (!baseline) continue;
      const base = baseline.rows[index];
      entry.before.push(base.score ?? base.ns);
      entry.ratios.push(base.ns / row.ns);
    }
  }
  return [...byRow.values()].map(({ kind, name, before, after, ratios }) => {
    const row = { kind, name, after: median(after), pairs: ratios.length };
    if (!ratios.length) return row;
    const ties = ratios.filter((ratio) => ratio === 1).length;
    const wins = ratios.filter((ratio) => ratio > 1).length + ties / 2;
    const change = median(ratios) - 1;
    const compared = { ...row, before: median(before), change, wins };
    return { ...compared, verdict: verdict(compared) };
  });
}

/** @returns {{after: number, before?: number, change?: number}} geometric means;
 * without a baseline there is only `after` */
export function total(comparison) {
  const compared = comparison.filter((row) => row.pairs);
  const after = geomean(comparison.map((row) => row.after));
  if (!compared.length) return { after };
  const change = geomean(compared.map((row) => 1 + row.change)) - 1;
  return { after, before: geomean(compared.map((row) => row.before)), change };
}

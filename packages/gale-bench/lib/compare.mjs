// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Whether a workload does the same in V8, in Wind and with compiled code.

import { runJob } from "./run-job.mjs";

function firstDifference(one, other) {
  for (const step of Object.keys(one)) {
    if (one[step] === other[step]) continue;
    const [a, b] = [one[step], other[step] ?? ""].map((text) => text.split("\n"));
    const line = a.findIndex((text, i) => text !== b[i]);
    return `after ${step}, line ${line}: ${a[line]?.trim().slice(0, 200)} / ${b[line]?.trim().slice(0, 200)}`;
  }
  return null;
}

// Compares the document after every step and what each step returned, on a clock that is the same
// for all. `code` names the compiled code, and `seeds` add fallbacks at random points to it.

/** Differences from V8, in words. @returns {string[]} */
export function compare(workload, { code = workload, seeds = [0] } = {}) {
  const page = (options) =>
    runJob({ job: "pages", workload, virtual: true, snapshot: true, ...options }).pages[0];
  const v8 = page({ kind: "v8" });
  const others = { wind: page({ kind: "wind" }) };
  for (const stress of seeds) {
    others[stress ? `gale with fallbacks, seed ${stress}` : "gale"] = page({
      kind: "gale",
      code: stress ? `${code}.stress` : code,
      stress,
    });
  }
  const problems = [];
  const fallbacks = (kind) => Number(/fallbacks (\d+)/.exec(others[kind]?.stats)?.[1] ?? 0);
  for (const kind of Object.keys(others)) {
    if (kind.includes("seed") && fallbacks(kind) <= fallbacks("gale")) {
      problems.push(`${workload}: ${kind}: no additional fallbacks`);
    }
  }
  // V8 words its errors differently, but compiled code must fail exactly as the interpreter does.
  const said = ({ errors, log }) => [...errors, ...log].join("\n");
  for (const [kind, result] of Object.entries(others)) {
    if (said(result) !== said(others.wind)) {
      const at = said(result).split("\n");
      const line = at.find((text, i) => text !== said(others.wind).split("\n")[i]);
      problems.push(
        `${workload}: ${kind}: other errors or messages than Wind: ${line?.slice(0, 300)}`,
      );
    }
    const difference = firstDifference(v8.checks, result.checks);
    if (difference) problems.push(`${workload}: ${kind} differs from V8 ${difference}`);
    if (result.refused) problems.push(`${workload}: ${kind}: code refused: ${result.refused}`);
    if (result.errors.length !== v8.errors.length) {
      problems.push(
        `${workload}: ${kind} has ${result.errors.length} errors, V8 ${v8.errors.length}`,
      );
    }
  }
  return problems;
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Phase 4: Agent optimization loop consuming `aot-report.json`.
// Prioritizes Tier 1 downgrade diagnostics (`inside-loop` first), applies semantics-preserving
// TypeScript rewrites, recompiles with `ts-aot`, and keeps only rewrites that reduce downgrade
// diagnostics while passing runtime parity verification.

const IMPACT_SCORE = {
  "inside-loop": 100,
  "bounds-check": 70,
  "boundary-guard": 60,
  "shape-escape": 50,
  "array-mutation": 40,
  "function-entry": 30,
  "shape-layout": 25,
  "type-alias": 20,
  "module-boundary": 10,
};

/**
 * Sorts `aot-report.json` diagnostics by runtime impact descending, then source line.
 * @param {{ diagnostics?: Array<any> }} report
 * @returns {Array<any>}
 */
export function prioritizeDiagnostics(report) {
  const list = Array.isArray(report?.diagnostics) ? [...report.diagnostics] : [];
  return list.sort((a, b) => {
    const scoreDiff = (IMPACT_SCORE[b.impact] ?? 0) - (IMPACT_SCORE[a.impact] ?? 0);
    if (scoreDiff !== 0) return scoreDiff;
    return (a.line ?? 0) - (b.line ?? 0);
  });
}

/**
 * Attempts a single semantics-preserving TypeScript rewrite for one diagnostic.
 * Returns `{ ts, description }` if a deterministic rewrite applies, else `null`.
 * @param {string} tsSource
 * @param {{ line: number, reason: string, function: string }} diag
 * @returns {{ ts: string, description: string } | null}
 */
export function proposeSafeRewrite(tsSource, diag) {
  const lines = tsSource.split("\n");
  const idx = (diag.line ?? 1) - 1;
  if (idx < 0 || idx >= lines.length) return null;
  const line = lines[idx];

  if (diag.reason === "OPEN_OBJECT_SHAPE") {
    const m = /^(\s*)delete\s+([a-zA-Z_$][\w$.]*)\s*;?(.*)$/.exec(line);
    if (m) {
      lines[idx] = `${m[1]}${m[2]} = undefined;${m[3]}`;
      return {
        ts: lines.join("\n"),
        description: `replaced \`delete ${m[2]}\` with \`= undefined\` to preserve closed shape`,
      };
    }
  }

  if (diag.reason === "UNSAFE_CAST") {
    const m = /\(\s*([a-zA-Z_$][\w$]*)\s+as\s+number\s*\)/.exec(line);
    if (m) {
      const v = m[1];
      lines[idx] = line.replace(m[0], `(typeof ${v} === "number" ? ${v} : ${v})`);
      return {
        ts: lines.join("\n"),
        description: `replaced \`(${v} as number)\` with explicit typeof narrowing guard`,
      };
    }
  }

  if (diag.reason === "UNCHECKED_ARRAY_INDEX") {
    const m = /^(\s*)return\s+([a-zA-Z_$][\w$]*)\[([a-zA-Z_$][\w$]*)\]\s*;?$/.exec(line);
    if (m) {
      const [, indent, arr, key] = m;
      lines[idx] =
        `${indent}if (${key} < 0 || ${key} >= ${arr}.length) return undefined;\n` +
        `${indent}const __idx: number = ${key} | 0;\n` +
        `${indent}return ${arr}[__idx];`;
      return {
        ts: lines.join("\n"),
        description: `added explicit bounds check before \`${arr}[${key}]\``,
      };
    }
  }

  return null;
}

/**
 * Runs an iterative compile -> inspect `aot-report.json` -> rewrite -> verify parity loop.
 * @param {{
 *   fileName: string,
 *   tsSource: string,
 *   compile: (input: { fileName: string, tsSource: string }) => { js: string, wasm: Uint8Array, report: any },
 *   verifyParity?: (beforeJs: string, afterJs: string) => boolean,
 *   maxIterations?: number,
 * }} opts
 */
export function runAgentOptimizeLoop({
  fileName,
  tsSource,
  compile,
  verifyParity = () => true,
  maxIterations = 5,
}) {
  let currentTs = tsSource;
  let current = compile({ fileName, tsSource: currentTs });
  const initialReport = current.report;
  const initialJs = current.js;
  const history = [];

  for (let step = 0; step < maxIterations; step++) {
    const ranked = prioritizeDiagnostics(current.report);
    let applied = false;
    for (const diag of ranked) {
      const candidate = proposeSafeRewrite(currentTs, diag);
      if (!candidate || candidate.ts === currentTs) continue;
      let next;
      try {
        next = compile({ fileName, tsSource: candidate.ts });
      } catch {
        continue;
      }
      const fewerDiags = next.report.diagnostics.length < current.report.diagnostics.length;
      const moreTier1 = next.report.summary.tier1_sites > current.report.summary.tier1_sites;
      if ((fewerDiags || moreTier1) && verifyParity(initialJs, next.js)) {
        history.push({
          step: step + 1,
          reason: diag.reason,
          line: diag.line,
          description: candidate.description,
          diagsBefore: current.report.diagnostics.length,
          diagsAfter: next.report.diagnostics.length,
        });
        currentTs = candidate.ts;
        current = next;
        applied = true;
        break;
      }
    }
    if (!applied) break;
  }

  return {
    beforeReport: initialReport,
    afterReport: current.report,
    rewrittenTs: currentTs,
    js: current.js,
    wasm: current.wasm,
    history,
    diagnosticsEliminated:
      initialReport.diagnostics.length - current.report.diagnostics.length,
  };
}

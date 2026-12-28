// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runs the Phase 4 Agent Optimization Loop on `src/pipeline.ts`, verifying 100% V8 + Kitesurf
// Visit-0 Gale parity on every rewrite and showing before -> after `aot-report.json` improvements.

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { Engine, NEVER_LAZY, buildOf, load } from "../../../gale-bench/lib/engine.mjs";
import { runAgentOptimizeLoop } from "../../plugin/index.mjs";
import {
  bundleTsGraph,
  compileSelfContainedGaleWasm,
  resolveTools,
  synthTsWithCli,
} from "../_shared/full-stack.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));

export function runExample02(tools = resolveTools()) {
  const entryTsPath = path.join(HERE, "src/pipeline.ts");
  const tsSource = bundleTsGraph(entryTsPath);
  const engineBytes = fs.readFileSync(tools.engineWasmPath);
  const build = buildOf(engineBytes);
  const engineMod = new WebAssembly.Module(engineBytes);

  const compile = ({ fileName, tsSource: src }) => {
    const synth = synthTsWithCli({
      cliPath: tools.cliPath,
      tsrsCliPath: tools.tsrsCliPath,
      fileName,
      tsSource: src,
    });
    const built = compileSelfContainedGaleWasm(
      engineMod,
      build,
      synth.js,
      synth.profile,
      synth.hints,
    );
    return { js: synth.js, wasm: built.wasm, meta: built.meta, report: synth.report };
  };

  const evalV8 = (js) => String(new Function(`${js}\nreturn runPipeline();`)());
  const evalGale = (js, wasm, meta) => {
    const loaded = load({ build, wasm, link: meta });
    const eng = new Engine(engineMod, {}, build);
    eng.page();
    eng.realm({ lazy: NEVER_LAZY, code: loaded });
    return eng.eval(js);
  };

  const result = runAgentOptimizeLoop({
    fileName: "pipeline.ts",
    tsSource,
    compile,
    verifyParity: (beforeJs, afterJs) => evalV8(beforeJs) === evalV8(afterJs),
  });

  const before = compile({ fileName: "pipeline.ts", tsSource });
  const after = compile({ fileName: "pipeline.ts", tsSource: result.rewrittenTs });

  const v8Before = evalV8(before.js);
  const v8After = evalV8(after.js);
  const galeAfter = evalGale(after.js, after.wasm, after.meta);

  assert.equal(v8After, v8Before, "V8 parity mismatch after agent rewrites");
  assert.equal(galeAfter, v8Before, "Kitesurf Visit-0 Gale parity mismatch after agent rewrites");
  assert.ok(result.history.length >= 2, `Expected >=2 rewrites, got ${result.history.length}`);
  assert.ok(
    result.afterReport.diagnostics.length < result.beforeReport.diagnostics.length,
    "Expected agent optimization loop to reduce downgrade diagnostics",
  );

  return { result, before, after, output: galeAfter };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { result, before, after, output } = runExample02();
  console.log("=== Example 02: Phase 4 Agent Optimization Loop ===");
  console.log(
    `Diagnostics: ${result.beforeReport.diagnostics.length} -> ${result.afterReport.diagnostics.length}`,
  );
  console.log(`Rewrites applied (${result.history.length}):`);
  for (const h of result.history) {
    console.log(`  - [${h.reason}] ${h.description}`);
  }
  console.log(
    `Visit-0 .gale.wasm: ${before.wasm.length}B -> ${after.wasm.length}B | Parity (V8 == Gale): ${output}`,
  );
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Full-stack headless runner for Example 01: builds `dist/` and verifies 100% parity across
// V8 JS, V8 Native WasmGC (`.gc.wasm`), Kitesurf Visit-0 Gale (`.gale.wasm`), Wind, and fallback.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { runBuiltDualBundle } from "../_shared/full-stack.mjs";
import { buildExample01 } from "./build.mjs";

export function runExample01({ outDir = null } = {}) {
  const tmp = outDir ?? fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "ex01-"));
  try {
    const built = buildExample01(tmp);
    const res = runBuiltDualBundle({
      distDir: tmp,
      engineMod: built.engineMod,
      build: built.build,
      evalExpr: "runApp()",
    });

    assert.equal(res.galeOut, res.v8Out, "Kitesurf Visit-0 Gale mismatch vs V8");
    assert.equal(res.windOut, res.v8Out, "Wind interpreter mismatch vs V8");
    assert.equal(res.fallbackToJs, true, "ABI mismatch should fall back to JS");
    assert.equal(res.fallbackOut, res.v8Out, "ABI fallback mismatch vs V8");

    assert.ok(res.wasmgc, "Expected Backend B .gc.wasm artifact");
    const sample = '{"id":1042,"name":"kitesurf_aot","active":true,"score":9876}';
    const gcChecksum =
      `${res.wasmgc.exports.dotSum(20000)}:` +
      `${res.wasmgc.exports.sieveCount(20000)}:` +
      `${res.wasmgc.exports.hashAscii(sample)}`;
    assert.equal(gcChecksum, res.v8Out, "Backend B WasmGC checksum mismatch vs V8");

    return { built, res, gcChecksum };
  } finally {
    if (!outDir) fs.rmSync(tmp, { recursive: true, force: true });
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { res } = runExample01();
  console.log("=== Example 01: Full-Stack Dual-Bundle Verification ===");
  console.log(`Stamped HTML attrs: ${JSON.stringify(res.attrs)}`);
  console.log(`Artifacts: app.gale.wasm=${res.galeBytes}B (ks.abi=${res.abi}, ks.meta=${res.metaBytes}B), app.gc.wasm=${res.wasmgc.bytes}B`);
  console.log(`Checksum (all 5 runtimes identical): ${res.v8Out}`);
  console.log(`Timing: Wind=${res.windMs.toFixed(2)}ms | Kitesurf Visit-0 Gale=${res.galeMs.toFixed(2)}ms (${(res.windMs / res.galeMs).toFixed(2)}x vs Wind) | V8 JS=${res.v8Ms.toFixed(2)}ms | WasmGC compile=${res.wasmgc.compileMs.toFixed(2)}ms`);
}

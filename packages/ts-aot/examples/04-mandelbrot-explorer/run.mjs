// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Headless verification for Example 04: verifies bit-exact Mandelbrot grid parity across
// V8 JS, V8 WasmGC (`.gc.wasm`), Kitesurf Visit-0 Gale (`.gale.wasm`), Wind, and ABI fallback.

import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { runBuiltDualBundle } from "../_shared/full-stack.mjs";
import { buildExample04 } from "./build.mjs";

export function runExample04({ outDir = null } = {}) {
  const tmp = outDir ?? fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "ex04-"));
  try {
    const built = buildExample04(tmp);
    const res = runBuiltDualBundle({
      distDir: tmp,
      engineMod: built.engineMod,
      build: built.build,
      evalExpr: "runMandelbrotDemo()",
    });

    assert.equal(res.galeOut, res.v8Out, "Kitesurf Visit-0 Gale mismatch vs V8");
    assert.equal(res.windOut, res.v8Out, "Wind interpreter mismatch vs V8");
    assert.equal(res.fallbackToJs, true, "ABI mismatch should fall back to JS");
    assert.equal(res.fallbackOut, res.v8Out, "ABI fallback mismatch vs V8");

    assert.ok(res.wasmgc, "Expected Backend B mandelbrot.gc.wasm artifact");
    assert.equal(typeof res.wasmgc.exports.mandelbrotEscape, "function");
    assert.equal(typeof res.wasmgc.exports.mandelbrotGridChecksum, "function");
    const gcFull = res.wasmgc.exports.mandelbrotGridChecksum(-0.5, 0.0, 0.02, 120, 90, 128);
    const gcSeahorse = res.wasmgc.exports.mandelbrotGridChecksum(
      -0.743643887,
      0.131825904,
      0.00004,
      80,
      60,
      256,
    );
    const gcChecksum = `${gcFull}:${gcSeahorse}`;
    assert.equal(gcChecksum, res.v8Out, "Backend B WasmGC Mandelbrot grid mismatch vs V8");
    assert.ok(fs.existsSync(path.join(tmp, "worker-js.js")));
    assert.ok(fs.existsSync(path.join(tmp, "worker-wasmgc.js")));

    return { built, res, gcChecksum };
  } finally {
    if (!outDir) fs.rmSync(tmp, { recursive: true, force: true });
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { res } = runExample04();
  console.log("=== Example 04: Mandelbrot Explorer Full-Stack Verification ===");
  console.log(
    `Artifacts: mandelbrot.gale.wasm=${res.galeBytes}B (ks.abi=${res.abi}), mandelbrot.gc.wasm=${res.wasmgc.bytes}B`,
  );
  console.log(`Grid Checksum (all 5 runtimes identical): ${res.v8Out}`);
  console.log(
    `Timing: Wind=${res.windMs.toFixed(2)}ms | Kitesurf Visit-0 Gale=${res.galeMs.toFixed(2)}ms (${(res.windMs / res.galeMs).toFixed(2)}x vs Wind) | V8 JS=${res.v8Ms.toFixed(2)}ms`,
  );
}

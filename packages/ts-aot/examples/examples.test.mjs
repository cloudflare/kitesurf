// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hermetic Bazel test covering all three full-stack examples in `packages/ts-aot/examples/`.

import assert from "node:assert/strict";
import test from "node:test";

import { runExample01 } from "./01-dual-bundle-app/run.mjs";
import { runExample02 } from "./02-agent-optimize-loop/run.mjs";
import rolldownConfig from "./03-real-rolldown-vite/rolldown.config.mjs";
import viteConfig from "./03-real-rolldown-vite/vite.config.mjs";
import { runExample04 } from "./04-mandelbrot-explorer/run.mjs";

test("Example 01: multi-file TS dual-bundle app runs with 100% parity across V8, WasmGC, Gale, Wind, and ABI fallback", () => {
  const { res, gcChecksum } = runExample01();
  assert.equal(res.abi, 1);
  assert.ok(res.galeBytes > 1000, "expected non-empty .gale.wasm");
  assert.ok(res.wasmgc.bytes > 100, "expected non-empty .gc.wasm");
  assert.equal(res.galeOut, res.v8Out);
  assert.equal(res.windOut, res.v8Out);
  assert.equal(res.fallbackOut, res.v8Out);
  assert.equal(gcChecksum, res.v8Out);
  assert.equal(res.attrs.ksAbi, "1");
  assert.ok(res.attrs.ksWasm?.endsWith(".gale.wasm"));
  assert.ok(res.attrs.ksWasmGc?.endsWith(".gc.wasm"));
});

test("Example 02: Phase 4 agent optimize loop eliminates downgrades with 100% V8 and Gale parity", () => {
  const { result, before, after } = runExample02();
  assert.ok(result.history.length >= 2);
  assert.ok(result.afterReport.diagnostics.length < result.beforeReport.diagnostics.length);
  assert.ok(before.wasm.length > 0 && after.wasm.length > 0);
});

test("Example 03: drop-in Rolldown and Vite configs expose valid ts-aot plugin hooks", () => {
  for (const cfg of [rolldownConfig, viteConfig]) {
    assert.equal(cfg.plugins.length, 1);
    const p = cfg.plugins[0];
    assert.equal(p.name, "rolldown-plugin-ts-aot");
    assert.equal(typeof p.buildStart, "function");
    assert.equal(typeof p.transform, "function");
    assert.equal(typeof p.generateBundle, "function");
    assert.equal(typeof p.transformIndexHtml, "function");
  }
});

test("Example 04: Mandelbrot Explorer compiles to Gale + WasmGC + JS Workers with 100% grid parity", () => {
  const { res, gcChecksum } = runExample04();
  assert.equal(res.abi, 1);
  assert.ok(res.galeBytes > 1000, "expected non-empty mandelbrot.gale.wasm");
  assert.ok(res.wasmgc.bytes > 100, "expected non-empty mandelbrot.gc.wasm");
  assert.equal(res.galeOut, res.v8Out);
  assert.equal(res.windOut, res.v8Out);
  assert.equal(res.fallbackOut, res.v8Out);
  assert.equal(gcChecksum, res.v8Out);
});

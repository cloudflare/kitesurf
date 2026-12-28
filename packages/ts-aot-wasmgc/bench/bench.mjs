// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Benchmarks Backend B (WasmGC + JS String Builtins, `.gc.wasm`) natively inside V8
// directly against True V8 Warm TurboFan JS on the exact same algorithms.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "../../..");
const WASM_PATH =
  process.env.WASMGC_DEMO ??
  path.join(REPO_ROOT, "bazel-out/k8-fastbuild/bin/packages/ts-aot-wasmgc/demo.gc.wasm");
const ROUNDS = Number(process.env.ROUNDS ?? 15);
const WARMUP = 10;

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  return s[s.length >> 1];
};

function jsDotSum(n) {
  let acc = 0.0;
  for (let i = 0; i < n; i++) {
    const a = { x: i * 0.5, y: i * 1.5 };
    const b = { x: 2.0, y: 3.0 };
    acc = acc + (a.x * b.x + a.y * b.y);
  }
  return Math.round(acc);
}

function jsSieveCount(limit) {
  const flags = new Int32Array(limit);
  let count = 0;
  for (let i = 2; i < limit; i++) {
    if (flags[i] === 0) {
      count = count + 1;
      let j = i + i;
      while (j < limit) {
        flags[j] = 1;
        j = j + i;
      }
    }
  }
  return count;
}

function jsHashAscii(s) {
  const n = s.length;
  let h = 216613626;
  for (let i = 0; i < n; i++) {
    h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0;
  }
  return h;
}

const bytes = fs.readFileSync(WASM_PATH);
const tCompile0 = performance.now();
const mod = new WebAssembly.Module(bytes, { builtins: ["js-string"] });
const { dotSum, sieveCount, hashAscii } = new WebAssembly.Instance(mod).exports;
const compileMs = performance.now() - tCompile0;

const bigAscii = '{"id":1042,"name":"kitesurf_aot","active":true,"score":9876}'.repeat(200);

const cases = [
  { name: "dotSum (WasmGC structs, n=50k)", js: () => jsDotSum(50_000), gc: () => dotSum(50_000) },
  { name: "sieveCount (WasmGC i32[], n=80k)", js: () => jsSieveCount(80_000), gc: () => sieveCount(80_000) },
  { name: "hashAscii (wasm:js-string, 12KB)", js: () => jsHashAscii(bigAscii), gc: () => hashAscii(bigAscii) },
];

console.log(`\n=== Backend B: WasmGC + JS String Builtins vs True V8 TurboFan (${bytes.length}B .gc.wasm, compile ${compileMs.toFixed(2)}ms) ===\n`);
console.log(
  ["Workload".padEnd(36), "Parity".padEnd(7), "V8-Warm".padStart(10), "WasmGC".padStart(10), "WasmGC/V8".padStart(10)].join(" "),
);
console.log("-".repeat(78));
for (const c of cases) {
  const jsRes = c.js();
  const gcRes = c.gc();
  const ok = jsRes === gcRes;
  for (let i = 0; i < WARMUP; i++) {
    c.js();
    c.gc();
  }
  const jsT = [];
  const gcT = [];
  for (let i = 0; i < ROUNDS; i++) {
    const t0 = performance.now();
    c.js();
    jsT.push(performance.now() - t0);
    const t1 = performance.now();
    c.gc();
    gcT.push(performance.now() - t1);
  }
  const jMed = median(jsT);
  const gMed = median(gcT);
  console.log(
    [
      c.name.padEnd(36),
      (ok ? "OK" : "FAIL").padEnd(7),
      `${jMed.toFixed(3)}ms`.padStart(10),
      `${gMed.toFixed(3)}ms`.padStart(10),
      `${(jMed / gMed).toFixed(2)}x`.padStart(10),
    ].join(" "),
  );
  if (!ok) {
    throw new Error(`Parity mismatch on ${c.name}: js=${jsRes} gc=${gcRes}`);
  }
}

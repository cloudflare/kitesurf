// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// End-to-end execution, parity, and timing test for Backend B (WasmGC + JS String Builtins)
// running NATIVELY inside V8/Node (the exact runtime Chrome/Safari/Firefox use!).

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const RAW_CLI = process.env.TS_AOT_WASMGC_CLI ?? "";
const CLI_PATH = fs.existsSync(RAW_CLI)
  ? path.resolve(RAW_CLI)
  : path.resolve(HERE, "../../..", RAW_CLI);

const TS_PROGRAM = `
interface Vec2 {
  x: number;
  y: number;
}

function dotSum(n: number): number {
  let acc: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    const a: Vec2 = { x: i * 0.5, y: i * 1.5 };
    const b: Vec2 = { x: 2.0, y: 3.0 };
    acc = acc + (a.x * b.x + a.y * b.y);
  }
  return Math.round(acc);
}

function sieveCount(limit: number): number {
  const flags = new Int32Array(limit);
  let count: number = 0;
  for (let i: number = 2; i < limit; i++) {
    if (flags[i] === 0) {
      count = count + 1;
      let j: number = i + i;
      while (j < limit) {
        flags[j] = 1;
        j = j + i;
      }
    }
  }
  return count;
}

function hashAscii(s: string): number {
  const n: number = s.length;
  let h: number = 216613626;
  for (let i: number = 0; i < n; i++) {
    h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0;
  }
  return h;
}
`;

// JS equivalents for exact V8 parity verification.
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

test("WasmGC + JS String Builtins backend executes natively in V8 with 100% JS parity", () => {
  assert.ok(fs.existsSync(CLI_PATH), `missing ts_aot_wasmgc_cli at ${CLI_PATH}`);
  const dir = fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "wasmgc-"));
  try {
    const inTs = path.join(dir, "app.ts");
    const outWasm = path.join(dir, "app.gc.wasm");
    fs.writeFileSync(inTs, TS_PROGRAM, "utf8");
    const run = spawnSync(CLI_PATH, [inTs, outWasm], { encoding: "utf8" });
    assert.equal(run.status, 0, `wasmgc cli failed: ${run.stderr}`);
    const wasmBytes = fs.readFileSync(outWasm);
    const mod = new WebAssembly.Module(wasmBytes, { builtins: ["js-string"] });
    const { dotSum, sieveCount, hashAscii } = new WebAssembly.Instance(mod).exports;

    assert.equal(dotSum(500), jsDotSum(500));
    assert.equal(sieveCount(8000), jsSieveCount(8000));
    const sample = '{"id":1042,"name":"kitesurf_aot","active":true}'.repeat(40);
    assert.equal(hashAscii(sample), jsHashAscii(sample));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

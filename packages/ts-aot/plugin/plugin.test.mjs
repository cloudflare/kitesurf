// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  KS_ABI_VERSION,
  compileWithCli,
  readKsAbiVersion,
  readKsMetaSection,
  runAgentOptimizeLoop,
  stampHtmlWithKsWasm,
  tsAotPlugin,
} from "./index.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const resolveBin = (raw) =>
  raw && fs.existsSync(raw) ? path.resolve(raw) : path.resolve(HERE, "../../..", raw ?? "");
const CLI_PATH = resolveBin(process.env.TS_AOT_CLI);
const WASMGC_CLI_PATH = resolveBin(process.env.TS_AOT_WASMGC_CLI);

const TYPED_APP_TS = `
interface Vec2 {
  x: number;
  y: number;
}

function dot(a: Vec2, b: Vec2): number {
  return a.x * b.x + a.y * b.y;
}

function runApp(n: number): number {
  let acc: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    acc = acc + dot({ x: i * 0.5, y: i * 1.5 }, { x: 2.0, y: 3.0 });
  }
  return Math.round(acc);
}

runApp(100);
`;

const HOSTILE_APP_TS = `
interface Pair { a: number; b: number; }
export function castAdd(x: unknown): number {
  return (x as number) + 1;
}
export function parsePair(raw: string): number {
  const p = JSON.parse(raw) as Pair;
  return p.a + p.b;
}
export function readAt(arr: number[], idx: number): number {
  return arr[idx];
}
`;

test("rolldown-plugin-ts-aot emits valid .gale.wasm, aot-report.json, and stamps HTML", () => {
  assert.ok(CLI_PATH, "TS_AOT_CLI env var must point to compiled ts_aot_cli binary");
  const plugin = tsAotPlugin({ cliPath: CLI_PATH, wasmgcCliPath: null, report: true });
  const emitted = new Map();
  const warnings = [];
  const ctx = {
    emitFile(asset) {
      emitted.set(asset.fileName, asset.source);
    },
    warn(msg) {
      warnings.push(msg);
    },
  };

  plugin.buildStart();
  plugin.transform(TYPED_APP_TS, "/src/app.ts");
  plugin.generateBundle.call(
    ctx,
    {},
    {
      "assets/app.js": {
        type: "chunk",
        facadeModuleId: "/src/app.ts",
        modules: { "/src/app.ts": {} },
        code: "// stripped bundle",
      },
    },
  );

  assert.deepEqual(warnings, []);
  const wasm = emitted.get("assets/app.gale.wasm");
  assert.ok(wasm instanceof Uint8Array && wasm.length > 64, "expected .gale.wasm asset");
  assert.equal(WebAssembly.validate(wasm), true, "emitted .gale.wasm must pass Wasm validation");
  assert.equal(readKsAbiVersion(wasm), KS_ABI_VERSION);
  const meta = readKsMetaSection(wasm);
  assert.ok(meta instanceof Uint8Array && meta.length > 0, "expected embedded ks.meta section");

  const reportRaw = emitted.get("aot-report.json");
  assert.equal(typeof reportRaw, "string");
  const report = JSON.parse(reportRaw);
  assert.equal(report.abi, KS_ABI_VERSION);
  assert.equal(report.chunks.length, 1);
  assert.equal(report.chunks[0].wasm, "assets/app.gale.wasm");
  assert.equal(report.chunks[0].report.diagnostics.length, 0);

  const htmlIn =
    '<!doctype html><html><head><script type="module" src="/assets/app.js" nonce="n1"></script>' +
    '<script src="/assets/other.js"></script></head><body></body></html>';
  const htmlOut = plugin.transformIndexHtml(htmlIn);
  assert.match(
    htmlOut,
    /<script type="module" src="\/assets\/app\.js" nonce="n1" data-ks-wasm="\/assets\/app\.gale\.wasm" data-ks-abi="1">/,
  );
  assert.ok(!htmlOut.includes('other.js" data-ks-wasm'), "unrelated scripts stay untouched");
  // Idempotent if called twice.
  assert.equal(plugin.transformIndexHtml(htmlOut), htmlOut);
});

test("rolldown-plugin-ts-aot emits downgrade diagnostics without breaking builds on unsafe TS", () => {
  assert.ok(CLI_PATH, "TS_AOT_CLI env var must point to compiled ts_aot_cli binary");
  const plugin = tsAotPlugin({ cliPath: CLI_PATH, report: "meta/aot.json" });
  const emitted = new Map();
  const ctx = {
    emitFile(asset) {
      emitted.set(asset.fileName, asset.source);
    },
    warn() {},
  };

  plugin.buildStart();
  plugin.transform(HOSTILE_APP_TS, "/src/hostile.ts");
  plugin.generateBundle.call(
    ctx,
    {},
    {
      "assets/hostile.js": {
        type: "chunk",
        facadeModuleId: "/src/hostile.ts",
        modules: { "/src/hostile.ts": {} },
        code: "// stripped",
      },
    },
  );

  const wasm = emitted.get("assets/hostile.gale.wasm");
  assert.ok(wasm instanceof Uint8Array && WebAssembly.validate(wasm));
  const report = JSON.parse(emitted.get("meta/aot.json"));
  const reasons = report.chunks[0].report.diagnostics.map((d) => d.reason);
  assert.ok(reasons.includes("UNSAFE_CAST"));
  assert.ok(reasons.includes("JSON_PARSE_UNVALIDATED"));
  assert.ok(reasons.includes("UNCHECKED_ARRAY_INDEX"));
});

test("stampHtmlWithKsWasm supports relative, root-relative, and query-suffixed src", () => {
  const out = stampHtmlWithKsWasm(
    '<script type="module" src="./assets/main.js?v=2"></script>',
    { "assets/main.js": { gale: "assets/main.gale.wasm", wasmgc: "assets/main.gc.wasm" } },
    1,
  );
  assert.equal(
    out,
    '<script type="module" src="./assets/main.js?v=2" data-ks-wasm="./assets/main.gale.wasm" data-ks-abi="1" data-ks-wasmgc="./assets/main.gc.wasm"></script>',
  );
});

test("dual-backend plugin emits both .gale.wasm (Kitesurf) and executable .gc.wasm (Chrome/V8)", () => {
  const plugin = tsAotPlugin({
    cliPath: CLI_PATH,
    wasmgcCliPath: WASMGC_CLI_PATH,
    report: true,
  });
  const emitted = new Map();
  const ctx = {
    emitFile(asset) {
      emitted.set(asset.fileName, asset.source);
    },
    warn() {},
  };

  plugin.buildStart();
  plugin.transform(TYPED_APP_TS, "/src/app.ts");
  plugin.generateBundle.call(
    ctx,
    {},
    {
      "assets/app.js": {
        type: "chunk",
        facadeModuleId: "/src/app.ts",
        modules: { "/src/app.ts": {} },
        code: "// stripped",
      },
    },
  );

  const galeWasm = emitted.get("assets/app.gale.wasm");
  const gcWasm = emitted.get("assets/app.gc.wasm");
  assert.ok(galeWasm instanceof Uint8Array && WebAssembly.validate(galeWasm));
  assert.ok(gcWasm instanceof Uint8Array && gcWasm.length > 16);

  // Execute the plugin-emitted WasmGC module natively in V8!
  const inst = new WebAssembly.Instance(new WebAssembly.Module(gcWasm));
  assert.equal(inst.exports.runApp(100), 27225);

  const html = plugin.transformIndexHtml(
    '<script type="module" src="/assets/app.js"></script>',
  );
  assert.ok(html.includes('data-ks-wasm="/assets/app.gale.wasm"'));
  assert.ok(html.includes('data-ks-abi="1"'));
  assert.ok(html.includes('data-ks-wasmgc="/assets/app.gc.wasm"'));
});

test("Phase 4 agent optimization loop reads aot-report.json, tightens TS, and preserves parity", () => {
  const messyTs = `
interface Boxed {
  x: number;
}
function clearField(b: Boxed): number {
  delete b.x;
  return b.x === undefined ? 0 : b.x;
}
export function castAdd(x: unknown): number {
  return (x as number) + 1;
}
export function readAt(arr: number[], idx: number): number {
  return arr[idx];
}
function checkAll(): string {
  const b: Boxed = { x: 7 };
  return [clearField(b), castAdd(41), castAdd("hi"), readAt([10, 20], 1), readAt([10, 20], 9)].join("|");
}
checkAll();
`;

  const evalJs = (code) =>
    String(
      new Function(`return (function(){ ${code.replace(/checkAll\(\);/, "return checkAll();")}\n })();`)(),
    );

  const result = runAgentOptimizeLoop({
    fileName: "messy.ts",
    tsSource: messyTs,
    compile: ({ fileName, tsSource }) =>
      compileWithCli({ cliPath: CLI_PATH, fileName, tsSource }),
    verifyParity: (beforeJs, afterJs) => evalJs(beforeJs) === evalJs(afterJs),
  });

  assert.ok(
    result.diagnosticsEliminated >= 3,
    `expected >= 3 diagnostics eliminated, got ${result.diagnosticsEliminated} (${JSON.stringify(result.history)})`,
  );
  assert.equal(
    evalJs(result.js),
    "0|42|hi1|20|",
    "rewritten JS must preserve exact runtime behavior including lying casts & OOB",
  );
  const remaining = result.afterReport.diagnostics.map((d) => d.reason);
  assert.ok(!remaining.includes("OPEN_OBJECT_SHAPE"));
  assert.ok(!remaining.includes("UNSAFE_CAST"));
  assert.ok(!remaining.includes("UNCHECKED_ARRAY_INDEX"));
});

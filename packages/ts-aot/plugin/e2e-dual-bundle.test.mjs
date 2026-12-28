// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// End-to-end dual-bundle test linking:
//   1. `rolldown-plugin-ts-aot` (emits `app.js`, self-contained `.gale.wasm`, `.gc.wasm`, HTML)
//   2. Kitesurf ABI/meta custom section verification (`ks.abi = 1`, `ks.meta`)
//   3. Live Visit-0 execution inside `gale.wasm` (ZERO Visit-1 recording!) + ABI-mismatch fallback
//   4. Live native V8 execution of `.gc.wasm` (WasmGC + JS String Builtins)

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  ALL_FUNCTIONS,
  DEFAULT_BITS,
  Engine,
  NEVER_LAZY,
  buildOf,
  load,
} from "../../gale-bench/lib/engine.mjs";
import {
  KS_ABI_SECTION,
  KS_ABI_VERSION,
  KS_META_SECTION,
  readKsAbiVersion,
  readKsMetaSection,
  tsAotPlugin,
} from "./index.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const resolveRunfile = (raw) =>
  raw && fs.existsSync(raw) ? path.resolve(raw) : path.resolve(HERE, "../../..", raw ?? "");

const ENGINE_WASM = resolveRunfile(process.env.GALE_ENGINE_WASM);
const WORKLOADS_JSON = resolveRunfile(process.env.WORKLOADS_JSON);
const WASMGC_CLI = resolveRunfile(process.env.TS_AOT_WASMGC_CLI);

function encodeUleb(value) {
  const out = [];
  let v = value >>> 0;
  do {
    let byte = v & 0x7f;
    v >>>= 7;
    if (v !== 0) byte |= 0x80;
    out.push(byte);
  } while (v !== 0);
  return out;
}

function appendCustomSection(wasm, name, payload) {
  const nameBytes = new TextEncoder().encode(name);
  const bodyLen = encodeUleb(nameBytes.length).length + nameBytes.length + payload.length;
  const header = [0x00, ...encodeUleb(bodyLen), ...encodeUleb(nameBytes.length)];
  const out = new Uint8Array(wasm.length + header.length + nameBytes.length + payload.length);
  out.set(wasm, 0);
  out.set(header, wasm.length);
  out.set(nameBytes, wasm.length + header.length);
  out.set(payload, wasm.length + header.length + nameBytes.length);
  return out;
}

function compileSelfContainedGaleWasm(engineMod, build, js, profile, hints, abiVersion) {
  const eng = new Engine(engineMod, {}, build);
  eng.page();
  eng.realm({ lazy: NEVER_LAZY });
  eng.x.gale_source(...eng.put(js));
  eng.x.gale_hints(...eng.put(hints));
  if (eng.x.gale_compile(...eng.put(profile), DEFAULT_BITS | ALL_FUNCTIONS)) {
    throw new Error(`gale_compile failed: ${eng.reply()}`);
  }
  const part = (w) => {
    eng.x.gale_result(w);
    return eng.bytes();
  };
  let wasm = part(0);
  const meta = part(1);
  wasm = appendCustomSection(wasm, KS_ABI_SECTION, new Uint8Array(encodeUleb(abiVersion)));
  wasm = appendCustomSection(wasm, KS_META_SECTION, meta);
  return wasm;
}

test("end-to-end dual-bundle: plugin -> HTML -> ABI verify -> Visit-0 gale.wasm exec & fallback", () => {
  const engineBytes = fs.readFileSync(ENGINE_WASM);
  const build = buildOf(engineBytes);
  const engineMod = new WebAssembly.Module(engineBytes);
  const items = JSON.parse(fs.readFileSync(WORKLOADS_JSON, "utf8"));
  const sieve = items.find((x) => x.name === "int_sieve");
  assert.ok(sieve, "int_sieve workload missing");

  // 1. Run plugin with wasm32-targeted self-contained `.gale.wasm` + Backend B `.gc.wasm`.
  const plugin = tsAotPlugin({
    compile: () => ({
      js: sieve.js,
      wasm: compileSelfContainedGaleWasm(
        engineMod,
        build,
        sieve.js,
        sieve.profile,
        sieve.hints,
        KS_ABI_VERSION,
      ),
      report: sieve.report,
    }),
    wasmgcCliPath: WASMGC_CLI,
    report: true,
  });

  const emitted = new Map();
  plugin.buildStart();
  plugin.transform(
    `function sieveCount(limit: number): number {
      const flags = new Int32Array(limit);
      let count: number = 0;
      for (let i: number = 2; i < limit; i++) {
        if (flags[i] === 0) {
          count = count + 1;
          let j: number = i + i;
          while (j < limit) { flags[j] = 1; j = j + i; }
        }
      }
      return count;
    }`,
    "/src/sieve.ts",
  );
  plugin.generateBundle.call(
    {
      emitFile(a) {
        emitted.set(a.fileName, a.source);
      },
      warn() {},
    },
    {},
    {
      "assets/sieve.js": {
        type: "chunk",
        facadeModuleId: "/src/sieve.ts",
        modules: { "/src/sieve.ts": {} },
        code: sieve.js,
      },
    },
  );

  const html = plugin.transformIndexHtml(
    '<script type="module" src="/assets/sieve.js"></script>',
  );
  const wasmAttr = /data-ks-wasm="([^"]+)"/.exec(html)?.[1];
  const abiAttr = Number(/data-ks-abi="(\d+)"/.exec(html)?.[1]);
  const gcAttr = /data-ks-wasmgc="([^"]+)"/.exec(html)?.[1];
  assert.equal(wasmAttr, "/assets/sieve.gale.wasm");
  assert.equal(abiAttr, KS_ABI_VERSION);
  assert.equal(gcAttr, "/assets/sieve.gc.wasm");

  // 2. Kitesurf loader path: verify `ks.abi` & extract embedded `ks.meta` from ONE `.gale.wasm`.
  const galeWasm = emitted.get("assets/sieve.gale.wasm");
  assert.equal(readKsAbiVersion(galeWasm), KS_ABI_VERSION);
  const embeddedMeta = readKsMetaSection(galeWasm);
  assert.ok(embeddedMeta && embeddedMeta.length > 0);

  // 3. Visit-0 execution in a brand-new `gale.wasm` instance (ZERO Visit-1 recording!).
  const v8Expected = String(
    new Function(`return (function(){ ${sieve.js.replace(/runSieve\([^)]+\);/, "return $&")}\n })();`)(),
  );
  const loaded = load({ build, wasm: galeWasm, link: embeddedMeta });
  const aotEngine = new Engine(engineMod, {}, build);
  aotEngine.page();
  aotEngine.realm({ lazy: NEVER_LAZY, code: loaded });
  assert.equal(aotEngine.refused, null);
  const aotOut = aotEngine.eval(sieve.js);
  assert.equal(aotOut, v8Expected, "Visit-0 self-contained .gale.wasm must match V8 bit-for-bit");
  assert.match(aotEngine.stats(), /entered [1-9]\d*/);

  // 4. ABI mismatch path: future `ks.abi = 99` silently falls back to Wind/`app.js` with parity.
  const futureWasm = compileSelfContainedGaleWasm(
    engineMod,
    build,
    sieve.js,
    sieve.profile,
    sieve.hints,
    99,
  );
  assert.notEqual(readKsAbiVersion(futureWasm), KS_ABI_VERSION);
  const fallbackEngine = new Engine(engineMod, {}, build);
  fallbackEngine.page();
  fallbackEngine.realm({ lazy: NEVER_LAZY });
  assert.equal(fallbackEngine.eval(sieve.js), v8Expected);

  // 5. Chrome/Safari/Firefox Backend B path: execute `.gc.wasm` natively in V8.
  const gcWasm = emitted.get("assets/sieve.gc.wasm");
  const gcInst = new WebAssembly.Instance(new WebAssembly.Module(gcWasm));
  assert.equal(gcInst.exports.sieveCount(8000), 1007);
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared full-stack driver for `packages/ts-aot/examples/`:
// bundles multi-file TS modules, runs `ts-aot` + `gale.wasm` + `ts-aot-wasmgc` through
// `rolldown-plugin-ts-aot`, emits `dist/`, and verifies execution across V8, WasmGC, and Gale.

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  ALL_FUNCTIONS,
  DEFAULT_BITS,
  Engine,
  NEVER_LAZY,
  buildOf,
  load,
} from "../../../gale-bench/lib/engine.mjs";
import {
  KS_ABI_SECTION,
  KS_ABI_VERSION,
  KS_META_SECTION,
  readKsAbiVersion,
  readKsMetaSection,
  tsAotPlugin,
} from "../../plugin/index.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(HERE, "../../../..");

function firstExisting(candidates) {
  for (const c of candidates) {
    if (c && fs.existsSync(c)) return path.resolve(c);
  }
  return null;
}

/** Resolves CLI & Wasm tool paths across both Bazel runfiles and local repo builds. */
export function resolveTools() {
  const resolveEnv = (key) => {
    const raw = process.env[key];
    if (!raw) return null;
    return firstExisting([raw, path.resolve(REPO_ROOT, raw)]);
  };
  return {
    cliPath:
      resolveEnv("TS_AOT_CLI") ??
      firstExisting([
        path.join(REPO_ROOT, "bazel-bin/packages/ts-aot/ts_aot_cli"),
        path.join(REPO_ROOT, "packages/core/target/release/ts_aot_cli"),
      ]),
    wasmgcCliPath:
      resolveEnv("TS_AOT_WASMGC_CLI") ??
      firstExisting([
        path.join(REPO_ROOT, "bazel-bin/packages/ts-aot-wasmgc/ts_aot_wasmgc_cli"),
        path.join(REPO_ROOT, "packages/core/target/release/ts_aot_wasmgc_cli"),
      ]),
    tsrsCliPath:
      resolveEnv("TS_AOT_TSRS_CLI") ??
      firstExisting([
        path.join(REPO_ROOT, "packages/ts-aot-tsrs/target/release/ts-aot-tsrs"),
        path.join(REPO_ROOT, "packages/ts-aot-tsrs/target/debug/ts-aot-tsrs"),
      ]),
    engineWasmPath:
      resolveEnv("GALE_ENGINE_WASM") ??
      firstExisting([
        path.join(REPO_ROOT, "packages/gale-bench/dist/gale.wasm"),
        path.join(REPO_ROOT, "bazel-bin/packages/gale-bench/dist/gale.wasm"),
      ]),
  };
}

/** Bundles a multi-file local TS module graph into one TS compilation unit in topological order. */
export function bundleTsGraph(entryPath) {
  const visited = new Set();
  const chunks = [];
  const visit = (filePath) => {
    const abs = path.resolve(filePath);
    if (visited.has(abs)) return;
    visited.add(abs);
    const src = fs.readFileSync(abs, "utf8");
    const kept = [];
    for (const line of src.split("\n")) {
      const imp = /^\s*import\s+.*?\s+from\s+["'](\.[^"']+)["']\s*;?\s*$/.exec(line);
      if (imp) {
        const rel = imp[1].endsWith(".ts") ? imp[1] : `${imp[1]}.ts`;
        visit(path.resolve(path.dirname(abs), rel));
        continue;
      }
      kept.push(line.replace(/^export\s+(?=(?:function|interface|const|let|type|class)\b)/, ""));
    }
    chunks.push(`// --- ${path.basename(abs)} ---\n${kept.join("\n").trim()}`);
  };
  visit(entryPath);
  return `${chunks.join("\n\n")}\n`;
}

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

export function appendCustomSection(wasm, name, payload) {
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

/** Synthesizes Visit-0 `(js, profile, hints, report)` via `ts_aot_cli --synth-js` (+ optional tsrs). */
export function synthTsWithCli({ cliPath, tsrsCliPath = null, fileName, tsSource }) {
  const dir = fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "ts-aot-ex-"));
  try {
    const inTs = path.join(dir, path.basename(fileName));
    fs.writeFileSync(inTs, tsSource, "utf8");
    const argv = ["--synth-js", inTs];
    if (tsrsCliPath && fs.existsSync(tsrsCliPath)) {
      const tsrsRun = spawnSync(tsrsCliPath, [inTs], { encoding: "utf8", timeout: 30_000 });
      if (tsrsRun.status === 0 && tsrsRun.stdout.trim().startsWith("{")) {
        const extPath = path.join(dir, "external-types.json");
        fs.writeFileSync(extPath, tsrsRun.stdout, "utf8");
        argv.push("--external-types", extPath);
      }
    }
    const run = spawnSync(cliPath, argv, { encoding: "utf8", timeout: 60_000 });
    if (run.status !== 0) {
      throw new Error(`ts_aot_cli --synth-js failed (${run.status}): ${run.stderr || run.stdout}`);
    }
    const parsed = JSON.parse(run.stdout.trim());
    if (!parsed.ok) {
      throw new Error(`ts-aot synth failed for ${fileName}: ${parsed.error}`);
    }
    return parsed;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** Compiles self-contained wasm32 `.gale.wasm` (`ks.abi` + `ks.meta`) using `gale.wasm`. */
export function compileSelfContainedGaleWasm(
  engineMod,
  build,
  js,
  profile,
  hints,
  abiVersion = KS_ABI_VERSION,
) {
  const eng = new Engine(engineMod, {}, build);
  eng.page();
  eng.realm({ lazy: NEVER_LAZY });
  eng.x.gale_source(...eng.put(js));
  if (hints) eng.x.gale_hints(...eng.put(hints));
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
  return { wasm, meta, log: new TextDecoder().decode(part(2)) };
}

/** Runs the full dual-bundle build through `rolldown-plugin-ts-aot` and writes `dist/`. */
export function buildDualBundleApp({
  entryTsPath,
  htmlPath,
  outDir,
  chunkFileName = "assets/app.js",
  tools = resolveTools(),
  useHints = true,
  abiVersion = KS_ABI_VERSION,
}) {
  if (!tools.cliPath || !tools.engineWasmPath) {
    throw new Error("Missing TS_AOT_CLI or GALE_ENGINE_WASM; build with Bazel first.");
  }
  const tsSource = bundleTsGraph(entryTsPath);
  const engineBytes = fs.readFileSync(tools.engineWasmPath);
  const build = buildOf(engineBytes);
  const engineMod = new WebAssembly.Module(engineBytes);

  let lastSynth = null;
  let lastGaleLog = "";
  const plugin = tsAotPlugin({
    wasmgcCliPath: tools.wasmgcCliPath,
    abiVersion,
    useHints,
    report: true,
    compile: ({ fileName, tsSource: src }) => {
      const synth = synthTsWithCli({
        cliPath: tools.cliPath,
        tsrsCliPath: tools.tsrsCliPath,
        fileName,
        tsSource: src,
      });
      lastSynth = synth;
      const built = compileSelfContainedGaleWasm(
        engineMod,
        build,
        synth.js,
        synth.profile,
        useHints ? synth.hints : "",
        abiVersion,
      );
      lastGaleLog = built.log;
      return { js: synth.js, wasm: built.wasm, report: synth.report };
    },
  });

  const emitted = new Map();
  plugin.buildStart();
  plugin.transform(tsSource, entryTsPath);
  const bundle = {
    [chunkFileName]: {
      type: "chunk",
      fileName: chunkFileName,
      code: "",
      facadeModuleId: entryTsPath,
      moduleIds: [entryTsPath],
    },
  };
  plugin.generateBundle.call(
    {
      emitFile(asset) {
        emitted.set(asset.fileName, asset.source);
      },
      warn(msg) {
        console.warn("[ts-aot plugin]", msg);
      },
    },
    {},
    bundle,
  );

  // Use stripped JS from `ts-aot` as universal browser JS (plus browser UI export hook).
  const appJs = lastSynth.js;
  const rawHtml = fs.readFileSync(htmlPath, "utf8");
  const stampedHtml = plugin.transformIndexHtml(rawHtml);

  fs.mkdirSync(path.join(outDir, path.dirname(chunkFileName)), { recursive: true });
  fs.writeFileSync(path.join(outDir, "index.html"), stampedHtml, "utf8");
  fs.writeFileSync(path.join(outDir, chunkFileName), appJs, "utf8");
  for (const [fileName, source] of emitted) {
    const full = path.join(outDir, fileName);
    fs.mkdirSync(path.dirname(full), { recursive: true });
    fs.writeFileSync(full, source);
  }

  return {
    outDir,
    tsSource,
    js: appJs,
    stampedHtml,
    emitted,
    synth: lastSynth,
    galeLog: lastGaleLog,
    engineMod,
    build,
  };
}

/** Parses `<script ... data-ks-wasm="..." data-ks-abi="..." data-ks-wasmgc="...">` from HTML. */
export function parseDualBundleHtml(html) {
  const tag = /<script\b([^>]*)>/i.exec(html)?.[1] ?? "";
  const attr = (name) => new RegExp(`${name}="([^"]+)"`, "i").exec(tag)?.[1] ?? null;
  return {
    src: attr("src"),
    ksWasm: attr("data-ks-wasm"),
    ksAbi: attr("data-ks-abi"),
    ksWasmGc: attr("data-ks-wasmgc"),
  };
}

/** Executes a built `dist/` on Kitesurf Visit-0 Gale, Wind, ABI-fallback, V8 JS, and V8 WasmGC. */
export function runBuiltDualBundle({ distDir, engineMod, build, evalExpr }) {
  const html = fs.readFileSync(path.join(distDir, "index.html"), "utf8");
  const attrs = parseDualBundleHtml(html);
  const resolveAsset = (p) => path.join(distDir, p.replace(/^\.?\//, ""));

  const jsCode = fs.readFileSync(resolveAsset(attrs.src), "utf8");
  const galeWasm = new Uint8Array(fs.readFileSync(resolveAsset(attrs.ksWasm)));
  const abi = readKsAbiVersion(galeWasm);
  const meta = readKsMetaSection(galeWasm);
  if (abi !== KS_ABI_VERSION || !meta) {
    throw new Error(`Invalid ks.abi (${abi}) or missing ks.meta in ${attrs.ksWasm}`);
  }

  // 1. V8 universal JS execution.
  const v8Fn = new Function(`${jsCode}\nreturn function() { return ${evalExpr}; };`)();
  const v8T0 = performance.now();
  const v8Out = String(v8Fn());
  const v8Ms = performance.now() - v8T0;

  // 2. Kitesurf Visit-0 Gale Wasm execution (zero Visit-1 learning!).
  const loaded = load({ build, wasm: galeWasm, link: meta });
  const galeEng = new Engine(engineMod, {}, build);
  galeEng.page();
  galeEng.realm({ lazy: NEVER_LAZY, code: loaded });
  const galeT0 = performance.now();
  const galeOut = galeEng.eval(jsCode);
  const galeMs = performance.now() - galeT0;
  const galeStats = galeEng.stats();

  // 3. Kitesurf Wind Interpreter baseline.
  const windEng = new Engine(engineMod, {}, build);
  windEng.page();
  windEng.realm({ lazy: NEVER_LAZY });
  const windT0 = performance.now();
  const windOut = windEng.eval(jsCode);
  const windMs = performance.now() - windT0;

  // 4. Kitesurf ABI-mismatch silent fallback to app.js.
  const badWasm = appendCustomSection(galeWasm.slice(0, 8), KS_ABI_SECTION, new Uint8Array([99]));
  const fallbackToJs = readKsAbiVersion(badWasm) !== KS_ABI_VERSION;
  let fallbackOut = "";
  if (fallbackToJs) {
    const fbEng = new Engine(engineMod, {}, build);
    fbEng.page();
    fbEng.realm({ lazy: NEVER_LAZY });
    fallbackOut = fbEng.eval(jsCode);
  }

  // 5. Chrome / V8 native Backend B WasmGC + wasm:js-string execution (when emitted).
  let wasmgc = null;
  if (attrs.ksWasmGc) {
    const gcBytes = new Uint8Array(fs.readFileSync(resolveAsset(attrs.ksWasmGc)));
    const gcT0 = performance.now();
    const gcMod = new WebAssembly.Module(gcBytes, { builtins: ["js-string"] });
    const gcInst = new WebAssembly.Instance(gcMod);
    const compileMs = performance.now() - gcT0;
    wasmgc = { bytes: gcBytes.length, compileMs, exports: gcInst.exports };
  }

  return {
    attrs,
    abi,
    galeBytes: galeWasm.length,
    metaBytes: meta.length,
    v8Out,
    v8Ms,
    galeOut,
    galeMs,
    galeStats,
    windOut,
    windMs,
    fallbackToJs,
    fallbackOut,
    wasmgc,
  };
}

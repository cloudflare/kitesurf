// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Thin Rolldown / Vite / Vite+ compatible plugin for Typed AOT JS/TS-to-Wasm (`ts-aot`).
// Emits dual artifacts per typed chunk:
//   1. `<chunk>.js` — universal JavaScript fallback for all browsers
//   2. `<chunk>.gale.wasm` — self-contained AOT Wasm (`ks.abi` + `ks.meta`) for Kitesurf
//   3. `aot-report.json` (optional) — structured agent downgrade diagnostics
// And stamps `<script ... data-ks-wasm="..." data-ks-abi="1">` in Vite's `transformIndexHtml`.

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

import {
  KS_ABI_SECTION,
  KS_ABI_VERSION,
  KS_META_SECTION,
  readKsAbiVersion,
  readKsMetaSection,
} from "./abi.mjs";
import { stampHtmlWithKsWasm } from "./html.mjs";
import {
  prioritizeDiagnostics,
  proposeSafeRewrite,
  runAgentOptimizeLoop,
} from "./optimize-loop.mjs";

export {
  KS_ABI_SECTION,
  KS_ABI_VERSION,
  KS_META_SECTION,
  prioritizeDiagnostics,
  proposeSafeRewrite,
  readKsAbiVersion,
  readKsMetaSection,
  runAgentOptimizeLoop,
  stampHtmlWithKsWasm,
};

/**
 * Invokes `ts_aot_wasmgc_cli` on a TypeScript source string and returns `{ wasm }`.
 * @param {{ wasmgcCliPath: string, fileName: string, tsSource: string }} opts
 */
export function compileWasmGcWithCli({ wasmgcCliPath, fileName, tsSource }) {
  const dir = fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "ts-aot-gc-"));
  try {
    const base = path.basename(fileName).replace(/[^a-zA-Z0-9._-]/g, "_") || "entry.ts";
    const inTs = path.join(dir, base.endsWith(".ts") ? base : `${base}.ts`);
    const outWasm = path.join(dir, "out.gc.wasm");
    fs.writeFileSync(inTs, tsSource, "utf8");
    const run = spawnSync(wasmgcCliPath, [inTs, outWasm], { encoding: "utf8", timeout: 60_000 });
    if (run.status !== 0) {
      throw new Error(`ts-aot-wasmgc failed (${run.status}): ${run.stderr || run.stdout}`);
    }
    return { wasm: new Uint8Array(fs.readFileSync(outWasm)) };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Invokes `ts_aot_cli --compile` on a TypeScript source string and returns `{ js, wasm, report }`.
 * When `tsrsCliPath` is provided, runs real `tsrs` 7.1.0 first to extract inferred types & shapes
 * into `ExternalTypes` JSON and passes `--external-types` to `ts_aot_cli`.
 * @param {{ cliPath: string, tsrsCliPath?: string | null, fileName: string, tsSource: string, useHints?: boolean }} opts
 */
export function compileWithCli({ cliPath, tsrsCliPath = null, fileName, tsSource, useHints = true }) {
  const dir = fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "ts-aot-"));
  try {
    const base = path.basename(fileName).replace(/[^a-zA-Z0-9._-]/g, "_") || "entry.ts";
    const inTs = path.join(dir, base.endsWith(".ts") ? base : `${base}.ts`);
    const outJs = path.join(dir, "out.js");
    const outWasm = path.join(dir, "out.gale.wasm");
    const outReport = path.join(dir, "aot-report.json");
    fs.writeFileSync(inTs, tsSource, "utf8");
    const argv = ["--compile", inTs, "--out-js", outJs, "--out-wasm", outWasm, "--out-report", outReport];
    if (tsrsCliPath) {
      const tsrsRun = spawnSync(tsrsCliPath, [inTs], { encoding: "utf8", timeout: 30_000 });
      if (tsrsRun.status === 0 && tsrsRun.stdout.trim().startsWith("{")) {
        const extPath = path.join(dir, "external-types.json");
        fs.writeFileSync(extPath, tsrsRun.stdout, "utf8");
        argv.push("--external-types", extPath);
      }
    }
    if (!useHints) argv.push("--no-hints");
    const run = spawnSync(cliPath, argv, { encoding: "utf8", timeout: 60_000 });
    if (run.status !== 0) {
      throw new Error(`ts-aot failed (${run.status}): ${run.stderr || run.stdout}`);
    }
    return {
      js: fs.readFileSync(outJs, "utf8"),
      wasm: new Uint8Array(fs.readFileSync(outWasm)),
      report: JSON.parse(fs.readFileSync(outReport, "utf8")),
    };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Creates a Rolldown / Vite / Vite+ compatible plugin for Kitesurf Typed AOT builds.
 *
 * @param {{
 *   cliPath?: string,
 *   report?: boolean | string,
 *   useHints?: boolean,
 *   abiVersion?: number,
 *   compile?: (input: { fileName: string, tsSource: string, useHints: boolean }) => { js: string, wasm: Uint8Array, report: any },
 * }} [options]
 */
export function tsAotPlugin(options = {}) {
  const cliPath = options.cliPath ?? process.env.TS_AOT_CLI ?? "ts_aot_cli";
  const tsrsCliPath =
    "tsrsCliPath" in options ? options.tsrsCliPath : (process.env.TS_AOT_TSRS_CLI ?? null);
  const wasmgcCliPath =
    "wasmgcCliPath" in options ? options.wasmgcCliPath : (process.env.TS_AOT_WASMGC_CLI ?? null);
  const reportOption = options.report ?? true;
  const useHints = options.useHints ?? true;
  const abiVersion = options.abiVersion ?? KS_ABI_VERSION;
  const compileFn =
    options.compile ??
    (({ fileName, tsSource, useHints: hints }) =>
      compileWithCli({ cliPath, tsrsCliPath, fileName, tsSource, useHints: hints }));
  const wasmgcCompileFn =
    options.wasmgcCompile ??
    (wasmgcCliPath
      ? ({ fileName, tsSource }) => compileWasmGcWithCli({ wasmgcCliPath, fileName, tsSource })
      : null);

  /** @type {Map<string, string>} moduleId -> original TypeScript source */
  const tsSources = new Map();
  /** @type {Map<string, { gale?: string, wasmgc?: string }>} */
  const jsToWasm = new Map();
  /** @type {Array<{ chunk: string, wasm: string, wasmgc?: string, abi: number, report: any }>} */
  const reports = [];

  return {
    name: "rolldown-plugin-ts-aot",
    enforce: "post",

    buildStart() {
      tsSources.clear();
      jsToWasm.clear();
      reports.length = 0;
    },

    /**
     * Captures raw TypeScript module source before type stripping so the AOT pass has full types.
     * @param {string} code
     * @param {string} id
     */
    transform(code, id) {
      if (/\.(?:ts|tsx|mts)$/.test(id)) {
        tsSources.set(id, code);
      }
      return null;
    },

    /**
     * Emits `.gale.wasm` and optional `aot-report.json` alongside every JS chunk.
     * Never breaks the build if AOT compilation declines a chunk; `app.js` stays intact.
     * @param {any} _outputOptions
     * @param {Record<string, any>} bundle
     */
    generateBundle(_outputOptions, bundle) {
      for (const [fileName, item] of Object.entries(bundle)) {
        if (!item || item.type !== "chunk" || !fileName.endsWith(".js")) continue;
        const source = resolveChunkTypeScript(item, tsSources);
        if (!source) continue;
        let compiled;
        try {
          compiled = compileFn({ fileName, tsSource: source, useHints });
        } catch (err) {
          this.warn?.(`[ts-aot] skipped ${fileName}: ${err.message}`);
          continue;
        }
        const gotAbi = readKsAbiVersion(compiled.wasm);
        if (gotAbi !== abiVersion) {
          this.warn?.(`[ts-aot] ABI mismatch on ${fileName}: got ${gotAbi}, want ${abiVersion}`);
          continue;
        }
        const wasmFileName = fileName.replace(/\.js$/, ".gale.wasm");
        this.emitFile({
          type: "asset",
          fileName: wasmFileName,
          source: compiled.wasm,
        });
        const mapping = { gale: wasmFileName };
        let wasmgcFileName;
        if (wasmgcCompileFn) {
          try {
            const gc = wasmgcCompileFn({ fileName, tsSource: source });
            if (gc?.wasm && gc.wasm.length > 8) {
              wasmgcFileName = fileName.replace(/\.js$/, ".gc.wasm");
              this.emitFile({
                type: "asset",
                fileName: wasmgcFileName,
                source: gc.wasm,
              });
              mapping.wasmgc = wasmgcFileName;
            }
          } catch (err) {
            this.warn?.(`[ts-aot-wasmgc] skipped ${fileName}: ${err.message}`);
          }
        }
        jsToWasm.set(fileName, mapping);
        reports.push({
          chunk: fileName,
          wasm: wasmFileName,
          ...(wasmgcFileName ? { wasmgc: wasmgcFileName } : {}),
          abi: gotAbi,
          report: compiled.report,
        });
      }

      if (reportOption && reports.length > 0) {
        const reportFile = typeof reportOption === "string" ? reportOption : "aot-report.json";
        const merged = {
          abi: abiVersion,
          chunks: reports,
        };
        this.emitFile({
          type: "asset",
          fileName: reportFile,
          source: JSON.stringify(merged, null, 2),
        });
      }
    },

    /**
     * Vite / Vite+ HTML hook: stamps `data-ks-wasm` and `data-ks-abi` on emitted `<script>` tags.
     * @param {string} html
     */
    transformIndexHtml(html) {
      return stampHtmlWithKsWasm(html, jsToWasm, abiVersion);
    },
  };
}

/**
 * Picks the TypeScript source backing a bundled chunk (prefers original captured TS modules,
 * falling back to chunk code so already-bundled TS inputs also work).
 * @param {any} chunk
 * @param {Map<string, string>} tsSources
 * @returns {string | null}
 */
function resolveChunkTypeScript(chunk, tsSources) {
  const parts = [];
  if (chunk.facadeModuleId && tsSources.has(chunk.facadeModuleId)) {
    parts.push(tsSources.get(chunk.facadeModuleId));
  }
  if (chunk.modules && typeof chunk.modules === "object") {
    for (const id of Object.keys(chunk.modules)) {
      if (id !== chunk.facadeModuleId && tsSources.has(id)) {
        parts.push(tsSources.get(id));
      }
    }
  }
  if (parts.length > 0) return parts.join("\n");
  return typeof chunk.code === "string" && chunk.code.trim() ? chunk.code : null;
}

export default tsAotPlugin;

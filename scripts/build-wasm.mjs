#!/usr/bin/env node
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { execFileSync, execSync } from "node:child_process";
import {
  writeFileSync,
  readFileSync,
  rmSync,
  statSync,
  readdirSync,
  existsSync,
  mkdirSync,
  renameSync,
} from "node:fs";
import { dirname, resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
import { assertNoUncapturedBuiltins, minifyBundle } from "../packages/dom-shim/scripts/minify.mjs";
import { BRIDGE_GLUE } from "./bridge-glue.mjs";
import { getPatchedVendorCrates } from "./get-patched-vendor-crates.mjs";
import { WASM_BINDGEN_VERSION, getWasmBindgen } from "./get-wasm-bindgen.mjs";
import { OWN_COLLECTIONS } from "./own-collections.mjs";
import { addRunU32BranchHints } from "./wasm-branch-hints.mjs";
import { getWasmOpt } from "./wasm-opt.mjs";
import {
  rewriteArrayGlue,
  rewriteGetStringFromWasm,
  rewritePassStringToWasm,
} from "./wasm-str-glue.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CORE_DIR = resolve(ROOT, "packages/core");
function pathOption(flag) {
  const at = process.argv.indexOf(flag);
  if (at === -1) return null;
  const value = process.argv[at + 1];
  if (!value || value.startsWith("--")) throw new Error(`${flag} requires a path`);
  return resolve(value);
}

const postprocessWasm = pathOption("--postprocess");
const PKG_DIR = pathOption("--out-dir") ?? resolve(CORE_DIR, "pkg");
const WASM_OUT = resolve(PKG_DIR, "kitesurf_core_bg.wasm");
const PKG_OUTPUTS = [
  WASM_OUT,
  resolve(PKG_DIR, "kitesurf_core.js"),
  resolve(PKG_DIR, "kitesurf_core.glue.js"),
  resolve(PKG_DIR, "kitesurf_core.glue.d.ts"),
];
const SELF = resolve(dirname(fileURLToPath(import.meta.url)), "build-wasm.mjs");

const inCI = Boolean(process.env.CI);

const reuseWasm = Boolean(process.env.KITESURF_REUSE_WASM);

// Bazel compiles the wasm itself (rules_rust) and hands this script the raw wasm:
// only the post-passes run, with the tools named by WASM_BINDGEN_BIN/WASM_OPT_BIN.
const memprof = process.argv.includes("--memprof");
const keepNames =
  process.argv.includes("--keep-names") || process.env.KITESURF_KEEP_WASM_NAMES === "1";
if (process.env.KITESURF_MEMPROF && !memprof) {
  console.error("[build-wasm] use `pnpm run build:wasm:memprof` for the Bazel memprof build");
  process.exit(2);
}
if (memprof && !postprocessWasm) {
  console.error("[build-wasm] memprof requires Bazel's --postprocess wasm input");
  process.exit(2);
}
if (postprocessWasm && !process.env.WASM_BINDGEN_BIN) {
  console.error("[build-wasm] --postprocess requires WASM_BINDGEN_BIN");
  process.exit(2);
}

const lastWasMemprof = existsSync(resolve(PKG_DIR, "kitesurf_core_bg.wasm.memprof.json"));
// A staged memprof wasm shares this package path and must not be reused as the normal wasm.
const force = process.argv.includes("--force") || inCI || memprof || lastWasMemprof;

function shouldRebuild() {
  if (force) return true;
  for (const out of PKG_OUTPUTS) {
    if (!existsSync(out)) return true;
  }
  const wasmMtime = statSync(WASM_OUT).mtimeMs;

  const inputs = [
    resolve(CORE_DIR, "Cargo.toml"),
    resolve(ROOT, "Cargo.toml"),
    resolve(ROOT, "Cargo.lock"),
    resolve(CORE_DIR, ".cargo/config.toml"),
    resolve(ROOT, "rust-toolchain.toml"),
    SELF,
    resolve(dirname(SELF), "get-patched-vendor-crates.mjs"),
    resolve(dirname(SELF), "get-wasm-bindgen.mjs"),
    resolve(dirname(SELF), "wasm-str-glue.mjs"),
    resolve(ROOT, "scripts/wasm-bindgen/Cargo.toml"),
    resolve(ROOT, "scripts/wasm-bindgen/src/main.rs"),
    resolve(dirname(SELF), "wasm-opt.mjs"),
    resolve(dirname(SELF), "wasm-branch-hints.mjs"),
  ];
  function walkPatches(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name);
      if (entry.isDirectory()) walkPatches(full);
      else if (entry.isFile() && entry.name.endsWith(".patch")) inputs.push(full);
    }
  }
  walkPatches(resolve(dirname(SELF), "patches"));
  function walkVendor(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === ".git") continue;
      const full = join(dir, entry.name);
      if (entry.isDirectory()) walkVendor(full);
      else if (entry.isFile()) inputs.push(full);
    }
  }
  const vendorRoot = resolve(CORE_DIR, "target/vendor-patched");
  if (existsSync(vendorRoot)) walkVendor(vendorRoot);
  function walk(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile() && entry.name.endsWith(".rs")) inputs.push(full);
    }
  }
  walk(resolve(CORE_DIR, "src"));

  for (const path of inputs) {
    try {
      if (statSync(path).mtimeMs > wasmMtime) return true;
    } catch {
      return true;
    }
  }
  return false;
}

if (!postprocessWasm && reuseWasm && existsSync(WASM_OUT)) {
  console.log(
    `[build-wasm] KITESURF_REUSE_WASM=1 and ${WASM_OUT} present — reusing pre-staged pkg/`,
  );
  process.exit(0);
}

if (!postprocessWasm) {
  // Materialise first so Cargo patch paths exist even when the mtime check skips wasm.
  const vendorPaths = getPatchedVendorCrates();
  console.log("[build-wasm] vendor patches materialised: " + Object.keys(vendorPaths).join(", "));

  if (!shouldRebuild()) {
    console.log("[build-wasm] up to date (use --force to rebuild)");
    process.exit(0);
  }

  if (inCI) {
    console.log("[build-wasm] CI=1 detected, forcing full rebuild");
  }
}

const wasmBindgen = postprocessWasm ? resolve(process.env.WASM_BINDGEN_BIN) : getWasmBindgen();
console.log(`[build-wasm] using wasm-bindgen ${WASM_BINDGEN_VERSION} at ${wasmBindgen}`);

// packages/core/Cargo.toml declares both cdylib and rlib (for host tests),
// which causes `cargo build` to silently skip `[profile.release] lto = true`.
const cargoCmd = "cargo rustc --release --target wasm32-unknown-unknown --lib --crate-type cdylib";
if (!postprocessWasm) {
  console.log(`[build-wasm] ${cargoCmd}`);
  execSync(cargoCmd, {
    cwd: CORE_DIR,
    stdio: "inherit",
    env: { ...process.env, CARGO_TARGET_DIR: resolve(CORE_DIR, "target") },
  });
}

const cargoWasm =
  postprocessWasm ?? resolve(CORE_DIR, "target/wasm32-unknown-unknown/release/kitesurf_core.wasm");
if (!existsSync(cargoWasm)) {
  console.error(`[build-wasm] expected ${cargoWasm} after cargo rustc`);
  process.exit(1);
}
mkdirSync(PKG_DIR, { recursive: true });
// Preserve the package BUILD file that rules_js needs; the Bazel action supplies
// empty generated outputs.
if (!postprocessWasm) {
  for (const entry of existsSync(PKG_DIR) ? readdirSync(PKG_DIR) : []) {
    if (entry !== "BUILD.bazel") rmSync(resolve(PKG_DIR, entry), { recursive: true, force: true });
  }
}
console.log("[build-wasm] wasm-bindgen --target web --typescript");
execFileSync(
  wasmBindgen,
  [
    cargoWasm,
    "--out-dir",
    PKG_DIR,
    "--out-name",
    "kitesurf_core",
    "--target",
    "web",
    "--typescript",
  ],
  {
    cwd: CORE_DIR,
    stdio: "inherit",
  },
);

// This tracked manifest lets pnpm resolve core before the ignored wasm outputs exist.
const pkgJson = {
  name: "kitesurf-core",
  type: "module",
  description: "Wasm core for kitesurf: DOM data plane + Stylo + Blitz render.",
  version: "0.0.1",
  license: "Apache-2.0",
  files: ["kitesurf_core_bg.wasm", "kitesurf_core.js", "kitesurf_core.d.ts"],
  main: "kitesurf_core.js",
  types: "kitesurf_core.d.ts",
  sideEffects: ["./snippets/*"],
};
// Bazel uses the committed package manifest and checks it for drift.
if (!postprocessWasm) {
  console.log("[build-wasm] emit package.json");
  writeFileSync(resolve(PKG_DIR, "package.json"), JSON.stringify(pkgJson, null, 2) + "\n");
}

if (memprof) {
  console.log("[build-wasm] memprof: skipping wasm-opt post-pass");
} else {
  const WASM_OPT = postprocessWasm ? resolve(process.env.WASM_OPT_BIN) : getWasmOpt();
  if (postprocessWasm && !existsSync(WASM_OPT)) throw new Error(`no wasm-opt at ${WASM_OPT}`);
  if (WASM_OPT && existsSync(WASM_OPT)) {
    console.log("[build-wasm] wasm-opt -O3 " + WASM_OPT);
    const beforeBytes = statSync(WASM_OUT).size;
    // Keep optimizer features aligned with Cargo's wasm target flags.
    execFileSync(
      WASM_OPT,
      [
        "-O3",
        ...(keepNames ? ["-g"] : []),
        // Pack the data segments: drops alignment padding and dead gaps in `.rodata`.
        "--memory-packing",
        // Unlimited single-caller inlining merged cold helpers (`Realm::create`, `host_trap_get`,
        // `next_no_skip`) into hot Boa functions; 150 cut cold/parse CPU for +1.9 KB gzip-9.
        "--one-caller-inline-max-function-size=150",
        "--enable-simd",
        "--enable-bulk-memory",
        "--enable-nontrapping-float-to-int",
        "--enable-sign-ext",
        "--enable-multivalue",
        "--enable-tail-call",
        "--enable-extended-const",
        "--enable-reference-types",
        "--enable-exception-handling",
        WASM_OUT,
        "-o",
        `${WASM_OUT}.opt`,
      ],
      { cwd: CORE_DIR, stdio: "inherit" },
    );
    renameSync(`${WASM_OUT}.opt`, WASM_OUT);
    const afterBytes = statSync(WASM_OUT).size;
    const pct = (((beforeBytes - afterBytes) / beforeBytes) * 100).toFixed(1);
    console.log(`[build-wasm] wasm-opt: ${beforeBytes} → ${afterBytes} bytes (-${pct}%)`);
  } else {
    console.log(`[build-wasm] wasm-opt not found at ${WASM_OPT} — skipping post-pass`);
  }
  const hinted = addRunU32BranchHints(readFileSync(WASM_OUT), { strict: true });
  writeFileSync(WASM_OUT, hinted.wasm);
  console.log(
    `[build-wasm] branch-hints: run_u32 (#${hinted.funcIndex}) ${hinted.hintCount} hints (+${hinted.addedBytes} B)`,
  );
}

if (memprof) {
  const rewriterBin = process.env.MEMPROF_REWRITER_BIN;
  if (!rewriterBin) throw new Error("--memprof requires MEMPROF_REWRITER_BIN");
  const rewriter = resolve(rewriterBin);
  if (!existsSync(rewriter)) throw new Error(`memprof-rewriter not found at ${rewriter}`);
  console.log("[build-wasm] memprof: instrumenting wasm");
  const instrumented = `${WASM_OUT}.memprof`;
  execFileSync(rewriter, [WASM_OUT, instrumented], { stdio: "inherit" });
  renameSync(instrumented, WASM_OUT);
  renameSync(`${instrumented}.memprof.json`, `${WASM_OUT}.memprof.json`);
  console.log("[build-wasm] memprof: wrote instrumented wasm + manifest");
}

console.log("[build-wasm] post-pass: hide fetchResource bridge");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// HIDDEN-BRIDGE-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const BRIDGE_PREAMBLE =
      "// HIDDEN-BRIDGE-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "// Module-private capture of the JS-side fetchResource bridge.\n" +
      "// Set exactly once by the bootstrap path via\n" +
      "// __setBridgeFetchResource(fn) before initSync(wasm). After\n" +
      "// that the wasm-bindgen imports object calls through this\n" +
      "// binding instead of via globalThis, which means page JS has\n" +
      "// no reachable handle to override or call it.\n" +
      "let __bridgeFetchResource = null;\n" +
      "export function __setBridgeFetchResource(fn) {\n" +
      '  if (typeof fn !== "function") {\n' +
      "    throw new TypeError(\n" +
      '      "__setBridgeFetchResource: fn must be a function",\n' +
      "    );\n" +
      "  }\n" +
      "  __bridgeFetchResource = fn;\n" +
      "}\n";
    const LEGACY_CALL = "globalThis.__ks_state.fetchResource(";
    if (!original.includes(LEGACY_CALL)) {
      console.error(
        "[build-wasm] FATAL: expected " +
          JSON.stringify(LEGACY_CALL) +
          " in glue but didn't find it. wasm-bindgen codegen shape " +
          "may have changed; revisit the post-pass.",
      );
      process.exit(1);
    }
    const replaced = original.replace(
      LEGACY_CALL,
      "(__bridgeFetchResource ? __bridgeFetchResource : (() => {}))( ",
    );
    if (replaced === original) {
      console.error(
        "[build-wasm] FATAL: bridge replacement failed (string.replace " +
          "returned identical content)",
      );
      process.exit(1);
    }
    writeFileSync(gluePath, BRIDGE_PREAMBLE + replaced);
    console.log("[build-wasm]   rewrote " + LEGACY_CALL + " → closure");
  }

  const dtsPath = resolve(PKG_DIR, "kitesurf_core.d.ts");
  const dtsOriginal = readFileSync(dtsPath, "utf8");
  if (!dtsOriginal.includes("__setBridgeFetchResource")) {
    const appendix =
      "\n// HIDDEN-BRIDGE-MARKER-v1 — appended by build-wasm.mjs.\n" +
      "// Bootstrap path calls this once, before initSync(wasm), with\n" +
      "// the JS-side implementation of the wasm → JS fetchResource\n" +
      "// bridge. See packages/core/src/resources/net.rs + the rationale in\n" +
      "// the post-pass block in scripts/build-wasm.mjs.\n" +
      "export declare function __setBridgeFetchResource(\n" +
      "  fn: (request_id: number, url: string, kind: string) => void,\n" +
      "): void;\n";
    writeFileSync(dtsPath, dtsOriginal + appendix);
  }
}

// Every trap (stack overflow, OOM, unreachable) poisons the module on this one glue path, including
// async tasks. Hand the trap to PageScript there, so it can end the page instead of hanging.
console.log("[build-wasm] post-pass: terminated hook");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// TERMINATED-HOOK-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const FLAG_STORE = "getInt32ArrayMemory0()[__wbg_terminated_addr] = 1;";
    const at = original.indexOf(FLAG_STORE);
    const preamble =
      "// TERMINATED-HOOK-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "let __ksOnTerminated = null;\n" +
      "let __ksTrapped = false;\n" +
      "export function __setOnTerminated(fn) {\n" +
      "  __ksOnTerminated = fn;\n" +
      "}\n";
    if (memprof && !original.includes("function __wbg_handle_catch(")) {
      // panic=abort has no terminate path; preserve the setter expected by PageScript.
      writeFileSync(gluePath, preamble + original);
      console.log("[build-wasm]   memprof: no terminate path to hook (panic=abort)");
    } else if (
      at < 0 ||
      original.indexOf(FLAG_STORE, at + 1) >= 0 ||
      !original.includes("function __wbg_handle_catch(e) {")
    ) {
      console.error(
        "[build-wasm] FATAL: expected one " +
          JSON.stringify(FLAG_STORE) +
          " in __wbg_handle_catch; wasm-bindgen's terminate path changed, revisit the post-pass.",
      );
      process.exit(1);
    } else {
      const hook =
        " __ksTrapped = true; try { if (__ksOnTerminated) __ksOnTerminated(e); } catch (_) {}";
      const end = at + FLAG_STORE.length;
      writeFileSync(gluePath, preamble + original.slice(0, end) + hook + original.slice(end));
      console.log("[build-wasm]   hooked __wbg_handle_catch");
    }
  }
}

// passArray8ToWasm0 copies caller bytes into wasm memory through the cached Uint8Array view's
// `set` and constructs that view from the global constructor. Both are ordinary property
// lookups, so a page that replaced them would receive the bytes — including selector text from
// a sheet it cannot read. Capture the natives at module load and copy through them.
console.log("[build-wasm] post-pass: capture typed-array copy intrinsics");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// TYPED-COPY-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const preamble =
      "// TYPED-COPY-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "// Module-private captures: page JS must not be able to observe the bytes copied into\n" +
      "// wasm memory, nor supply the view they are copied through.\n" +
      "const __ksReflectApply = Reflect.apply;\n" +
      "const __ksUint8Array = Uint8Array;\n" +
      "const __ksUint32Array = Uint32Array;\n" +
      "const __ksUint8ArraySet = Uint8Array.prototype.set;\n";
    const VIEW = "cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);";
    const COPY = "getUint8ArrayMemory0().set(arg, ptr / 1);";
    const U32_VIEW = "cachedUint32ArrayMemory0 = new Uint32Array(wasm.memory.buffer);";
    if (
      !original.includes(VIEW) ||
      original.indexOf(VIEW) !== original.lastIndexOf(VIEW) ||
      !original.includes(COPY) ||
      original.indexOf(COPY) !== original.lastIndexOf(COPY) ||
      !original.includes(U32_VIEW) ||
      original.indexOf(U32_VIEW) !== original.lastIndexOf(U32_VIEW)
    ) {
      console.error(
        "[build-wasm] FATAL: expected one " +
          JSON.stringify(VIEW) +
          ", one " +
          JSON.stringify(COPY) +
          " and one " +
          JSON.stringify(U32_VIEW) +
          "; wasm-bindgen's typed-array copy path changed, revisit the post-pass.",
      );
      process.exit(1);
    }
    const replaced = original
      .replace(VIEW, "cachedUint8ArrayMemory0 = new __ksUint8Array(wasm.memory.buffer);")
      .replace(COPY, "__ksReflectApply(__ksUint8ArraySet, getUint8ArrayMemory0(), [arg, ptr / 1]);")
      .replace(U32_VIEW, "cachedUint32ArrayMemory0 = new __ksUint32Array(wasm.memory.buffer);");
    writeFileSync(gluePath, preamble + replaced);
    console.log("[build-wasm]   captured Uint8Array + set for passArray8ToWasm0 and Uint32Array");
  }
}

// The futures executor queues its run loop once and waits for that microtask. A page polyfill
// of queueMicrotask that never runs it would leave every wasm future unpolled for good.
console.log("[build-wasm] post-pass: capture queueMicrotask for the futures executor");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// QUEUE-MICROTASK-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const preamble =
      "// QUEUE-MICROTASK-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "// Captured before page JS runs, so the executor never queues through a page polyfill.\n" +
      'const __ksQueueMicrotask = typeof queueMicrotask === "function"' +
      " ? queueMicrotask.bind(globalThis) : null;\n";
    const CALL = /(__wbg_queueMicrotask_[0-9a-f]+: function\(arg0\) \{\s*)queueMicrotask\(arg0\);/g;
    const calls = original.match(CALL) ?? [];
    if (calls.length !== 1) {
      console.error(
        "[build-wasm] FATAL: expected one queueMicrotask(arg0) import, found " +
          calls.length +
          "; wasm-bindgen's futures queue changed, revisit the post-pass.",
      );
      process.exit(1);
    }
    const replaced = original.replace(CALL, "$1(__ksQueueMicrotask ?? queueMicrotask)(arg0);");
    writeFileSync(gluePath, preamble + replaced);
    console.log("[build-wasm]   captured queueMicrotask for the futures executor");
  }
}

console.log("[build-wasm] post-pass: fast-path short ascii getStringFromWasm0");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  const rewritten = rewriteGetStringFromWasm(original);
  if (rewritten === original) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    writeFileSync(gluePath, rewritten);
    console.log("[build-wasm]   rewrote getStringFromWasm0 short ascii decode");
  }
}

console.log("[build-wasm] post-pass: fast-path passStringToWasm0");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  const rewritten = rewritePassStringToWasm(original);
  if (rewritten === original) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    writeFileSync(gluePath, rewritten);
    console.log("[build-wasm]   rewrote passStringToWasm0 string encoding");
  }
}

console.log("[build-wasm] post-pass: capture array, DataView, and import helpers");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  const rewritten = rewriteArrayGlue(original);
  if (rewritten !== original) writeFileSync(gluePath, rewritten);
  console.log(
    rewritten === original
      ? "[build-wasm]   marker present; skipping"
      : "[build-wasm]   rewrote array views, copies, DataView, and imports",
  );
}
// REFLECT-INTRINSICS-PASS-BEGIN
console.log("[build-wasm] post-pass: capture Reflect intrinsics in imports");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// REFLECT-INTRINSICS-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const start = original.indexOf("function __wbg_get_imports() {");
    const end = original.indexOf("\nasync function __wbg_load(", start);
    if (start < 0 || end < 0) {
      console.error(
        "[build-wasm] FATAL: expected __wbg_get_imports in glue; " +
          "wasm-bindgen codegen shape may have changed, revisit the post-pass.",
      );
      process.exit(1);
    }
    const replacements = new Map([
      ["apply", "__ksCapturedApply"],
      ["construct", "__ksReflectConstruct"],
      ["defineProperty", "__ksReflectDefine"],
      ["deleteProperty", "__ksReflectDelete"],
      ["get", "__ksReflectGet"],
      ["getOwnPropertyDescriptor", "__ksReflectGopd"],
      ["getPrototypeOf", "__ksReflectGetProto"],
      ["has", "__ksReflectHas"],
      ["isExtensible", "__ksReflectIsExtensible"],
      ["ownKeys", "__ksReflectOwnKeys"],
      ["preventExtensions", "__ksReflectPreventExtensions"],
      ["set", "__ksReflectSet"],
      ["setPrototypeOf", "__ksReflectSetProto"],
    ]);
    const body = original.slice(start, end);
    const rewritten = body.replace(/\bReflect\.([A-Za-z]+)\(/g, (match, name) => {
      const target = replacements.get(name);
      if (!target) {
        console.error(
          `[build-wasm] FATAL: uncaptured ${match} in wasm-bindgen imports; ` +
            "add its captured intrinsic before the post-pass.",
        );
        process.exit(1);
      }
      return `${target}(`;
    });
    if (!rewritten.includes("__ksReflectConstruct(")) {
      console.error(
        "[build-wasm] FATAL: expected Reflect.construct in wasm-bindgen imports; " +
          "revisit the post-pass.",
      );
      process.exit(1);
    }
    const out = original.slice(0, start) + rewritten + original.slice(end);
    const captures = [...replacements].map(
      ([name, target]) => `const ${target} = Reflect.${name};\n`,
    );
    writeFileSync(
      gluePath,
      "// REFLECT-INTRINSICS-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
        "// Captured before page JS runs, so a page cannot replace what the bridge calls.\n" +
        captures.join("") +
        BRIDGE_GLUE +
        out,
    );
    console.log("[build-wasm]   rewrote Reflect intrinsics in wasm-bindgen imports");
  }
}
// REFLECT-INTRINSICS-PASS-END

// V8 marks the error of its own stack overflow so that no wasm frame can catch it, and it would
// unwind Rust without running a destructor. Each import throws a new error in its place, unless
// wasm itself overflowed, which has already ended the page.
console.log("[build-wasm] post-pass: let wasm catch a stack overflow in JavaScript");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  if (original.includes("// CATCHABLE-OVERFLOW-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else {
    const preamble =
      "// CATCHABLE-OVERFLOW-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "const __ksRangeError = RangeError;\n" +
      "function __ksCatchable(e) {\n" +
      "  if (__ksTrapped || !(e instanceof __ksRangeError)) return e;\n" +
      '  const overflow = "Maximum call stack size exceeded";\n' +
      "  return e.message === overflow ? new __ksRangeError(overflow) : e;\n" +
      "}\n";
    let imports = 0;
    const replaced = original.replace(
      /^( {8}__wbg_\w+: function\([^)]*\) \{\n)([\s\S]*?)^ {8}\},$/gm,
      (_, head, body) => {
        imports += 1;
        return `${head}            try {\n${body}            } catch (e) { throw __ksCatchable(e); }\n        },`;
      },
    );
    if (imports === 0) {
      console.error("[build-wasm] FATAL: found no import in the glue; revisit the post-pass.");
      process.exit(1);
    }
    writeFileSync(gluePath, preamble + replaced);
    console.log(`[build-wasm]   wrapped ${imports} imports`);
  }
}

// The imports call built-ins by their global names, and the page owns those: a page that replaces
// `Array.isArray` made an import throw, which unwinds Rust without its destructors. Date stays as
// it is, because page-script itself installs the clock of an emulated page there.
console.log("[build-wasm] post-pass: capture the built-ins that imports call");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  const START = "    const import0 = {";
  const at = original.indexOf(START);
  if (original.includes("// CAPTURED-BUILTINS-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else if (at < 0 || original.indexOf(START, at + 1) >= 0) {
    console.error("[build-wasm] FATAL: expected one import object; revisit the post-pass.");
    process.exit(1);
  } else {
    const NAMES =
      "Array|ArrayBuffer|BigInt|JSON|Map|Object|Promise|Proxy|Reflect|RegExp|String|Symbol|" +
      "Uint8Array|WeakMap|WeakRef|(?:Aggregate|Eval|Range|Reference|Syntax|Type|URI)?Error";
    const captured = new Map();
    const capture = (name, value) => {
      captured.set(name, value);
      return name;
    };
    const replaced = original
      .replace(
        new RegExp(`(?<![\\w.$])(${NAMES})\\.(\\w+)\\(`, "g"),
        (_, owner, method) =>
          `${capture(`__ksCaptured_${owner}_${method}`, `${owner}.${method}.bind(${owner})`)}(`,
      )
      .replace(
        new RegExp(`(new |instanceof |= )(${NAMES})(?![\\w.])`, "g"),
        (_, before, owner) => before + capture(`__ksCaptured_${owner}`, owner),
      )
      .replace(
        /(?<![\w.$])arg0\.push\(/g,
        () =>
          `${capture("__ksCaptured_push", "Function.prototype.call.bind(Array.prototype.push)")}(arg0, `,
      );
    if (!captured.has("__ksCaptured_Array_isArray")) {
      console.error("[build-wasm] FATAL: found no Array.isArray import; revisit the post-pass.");
      process.exit(1);
    }
    const preamble =
      "// CAPTURED-BUILTINS-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      [...captured].map(([name, value]) => `const ${name} = ${value};\n`).join("");
    writeFileSync(gluePath, preamble + replaced);
    console.log(`[build-wasm]   captured ${captured.size} built-ins`);
  }
}

// Capture TextDecoder/TextEncoder originals; page JS shares their prototypes.
console.log("[build-wasm] post-pass: lock TextDecoder and TextEncoder instances");
{
  const gluePath = resolve(PKG_DIR, "kitesurf_core.js");
  const original = readFileSync(gluePath, "utf8");
  const hasDecoder = /new TextDecoder\(/.test(original);
  const hasEncoder = /new TextEncoder\(/.test(original);
  const lockedByStringPasses =
    original.includes("// GET-STRING-FAST-MARKER-v1") &&
    original.includes("// PASS-STRING-FAST-MARKER-v1");
  if (original.includes("// TEXT-CODEC-MARKER-v1")) {
    console.log("[build-wasm]   marker present; skipping");
  } else if (!hasDecoder && !hasEncoder && lockedByStringPasses) {
    console.log("[build-wasm]   codecs already locked by the string passes; skipping");
  } else if (!lockedByStringPasses && (!hasDecoder || !hasEncoder)) {
    console.error("[build-wasm] FATAL: no TextDecoder/TextEncoder creation in glue");
    process.exit(1);
  } else {
    const replaced = original
      .replace(/new TextDecoder\(/g, "__ksNewDecoder(")
      .replace(/new TextEncoder\(/g, "__ksNewEncoder(");
    const preamble =
      "// TEXT-CODEC-MARKER-v1 — see scripts/build-wasm.mjs post-pass\n" +
      "const __ksCodecApply = Reflect.apply, __ksCodecDefine = Object.defineProperty;\n" +
      "const __ksDecoder = TextDecoder, __ksDecoderDecode = TextDecoder.prototype.decode;\n" +
      "const __ksEncoder = TextEncoder, __ksEncoderEncode = TextEncoder.prototype.encode;\n" +
      "const __ksEncoderEncodeInto = TextEncoder.prototype.encodeInto;\n" +
      "function __ksLock(target, name, method) {\n" +
      "  __ksCodecDefine(target, name, {\n" +
      "    value: (...args) => __ksCodecApply(method, target, args),\n" +
      "  });\n" +
      "}\n" +
      "function __ksNewDecoder(...args) {\n" +
      "  const decoder = new __ksDecoder(...args);\n" +
      '  __ksLock(decoder, "decode", __ksDecoderDecode);\n' +
      "  return decoder;\n" +
      "}\n" +
      "function __ksNewEncoder() {\n" +
      "  const encoder = new __ksEncoder();\n" +
      '  __ksLock(encoder, "encode", __ksEncoderEncode);\n' +
      '  if (__ksEncoderEncodeInto) __ksLock(encoder, "encodeInto", __ksEncoderEncodeInto);\n' +
      "  return encoder;\n" +
      "}\n";
    writeFileSync(gluePath, preamble + replaced);
  }
}

console.log("[build-wasm] minify kitesurf_core.js → kitesurf_core.glue.js");
const glue = readFileSync(resolve(PKG_DIR, "kitesurf_core.js"), "utf8");
// The page isolate loads this copy beside the page's own scripts.
const glueOut = OWN_COLLECTIONS + minifyBundle(glue);
assertNoUncapturedBuiltins(glueOut, "kitesurf_core.glue.js");
writeFileSync(resolve(PKG_DIR, "kitesurf_core.glue.js"), glueOut);

console.log("[build-wasm] emit kitesurf_core.glue.d.ts");
const glueDts = `// Companion declaration for kitesurf_core.glue.js (minified copy of
// the wasm-bindgen JS glue). The Wrangler "Text" rule on **/*.glue.js
// makes the import yield the file's contents as a string, which we
// embed in the eval sandbox's module bundle.
//
// Regenerated by scripts/build-wasm.mjs — don't hand-edit.
declare const value: string;
export default value;
`;
writeFileSync(resolve(PKG_DIR, "kitesurf_core.glue.d.ts"), glueDts);

console.log("[build-wasm] done");

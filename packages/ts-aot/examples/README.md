# `ts-aot` Full-Stack Examples

Three runnable examples covering the full `Rolldown/Vite + tsrs + ts-aot-ir + Gale + WasmGC` stack.

## Prerequisites (once)

Build the compiler CLIs with Bazelflare (or pass `TS_AOT_CLI` / `TS_AOT_WASMGC_CLI`):

```bash
bazel build //packages/ts-aot:ts_aot_cli //packages/ts-aot-wasmgc:ts_aot_wasmgc_cli
```

## Example 01 — Multi-File Dual-Bundle Web App (Chrome + Kitesurf)

Compiles `01-dual-bundle-app/src/{vec,sieve,hash,main}.ts` into `dist/`:
- `dist/index.html` stamped with `<script src="./assets/app.js" data-ks-wasm="./assets/app.gale.wasm" data-ks-abi="1" data-ks-wasmgc="./assets/app.gc.wasm">`
- `dist/assets/app.js` — universal browser JS
- `dist/assets/app.gale.wasm` — self-contained Kitesurf Visit-0 Wasm (`ks.abi = 1` + `ks.meta`)
- `dist/assets/app.gc.wasm` — browser-universal WasmGC + `wasm:js-string` Wasm
- `dist/aot-report.json` — soundness & downgrade diagnostics

### Run in Chrome (zero local Rust compile via Bazelflare)

```bash
bazel build --config=bazelflare //packages/ts-aot:example01_dist
node packages/ts-aot/examples/01-dual-bundle-app/serve.mjs
# Open http://127.0.0.1:4173/ in Chrome 130+
```

Chrome ignores `data-ks-wasm`, runs `app.js`, fetches `assets/app.gc.wasm` via `WebAssembly.compile(bytes, { builtins: ["js-string"] })`, and renders a live JS vs WasmGC parity & timing dashboard.

### Run Headless Across All 5 Runtimes

```bash
node packages/ts-aot/examples/01-dual-bundle-app/run.mjs
```

Verifies 100% bit-exact parity across V8 JS, V8 WasmGC (`.gc.wasm`), Kitesurf Visit-0 Gale (`.gale.wasm`), Kitesurf Wind Interpreter, and ABI-mismatch silent fallback (`ks.abi = 99` -> `app.js`).

## Example 02 — Phase 4 Agent Optimization Loop

Compiles `02-agent-optimize-loop/src/pipeline.ts` (which has intentional `OPEN_OBJECT_SHAPE`, `UNSAFE_CAST`, and `UNCHECKED_ARRAY_INDEX` downgrades), reads `aot-report.json`, applies safe rewrites, and verifies 100% V8 + Visit-0 Gale parity:

```bash
node packages/ts-aot/examples/02-agent-optimize-loop/run.mjs
```

## Example 03 — Drop-In Rolldown / Vite / Vite+ Configs

See `03-real-rolldown-vite/rolldown.config.mjs` and `03-real-rolldown-vite/vite.config.mjs` for the 5-line drop-in plugin wiring.

## Example 04 — Interactive Mandelbrot Explorer (Side-by-Side JS vs WasmGC Web Workers)

Interactive fractal explorer running **two parallel Web Workers** side by side in Chrome — left canvas running `assets/mandelbrot.js` (V8 JS), right canvas running `assets/mandelbrot.gc.wasm` (Typed TS AOT WasmGC) — with synchronized pan, wheel/click zoom, 5 fractal presets, Auto-Dive mode, Fresh Cold-Worker Race, and live 100% pixel-parity hash verification:

```bash
bazel build --config=bazelflare //packages/ts-aot:mandelbrot_dist
node packages/ts-aot/examples/04-mandelbrot-explorer/serve.mjs
# Open http://127.0.0.1:4174/ in Chrome 130+
```

## Bazel Test

```bash
bazel test --config=bazelflare //packages/ts-aot:examples_test
```

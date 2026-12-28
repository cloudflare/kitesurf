// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds Example 04 (Mandelbrot Explorer) into `dist/`, emitting `assets/mandelbrot.js`,
// `assets/mandelbrot.gale.wasm`, `assets/mandelbrot.gc.wasm`, `aot-report.json`, stamped
// `index.html`, and both side-by-side Web Workers (`worker-js.js`, `worker-wasmgc.js`).

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { buildDualBundleApp, resolveTools } from "../_shared/full-stack.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));

export function buildExample04(outDir = path.join(HERE, "dist"), tools = resolveTools()) {
  const res = buildDualBundleApp({
    entryTsPath: path.join(HERE, "src/mandelbrot.ts"),
    htmlPath: path.join(HERE, "index.html"),
    chunkFileName: "assets/mandelbrot.js",
    outDir,
    tools,
  });
  for (const worker of ["worker-js.js", "worker-wasmgc.js"]) {
    fs.copyFileSync(path.join(HERE, worker), path.join(outDir, worker));
  }
  return res;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const outIdx = process.argv.indexOf("--out");
  const outDir = outIdx !== -1 ? path.resolve(process.argv[outIdx + 1]) : path.join(HERE, "dist");
  const res = buildExample04(outDir);
  console.log(`Built Example 04 (Mandelbrot Explorer) into ${res.outDir}`);
  for (const [name, content] of res.emitted) {
    const size = typeof content === "string" ? Buffer.byteLength(content) : content.byteLength;
    console.log(`  - ${name}: ${size} bytes`);
  }
}

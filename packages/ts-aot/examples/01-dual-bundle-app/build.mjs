// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds Example 01 into `dist/` (universal `app.js`, Kitesurf `app.gale.wasm`,
// Chrome/V8 `app.gc.wasm`, `aot-report.json`, and stamped `index.html`).

import path from "node:path";
import { fileURLToPath } from "node:url";

import { buildDualBundleApp, resolveTools } from "../_shared/full-stack.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));

export function buildExample01(outDir = path.join(HERE, "dist"), tools = resolveTools()) {
  return buildDualBundleApp({
    entryTsPath: path.join(HERE, "src/main.ts"),
    htmlPath: path.join(HERE, "index.html"),
    outDir,
    tools,
  });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const outIdx = process.argv.indexOf("--out");
  const outDir = outIdx !== -1 ? path.resolve(process.argv[outIdx + 1]) : path.join(HERE, "dist");
  const res = buildExample01(outDir);
  console.log(`Built Example 01 into ${res.outDir}`);
  for (const [name, content] of res.emitted) {
    const size = typeof content === "string" ? Buffer.byteLength(content) : content.byteLength;
    console.log(`  - ${name}: ${size} bytes`);
  }
}

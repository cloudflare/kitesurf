// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { createRequire } from "node:module";
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { esbuildTwinGuard } from "../../../scripts/declaration-twin-guard.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const PKG_ROOT = resolve(__dirname, "..");
const SRC_ENTRY = resolve(PKG_ROOT, "ts/index.ts");
const OUT_FILE = process.argv[2]
  ? resolve(process.argv[2])
  : resolve(PKG_ROOT, "dist/wave_wind_worker.glue.js");
const TYPES_FILE = process.argv[3]
  ? resolve(process.argv[3])
  : resolve(PKG_ROOT, "dist/wave_wind_worker.glue.d.ts");

const requireFromPageScript = createRequire(resolve(PKG_ROOT, "../page-script/package.json"));
const { build } = requireFromPageScript("esbuild");

async function run() {
  await mkdir(dirname(OUT_FILE), { recursive: true });
  await mkdir(dirname(TYPES_FILE), { recursive: true });

  const result = await build({
    entryPoints: [SRC_ENTRY],
    outfile: OUT_FILE,
    bundle: true,
    format: "esm",
    platform: "neutral",
    target: "esnext",
    external: [
      "cloudflare:*",
      "node:*",
      "./wave_wind.wasm",
      "./gale_manifest.js",
      "./__ks_wasm_registry.js",
    ],
    minify: true,
    keepNames: false,
    sourcemap: false,
    logLevel: "warning",
    conditions: ["workerd", "worker", "browser"],
    resolveExtensions: [".ts", ".mjs", ".js", ".json"],
    plugins: [esbuildTwinGuard],
  });
  if (result.errors.length) {
    throw new Error(`esbuild reported ${result.errors.length} error(s); aborting`);
  }

  await writeFile(TYPES_FILE, "declare const value: string;\nexport default value;\n");
}

run().catch((err) => {
  console.error(err);
  process.exit(1);
});

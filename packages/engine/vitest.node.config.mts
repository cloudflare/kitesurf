// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

import { defineConfig } from "vitest/config";

import { PURE_NODE_TESTS } from "./vitest.node-tests.mts";

function textModule(code: string): { code: string; map: null } {
  return { code: `export default ${JSON.stringify(code)};`, map: null };
}

export default defineConfig({
  plugins: [
    {
      name: "node-text-modules",
      enforce: "pre",
      resolveId(source: string, importer: string | undefined) {
        if (!source.endsWith(".css") && !source.endsWith(".dat")) return;
        if (!source.startsWith(".")) return `\0node-text:${source}`;
        if (importer === undefined) return `\0node-text:${source}`;
        return `\0node-text:${resolve(dirname(importer), source)}`;
      },
      load(id: string) {
        if (!id.startsWith("\0node-text:")) return;
        const file = id.slice("\0node-text:".length);
        const text = readFileSync(file, "utf8");
        return textModule(text).code;
      },
      transform(code: string, id: string) {
        if (id.endsWith(".html")) return textModule(code);
        return;
      },
    },
    {
      name: "node-wasm-and-glue-modules",
      enforce: "pre",
      resolveId(source: string) {
        if (source.endsWith(".wasm")) return `\0node-wasm:${source}`;
        return;
      },
      load(id: string) {
        if (id.startsWith("\0node-wasm:")) return "export default {};";
        return;
      },
      transform(code: string, id: string) {
        if (id.endsWith(".glue.js")) return textModule(code);
        return;
      },
    },
  ],
  test: {
    environment: "node",
    include: PURE_NODE_TESTS,
  },
});

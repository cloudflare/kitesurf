// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-in Rolldown configuration using `rolldown-plugin-ts-aot`.
// Emits `dist/app.js`, `dist/app.gale.wasm`, `dist/app.gc.wasm`, and `dist/aot-report.json`.

import { tsAotPlugin } from "../../plugin/index.mjs";

export default {
  input: "src/app.ts",
  output: {
    dir: "dist",
    format: "esm",
  },
  plugins: [
    tsAotPlugin({
      report: true,
      useHints: true,
    }),
  ],
};

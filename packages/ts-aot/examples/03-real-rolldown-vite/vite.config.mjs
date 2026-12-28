// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-in Vite / Vite+ configuration using `rolldown-plugin-ts-aot`.
// Stamps `<script type="module" src="..." data-ks-wasm="..." data-ks-abi="1" data-ks-wasmgc="...">`
// automatically via Vite's `transformIndexHtml` hook.

import { tsAotPlugin } from "../../plugin/index.mjs";

export default {
  plugins: [
    tsAotPlugin({
      report: true,
      useHints: true,
    }),
  ],
};

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

// Pure-Node tests run under vitest.node.config.mts; exclude them from the workerd pool.
const PURE_NODE_TESTS = [
  "test/attribution-tail.test.ts",
  "test/carrier-spans.test.ts",
  "test/cookie-jar-registry.test.ts",
  "test/cookies.test.ts",
  "test/diag-spans.test.ts",
  "test/dispatch-env.test.ts",
  "test/document-kind.test.ts",
  "test/dom-frontend.test.ts",
  "test/engine-error-channel.test.ts",
  "test/engine-errors.test.ts",
  "test/external-outbound.test.ts",
  "test/fetch-metadata.test.ts",
  "test/fetch-shim-redirect-body.test.ts",
  "test/fetch-slots.test.ts",
  "test/font-profile.test.ts",
  "test/frame-ancestry.test.ts",
  "test/frame-domain-and-registry.test.ts",
  "test/frame-info.test.ts",
  "test/host-clock.test.ts",
  "test/host-session-options.test.ts",
  "test/image-dims.test.ts",
  "test/initial-layout.test.ts",
  "test/inspector.test.ts",
  "test/isolate-id.test.ts",
  "test/landing.test.ts",
  "test/learned-scripts.test.ts",
  "test/linear-regex.test.ts",
  "test/local-storage.test.ts",
  "test/native-functions-walk.test.ts",
  "test/network-events-body-budget.test.ts",
  "test/next-route-chunks.test.ts",
  "test/page-script-generation.test.ts",
  "test/page-script-rpc-session.test.ts",
  "test/page-script-script-policy.test.ts",
  "test/page-session.test.ts",
  "test/page-task-yield.test.ts",
  "test/prefetch-wasm.test.ts",
  "test/private-network.test.ts",
  "test/rbi-heartbeat.test.ts",
  "test/rbi-idle.test.ts",
  "test/rbi-pacing.test.ts",
  "test/rbi-resource-batch.test.ts",
  "test/read-capped.test.ts",
  "test/redirect-walk.test.ts",
  "test/request-blocker.test.ts",
  "test/resource-fetch-custody.test.ts",
  "test/resource-store.test.ts",
  "test/script-bundle.test.ts",
  "test/script-redirect-policy.test.ts",
  "test/source-doctype.test.ts",
  "test/source-fonts.test.ts",
  "test/storage-state.test.ts",
  "test/style-cache.test.ts",
  "test/text-store.test.ts",
  "test/tty-nav-params.test.ts",
  "test/utf8-chunks.test.ts",
  "test/web-bot-auth.test.ts",
  "test/web-storage.test.ts",
  "test/wheel-queue.test.ts",
  "test/worker-budget.test.ts",
];

export default defineConfig({
  plugins: [
    {
      name: "wrangler-text-modules",
      enforce: "pre",
      transform(code: string, id: string) {
        if (id.endsWith(".html")) {
          return {
            code: `export default ${JSON.stringify(code)};`,
            map: null,
          };
        }
      },
    },
    {
      name: "wrangler-wasm-and-glue-modules",
      enforce: "pre",
      load(id: string) {
        if (id.endsWith(".wasm")) return "export default {};";
      },
      transform(code: string, id: string) {
        if (id.endsWith(".glue.js") || id.endsWith(".dat")) {
          return { code: `export default ${JSON.stringify(code)};`, map: null };
        }
      },
    },
    cloudflareTest({
      miniflare: {
        compatibilityDate: "2026-09-11",
        modulesRules: [{ type: "Text", include: ["*.css", "**/*.css", "**/*.dat"] }],
        workerLoaders: { LOADER: {} },
      },
    }),
  ],
  test: {
    include: ["test/*.test.ts"],
    exclude: PURE_NODE_TESTS,
    // `vitest --typecheck.only` reports these by name; //packages/engine:types is their CI gate.
    typecheck: { include: ["test/*.test-d.ts"], tsconfig: "./tsconfig.json" },
  },
});

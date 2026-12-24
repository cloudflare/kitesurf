// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { readFileSync, readdirSync } from "node:fs";
import { basename, dirname, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { compileModuleRules, testRegExps } from "miniflare";
import { unstable_getMiniflareWorkerOptions } from "wrangler";
import { defineConfig } from "vitest/config";

import { WBA_TEST_PRIVATE_JWK, WBA_TEST_SIGNATURE_AGENT } from "./test/e2e/wba-test-key.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const ENGINE_DIST = resolve(HERE, process.env.KS_E2E_ENGINE_DIST ?? "test/e2e/.engine-dist");
const FIXTURES_DIST = resolve(HERE, process.env.KS_E2E_FIXTURES_DIST ?? "test/e2e/.fixtures-dist");

type ModuleRule = Parameters<typeof compileModuleRules>[0][number];
type WranglerWorkerOptions = ReturnType<typeof unstable_getMiniflareWorkerOptions>["workerOptions"];

function distModules(root: string, entry: string, rules: ModuleRule[]) {
  const compiled = compileModuleRules(rules);
  const modules = [{ type: "ESModule", path: resolve(root, entry) }];
  const walk = (dir: string) => {
    for (const e of readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name),
    )) {
      const full = resolve(dir, e.name);
      if (e.isDirectory()) {
        walk(full);
        continue;
      }
      const name = relative(root, full).replaceAll("\\", "/");
      if (name === entry) continue;
      const rule = compiled.find((r) => testRegExps(r.include, name));
      if (rule) modules.push({ type: rule.type, path: full });
    }
  };
  walk(root);
  return modules;
}

const otlpCaptureWorker = {
  name: "kitesurf-otlp-capture",
  modules: true,
  modulesRoot: resolve(HERE, "test/e2e"),
  scriptPath: resolve(HERE, "test/e2e/otlp-capture-worker.mjs"),
  compatibilityDate: "2026-09-11",
};

const CORE_PKG = resolve(HERE, "../core/pkg");
const coreWasmWorker = {
  name: "kitesurf-core-wasm",
  modulesRoot: resolve(HERE, ".."),
  modules: [
    { type: "ESModule", path: resolve(HERE, "test/e2e/core-wasm-worker.mjs") },
    { type: "ESModule", path: resolve(CORE_PKG, "kitesurf_core.js") },
    { type: "CompiledWasm", path: resolve(CORE_PKG, "kitesurf_core_bg.wasm") },
  ],
  compatibilityDate: "2026-09-11",
};

const sceneHostWorker = {
  name: "kitesurf-scene-host",
  modulesRoot: HERE,
  modules: [
    { type: "ESModule", path: resolve(HERE, "test/e2e/scene-host-worker.mjs") },
    { type: "CompiledWasm", path: resolve(HERE, "public/rbi/scene_host.wasm") },
  ],
  compatibilityDate: "2026-09-11",
};

// Mirrors the rules in the fixtures worker's wrangler.jsonc: fixture
// bodies are real files under assets/, not literals in serve.ts.
const FIXTURES_RULES: ModuleRule[] = [
  {
    type: "Text",
    include: ["**/*.html", "**/*.css", "**/*.svg", "**/*.js", "**/*.mjs", "**/*.txt", "**/*.json"],
  },
  { type: "Data", include: ["**/*.woff2", "**/*.png", "**/*.wasm", "**/*.bin"] },
];

const fixturesWorker = {
  name: "kitesurf-fixtures",
  modulesRoot: FIXTURES_DIST,
  compatibilityDate: "2026-09-11",
  get modules() {
    return distModules(FIXTURES_DIST, "index.js", FIXTURES_RULES);
  },
};

// A single-file action names its test with KS_E2E_FILE; only boot workers whose
// binding names appear in it. A multi-file run, or an unreadable path, keeps all.
function onlyTestSourceText(only: string | undefined): string | null {
  if (only === undefined) return null;
  try {
    return readFileSync(resolve(HERE, only), "utf8");
  } catch {
    return null;
  }
}

export interface EngineE2EOptions {
  wranglerConfig: string;
  engineDist: string;
  dir?: string;
  include?: string[];
  exclude?: string[];
  workers?: object[];
  fixtureWorkers?: Array<{
    name: string;
    wranglerConfig: string;
    outdir: string;
    serviceBindings?: Record<string, unknown>;
  }>;
  bindings?: Record<string, string>;
  serviceBindings?: Record<string, unknown>;
  engineServiceBindings?: Record<string, unknown>;
  engineBindings?: Record<string, unknown>;
  engineDurableObjects?: WranglerWorkerOptions["durableObjects"];
  // More engine instances built from the same dist, for hosts whose tests
  // need an engine with another outbound or other bindings.
  extraEngines?: Array<{
    name: string;
    outboundService: string;
    bindings?: Record<string, unknown>;
  }>;
}

export function engineE2EConfig(opts: EngineE2EOptions): ReturnType<typeof defineConfig> {
  process.env.KS_E2E_WRANGLER_CONFIG = opts.wranglerConfig;
  process.env.KS_E2E_ENGINE_DIST = opts.engineDist;
  process.env.KS_E2E_FIXTURE_WORKER_BUILDS = JSON.stringify(
    (opts.fixtureWorkers ?? []).map(({ wranglerConfig, outdir }) => ({
      wranglerConfig,
      outdir,
    })),
  );
  const only = process.env.KS_E2E_FILE;
  const onlyTestSource = onlyTestSourceText(only);
  function needsBinding(name: string): boolean {
    if (onlyTestSource === null) return true;
    return onlyTestSource.includes(name);
  }
  const needsNoInspector = needsBinding("ENGINE_NO_INSPECTOR");
  const needsSameOriginInspector = needsBinding("ENGINE_SAME_ORIGIN_INSPECTOR");
  const needsNativeEval = needsBinding("ENGINE_NATIVE_EVAL");
  const needsCommandExtension = needsBinding("ENGINE_COMMAND_EXTENSION");
  const needsOtlpCapture = needsBinding("OTLP_CAPTURE");
  const needsCoreWasm = needsBinding("CORE_WASM");
  const needsSceneHost = needsBinding("SCENE_HOST_WASM");
  const { workerOptions } = unstable_getMiniflareWorkerOptions(opts.wranglerConfig);
  const wo = workerOptions as Record<string, unknown>;
  if (opts.engineDurableObjects) {
    const existing = wo.durableObjects;
    wo.durableObjects = {
      ...(typeof existing === "object" && existing !== null ? existing : {}),
      ...opts.engineDurableObjects,
    };
  }
  const engineServiceBindings: Record<string, unknown> = {
    ...(wo.serviceBindings as Record<string, unknown> | undefined),
    FIXTURES: "kitesurf-fixtures",
    ...opts.engineServiceBindings,
  };
  if (needsOtlpCapture) engineServiceBindings.OTLP_CAPTURE = "kitesurf-otlp-capture";
  wo.serviceBindings = engineServiceBindings;
  const engineBindings = {
    ...(wo.bindings as Record<string, unknown> | undefined),
    KITESURF_ENV: "local",
    // Route tests cover a configured hosted inspector on the main engine
    // and Chrome's bundled frontend on the no-inspector engine.
    KITESURF_INSPECTOR_BASE_URL: "https://example.com/devtools",
    WEB_BOT_AUTH_JWK: JSON.stringify(WBA_TEST_PRIVATE_JWK),
    WEB_BOT_AUTH_SIGNATURE_AGENT: WBA_TEST_SIGNATURE_AGENT,
    ...opts.engineBindings,
  };
  wo.bindings = engineBindings;
  const ENGINE_RULES: ModuleRule[] = [
    { type: "CompiledWasm", include: ["**/*.wasm"] },
    { type: "Text", include: ["**/*.glue.js", "*.css", "**/*.css", "**/*.dat"] },
    // Wrangler bundles *.bin as Data by default; wrapping engines ship such modules.
    { type: "Data", include: ["**/*.woff2", "**/*.bin"] },
  ];

  function engineWorkerOptions(
    name: string,
    outboundService: string,
    bindings: Record<string, unknown> = engineBindings,
    compatibilityFlags = wo.compatibilityFlags,
    entry?: string,
  ) {
    return {
      ...wo,
      compatibilityFlags,
      bindings,
      name,
      modulesRoot: opts.engineDist,
      script: undefined,
      modulesRules: undefined,
      get modules() {
        const dist = distModules(opts.engineDist, "index.js", ENGINE_RULES);
        if (entry === undefined) return dist;
        // An embedder's entry module, named as if it sat in the dist so that `./index.js` is the
        // engine; it loads first, as the worker's main module.
        const path = resolve(opts.engineDist, basename(entry));
        return [{ type: "ESModule", path, contents: readFileSync(entry, "utf8") }, ...dist];
      },
      outboundService,
    };
  }

  const engineWorker = engineWorkerOptions("kitesurf-engine", "kitesurf-engine");

  const fixtureWorkers: object[] = (opts.fixtureWorkers ?? []).map((fixtureWorker) => ({
    name: fixtureWorker.name,
    modulesRoot: fixtureWorker.outdir,
    compatibilityDate: "2026-09-11",
    ...(fixtureWorker.serviceBindings !== undefined
      ? { serviceBindings: fixtureWorker.serviceBindings }
      : {}),
    get modules() {
      return distModules(fixtureWorker.outdir, "index.js", FIXTURES_RULES);
    },
  }));

  // Keep modules lazy: global setup replaces the dist before the pool starts.
  // Spreading these options would snapshot the previous build's module paths.
  const extraEngineWorkers: object[] = [];
  if (needsNoInspector) {
    extraEngineWorkers.push(
      engineWorkerOptions("kitesurf-engine-no-inspector", "kitesurf-engine-no-inspector", {
        ...engineBindings,
        KITESURF_INSPECTOR_BASE_URL: "",
      }),
    );
  }
  // The same-origin frontend copy that the bundle_devtools build stages; the routes need no assets.
  if (needsSameOriginInspector) {
    extraEngineWorkers.push(
      engineWorkerOptions(
        "kitesurf-engine-same-origin-inspector",
        "kitesurf-engine-same-origin-inspector",
        { ...engineBindings, KITESURF_INSPECTOR_BASE_URL: "/inspector/inspector.html" },
      ),
    );
  }
  // Page isolates with native eval, which the engine may grant only with the experimental flag.
  if (needsNativeEval) {
    extraEngineWorkers.push(
      engineWorkerOptions(
        "kitesurf-engine-native-eval",
        "kitesurf-engine-native-eval",
        { ...engineBindings, KITESURF_NATIVE_EVAL: "1" },
        [...new Set([...((wo.compatibilityFlags as string[] | undefined) ?? []), "experimental"])],
      ),
    );
  }
  // The same dist under an embedder's host, whose command extension opens tabs on the asking
  // connection. A single-file action boots it only when that file uses the binding.
  if (needsCommandExtension) {
    extraEngineWorkers.push(
      engineWorkerOptions(
        "kitesurf-engine-command-extension",
        "kitesurf-engine-command-extension",
        engineBindings,
        wo.compatibilityFlags,
        resolve(HERE, "test/e2e/command-extension-engine.mjs"),
      ),
    );
  }
  for (const engine of opts.extraEngines ?? []) {
    extraEngineWorkers.push(
      engineWorkerOptions(engine.name, engine.outboundService, {
        ...engineBindings,
        ...engine.bindings,
      }),
    );
  }

  const serviceBindings: Record<string, unknown> = { ENGINE: "kitesurf-engine" };
  if (needsNoInspector) serviceBindings.ENGINE_NO_INSPECTOR = "kitesurf-engine-no-inspector";
  if (needsSameOriginInspector) {
    serviceBindings.ENGINE_SAME_ORIGIN_INSPECTOR = "kitesurf-engine-same-origin-inspector";
  }
  if (needsNativeEval) serviceBindings.ENGINE_NATIVE_EVAL = "kitesurf-engine-native-eval";
  if (needsCommandExtension) {
    serviceBindings.ENGINE_COMMAND_EXTENSION = "kitesurf-engine-command-extension";
  }
  if (opts.serviceBindings !== undefined) {
    for (const [name, binding] of Object.entries(opts.serviceBindings)) {
      serviceBindings[name] = binding;
    }
  }
  if (needsOtlpCapture) serviceBindings.OTLP_CAPTURE = "kitesurf-otlp-capture";
  if (needsCoreWasm) serviceBindings.CORE_WASM = "kitesurf-core-wasm";
  if (needsSceneHost) serviceBindings.SCENE_HOST_WASM = "kitesurf-scene-host";

  const workers: object[] = [
    engineWorker,
    ...extraEngineWorkers,
    fixturesWorker,
    ...(opts.workers ?? []),
    ...fixtureWorkers,
  ];
  if (needsOtlpCapture) workers.push(otlpCaptureWorker);
  if (needsCoreWasm) workers.push(coreWasmWorker);
  if (needsSceneHost) workers.push(sceneHostWorker);

  return defineConfig({
    plugins: [
      cloudflareTest({
        miniflare: {
          compatibilityDate: "2026-09-11",
          bindings: opts.bindings ?? {},
          serviceBindings: serviceBindings as never,
          workers: workers as never[],
        },
      }),
    ],
    test: {
      // Vitest's default CSS stub would erase raw fixture response bytes.
      css: { include: [/\.css\?raw$/] },
      globalSetup: [resolve(HERE, "test/e2e/global-setup.ts")],
      dir: opts.dir ?? HERE,
      include: opts.include ?? ["test/e2e/**/*.e2e.test.ts"],
      ...(opts.exclude ? { exclude: opts.exclude } : {}),
      isolate: false,
      testTimeout: 120_000,
      hookTimeout: 300_000,
    },
  });
}

export default engineE2EConfig({
  wranglerConfig: resolve(HERE, process.env.KS_E2E_WRANGLER_CONFIG ?? "wrangler.jsonc"),
  engineDist: ENGINE_DIST,
});

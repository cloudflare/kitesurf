// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Script classification, already-started handling, the currentScript stack, and runtime import
// maps. Page-script and dom-shim modules load through vi.importActual so engine's tsconfig never
// type-checks them.

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { mockState, resetMockState } from "./page-script-compat-setup.ts";

vi.mock("../../page-script/src/wasm-glue.js", () =>
  import("./page-script-compat-setup.ts").then((mod) => mod.wasmGlueMock()),
);
vi.mock("../../page-script/src/startup-probe.ts", () =>
  import("./page-script-compat-setup.ts").then((mod) => mod.startupProbeMock()),
);

type ScriptKind = "classic" | "module" | "importmap" | "ignore";
type MapLike = {
  imports: Map<string, string | null>;
  scopes: Map<string, Map<string, string | null>>;
  integrity: Map<string, string>;
};
type ScriptInfo = { id: number; src: string; type: string; written?: boolean };
type PageState = {
  pageUrl: string;
  documentUrl: string;
  loadEventFired: boolean;
  resolveNodeId: (id: number) => { dispatchEvent?: (event: { type?: string }) => boolean } | null;
};

interface InsertedScriptsModule {
  classifyScriptElement(attrs: { type: string | null | undefined }): ScriptKind;
  resetInsertedScriptTracking(): void;
  runInsertedExternalScript(info: ScriptInfo): void;
  processInsertedImportMap(info: ScriptInfo & { source?: string; nonce?: string }): void;
}

interface RuntimeImportMapModule {
  parseImportMapJson(source: string, baseUrl: string): { map: MapLike; warnings: string[] };
  recordResolvedModuleSpecifier(specifier: string, referrerUrl: string): void;
  resolveActiveRuntimeImportMap(specifier: string, referrerUrl: string): string | null;
  getActiveImportMapIntegrity(url: string): string | null;
  resetRuntimeImportMap(): void;
}

const PAGE = "https://page.test/index.html";
const BASE = "https://example.com/app/page.html";
const realFetch = globalThis.fetch;
const realWarn = console.warn;
let inserted: InsertedScriptsModule;
let runtimeImportMap: RuntimeImportMapModule;
let policy: { setNavigationScriptPolicy(input: unknown): void };
let state: PageState;
let events: string[] = [];
let fetched: string[] = [];

beforeAll(async () => {
  inserted = await vi.importActual<InsertedScriptsModule>(
    "../../page-script/src/inserted-scripts.ts",
  );
  runtimeImportMap = await vi.importActual<RuntimeImportMapModule>(
    "../../page-script/src/runtime-import-map.ts",
  );
  policy = await vi.importActual<{ setNavigationScriptPolicy(input: unknown): void }>(
    "../../page-script/src/script-policy.ts",
  );
  const stateModule = await vi.importActual<{
    state: PageState;
    ksEventCtors: { Event?: unknown };
  }>("../../page-script/src/state.ts");
  state = stateModule.state;
  // dispatchLifecycle builds its event through the page realm's constructor.
  stateModule.ksEventCtors.Event = class {
    type: string;
    constructor(type: string) {
      this.type = type;
    }
  };
}, 30_000);

beforeEach(() => {
  resetMockState();
  fetched = [];
  events = [];
  state.pageUrl = PAGE;
  state.documentUrl = PAGE;
  state.loadEventFired = false;
  state.resolveNodeId = () => ({
    dispatchEvent: (event) => {
      events.push(String(event.type));
      return true;
    },
  });
  globalThis.fetch = ((input: unknown) => {
    fetched.push(String(input));
    return Promise.reject(new Error("unexpected fetch"));
  }) as typeof fetch;
  inserted.resetInsertedScriptTracking();
  runtimeImportMap.resetRuntimeImportMap();
});

afterEach(() => {
  globalThis.fetch = realFetch;
  console.warn = realWarn;
  policy.setNavigationScriptPolicy(undefined);
});

function quietWarnings(): void {
  console.warn = () => {};
}

async function registerMap(json: unknown, baseUrl: string = BASE): Promise<void> {
  state.documentUrl = baseUrl;
  state.resolveNodeId = () => null;
  inserted.processInsertedImportMap({
    id: -1,
    src: "",
    type: "importmap",
    source: JSON.stringify(json),
  });
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("script type classification", () => {
  it("classifies classic, module, importmap, and unknown types", () => {
    const cases: ReadonlyArray<readonly [string | null, ScriptKind]> = [
      ["", "classic"],
      [null, "classic"],
      ["text/javascript", "classic"],
      [" TEXT/JAVASCRIPT ", "classic"],
      ["\tapplication/javascript\n", "classic"],
      ["module", "module"],
      [" MODULE ", "module"],
      ["importmap", "importmap"],
      ["IMPORTMAP", "importmap"],
      ["importmap ", "ignore"],
      ["text/javascript1.6", "ignore"],
      ["text/javascript;charset=utf-8", "ignore"],
      ["text/javascript,application/javascript", "ignore"],
      ["\u00A0text/javascript\u00A0", "ignore"],
    ];
    for (const [type, kind] of cases) expect(inserted.classifyScriptElement({ type })).toBe(kind);
  });
});

describe("already started and external import maps", () => {
  it("runs a module once per element id and again after reset", async () => {
    const info = { id: 11, src: "https://page.test/m.js", type: "module" };
    inserted.runInsertedExternalScript(info);
    await vi.waitFor(() =>
      expect(mockState.imports.map((entry) => entry.url)).toEqual(["https://page.test/m.js"]),
    );
    inserted.runInsertedExternalScript(info);
    await Promise.resolve();
    expect(mockState.imports.map((entry) => entry.url)).toEqual(["https://page.test/m.js"]);
    inserted.resetInsertedScriptTracking();
    inserted.runInsertedExternalScript(info);
    await vi.waitFor(() => expect(mockState.imports.length).toBe(2));
  });

  it("rejects an external import map and never marks unknown types", async () => {
    quietWarnings();
    inserted.processInsertedImportMap({
      id: 14,
      src: "https://page.test/import-map.json",
      type: "importmap",
    });
    await vi.waitFor(() => expect(events).toEqual(["error"]));
    inserted.runInsertedExternalScript({ id: 14, src: "/a.js", type: "text/javascript" });
    await Promise.resolve();
    expect(fetched).toEqual([]);
    expect(mockState.evals).toEqual([]);
    inserted.runInsertedExternalScript({ id: 15, src: "/a.js", type: "importmap " });
    inserted.runInsertedExternalScript({ id: 16, src: "/a.js", type: "text/javascript1.6" });
    for (const id of [15, 16]) {
      inserted.runInsertedExternalScript({
        id,
        src: `https://page.test/m${id}.js`,
        type: "module",
      });
    }
    await vi.waitFor(() =>
      expect(mockState.imports.map((entry) => entry.url)).toEqual([
        "https://page.test/m15.js",
        "https://page.test/m16.js",
      ]),
    );
    expect(fetched).toEqual([]);
  });
});

describe("runtime import maps", () => {
  it("resolves specifiers, scopes, prefixes, and backtracking through the active map", async () => {
    await registerMap({
      imports: {
        foo: "/top/foo.js",
        "package/withslash": "/path/to/package/withslash.js",
        "package/withslash/": "/path/to/package/withslash/",
        ".": "/dot.js",
        "..": "/dotdot.js",
        "%2E": "/percent-dot.js",
        "%2F": "/percent-slash.js",
        "https://map.example/きつね/fox/": "https://example.com/b/",
        "%E3%81%8D%E3%81%A4%E3%81%AD/": "https://example.com/c/",
        "safe/": "/safe/",
        "pkg/": "/lib/file.js",
      },
      scopes: {
        "https://example.com/app/": { foo: "/app/foo.js" },
        "https://example.com/app/sub/": { foo: "/sub/foo.js" },
        "https://example.com/js": { foo: "/exact/foo.js" },
      },
    });
    const resolve = (specifier: string, referrer = BASE): string | null =>
      runtimeImportMap.resolveActiveRuntimeImportMap(specifier, referrer);
    const expected: ReadonlyArray<readonly [string, string, string | null]> = [
      ["package/withslash", BASE, "https://example.com/path/to/package/withslash.js"],
      ["package/withslash/x.js", BASE, "https://example.com/path/to/package/withslash/x.js"],
      [".", BASE, "https://example.com/dot.js"],
      ["..", BASE, "https://example.com/dotdot.js"],
      ["%2E", BASE, "https://example.com/percent-dot.js"],
      ["%2F", BASE, "https://example.com/percent-slash.js"],
      ["https://map.example/きつね/fox/bar", BASE, "https://example.com/b/bar"],
      ["きつね/bar", BASE, null],
      ["%E3%81%8D%E3%81%A4%E3%81%AD/bar", BASE, "https://example.com/c/bar"],
      ["./local.js", BASE, null],
      ["foo", "https://example.com/app/sub/main.js", "https://example.com/sub/foo.js"],
      ["foo", "https://example.com/app/main.js", "https://example.com/app/foo.js"],
      ["foo", "https://example.com/js", "https://example.com/exact/foo.js"],
      ["foo", "https://example.com/js/app.mjs", "https://example.com/top/foo.js"],
      ["foo", "https://example.com/jsiscool", "https://example.com/top/foo.js"],
      ["safe/ok.js", BASE, "https://example.com/safe/ok.js"],
    ];
    for (const [specifier, referrer, value] of expected) {
      expect(resolve(specifier, referrer), specifier).toBe(value);
    }
    expect(() => resolve("pkg/x.js")).toThrow(TypeError);
    expect(() => resolve("safe/../secret.js")).toThrow(TypeError);
  });

  it("merges maps first-rule-wins, drops resolved rules, and resets", async () => {
    expect(runtimeImportMap.resolveActiveRuntimeImportMap("react", BASE)).toBeNull();
    expect(runtimeImportMap.getActiveImportMapIntegrity("https://example.com/react.js")).toBeNull();
    await registerMap({
      imports: { a: "/a.js", b: "/b.js" },
      scopes: { "https://example.com/app/": { a: "/app/a.js" } },
      integrity: { "https://example.com/a.js": "sha384-first" },
    });
    runtimeImportMap.recordResolvedModuleSpecifier("c", BASE);
    runtimeImportMap.recordResolvedModuleSpecifier("pkg/x.js", BASE);
    await registerMap({
      imports: { a: "/other-a.js", c: "/c.js", "pkg/": "/pkg/" },
      scopes: {
        "https://example.com/app/": { a: "/app/other-a.js", b: "/app/b.js" },
        "https://example.com/app/sub/": { b: "/sub/b.js" },
      },
      integrity: { "https://example.com/a.js": "sha384-second" },
    });
    const resolve = (specifier: string, referrer = BASE): string | null =>
      runtimeImportMap.resolveActiveRuntimeImportMap(specifier, referrer);
    // BASE is inside the /app/ scope, so read the top-level imports from outside it.
    const outside = "https://example.com/outside/main.js";
    expect(resolve("a", outside)).toBe("https://example.com/a.js");
    expect(resolve("b", outside)).toBe("https://example.com/b.js");
    expect(resolve("c", outside)).toBeNull();
    expect(resolve("pkg/x.js")).toBeNull();
    expect(resolve("a", "https://example.com/app/main.js")).toBe("https://example.com/app/a.js");
    expect(resolve("b", "https://example.com/app/main.js")).toBe("https://example.com/app/b.js");
    expect(resolve("b", "https://example.com/app/sub/main.js")).toBe(
      "https://example.com/sub/b.js",
    );
    expect(runtimeImportMap.getActiveImportMapIntegrity("https://example.com/a.js")).toBe(
      "sha384-first",
    );
    runtimeImportMap.resetRuntimeImportMap();
    expect(resolve("a")).toBeNull();
  });

  it("keeps a scoped rule when the name resolved outside the scope", async () => {
    runtimeImportMap.recordResolvedModuleSpecifier(
      "pkg/x.js",
      "https://example.com/outside/page.html",
    );
    await registerMap({ scopes: { "https://example.com/app/": { "pkg/": "/pkg/" } } });
    expect(
      runtimeImportMap.resolveActiveRuntimeImportMap("pkg/x.js", "https://example.com/app/main.js"),
    ).toBe("https://example.com/pkg/x.js");
  });

  it("drops a scoped rule when the name resolved inside the scope", async () => {
    runtimeImportMap.recordResolvedModuleSpecifier("pkg/x.js", "https://example.com/app/main.js");
    await registerMap({ scopes: { "https://example.com/app/": { "pkg/": "/pkg/" } } });
    expect(
      runtimeImportMap.resolveActiveRuntimeImportMap("pkg/x.js", "https://example.com/app/main.js"),
    ).toBeNull();
  });

  it("parses import maps with warnings, integrity, and sorted scopes", () => {
    for (const source of [
      "[]",
      '"str"',
      "null",
      "42",
      "{",
      '{"imports": []}',
      '{"imports": "x"}',
      '{"scopes": 1}',
      '{"scopes": {"https://example.com/": []}}',
      '{"integrity": "x"}',
    ]) {
      expect(() => runtimeImportMap.parseImportMapJson(source, BASE)).toThrow(TypeError);
    }
    expect(() => runtimeImportMap.parseImportMapJson("{}", BASE)).not.toThrow();
    const result = runtimeImportMap.parseImportMapJson(
      JSON.stringify({
        imports: { "": "/empty.js" },
        unknown: 1,
        integrity: { "./app.js": "sha384-abc", "./bad.js": 1 },
      }),
      "https://example.com/app/",
    );
    expect(result.warnings.length).toBe(3);
    expect(result.map.imports.size).toBe(0);
    expect(result.map.integrity.get("https://example.com/app/app.js")).toBe("sha384-abc");
    expect(result.map.integrity.has("https://example.com/app/bad.js")).toBe(false);
    const scoped = runtimeImportMap.parseImportMapJson(
      JSON.stringify({
        imports: { foo: "/top/foo.js" },
        scopes: {
          "https://example.com/app/": { foo: "/app/foo.js" },
          "https://example.com/app/sub/": { foo: "/sub/foo.js" },
        },
      }),
      BASE,
    ).map;
    expect([...scoped.scopes.keys()]).toEqual([
      "https://example.com/app/sub/",
      "https://example.com/app/",
    ]);
  });

  it("registers an inline import map and fires load or error", async () => {
    quietWarnings();
    inserted.processInsertedImportMap({
      id: 20,
      src: "",
      type: "importmap",
      source: JSON.stringify({
        imports: { react: "./react.js" },
        integrity: { "./react.js": "sha384-react" },
      }),
    });
    expect(runtimeImportMap.resolveActiveRuntimeImportMap("react", PAGE)).toBe(
      "https://page.test/react.js",
    );
    expect(runtimeImportMap.getActiveImportMapIntegrity("https://page.test/react.js")).toBe(
      "sha384-react",
    );
    await vi.waitFor(() => expect(events).toEqual(["load"]));
    expect(mockState.evals).toEqual([]);
    events = [];
    runtimeImportMap.resetRuntimeImportMap();
    inserted.processInsertedImportMap({
      id: 21,
      src: "",
      type: "importmap",
      source: "{not json",
    });
    await vi.waitFor(() => expect(events).toEqual(["error"]));
    expect(runtimeImportMap.resolveActiveRuntimeImportMap("react", PAGE)).toBeNull();
    events = [];
    inserted.processInsertedImportMap({
      id: 22,
      src: "https://page.test/map.json",
      type: "importmap",
    });
    await vi.waitFor(() => expect(events).toEqual(["error"]));
    inserted.runInsertedExternalScript({ id: 22, src: "/a.js", type: "text/javascript" });
    await Promise.resolve();
    expect(fetched).toEqual([]);
  });

  it("gates inline import maps on the script CSP and nonce", async () => {
    quietWarnings();
    policy.setNavigationScriptPolicy({
      cspHeaders: ["script-src 'nonce-abc'"],
      cspReportOnlyHeaders: [],
      metaCsp: [],
    });
    const source = JSON.stringify({ imports: { pkg: "/attacker.js" } });
    inserted.processInsertedImportMap({ id: 30, src: "", type: "importmap", source });
    await vi.waitFor(() => expect(events).toEqual(["error"]));
    expect(runtimeImportMap.resolveActiveRuntimeImportMap("pkg", PAGE)).toBeNull();
    events = [];
    inserted.processInsertedImportMap({
      id: 31,
      src: "",
      type: "importmap",
      source: JSON.stringify({ imports: { pkg: "/ok.js" } }),
      nonce: "abc",
    });
    expect(runtimeImportMap.resolveActiveRuntimeImportMap("pkg", PAGE)).toBe(
      "https://page.test/ok.js",
    );
    await vi.waitFor(() => expect(events).toEqual(["load"]));
  });

  it("counts scope keys and integrity entries against the import map entry budget", () => {
    const scopes: Record<string, object> = {};
    for (let i = 0; i <= 10_000; i++) scopes[`https://example.com/s${i}/`] = {};
    const scoped = runtimeImportMap.parseImportMapJson(JSON.stringify({ scopes }), BASE).map;
    expect(scoped.scopes.size).toBe(10_000);
    const integrity: Record<string, string> = {};
    for (let i = 0; i <= 10_000; i++) integrity[`https://example.com/i${i}.js`] = "sha384-x";
    const withIntegrity = runtimeImportMap.parseImportMapJson(
      JSON.stringify({ integrity }),
      BASE,
    ).map;
    expect(withIntegrity.integrity.size).toBe(10_000);
  });
});

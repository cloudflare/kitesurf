// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Script type classification, already-started/nomodule handling, the currentScript stack, and
// runtime import maps. The page-script and dom-shim modules load through vi.importActual:
// engine's tsconfig must not type-check them.

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const hoisted = vi.hoisted(() => ({
  imports: [] as Array<{ url: string; base: string }>,
  evals: [] as Array<{ source: string; url?: string }>,
}));

vi.mock("../../page-script/src/wasm-glue.js", () => ({
  __setBridgeFetchResource: () => {},
  initSync: () => {},
  ks_bridge_install_desc_helpers: () => {},
  ks_eval_page: (source: string) => {
    hoisted.evals.push({ source });
  },
  ks_eval_page_at: (source: string, url: string) => {
    hoisted.evals.push({ source, url });
  },
  ks_import: (url: string, base: string) => {
    hoisted.imports.push({ url, base });
    return Promise.resolve();
  },
  DomHandle: class {
    deliverResource(): boolean {
      return true;
    }
    deliverFontResource(): boolean {
      return true;
    }
  },
  register_ua_fonts: () => {},
  register_emoji_font: () => {},
  register_symbol_fonts: () => {},
  register_math_font: () => {},
  register_cjk_font: () => {},
  register_script_font: () => {},
  setFontShapingLazy: () => {},
  pendingLazyFontPaths: () => [],
  upgradeFontFace: () => {},
  finishFontUpgrade: () => {},
}));

vi.mock("../../page-script/src/startup-probe.ts", () => ({
  startupCsp: [],
  startupMetaCsp: [],
  startupInsertedBaked: [],
  importModule: async () => undefined,
}));

type ScriptKind = "classic" | "module" | "importmap" | "ignore";

interface RuntimeImportMapLike {
  imports: Map<string, string | null>;
  scopes: Map<string, Map<string, string | null>>;
  integrity: Map<string, string>;
}

interface ImportMapParseResultLike {
  map: RuntimeImportMapLike;
  warnings: string[];
}

interface InsertedScriptInfoLike {
  id: number;
  src: string;
  type: string;
  language?: string | null;
  noModule?: boolean;
  isSvg?: boolean;
  integrity?: string;
  nonce?: string;
  crossOrigin?: string | null;
  written?: boolean;
}

interface InsertedScriptsModule {
  JS_MIME_ESSENCES: ReadonlySet<string>;
  SUPPORTED_SCRIPT_TYPES: ReadonlySet<string>;
  stripAsciiWhitespace(value: string): string;
  isJavaScriptMimeEssence(value: string): boolean;
  scriptSupportsType(type: unknown): boolean;
  classifyScriptElement(attrs: {
    type: string | null | undefined;
    language?: string | null;
    isSvg?: boolean;
  }): ScriptKind;
  isScriptAlreadyStarted(nodeId: number): boolean;
  markScriptAlreadyStarted(nodeId: number): void;
  copyScriptAlreadyStarted(sourceId: number, cloneId: number): void;
  resetInsertedScriptTracking(): void;
  runInsertedExternalScript(info: InsertedScriptInfoLike): void;
  createEmptyImportMap(): RuntimeImportMapLike;
  parseImportMapJson(source: string, baseUrl: string): ImportMapParseResultLike;
  mergeRuntimeImportMaps(
    target: RuntimeImportMapLike,
    incoming: RuntimeImportMapLike,
    resolvedModuleSet?: ReadonlySet<string>,
  ): void;
  resolveRuntimeImportMapSpecifier(
    specifier: string,
    referrerUrl: string,
    map: RuntimeImportMapLike,
  ): string;
  lookupImportMapIntegrity(url: string, map: RuntimeImportMapLike): string | null;
  registerRuntimeImportMap(source: string, baseUrl: string): ImportMapParseResultLike;
  resolveActiveRuntimeImportMap(specifier: string, referrerUrl: string): string | null;
  getActiveImportMapIntegrity(url: string): string | null;
  resetRuntimeImportMap(): void;
  processInsertedImportMap(info: InsertedScriptInfoLike & { source?: string }): void;
}

interface CurrentScriptFrameLike {
  src: string;
  domIndex: number | undefined;
  bodyKey: string | undefined;
  rawSrc: string | undefined;
  nodeId: number | undefined;
  inShadowTree: boolean;
  isModule: boolean;
}

interface CurrentScriptModule {
  installCurrentScriptHook(): void;
  isCurrentScriptSuppressed(
    frame: Pick<CurrentScriptFrameLike, "inShadowTree" | "isModule">,
  ): boolean;
  pushCurrentScript(input: {
    src: string;
    domIndex?: number;
    bodyKey?: string;
    rawSrc?: string;
    nodeId?: number;
    inShadowTree?: boolean;
    isModule?: boolean;
  }): CurrentScriptFrameLike;
  popCurrentScript(): CurrentScriptFrameLike | undefined;
  peekCurrentScript(): CurrentScriptFrameLike | null;
  currentScriptStackDepth(): number;
  resetCurrentScriptStack(): void;
  withCurrentScript<T>(
    input: {
      src: string;
      domIndex?: number;
      bodyKey?: string;
      rawSrc?: string;
      nodeId?: number;
      inShadowTree?: boolean;
      isModule?: boolean;
    },
    run: () => T,
  ): T;
}

interface CurrentScriptState {
  setCurrentScript:
    | ((
        src: string | null | undefined,
        domIndex?: number,
        bodyKey?: string,
        rawSrc?: string,
        nodeId?: number,
      ) => void)
    | null;
  currentScriptSrc: string | undefined;
  currentScriptRawSrc?: string | undefined;
  currentScriptDomIndex?: number | undefined;
  currentScriptBodyKey?: string | undefined;
  currentScriptNodeId?: number | undefined;
}

interface PageState {
  pageUrl: string;
  documentUrl: string;
  loadEventFired: boolean;
  resolveNodeId: (id: number) => { dispatchEvent?: (event: { type?: string }) => boolean } | null;
}

interface PageStateModule {
  state: PageState;
  ksEventCtors: { Event?: unknown };
}

const PAGE = "https://page.test/index.html";
const BASE = "https://example.com/app/page.html";

let inserted: InsertedScriptsModule;
let currentScript: CurrentScriptModule;
let cs: CurrentScriptState;
let state: PageState;
let events: string[] = [];

const realFetch = globalThis.fetch;
const realWarn = console.warn;
let fetched: string[] = [];

// These imports transform much of page-script and dom-shim, which takes over the default 10 s
// hook timeout on a loaded CI shard.
beforeAll(async () => {
  inserted = await vi.importActual<InsertedScriptsModule>(
    "../../page-script/src/inserted-scripts.ts",
  );
  currentScript = await vi.importActual<CurrentScriptModule>(
    "../../dom-shim/src/current-script.ts",
  );
  const internalState = await vi.importActual<{ getInternalState: () => CurrentScriptState }>(
    "../../dom-shim/src/internal-state.ts",
  );
  cs = internalState.getInternalState();
  const stateModule = await vi.importActual<PageStateModule>("../../page-script/src/state.ts");
  state = stateModule.state;
  // dispatchLifecycle builds its event through the page realm's constructor.
  stateModule.ksEventCtors.Event = class {
    type: string;
    constructor(type: string) {
      this.type = type;
    }
  };
  currentScript.installCurrentScriptHook();
}, 30_000);

beforeEach(() => {
  hoisted.imports = [];
  hoisted.evals = [];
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
  inserted.resetRuntimeImportMap();
  currentScript.resetCurrentScriptStack();
});

afterEach(() => {
  globalThis.fetch = realFetch;
  console.warn = realWarn;
});

function quietWarnings(): string[] {
  const warnings: string[] = [];
  console.warn = (...args: unknown[]) => {
    warnings.push(args.map(String).join(" "));
  };
  return warnings;
}

function mapOf(json: unknown, baseUrl: string = BASE): RuntimeImportMapLike {
  return inserted.parseImportMapJson(JSON.stringify(json), baseUrl).map;
}

describe("HTMLScriptElement.supports type names", () => {
  it("accepts exactly the three case-sensitive type names", () => {
    for (const type of inserted.SUPPORTED_SCRIPT_TYPES) {
      expect(inserted.scriptSupportsType(type)).toBe(true);
    }
    expect([...inserted.SUPPORTED_SCRIPT_TYPES]).toEqual(["classic", "module", "importmap"]);
  });

  it("rejects MIME types, whitespace, and other casing", () => {
    for (const type of inserted.JS_MIME_ESSENCES) {
      expect(inserted.scriptSupportsType(type)).toBe(false);
    }
    for (const type of [
      "",
      " ",
      "Classic",
      "Module",
      "ImportMap",
      " classic",
      "importmap ",
      "import-map",
      "speculationrules",
    ]) {
      expect(inserted.scriptSupportsType(type)).toBe(false);
    }
  });

  it("throws TypeError for a Symbol", () => {
    expect(() => inserted.scriptSupportsType(Symbol("classic"))).toThrow(TypeError);
  });
});

describe("script type classification", () => {
  it("classifies all 16 JavaScript MIME types case- and ASCII-whitespace-insensitively", () => {
    expect(inserted.JS_MIME_ESSENCES.size).toBe(16);
    for (const mime of inserted.JS_MIME_ESSENCES) {
      expect(inserted.classifyScriptElement({ type: mime })).toBe("classic");
      expect(inserted.classifyScriptElement({ type: mime.toUpperCase() })).toBe("classic");
      for (const pad of ["\t", "\n", "\f", "\r", " "]) {
        expect(inserted.classifyScriptElement({ type: pad + mime + pad })).toBe("classic");
      }
    }
  });

  it("does not strip non-ASCII whitespace from type", () => {
    for (const pad of ["\u000B", "\u0085", "\u00A0", "\u1680", "\u3000"]) {
      expect(inserted.classifyScriptElement({ type: pad + "text/javascript" })).toBe("ignore");
      expect(inserted.classifyScriptElement({ type: "text/javascript" + pad })).toBe("ignore");
    }
  });

  it("treats empty and whitespace-only types as HTML does", () => {
    expect(inserted.classifyScriptElement({ type: "" })).toBe("classic");
    expect(inserted.classifyScriptElement({ type: null })).toBe("classic");
    expect(inserted.classifyScriptElement({ type: " " })).toBe("ignore");
    expect(inserted.classifyScriptElement({ type: "\t\n\f\r " })).toBe("ignore");
    expect(inserted.classifyScriptElement({ type: "application/javascript\0" })).toBe("ignore");
    expect(inserted.classifyScriptElement({ type: "text/javascript1.6" })).toBe("ignore");
  });

  it("classifies module with ASCII whitespace around it", () => {
    expect(inserted.classifyScriptElement({ type: "module" })).toBe("module");
    expect(inserted.classifyScriptElement({ type: " MODULE " })).toBe("module");
    expect(inserted.classifyScriptElement({ type: "\tmodule\n" })).toBe("module");
    expect(inserted.classifyScriptElement({ type: "module " })).toBe("module");
  });

  it("matches importmap before stripping whitespace", () => {
    expect(inserted.classifyScriptElement({ type: "importmap" })).toBe("importmap");
    expect(inserted.classifyScriptElement({ type: "IMPORTMAP" })).toBe("importmap");
    for (const type of ["importmap ", " importmap", " importmap "]) {
      expect(inserted.classifyScriptElement({ type })).toBe("ignore");
    }
  });

  it("uses the legacy language attribute only when type is absent", () => {
    expect(inserted.classifyScriptElement({ type: null, language: "" })).toBe("classic");
    for (const language of [
      "JavaScript",
      "javascript",
      "javascript1.0",
      "javascript1.5",
      "livescript",
      "ecmascript",
    ]) {
      expect(inserted.classifyScriptElement({ type: null, language })).toBe("classic");
    }
    expect(inserted.classifyScriptElement({ type: null, language: "javascript1.6" })).toBe(
      "ignore",
    );
    expect(inserted.classifyScriptElement({ type: null, language: " javascript" })).toBe("ignore");
    expect(inserted.classifyScriptElement({ type: null, language: "javascript " })).toBe("ignore");
    // SVG ignores language entirely.
    expect(
      inserted.classifyScriptElement({ type: null, language: "not-a-language", isSvg: true }),
    ).toBe("classic");
    expect(inserted.classifyScriptElement({ type: "module", language: "javascript" })).toBe(
      "module",
    );
  });

  it("strips only ASCII whitespace and reads MIME essences", () => {
    expect(inserted.stripAsciiWhitespace("\t\n\f\r text/javascript \t")).toBe("text/javascript");
    expect(inserted.stripAsciiWhitespace("\u00A0text/javascript\u00A0")).toBe(
      "\u00A0text/javascript\u00A0",
    );
    expect(inserted.isJavaScriptMimeEssence(" TEXT/JavaScript ")).toBe(true);
    expect(inserted.isJavaScriptMimeEssence("text/javascript1.6")).toBe(false);
  });
});

describe("already started, nomodule, and external import maps", () => {
  it("tracks the flag across a clone", () => {
    expect(inserted.isScriptAlreadyStarted(7)).toBe(false);
    inserted.markScriptAlreadyStarted(7);
    expect(inserted.isScriptAlreadyStarted(7)).toBe(true);
    inserted.copyScriptAlreadyStarted(7, 8);
    expect(inserted.isScriptAlreadyStarted(8)).toBe(true);
    // A clone of a script that never started does not start.
    inserted.copyScriptAlreadyStarted(9, 10);
    expect(inserted.isScriptAlreadyStarted(10)).toBe(false);
    inserted.resetInsertedScriptTracking();
    expect(inserted.isScriptAlreadyStarted(7)).toBe(false);
  });

  it("does not run a re-inserted classic element", async () => {
    inserted.markScriptAlreadyStarted(11);
    inserted.runInsertedExternalScript({ id: 11, src: "/a.js", type: "text/javascript" });
    await Promise.resolve();
    expect(fetched).toEqual([]);
    expect(events).toEqual([]);
  });

  it("skips a classic script with nomodule without fetching or firing events", async () => {
    inserted.runInsertedExternalScript({
      id: 12,
      src: "/a.js",
      type: "text/javascript",
      noModule: true,
    });
    await Promise.resolve();
    expect(inserted.isScriptAlreadyStarted(12)).toBe(true);
    expect(fetched).toEqual([]);
    expect(events).toEqual([]);
  });

  it("still runs a module script with nomodule", async () => {
    inserted.runInsertedExternalScript({
      id: 13,
      src: "https://page.test/m.js",
      type: "module",
      noModule: true,
    });
    expect(inserted.isScriptAlreadyStarted(13)).toBe(true);
    await vi.waitFor(() => {
      expect(hoisted.imports.map((entry) => entry.url)).toEqual(["https://page.test/m.js"]);
      expect(events).toEqual(["load"]);
    });
  });

  it("rejects an external import map and never runs it as a classic script", async () => {
    quietWarnings();
    inserted.runInsertedExternalScript({
      id: 14,
      src: "https://page.test/import-map.json",
      type: "importmap",
    });
    expect(inserted.isScriptAlreadyStarted(14)).toBe(true);
    await vi.waitFor(() => {
      expect(events).toEqual(["error"]);
    });
    expect(fetched).toEqual([]);
    expect(hoisted.evals).toEqual([]);
  });

  it("does not mark an unknown script type as started", async () => {
    inserted.runInsertedExternalScript({ id: 15, src: "/a.js", type: "importmap " });
    inserted.runInsertedExternalScript({ id: 16, src: "/a.js", type: "text/javascript1.6" });
    await Promise.resolve();
    expect(inserted.isScriptAlreadyStarted(15)).toBe(false);
    expect(inserted.isScriptAlreadyStarted(16)).toBe(false);
    expect(fetched).toEqual([]);
    expect(events).toEqual([]);
  });
});

describe("document.currentScript stack", () => {
  it("restores the enclosing frame on nested execution", () => {
    currentScript.pushCurrentScript({ src: "https://page.test/a.js", nodeId: 1 });
    expect(currentScript.peekCurrentScript()?.src).toBe("https://page.test/a.js");
    expect(cs.currentScriptSrc).toBe("https://page.test/a.js");
    expect(cs.currentScriptNodeId).toBe(1);

    currentScript.pushCurrentScript({ src: "https://page.test/b.js", nodeId: 2 });
    expect(currentScript.peekCurrentScript()?.src).toBe("https://page.test/b.js");
    expect(cs.currentScriptSrc).toBe("https://page.test/b.js");
    expect(cs.currentScriptNodeId).toBe(2);
    expect(currentScript.currentScriptStackDepth()).toBe(2);

    expect(currentScript.popCurrentScript()?.src).toBe("https://page.test/b.js");
    expect(cs.currentScriptSrc).toBe("https://page.test/a.js");
    expect(cs.currentScriptNodeId).toBe(1);

    expect(currentScript.popCurrentScript()?.src).toBe("https://page.test/a.js");
    expect(currentScript.peekCurrentScript()).toBeNull();
    expect(cs.currentScriptSrc).toBeUndefined();
    expect(cs.currentScriptNodeId).toBeUndefined();
    expect(currentScript.currentScriptStackDepth()).toBe(0);
  });

  it("suppresses currentScript inside a shadow tree and restores on pop", () => {
    currentScript.pushCurrentScript({ src: "https://page.test/a.js", nodeId: 1 });
    currentScript.pushCurrentScript({
      src: "https://page.test/shadow.js",
      nodeId: 2,
      inShadowTree: true,
    });
    expect(currentScript.peekCurrentScript()).toBeNull();
    expect(cs.currentScriptSrc).toBeUndefined();
    expect(cs.currentScriptDomIndex).toBeUndefined();
    expect(cs.currentScriptBodyKey).toBeUndefined();
    expect(cs.currentScriptRawSrc).toBeUndefined();
    expect(cs.currentScriptNodeId).toBeUndefined();

    currentScript.popCurrentScript();
    expect(currentScript.peekCurrentScript()?.src).toBe("https://page.test/a.js");
    expect(cs.currentScriptSrc).toBe("https://page.test/a.js");
  });

  it("suppresses currentScript for a module script", () => {
    currentScript.pushCurrentScript({ src: "https://page.test/a.js", nodeId: 1 });
    currentScript.pushCurrentScript({
      src: "https://page.test/m.js",
      nodeId: 2,
      isModule: true,
    });
    expect(currentScript.peekCurrentScript()).toBeNull();
    expect(cs.currentScriptSrc).toBeUndefined();
    expect(currentScript.isCurrentScriptSuppressed({ inShadowTree: false, isModule: true })).toBe(
      true,
    );
    expect(currentScript.isCurrentScriptSuppressed({ inShadowTree: true, isModule: false })).toBe(
      true,
    );

    currentScript.popCurrentScript();
    expect(cs.currentScriptSrc).toBe("https://page.test/a.js");
  });

  it("normalizes optional frame fields", () => {
    const frame = currentScript.pushCurrentScript({
      src: "",
      domIndex: -1,
      bodyKey: "",
      rawSrc: "",
      nodeId: -1,
    });
    expect(frame.domIndex).toBeUndefined();
    expect(frame.bodyKey).toBeUndefined();
    expect(frame.rawSrc).toBeUndefined();
    expect(frame.nodeId).toBeUndefined();
    expect(frame.inShadowTree).toBe(false);
    expect(frame.isModule).toBe(false);
    expect(cs.currentScriptSrc).toBe("");
    currentScript.popCurrentScript();
  });

  it("restores the outer frame when the callback throws", () => {
    currentScript.pushCurrentScript({ src: "https://page.test/outer.js" });
    expect(() =>
      currentScript.withCurrentScript({ src: "https://page.test/inner.js" }, () => {
        throw new Error("boom");
      }),
    ).toThrow("boom");
    expect(cs.currentScriptSrc).toBe("https://page.test/outer.js");
    expect(currentScript.currentScriptStackDepth()).toBe(1);
    currentScript.popCurrentScript();
  });

  it("keeps the legacy installCurrentScriptHook contract", () => {
    expect(typeof cs.setCurrentScript).toBe("function");
    cs.setCurrentScript?.("https://page.test/legacy.js", 3, "body", "/legacy.js", 4);
    expect(cs.currentScriptSrc).toBe("https://page.test/legacy.js");
    expect(cs.currentScriptDomIndex).toBe(3);
    expect(cs.currentScriptBodyKey).toBe("body");
    expect(cs.currentScriptRawSrc).toBe("/legacy.js");
    expect(cs.currentScriptNodeId).toBe(4);

    cs.setCurrentScript?.(null);
    expect(cs.currentScriptSrc).toBeUndefined();
    expect(cs.currentScriptDomIndex).toBeUndefined();
    expect(cs.currentScriptBodyKey).toBeUndefined();
    expect(cs.currentScriptRawSrc).toBeUndefined();
    expect(cs.currentScriptNodeId).toBeUndefined();

    cs.setCurrentScript?.("");
    expect(cs.currentScriptSrc).toBe("");
    cs.setCurrentScript?.(null);
  });
});

describe("runtime import maps", () => {
  it("resolves tricky specifiers without percent-normalizing bare ones", () => {
    const map = mapOf({
      imports: {
        "package/withslash": "/path/to/package/withslash.js",
        "package/withslash/": "/path/to/package/withslash/",
        ".": "/dot.js",
        "..": "/dotdot.js",
        "%2E": "/percent-dot.js",
        "%2F": "/percent-slash.js",
        "https://map.example/きつね/fox/": "https://example.com/b/",
        "%E3%81%8D%E3%81%A4%E3%81%AD/": "https://example.com/c/",
      },
    });
    const resolve = (specifier: string): string =>
      inserted.resolveRuntimeImportMapSpecifier(specifier, BASE, map);

    expect(resolve("package/withslash")).toBe("https://example.com/path/to/package/withslash.js");
    expect(resolve("package/withslash/x.js")).toBe(
      "https://example.com/path/to/package/withslash/x.js",
    );
    expect(resolve(".")).toBe("https://example.com/dot.js");
    expect(resolve("..")).toBe("https://example.com/dotdot.js");
    expect(resolve("%2E")).toBe("https://example.com/percent-dot.js");
    expect(resolve("%2F")).toBe("https://example.com/percent-slash.js");
    // URL-like specifiers are percent-normalized before matching.
    expect(resolve("https://map.example/きつね/fox/bar")).toBe("https://example.com/b/bar");
    // Bare specifiers are matched verbatim, so the unencoded form does not match the encoded key.
    expect(() => resolve("きつね/bar")).toThrow(TypeError);
    expect(resolve("%E3%81%8D%E3%81%A4%E3%81%AD/bar")).toBe("https://example.com/c/bar");
    // A URL with no rule resolves as itself.
    expect(resolve("./local.js")).toBe("https://example.com/app/local.js");
  });

  it("prefers the most specific scope and falls back to imports", () => {
    const map = mapOf({
      imports: { foo: "/top/foo.js" },
      scopes: {
        "https://example.com/app/": { foo: "/app/foo.js" },
        "https://example.com/app/sub/": { foo: "/sub/foo.js" },
      },
    });
    expect(
      inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/app/sub/main.js", map),
    ).toBe("https://example.com/sub/foo.js");
    expect(
      inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/app/main.js", map),
    ).toBe("https://example.com/app/foo.js");
    expect(
      inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/other.js", map),
    ).toBe("https://example.com/top/foo.js");
    expect([...map.scopes.keys()]).toEqual([
      "https://example.com/app/sub/",
      "https://example.com/app/",
    ]);
  });

  it("matches a scope without a trailing slash only at its exact URL", () => {
    const map = mapOf({
      imports: { foo: "/top/foo.js" },
      scopes: { "https://example.com/js": { foo: "/exact/foo.js" } },
    });
    expect(inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/js", map)).toBe(
      "https://example.com/exact/foo.js",
    );
    expect(
      inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/js/app.mjs", map),
    ).toBe("https://example.com/top/foo.js");
    expect(
      inserted.resolveRuntimeImportMapSpecifier("foo", "https://example.com/jsiscool", map),
    ).toBe("https://example.com/top/foo.js");
  });

  it("nulls a prefix whose address has no trailing slash and blocks backtracking", () => {
    const prefix = mapOf({ imports: { "pkg/": "/lib/file.js" } });
    expect(prefix.imports.get("pkg/")).toBeNull();
    expect(() => inserted.resolveRuntimeImportMapSpecifier("pkg/x.js", BASE, prefix)).toThrow(
      TypeError,
    );

    const backtrack = mapOf({ imports: { "safe/": "/safe/" } });
    expect(() =>
      inserted.resolveRuntimeImportMapSpecifier("safe/../secret.js", BASE, backtrack),
    ).toThrow(TypeError);
    expect(inserted.resolveRuntimeImportMapSpecifier("safe/ok.js", BASE, backtrack)).toBe(
      "https://example.com/safe/ok.js",
    );
  });

  it("merges maps with first-rule-wins and drops already-resolved rules", () => {
    const target = inserted.createEmptyImportMap();
    inserted.mergeRuntimeImportMaps(
      target,
      mapOf({
        imports: { a: "/a.js", b: "/b.js" },
        scopes: { "https://example.com/app/": { a: "/app/a.js" } },
        integrity: { "https://example.com/a.js": "sha384-first" },
      }),
    );
    inserted.mergeRuntimeImportMaps(
      target,
      mapOf({
        imports: { a: "/other-a.js", c: "/c.js", "pkg/": "/pkg/" },
        scopes: {
          "https://example.com/app/": { a: "/app/other-a.js", b: "/app/b.js" },
          "https://example.com/app/sub/": { b: "/sub/b.js" },
        },
        integrity: { "https://example.com/a.js": "sha384-second" },
      }),
      new Set(["c", "pkg/x.js"]),
    );

    expect(target.imports.get("a")).toBe("https://example.com/a.js");
    expect(target.imports.get("b")).toBe("https://example.com/b.js");
    expect(target.imports.has("c")).toBe(false);
    expect(target.imports.has("pkg/")).toBe(false);
    expect(target.scopes.get("https://example.com/app/")?.get("a")).toBe(
      "https://example.com/app/a.js",
    );
    expect(target.scopes.get("https://example.com/app/")?.get("b")).toBe(
      "https://example.com/app/b.js",
    );
    expect(target.scopes.get("https://example.com/app/sub/")?.get("b")).toBe(
      "https://example.com/sub/b.js",
    );
    expect([...target.scopes.keys()]).toEqual([
      "https://example.com/app/sub/",
      "https://example.com/app/",
    ]);
    expect(target.integrity.get("https://example.com/a.js")).toBe("sha384-first");
  });

  it("resolves relative integrity keys against the map's base URL", () => {
    const result = inserted.parseImportMapJson(
      JSON.stringify({ integrity: { "./app.js": "sha384-abc", "./bad.js": 1 } }),
      "https://example.com/app/",
    );
    expect(result.map.integrity.get("https://example.com/app/app.js")).toBe("sha384-abc");
    expect(result.map.integrity.has("https://example.com/app/bad.js")).toBe(false);
    expect(result.warnings.length).toBe(1);
  });

  it("registers a map for active resolution and integrity gating", () => {
    expect(inserted.resolveActiveRuntimeImportMap("react", BASE)).toBeNull();
    expect(inserted.getActiveImportMapIntegrity("https://example.com/react.js")).toBeNull();

    inserted.registerRuntimeImportMap(
      JSON.stringify({
        imports: { react: "./react.js" },
        integrity: { "./react.js": "sha384-react" },
      }),
      "https://example.com/app/",
    );

    expect(inserted.resolveActiveRuntimeImportMap("react", BASE)).toBe(
      "https://example.com/app/react.js",
    );
    expect(inserted.getActiveImportMapIntegrity("https://example.com/app/react.js")).toBe(
      "sha384-react",
    );
    expect(inserted.lookupImportMapIntegrity("https://example.com/app/react.js", mapOf({}))).toBe(
      null,
    );

    inserted.resetRuntimeImportMap();
    expect(inserted.resolveActiveRuntimeImportMap("react", BASE)).toBeNull();
  });

  it("registers an inline import map from the document and fires load", async () => {
    quietWarnings();
    inserted.processInsertedImportMap({
      id: 20,
      src: "",
      type: "importmap",
      source: JSON.stringify({ imports: { react: "./react.js" } }),
    });
    expect(inserted.isScriptAlreadyStarted(20)).toBe(true);
    expect(inserted.resolveActiveRuntimeImportMap("react", PAGE)).toBe(
      "https://page.test/react.js",
    );
    await vi.waitFor(() => {
      expect(events).toEqual(["load"]);
    });
    expect(hoisted.evals).toEqual([]);
  });

  it("rejects invalid import map JSON and non-object sections", () => {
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
      expect(() => inserted.parseImportMapJson(source, BASE)).toThrow(TypeError);
    }
    expect(() => inserted.parseImportMapJson("{}", BASE)).not.toThrow();
  });

  it("warns about unknown top-level keys and empty keys", () => {
    const result = inserted.parseImportMapJson(
      JSON.stringify({ imports: { "": "/empty.js" }, unknown: 1 }),
      BASE,
    );
    expect(result.warnings.length).toBe(2);
    expect(result.map.imports.size).toBe(0);
  });

  it("fires error for an unparseable inline import map", async () => {
    quietWarnings();
    inserted.processInsertedImportMap({
      id: 21,
      src: "",
      type: "importmap",
      source: "{not json",
    });
    expect(inserted.isScriptAlreadyStarted(21)).toBe(true);
    await vi.waitFor(() => {
      expect(events).toEqual(["error"]);
    });
    expect(inserted.resolveActiveRuntimeImportMap("react", PAGE)).toBeNull();
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// native-dom.ts takes the DomHandle methods the engine calls itself while the module graph loads.
// Pin that a later prototype replacement or instance shadow reaches none of them, and that the
// page-facing surface it builds exposes no scene or resource reader.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createContext, runInContext } from "node:vm";
import ts from "typescript";

// The engine's own calls, as native-dom.ts captures them. A missing entry here would leave a
// lookup the page can intercept.
const METHODS = [
  "prepareForPaint",
  "setMediaType",
  "setColorScheme",
  "setViewport",
  "viewportSize",
  "resolveLayout",
  "resolveCounts",
  "takeDamageSummary",
  "inkRect",
  "pinnedRects",
  "renderScene",
  "renderSceneRaw",
  "renderSceneRawStaged",
  "stagedScenePtr",
  "renderSceneClip",
  "renderSceneClipRaw",
  "renderSceneStats",
  "renderSceneInlineResources",
  "startPdfSceneStream",
  "renderRbiResources",
  "hasPendingCriticalResources",
  "setIframeImage",
  "clearIframeImage",
  "matchesInSubtreeBytes",
  "flushStyles",
  "discoverPendingImages",
  "loadFontFaces",
  "setPageScroll",
  "computedStyle",
  "computedStylePseudo",
  "computedStyleValue",
  "querySelector",
  "nodeScrollInfo",
  "getBoundingClientRect",
  "offsetMetrics",
  "stickyShift",
  "elementFromPoint",
  "elementsFromPoint",
  "elementAtDocumentPoint",
  "pseudoKindAtPoint",
  "caretFromPoint",
];

// Handles that hand a frame's pixels, the resource cache or a staged buffer to their caller.
const READER_METHODS = [
  "prepareForPaint",
  "resolveCounts",
  "renderScene",
  "renderSceneRaw",
  "renderSceneRawStaged",
  "stagedScenePtr",
  "renderSceneClip",
  "renderSceneClipRaw",
  "renderSceneStats",
  "renderSceneInlineResources",
  "startPdfSceneStream",
  "renderRbiResources",
];

const source = readFileSync(
  new URL("../packages/page-script/src/native-dom.ts", import.meta.url),
  "utf8",
);
const code = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;

const captureName = (method) => `native${method[0].toUpperCase()}${method.slice(1)}`;

function load(calls) {
  class FakeDomHandle {
    constructor(id) {
      this.id = id;
    }
  }
  for (const method of METHODS) {
    FakeDomHandle.prototype[method] = function (...args) {
      calls.push({ method, self: this, args });
      return `called:${method}`;
    };
  }
  const exports = {};
  const imports = {
    "./wasm-glue.js": { DomHandle: FakeDomHandle },
    "./native-http.ts": { nativeApply: Reflect.apply },
  };
  const require = (name) => {
    if (!Object.hasOwn(imports, name)) throw new Error(`Unexpected import: ${name}`);
    return imports[name];
  };
  runInContext(code, createContext({ exports, require }));
  return { exports, FakeDomHandle };
}

test("every engine call is captured at load", () => {
  const calls = [];
  const { exports, FakeDomHandle } = load(calls);
  for (const method of METHODS) {
    assert.equal(
      exports[captureName(method)],
      FakeDomHandle.prototype[method],
      `${captureName(method)} is not the prototype method taken at load`,
    );
  }
});

test("a replaced prototype method or a shadowed instance member is not consulted", () => {
  const calls = [];
  const { exports, FakeDomHandle } = load(calls);
  const dom = new FakeDomHandle(1);
  const capture = exports.nativeRenderScene;
  const original = FakeDomHandle.prototype.renderScene;
  FakeDomHandle.prototype.renderScene = () => "replaced";
  dom.renderScene = () => "shadowed";
  try {
    const args = [0, 0, 0, 0, false, false];
    assert.equal(Reflect.apply(capture, dom, args), "called:renderScene");
  } finally {
    FakeDomHandle.prototype.renderScene = original;
  }
  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "renderScene");
  assert.equal(calls[0].self, dom);
});

test("the page-facing surface drives only the captured handle", () => {
  const calls = [];
  const { exports, FakeDomHandle } = load(calls);
  const dom = new FakeDomHandle(2);
  const surface = exports.createDomDebugSurface(dom);

  const keys = Object.keys(surface).sort();
  assert.deepEqual(keys, ["clearIframeImage", "matchesInSubtreeBytes", "setIframeImage"]);
  assert.equal(surface instanceof FakeDomHandle, false);

  // Shadowing the handle reaches none of the surface's members, and a member ignores its receiver.
  const rgba = new Uint8Array(16);
  const selector = new Uint8Array([1]);
  dom.setIframeImage = () => "shadowed";
  dom.matchesInSubtreeBytes = () => "shadowed";
  assert.equal(surface.setIframeImage(4, 2, 2, rgba), "called:setIframeImage");
  assert.equal(surface.clearIframeImage.call({}, 5), "called:clearIframeImage");
  assert.equal(surface.matchesInSubtreeBytes(9, selector), "called:matchesInSubtreeBytes");

  assert.equal(calls.length, 3);
  assert.equal(calls[0].method, "setIframeImage");
  assert.equal(calls[0].self, dom);
  assert.equal(calls[0].args.length, 4);
  assert.equal(calls[0].args[3], rgba);
  assert.equal(calls[1].method, "clearIframeImage");
  assert.equal(calls[1].self, dom);
  assert.equal(calls[2].method, "matchesInSubtreeBytes");
  assert.equal(calls[2].self, dom);
});

test("the page-facing surface exposes no reader", () => {
  const { exports, FakeDomHandle } = load([]);
  const surface = exports.createDomDebugSurface(new FakeDomHandle(3));
  for (const method of READER_METHODS) {
    assert.equal(surface[method], undefined, `${method} is reachable from page source`);
  }
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { DOM_SHIM_SOURCE } from "@kitesurf/dom-shim";
import { PAGE_SCRIPT_SOURCE } from "@kitesurf/page-script";
import {
  addRuntimeStaticPageModules,
  addStaticPageModules,
  pageScriptRuntime,
} from "../src/eval/page-script.ts";

const EMPTY_WASM = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

describe("KITESURF_RUNTIME switch", () => {
  it("is off by default and accepts wind", () => {
    expect(pageScriptRuntime({})).toBe("v8");
    expect(pageScriptRuntime({ KITESURF_RUNTIME: "" })).toBe("v8");
    expect(pageScriptRuntime({ KITESURF_RUNTIME: "wind" })).toBe("wind");
  });

  it("refuses an unknown value instead of falling back to V8", () => {
    expect(() => pageScriptRuntime({ KITESURF_RUNTIME: "v8" })).toThrow(/KITESURF_RUNTIME/);
  });

  it("throws when the runtime bundle or wasm is missing", () => {
    const modules: WorkerLoaderWorkerCode["modules"] = {};
    const wasm: WebAssembly.Module = Reflect.construct(WebAssembly.Module, [EMPTY_WASM]);
    expect(() => addRuntimeStaticPageModules(modules, null, wasm)).toThrow(/runtime bundle/);
    expect(() => addRuntimeStaticPageModules(modules, "page", null)).toThrow(/runtime wasm/);
    expect(modules["page.js"]).toBeUndefined();
  });

  it("loads the runtime bundle and wasm instead of the V8 page script", () => {
    const modules: WorkerLoaderWorkerCode["modules"] = {};
    const wasm: WebAssembly.Module = Reflect.construct(WebAssembly.Module, [EMPTY_WASM]);
    addRuntimeStaticPageModules(modules, "runtime page", wasm);
    expect(modules["page.js"]).toBe("runtime page");
    expect(modules["runtime.wasm"]).toEqual({ wasm });
    expect(modules["__ks_empty.wasm"]).toBeDefined();
    expect(modules["core_bg.wasm"]).toBeUndefined();
    expect(modules["wasm-glue.js"]).toBeUndefined();
  });

  it("keeps the default V8 page modules unchanged", () => {
    const modules: WorkerLoaderWorkerCode["modules"] = {};
    addStaticPageModules(modules);
    expect(Object.keys(modules)).toEqual([
      "page.js",
      "dom-shim.js",
      "internal-state.js",
      "wasm-glue.js",
      "core_bg.wasm",
      "__ks_empty.wasm",
    ]);
    expect(modules["page.js"]).toBe(PAGE_SCRIPT_SOURCE);
    expect(modules["dom-shim.js"]).toBe(DOM_SHIM_SOURCE);
    expect(modules["runtime.wasm"]).toBeUndefined();
  });
});

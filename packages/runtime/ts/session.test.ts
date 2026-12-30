// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One session owns one document: a second navigate throws before touching the wasm.

import assert from "node:assert/strict";
import { mock, test } from "node:test";
import type { WasmRuntime } from "./types.ts";

mock.module("cloudflare:workers", {
  exports: { RpcTarget: class {} },
});

let nextWasm: () => WasmRuntime = () => {
  throw new Error("test did not install a wasm runtime");
};
mock.module(new URL("./wasm-host.ts", import.meta.url), {
  exports: { createWasm: () => nextWasm() },
});

const { RetainedPageScriptSession } = await import("./session.ts");

function fakeWasm(touched: string[]): WasmRuntime {
  const cdp = (method: string): { result: Record<string, unknown> } => {
    touched.push(`cdp:${method}`);
    return { result: {} };
  };
  return {
    setDocumentGate: () => touched.push("setDocumentGate"),
    init: () => {
      touched.push("init");
      return true;
    },
    preload: () => touched.push("preload"),
    loadPage: () => {
      touched.push("loadPage");
      return { title: "", domNodes: 0, scripts: 0, errors: 0, errorList: [] };
    },
    renderKsc0: () => new Uint8Array(),
    takeLastScene: () => new Uint8Array(),
    cdp,
    memoryBytes: () => 0,
    allocStats: () => ({ liveBytes: 0, peakBytes: 0 }),
    growMemoryTo: () => 0,
    readMemoryChunk: () => ({ length: 0 }),
    writeMemoryChunk: () => false,
    finishMemoryRestore: () => ({ ok: false, reattached: 0 }),
    wasmHandleCount: () => 0,
  };
}

test("a second navigate on one session throws before touching the wasm", async () => {
  const touched: string[] = [];
  nextWasm = () => fakeWasm(touched);
  const session = new RetainedPageScriptSession();
  session.uaFontsLoaded = true;
  await session.navigate("<p>one</p>", "https://one.test/");
  const before = touched.length;
  await assert.rejects(
    () => session.navigate("<p>two</p>", "https://two.test/"),
    /already loaded its document/,
  );
  assert.equal(touched.length, before);
  session.close();
});

test("a fresh session loads its own document", async () => {
  const touched: string[] = [];
  nextWasm = () => fakeWasm(touched);
  const session = new RetainedPageScriptSession();
  session.uaFontsLoaded = true;
  const summary = await session.navigate("<p>only</p>", "https://only.test/");
  assert.equal(summary.url, "https://only.test/");
  assert.ok(touched.includes("loadPage"));
  session.close();
});

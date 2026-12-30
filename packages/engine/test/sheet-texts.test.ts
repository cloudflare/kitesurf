// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";

// A codec whose output is the index of the input. It reads back a few bytes at a time, so that
// characters are cut in the middle.
const codec = vi.hoisted(() => ({ packed: [] as Uint8Array[], open: 0 }));

vi.mock("../../page-script/src/wasm-glue.js", () => ({
  __setBridgeFetchResource: () => {},
  initSync: () => {},
  ks_bridge_install_desc_helpers: () => {},
  DomHandle: class {
    deliverResource(): boolean {
      return true;
    }
  },
  ZlibTextEncoder: class {
    input = new Uint8Array();
    constructor() {
      codec.open++;
    }
    push(chunk: Uint8Array): void {
      this.input = chunk.slice();
    }
    finish(): Uint8Array {
      return new Uint8Array([codec.packed.push(this.input) - 1]);
    }
    free(): void {
      codec.open--;
    }
  },
  ZlibTextDecoder: class {
    at = 0;
    text: Uint8Array;
    constructor(input: Uint8Array, maxBytes: number) {
      codec.open++;
      this.text = codec.packed[input[0] ?? -1] ?? new Uint8Array();
      if (this.text.length > maxBytes) throw new Error("the text is larger than it was");
    }
    readChunk(): Uint8Array {
      this.at += 5;
      return this.text.slice(this.at - 5, this.at);
    }
    free(): void {
      codec.open--;
    }
  },
}));

import { captureTrustedFetch } from "../../page-script/src/trusted-fetch.ts";

// Loaded at runtime, as page-script has other compiler options than this package.
// The types below name what the tests use of it.
const { fetchResource, externalSheetRulesForNode } = (await vi.importActual(
  "../../page-script/src/resource-fetch.ts",
)) as {
  fetchResource: (id: number, url: string, kind: string) => Promise<void>;
  externalSheetRulesForNode: (id: number) => { state: string; text?: string };
};
const { state } = (await vi.importActual("../../page-script/src/state.ts")) as {
  state: { dom: unknown };
};

const PLAIN_SHEETS = 32;
const realFetch = globalThis.fetch;
const realDom = state.dom;

afterEach(() => {
  globalThis.fetch = realFetch;
  state.dom = realDom;
});

const urlOf = (id: number): string => `https://ks.invalid/${id}.css`;

async function load(id: number, css: string, cors = "clean"): Promise<void> {
  globalThis.fetch = async () => new Response(css, { headers: { "x-kitesurf-cors": cors } });
  captureTrustedFetch();
  state.dom = { deliverResource: () => true, linkedStylesheetURL: urlOf };
  await fetchResource(id, urlOf(id), "Stylesheet");
}

it("keeps the text of every sheet, and compresses only those past the first ones", async () => {
  const css = (id: number): string => `.s${id}::before{content:"é🚀"}`;
  for (let id = 0; id < PLAIN_SHEETS; id++) await load(id, css(id));
  expect(codec.packed).toHaveLength(0);

  const count = PLAIN_SHEETS + 8;
  for (let id = PLAIN_SHEETS; id < count; id++) await load(id, css(id));
  expect(codec.packed).toHaveLength(8);
  for (let id = 0; id < count; id++) {
    expect(externalSheetRulesForNode(id)).toEqual({ state: "clean", text: css(id) });
  }
  expect(codec.packed, "a read compresses nothing").toHaveLength(8);
  expect(codec.open).toBe(0);
});

it("gives the text of the last load, also for a sheet that was compressed", async () => {
  await load(0, ".new{}");
  expect(externalSheetRulesForNode(0)).toEqual({ state: "clean", text: ".new{}" });
  await load(0, ".newer{}");
  expect(externalSheetRulesForNode(0)).toEqual({ state: "clean", text: ".newer{}" });
});

it("tells an empty sheet from one that has not arrived", async () => {
  await load(100, "");
  expect(externalSheetRulesForNode(100)).toEqual({ state: "clean", text: "" });
  expect(externalSheetRulesForNode(101)).toEqual({ state: "pending" });
});

it("keeps no text of an opaque sheet", async () => {
  await load(102, ".secret{}", "opaque");
  expect(externalSheetRulesForNode(102)).toEqual({ state: "denied" });
  const before = codec.packed.length;
  for (let id = 200; id < 200 + PLAIN_SHEETS + 1; id++) await load(id, ".filler{}");
  const packed = codec.packed.slice(before).map((bytes) => new TextDecoder().decode(bytes));
  expect(packed).not.toContain(".secret{}");
});

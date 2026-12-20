// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const NONE = 0xffffffff;
const UNMINTED = 0xfffffffe;
const STRIDE = 8;
const PAGE_SLOTS = 256;
const PAGE_WORDS = PAGE_SLOTS * STRIDE;
const FLAG_ELEM = 1;
const FLAG_TEXT = 3;
const FLAG_DOC = 9;
const FLAG_HAS_ID = 1 << 4;
const FLAG_HAS_ATTRS = 1 << 5;
const FLAG_IS_RESOURCE = 1 << 7;
const FLAG_IS_TEMPLATE = 1 << 8;
const FLAG_CHILDREN_UNMINTED = 1 << 9;

const harness = vi.hoisted(() => {
  const state = {
    memory: new WebAssembly.Memory({ initial: 1 }),
    hdrOffset: 0,
    dirOffset: 64,
    dirLen: 8,
    tableOffset: 256,
    pages: 1,
    headerCalls: 0,
    dirCalls: 0,
    viewCalls: 0,
    fallbackParentCalls: 0,
    enabled: true,
    hdrView(): Uint32Array {
      return new Uint32Array(state.memory.buffer, state.hdrOffset, 4);
    },
    dirView(): Uint32Array {
      return new Uint32Array(state.memory.buffer, state.dirOffset, state.dirLen);
    },
    tableView(): Uint32Array {
      return new Uint32Array(state.memory.buffer, state.tableOffset, state.pages * PAGE_WORDS);
    },
    reset(): void {
      state.memory = new WebAssembly.Memory({ initial: 1 });
      state.hdrOffset = 0;
      state.dirOffset = 64;
      state.dirLen = 8;
      state.tableOffset = 256;
      state.pages = 1;
      state.headerCalls = 0;
      state.dirCalls = 0;
      state.viewCalls = 0;
      state.fallbackParentCalls = 0;
      state.enabled = true;
      const hdr = state.hdrView();
      hdr[0] = 1;
      hdr[1] = 0;
      hdr[2] = state.dirLen;
      hdr[3] = state.pages * PAGE_WORDS;
      const dir = state.dirView();
      dir.fill(NONE);
      dir[0] = 0;
      const tbl = state.tableView();
      for (let id = 0; id < state.pages * PAGE_SLOTS; id++) {
        const b = id * STRIDE;
        tbl[b] = NONE;
        tbl[b + 1] = 0;
        tbl[b + 2] = NONE;
        tbl[b + 3] = NONE;
        tbl[b + 4] = NONE;
        tbl[b + 5] = NONE;
        tbl[b + 6] = 0;
        tbl[b + 7] = 0;
      }
    },
    writeSlot(
      id: number,
      fields: readonly [number, number, number, number, number, number, number, number],
    ): void {
      const dir = state.dirView();
      const pageBase = dir[id >>> 8];
      const tbl = state.tableView();
      const b = pageBase + (id & 0xff) * STRIDE;
      for (let i = 0; i < STRIDE; i++) tbl[b + i] = fields[i];
    },
  };
  return state;
});

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get opts() {
      if (!harness.enabled) {
        return { pageUrl: "https://example.test/", initialCookieString: "" };
      }
      return {
        pageUrl: "https://example.test/",
        initialCookieString: "",
        topologyHeader: () => {
          harness.headerCalls++;
          return harness.hdrView();
        },
        topologyDir: () => {
          harness.dirCalls++;
          return harness.dirView();
        },
        topologyView: () => {
          harness.viewCalls++;
          const hdr = harness.hdrView();
          if (hdr[0] === 0) hdr[0] = harness.viewCalls + 1;
          return harness.tableView();
        },
      };
    },
    get dom() {
      return {
        // Poisoning dynamic methods on dom must not affect the private opts callbacks.
        topologyHeader: () => {
          throw new Error("should not call dom.topologyHeader");
        },
        topologyDir: () => {
          throw new Error("should not call dom.topologyDir");
        },
        topologyView: () => {
          throw new Error("should not call dom.topologyView");
        },
        parentId: () => {
          harness.fallbackParentCalls++;
          return 99;
        },
      };
    },
  };
});

import {
  TOPO_FALLBACK,
  readParentId,
  resetTopologyCache,
  topoAdjacentElementSibling,
  topoChildCount,
  topoChildElementCount,
  topoChildIds,
  topoDescendantsOf,
  topoElementChildIds,
  topoFirstChild,
  topoFirstElementChild,
  topoHasAttrs,
  topoHasId,
  topoHasShadowRoots,
  topoIsInclusiveAncestor,
  topoLastChild,
  topoLastElementChild,
  topoNextSibling,
  topoParentId,
  topoPrevSibling,
  topoSubtreeIdNodes,
  topoSubtreeNeedsResourceScan,
} from "../src/topology.js";

describe("topology linear-memory reader", () => {
  beforeEach(() => {
    harness.reset();
    resetTopologyCache();
    // Tree: doc(0) -> ul(1) -> [text(2), li(3,#a), li(4), tpl(5) -> script(6)]
    harness.writeSlot(0, [NONE, 1, 1, 1, NONE, NONE, FLAG_DOC, 1]);
    harness.writeSlot(1, [0, 4, 2, 5, NONE, NONE, FLAG_ELEM, 3]);
    harness.writeSlot(2, [1, 0, NONE, NONE, NONE, 3, FLAG_TEXT, 0]);
    harness.writeSlot(3, [1, 0, NONE, NONE, 2, 4, FLAG_ELEM | FLAG_HAS_ID | FLAG_HAS_ATTRS, 0]);
    harness.writeSlot(4, [1, 0, NONE, NONE, 3, 5, FLAG_ELEM, 0]);
    harness.writeSlot(5, [1, 1, 6, 6, 4, NONE, FLAG_ELEM | FLAG_IS_TEMPLATE, 1]);
    harness.writeSlot(6, [5, 0, NONE, NONE, NONE, NONE, FLAG_ELEM | FLAG_IS_RESOURCE, 0]);
  });

  it("answers tree queries in steady state with zero extra wasm crossings", () => {
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(1);
    expect(harness.dirCalls).toBe(1);
    expect(harness.headerCalls).toBe(1);

    expect(topoChildCount(1)).toBe(4);
    expect(topoChildElementCount(1)).toBe(3);
    expect(topoFirstChild(1)).toBe(2);
    expect(topoLastChild(1)).toBe(5);
    expect(topoFirstElementChild(1)).toBe(3);
    expect(topoLastElementChild(1)).toBe(5);
    expect(topoPrevSibling(4)).toBe(3);
    expect(topoNextSibling(3)).toBe(4);
    expect(topoAdjacentElementSibling(2, true)).toBe(3);
    expect(topoAdjacentElementSibling(4, false)).toBe(3);
    expect(topoChildIds(1)).toEqual([2, 3, 4, 5]);
    expect(topoElementChildIds(1)).toEqual([3, 4, 5]);
    expect(topoDescendantsOf(1)).toEqual([2, 3, 4, 5, 6]);
    expect(topoSubtreeIdNodes(0)).toEqual([3]);
    expect(topoHasId(3)).toBe(true);
    expect(topoHasId(4)).toBe(false);
    expect(topoHasAttrs(3)).toBe(true);
    expect(topoHasAttrs(4)).toBe(false);
    expect(topoHasShadowRoots()).toBe(false);
    expect(topoIsInclusiveAncestor(0, 4)).toBe(true);
    expect(topoIsInclusiveAncestor(3, 4)).toBe(false);
    // Script inside <template> is inert, so ul(1) does not need a resource scan.
    expect(topoSubtreeNeedsResourceScan(1)).toBe(false);
    expect(harness.viewCalls).toBe(1);
    expect(harness.dirCalls).toBe(1);
    expect(harness.headerCalls).toBe(1);
    expect(harness.fallbackParentCalls).toBe(0);
  });

  it("recovers transparently after WebAssembly.Memory.grow detaches cached views", () => {
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(1);
    expect(harness.dirCalls).toBe(1);
    expect(harness.headerCalls).toBe(1);

    harness.memory.grow(1);
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(2);
    expect(harness.dirCalls).toBe(2);
    expect(harness.headerCalls).toBe(2);
  });

  it("recovers when topoHasShadowRoots refreshes header between memory.grow and next read", () => {
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(1);

    harness.memory.grow(1);
    // topoHasShadowRoots refreshes only the header view; next tree read must refresh dir+table.
    expect(topoHasShadowRoots()).toBe(false);
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(2);
    expect(harness.dirCalls).toBe(2);
    expect(harness.fallbackParentCalls).toBe(0);
  });

  it("falls back on unminted child links while keeping counts accurate", () => {
    harness.writeSlot(7, [
      1,
      2,
      UNMINTED,
      UNMINTED,
      NONE,
      NONE,
      FLAG_ELEM | FLAG_CHILDREN_UNMINTED,
      1,
    ]);
    expect(topoChildCount(7)).toBe(2);
    expect(topoChildElementCount(7)).toBe(1);
    expect(topoParentId(7)).toBe(1);
    expect(topoFirstChild(7)).toBe(TOPO_FALLBACK);
    expect(topoLastChild(7)).toBe(TOPO_FALLBACK);
    expect(topoFirstElementChild(7)).toBe(TOPO_FALLBACK);
    expect(topoChildIds(7)).toBeNull();
    expect(topoElementChildIds(7)).toBeNull();
    expect(topoDescendantsOf(7)).toBeNull();
    expect(topoSubtreeIdNodes(7)).toBeNull();
  });

  it("refreshes the table view on Vec reallocation epoch bump without re-fetching header", () => {
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(1);
    expect(harness.headerCalls).toBe(1);

    // Move the table to a new linear-memory offset and bump epoch, leaving header in place.
    harness.tableOffset = 16384;
    harness.writeSlot(3, [4, 0, NONE, NONE, NONE, NONE, FLAG_ELEM, 0]);
    harness.hdrView()[0] = 2;

    expect(topoParentId(3)).toBe(4);
    expect(harness.viewCalls).toBe(2);
    expect(harness.dirCalls).toBe(2);
    expect(harness.headerCalls).toBe(1);
  });

  it("backs off dirty rebuild threshold when rebuilds get few fast-path hits and resets on reuse", () => {
    // Dirty episode 1: rebuilds on miss 16.
    harness.hdrView()[0] = 0;
    for (let i = 0; i < 15; i++) expect(topoParentId(3)).toBe(TOPO_FALLBACK);
    expect(harness.viewCalls).toBe(0);
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(1);

    // Dirty again after 0 clean hits: threshold backs off to 32.
    harness.hdrView()[0] = 0;
    for (let i = 0; i < 31; i++) expect(topoParentId(3)).toBe(TOPO_FALLBACK);
    expect(harness.viewCalls).toBe(1);
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(2);

    // 16 clean fast-path hits pay off the rebuild and reset threshold back to 16.
    for (let i = 0; i < 16; i++) expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(2);
    harness.hdrView()[0] = 0;
    for (let i = 0; i < 15; i++) expect(topoParentId(3)).toBe(TOPO_FALLBACK);
    expect(harness.viewCalls).toBe(2);
    expect(topoParentId(3)).toBe(1);
    expect(harness.viewCalls).toBe(3);
  });

  it("falls back for adjacentElementSibling when parent is unminted", () => {
    // Minted child under an unminted parent must not report null siblings from TOPO_NONE.
    harness.writeSlot(10, [UNMINTED, 0, NONE, NONE, NONE, NONE, FLAG_ELEM, 0]);
    expect(topoAdjacentElementSibling(10, true)).toBe(TOPO_FALLBACK);
    expect(topoAdjacentElementSibling(10, false)).toBe(TOPO_FALLBACK);
  });

  it("falls back cleanly when opts omits topology callbacks", () => {
    harness.enabled = false;
    resetTopologyCache();
    expect(topoParentId(3)).toBe(TOPO_FALLBACK);
    expect(readParentId(3)).toBe(99);
    expect(harness.fallbackParentCalls).toBe(1);
  });
});

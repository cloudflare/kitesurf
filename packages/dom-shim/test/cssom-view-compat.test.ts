// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM View geometry and hit-testing units, with negative controls for the
// behaviors each fix must preserve.

import { describe, expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { DOCUMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import { initState } from "../src/state.js";
import type { BuildDocumentOpts } from "../src/state.js";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import { cheapHit, cheapHitAll, isPointInViewport } from "../src/layout/cheap.js";
import { normalizeScrollArgs } from "../src/util/scroll-args.js";
import { DOMRect, DOMRectReadOnly, makeDomRectList } from "../src/element/rect.js";

// The shim reads a handful of DomHandle members; these fakes supply only those.
function asDomHandle(stub: object): DomHandle {
  const value: unknown = stub;
  return value as DomHandle;
}

function initFakeDom(stub: object, options: Partial<BuildDocumentOpts> = {}): void {
  initState(asDomHandle(stub), "about:blank", "", {
    pageUrl: "about:blank",
    initialCookieString: "",
    ...options,
  });
}

describe("scroll argument normalization", () => {
  it("normalizes absent, empty, and numeric arguments and rejects invalid forms", () => {
    // Zero arguments keeps the legacy no-op signal so callers do not write.
    expect(normalizeScrollArgs([], "scrollTo")).toBeNull();
    expect(normalizeScrollArgs([undefined], "scrollTo")).toEqual({
      left: null,
      top: null,
      behavior: "auto",
    });
    expect(normalizeScrollArgs([null], "scrollTo")).toEqual({
      left: null,
      top: null,
      behavior: "auto",
    });
    expect(normalizeScrollArgs([{ left: "12.5" }], "scrollTo")).toEqual({
      left: 12.5,
      top: null,
      behavior: "auto",
    });
    expect(normalizeScrollArgs([{ left: Number.NaN }], "scrollTo")).toEqual({
      left: 0,
      top: null,
      behavior: "auto",
    });
    expect(normalizeScrollArgs([10, Number.POSITIVE_INFINITY], "scrollTo")).toEqual({
      left: 10,
      top: 0,
      behavior: "auto",
    });
    expect(() => normalizeScrollArgs([1], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs(["foo"], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([true], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([{ behavior: "invalid" }], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([{ behavior: null }], "scrollTo")).toThrow(TypeError);
  });
});

interface CheapNodeSpec {
  nodeType: number;
  localName?: string;
  nodeValue?: string;
  attributes?: string[];
  children?: number[];
}

function installCheapTree(specs: Map<number, CheapNodeSpec>): void {
  const stub = {
    documentNodeId: () => 1,
    viewportSize: () => new Uint32Array([800, 600]),
    childIds: (id: number) => new Uint32Array(specs.get(id)?.children ?? []),
    nodeInfo: (id: number) => {
      const spec = specs.get(id);
      if (!spec) return null;
      return {
        nodeType: spec.nodeType,
        localName: spec.localName ?? "",
        nodeValue: spec.nodeValue ?? "",
        attributes: spec.attributes ?? [],
      };
    },
    parentId: () => -1,
    assignedSlotOf: () => -1,
    shadowHostId: () => -1,
    containingShadowRootId: () => -1,
    querySelector: () => -1,
  };
  initFakeDom(stub);
  // Invalidate the cheap layout cache so the new tree is laid out.
  bumpMutationSeq();
}

function overlapTree(childStyle?: string): Map<number, CheapNodeSpec> {
  return new Map<number, CheapNodeSpec>([
    [1, { nodeType: DOCUMENT_NODE, children: [2] }],
    [2, { nodeType: ELEMENT_NODE, localName: "html", children: [3] }],
    [3, { nodeType: ELEMENT_NODE, localName: "body", children: [4] }],
    [4, { nodeType: ELEMENT_NODE, localName: "div", children: [5] }],
    [
      5,
      {
        nodeType: ELEMENT_NODE,
        localName: "div",
        attributes: childStyle === undefined ? [] : ["style", childStyle],
      },
    ],
  ]);
}

describe("cheap hit testing", () => {
  it("rejects points outside the viewport", () => {
    initFakeDom({ viewportSize: () => new Uint32Array([800, 600]) });
    expect(isPointInViewport(-1, 5)).toBe(false);
    expect(isPointInViewport(5, -1)).toBe(false);
    expect(isPointInViewport(Number.NaN, 5)).toBe(false);
    expect(isPointInViewport(Number.POSITIVE_INFINITY, 5)).toBe(false);
    expect(isPointInViewport(0, 0)).toBe(true);
    expect(isPointInViewport(799.9, 599.9)).toBe(true);
    expect(isPointInViewport(800, 0)).toBe(false);
    expect(isPointInViewport(0, 600)).toBe(false);
  });

  it("skips pointer-events: none and hits the element behind it", () => {
    installCheapTree(overlapTree("pointer-events:none"));
    const hits = cheapHitAll(10, 10);
    expect(hits).not.toContain(5);
    expect(hits[0]).toBe(4);
    expect(cheapHit(10, 10)).toBe(4);
    // Negative control: the child wins when pointer-events is not none.
    installCheapTree(overlapTree());
    expect(cheapHitAll(10, 10)[0]).toBe(5);
    expect(cheapHit(10, 10)).toBe(5);
  });

  it("sorts a negative z-index child behind its parent", () => {
    installCheapTree(overlapTree("position:relative;z-index:-1"));
    expect(cheapHitAll(10, 10)[0]).toBe(4);
    expect(cheapHit(10, 10)).toBe(4);
    // Negative control: without a negative z-index the child stays in front.
    installCheapTree(overlapTree("position:relative"));
    expect(cheapHitAll(10, 10)[0]).toBe(5);
  });

  it("hit-tests subpixel coordinates without truncating", () => {
    installCheapTree(overlapTree());
    expect(cheapHitAll(10.5, 10.25)).toContain(5);
    expect(cheapHit(0.25, 0.5)).toBe(5);
    // The upper and left bounds are exclusive.
    expect(cheapHitAll(800, 10)).toEqual([]);
    expect(cheapHitAll(-0.5, 10)).toEqual([]);
    expect(cheapHit(800, 10)).toBe(-1);
  });
});

describe("DOMRect validation", () => {
  it("validates init, defaults absent or null, and preserves NaN", () => {
    expect(() => Reflect.apply(DOMRectReadOnly.fromRect, DOMRectReadOnly, [1])).toThrow(TypeError);
    expect(() => Reflect.apply(DOMRect.fromRect, DOMRect, ["x"])).toThrow(TypeError);
    const rect = DOMRectReadOnly.fromRect();
    expect([rect.x, rect.y, rect.width, rect.height]).toEqual([0, 0, 0, 0]);
    expect(DOMRectReadOnly.fromRect(null).width).toBe(0);
    expect(Number.isNaN(DOMRectReadOnly.fromRect({ x: Number.NaN }).x)).toBe(true);
  });

  it("indexes DOMRectList rects with ToUint32 semantics", () => {
    const list = makeDomRectList([new DOMRect(1, 2, 3, 4), new DOMRect(5, 6, 7, 8)]);
    expect(list.item(1.9)?.x).toBe(5);
    expect(list.item(-1)).toBeNull();
    expect(list.item(2)).toBeNull();
    expect(list.item(Number.NaN)?.x).toBe(1);
  });
});

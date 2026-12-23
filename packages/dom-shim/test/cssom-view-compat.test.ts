// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM View geometry, scrolling, and hit-testing units, with negative controls for the
// behaviors each fix must preserve.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { DOCUMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import { GenericNode } from "../src/node-base.js";
import { cache } from "../src/registries.js";
import { initState, setNodeFor } from "../src/state.js";
import type { AuthScrollInfoSnapshot, BuildDocumentOpts } from "../src/state.js";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import { ksInternals } from "../src/internals.js";
import {
  computeEffectiveCssZoom,
  computeElementScrollDimensions,
  performElementScroll,
  scrollOffset,
  setScrollOffset,
} from "../src/layout/scroll.js";
import type { ElementLike } from "../src/layout/scroll.js";
import {
  cheapHit,
  cheapHitAll,
  filterHitCandidatesForRoot,
  isPointInViewport,
} from "../src/layout/cheap.js";
import {
  normalizeScrollArgs,
  normalizeScrollIntoViewOptions,
  resolveScrollBehavior,
} from "../src/util/scroll-args.js";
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

type FrameCallback = (time: number) => void;
let frameQueue: FrameCallback[] = [];
let frameHandle = 0;

beforeEach(() => {
  frameQueue = [];
  frameHandle = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: FrameCallback) => {
    frameQueue.push(callback);
    frameHandle += 1;
    return frameHandle;
  });
  vi.stubGlobal("cancelAnimationFrame", () => {});
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function flushFrame(time: number): void {
  const batch = frameQueue;
  frameQueue = [];
  for (const callback of batch) callback(time);
}

interface ScrollFixture {
  readonly dom: DomHandle;
  readonly position: () => { x: number; y: number };
  readonly writes: Array<{ id: number; x: number; y: number }>;
}

function scrollFixture(max = 250, client = 100): ScrollFixture {
  const position = { x: 0, y: 0 };
  const writes: Array<{ id: number; x: number; y: number }> = [];
  const snapshot = (): AuthScrollInfoSnapshot => ({
    scrollTop: position.y,
    scrollLeft: position.x,
    scrollWidth: max,
    scrollHeight: max,
    clientWidth: client,
    clientHeight: client,
    clientTop: 0,
    clientLeft: 0,
    contentWidth: client,
    contentHeight: client,
    hasBox: true,
    overflowsX: true,
    overflowsY: true,
    userScrollableX: true,
    userScrollableY: true,
    stopScrollChainX: false,
    stopScrollChainY: false,
  });
  const stub = {
    nodeScrollInfo: () => snapshot(),
    setNodeScrollOffset: (id: number, x: number, y: number) => {
      position.x = x;
      position.y = y;
      writes.push({ id, x, y });
      return { x, y };
    },
    querySelector: (selector: string) => (selector === "html" ? 2 : selector === "body" ? 3 : -1),
    parentId: () => -1,
    documentNodeId: () => 1,
    viewportSize: () => new Uint32Array([800, 600]),
    assignedSlotOf: () => -1,
    shadowHostId: () => -1,
    containingShadowRootId: () => -1,
  };
  return { dom: asDomHandle(stub), position: () => ({ ...position }), writes };
}

function elementNode(id: number): GenericNode {
  return new GenericNode(id, {
    nodeType: ELEMENT_NODE,
    nodeName: "DIV",
    localName: "div",
    nodeValue: "",
  });
}

// Listener dispatch resolves a numeric target through the live-wrapper cache, so the fake node
// must be registered there as well as through nodeFor.
function registerElement(id: number, node: GenericNode): void {
  cache.set(id, node);
  setNodeFor((nodeId) => (nodeId === id ? node : null));
}

describe("scroll argument normalization", () => {
  it("treats an absent or empty ScrollToOptions as a no-op", () => {
    // Zero arguments keeps the legacy no-op signal so callers do not write or cancel a scroll.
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
  });

  it("throws for a primitive single argument or an invalid behavior", () => {
    expect(() => normalizeScrollArgs([1], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs(["foo"], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([true], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([{ behavior: "invalid" }], "scrollTo")).toThrow(TypeError);
    expect(() => normalizeScrollArgs([{ behavior: null }], "scrollTo")).toThrow(TypeError);
  });

  it("coerces numeric axes and keeps undefined axes null", () => {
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
  });

  it("resolves option behavior against computed scroll-behavior", () => {
    expect(resolveScrollBehavior("auto", "smooth")).toBe("smooth");
    expect(resolveScrollBehavior("instant", "smooth")).toBe("instant");
    expect(resolveScrollBehavior("smooth", "auto")).toBe("smooth");
    // Negative control: auto against a non-smooth computed value is an instant jump.
    expect(resolveScrollBehavior("auto", "auto")).toBe("instant");
    expect(resolveScrollBehavior("auto", null)).toBe("instant");
    expect(resolveScrollBehavior("auto", "  SMOOTH ")).toBe("smooth");
  });

  it("parses scrollIntoView options including container", () => {
    expect(normalizeScrollIntoViewOptions({ container: "nearest", block: "center" })).toEqual({
      behavior: "auto",
      block: "center",
      inline: "nearest",
      container: "nearest",
    });
    expect(() => normalizeScrollIntoViewOptions({ container: "parent" })).toThrow(TypeError);
    expect(() => normalizeScrollIntoViewOptions({ block: "middle" })).toThrow(TypeError);
    expect(normalizeScrollIntoViewOptions(false)).toEqual({
      behavior: "auto",
      block: "end",
      inline: "nearest",
      container: "all",
    });
    expect(normalizeScrollIntoViewOptions(true)).toEqual({
      behavior: "auto",
      block: "start",
      inline: "nearest",
      container: "all",
    });
    expect(normalizeScrollIntoViewOptions(null).container).toBe("all");
  });
});

describe("smooth scroll controller", () => {
  it("animates over multiple frames and fires scrollend once", () => {
    const fixture = scrollFixture();
    initFakeDom(fixture.dom);
    const node = elementNode(10);
    registerElement(10, node);
    let scrollEvents = 0;
    let scrollendEvents = 0;
    node.addEventListener("scroll", () => {
      scrollEvents += 1;
    });
    node.addEventListener("scrollend", () => {
      scrollendEvents += 1;
    });

    performElementScroll(node, null, 250, "smooth");
    flushFrame(0);
    flushFrame(60);

    expect(fixture.position().y).toBeGreaterThan(0);
    expect(fixture.position().y).toBeLessThan(250);
    expect(scrollEvents).toBeGreaterThan(0);
    expect(scrollendEvents).toBe(0);

    flushFrame(120);
    expect(fixture.position().y).toBe(250);
    expect(scrollendEvents).toBe(1);

    flushFrame(180);
    expect(scrollendEvents).toBe(1);
  });

  it("keeps an in-flight smooth scroll when a zero-delta scroll is requested", () => {
    const fixture = scrollFixture();
    initFakeDom(fixture.dom);
    const node = elementNode(10);
    registerElement(10, node);
    let scrollendEvents = 0;
    node.addEventListener("scrollend", () => {
      scrollendEvents += 1;
    });

    performElementScroll(node, null, 250, "smooth");
    flushFrame(0);
    flushFrame(60);
    const midpoint = fixture.position().y;
    expect(midpoint).toBeGreaterThan(0);
    expect(midpoint).toBeLessThan(250);

    performElementScroll(node, null, midpoint, "smooth");
    flushFrame(120);
    expect(fixture.position().y).toBe(250);
    expect(scrollendEvents).toBe(1);
  });

  it("cancels an in-flight smooth scroll on an instant scroll", () => {
    const fixture = scrollFixture();
    initFakeDom(fixture.dom);
    const node = elementNode(10);
    registerElement(10, node);

    performElementScroll(node, null, 250, "smooth");
    flushFrame(0);
    flushFrame(60);
    expect(fixture.position().y).toBeGreaterThan(0);

    performElementScroll(node, null, 30, "instant");
    expect(fixture.position().y).toBe(30);
    const writesAfterInstant = fixture.writes.length;
    flushFrame(120);
    expect(fixture.position().y).toBe(30);
    expect(fixture.writes.length).toBe(writesAfterInstant);
  });

  it("cancels an in-flight smooth scroll on a wheel scroll", () => {
    const fixture = scrollFixture();
    initFakeDom(fixture.dom);
    const node = elementNode(10);
    registerElement(10, node);

    performElementScroll(node, null, 250, "smooth");
    flushFrame(0);
    flushFrame(60);

    const scrollByWheel = ksInternals.scrollByWheel;
    expect(typeof scrollByWheel).toBe("function");
    scrollByWheel?.(10, 0, 40);

    const afterWheel = fixture.position().y;
    expect(afterWheel).toBeGreaterThan(0);
    expect(afterWheel).toBeLessThan(250);

    flushFrame(120);
    expect(fixture.position().y).toBe(afterWheel);
  });

  it("animates the viewport offset through the same controller", () => {
    const fixture = scrollFixture();
    initFakeDom(fixture.dom);

    setScrollOffset(0, 200, true, null, "smooth");
    flushFrame(0);
    flushFrame(60);
    const midpoint = scrollOffset().y;
    expect(midpoint).toBeGreaterThan(0);
    expect(midpoint).toBeLessThan(200);

    flushFrame(120);
    expect(scrollOffset().y).toBe(200);
  });
});

function scrollInfo(overrides: Partial<AuthScrollInfoSnapshot>): AuthScrollInfoSnapshot {
  return {
    scrollTop: 0,
    scrollLeft: 0,
    scrollWidth: 0,
    scrollHeight: 0,
    clientWidth: 0,
    clientHeight: 0,
    clientTop: 0,
    clientLeft: 0,
    contentWidth: 0,
    contentHeight: 0,
    hasBox: true,
    overflowsX: false,
    overflowsY: false,
    userScrollableX: false,
    userScrollableY: false,
    stopScrollChainX: false,
    stopScrollChainY: false,
    ...overrides,
  };
}

describe("scroll dimensions and effective zoom", () => {
  it("does not double-count the client box when nothing overflows", () => {
    expect(
      computeElementScrollDimensions(
        scrollInfo({
          clientWidth: 100,
          scrollWidth: 100,
          contentWidth: 80,
          clientHeight: 50,
          scrollHeight: 50,
          contentHeight: 40,
        }),
      ),
    ).toEqual({ scrollWidth: 100, scrollHeight: 50 });
  });

  it("reports the overflowing scroll area", () => {
    expect(
      computeElementScrollDimensions(
        scrollInfo({ clientWidth: 100, scrollWidth: 250, contentWidth: 250 }),
      ).scrollWidth,
    ).toBe(250);
  });

  it("reports zero for a boxless element", () => {
    expect(
      computeElementScrollDimensions(
        scrollInfo({ hasBox: false, clientWidth: 100, scrollWidth: 100 }),
      ),
    ).toEqual({ scrollWidth: 0, scrollHeight: 0 });
  });

  it("multiplies ancestor zoom and defaults detached elements to 1", () => {
    const zoomById = new Map<number, string>([
      [10, "1.5"],
      [11, "2"],
    ]);
    initFakeDom(
      {},
      {
        getComputedStyleValueForAuthId: (id, name) =>
          name === "zoom" ? (zoomById.get(id) ?? "1") : null,
      },
    );
    const outer: ElementLike = { _id: 10, isConnected: true, parentElement: null };
    const inner: ElementLike = { _id: 11, isConnected: true, parentElement: outer };
    expect(computeEffectiveCssZoom(inner)).toBe(3);
    // Negative control: a detached subtree ignores the ancestor chain.
    const detached: ElementLike = { _id: 11, isConnected: false, parentElement: outer };
    expect(computeEffectiveCssZoom(detached)).toBe(1);
    expect(computeEffectiveCssZoom(null)).toBe(1);
  });

  it("parses percentage zoom", () => {
    initFakeDom(
      {},
      {
        getComputedStyleValueForAuthId: (id, name) =>
          name === "zoom" && id === 20 ? "150%" : "normal",
      },
    );
    expect(computeEffectiveCssZoom({ _id: 20, isConnected: true, parentElement: null })).toBe(1.5);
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
  });

  it("hits the child when pointer-events is not none (negative control)", () => {
    installCheapTree(overlapTree());
    expect(cheapHitAll(10, 10)[0]).toBe(5);
    expect(cheapHit(10, 10)).toBe(5);
  });

  it("sorts a negative z-index child behind its parent", () => {
    installCheapTree(overlapTree("position:relative;z-index:-1"));
    expect(cheapHitAll(10, 10)[0]).toBe(4);
    expect(cheapHit(10, 10)).toBe(4);
  });

  it("keeps the child in front without a negative z-index (negative control)", () => {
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

  it("deduplicates retargeted shadow descendants in order", () => {
    const hits = [{ _id: 9001 }, { _id: 9002 }, { _id: 9003 }];
    const result = filterHitCandidatesForRoot({}, hits, (node) =>
      node._id === 9002 ? hits[0] : node,
    );
    expect(result.map((hit) => hit._id)).toEqual([9001, 9003]);
  });
});

describe("DOMRect validation", () => {
  it("throws for a primitive DOMRectInit", () => {
    expect(() => Reflect.apply(DOMRectReadOnly.fromRect, DOMRectReadOnly, [1])).toThrow(TypeError);
    expect(() => Reflect.apply(DOMRect.fromRect, DOMRect, ["x"])).toThrow(TypeError);
  });

  it("defaults an absent or null init", () => {
    const rect = DOMRectReadOnly.fromRect();
    expect([rect.x, rect.y, rect.width, rect.height]).toEqual([0, 0, 0, 0]);
    expect(DOMRectReadOnly.fromRect(null).width).toBe(0);
  });

  it("derives left and right from a negative width", () => {
    const rect = DOMRectReadOnly.fromRect({ x: 10, width: -5 });
    expect(rect.left).toBe(5);
    expect(rect.right).toBe(10);
  });

  it("preserves NaN coordinates", () => {
    expect(Number.isNaN(DOMRectReadOnly.fromRect({ x: Number.NaN }).x)).toBe(true);
  });

  it("serializes all eight members", () => {
    const json = DOMRectReadOnly.fromRect({ x: 1, y: 2, width: 3, height: 4 }).toJSON();
    expect(Object.keys(json).sort()).toEqual([
      "bottom",
      "height",
      "left",
      "right",
      "top",
      "width",
      "x",
      "y",
    ]);
  });
});

describe("DOMRectList", () => {
  it("brands and indexes rects with ToUint32 semantics", () => {
    const list = makeDomRectList([new DOMRect(1, 2, 3, 4), new DOMRect(5, 6, 7, 8)]);
    expect(Object.prototype.toString.call(list)).toBe("[object DOMRectList]");
    expect(list.length).toBe(2);
    expect(list.item(0)?.x).toBe(1);
    expect(list.item(1.9)?.x).toBe(5);
    expect(list.item(-1)).toBeNull();
    expect(list.item(2)).toBeNull();
    expect(list.item(Number.NaN)?.x).toBe(1);
    expect([...list].map((rect) => rect.x)).toEqual([1, 5]);
  });
});

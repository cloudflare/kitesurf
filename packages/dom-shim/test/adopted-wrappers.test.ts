// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it, vi } from "vitest";
import { parseFrameDocument, type ParsedElement } from "../src/parser.js";
import {
  installDetachedWrapperHooks,
  setWrapperSweepScheduler,
  sweepDetachedWrappers,
} from "../src/detached-wrappers.js";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import { adoptIntoDom, GenericNode, pageSource } from "../src/node-base.js";
import {
  adoptedWrappers,
  cache,
  liveWrapper,
  resetRegistries,
  weakAdoptedWrappers,
  weakWrappers,
} from "../src/registries.js";
import { dom } from "../src/state.js";
import { collectGarbage, collectUntil } from "./collect-garbage.js";

const ELEMENT = 1;
const HOST = 2;
const TREE_NODES = 3;
const RECLAIM_FLAG_PENDING = 1 << 28;
const RECLAIM_FLAG_GONE = 1 << 29;
const RECLAIM_FLAG_HAS_NAMES = 1 << 30;
const RECLAIM_FLAG_OVERFLOW = 0x8000_0000;
const RECLAIM_MAX_VISIT_NODES = 16_384;

// A wasm DOM with only the calls that adoption and the sweep make. Every document, the page's one
// included, is <body><section><p>text</p></section></body>.
const fake = vi.hoisted(() => {
  interface FakeNode {
    nodeType: number;
    nodeName: string;
    localName: string;
    nodeValue: string;
    parent: number;
    children: number[];
    attributes: string[];
  }
  class FakeHandle {
    static parseXml() {
      return { error: "not well-formed", free() {} };
    }
    nodes = new Map<number, FakeNode>();
    pendingImages = new Set<number>();
    shadowRoots = new Map<number, number>();
    reclaimCandidateCalls = 0;
    dropDetachedRootsCalls = 0;
    nextId = 0;
    constructor() {
      let parent = this.add(9, "#document");
      for (const name of ["html", "body", "section", "p"]) {
        const child = this.createElement(name);
        this.appendChildNode(parent, child);
        parent = child;
      }
      this.appendChildNode(parent, this.createTextNode("text"));
    }
    add(nodeType: number, nodeName: string, nodeValue = ""): number {
      const localName = nodeType === 1 ? nodeName.toLowerCase() : "";
      const node = {
        nodeType,
        nodeName,
        localName,
        nodeValue,
        parent: -1,
        children: [],
        attributes: [],
      };
      this.nodes.set(this.nextId, node);
      return this.nextId++;
    }
    createElement(name: string): number {
      return this.add(1, name.toUpperCase());
    }
    createTextNode(text: string): number {
      return this.add(3, "#text", text);
    }
    documentNodeId(): number {
      return 0;
    }
    nodeCount(): number {
      return this.nodes.size;
    }
    nodeInfo(id: number): FakeNode | null {
      return this.nodes.get(id) ?? null;
    }
    textContent(id: number): string {
      return this.nodes.get(id)?.nodeValue ?? "";
    }
    childIds(id: number): number[] {
      return this.nodes.get(id)?.children.slice() ?? [];
    }
    parentId(id: number): number {
      return this.nodes.get(id)?.parent ?? -1;
    }
    descendantsOf(id: number): number[] {
      return this.childIds(id).flatMap((child) => [child, ...this.descendantsOf(child)]);
    }
    querySelectorAll(): number[] {
      return [2];
    }
    detach(id: number): void {
      const node = this.nodes.get(id);
      if (!node) return;
      const parent = this.nodes.get(node.parent);
      if (parent) parent.children = parent.children.filter((child) => child !== id);
      node.parent = -1;
    }
    appendChildNode(parent: number, child: number): void {
      this.detach(child);
      this.nodes.get(parent)?.children.push(child);
      const node = this.nodes.get(child);
      if (node) node.parent = parent;
    }
    removeNode(id: number): void {
      this.detach(id);
    }
    private pushChildren(id: number, stack: number[]): void {
      const node = this.nodes.get(id);
      if (!node) return;
      for (const child of node.children) stack.push(child);
      const shadow = this.shadowRoots.get(id);
      if (shadow !== undefined) stack.push(shadow);
    }
    private isDetachedRoot(id: number): boolean {
      if (id === 0 || !this.nodes.has(id)) return false;
      if (this.parentId(id) >= 0) return false;
      for (const shadow of this.shadowRoots.values()) if (shadow === id) return false;
      return true;
    }
    private hasUnprefixedId(id: number): boolean {
      const node = this.nodes.get(id);
      if (!node || node.nodeType !== 1) return false;
      for (let i = 0; i + 1 < node.attributes.length; i += 2) {
        if (node.attributes[i] === "id" && node.attributes[i + 1] !== "") return true;
      }
      return false;
    }
    private subtreeHasPendingImage(root: number): boolean {
      if (this.pendingImages.size === 0) return false;
      const stack = [root];
      while (stack.length > 0) {
        const id = stack.pop()!;
        if (this.pendingImages.has(id)) return true;
        this.pushChildren(id, stack);
      }
      return false;
    }
    reclaimCandidates(roots: Uint32Array, maxIds: number): Uint32Array {
      this.reclaimCandidateCalls++;
      const out = [0];
      if (roots.length === 0) return Uint32Array.from(out);
      const hasPendingImages = this.pendingImages.size > 0;
      let emitted = 0;
      let visited = 0;
      let processed = 0;
      for (let index = 0; index < roots.length; index++) {
        if (index > 0 && (emitted >= maxIds || visited >= RECLAIM_MAX_VISIT_NODES)) {
          break;
        }
        const extRoot = roots[index];
        if (!this.nodes.has(extRoot) || !this.isDetachedRoot(extRoot)) {
          out.push(extRoot, RECLAIM_FLAG_GONE);
          processed++;
          continue;
        }
        const stack = [extRoot];
        const rootIds: number[] = [];
        let hasPending = false;
        let hasNames = false;
        let overflowed = false;
        let rootVisited = 0;
        while (stack.length > 0) {
          const id = stack.pop()!;
          rootVisited++;
          if (hasPendingImages && this.pendingImages.has(id)) {
            hasPending = true;
            break;
          }
          const nodeHasId = this.hasUnprefixedId(id);
          if (nodeHasId) hasNames = true;
          if (rootIds.length >= maxIds) {
            overflowed = true;
            break;
          }
          rootIds.push(id);
          this.pushChildren(id, stack);
        }
        if (hasPending) {
          out.push(extRoot, RECLAIM_FLAG_PENDING);
          visited += rootVisited;
          processed++;
          continue;
        }
        if (overflowed) {
          if (index > 0) break;
          out.push(extRoot, RECLAIM_FLAG_OVERFLOW);
          processed++;
          break;
        }
        if (index > 0 && emitted + rootIds.length > maxIds) break;
        let meta = rootIds.length;
        if (hasNames) meta |= RECLAIM_FLAG_HAS_NAMES;
        out.push(extRoot, meta, ...rootIds);
        emitted += rootIds.length;
        visited += rootVisited;
        processed++;
      }
      out[0] = processed;
      return Uint32Array.from(out);
    }
    dropDetachedRoots(roots: Uint32Array): Uint32Array {
      this.dropDetachedRootsCalls++;
      const seen = new Set<number>();
      const resolved: number[] = [];
      for (const ext of roots) {
        if (this.nodes.has(ext) && ext !== 0 && !seen.has(ext)) {
          seen.add(ext);
          resolved.push(ext);
        }
      }
      const dropped: number[] = [];
      for (const root of resolved) {
        if (!this.isDetachedRoot(root)) continue;
        if (this.subtreeHasPendingImage(root)) continue;
        if (this.dropNode(root)) dropped.push(root);
      }
      return Uint32Array.from(dropped);
    }
    dropNode(id: number): boolean {
      if (!this.nodes.has(id)) return false;
      const stack = [id];
      while (stack.length > 0) {
        const current = stack.pop()!;
        this.pendingImages.delete(current);
        const shadow = this.shadowRoots.get(current);
        if (shadow !== undefined) {
          this.shadowRoots.delete(current);
          stack.push(shadow);
        }
        const node = this.nodes.get(current);
        if (node) for (const child of node.children) stack.push(child);
        this.nodes.delete(current);
      }
      return true;
    }
    detachedRoots(ids: Uint32Array): number[] {
      return Array.from(ids, (id) => {
        if (!this.nodes.has(id)) return -2;
        let root = id;
        while (this.parentId(root) >= 0) root = this.parentId(root);
        return root === 0 ? -1 : root;
      });
    }
    imageIsPending(id: number): boolean {
      return this.pendingImages.has(id);
    }
    pendingImagesCount(): number {
      return this.pendingImages.size;
    }
  }
  return { FakeHandle, dom: new FakeHandle() };
});

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: fake.dom,
}));

beforeEach(() => {
  resetRegistries();
  Object.assign(fake.dom, new fake.FakeHandle());
  installDetachedWrapperHooks(dom);
});

// Replaces what the host shows with a tree of a frame's XML that the HTML parser read, whose nodes
// keep parser wrappers in the page. Reading the body makes a wrapper that keeps that document.
function swap(): ParsedElement {
  for (const id of dom.childIds(HOST)) dom.removeNode(id);
  const section = parseFrameDocument("", "text/xml").body?.firstChild;
  if (!section) throw new Error("the parsed document has no tree");
  adoptIntoDom(pageSource(), section);
  dom.appendChildNode(HOST, section._id);
  return section;
}

function childOf(node: ParsedElement): ParsedElement {
  const child = node.firstChild;
  if (!child) throw new Error("missing child");
  return child;
}

function wrapperFor(id: number, localName: string): GenericNode {
  const info = { nodeType: ELEMENT, nodeName: localName.toUpperCase(), localName, nodeValue: "" };
  const wrapper = new GenericNode(id, info);
  cache.set(id, wrapper);
  return wrapper;
}

function detachedTree(children: number): { rootId: number; ids: number[]; root: GenericNode } {
  const rootId = dom.createElement("section");
  const root = wrapperFor(rootId, "section");
  const ids: number[] = [];
  for (let i = 0; i < children; i++) {
    const id = dom.createElement("p");
    dom.appendChildNode(rootId, id);
    wrapperFor(id, "p");
    ids.push(id);
  }
  return { rootId, ids, root };
}

it("frees every removed tree whose adopted wrappers are gone", { timeout: 30_000 }, async () => {
  swap();
  const baseline = dom.nodeCount();
  for (let i = 0; i < 10; i++) childOf(swap());
  expect(dom.nodeCount()).toBe(baseline + 10 * TREE_NODES);

  sweepDetachedWrappers();
  await collectUntil(() => dom.nodeCount() === baseline);
  expect(dom.nodeCount()).toBe(baseline);
});

// Removes an adopted tree and returns the child's wrapper, the only one still held. nodeFor makes
// the second wrapper of the root when it looks up an adopted node that is already detached.
function removeAllButChild(): ParsedElement {
  const section = swap();
  dom.removeNode(section._id);
  const info = { nodeType: ELEMENT, nodeName: "SECTION", localName: "section", nodeValue: "" };
  const live = new GenericNode(section._id, info);
  cache.set(section._id, live);
  Reflect.set(section, "note", "adopted");
  Reflect.set(live, "note", "live");
  return childOf(section);
}

it("keeps a removed tree while a script holds one wrapper", { timeout: 30_000 }, async () => {
  const held = removeAllButChild();
  const sectionId = dom.parentId(held._id);
  expect(sweepDetachedWrappers()).toBeGreaterThan(0);
  expect(cache.has(sectionId) || adoptedWrappers.has(sectionId)).toBe(false);
  await collectGarbage();
  expect(dom.nodeInfo(held._id)).not.toBeNull();
  expect(Reflect.get(held.parentNode ?? {}, "note")).toBe("adopted");
  expect(Reflect.get(liveWrapper(sectionId) ?? {}, "note")).toBe("live");

  dom.appendChildNode(HOST, sectionId);
  expect(adoptedWrappers.get(held._id) === held).toBe(true);
  expect(adoptedWrappers.get(sectionId) === held.parentNode).toBe(true);
  expect(Reflect.get(cache.get(sectionId) ?? {}, "note")).toBe("live");
});

it("an adopted wrapper is the parent that its children report", () => {
  const section = swap();
  expect(childOf(section).parentNode === section).toBe(true);
});

it(
  "keeps a detached tree split over two sweep chunks across a mid-sweep GC",
  { timeout: 30_000 },
  async () => {
    const scheduled: Array<() => void> = [];
    setWrapperSweepScheduler((callback) => {
      scheduled.push(callback);
    });
    for (let i = 0; i < 2047; i++) {
      const id = dom.createElement("div");
      wrapperFor(id, "div");
    }
    const rootId = dom.createElement("section");
    const childId = dom.createElement("p");
    dom.appendChildNode(rootId, childId);
    let root: GenericNode | undefined = wrapperFor(rootId, "section");
    const held = wrapperFor(childId, "p");
    Reflect.set(root, "note", "kept");
    const rootRef = new WeakRef(root);
    root = undefined;

    let nowCalls = 0;
    const now = vi.spyOn(performance, "now").mockImplementation(() => {
      nowCalls++;
      return nowCalls === 1 ? 0 : 3;
    });
    try {
      bumpMutationSeq();
      expect(scheduled.length).toBe(1);
      scheduled.shift()?.();
      expect(scheduled.length).toBe(1);
      await collectGarbage();
      scheduled.shift()?.();
      await collectGarbage();
    } finally {
      now.mockRestore();
    }

    const kept = rootRef.deref();
    expect(kept).toBeDefined();
    expect(Reflect.get(kept ?? {}, "note")).toBe("kept");
    expect(dom.nodeInfo(held._id)).not.toBeNull();
  },
);

it(
  "skips a whole detached tree in one piece when an image is pending",
  { timeout: 30_000 },
  async () => {
    const scheduled: Array<() => void> = [];
    setWrapperSweepScheduler((callback) => {
      scheduled.push(callback);
    });
    const { rootId, ids } = detachedTree(2048);
    const imgId = dom.createElement("img");
    dom.appendChildNode(rootId, imgId);
    wrapperFor(imgId, "img");
    fake.dom.pendingImages.add(imgId);

    bumpMutationSeq();
    expect(scheduled.length).toBe(1);
    scheduled.shift()?.();
    expect(scheduled.length).toBe(0);
    expect(cache.has(rootId)).toBe(true);
    expect(cache.has(imgId)).toBe(true);
    for (const id of ids) expect(cache.has(id)).toBe(true);
    expect(weakWrappers.size).toBe(0);
    expect(adoptedWrappers.size).toBe(0);
  },
);

it(
  "a stale reclaim callback keeps a re-demoted root in demotedRoots",
  { timeout: 30_000 },
  async () => {
    const rootId = dom.createElement("section");
    const childId = dom.createElement("p");
    dom.appendChildNode(rootId, childId);
    const root = wrapperFor(rootId, "section");
    const held = wrapperFor(childId, "p");
    Reflect.set(root, "note", "kept");

    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    expect(cache.has(rootId)).toBe(false);
    expect(liveWrapper(rootId) === root).toBe(true);

    dom.appendChildNode(HOST, rootId);
    expect(cache.get(rootId) === root).toBe(true);
    expect(cache.get(childId) === held).toBe(true);

    dom.removeNode(rootId);
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    expect(cache.has(rootId)).toBe(false);
    expect(liveWrapper(rootId) === root).toBe(true);
    await collectGarbage();

    dom.appendChildNode(HOST, rootId);
    expect(dom.nodeInfo(rootId)).not.toBeNull();
    expect(cache.get(rootId) === root).toBe(true);
    expect(cache.get(childId) === held).toBe(true);
    expect(Reflect.get(root, "note")).toBe("kept");
  },
);

it("batches detached tree reclamation", { timeout: 30_000 }, async () => {
  const baseline = dom.nodeCount();
  for (let i = 0; i < 10; i++) detachedTree(10);
  expect(sweepDetachedWrappers()).toBeGreaterThan(0);
  await collectUntil(() => dom.nodeCount() === baseline);
  expect(dom.nodeCount()).toBe(baseline);
  expect(fake.dom.reclaimCandidateCalls).toBeLessThan(10);
  expect(fake.dom.dropDetachedRootsCalls).toBeLessThan(10);
  expect(weakWrappers.size).toBe(0);
  expect(weakAdoptedWrappers.size).toBe(0);
});

it(
  "keeps a split subtree while a held wrapper lives in another group",
  { timeout: 30_000 },
  async () => {
    const root0Id = dom.createElement("section");
    const sId = dom.createElement("div");
    const xId = dom.createElement("span");
    dom.appendChildNode(root0Id, sId);
    dom.appendChildNode(sId, xId);
    wrapperFor(root0Id, "section");
    wrapperFor(sId, "div");
    const x = wrapperFor(xId, "span");
    Reflect.set(x, "note", "kept");
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);

    dom.removeNode(sId);
    const yId = dom.createElement("p");
    dom.appendChildNode(sId, yId);
    wrapperFor(yId, "p");
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    await collectGarbage();

    expect(dom.nodeInfo(sId)).not.toBeNull();
    expect(dom.nodeInfo(xId)).not.toBeNull();
    expect(liveWrapper(xId) === x).toBe(true);
    expect(Reflect.get(x, "note")).toBe("kept");

    dom.appendChildNode(HOST, sId);
    expect(cache.get(xId) === x).toBe(true);
    expect(Reflect.get(cache.get(xId) ?? {}, "note")).toBe("kept");
  },
);

it(
  "does not retry a held split subtree until another group is collected",
  { timeout: 30_000 },
  async () => {
    const baseline = dom.nodeCount();
    const root0Id = dom.createElement("section");
    const sId = dom.createElement("div");
    const xId = dom.createElement("span");
    dom.appendChildNode(root0Id, sId);
    dom.appendChildNode(sId, xId);
    wrapperFor(root0Id, "section");
    wrapperFor(sId, "div");
    let x: GenericNode | undefined = wrapperFor(xId, "span");
    Reflect.set(x, "note", "held");
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);

    dom.removeNode(sId);
    const yId = dom.createElement("p");
    dom.appendChildNode(sId, yId);
    wrapperFor(yId, "p");
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    await collectGarbage();

    const before = fake.dom.reclaimCandidateCalls;
    for (let i = 0; i < 3; i++) sweepDetachedWrappers();
    expect(fake.dom.reclaimCandidateCalls).toBe(before);

    x = undefined;
    await collectUntil(() => dom.nodeCount() === baseline);
    expect(dom.nodeCount()).toBe(baseline);
  },
);

it(
  "frees a tree whose pending image settles before the next sweep",
  { timeout: 30_000 },
  async () => {
    const scheduled: Array<() => void> = [];
    setWrapperSweepScheduler((callback) => {
      scheduled.push(callback);
    });
    const baseline = dom.nodeCount();
    const { rootId } = detachedTree(2);
    const imgId = dom.createElement("img");
    dom.appendChildNode(rootId, imgId);
    wrapperFor(imgId, "img");
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    fake.dom.pendingImages.add(imgId);
    await collectGarbage();
    expect(dom.nodeInfo(rootId)).not.toBeNull();

    fake.dom.pendingImages.clear();
    bumpMutationSeq();
    expect(scheduled.length).toBe(1);
    scheduled.shift()?.();
    await new Promise((resolve) => queueMicrotask(resolve));
    expect(dom.nodeInfo(rootId)).toBeNull();
    expect(dom.nodeCount()).toBe(baseline);
  },
);

it("retries a busy reclaim batch on the next sweep", { timeout: 30_000 }, async () => {
  const scheduled: Array<() => void> = [];
  setWrapperSweepScheduler((callback) => {
    scheduled.push(callback);
  });
  const baseline = dom.nodeCount();
  const { rootId } = detachedTree(2);
  expect(sweepDetachedWrappers()).toBeGreaterThan(0);
  const original = dom.reclaimCandidates.bind(dom);
  let busy = true;
  const spy = vi.spyOn(dom, "reclaimCandidates").mockImplementation((roots, maxIds) => {
    if (busy) {
      busy = false;
      return new Uint32Array([0]);
    }
    return original(roots, maxIds);
  });
  try {
    await collectGarbage();
    expect(dom.nodeInfo(rootId)).not.toBeNull();
    bumpMutationSeq();
    expect(scheduled.length).toBe(1);
    scheduled.shift()?.();
    await new Promise((resolve) => queueMicrotask(resolve));
    expect(dom.nodeInfo(rootId)).toBeNull();
    expect(dom.nodeCount()).toBe(baseline);
  } finally {
    spy.mockRestore();
  }
});

it(
  "frees an overflowing detached tree through the single-root fallback",
  { timeout: 30_000 },
  async () => {
    const baseline = dom.nodeCount();
    const { rootId } = detachedTree(2);
    expect(sweepDetachedWrappers()).toBeGreaterThan(0);
    const spy = vi
      .spyOn(dom, "reclaimCandidates")
      .mockReturnValueOnce(new Uint32Array([1, rootId, RECLAIM_FLAG_OVERFLOW]));
    try {
      await collectGarbage();
      expect(dom.nodeInfo(rootId)).toBeNull();
      expect(dom.nodeCount()).toBe(baseline);
    } finally {
      spy.mockRestore();
    }
  },
);

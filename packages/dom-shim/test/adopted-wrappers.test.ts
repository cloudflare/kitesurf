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
  weakWrappers,
} from "../src/registries.js";
import { dom } from "../src/state.js";
import { collectGarbage, collectUntil } from "./collect-garbage.js";

const ELEMENT = 1;
const HOST = 2;
const TREE_NODES = 3;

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
  }
  class FakeHandle {
    static parseXml() {
      return { error: "not well-formed", free() {} };
    }
    nodes = new Map<number, FakeNode>();
    pendingImages = new Set<number>();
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
      const node = { nodeType, nodeName, localName, nodeValue, parent: -1, children: [] };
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
    dropNode(id: number): boolean {
      for (const child of this.descendantsOf(id)) this.nodes.delete(child);
      return this.nodes.delete(id);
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

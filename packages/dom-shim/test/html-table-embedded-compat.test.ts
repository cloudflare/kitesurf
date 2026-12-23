// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers table, embedded-content and image behavior: srcset parsing and source
// selection, density-corrected intrinsic size, decode() rejection, inert-document
// and lazy-load gating, table setter/row/cell WebIDL checks, and iframe content
// slots. The wasm tree is faked the way test/html-idl-gaps.test.ts fakes it.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  makeHtmlCollection,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import {
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import type { Element } from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  imageLoadResults,
  notifyImageResults,
  notifyStylesheetResults,
  pendingImageReloads,
} from "../src/element/load-events.js";
import { cache, resetRegistries } from "../src/registries.js";
import {
  elementFor,
  setDocumentImpl,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import { installWindow } from "../src/window.js";
import { CommentNode, GenericNode, TextNode, type WrapperInfo } from "../src/node-base.js";
import type { NodeBase } from "../src/node-base.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));
const current = vi.hoisted(() => ({ url: "" }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    getCurrentUrl: () => current.url,
    getDocumentUrl: () => current.url,
  };
});

// The wasm DOM surface these tests touch: identities, child links, attributes,
// the image resource queries and the link lookup notifyStylesheetResults does.
class FakeDom {
  nodes: FakeNode[] = [];
  loadedImages = new Set<number>();
  pendingImages = new Set<number>();
  bodyId = -1;
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.loadedImages.clear();
    this.pendingImages.clear();
    this.bodyId = -1;
  }
  private node(
    nodeType: number,
    nodeName: string,
    localName: string,
    nodeValue = "",
    namespaceURI?: string,
  ): FakeNode {
    return {
      nodeType,
      nodeName,
      localName,
      nodeValue,
      namespaceURI,
      parent: -1,
      childIds: [],
      attributes: [],
    };
  }
  documentNodeId(): number {
    return 0;
  }
  baseEpoch(): number {
    return -1;
  }
  nodeInfo(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    return { attributes: this.nodes[id]?.attributes ?? [], attributeNamespaces: [] };
  }
  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }
  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }
  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  getElementById(id: string): number {
    for (let i = 0; i < this.nodes.length; i++) {
      const node = this.nodes[i];
      const at = node.attributes.indexOf("id");
      if (at >= 0 && node.attributes[at + 1] === id) return i;
    }
    return -1;
  }
  shadowRootId(): number {
    return -1;
  }
  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE) return node.nodeValue;
    if (node.nodeType === COMMENT_NODE) return "";
    let out = "";
    for (const child of node.childIds) out += this.textContent(child);
    return out;
  }
  querySelector(selector: string): number {
    if (selector === "body") return this.bodyId;
    if (selector === "base[href]") {
      for (let i = 0; i < this.nodes.length; i++) {
        const node = this.nodes[i];
        if (node.nodeType !== ELEMENT_NODE) continue;
        if (node.localName.toLowerCase() !== "base") continue;
        if (node.attributes.indexOf("href") >= 0) return i;
      }
    }
    return -1;
  }
  // Only the tag-name form the stylesheet lookup uses.
  querySelectorAll(selector: string): number[] {
    const tag = selector.trim().toLowerCase();
    const out: number[] = [];
    for (let i = 0; i < this.nodes.length; i++) {
      const node = this.nodes[i];
      if (node.nodeType !== ELEMENT_NODE) continue;
      if (node.localName.toLowerCase() === tag) out.push(i);
    }
    return out;
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  // An element whose reported name differs from its local name, as an XML
  // document's HTML-namespace elements report.
  createNamedElement(nodeName: string, localName: string, namespaceURI: string): number {
    return this.push(this.node(ELEMENT_NODE, nodeName, localName, "", namespaceURI));
  }
  createElementNS(ns: string, localName: string): number {
    const isHtml = ns === HTML_NS;
    return this.push(
      this.node(
        ELEMENT_NODE,
        isHtml ? localName.toUpperCase() : localName,
        localName,
        "",
        ns === "" || isHtml ? undefined : ns,
      ),
    );
  }
  createTextNode(text: string): number {
    return this.push(this.node(TEXT_NODE, "#text", "", text));
  }
  createComment(data: string): number {
    return this.push(this.node(COMMENT_NODE, "#comment", "", data));
  }
  createDocumentFragment(): number {
    return this.push(this.node(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
  }
  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) node.attributes.push(name, value);
    else node.attributes[at + 1] = value;
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return true;
    const at = node.attributes.indexOf(name);
    if (at < 0) return true;
    node.attributes.splice(at, 2);
    return true;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  insertBeforeNode(parent: number, child: number, reference: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    const at = reference > 0 ? parentNode.childIds.indexOf(reference) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  deepCloneNode(id: number): number {
    const source = this.nodes[id];
    if (!source) return 0;
    const copy = this.node(
      source.nodeType,
      source.nodeName,
      source.localName,
      source.nodeValue,
      source.namespaceURI,
    );
    copy.attributes = source.attributes.slice();
    const copyId = this.push(copy);
    for (const child of source.childIds) {
      this.appendChildNode(copyId, this.deepCloneNode(child));
    }
    return copyId;
  }
  // A decoded 256x256 image once the test marks the node loaded.
  imageNaturalSize(id: number): Uint32Array {
    return this.loadedImages.has(id) ? new Uint32Array([256, 256]) : new Uint32Array(0);
  }
  imageCacheHas(): boolean {
    return false;
  }
  imageIsPending(id: number): boolean {
    return this.pendingImages.has(id);
  }
  pumpResourceMessages(): void {}
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  descendantsOf(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number): void => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
  }
  fastpathMarkSpecial(): void {}
  private push(node: FakeNode): number {
    this.nodes.push(node);
    return this.nodes.length - 1;
  }
  private detach(id: number): void {
    const node = this.nodes[id];
    if (!node || node.parent < 0) return;
    const siblings = this.nodes[node.parent]?.childIds;
    if (siblings) {
      const index = siblings.indexOf(id);
      if (index >= 0) siblings.splice(index, 1);
    }
    node.parent = -1;
  }
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let body: HTMLElement;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  if (id === 0) return page;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const Cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  // Event dispatch resolves listeners through the shim's live-wrapper cache, so
  // a harness wrapper has to be visible there too.
  cache.set(id, node);
  return node;
}

// A media environment that answers the queries these tests use.
function installMatchMedia(): void {
  Reflect.set(globalThis, "matchMedia", (query: unknown) => ({
    matches:
      String(query ?? "")
        .trim()
        .toLowerCase() !== "not all",
    media: String(query ?? ""),
  }));
}

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  current.url = "";
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeNodeList(makeNodeList);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  body = makeElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
  installMatchMedia();
});

afterEach(async () => {
  // Let every queued resource event run while this test's tree is still current.
  await flushTimers();
  await flushTimers();
  Reflect.deleteProperty(globalThis, "matchMedia");
  Reflect.deleteProperty(globalThis, "innerWidth");
  Reflect.deleteProperty(globalThis, "innerHeight");
});

function flushTimers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function makeElement(tag: string): HTMLElement {
  const el = page.createElement(tag);
  if (!(el instanceof HTMLElement)) throw new Error(`expected ${tag} to be an HTMLElement`);
  return el;
}

function image(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLImageElement> {
  const el = page.createElement("img");
  if (!(el instanceof HTML_ELEMENT_INTERFACES.HTMLImageElement)) {
    throw new Error("expected an img element");
  }
  return el;
}

function iframe(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLIFrameElement> {
  const el = page.createElement("iframe");
  if (!(el instanceof HTML_ELEMENT_INTERFACES.HTMLIFrameElement)) {
    throw new Error("expected an iframe element");
  }
  return el;
}

function table(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLTableElement> {
  const el = page.createElement("table");
  if (!(el instanceof HTML_ELEMENT_INTERFACES.HTMLTableElement)) {
    throw new Error("expected a table element");
  }
  return el;
}

function elementById(id: number): Element {
  const el = elementFor(id);
  if (!el) throw new Error(`expected node ${id} to be an element`);
  return el;
}

// The wasm node id behind a wrapper, for registries keyed by id.
function nodeIdOf(target: object): number {
  const id: unknown = Reflect.get(target, "_id");
  if (typeof id !== "number") throw new Error("expected a node id");
  return id;
}

// Reads a member the shim installs at runtime, where the harness's Element type
// has no view of it.
function callMethod(target: object, name: string, args: readonly unknown[] = []): unknown {
  const fn: unknown = Reflect.get(target, name);
  if (typeof fn !== "function") throw new Error(`${name} is not a method`);
  return Reflect.apply(fn, target, args);
}

function decodeOf(target: object): Promise<void> {
  const result = callMethod(target, "decode");
  if (!(result instanceof Promise)) throw new Error("decode did not return a promise");
  return result;
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

function loadedImage(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLImageElement> {
  const el = image();
  fakeDom.loadedImages.add(el._id);
  return el;
}

describe("HTMLImageElement currentSrc", () => {
  it("reports an empty currentSrc for an empty or comma-only srcset", () => {
    for (const srcset of ["", ",", ",,,"]) {
      const el = image();
      el.setAttribute("srcset", srcset);
      expect(el.currentSrc, srcset).toBe("");
    }
  });

  it("keeps non-ASCII whitespace inside the URL", () => {
    const base = "https://example.com/dir/page.html";
    const baseElement = makeElement("base");
    baseElement.setAttribute("href", base);
    body.appendChild(baseElement);

    const verticalTab = "\x0Bdata:,a\x0B1x";
    const el = image();
    el.setAttribute("srcset", verticalTab);
    // A vertical tab is not ASCII whitespace, so the whole attribute is one URL.
    expect(el.currentSrc).toBe(new URL(verticalTab, base).href);
    expect(el.currentSrc).not.toBe("data:,a");

    const nbsp = "\u00A0data:,a";
    const second = image();
    second.setAttribute("srcset", nbsp);
    expect(second.currentSrc).toBe(new URL(nbsp, base).href);
    expect(second.currentSrc).not.toBe("data:,a");
  });

  it("prefers a srcset candidate over src", () => {
    const el = image();
    el.setAttribute("src", "data:,a");
    el.setAttribute("srcset", "data:,b");
    expect(el.currentSrc).toBe("data:,b");
  });

  it("selects a w descriptor against the sizes value", () => {
    const el = image();
    el.setAttribute("srcset", "data:,b 10000w");
    el.setAttribute("sizes", "1px");
    expect(el.currentSrc).toBe("data:,b");
  });

  it("discards only the invalid candidate", () => {
    const cases: ReadonlyArray<readonly [string, string]> = [
      ["data:,a 100h , data:,b", "data:,b"],
      ["data:,a -1x , data:,b", "data:,b"],
      ["data:,a 0w , data:,b", "data:,b"],
      ["data:,a 1x 2x , data:,b", "data:,b"],
      ["data:,a foo , data:,b", "data:,b"],
    ];
    for (const [srcset, expected] of cases) {
      const el = image();
      el.setAttribute("srcset", srcset);
      expect(el.currentSrc, srcset).toBe(expected);
    }
  });

  it("accepts a width descriptor with a future-compatible height", () => {
    const el = image();
    el.setAttribute("srcset", "data:,a 1w 1h");
    el.setAttribute("sizes", "1px");
    expect(el.currentSrc).toBe("data:,a");
  });

  it("preserves an unresolvable URL as the current source", () => {
    const cases: ReadonlyArray<readonly [string | null, string | null]> = [
      ["//[", null],
      [null, "//["],
      [null, "//[, /images/red.png"],
      ["//[", "//["],
    ];
    for (const [src, srcset] of cases) {
      const el = image();
      if (src !== null) el.setAttribute("src", src);
      if (srcset !== null) el.setAttribute("srcset", srcset);
      expect(el.currentSrc, `${src} / ${srcset}`).toBe("//[");
    }
  });

  it("reads the matching source of a parent picture element", () => {
    const picture = makeElement("picture");
    const skipped = makeElement("source");
    skipped.setAttribute("media", "not all");
    skipped.setAttribute("srcset", "data:,a");
    const chosen = makeElement("source");
    chosen.setAttribute("media", "all");
    chosen.setAttribute("srcset", "data:,b");
    const el = image();
    el.setAttribute("src", "data:,c");
    picture.appendChild(skipped);
    picture.appendChild(chosen);
    picture.appendChild(el);
    expect(el.currentSrc).toBe("data:,b");
  });

  it("skips a source with an unsupported type", () => {
    const picture = makeElement("picture");
    const unsupported = makeElement("source");
    unsupported.setAttribute("type", "image/x-bogus");
    unsupported.setAttribute("srcset", "data:,a");
    const el = image();
    el.setAttribute("src", "data:,c");
    picture.appendChild(unsupported);
    picture.appendChild(el);
    expect(el.currentSrc).toBe("data:,c");
  });

  it("ignores a picture ancestor that is not the parent", () => {
    const picture = makeElement("picture");
    const source = makeElement("source");
    source.setAttribute("srcset", "data:,a");
    const div = makeElement("div");
    const el = image();
    el.setAttribute("src", "data:,d");
    picture.appendChild(source);
    picture.appendChild(div);
    div.appendChild(el);
    expect(el.currentSrc).toBe("data:,d");
  });

  it("keeps the selected source when the picture leaves the document", () => {
    const picture = makeElement("picture");
    const source = makeElement("source");
    source.setAttribute("srcset", "data:,f");
    const el = image();
    picture.appendChild(source);
    picture.appendChild(el);
    body.appendChild(picture);
    expect(el.currentSrc).toBe("data:,f");
    body.removeChild(picture);
    expect(el.currentSrc).toBe("data:,f");
  });
});

describe("HTMLImageElement intrinsic size", () => {
  it("divides the decoded size by the selected density", () => {
    const cases: ReadonlyArray<readonly [string, string | null, number]> = [
      ["data:,a 1x", null, 256],
      ["data:,a 1.6x", null, 160],
      ["data:,a 2x", null, 128],
      ["data:,a 10000x", null, 0],
      ["data:,a 9e99999999999999999999999x", null, 0],
      ["data:,a 256w", "256px", 256],
      ["data:,a 512w", "256px", 128],
      ["data:,a 256w", "512px", 512],
      ["data:,a 256w", "1px", 1],
      ["data:,a 256w", "0px", 0],
    ];
    for (const [srcset, sizes, expected] of cases) {
      const el = loadedImage();
      el.setAttribute("srcset", srcset);
      if (sizes !== null) el.setAttribute("sizes", sizes);
      expect(el.naturalWidth, `${srcset} / ${sizes}`).toBe(expected);
      expect(el.naturalHeight, `${srcset} / ${sizes}`).toBe(expected);
    }
  });

  it("falls back to the density-corrected size for an unparseable width", () => {
    const el = loadedImage();
    el.setAttribute("srcset", "data:,a 2x");
    el.setAttribute("width", "abc");
    expect(el.width).toBe(128);
    expect(el.naturalWidth).toBe(128);
  });

  it("lets a valid width attribute override the intrinsic width", () => {
    const el = loadedImage();
    el.setAttribute("srcset", "data:,a 2x");
    el.setAttribute("width", "10");
    expect(el.width).toBe(10);
    expect(el.naturalWidth).toBe(128);
  });

  it("uses density 1 for a bare src", () => {
    const el = loadedImage();
    el.setAttribute("src", "data:,a");
    expect(el.naturalWidth).toBe(256);
    expect(el.naturalHeight).toBe(256);
  });
});

describe("HTMLImageElement decode", () => {
  it("rejects a pending decode when src changes, and the next decode resolves", async () => {
    const el = image();
    fakeDom.pendingImages.add(el._id);
    el.setAttribute("src", "https://example.com/a.png");
    const first = decodeOf(el);
    el.setAttribute("src", "https://example.com/b.png");
    await expect(first).rejects.toMatchObject({ name: "EncodingError" });

    const second = decodeOf(el);
    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    await expect(second).resolves.toBeUndefined();
  });

  it("rejects a decode when src is removed before it settles", async () => {
    const el = image();
    fakeDom.pendingImages.add(el._id);
    el.setAttribute("src", "https://example.com/a.png");
    const pending = decodeOf(el);
    el.removeAttribute("src");
    await expect(pending).rejects.toMatchObject({ name: "EncodingError" });
  });

  it("rejects decode on an image in an inert document", async () => {
    const doc = page.implementation.createHTMLDocument("");
    const el = doc.createElement("img");
    el.setAttribute("src", "https://example.com/a.png");
    await expect(decodeOf(el)).rejects.toMatchObject({ name: "EncodingError" });
  });

  it("does not fire load or error for an image in an inert document", async () => {
    const doc = page.implementation.createHTMLDocument("");
    const el = doc.createElement("img");
    const events: string[] = [];
    el.addEventListener("load", () => events.push("load"));
    el.addEventListener("error", () => events.push("error"));
    el.setAttribute("src", "data:,x");
    await flushTimers();
    expect(events).toEqual([]);
    expect(imageLoadResults.has(nodeIdOf(el))).toBe(false);
  });
});

describe("HTMLImageElement loading", () => {
  it("defers a disconnected lazy image and loads an eager one", async () => {
    const lazy = image();
    fakeDom.loadedImages.add(lazy._id);
    lazy.setAttribute("loading", "lazy");
    const lazyEvents: string[] = [];
    lazy.addEventListener("load", () => lazyEvents.push("load"));
    lazy.setAttribute("src", "data:,lazy");
    await flushTimers();
    expect(lazyEvents).toEqual([]);
    expect(lazy.complete).toBe(false);

    const eager = image();
    fakeDom.loadedImages.add(eager._id);
    const eagerEvents: string[] = [];
    eager.addEventListener("load", () => eagerEvents.push("load"));
    eager.setAttribute("src", "data:,eager");
    await flushTimers();
    expect(eagerEvents).toEqual(["load"]);
  });

  it("loads a disconnected image whose loading value is invalid", async () => {
    const el = image();
    fakeDom.loadedImages.add(el._id);
    el.setAttribute("loading", "auto");
    const events: string[] = [];
    el.addEventListener("load", () => events.push("load"));
    el.setAttribute("src", "data:,auto");
    await flushTimers();
    expect(events).toEqual(["load"]);
  });
});

describe("HTMLImageElement relevant mutations", () => {
  function settledImage(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLImageElement> {
    const el = image();
    fakeDom.pendingImages.add(el._id);
    el.setAttribute("src", "https://example.com/a.png");
    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    expect(imageLoadResults.get(el._id)).toBe(true);
    return el;
  }

  it("invalidates only when the CORS state changes", () => {
    const el = settledImage();
    el.setAttribute("crossorigin", "anonymous");
    expect(imageLoadResults.has(el._id)).toBe(false);

    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    expect(imageLoadResults.get(el._id)).toBe(true);

    // "anonymous" and "" are the same state, so the request is untouched.
    el.setAttribute("crossorigin", "");
    expect(imageLoadResults.get(el._id)).toBe(true);

    el.setAttribute("crossorigin", "use-credentials");
    expect(imageLoadResults.has(el._id)).toBe(false);
  });

  it("invalidates only when the referrer policy state changes", () => {
    const el = settledImage();
    // An unknown policy and an absent attribute are both the empty state.
    el.setAttribute("referrerpolicy", "foobar");
    expect(imageLoadResults.get(el._id)).toBe(true);

    el.setAttribute("referrerpolicy", "no-referrer");
    expect(imageLoadResults.has(el._id)).toBe(false);

    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    expect(imageLoadResults.get(el._id)).toBe(true);

    // The keyword is case-insensitive, so this is the same state.
    el.setAttribute("referrerpolicy", "NO-REFERRER");
    expect(imageLoadResults.get(el._id)).toBe(true);

    el.setAttribute("referrerpolicy", "baz");
    expect(imageLoadResults.has(el._id)).toBe(false);
  });

  it("invalidates when sizes or srcset changes", () => {
    const el = settledImage();
    el.setAttribute("sizes", "100px");
    expect(imageLoadResults.has(el._id)).toBe(false);

    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    expect(imageLoadResults.get(el._id)).toBe(true);

    el.setAttribute("srcset", "https://example.com/a.png 2x");
    expect(imageLoadResults.has(el._id)).toBe(false);
  });
});

describe("HTMLTableElement deleteRow and deleteCell", () => {
  it("throws TypeError when the required index is missing", () => {
    const el = table();
    const section = makeElement("tbody");
    const row = makeElement("tr");
    expect(() => callMethod(el, "deleteRow")).toThrow(TypeError);
    expect(() => callMethod(section, "deleteRow")).toThrow(TypeError);
    expect(() => callMethod(row, "deleteCell")).toThrow(TypeError);
  });

  it("keeps the range checks for a given index", () => {
    const el = table();
    expect(() => callMethod(el, "deleteRow", [-1])).not.toThrow();
    expect(thrownName(() => callMethod(el, "deleteRow", [0]))).toBe("IndexSizeError");

    const row = makeElement("tr");
    expect(() => callMethod(row, "deleteCell", [-1])).not.toThrow();
    expect(thrownName(() => callMethod(row, "deleteCell", [0]))).toBe("IndexSizeError");
  });
});

describe("HTMLTableCellElement cellIndex", () => {
  it("skips foreign-namespace siblings", () => {
    const row = elementById(fakeDom.createNamedElement("tr", "tr", HTML_NS));
    const svgCell = page.createElementNS(SVG_NS, "td");
    const first = elementById(fakeDom.createNamedElement("td", "td", HTML_NS));
    const second = elementById(fakeDom.createNamedElement("th", "th", HTML_NS));
    row.appendChild(svgCell);
    row.appendChild(first);
    row.appendChild(second);
    expect(Reflect.get(first, "cellIndex")).toBe(0);
    expect(Reflect.get(second, "cellIndex")).toBe(1);
  });

  it("returns -1 when the parent is not an HTML tr", () => {
    const div = makeElement("div");
    const cell = elementById(fakeDom.createNamedElement("td", "td", HTML_NS));
    div.appendChild(cell);
    expect(Reflect.get(cell, "cellIndex")).toBe(-1);
    const orphan = elementById(fakeDom.createNamedElement("td", "td", HTML_NS));
    expect(Reflect.get(orphan, "cellIndex")).toBe(-1);
  });
});

describe("HTMLTableElement caption, tHead and tFoot setters", () => {
  // A caption from another document: right node type, namespace and local name,
  // but no live prototype and no registered parsed handle.
  function foreignElement(localName: string): object {
    return {
      nodeType: ELEMENT_NODE,
      namespaceURI: HTML_NS,
      localName,
      _id: fakeDom.createNamedElement(localName.toUpperCase(), localName, HTML_NS),
    };
  }

  it("accepts a caption from another document", () => {
    const el = table();
    const caption = foreignElement("caption");
    expect(() => Reflect.set(el, "caption", caption)).not.toThrow();
    const inserted = el.caption;
    expect(inserted?.localName).toBe("caption");
    expect(el.firstChild).toBe(inserted);
  });

  it("rejects a non-caption and a foreign-namespace caption", () => {
    const el = table();
    expect(() => Reflect.set(el, "caption", makeElement("div"))).toThrow(TypeError);
    expect(() => Reflect.set(el, "caption", foreignElement("div"))).toThrow(TypeError);
    const svgCaption = page.createElementNS(SVG_NS, "caption");
    expect(() => Reflect.set(el, "caption", svgCaption)).toThrow(TypeError);
  });

  it("rejects a tbody as tHead with HierarchyRequestError", () => {
    const el = table();
    expect(thrownName(() => Reflect.set(el, "tHead", makeElement("tbody")))).toBe(
      "HierarchyRequestError",
    );
    expect(() => Reflect.set(el, "tHead", makeElement("div"))).toThrow(TypeError);
    expect(() => Reflect.set(el, "tFoot", makeElement("div"))).toThrow(TypeError);
  });

  it("accepts a thead and a tfoot", () => {
    const el = table();
    const head = makeElement("thead");
    const foot = makeElement("tfoot");
    Reflect.set(el, "tHead", head);
    Reflect.set(el, "tFoot", foot);
    expect(el.tHead).toBe(head);
    expect(el.tFoot).toBe(foot);
    expect(el.firstChild).toBe(head);
    expect(el.lastChild).toBe(foot);
  });

  it("clears a caption when assigned null", () => {
    const el = table();
    const caption = makeElement("caption");
    el.appendChild(caption);
    expect(el.caption).toBe(caption);
    Reflect.set(el, "caption", null);
    expect(el.caption).toBeNull();
    expect(caption.parentNode).toBeNull();
  });
});

describe("HTMLIFrameElement content slots", () => {
  it("reports null while disconnected and the stamped document once connected", () => {
    const el = iframe();
    const doc = { contentType: "text/html" };
    const win = { name: "child" };
    Reflect.set(el, "__ks_iframeContentDocument", doc);
    Reflect.set(el, "__ks_iframeContentWindow", win);
    expect(el.contentDocument).toBeNull();
    expect(el.contentWindow).toBeNull();

    body.appendChild(el);
    expect(el.contentDocument).toBe(doc);
    expect(el.contentWindow).toBe(win);

    body.removeChild(el);
    expect(el.contentDocument).toBeNull();
    expect(el.contentWindow).toBeNull();
  });

  it("reports the SVG document only for an SVG content type or SVG root", () => {
    const el = iframe();
    body.appendChild(el);
    const svg = { contentType: "image/svg+xml" };
    Reflect.set(el, "__ks_iframeContentDocument", svg);
    expect(el.getSVGDocument()).toBe(svg);

    const withParameters = { contentType: "image/svg+xml; charset=utf-8" };
    Reflect.set(el, "__ks_iframeContentDocument", withParameters);
    expect(el.getSVGDocument()).toBe(withParameters);

    const svgRoot = {
      contentType: "text/html",
      documentElement: { localName: "svg", namespaceURI: SVG_NS },
    };
    Reflect.set(el, "__ks_iframeContentDocument", svgRoot);
    expect(el.getSVGDocument()).toBe(svgRoot);

    const htmlRoot = {
      contentType: "text/html",
      documentElement: { localName: "svg", namespaceURI: HTML_NS },
    };
    Reflect.set(el, "__ks_iframeContentDocument", htmlRoot);
    expect(el.getSVGDocument()).toBeNull();

    const misleadingType = { contentType: "application/x-svgfoo" };
    Reflect.set(el, "__ks_iframeContentDocument", misleadingType);
    expect(el.getSVGDocument()).toBeNull();
  });
});

describe("notifyStylesheetResults", () => {
  it("fires load for a case-insensitive stylesheet rel", () => {
    const link = makeElement("link");
    link.setAttribute("rel", "STYLESHEET");
    link.setAttribute("href", "https://example.com/a.css");
    body.appendChild(link);
    const events: string[] = [];
    link.addEventListener("load", () => events.push("load"));
    link.addEventListener("error", () => events.push("error"));
    notifyStylesheetResults("https://example.com/a.css", true);
    expect(events).toEqual(["load"]);
  });

  it("ignores a link that is not a stylesheet", () => {
    const link = makeElement("link");
    link.setAttribute("rel", "preload");
    link.setAttribute("href", "https://example.com/a.css");
    body.appendChild(link);
    const events: string[] = [];
    link.addEventListener("load", () => events.push("load"));
    notifyStylesheetResults("https://example.com/a.css", true);
    expect(events).toEqual([]);
  });
});

describe("pending reload bookkeeping", () => {
  it("clears the pending reload when a lazy image is no longer deferred", () => {
    const el = image();
    el.setAttribute("loading", "lazy");
    fakeDom.pendingImages.add(el._id);
    el.setAttribute("src", "https://example.com/a.png");
    expect(pendingImageReloads.has(el._id)).toBe(true);
    el.setAttribute("loading", "eager");
    expect(pendingImageReloads.has(el._id)).toBe(true);
    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    expect(pendingImageReloads.has(el._id)).toBe(false);
  });
});

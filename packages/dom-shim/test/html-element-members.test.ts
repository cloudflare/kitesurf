// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  DOMTokenListCls,
  makeChildrenCollection,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
} from "../src/collections.js";
import {
  Element,
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import {
  HTMLSelectedContentElement,
  wrapHtmlElementConstructor,
} from "../src/element/html-element.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { KsEvent } from "../src/events/event.js";
import {
  CommentNode,
  GenericNode,
  NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { resetRegistries } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeChildrenCollection,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNamedNodeMap,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import { installWindow } from "../src/window.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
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
    // The collection classes are assigned after this snapshot is taken.
    get AttrCls() {
      return actual.AttrCls;
    },
    get HTMLFormControlsCollectionCls() {
      return actual.HTMLFormControlsCollectionCls;
    },
    get HTMLOptionsCollectionCls() {
      return actual.HTMLOptionsCollectionCls;
    },
    get OPTIONS_OWNER_SYM() {
      return actual.OPTIONS_OWNER_SYM;
    },
    get filterByQualifiedName() {
      return actual.filterByQualifiedName;
    },
    get makeStyleSheetStub() {
      return actual.makeStyleSheetStub;
    },
  };
});

class FakeDom {
  nodes: FakeNode[] = [];
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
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
  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    return { attributes: this.nodes[id]?.attributes ?? [], attributeNamespaces: [] };
  }
  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }
  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }
  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }
  elementChildIds(id: number): Uint32Array {
    const out: number[] = [];
    for (const childId of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[childId]?.nodeType === ELEMENT_NODE) out.push(childId);
    }
    return new Uint32Array(out);
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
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
    const tag = selector.toLowerCase();
    const find = (id: number): number => {
      for (const child of this.nodes[id]?.childIds ?? []) {
        const node = this.nodes[child];
        if (node?.nodeType === ELEMENT_NODE && node.localName.toLowerCase() === tag) return child;
        const found = find(child);
        if (found >= 0) return found;
      }
      return -1;
    };
    return find(0);
  }
  title(): string {
    for (let i = 0; i < this.nodes.length; i++) {
      const node = this.nodes[i];
      if (node.nodeType === ELEMENT_NODE && node.localName === "title") {
        return this.textContent(i).replace(/[\s]+/g, " ").trim();
      }
    }
    return "";
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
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
    const at = reference >= 0 ? parentNode.childIds.indexOf(reference) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
  }
  replaceChildNode(child: number, oldChild: number): void {
    const oldNode = this.nodes[oldChild];
    if (!oldNode) return;
    const parent = oldNode.parent;
    const parentNode = this.nodes[parent];
    const newNode = this.nodes[child];
    if (!parentNode || !newNode) return;
    this.detach(child);
    const at = parentNode.childIds.indexOf(oldChild);
    if (at >= 0) parentNode.childIds[at] = child;
    oldNode.parent = -1;
    newNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  fastpathMarkSpecial(_id: number): void {}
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
let html: HTMLElement;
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
    const elemNsValue = declaredElementNamespace(id, info);
    const Cls = resolveElementClass(info.localName, elemNsValue);
    node = new Cls(id, info, InternalElementCtorToken);
    if (elemNsValue !== HTML_NS) fakeDom.fastpathMarkSpecial(id);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  return node;
}

const BRANDED_NODE = { brandOps: true, brandDuck: true, brandAttrs: true } as const;

beforeAll(() => {
  finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED_NODE));
});

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  current.url = "";
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setMakeNodeList(makeNodeList);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  html = expectHtmlElement(page.createElement("html"));
  fakeDom.appendChildNode(0, html._id);
  body = expectHtmlElement(page.createElement("body"));
  fakeDom.appendChildNode(html._id, body._id);

  finalizeInterface(NodeBase, idlInterfaceMeta("Node", BRANDED_NODE));
  finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED_NODE));
  finalizeInterface(HTMLElement, idlInterfaceMeta("HTMLElement", BRANDED_NODE));
  for (const [name, cls] of Object.entries(HTML_ELEMENT_INTERFACES)) {
    finalizeInterface(
      cls,
      idlInterfaceMeta(name as Parameters<typeof idlInterfaceMeta>[0], BRANDED_NODE),
    );
  }
});

function expectHtmlElement(value: unknown): HTMLElement {
  if (!(value instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return value;
}

function makeElement(tag: string): HTMLElement {
  return expectHtmlElement(page.createElement(tag));
}

function hasOwn(target: object, name: string): boolean {
  return Object.prototype.hasOwnProperty.call(target, name);
}

function tokenListOf(target: object, name: string): DOMTokenListCls {
  const value: unknown = Reflect.get(target, name);
  if (!(value instanceof DOMTokenListCls)) throw new Error(`expected ${name} to be a DOMTokenList`);
  return value;
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

function call(target: object, name: string, args: readonly unknown[] = []): unknown {
  const method: unknown = Reflect.get(target, name);
  if (typeof method !== "function") throw new Error(`expected ${name} to be a method`);
  return Reflect.apply(method, target, args);
}

function collectionOf(
  target: object,
  name: string,
): { length: number; item(index: number): unknown } {
  const value: unknown = Reflect.get(target, name);
  if (value === null || typeof value !== "object") {
    throw new Error(`expected ${name} to be a collection`);
  }
  return value as { length: number; item(index: number): unknown };
}

function idOf(target: object): number | null {
  const value: unknown = Reflect.get(target, "_id");
  return typeof value === "number" ? value : null;
}

function constructable(value: unknown): { new (): object } {
  if (typeof value !== "function") throw new Error("expected a constructor");
  return value as { new (): object };
}

describe("HTMLElement members", () => {
  it("fires pointer-capture handlers and rejects a foreign receiver", () => {
    for (const [prop, type] of [
      ["ongotpointercapture", "gotpointercapture"],
      ["onlostpointercapture", "lostpointercapture"],
      ["onpointerrawupdate", "pointerrawupdate"],
    ] as const) {
      const el = makeElement("div");
      const add = vi.spyOn(el, "addEventListener");
      let fired = 0;
      const handler = () => {
        fired += 1;
      };
      Reflect.set(el, prop, handler);
      expect(Reflect.get(el, prop)).toBe(handler);
      const listener: unknown = add.mock.calls[0]?.[1];
      if (typeof listener !== "function") throw new Error("expected a listener");
      Reflect.apply(listener, el, [new KsEvent(type)]);
      expect(fired).toBe(1);
      Reflect.set(el, prop, null);
      expect(Reflect.get(el, prop)).toBe(null);
      const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, prop);
      expect(typeof desc?.get).toBe("function");
      expect(() => Reflect.apply(desc?.get ?? (() => null), {}, [])).toThrow(TypeError);
    }
  });
});

describe("reflected attributes", () => {
  it("reflects closedBy, hspace, allow, controls and blocking", () => {
    const dialog = makeElement("dialog");
    dialog.setAttribute("closedby", "ANY");
    expect(Reflect.get(dialog, "closedBy")).toBe("any");
    dialog.setAttribute("closedby", "bogus");
    expect(Reflect.get(dialog, "closedBy")).toBe("");
    const embed = makeElement("embed");
    embed.setAttribute("hspace", "7");
    expect(Reflect.get(embed, "hspace")).toBe(7);
    embed.setAttribute("hspace", "-5");
    expect(Reflect.get(embed, "hspace")).toBe(0);
    const iframe = makeElement("iframe");
    Reflect.set(iframe, "allow", "fullscreen");
    expect(iframe.getAttribute("allow")).toBe("fullscreen");
    const image = makeElement("img");
    image.setAttribute("controls", "");
    expect(Reflect.get(image, "controls")).toBe(true);
    const link = makeElement("link");
    const list = tokenListOf(link, "blocking");
    expect(Reflect.get(link, "blocking")).toBe(list);
    Reflect.set(link, "blocking", "render");
    expect(link.getAttribute("blocking")).toBe("render");
    expect(hasOwn(HTML_ELEMENT_INTERFACES.HTMLOutputElement.prototype, "htmlFor")).toBe(true);
    const anchor = makeElement("a");
    Reflect.set(anchor, "text", "hello");
    expect(anchor.textContent).toBe("hello");
  });
});

describe("translate and dataset", () => {
  it("inherits translate and defaults to true without an element parent", () => {
    html.setAttribute("translate", "no");
    const mixed = makeElement("span");
    mixed.setAttribute("translate", "YeS");
    const invalid = makeElement("span");
    invalid.setAttribute("translate", "ye\u017F");
    body.appendChild(mixed);
    body.appendChild(invalid);
    expect(mixed.translate).toBe(true);
    expect(invalid.translate).toBe(false);
    mixed.translate = true;
    expect(makeElement("div").translate).toBe(true);
  });

  it("isolates, caches, validates and hides dataset entries", () => {
    const div = makeElement("div");
    div.setAttributeNS("foo", "data-my-custom-attr", "first");
    div.setAttributeNS("bar", "data-my-custom-attr", "second");
    const dataset = div.dataset;
    if (!dataset) throw new Error("expected dataset");
    expect(div.dataset).toBe(dataset);
    dataset.myCustomAttr = "third";
    expect(div.getAttributeNS(null, "data-my-custom-attr")).toBe("third");
    expect(div.getAttributeNS("foo", "data-my-custom-attr")).toBe("first");
    expect(div.getAttributeNS("bar", "data-my-custom-attr")).toBe("second");
    expect(Object.keys(dataset)).toEqual(["myCustomAttr"]);
    expect(
      thrownName(() => {
        dataset["foo-bar"] = "x";
      }),
    ).toBe("SyntaxError");
    expect(
      thrownName(() => {
        dataset["foo bar"] = "x";
      }),
    ).toBe("InvalidCharacterError");
    div.setAttribute("data-foo-bar", "value");
    expect(dataset.fooBar).toBe("value");
    delete dataset.fooBar;
    expect(div.hasAttributeNS(null, "data-foo-bar")).toBe(false);
    expect(Reflect.get(page.createElementNS(MATHML_NS, "math"), "dataset")).toBeDefined();
    expect(Reflect.get(page.createElementNS(SVG_NS, "svg"), "dataset")).toBeDefined();
    expect(Reflect.get(page.createElementNS("http://example.org", "x"), "dataset")).toBeUndefined();
    expect(hasOwn(Element.prototype, "dataset")).toBe(false);
    expect(hasOwn(HTMLElement.prototype, "dataset")).toBe(true);
  });
});

describe("document accessors", () => {
  it("replaces the body and validates values", () => {
    const firstBody = body;
    const frameset = page.createElementNS(HTML_NS, "frameset");
    html.appendChild(frameset);
    expect(page.body).toBe(firstBody);
    const replacement = page.createElementNS(HTML_NS, "frameset");
    Reflect.set(page, "body", replacement);
    expect(firstBody.parentNode).toBeNull();
    expect(page.body).toBe(replacement);
    expect(replacement.nextSibling).toBe(frameset);
    expect(thrownName(() => Reflect.set(page, "body", "text"))).toBe("TypeError");
    expect(thrownName(() => Reflect.set(page, "body", null))).toBe("HierarchyRequestError");
  });

  it("normalizes titles and rejects Symbol conversion", () => {
    const head = makeElement("head");
    html.appendChild(head);
    const title = page.createElementNS(HTML_NS, "title");
    head.appendChild(title);
    title.textContent = " a\t b ";
    expect(page.title).toBe("a b");
    expect(thrownName(() => Reflect.set(page, "title", Symbol("x")))).toBe("TypeError");
  });
});

describe("element members", () => {
  it("reflects slot on Element and calls select showPicker", () => {
    const div = makeElement("div");
    div.setAttribute("slot", "x");
    expect(div.slot).toBe("x");
    div.slot = "y";
    expect(div.getAttribute("slot")).toBe("y");
    expect(hasOwn(Element.prototype, "slot")).toBe(true);
    expect(hasOwn(HTMLElement.prototype, "slot")).toBe(false);
    const svg = page.createElementNS(SVG_NS, "svg");
    svg.slot = "s";
    expect(svg.getAttribute("slot")).toBe("s");
    const select = makeElement("select");
    expect(call(select, "showPicker")).toBeUndefined();
    const disabled = makeElement("select");
    disabled.setAttribute("disabled", "");
    expect(thrownName(() => call(disabled, "showPicker"))).toBe("InvalidStateError");
    const fieldset = makeElement("fieldset");
    fieldset.setAttribute("disabled", "");
    const nested = makeElement("select");
    fieldset.appendChild(nested);
    body.appendChild(fieldset);
    expect(thrownName(() => call(nested, "showPicker"))).toBe("InvalidStateError");
  });

  it("exposes form relList and live datalist/map collections", () => {
    const form = makeElement("form");
    const relList = tokenListOf(form, "relList");
    expect(call(relList, "supports", ["noopener"])).toBe(true);
    expect(call(relList, "supports", ["stylesheet"])).toBe(false);
    Reflect.set(form, "relList", "noopener noreferrer");
    expect(form.getAttribute("rel")).toBe("noopener noreferrer");
    const datalist = makeElement("datalist");
    const first = makeElement("option");
    const nested = makeElement("option");
    const wrapper = makeElement("div");
    wrapper.appendChild(nested);
    datalist.appendChild(first);
    datalist.appendChild(wrapper);
    datalist.appendChild(makeElement("area"));
    const options = collectionOf(datalist, "options");
    expect(Reflect.get(datalist, "options")).toBe(options);
    expect(options.length).toBe(2);
    expect(options.item(0)).toBe(first);
    expect(options.item(1)).toBe(nested);
    const later = makeElement("option");
    datalist.appendChild(later);
    expect(options.length).toBe(3);
    later.remove();
    expect(options.length).toBe(2);
    const map = makeElement("map");
    const area = makeElement("area");
    map.appendChild(area);
    map.appendChild(makeElement("a"));
    const areas = collectionOf(map, "areas");
    expect(Reflect.get(map, "areas")).toBe(areas);
    expect(areas.length).toBe(1);
    expect(areas.item(0)).toBe(area);
  });

  it("stringifies links and resolves base href against the document URL", () => {
    const anchor = makeElement("a");
    anchor.setAttribute("href", "https://example.com/p");
    expect(call(anchor, "toString")).toBe(anchor.href);
    const area = makeElement("area");
    area.setAttribute("href", "https://example.com/q");
    expect(call(area, "toString")).toBe("https://example.com/q");
    current.url = "https://example.com/dir/page.html";
    const base = makeElement("base");
    expect(base.href).toBe("https://example.com/dir/page.html");
    base.setAttribute("href", "/sub/");
    expect(base.href).toBe("https://example.com/sub/");
    Reflect.set(base, "href", "relative");
    expect(base.getAttribute("href")).toBe("relative");
    expect(base.href).toBe("https://example.com/dir/relative");
  });

  it("gives object elements validity stubs, a form owner and null child document", () => {
    const object = makeElement("object");
    expect(Reflect.get(object, "willValidate")).toBe(false);
    expect(Reflect.get(object, "validationMessage")).toBe("");
    expect(call(object, "checkValidity")).toBe(true);
    expect(call(object, "reportValidity")).toBe(true);
    call(object, "setCustomValidity", ["err"]);
    const validity = Reflect.get(object, "validity") as {
      valid: boolean;
      customError: boolean;
    };
    expect(validity.customError).toBe(true);
    expect(validity.valid).toBe(false);
    expect(Reflect.get(object, "contentDocument")).toBeNull();
    expect(Reflect.get(object, "contentWindow")).toBeNull();
    const form = makeElement("form");
    form.appendChild(object);
    body.appendChild(form);
    const owner = Reflect.get(object, "form");
    if (owner === null || typeof owner !== "object") throw new Error("expected form owner");
    expect(idOf(owner)).toBe(form._id);
  });
});

describe("wrapHtmlElementConstructor", () => {
  let patched: ReturnType<typeof wrapHtmlElementConstructor>;
  let ctorTagNames: WeakMap<object, string>;
  beforeAll(() => {
    ctorTagNames = new WeakMap();
    patched = wrapHtmlElementConstructor(HTMLElement, Element, {
      htmlInterfaces: [...Object.values(HTML_ELEMENT_INTERFACES), HTMLSelectedContentElement],
      ctorTagNames,
      createElementNoUpgrade: () => (tag: string) => page.createElement(tag),
    });
  });

  it("shares the prototype, reparents interfaces and constructs elements", () => {
    expect(Object.getPrototypeOf(patched)).toBe(Element);
    expect(patched.prototype).toBe(HTMLElement.prototype);
    expect(patched.name).toBe("HTMLElement");
    expect(HTMLElement.prototype.constructor).toBe(patched);
    expect(Object.getPrototypeOf(HTML_ELEMENT_INTERFACES.HTMLDivElement)).toBe(patched);
    expect(Object.getPrototypeOf(HTMLSelectedContentElement)).toBe(patched);
    const id = fakeDom.createElement("div");
    const info = fakeDom.nodeIdentity(id);
    if (!info) throw new Error("expected a node identity");
    const div = new HTML_ELEMENT_INTERFACES.HTMLDivElement(id, info, InternalElementCtorToken);
    expect(div).toBeInstanceOf(patched);
    expect(() => new (constructable(HTMLSelectedContentElement))()).toThrow(TypeError);
  });

  it("upgrades, mints custom elements, falls back and rejects a call without new", () => {
    class MyCustom extends constructable(patched) {}
    const target = makeElement("div");
    Reflect.set(patched, "_upgradeTarget", target);
    const upgraded = new MyCustom();
    expect(upgraded).toBe(target);
    expect(Object.getPrototypeOf(target)).toBe(MyCustom.prototype);
    Reflect.set(patched, "_upgradeTarget", null);
    class TaggedCustom extends constructable(patched) {}
    ctorTagNames.set(TaggedCustom, "div");
    const created = new TaggedCustom();
    expect(Reflect.get(created, "tagName")).toBe("DIV");
    const fallback = new (constructable(patched))();
    expect(Reflect.get(fallback, "tagName")).toBe("DIV");
    expect(() => Reflect.apply(patched, undefined, [])).toThrow(TypeError);
  });
});

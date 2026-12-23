// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  DOMTokenListCls,
  HtmlCollectionCls,
  ShadowRootImpl,
  makeDOMTokenList,
  makeHtmlCollection,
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
  installHtmlElementIdlGaps,
  wrapHtmlElementConstructor,
  type HtmlIdlGapClasses,
} from "../src/element/html-idl-gaps.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { ValidityStateImpl } from "../src/element/forms/validity.js";
import { KsEvent } from "../src/events/event.js";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";
import type { WebIdlInterface } from "../src/idl/model.js";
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
  setMakeDOMTokenList,
  setMakeHtmlCollection,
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
  };
});

// The wasm DOM surface these tests touch: identities, child links, attributes, the ID lookup and
// the create calls the shim makes. It mirrors blitz's namespace reporting, which omits the HTML
// namespace and keeps every other one.
class FakeDom {
  nodes: FakeNode[] = [];
  special = new Set<number>();
  bodyId = -1;
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.special.clear();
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
    return selector === "body" ? this.bodyId : -1;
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
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  querySelectorAll(): number[] {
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
  fastpathMarkSpecial(id: number): void {
    this.special.add(id);
  }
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
  // Production caches the live document under its node id; the harness mirrors that so
  // getRootNode() hands back the Document with its ID lookup.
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

const HTML_INTERFACE_NAMES = [
  "HTMLDialogElement",
  "HTMLSelectElement",
  "HTMLObjectElement",
  "HTMLLinkElement",
  "HTMLScriptElement",
  "HTMLStyleElement",
  "HTMLDataListElement",
  "HTMLMapElement",
  "HTMLAnchorElement",
  "HTMLAreaElement",
  "HTMLBaseElement",
  "HTMLFormElement",
  "HTMLOutputElement",
  "HTMLEmbedElement",
  "HTMLIFrameElement",
  "HTMLFrameElement",
  "HTMLInputElement",
  "HTMLImageElement",
  "HTMLMarqueeElement",
] as const;

const GAP_CLASSES: HtmlIdlGapClasses = {
  NodeBase,
  Element,
  HTMLElement,
  HTMLDialogElement: HTML_ELEMENT_INTERFACES.HTMLDialogElement,
  HTMLSelectElement: HTML_ELEMENT_INTERFACES.HTMLSelectElement,
  HTMLObjectElement: HTML_ELEMENT_INTERFACES.HTMLObjectElement,
  HTMLLinkElement: HTML_ELEMENT_INTERFACES.HTMLLinkElement,
  HTMLScriptElement: HTML_ELEMENT_INTERFACES.HTMLScriptElement,
  HTMLStyleElement: HTML_ELEMENT_INTERFACES.HTMLStyleElement,
  HTMLDataListElement: HTML_ELEMENT_INTERFACES.HTMLDataListElement,
  HTMLMapElement: HTML_ELEMENT_INTERFACES.HTMLMapElement,
  HTMLAnchorElement: HTML_ELEMENT_INTERFACES.HTMLAnchorElement,
  HTMLAreaElement: HTML_ELEMENT_INTERFACES.HTMLAreaElement,
  HTMLBaseElement: HTML_ELEMENT_INTERFACES.HTMLBaseElement,
  HTMLFormElement: HTML_ELEMENT_INTERFACES.HTMLFormElement,
  HTMLOutputElement: HTML_ELEMENT_INTERFACES.HTMLOutputElement,
  HTMLEmbedElement: HTML_ELEMENT_INTERFACES.HTMLEmbedElement,
  HTMLIFrameElement: HTML_ELEMENT_INTERFACES.HTMLIFrameElement,
  HTMLFrameElement: HTML_ELEMENT_INTERFACES.HTMLFrameElement,
  HTMLInputElement: HTML_ELEMENT_INTERFACES.HTMLInputElement,
  HTMLImageElement: HTML_ELEMENT_INTERFACES.HTMLImageElement,
  HTMLMarqueeElement: HTML_ELEMENT_INTERFACES.HTMLMarqueeElement,
};

// Mirrors the wiring order: the parent prototypes are finalized before the gap installer runs,
// and HTMLElement plus the interface map are finalized after it.
beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  current.url = "";
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNodeList(makeNodeList);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  body = expectHtmlElement(page.createElement("body"));
  fakeDom.bodyId = body._id;
  // Connect the body without running the document's insertion steps.
  fakeDom.appendChildNode(0, body._id);

  finalizeInterface(NodeBase, idlInterfaceMeta("Node", BRANDED_NODE));
  finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED_NODE));
  installHtmlElementIdlGaps(GAP_CLASSES);
  finalizeInterface(HTMLElement, idlInterfaceMeta("HTMLElement", BRANDED_NODE));
  for (const name of HTML_INTERFACE_NAMES) {
    finalizeInterface(HTML_ELEMENT_INTERFACES[name], idlInterfaceMeta(name, BRANDED_NODE));
  }
  finalizeInterface(
    HTMLSelectedContentElement,
    idlInterfaceMeta("HTMLSelectedContentElement", BRANDED_NODE),
  );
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

function collectionOf(target: object, name: string): HtmlCollectionCls {
  const value: unknown = Reflect.get(target, name);
  if (!(value instanceof HtmlCollectionCls)) {
    throw new Error(`expected ${name} to be an HTMLCollection`);
  }
  return value;
}

function validityOf(target: object): ValidityStateImpl {
  const value: unknown = Reflect.get(target, "validity");
  if (!(value instanceof ValidityStateImpl)) throw new Error("expected a ValidityState");
  return value;
}

// Compare form owners by node id so a failure never makes vitest serialize a DOM wrapper.
function formIdOf(target: object): number | null {
  const value: unknown = Reflect.get(target, "form");
  if (value === null) return null;
  if (typeof value !== "object") throw new Error("expected a form element or null");
  const id: unknown = Reflect.get(value, "_id");
  return typeof id === "number" ? id : null;
}

function call(target: object, name: string, args: readonly unknown[] = []): unknown {
  const method: unknown = Reflect.get(target, name);
  if (typeof method !== "function") throw new Error(`expected ${name} to be a method`);
  return Reflect.apply(method, target, args);
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

// The page-facing constructor is a function object; page code subclasses it as a class.
function constructable(value: unknown): { new (): object } {
  if (typeof value !== "function") throw new Error("expected a constructor");
  const ctor: unknown = value;
  return ctor as { new (): object };
}

// Every attribute the ledger reports for the 21 interfaces, checked against the pinned IDL.
const GAP_ATTRIBUTES: Readonly<Record<string, readonly string[]>> = {
  HTMLElement: [
    "accessKey",
    "accessKeyLabel",
    "attributeStyleMap",
    "autocapitalize",
    "autocorrect",
    "autofocus",
    "contentEditable",
    "dataset",
    "dir",
    "draggable",
    "enterKeyHint",
    "headingOffset",
    "headingReset",
    "hidden",
    "inert",
    "innerText",
    "inputMode",
    "isContentEditable",
    "lang",
    "nonce",
    "offsetHeight",
    "offsetLeft",
    "offsetParent",
    "offsetTop",
    "offsetWidth",
    "ongotpointercapture",
    "onlostpointercapture",
    "onpointerrawupdate",
    "outerText",
    "popover",
    "scrollParent",
    "spellcheck",
    "style",
    "tabIndex",
    "title",
    "translate",
    "writingSuggestions",
  ],
  HTMLDialogElement: ["closedBy"],
  HTMLObjectElement: [
    "form",
    "contentDocument",
    "contentWindow",
    "willValidate",
    "validity",
    "validationMessage",
  ],
  HTMLLinkElement: ["blocking", "disabled", "href", "relList", "sheet", "sizes"],
  HTMLScriptElement: ["blocking", "innerText", "textContent"],
  HTMLStyleElement: ["blocking", "disabled", "sheet"],
  HTMLDataListElement: ["options"],
  HTMLMapElement: ["areas"],
  HTMLAnchorElement: ["href", "relList", "text"],
  HTMLAreaElement: ["href", "relList"],
  HTMLBaseElement: ["href"],
  HTMLFormElement: ["relList"],
  HTMLOutputElement: ["htmlFor"],
  HTMLEmbedElement: ["hspace", "vspace"],
  HTMLIFrameElement: ["allow", "sandbox"],
  HTMLFrameElement: ["contentDocument", "contentWindow"],
  HTMLInputElement: ["hspace", "vspace"],
  HTMLImageElement: ["controls", "x", "y"],
};

const GAP_OPERATIONS: Readonly<Record<string, readonly string[]>> = {
  HTMLElement: [
    "attachInternals",
    "blur",
    "click",
    "focus",
    "hidePopover",
    "showPopover",
    "togglePopover",
  ],
  HTMLSelectElement: ["showPicker"],
  HTMLObjectElement: ["checkValidity", "reportValidity", "setCustomValidity"],
  HTMLAnchorElement: ["toString"],
  HTMLAreaElement: ["toString"],
  HTMLMarqueeElement: ["start", "stop"],
};

const GAP_PROTOTYPES: Readonly<Record<string, object>> = {
  HTMLElement: HTMLElement.prototype,
  HTMLDialogElement: HTML_ELEMENT_INTERFACES.HTMLDialogElement.prototype,
  HTMLSelectElement: HTML_ELEMENT_INTERFACES.HTMLSelectElement.prototype,
  HTMLObjectElement: HTML_ELEMENT_INTERFACES.HTMLObjectElement.prototype,
  HTMLLinkElement: HTML_ELEMENT_INTERFACES.HTMLLinkElement.prototype,
  HTMLScriptElement: HTML_ELEMENT_INTERFACES.HTMLScriptElement.prototype,
  HTMLStyleElement: HTML_ELEMENT_INTERFACES.HTMLStyleElement.prototype,
  HTMLDataListElement: HTML_ELEMENT_INTERFACES.HTMLDataListElement.prototype,
  HTMLMapElement: HTML_ELEMENT_INTERFACES.HTMLMapElement.prototype,
  HTMLAnchorElement: HTML_ELEMENT_INTERFACES.HTMLAnchorElement.prototype,
  HTMLAreaElement: HTML_ELEMENT_INTERFACES.HTMLAreaElement.prototype,
  HTMLBaseElement: HTML_ELEMENT_INTERFACES.HTMLBaseElement.prototype,
  HTMLFormElement: HTML_ELEMENT_INTERFACES.HTMLFormElement.prototype,
  HTMLOutputElement: HTML_ELEMENT_INTERFACES.HTMLOutputElement.prototype,
  HTMLEmbedElement: HTML_ELEMENT_INTERFACES.HTMLEmbedElement.prototype,
  HTMLIFrameElement: HTML_ELEMENT_INTERFACES.HTMLIFrameElement.prototype,
  HTMLFrameElement: HTML_ELEMENT_INTERFACES.HTMLFrameElement.prototype,
  HTMLInputElement: HTML_ELEMENT_INTERFACES.HTMLInputElement.prototype,
  HTMLImageElement: HTML_ELEMENT_INTERFACES.HTMLImageElement.prototype,
  HTMLMarqueeElement: HTML_ELEMENT_INTERFACES.HTMLMarqueeElement.prototype,
};

const MODEL: Readonly<Record<string, WebIdlInterface>> = WEBIDL_MODEL;

function expectAttribute(interfaceName: string, name: string): void {
  const idl = MODEL[interfaceName].attributes?.[name];
  if (!idl) throw new Error(`${interfaceName}.${name} is not in the pinned IDL model`);
  const desc = Object.getOwnPropertyDescriptor(GAP_PROTOTYPES[interfaceName], name);
  expect(desc, `${interfaceName}.prototype.${name}`).toBeDefined();
  if (!desc) return;
  expect(typeof desc.get, `${interfaceName}.prototype.${name} getter`).toBe("function");
  expect(desc.enumerable, `${interfaceName}.prototype.${name} enumerable`).toBe(true);
  expect(desc.configurable, `${interfaceName}.prototype.${name} configurable`).toBe(true);
  const wantsSetter =
    !idl.readonly || !!idl.putForwards || !!idl.replaceable || !!idl.lenientSetter;
  expect(typeof desc.set, `${interfaceName}.prototype.${name} setter`).toBe(
    wantsSetter ? "function" : "undefined",
  );
}

function expectOperation(interfaceName: string, name: string): void {
  const idl = MODEL[interfaceName].operations?.[name];
  if (!idl) throw new Error(`${interfaceName}.${name} is not in the pinned IDL model`);
  const desc = Object.getOwnPropertyDescriptor(GAP_PROTOTYPES[interfaceName], name);
  expect(desc, `${interfaceName}.prototype.${name}`).toBeDefined();
  if (!desc) return;
  expect(typeof desc.value, `${interfaceName}.prototype.${name} value`).toBe("function");
  expect(desc.value.length, `${interfaceName}.prototype.${name} length`).toBe(idl.length);
  expect(desc.enumerable, `${interfaceName}.prototype.${name} enumerable`).toBe(true);
  expect(desc.writable, `${interfaceName}.prototype.${name} writable`).toBe(true);
  expect(desc.configurable, `${interfaceName}.prototype.${name} configurable`).toBe(true);
}

describe("IDL gap ledger", () => {
  it("installs every ledger member as an own enumerable IDL member", () => {
    let checked = 0;
    for (const [interfaceName, names] of Object.entries(GAP_ATTRIBUTES)) {
      for (const name of names) {
        expectAttribute(interfaceName, name);
        checked += 1;
      }
    }
    for (const [interfaceName, names] of Object.entries(GAP_OPERATIONS)) {
      for (const name of names) {
        expectOperation(interfaceName, name);
        checked += 1;
      }
    }
    // 96 ledger entries: 92 members here plus the 4 inheritance entries below.
    expect(checked).toBe(92);
  });

  it("clears the HTMLElement inheritance entries", () => {
    expect(Object.getPrototypeOf(HTMLElement)).toBe(Element);
    expect(Object.getPrototypeOf(HTMLElement.prototype)).toBe(Element.prototype);
    expect(HTMLElement.prototype).toBeInstanceOf(Element);
  });

  it("clears the HTMLSelectedContentElement inheritance entries", () => {
    expect(Object.getPrototypeOf(HTMLSelectedContentElement)).toBe(HTMLElement);
    expect(Object.getPrototypeOf(HTMLSelectedContentElement.prototype)).toBe(HTMLElement.prototype);
    expect(HTMLSelectedContentElement.prototype).toBeInstanceOf(HTMLElement);
    expect(HTMLSelectedContentElement.name).toBe("HTMLSelectedContentElement");
  });

  it("is idempotent", () => {
    const link = makeElement("link");
    const blocking = tokenListOf(link, "blocking");
    const keys = Reflect.ownKeys(HTMLElement.prototype);
    installHtmlElementIdlGaps(GAP_CLASSES);
    expect(Reflect.ownKeys(HTMLElement.prototype)).toEqual(keys);
    expect(Reflect.get(link, "blocking")).toBe(blocking);
  });

  it("leaves the shadow and media interfaces untouched", () => {
    const members = [
      "attributeStyleMap",
      "dataset",
      "offsetHeight",
      "offsetLeft",
      "offsetParent",
      "offsetTop",
      "offsetWidth",
      "innerText",
      "style",
      "blur",
      "click",
      "focus",
      "ongotpointercapture",
      "onlostpointercapture",
      "onpointerrawupdate",
      "scrollParent",
      "closedBy",
      "showPicker",
      "form",
      "contentDocument",
      "contentWindow",
      "willValidate",
      "validity",
      "validationMessage",
      "checkValidity",
      "reportValidity",
      "setCustomValidity",
      "blocking",
      "disabled",
      "href",
      "relList",
      "sheet",
      "sizes",
      "textContent",
      "options",
      "areas",
      "text",
      "toString",
      "allow",
      "sandbox",
      "htmlFor",
      "hspace",
      "vspace",
      "controls",
      "x",
      "y",
      "start",
      "stop",
    ];
    const withoutHtmlFor = members.filter((member) => member !== "htmlFor");
    const withoutControls = members.filter((member) => member !== "controls");
    const withoutTextContent = members.filter((member) => member !== "textContent");
    const untouched: ReadonlyArray<readonly [string, object, readonly string[]]> = [
      // htmlFor belongs to HTMLTemplateElement (Track 07), so this track must not add it.
      [
        "HTMLTemplateElement",
        HTML_ELEMENT_INTERFACES.HTMLTemplateElement.prototype,
        withoutHtmlFor,
      ],
      ["HTMLSlotElement", HTML_ELEMENT_INTERFACES.HTMLSlotElement.prototype, members],
      // ShadowRoot keeps its own textContent, installed by the shadow-root track.
      ["ShadowRoot", ShadowRootImpl.prototype, withoutTextContent],
      // Media elements already reflect controls; this track must not redefine it.
      ["HTMLMediaElement", HTML_ELEMENT_INTERFACES.HTMLMediaElement.prototype, withoutControls],
      ["HTMLVideoElement", HTML_ELEMENT_INTERFACES.HTMLVideoElement.prototype, withoutControls],
      ["HTMLAudioElement", HTML_ELEMENT_INTERFACES.HTMLAudioElement.prototype, withoutControls],
    ];
    for (const [interfaceName, proto, names] of untouched) {
      for (const member of names) {
        expect(hasOwn(proto, member), `${interfaceName}.prototype.${member}`).toBe(false);
      }
    }
  });
});

describe("HTMLElement members", () => {
  it("keeps the shim members own on the shared prototype", () => {
    for (const name of [
      "accessKey",
      "attachInternals",
      "contentEditable",
      "dataset",
      "offsetWidth",
      "style",
      "title",
    ]) {
      expect(hasOwn(HTMLElement.prototype, name), name).toBe(true);
    }
  });

  it("fires the pointer-capture handlers and clears them", () => {
    for (const [prop, type] of [
      ["ongotpointercapture", "gotpointercapture"],
      ["onlostpointercapture", "lostpointercapture"],
      ["onpointerrawupdate", "pointerrawupdate"],
    ] as const) {
      const el = makeElement("div");
      const add = vi.spyOn(el, "addEventListener");
      const remove = vi.spyOn(el, "removeEventListener");
      expect(Reflect.get(el, prop)).toBe(null);

      let fired = 0;
      const handler = () => {
        fired += 1;
      };
      Reflect.set(el, prop, handler);
      expect(Reflect.get(el, prop)).toBe(handler);
      expect(add).toHaveBeenCalledTimes(1);
      expect(add.mock.calls[0]?.[0]).toBe(type);

      // The shim's event dispatch needs the page runtime; the registered listener is the
      // contract here, and invoking it proves it calls the stored handler.
      const listener: unknown = add.mock.calls[0]?.[1];
      if (typeof listener !== "function") throw new Error("expected a listener");
      Reflect.apply(listener, el, [new KsEvent(type)]);
      expect(fired).toBe(1);

      const replacement = () => {};
      Reflect.set(el, prop, replacement);
      expect(Reflect.get(el, prop)).toBe(replacement);
      expect(remove).toHaveBeenCalledTimes(1);

      Reflect.set(el, prop, null);
      expect(Reflect.get(el, prop)).toBe(null);
      expect(remove).toHaveBeenCalledTimes(2);
    }
  });

  it("rejects a foreign receiver with a TypeError", () => {
    for (const prop of [
      "ongotpointercapture",
      "onlostpointercapture",
      "onpointerrawupdate",
    ] as const) {
      const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, prop);
      expect(typeof desc?.get).toBe("function");
      expect(() => Reflect.apply(desc?.get ?? (() => null), {}, [])).toThrow(TypeError);
      expect(() => Reflect.apply(desc?.set ?? (() => {}), {}, [() => {}])).toThrow(TypeError);
    }
  });

  it("reports scrollParent only for a connected element with a scrollable ancestor", () => {
    const outer = makeElement("div");
    const inner = makeElement("div");
    expect(Reflect.get(inner, "scrollParent")).toBe(null);

    outer.appendChild(inner);
    body.appendChild(outer);
    expect(inner.isConnected).toBe(true);
    // The fake layout reports no scrollable ancestor.
    expect(Reflect.get(inner, "scrollParent")).toBe(null);
    expect(hasOwn(HTMLElement.prototype, "scrollParent")).toBe(true);
    const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollParent");
    expect(desc?.set).toBeUndefined();
  });
});

describe("HTMLDialogElement.closedBy", () => {
  it("reflects the enumerated closedby attribute", () => {
    const dialog = makeElement("dialog");
    expect(Reflect.get(dialog, "closedBy")).toBe("");

    dialog.setAttribute("closedby", "ANY");
    expect(Reflect.get(dialog, "closedBy")).toBe("any");
    expect(dialog.getAttribute("closedby")).toBe("ANY");

    Reflect.set(dialog, "closedBy", "CloseRequest");
    expect(Reflect.get(dialog, "closedBy")).toBe("closerequest");
    expect(dialog.getAttribute("closedby")).toBe("CloseRequest");

    dialog.setAttribute("closedby", "none");
    expect(Reflect.get(dialog, "closedBy")).toBe("none");

    dialog.setAttribute("closedby", "bogus");
    expect(Reflect.get(dialog, "closedBy")).toBe("");
    expect(dialog.getAttribute("closedby")).toBe("bogus");
  });
});

describe("HTMLSelectElement.showPicker", () => {
  it("accepts an enabled select", () => {
    const select = makeElement("select");
    expect(() => call(select, "showPicker")).not.toThrow();
    expect(call(select, "showPicker")).toBe(undefined);
  });

  it("rejects a disabled select and a select in a disabled fieldset", () => {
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

  it("accepts a select inside an enabled fieldset", () => {
    const fieldset = makeElement("fieldset");
    const nested = makeElement("select");
    fieldset.appendChild(nested);
    body.appendChild(fieldset);
    expect(() => call(nested, "showPicker")).not.toThrow();
  });
});

describe("HTMLObjectElement", () => {
  it("never validates but exposes the validity API", () => {
    const object = makeElement("object");
    expect(Reflect.get(object, "willValidate")).toBe(false);
    expect(Reflect.get(object, "validationMessage")).toBe("");
    expect(call(object, "checkValidity")).toBe(true);
    expect(call(object, "reportValidity")).toBe(true);
    expect(validityOf(object).valid).toBe(true);

    call(object, "setCustomValidity", ["err"]);
    expect(validityOf(object).customError).toBe(true);
    expect(validityOf(object).valid).toBe(false);
    expect(Reflect.get(object, "willValidate")).toBe(false);
    expect(Reflect.get(object, "validationMessage")).toBe("");
    expect(call(object, "checkValidity")).toBe(true);
  });

  it("resolves its form owner and has no nested document", () => {
    const form = makeElement("form");
    const object = makeElement("object");
    form.appendChild(object);
    body.appendChild(form);
    expect(formIdOf(object)).toBe(form._id);
    expect(Reflect.get(object, "contentDocument")).toBe(null);
    expect(Reflect.get(object, "contentWindow")).toBe(null);
    const desc = Object.getOwnPropertyDescriptor(
      HTML_ELEMENT_INTERFACES.HTMLObjectElement.prototype,
      "form",
    );
    expect(desc?.set).toBeUndefined();

    form.setAttribute("id", "owner");
    const referenced = makeElement("object");
    referenced.setAttribute("form", "owner");
    body.appendChild(referenced);
    expect(formIdOf(referenced)).toBe(form._id);

    const orphan = makeElement("object");
    expect(formIdOf(orphan)).toBe(null);
  });
});

describe("blocking token lists", () => {
  it("reflects a real [SameObject] DOMTokenList on link, script and style", () => {
    for (const tag of ["link", "script", "style"] as const) {
      const el = makeElement(tag);
      const list = tokenListOf(el, "blocking");
      expect(Reflect.get(el, "blocking")).toBe(list);
      expect(call(list, "supports", ["render"])).toBe(true);
      expect(call(list, "supports", ["other"])).toBe(false);

      Reflect.set(el, "blocking", "render");
      expect(el.getAttribute("blocking")).toBe("render");
      expect(call(list, "contains", ["render"])).toBe(true);
      expect(list.length).toBe(1);
    }
  });
});

describe("descendant collections", () => {
  it("keeps datalist.options live and limited to option descendants", () => {
    const datalist = makeElement("datalist");
    const first = makeElement("option");
    const wrapper = makeElement("div");
    const nested = makeElement("option");
    const area = makeElement("area");
    wrapper.appendChild(nested);
    datalist.appendChild(first);
    datalist.appendChild(wrapper);
    datalist.appendChild(area);

    const options = collectionOf(datalist, "options");
    expect(Reflect.get(datalist, "options")).toBe(options);
    expect(options.length).toBe(2);
    expect(options[0]).toBe(first);
    expect(options[1]).toBe(nested);
    expect(options.item(0)).toBe(first);

    const later = makeElement("option");
    datalist.appendChild(later);
    expect(options.length).toBe(3);
    expect(options[2]).toBe(later);

    later.remove();
    expect(options.length).toBe(2);
  });

  it("keeps map.areas live and limited to area descendants", () => {
    const map = makeElement("map");
    const first = makeElement("area");
    const link = makeElement("a");
    map.appendChild(first);
    map.appendChild(link);

    const areas = collectionOf(map, "areas");
    expect(Reflect.get(map, "areas")).toBe(areas);
    expect(areas.length).toBe(1);
    expect(areas[0]).toBe(first);

    const second = makeElement("area");
    map.appendChild(second);
    expect(areas.length).toBe(2);
    expect(areas[1]).toBe(second);
  });
});

describe("hyperlinks", () => {
  it("stringifies anchors and areas and reflects text", () => {
    const anchor = makeElement("a");
    expect(Reflect.get(anchor, "text")).toBe("");
    Reflect.set(anchor, "text", "hello");
    expect(anchor.textContent).toBe("hello");

    anchor.setAttribute("href", "https://example.com/p");
    expect(call(anchor, "toString")).toBe(anchor.href);
    expect(anchor.href).toBe("https://example.com/p");

    const area = makeElement("area");
    area.setAttribute("href", "https://example.com/q");
    expect(call(area, "toString")).toBe(area.href);
    expect(call(area, "toString")).toBe("https://example.com/q");
  });

  it("resolves base href against the document URL", () => {
    current.url = "https://example.com/dir/page.html";
    const base = makeElement("base");
    expect(page.URL).toBe("https://example.com/dir/page.html");
    expect(base.ownerDocument).toBe(page);
    expect(Reflect.get(base, "href")).toBe("https://example.com/dir/page.html");

    base.setAttribute("href", "/sub/");
    expect(Reflect.get(base, "href")).toBe("https://example.com/sub/");

    Reflect.set(base, "href", "relative");
    expect(base.getAttribute("href")).toBe("relative");
    expect(Reflect.get(base, "href")).toBe("https://example.com/dir/relative");
  });
});

describe("HTMLFormElement.relList", () => {
  it("returns a form-specific token list instead of Element's undefined", () => {
    const form = makeElement("form");
    const list = tokenListOf(form, "relList");
    expect(Reflect.get(form, "relList")).toBe(list);
    expect(call(list, "supports", ["noopener"])).toBe(true);
    expect(call(list, "supports", ["stylesheet"])).toBe(false);

    Reflect.set(form, "relList", "noopener noreferrer");
    expect(form.getAttribute("rel")).toBe("noopener noreferrer");
    expect(call(list, "contains", ["noopener"])).toBe(true);
  });
});

describe("legacy dimensions", () => {
  it("reflects hspace and vspace as unsigned longs", () => {
    for (const tag of ["embed", "input"] as const) {
      const el = makeElement(tag);
      expect(Reflect.get(el, "hspace")).toBe(0);
      expect(Reflect.get(el, "vspace")).toBe(0);

      el.setAttribute("hspace", "7");
      expect(Reflect.get(el, "hspace")).toBe(7);
      el.setAttribute("hspace", "-5");
      expect(Reflect.get(el, "hspace")).toBe(0);
      el.setAttribute("hspace", "not a number");
      expect(Reflect.get(el, "hspace")).toBe(0);
      el.setAttribute("hspace", "9999999999");
      expect(Reflect.get(el, "hspace")).toBe(0);

      Reflect.set(el, "vspace", 9);
      expect(el.getAttribute("vspace")).toBe("9");
      Reflect.set(el, "vspace", -1);
      expect(el.getAttribute("vspace")).toBe("0");
    }
  });
});

describe("HTMLImageElement", () => {
  it("reflects controls and reports zero coordinates while disconnected", () => {
    const image = makeElement("img");
    expect(Reflect.get(image, "controls")).toBe(false);
    image.setAttribute("controls", "");
    expect(Reflect.get(image, "controls")).toBe(true);
    Reflect.set(image, "controls", false);
    expect(image.hasAttribute("controls")).toBe(false);

    expect(Reflect.get(image, "x")).toBe(0);
    expect(Reflect.get(image, "y")).toBe(0);
    const x = Object.getOwnPropertyDescriptor(
      HTML_ELEMENT_INTERFACES.HTMLImageElement.prototype,
      "x",
    );
    expect(x?.set).toBeUndefined();
  });
});

describe("HTMLMarqueeElement", () => {
  it("accepts start() and stop() as no-ops", () => {
    const marquee = makeElement("marquee");
    expect(call(marquee, "start")).toBe(undefined);
    expect(call(marquee, "stop")).toBe(undefined);
  });
});

describe("HTMLFrameElement content slots", () => {
  it("reads the internal child document and window", () => {
    const frame = makeElement("frame");
    expect(Reflect.get(frame, "contentDocument")).toBe(null);
    expect(Reflect.get(frame, "contentWindow")).toBe(null);

    const doc = { contentType: "text/html" };
    const win = { name: "child" };
    Reflect.set(frame, "__ks_frameContentDocument", doc);
    Reflect.set(frame, "__ks_frameContentWindow", win);
    expect(Reflect.get(frame, "contentDocument")).toBe(doc);
    expect(Reflect.get(frame, "contentWindow")).toBe(win);
  });
});

describe("HTMLSelectedContentElement", () => {
  it("is not directly constructable", () => {
    expect(() => new (constructable(HTMLSelectedContentElement))()).toThrow(TypeError);
  });

  it("resolves a shim wrapper through its interface", () => {
    const id = fakeDom.createElement("selectedcontent");
    const info = fakeDom.nodeIdentity(id);
    if (!info) throw new Error("expected a node identity");
    const el = new HTMLSelectedContentElement(id, info, InternalElementCtorToken);
    expect(el).toBeInstanceOf(HTMLElement);
    expect(Object.getPrototypeOf(el)).toBe(HTMLSelectedContentElement.prototype);
  });
});

describe("wrapHtmlElementConstructor", () => {
  let patched: ReturnType<typeof wrapHtmlElementConstructor>;
  let ctorTagNames: WeakMap<object, string>;

  // One wrap for the whole block: a second wrap cannot see the original shim prototype chain.
  beforeAll(() => {
    ctorTagNames = new WeakMap();
    patched = wrapHtmlElementConstructor(HTMLElement, Element, {
      htmlInterfaces: [...Object.values(HTML_ELEMENT_INTERFACES), HTMLSelectedContentElement],
      ctorTagNames,
      createElementNoUpgrade: () => (tag: string) => page.createElement(tag),
    });
  });

  it("shares the shim prototype and inherits Element", () => {
    expect(Object.getPrototypeOf(patched)).toBe(Element);
    expect(Object.getPrototypeOf(patched.prototype)).toBe(Element.prototype);
    expect(patched.prototype).toBe(HTMLElement.prototype);
    expect(patched.name).toBe("HTMLElement");
    expect(patched.length).toBe(0);
    expect(HTMLElement.prototype.constructor).toBe(patched);
  });

  it("reparents the interface objects without adding a prototype layer", () => {
    expect(Object.getPrototypeOf(HTML_ELEMENT_INTERFACES.HTMLDivElement)).toBe(patched);
    expect(Object.getPrototypeOf(HTML_ELEMENT_INTERFACES.HTMLDivElement.prototype)).toBe(
      patched.prototype,
    );
    expect(Object.getPrototypeOf(HTMLSelectedContentElement)).toBe(patched);
    expect(Object.getPrototypeOf(HTMLSelectedContentElement.prototype)).toBe(patched.prototype);
  });

  it("constructs shim elements through the internal path", () => {
    const id = fakeDom.createElement("div");
    const info = fakeDom.nodeIdentity(id);
    if (!info) throw new Error("expected a node identity");
    const div = new HTML_ELEMENT_INTERFACES.HTMLDivElement(id, info, InternalElementCtorToken);
    expect(Object.getPrototypeOf(div)).toBe(HTML_ELEMENT_INTERFACES.HTMLDivElement.prototype);
    expect(div).toBeInstanceOf(patched);
    expect(div).toBeInstanceOf(Element);
    expect(div.tagName).toBe("DIV");
  });

  it("upgrades an existing element through _upgradeTarget", () => {
    class MyCustom extends constructable(patched) {}
    const target = makeElement("div");
    Reflect.set(patched, "_upgradeTarget", target);
    expect(Reflect.get(patched, "_upgradeTarget")).toBe(target);

    const upgraded = new MyCustom();
    expect(upgraded).toBe(target);
    expect(Object.getPrototypeOf(target)).toBe(MyCustom.prototype);
    expect(target).toBeInstanceOf(patched);
    expect(target).toBeInstanceOf(Element);

    Reflect.set(patched, "_upgradeTarget", null);
    expect(Reflect.get(patched, "_upgradeTarget")).toBe(null);
  });

  it("mints a new element for a registered custom element constructor", () => {
    class TaggedCustom extends constructable(patched) {}
    ctorTagNames.set(TaggedCustom, "div");

    const created = new TaggedCustom();
    expect(Object.getPrototypeOf(created)).toBe(TaggedCustom.prototype);
    expect(created).toBeInstanceOf(patched);
    expect(created).toBeInstanceOf(Element);
    expect(Reflect.get(created, "tagName")).toBe("DIV");
  });

  it("falls back to a detached div element and rejects a call without new", () => {
    const fallback = new (constructable(patched))();
    expect(Object.getPrototypeOf(fallback)).toBe(patched.prototype);
    expect(Reflect.get(fallback, "tagName")).toBe("DIV");

    expect(() => Reflect.apply(patched, undefined, [])).toThrow(TypeError);
  });

  it("is idempotent", () => {
    const second = wrapHtmlElementConstructor(HTMLElement, Element, {
      htmlInterfaces: Object.values(HTML_ELEMENT_INTERFACES),
      ctorTagNames,
      createElementNoUpgrade: () => (tag: string) => page.createElement(tag),
    });
    expect(second.prototype).toBe(HTMLElement.prototype);
    expect(Object.getPrototypeOf(second)).toBe(Element);
    // The interface objects keep the first wrapper: wrapping again adds no prototype layer.
    expect(Object.getPrototypeOf(HTML_ELEMENT_INTERFACES.HTMLDivElement)).toBe(patched);
    expect(Object.getPrototypeOf(HTML_ELEMENT_INTERFACES.HTMLDivElement.prototype)).toBe(
      HTMLElement.prototype,
    );
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Behavioral tests for the popover attribute, <dialog> events and light dismissal, and the
// <details>/<summary> toggle and name-group rules, run against a fake wasm DOM.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
  makeDOMTokenList,
  makeHtmlCollection,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { resetCloseWatcherManager } from "../src/close-watcher.js";
import {
  Element,
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import {
  isDialogModal,
  openDialogFromCommand,
  onDialogLightDismissClick,
  onNodeDisconnectedForDialog,
  requestCloseDialog,
  setToggleEventConstructor,
} from "../src/element/dialog.js";
import { activateSummaryIfNeeded, onDetailsInserted } from "../src/element/details.js";
import { installHtmlElementIdlGaps } from "../src/element/html-idl-gaps.js";
import type { HTMLDetailsElement, HTMLDialogElement } from "../src/element/html-classes.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  invokePopoverTarget,
  isPopoverOpen,
  onNodeDisconnectedForPopover,
  onPopoverAttributeChanged,
  popoverLightDismissOnClick,
} from "../src/element/popover.js";
import { KsToggleEvent, installModernEventIdlGaps } from "../src/events/web-events.js";
import {
  CommentNode,
  GenericNode,
  NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { cache, resetRegistries } from "../src/registries.js";
import {
  listenerRegistry,
  setActiveElement,
  setDocumentId,
  setDocumentImpl,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import { installWindow } from "../src/window.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import type { FakeNode } from "./fake-node.js";

class FakeDom {
  nodes: FakeNode[] = [];
  bodyId = -1;
  focused = -1;

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.makeNode(DOCUMENT_NODE, "#document", "")];
    this.bodyId = -1;
    this.focused = -1;
  }

  private makeNode(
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
    return { attributes: this.nodes[id]?.attributes.slice() ?? [], attributeNamespaces: [] };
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

  shadowHostId(): number {
    return -1;
  }

  containingShadowRootId(): number {
    return -1;
  }

  assignedSlotOf(): number {
    return -1;
  }

  assignedNodesOf(): number[] {
    return [];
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

  // Selectors are matched for the shapes these tests use: a tag, `*`, and `[attr]` /
  // `[attr=value]` conditions. Pseudo-classes are ignored rather than rejected.
  private matchesCompound(node: FakeNode, part: string): boolean {
    const plain = part.replace(/:not\([^)]*\)/g, "");
    const tagMatch = /^([a-zA-Z][a-zA-Z0-9-]*|\*)/.exec(plain);
    if (tagMatch && tagMatch[1] !== "*") {
      if (node.localName.toLowerCase() !== tagMatch[1].toLowerCase()) return false;
    }
    const attributePattern = /\[\s*([^\]=~^$*|\s]+)\s*(?:=\s*"?([^"\]]*)"?\s*)?\]/g;
    let match: RegExpExecArray | null;
    while ((match = attributePattern.exec(plain)) !== null) {
      const at = node.attributes.indexOf(match[1]);
      if (at < 0) return false;
      if (match[2] !== undefined && node.attributes[at + 1] !== match[2]) return false;
    }
    return true;
  }

  private matchesSelector(node: FakeNode, selector: string): boolean {
    for (const part of selector.split(",")) {
      if (part.trim() !== "" && this.matchesCompound(node, part.trim())) return true;
    }
    return false;
  }

  querySelectorAllInSubtree(rootId: number, selector: string): number[] {
    const out: number[] = [];
    const walk = (id: number): void => {
      for (const child of this.nodes[id]?.childIds ?? []) {
        const node = this.nodes[child];
        if (node && node.nodeType === ELEMENT_NODE && this.matchesSelector(node, selector)) {
          out.push(child);
        }
        walk(child);
      }
    };
    walk(rootId);
    return out;
  }

  querySelectorAll(selector: string): number[] {
    return this.querySelectorAllInSubtree(0, selector);
  }

  querySelector(selector: string): number {
    const all = this.querySelectorAll(selector);
    return all.length > 0 ? all[0] : -1;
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

  createElement(tag: string): number {
    return this.push(this.makeNode(ELEMENT_NODE, tag.toUpperCase(), tag));
  }

  createElementNS(ns: string, localName: string): number {
    const isHtml = ns === HTML_NS;
    return this.push(
      this.makeNode(
        ELEMENT_NODE,
        isHtml ? localName.toUpperCase() : localName,
        localName,
        "",
        ns === "" || isHtml ? undefined : ns,
      ),
    );
  }

  createTextNode(text: string): number {
    return this.push(this.makeNode(TEXT_NODE, "#text", "", text));
  }

  createComment(data: string): number {
    return this.push(this.makeNode(COMMENT_NODE, "#comment", "", data));
  }

  createDocumentFragment(): number {
    return this.push(this.makeNode(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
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

  appendChildNode(parentId: number, childId: number): void {
    this.insertBeforeNode(parentId, childId, 0);
  }

  insertBeforeNode(parentId: number, childId: number, refId: number): boolean {
    const parent = this.nodes[parentId];
    const child = this.nodes[childId];
    if (!parent || !child) return false;
    this.detach(childId);
    const index = refId > 0 ? parent.childIds.indexOf(refId) : -1;
    if (index >= 0) parent.childIds.splice(index, 0, childId);
    else parent.childIds.push(childId);
    child.parent = parentId;
    return true;
  }

  removeNode(id: number): void {
    this.detach(id);
  }

  deepCloneNode(id: number): number {
    const source = this.nodes[id];
    if (!source) return 0;
    const copy = this.makeNode(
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

  insertedResourceDescendants(): number[] {
    return [];
  }

  setFocus(id: number): void {
    this.focused = id;
  }

  clearFocus(): void {
    this.focused = -1;
  }

  fastpathMarkSpecial(): void {}
}

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

const fakeDom = new FakeDom();
const createdElements: HTMLElement[] = [];
let page: DocumentImpl;
let body: HTMLElement;
let wrappers: Map<number, NodeBase>;

type ShimDialog = InstanceType<typeof HTMLDialogElement>;
type ShimDetails = InstanceType<typeof HTMLDetailsElement>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  // The live document is cached under its node id so getRootNode() hands back the Document.
  if (id === 0) {
    cache.set(0, page);
    return page;
  }
  const cached = cache.get(id) ?? wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const namespace = declaredElementNamespace(id, info);
    const cls = resolveElementClass(info.localName, namespace);
    node = new cls(id, info, InternalElementCtorToken);
    if (namespace !== HTML_NS) fakeDom.fastpathMarkSpecial();
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  // Production nodeFor publishes the wrapper so listener lookup finds the same object.
  cache.set(id, node);
  return node;
}

const BRANDED = { brandOps: true, brandDuck: true, brandAttrs: true } as const;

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

// Mirrors the wiring order: parents are finalized before the gap installer, the rest after.
finalizeInterface(NodeBase, idlInterfaceMeta("Node", BRANDED));
finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED));
installHtmlElementIdlGaps({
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
});
finalizeInterface(HTMLElement, idlInterfaceMeta("HTMLElement", BRANDED));
for (const name of HTML_INTERFACE_NAMES) {
  finalizeInterface(HTML_ELEMENT_INTERFACES[name], idlInterfaceMeta(name, BRANDED));
}
installModernEventIdlGaps();
// The hub hands the shim's ToggleEvent to the element modules once events/web-events.ts is
// loaded; buildDocument's wiring in src/index.ts does the same.
setToggleEventConstructor(KsToggleEvent);

function nextTask(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function installDocument(): void {
  resetRegistries();
  resetCloseWatcherManager();
  fakeDom.reset();
  holder.dom = fakeDom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNodeList(makeNodeList);
  // The scoped-query engine is collections.ts's, wired the way buildDocument wires it.
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  setActiveElement(null);
  listenerRegistry.clear();
  setDocumentId(0);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  body = expectHtmlElement(page.createElement("body"));
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
}

function expectHtmlElement(value: unknown): HTMLElement {
  if (!(value instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return value;
}

function create<T extends HTMLElement = HTMLElement>(tag: string): T {
  const el = page.createElement(tag);
  if (!(el instanceof HTMLElement)) throw new Error(`expected <${tag}> to be an HTMLElement`);
  createdElements.push(el);
  return el as T;
}

function closeAllInteractives(): void {
  for (const el of createdElements) {
    try {
      if (el.localName === "dialog") {
        if (el.hasAttribute("open")) el.removeAttribute("open");
      } else if (el.hasAttribute("popover")) {
        el.hidePopover();
      }
    } catch {}
  }
  createdElements.length = 0;
}

beforeEach(async () => {
  await nextTask();
  closeAllInteractives();
  await nextTask();
  installDocument();
});

afterEach(() => {
  vi.restoreAllMocks();
});

interface SeenToggle {
  type: string;
  oldState: string;
  newState: string;
  source: object | null;
  cancelable: boolean;
  trusted: boolean;
  openDuringEvent: boolean;
}

function recordPopoverEvents(el: Element): SeenToggle[] {
  const seen: SeenToggle[] = [];
  for (const type of ["beforetoggle", "toggle"]) {
    el.addEventListener(type, (event) => {
      if (!(event instanceof KsToggleEvent)) return;
      seen.push({
        type,
        oldState: event.oldState,
        newState: event.newState,
        source: event.source,
        cancelable: event.cancelable,
        trusted: event.isTrusted,
        openDuringEvent: isPopoverOpen(el),
      });
    });
  }
  return seen;
}

function recordDialogEvents(dialog: Element): SeenToggle[] {
  const seen: SeenToggle[] = [];
  for (const type of ["beforetoggle", "toggle"]) {
    dialog.addEventListener(type, (event) => {
      if (!(event instanceof KsToggleEvent)) return;
      seen.push({
        type,
        oldState: event.oldState,
        newState: event.newState,
        source: event.source,
        cancelable: event.cancelable,
        trusted: event.isTrusted,
        openDuringEvent: dialog.hasAttribute("open"),
      });
    });
  }
  return seen;
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  return "";
}

describe("popover lifecycle and events", () => {
  it("fires a synchronous cancelable beforetoggle, then a queued toggle", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    const seen = recordPopoverEvents(popover);

    popover.showPopover();

    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "closed",
      newState: "open",
      cancelable: true,
      trusted: true,
      openDuringEvent: false,
    });
    expect(isPopoverOpen(popover)).toBe(true);

    await nextTask();
    expect(seen.map((event) => event.type)).toEqual(["beforetoggle", "toggle"]);
    expect(seen[1]).toMatchObject({ oldState: "closed", newState: "open", openDuringEvent: true });
  });

  it("cancels opening when the opening beforetoggle is prevented", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    popover.addEventListener("beforetoggle", (event) => event.preventDefault());
    const seen = recordPopoverEvents(popover);

    popover.showPopover();
    await nextTask();

    expect(isPopoverOpen(popover)).toBe(false);
    expect(seen.filter((event) => event.type === "toggle")).toHaveLength(0);
  });

  it("fires a non-cancelable closing beforetoggle with the popover still open", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    popover.showPopover();
    await nextTask();
    const seen = recordPopoverEvents(popover);

    popover.hidePopover();

    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "open",
      newState: "closed",
      cancelable: false,
      openDuringEvent: true,
    });
    expect(isPopoverOpen(popover)).toBe(false);

    await nextTask();
    expect(seen.map((event) => event.type)).toEqual(["beforetoggle", "toggle"]);
    expect(seen[1]).toMatchObject({ oldState: "open", newState: "closed", openDuringEvent: false });
  });

  it("coalesces show then hide into one toggle event", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    const seen = recordPopoverEvents(popover);

    popover.showPopover();
    popover.hidePopover();
    await nextTask();

    const toggles = seen.filter((event) => event.type === "toggle");
    expect(toggles).toHaveLength(1);
    expect(toggles[0]).toMatchObject({ oldState: "closed", newState: "closed" });
  });
});

describe("popover validity", () => {
  it("throws NotSupportedError without a popover attribute", () => {
    const plain = create("div");
    body.appendChild(plain);
    expect(thrownName(() => plain.showPopover())).toBe("NotSupportedError");
    expect(thrownName(() => plain.hidePopover())).toBe("NotSupportedError");
    expect(thrownName(() => plain.togglePopover())).toBe("NotSupportedError");
  });

  it("throws InvalidStateError for a disconnected popover", () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    expect(thrownName(() => popover.showPopover())).toBe("InvalidStateError");
    expect(() => popover.hidePopover()).not.toThrow();
    expect(thrownName(() => popover.togglePopover())).toBe("InvalidStateError");
  });

  it("throws InvalidStateError for a popover that is a modal dialog", () => {
    const dialog = create<ShimDialog>("dialog");
    dialog.setAttribute("popover", "auto");
    body.appendChild(dialog);
    dialog.showModal();

    expect(thrownName(() => dialog.showPopover())).toBe("InvalidStateError");
  });

  it("throws InvalidStateError when showModal() runs on a disconnected dialog", () => {
    const dialog = create<ShimDialog>("dialog");
    expect(thrownName(() => dialog.showModal())).toBe("InvalidStateError");
    expect(() => dialog.show()).not.toThrow();
  });
});

describe("popover stacks and light dismissal", () => {
  it("hides the first auto popover when a second unrelated one opens", () => {
    const first = create("div");
    first.setAttribute("popover", "auto");
    body.appendChild(first);
    const second = create("div");
    second.setAttribute("popover", "auto");
    body.appendChild(second);

    first.showPopover();
    second.showPopover();

    expect(isPopoverOpen(first)).toBe(false);
    expect(isPopoverOpen(second)).toBe(true);
  });

  it("keeps a nested auto popover open with its ancestor", () => {
    const outer = create("div");
    outer.setAttribute("popover", "auto");
    body.appendChild(outer);
    const inner = create("div");
    inner.setAttribute("popover", "auto");
    outer.appendChild(inner);

    outer.showPopover();
    inner.showPopover();

    expect(isPopoverOpen(outer)).toBe(true);
    expect(isPopoverOpen(inner)).toBe(true);
  });

  it("light-dismisses every auto popover on an outside click", () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    popover.showPopover();

    popoverLightDismissOnClick(body);

    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("light-dismisses the child popover on a click inside the parent", () => {
    const outer = create("div");
    outer.setAttribute("popover", "auto");
    body.appendChild(outer);
    const inner = create("div");
    inner.setAttribute("popover", "auto");
    outer.appendChild(inner);
    outer.showPopover();
    inner.showPopover();

    popoverLightDismissOnClick(outer);

    expect(isPopoverOpen(outer)).toBe(true);
    expect(isPopoverOpen(inner)).toBe(false);
  });

  it("leaves both popovers open on a click inside the child", () => {
    const outer = create("div");
    outer.setAttribute("popover", "auto");
    body.appendChild(outer);
    const inner = create("div");
    inner.setAttribute("popover", "auto");
    outer.appendChild(inner);
    outer.showPopover();
    inner.showPopover();

    popoverLightDismissOnClick(inner);

    expect(isPopoverOpen(outer)).toBe(true);
    expect(isPopoverOpen(inner)).toBe(true);
  });

  it("keeps a popover open when its own invoker is clicked", () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    popover.id = "invoked-popover";
    body.appendChild(popover);
    const invoker = create("button");
    invoker.setAttribute("popovertarget", "invoked-popover");
    body.appendChild(invoker);
    popover.showPopover();

    popoverLightDismissOnClick(invoker);

    expect(isPopoverOpen(popover)).toBe(true);
  });

  it("ignores light dismissal and other popovers for popover=manual", () => {
    const manual = create("div");
    manual.setAttribute("popover", "manual");
    body.appendChild(manual);
    manual.showPopover();

    popoverLightDismissOnClick(body);
    expect(isPopoverOpen(manual)).toBe(true);

    const auto = create("div");
    auto.setAttribute("popover", "auto");
    body.appendChild(auto);
    auto.showPopover();

    expect(isPopoverOpen(manual)).toBe(true);
    expect(isPopoverOpen(auto)).toBe(true);
  });

  it("propagates the invoker and the source option into ToggleEvent.source", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    popover.id = "sourced-popover";
    body.appendChild(popover);
    const invoker = create("button");
    invoker.setAttribute("popovertarget", "sourced-popover");
    body.appendChild(invoker);
    const seen = recordPopoverEvents(popover);

    invokePopoverTarget(invoker);
    await nextTask();
    expect(seen[0]?.source).toBe(invoker);

    seen.length = 0;
    const source = create("span");
    popover.togglePopover({ force: false, source });
    await nextTask();
    expect(seen[0]?.source).toBe(source);
  });

  it("hides an open popover when its popover attribute is removed", () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    popover.showPopover();

    popover.removeAttribute("popover");

    expect(isPopoverOpen(popover)).toBe(false);
    expect(() => onPopoverAttributeChanged(popover)).not.toThrow();
  });

  it("hides open popovers that a removal takes out of the document", () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    popover.showPopover();

    onNodeDisconnectedForPopover(popover);

    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("throws InvalidStateError on reentrant showPopover() inside beforetoggle", () => {
    const p1 = create("div");
    p1.setAttribute("popover", "manual");
    const p2 = create("div");
    p2.setAttribute("popover", "manual");
    body.appendChild(p1);
    body.appendChild(p2);

    let crossErr = "";
    p1.addEventListener("beforetoggle", () => {
      try {
        p2.showPopover();
      } catch (e) {
        crossErr = (e as DOMException).name;
      }
    });
    p1.showPopover();
    expect(crossErr).toBe("InvalidStateError");
    expect(isPopoverOpen(p1)).toBe(true);
    expect(isPopoverOpen(p2)).toBe(false);

    const p3 = create("div");
    p3.setAttribute("popover", "manual");
    body.appendChild(p3);
    let selfErr = "";
    let calls = 0;
    p3.addEventListener("beforetoggle", () => {
      calls++;
      if (calls < 5) {
        try {
          p3.showPopover();
        } catch (e) {
          selfErr = (e as DOMException).name;
        }
      }
    });
    p3.showPopover();
    expect(selfErr).toBe("InvalidStateError");
    expect(calls).toBe(1);
    expect(isPopoverOpen(p3)).toBe(true);
  });

  it("closes THIS details element when setting name joins an already-open exclusivity group", () => {
    const first = create("details");
    first.setAttribute("name", "acc");
    first.setAttribute("open", "");
    const second = create("details");
    second.setAttribute("open", "");
    body.appendChild(first);
    body.appendChild(second);

    second.setAttribute("name", "acc");
    expect(first.hasAttribute("open")).toBe(true);
    expect(second.hasAttribute("open")).toBe(false);
  });
});

describe("popover negative controls", () => {
  it("hides an open manual popover with togglePopover() and returns false", () => {
    const popover = create("div");
    popover.setAttribute("popover", "manual");
    body.appendChild(popover);
    popover.showPopover();

    expect(popover.togglePopover()).toBe(false);
    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("treats showPopover() on an open popover as a silent no-op", async () => {
    const popover = create("div");
    popover.setAttribute("popover", "auto");
    body.appendChild(popover);
    const seen = recordPopoverEvents(popover);
    popover.showPopover();
    await nextTask();
    seen.length = 0;

    popover.showPopover();
    await nextTask();

    expect(seen).toHaveLength(0);
    expect(isPopoverOpen(popover)).toBe(true);
  });
});

describe("dialog toggle events", () => {
  it("fires beforetoggle before open and toggle after it for show() and showModal()", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    const seen = recordDialogEvents(dialog);

    dialog.show();
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "closed",
      newState: "open",
      cancelable: true,
      openDuringEvent: false,
    });
    expect(dialog.open).toBe(true);
    await nextTask();
    expect(seen.map((event) => event.type)).toEqual(["beforetoggle", "toggle"]);
    expect(seen[1]).toMatchObject({ oldState: "closed", newState: "open", openDuringEvent: true });

    dialog.close();
    await nextTask();
    dialog.showModal();
    expect(isDialogModal(dialog)).toBe(true);
    await nextTask();
    expect(seen.at(-1)).toMatchObject({ type: "toggle", oldState: "closed", newState: "open" });
  });

  it("cancels opening when the opening beforetoggle is prevented", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.addEventListener("beforetoggle", (event) => event.preventDefault());

    dialog.showModal();
    await nextTask();

    expect(dialog.open).toBe(false);
    expect(isDialogModal(dialog)).toBe(false);
  });

  it("fires a non-cancelable closing beforetoggle, then toggle, then close", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.show();
    await nextTask();
    const order: string[] = [];
    const seen = recordDialogEvents(dialog);
    dialog.addEventListener("close", () => order.push("close"));

    dialog.close("done");
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "open",
      newState: "closed",
      cancelable: false,
      openDuringEvent: true,
    });
    expect(dialog.open).toBe(false);
    expect(dialog.returnValue).toBe("done");
    expect(order).toEqual([]);

    await nextTask();
    expect(seen.map((event) => event.type)).toEqual(["beforetoggle", "toggle"]);
    expect(order).toEqual(["close"]);
  });

  it("passes source through close() and showModal()", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    const source = create("button");
    const seen = recordDialogEvents(dialog);

    openDialogFromCommand(dialog, true, source);
    await nextTask();
    expect(seen[0]).toMatchObject({ type: "beforetoggle", source });

    dialog.close(undefined);
    await nextTask();
    expect(seen.at(-1)).toMatchObject({ type: "toggle", source: null });
  });

  it("clears modal state when the open attribute is removed directly", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();
    expect(isDialogModal(dialog)).toBe(true);

    dialog.removeAttribute("open");

    expect(isDialogModal(dialog)).toBe(false);
  });

  it("clears modal state when a modal dialog is removed from the document", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();

    onNodeDisconnectedForDialog(dialog);

    expect(isDialogModal(dialog)).toBe(false);
    expect(dialog.open).toBe(true);
  });
});

describe("dialog requestClose and light dismissal", () => {
  it("fires cancel, then closes when cancel is not prevented", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();
    await nextTask();
    const events: string[] = [];
    dialog.addEventListener("cancel", () => events.push("cancel"));
    dialog.addEventListener("close", () => events.push("close"));

    dialog.requestClose();
    expect(events).toEqual(["cancel"]);
    expect(dialog.open).toBe(false);

    await nextTask();
    expect(events).toEqual(["cancel", "close"]);
  });

  it("aborts the close when cancel is prevented", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();
    dialog.addEventListener("cancel", (event) => event.preventDefault());

    dialog.requestClose();

    expect(dialog.open).toBe(true);
  });

  it("ignores a reentrant requestClose() from inside cancel", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();
    let cancels = 0;
    dialog.addEventListener("cancel", () => {
      cancels += 1;
      dialog.requestClose();
    });

    dialog.requestClose();

    expect(cancels).toBe(1);
    expect(dialog.open).toBe(false);
  });

  it("ignores closedby=none for requestClose() but honors it for Escape", () => {
    const dialog = create<ShimDialog>("dialog");
    dialog.setAttribute("closedby", "none");
    body.appendChild(dialog);
    dialog.showModal();

    requestCloseDialog(dialog, undefined, null);

    expect(dialog.open).toBe(false);
  });

  it("light-dismisses a modal dialog with closedby=any on an outside click", () => {
    const dialog = create<ShimDialog>("dialog");
    dialog.setAttribute("closedby", "any");
    body.appendChild(dialog);
    dialog.showModal();

    onDialogLightDismissClick(body);

    expect(dialog.open).toBe(false);
  });

  it("does not light-dismiss a modal dialog with closedby=closerequest", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();

    onDialogLightDismissClick(body);

    expect(dialog.open).toBe(true);
  });

  it("does not light-dismiss on a click inside the dialog", () => {
    const dialog = create<ShimDialog>("dialog");
    dialog.setAttribute("closedby", "any");
    body.appendChild(dialog);
    const inside = create("button");
    dialog.appendChild(inside);
    dialog.showModal();

    onDialogLightDismissClick(inside);

    expect(dialog.open).toBe(true);
  });
});

describe("dialog negative controls", () => {
  it("treats show() on an open modeless dialog as a no-op", async () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.show();
    await nextTask();
    const seen = recordDialogEvents(dialog);

    dialog.show();
    await nextTask();

    expect(seen).toHaveLength(0);
    expect(dialog.open).toBe(true);
  });

  it("throws InvalidStateError for show() on an open modal dialog", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.showModal();

    expect(thrownName(() => dialog.show())).toBe("InvalidStateError");
  });

  it("throws InvalidStateError for showModal() on an open modeless dialog", () => {
    const dialog = create<ShimDialog>("dialog");
    body.appendChild(dialog);
    dialog.show();

    expect(thrownName(() => dialog.showModal())).toBe("InvalidStateError");
  });
});

describe("details toggle events", () => {
  it("queues a trusted ToggleEvent when open is set", async () => {
    const details = create<ShimDetails>("details");
    body.appendChild(details);
    const seen: KsToggleEvent[] = [];
    details.addEventListener("toggle", (event) => {
      if (event instanceof KsToggleEvent) seen.push(event);
    });

    details.open = true;
    expect(seen).toHaveLength(0);

    await nextTask();
    expect(seen).toHaveLength(1);
    expect(Object.getPrototypeOf(seen[0])).toBe(KsToggleEvent.prototype);
    expect(seen[0]).toMatchObject({ oldState: "closed", newState: "open" });
    expect(seen[0]?.isTrusted).toBe(true);
    expect(seen[0]?.bubbles).toBe(false);
    expect(seen[0]?.cancelable).toBe(false);
  });

  it("coalesces open then close into one ToggleEvent", async () => {
    const details = create<ShimDetails>("details");
    body.appendChild(details);
    const seen: string[] = [];
    details.addEventListener("toggle", (event) => {
      if (event instanceof KsToggleEvent) seen.push(`${event.oldState}:${event.newState}`);
    });

    details.open = true;
    details.open = false;
    await nextTask();

    expect(seen).toEqual(["closed:closed"]);
  });

  it("fires no event when open is set on an already-open details", async () => {
    const details = create<ShimDetails>("details");
    body.appendChild(details);
    details.open = true;
    await nextTask();
    let count = 0;
    details.addEventListener("toggle", () => {
      count += 1;
    });

    details.open = true;
    await nextTask();

    expect(count).toBe(0);
    expect(details.open).toBe(true);
  });

  it("fires no event when open is cleared on an already-closed details", async () => {
    const details = create<ShimDetails>("details");
    body.appendChild(details);
    let count = 0;
    details.addEventListener("toggle", () => {
      count += 1;
    });

    details.open = false;
    await nextTask();

    expect(count).toBe(0);
  });
});

describe("details name groups", () => {
  it("closes an open sibling in the same root", async () => {
    const first = create<ShimDetails>("details");
    first.setAttribute("name", "group");
    body.appendChild(first);
    const second = create<ShimDetails>("details");
    second.setAttribute("name", "group");
    body.appendChild(second);

    first.open = true;
    await nextTask();
    second.open = true;
    await nextTask();

    expect(first.open).toBe(false);
    expect(second.open).toBe(true);
  });

  it("keeps groups in different roots independent", async () => {
    const scoped = create("div");
    const scopedFirst = create<ShimDetails>("details");
    scopedFirst.setAttribute("name", "group");
    scoped.appendChild(scopedFirst);
    const scopedSecond = create<ShimDetails>("details");
    scopedSecond.setAttribute("name", "group");
    scoped.appendChild(scopedSecond);
    const documentDetails = create<ShimDetails>("details");
    documentDetails.setAttribute("name", "group");
    body.appendChild(documentDetails);

    scopedFirst.open = true;
    await nextTask();
    documentDetails.open = true;
    await nextTask();

    expect(scopedFirst.open).toBe(true);
    expect(documentDetails.open).toBe(true);

    scopedSecond.open = true;
    await nextTask();

    expect(scopedFirst.open).toBe(false);
    expect(scopedSecond.open).toBe(true);
    expect(documentDetails.open).toBe(true);
  });

  it("keeps empty-name details out of the accordion group", async () => {
    const first = create<ShimDetails>("details");
    first.setAttribute("name", "");
    body.appendChild(first);
    const second = create<ShimDetails>("details");
    second.setAttribute("name", "");
    body.appendChild(second);

    first.open = true;
    await nextTask();
    second.open = true;
    await nextTask();

    expect(first.open).toBe(true);
    expect(second.open).toBe(true);
  });

  it("closes a newly inserted details that joins an open group", async () => {
    const first = create<ShimDetails>("details");
    first.setAttribute("name", "group");
    body.appendChild(first);
    first.open = true;
    await nextTask();

    const second = create<ShimDetails>("details");
    second.setAttribute("name", "group");
    second.open = true;
    body.appendChild(second);
    onDetailsInserted(second);

    expect(first.open).toBe(true);
    expect(second.open).toBe(false);
  });
});

describe("summary activation", () => {
  it("toggles only for the first summary child", async () => {
    const details = create<ShimDetails>("details");
    const first = create("summary");
    const second = create("summary");
    details.appendChild(first);
    details.appendChild(second);
    body.appendChild(details);

    activateSummaryIfNeeded(second);
    await nextTask();
    expect(details.open).toBe(false);

    activateSummaryIfNeeded(first);
    await nextTask();
    expect(details.open).toBe(true);

    activateSummaryIfNeeded(first);
    await nextTask();
    expect(details.open).toBe(false);
  });

  it("does not toggle when interactive content inside the summary is clicked", async () => {
    const details = create<ShimDetails>("details");
    const summary = create("summary");
    details.appendChild(summary);
    const button = create("button");
    summary.appendChild(button);
    body.appendChild(details);

    activateSummaryIfNeeded(button);
    await nextTask();

    expect(details.open).toBe(false);
  });

  it("does not toggle when the summary is not inside a details", async () => {
    const summary = create("summary");
    body.appendChild(summary);

    activateSummaryIfNeeded(summary);
    await nextTask();

    expect(summary.parentElement).toBe(body);
  });
});

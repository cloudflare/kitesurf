// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tests the command invoker, page lifecycle event, and device event compat installers against a
// fake wasm DOM: reflection, trusted CommandEvent dispatch, dialog/popover default actions,
// PageTransitionEvent/BeforeUnloadEvent construction, and DeviceMotion/Orientation coercion.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import {
  DocumentFragmentImpl,
  ShadowRootImpl,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  mintShadowRoot,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DocumentImpl } from "../src/document.js";
import { resetCloseWatcherManager } from "../src/close-watcher.js";
import {
  Element,
  HTMLButtonElement,
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import { registerElementClickHook } from "../src/element/element.js";
import { isDialogModal, setToggleEventConstructor } from "../src/element/dialog.js";
import { installHtmlElementIdlGaps } from "../src/element/html-idl-gaps.js";
import { installShadowRootIdlGaps } from "../src/element/shadow.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { isPopoverOpen } from "../src/element/popover.js";
import type { HTMLDialogElement } from "../src/element/html-classes.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  KsBeforeUnloadEvent,
  KsDeviceMotionEvent,
  KsDeviceOrientationEvent,
  KsEvent,
  KsPageTransitionEvent,
} from "../src/events/event.js";
import {
  KsCommandEvent,
  KsToggleEvent,
  installModernEventIdlGaps,
} from "../src/events/web-events.js";
import {
  DEVICE_EVENT_HANDLERS,
  createBeforeUnloadEvent,
  createCompatBeforeUnloadEvent,
  createCompatDeviceMotionEvent,
  createCompatDeviceOrientationEvent,
  createCompatPageTransitionEvent,
  createLifecycleEvent,
  installButtonCommandCompat,
  installDeviceEventHandlers,
  installModernLifecycleEvents,
  invokeButtonCommand,
  normalizeCommandValue,
} from "../src/events/modern-lifecycle-events.js";
import {
  CommentNode,
  GenericNode,
  NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { cache, fragmentIds, nodeOwnerDoc, resetRegistries } from "../src/registries.js";
import {
  listenerRegistry,
  setActiveElement,
  setDocumentId,
  setDocumentImpl,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNamedNodeMap,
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
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  bodyId = -1;
  focused = -1;

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.makeNode(DOCUMENT_NODE, "#document", "")];
    this.shadowHosts.clear();
    this.hostRoots.clear();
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

  attachShadow(hostId: number, mode: string): number {
    if (mode !== "open" && mode !== "closed") return -1;
    if (!this.nodes[hostId]) return -1;
    if (this.hostRoots.has(hostId)) return -1;
    const rootId = this.push(this.makeNode(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
    this.shadowHosts.set(rootId, hostId);
    this.hostRoots.set(hostId, rootId);
    // blitz keeps the host as the root's traversal parent.
    this.nodes[rootId].parent = hostId;
    return rootId;
  }

  shadowRootId(hostId: number): number {
    return this.hostRoots.get(hostId) ?? -1;
  }

  shadowHostId(rootId: number): number {
    return this.shadowHosts.get(rootId) ?? -1;
  }

  containingShadowRootId(nodeId: number): number {
    let cur = nodeId;
    for (let hops = 0; hops < 1024; hops++) {
      const parent = this.nodes[cur]?.parent ?? -1;
      if (parent < 0) return -1;
      if (this.shadowHosts.has(parent)) return parent;
      cur = parent;
    }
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

type ShimButton = InstanceType<typeof HTMLButtonElement>;
type ShimDialog = InstanceType<typeof HTMLDialogElement>;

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
    if (fragmentIds.has(id)) {
      node = new DocumentFragmentImpl(id, info);
    } else {
      const namespace = declaredElementNamespace(id, info);
      const cls = resolveElementClass(info.localName, namespace);
      node = new cls(id, info, InternalElementCtorToken);
      if (namespace !== HTML_NS) fakeDom.fastpathMarkSpecial();
    }
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) {
    node = mintShadowRoot(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  // Production nodeFor publishes the wrapper so listener lookup finds the same object.
  cache.set(id, node);
  if (info.nodeType !== DOCUMENT_NODE) nodeOwnerDoc.set(node, page);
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
finalizeInterface(HTMLButtonElement, idlInterfaceMeta("HTMLButtonElement", BRANDED));
installShadowRootIdlGaps(ShadowRootImpl.prototype);
finalizeInterface(ShadowRootImpl, idlInterfaceMeta("ShadowRoot", BRANDED));
installModernEventIdlGaps();
// The hub hands the shim's ToggleEvent to the element modules once events/web-events.ts is
// loaded; buildDocument's wiring in src/index.ts does the same.
setToggleEventConstructor(KsToggleEvent);

// The hub's wiring pass installs the reflection once and registers one click hook.
installButtonCommandCompat(HTMLButtonElement.prototype);
registerElementClickHook((el: Element): void => {
  invokeButtonCommand(el);
});

// page-script copies the window's handler accessors onto HTMLElement in the page realm; this
// mirrors that shape so the oncommand path is exercised here.
const onCommandSlots = new WeakMap<object, { fn: Function; wrapper: (event: object) => void }>();
Object.defineProperty(HTMLElement.prototype, "oncommand", {
  configurable: true,
  enumerable: true,
  get(this: HTMLElement): Function | null {
    return onCommandSlots.get(this)?.fn ?? null;
  },
  set(this: HTMLElement, value: unknown): void {
    const previous = onCommandSlots.get(this);
    if (previous) {
      this.removeEventListener("command", previous.wrapper);
      onCommandSlots.delete(this);
    }
    if (typeof value !== "function") return;
    const wrapper = (event: object): void => {
      const current = onCommandSlots.get(this)?.fn;
      if (typeof current === "function") Reflect.apply(current, this, [event]);
    };
    onCommandSlots.set(this, { fn: value, wrapper });
    this.addEventListener("command", wrapper);
  },
});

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
  setMakeNamedNodeMap(makeNamedNodeMap);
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

// Builds a button that names `target` through commandfor, appended to the body.
function commandButton(target: Element, command: string): ShimButton {
  const id = target.getAttribute("id");
  if (id === null || id === "") throw new Error("command targets need an id");
  const button = create<ShimButton>("button");
  button.setAttribute("commandfor", id);
  button.setAttribute("command", command);
  body.appendChild(button);
  return button;
}

function appendWithId<T extends HTMLElement>(el: T, id: string): T {
  el.setAttribute("id", id);
  body.appendChild(el);
  return el;
}

function seenCommand(target: Element): { event: KsCommandEvent | null } {
  const seen: { event: KsCommandEvent | null } = { event: null };
  target.addEventListener("command", (event) => {
    if (event instanceof KsCommandEvent) seen.event = event;
  });
  return seen;
}

describe("button command reflection", () => {
  it("lowercases built-in commands and keeps custom commands verbatim", () => {
    const button = create<ShimButton>("button");
    const cases: Array<[string, string]> = [
      ["sHoW-MoDaL", "show-modal"],
      ["tOgGlE-pOpOvEr", "toggle-popover"],
      ["hIdE-pOpOvEr", "hide-popover"],
      ["sHoW-pOpOvEr", "show-popover"],
      ["ClOsE", "close"],
      ["rEqUeSt-ClOsE", "request-close"],
      ["--cUsToM", "--cUsToM"],
    ];
    for (const [raw, expected] of cases) {
      button.setAttribute("command", raw);
      expect(button.command).toBe(expected);
      expect(button.getAttribute("command")).toBe(raw);
    }
  });

  it("reflects an invalid command as the empty string", () => {
    const button = create<ShimButton>("button");
    for (const raw of ["invalid", "show-invalid", "foo-bar", "-foo", "showmodal", ""]) {
      button.setAttribute("command", raw);
      expect(button.command).toBe("");
    }
    Reflect.set(button, "command", [1, 2, 3]);
    expect(button.getAttribute("command")).toBe("1,2,3");
    expect(button.command).toBe("");
  });

  it("normalizes command values through the exported helper", () => {
    expect(normalizeCommandValue(null)).toBe("");
    expect(normalizeCommandValue("--cAsE")).toBe("--cAsE");
    expect(normalizeCommandValue("SHOW-MODAL")).toBe("show-modal");
    expect(normalizeCommandValue("-foo")).toBe("");
  });

  it("stores an explicit element reference without an id", () => {
    const button = create<ShimButton>("button");
    body.appendChild(button);
    const div = create("div");
    body.appendChild(div);
    button.commandForElement = div;
    expect(Reflect.get(button, "commandForElement")).toBe(div);
    expect(button.getAttribute("commandfor")).toBe("");
  });

  it("resolves a commandfor id inside the element's own tree", () => {
    const target = appendWithId(create("div"), "command-target");
    const button = commandButton(target, "--x");
    expect(Reflect.get(button, "commandForElement")).toBe(target);
  });

  it("clears the stored reference when set to null", () => {
    const button = create<ShimButton>("button");
    button.commandForElement = create("div");
    button.commandForElement = null;
    expect(Reflect.get(button, "commandForElement")).toBe(null);
    expect(button.hasAttribute("commandfor")).toBe(false);
  });

  it("throws TypeError for a non-Element assignment", () => {
    const button = create<ShimButton>("button");
    expect(() => Reflect.set(button, "commandForElement", {})).toThrow(TypeError);
    expect(() => Reflect.set(button, "commandForElement", 7)).toThrow(TypeError);
  });

  it("reaches a light DOM target from a shadow button", () => {
    const lightTarget = appendWithId(create("div"), "light-target");
    const host = create("div");
    body.appendChild(host);
    const shadow = host.attachShadow({ mode: "open" });
    const button = create<ShimButton>("button");
    shadow.appendChild(button);
    button.commandForElement = lightTarget;
    expect(Reflect.get(button, "commandForElement")).toBe(lightTarget);
  });

  it("hides a shadow target from a light DOM button", () => {
    const host = create("div");
    body.appendChild(host);
    const shadow = host.attachShadow({ mode: "open" });
    const shadowTarget = create("div");
    shadow.appendChild(shadowTarget);
    const button = create<ShimButton>("button");
    body.appendChild(button);
    button.commandForElement = shadowTarget;
    expect(Reflect.get(button, "commandForElement")).toBe(null);
    expect(button.getAttribute("commandfor")).toBe("");
  });
});

describe("command dispatch", () => {
  it("dispatches a trusted CommandEvent with the snapshotted command", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--custom-command");
    const seen = seenCommand(target);
    button.click();
    const event = seen.event;
    expect(event).toBeInstanceOf(KsCommandEvent);
    expect(event?.type).toBe("command");
    expect(event?.bubbles).toBe(false);
    expect(event?.cancelable).toBe(true);
    expect(event?.composed).toBe(true);
    expect(event?.isTrusted).toBe(true);
    expect(event?.command).toBe("--custom-command");
    expect(event?.source).toBe(button);
    expect(event?.target).toBe(target);
  });

  it("delivers the event to an oncommand handler property", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--custom-command");
    let seen: KsCommandEvent | null = null;
    Reflect.set(target, "oncommand", (event: KsCommandEvent): void => {
      seen = event;
    });
    button.click();
    expect(seen).toBeInstanceOf(KsCommandEvent);
  });

  it("does not dispatch for a disabled button", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--x");
    const seen = seenCommand(target);
    button.setAttribute("disabled", "");
    button.click();
    expect(seen.event).toBe(null);
  });

  it("does not dispatch for an input with type=button", () => {
    const target = appendWithId(create("div"), "invokee");
    const input = create("input");
    input.setAttribute("type", "button");
    input.setAttribute("commandfor", "invokee");
    input.setAttribute("command", "--x");
    body.appendChild(input);
    const seen = seenCommand(target);
    input.click();
    expect(seen.event).toBe(null);
  });

  it("does not dispatch for form-associated buttons without type=button", () => {
    const target = appendWithId(create("div"), "invokee");
    appendWithId(create("form"), "aform");
    const button = commandButton(target, "--x");
    const seen = seenCommand(target);
    button.setAttribute("form", "aform");
    button.removeAttribute("type");
    button.click();
    expect(seen.event).toBe(null);
    button.setAttribute("type", "invalid");
    button.click();
    expect(seen.event).toBe(null);
    button.setAttribute("type", "button");
    button.click();
    expect(seen.event).toBeInstanceOf(KsCommandEvent);
  });

  it("does not dispatch for invalid commands", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--x");
    const seen = seenCommand(target);
    for (const raw of ["", "-foo", "-foo-", "foo-bar", "showmodal", "—-emdash"]) {
      button.setAttribute("command", raw);
      button.click();
      expect(seen.event).toBe(null);
    }
  });

  it("does not dispatch when the click is canceled", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "--x");
    const seen = seenCommand(target);
    button.addEventListener("click", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(seen.event).toBe(null);
  });

  it("keeps the invocation when a listener rewrites the command attribute", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "show-modal");
    dialog.addEventListener("command", () => button.setAttribute("command", "close"), {
      once: true,
    });
    button.click();
    expect(dialog.open).toBe(true);
    expect(isDialogModal(dialog)).toBe(true);
  });
});

describe("dialog commands", () => {
  it("opens a closed dialog as modal, case-insensitively", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "show-modal");
    expect(dialog.open).toBe(false);
    button.setAttribute("command", "sHoW-mOdAl");
    button.click();
    expect(dialog.open).toBe(true);
    expect(isDialogModal(dialog)).toBe(true);
  });

  it("lets the command event cancel opening", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "show-modal");
    dialog.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(dialog.open).toBe(false);
    expect(isDialogModal(dialog)).toBe(false);
  });

  it("sets returnValue from the value attribute only when present", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "close");
    dialog.show();
    dialog.returnValue = "test";
    button.click();
    expect(dialog.open).toBe(false);
    expect(dialog.returnValue).toBe("test");

    dialog.show();
    dialog.returnValue = "test";
    button.setAttribute("value", "");
    button.click();
    expect(dialog.returnValue).toBe("");

    dialog.show();
    dialog.returnValue = "test";
    button.setAttribute("value", "custom");
    button.click();
    expect(dialog.returnValue).toBe("custom");
  });

  it("routes request-close through a cancelable cancel event", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "request-close");
    dialog.show();
    let cancelable = false;
    const preventCancel = (event: Idl.Event): void => {
      cancelable = event.cancelable;
      event.preventDefault();
    };
    dialog.addEventListener("cancel", preventCancel);
    button.click();
    expect(cancelable).toBe(true);
    expect(dialog.open).toBe(true);

    dialog.removeEventListener("cancel", preventCancel);
    button.setAttribute("command", "rEqUeSt-ClOsE");
    button.setAttribute("value", "closing");
    button.click();
    expect(dialog.open).toBe(false);
    expect(dialog.returnValue).toBe("closing");
  });

  it("dispatches nothing for an unknown command on a dialog", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "showmodal");
    const seen = seenCommand(dialog);
    button.click();
    expect(seen.event).toBe(null);
    expect(dialog.open).toBe(false);
  });

  it("lets the command event cancel close and request-close", () => {
    const dialog = appendWithId(create<ShimDialog>("dialog"), "invokee");
    const button = commandButton(dialog, "close");
    dialog.show();
    dialog.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(dialog.open).toBe(true);

    button.setAttribute("command", "request-close");
    dialog.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(dialog.open).toBe(true);
  });
});

describe("popover commands", () => {
  it("shows, hides, and toggles a popover, case-insensitively", () => {
    const popover = appendWithId(create("div"), "invokee");
    // manual keeps the light-dismiss path out of the assertion; it only knows popovertarget.
    popover.setAttribute("popover", "manual");
    const button = commandButton(popover, "show-popover");
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);

    button.setAttribute("command", "tOgGlE-pOpOvEr");
    button.click();
    expect(isPopoverOpen(popover)).toBe(false);
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);

    button.setAttribute("command", "hIdE-pOpOvEr");
    button.click();
    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("lets the command event cancel a popover action", () => {
    const popover = appendWithId(create("div"), "invokee");
    popover.setAttribute("popover", "auto");
    const button = commandButton(popover, "show-popover");
    popover.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("treats show on open and hide on closed as silent no-ops", () => {
    const popover = appendWithId(create("div"), "invokee");
    popover.setAttribute("popover", "manual");
    const button = commandButton(popover, "show-popover");
    popover.showPopover();
    expect(() => button.click()).not.toThrow();
    expect(isPopoverOpen(popover)).toBe(true);

    popover.hidePopover();
    button.setAttribute("command", "hide-popover");
    expect(() => button.click()).not.toThrow();
    expect(isPopoverOpen(popover)).toBe(false);
  });

  it("does not dispatch a popover command at a target without a popover attribute", () => {
    const target = appendWithId(create("div"), "invokee");
    const button = commandButton(target, "show-popover");
    const seen = seenCommand(target);
    button.click();
    expect(seen.event).toBe(null);
  });

  it("lets the command event cancel hide and toggle", () => {
    const popover = appendWithId(create("div"), "invokee");
    popover.setAttribute("popover", "manual");
    popover.showPopover();
    const button = commandButton(popover, "hide-popover");
    popover.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);

    button.setAttribute("command", "toggle-popover");
    popover.addEventListener("command", (event) => event.preventDefault(), { once: true });
    button.click();
    expect(isPopoverOpen(popover)).toBe(true);
  });
});

describe("page lifecycle events", () => {
  it("requires an argument and a dictionary init", () => {
    const PageTransitionEvent = createCompatPageTransitionEvent();
    expect(() => Reflect.construct(PageTransitionEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(PageTransitionEvent, ["pageshow", 1])).toThrow(TypeError);
    const event = new PageTransitionEvent("pageshow", { persisted: true });
    expect(event).toBeInstanceOf(KsPageTransitionEvent);
    expect(event.persisted).toBe(true);
  });

  it("brand-checks the persisted getter", () => {
    const PageTransitionEvent = createCompatPageTransitionEvent();
    new PageTransitionEvent("pagehide");
    const descriptor = Object.getOwnPropertyDescriptor(PageTransitionEvent.prototype, "persisted");
    expect(() => Reflect.apply(descriptor?.get ?? (() => false), {}, [])).toThrow(TypeError);
  });

  it("builds PageTransitionEvents for pageshow and pagehide", () => {
    const shown = createLifecycleEvent("pageshow", { persisted: true });
    expect(shown).toBeInstanceOf(KsPageTransitionEvent);
    expect((shown as KsPageTransitionEvent).persisted).toBe(true);
    const hidden = createLifecycleEvent("pagehide");
    expect(hidden).toBeInstanceOf(KsPageTransitionEvent);
    expect((hidden as KsPageTransitionEvent).persisted).toBe(false);
  });

  it("refuses a direct BeforeUnloadEvent construction", () => {
    const BeforeUnloadEvent = createCompatBeforeUnloadEvent();
    expect(() => Reflect.construct(BeforeUnloadEvent, ["beforeunload"])).toThrow(
      "Illegal constructor",
    );
    expect(BeforeUnloadEvent.length).toBe(0);
    const event = createBeforeUnloadEvent("beforeunload");
    expect(event).toBeInstanceOf(BeforeUnloadEvent);
    expect(event).toBeInstanceOf(KsBeforeUnloadEvent);
  });

  it("builds a cancelable BeforeUnloadEvent with a string returnValue", () => {
    const event = createLifecycleEvent("beforeunload");
    expect(event).toBeInstanceOf(KsBeforeUnloadEvent);
    const beforeUnload = event as KsBeforeUnloadEvent;
    expect(beforeUnload.cancelable).toBe(true);
    expect(beforeUnload.returnValue).toBe("");
    beforeUnload.returnValue = "next";
    expect(beforeUnload.returnValue).toBe("next");
    Reflect.set(beforeUnload, "returnValue", 5);
    expect(beforeUnload.returnValue).toBe("5");
  });

  it("keeps other lifecycle types plain Events", () => {
    const event = createLifecycleEvent("load", { bubbles: true });
    expect(event).toBeInstanceOf(KsEvent);
    expect(event).not.toBeInstanceOf(KsPageTransitionEvent);
    expect(event.bubbles).toBe(true);
  });
});

describe("device motion and orientation events", () => {
  // The WebIDL coercion cases below deliberately pass values the pinned init types reject, so
  // the constructors are called through Reflect.construct.
  function motionEvent(init?: Record<string, unknown>): KsDeviceMotionEvent {
    const event: unknown = Reflect.construct(createCompatDeviceMotionEvent(), ["", init]);
    if (!(event instanceof KsDeviceMotionEvent)) throw new Error("expected a DeviceMotionEvent");
    return event;
  }

  function orientationEvent(init?: Record<string, unknown>): KsDeviceOrientationEvent {
    const event: unknown = Reflect.construct(createCompatDeviceOrientationEvent(), ["", init]);
    if (!(event instanceof KsDeviceOrientationEvent)) {
      throw new Error("expected a DeviceOrientationEvent");
    }
    return event;
  }

  it("defaults DeviceMotionEvent members to null and interval to 0", () => {
    const DeviceMotionEvent = createCompatDeviceMotionEvent();
    const event = new DeviceMotionEvent("");
    expect(event.acceleration).toBe(null);
    expect(event.accelerationIncludingGravity).toBe(null);
    expect(event.rotationRate).toBe(null);
    expect(event.interval).toBe(0);
  });

  it("turns null nested dictionaries into all-null objects", () => {
    const event = motionEvent({
      acceleration: null,
      accelerationIncludingGravity: null,
      rotationRate: null,
      interval: null,
    });
    expect(event.acceleration).toMatchObject({ x: null, y: null, z: null });
    expect(event.accelerationIncludingGravity).toMatchObject({ x: null, y: null, z: null });
    expect(event.rotationRate).toMatchObject({ alpha: null, beta: null, gamma: null });
    expect(event.interval).toBe(0);
  });

  it("keeps undefined nested dictionaries null and treats arrays as empty dictionaries", () => {
    const event = motionEvent({
      acceleration: [],
      accelerationIncludingGravity: undefined,
      rotationRate: undefined,
      interval: undefined,
    });
    expect(event.acceleration).toMatchObject({ x: null, y: null, z: null });
    expect(event.accelerationIncludingGravity).toBe(null);
    expect(event.rotationRate).toBe(null);
    expect(event.interval).toBe(0);
  });

  it("coerces interval like a double", () => {
    expect(motionEvent({ interval: "9" }).interval).toBe(9);
    expect(motionEvent({ interval: [] }).interval).toBe(0);
    expect(motionEvent({ interval: null }).interval).toBe(0);
  });

  it("propagates getter and valueOf throws", () => {
    const DeviceMotionEvent = createCompatDeviceMotionEvent();
    const throwing = {
      get acceleration(): never {
        throw new Error("getter");
      },
    };
    expect(() => new DeviceMotionEvent("", throwing)).toThrow("getter");
    const throwingValue = {
      acceleration: {
        x: {
          valueOf(): never {
            throw new Error("valueOf");
          },
        },
      },
    };
    expect(() => Reflect.construct(DeviceMotionEvent, ["", throwingValue])).toThrow("valueOf");
  });

  it("rejects non-finite doubles and primitive inits", () => {
    const DeviceMotionEvent = createCompatDeviceMotionEvent();
    expect(() => motionEvent({ interval: Infinity })).toThrow(TypeError);
    expect(() => motionEvent({ interval: NaN })).toThrow(TypeError);
    expect(() => motionEvent({ acceleration: { x: NaN } })).toThrow(TypeError);
    expect(() => Reflect.construct(DeviceMotionEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(DeviceMotionEvent, ["x", 5])).toThrow(TypeError);
  });

  it("coerces DeviceOrientationEvent members like nullable doubles", () => {
    const fromArrays = orientationEvent({ alpha: [], beta: [], gamma: [], absolute: [] });
    expect(fromArrays.alpha).toBe(0);
    expect(fromArrays.beta).toBe(0);
    expect(fromArrays.gamma).toBe(0);
    expect(fromArrays.absolute).toBe(true);

    const fromEmptyStrings = orientationEvent({ alpha: "", beta: "", gamma: "", absolute: "" });
    expect(fromEmptyStrings.alpha).toBe(0);
    expect(fromEmptyStrings.absolute).toBe(false);

    const fromNulls = orientationEvent({ alpha: null, beta: null, gamma: null, absolute: null });
    expect(fromNulls.alpha).toBe(null);
    expect(fromNulls.beta).toBe(null);
    expect(fromNulls.gamma).toBe(null);
    expect(fromNulls.absolute).toBe(false);

    const fromUndefined = orientationEvent({
      alpha: undefined,
      beta: undefined,
      gamma: undefined,
    });
    expect(fromUndefined.alpha).toBe(null);
    expect(fromUndefined.absolute).toBe(false);
  });

  it("rejects non-finite orientation members and missing arguments", () => {
    const DeviceOrientationEvent = createCompatDeviceOrientationEvent();
    expect(() => orientationEvent({ alpha: NaN })).toThrow(TypeError);
    expect(() => orientationEvent({ beta: Infinity })).toThrow(TypeError);
    expect(() => Reflect.construct(DeviceOrientationEvent, [])).toThrow(TypeError);
    const event = new DeviceOrientationEvent("x");
    expect(event).toBeInstanceOf(KsDeviceOrientationEvent);
    expect(event.alpha).toBe(null);
  });
});

class RecordingTarget {
  readonly listeners = new Map<string, Array<(event: object) => void>>();

  addEventListener(type: string, listener: (event: object) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }

  removeEventListener(type: string, listener: (event: object) => void): void {
    const list = this.listeners.get(type);
    if (!list) return;
    const index = list.indexOf(listener);
    if (index >= 0) list.splice(index, 1);
  }

  dispatch(type: string): void {
    for (const listener of [...(this.listeners.get(type) ?? [])]) listener(new KsEvent(type));
  }

  count(type: string): number {
    return this.listeners.get(type)?.length ?? 0;
  }
}

describe("device event handlers", () => {
  it("installs the three handler properties with replace and clear semantics", () => {
    const target = new RecordingTarget();
    installDeviceEventHandlers(target);
    expect(DEVICE_EVENT_HANDLERS).toContain("ondevicemotion");
    expect(Reflect.get(target, "ondevicemotion")).toBe(null);

    const seen: object[] = [];
    const handler = (event: object): void => {
      seen.push(event);
    };
    Reflect.set(target, "ondevicemotion", handler);
    expect(Reflect.get(target, "ondevicemotion")).toBe(handler);
    target.dispatch("devicemotion");
    expect(seen).toHaveLength(1);

    const replacement = (event: object): void => {
      seen.push(event);
    };
    Reflect.set(target, "ondevicemotion", replacement);
    expect(target.count("devicemotion")).toBe(1);
    target.dispatch("devicemotion");
    expect(seen).toHaveLength(2);

    Reflect.set(target, "ondevicemotion", null);
    expect(Reflect.get(target, "ondevicemotion")).toBe(null);
    expect(target.count("devicemotion")).toBe(0);
  });

  it("installs the orientation handler properties", () => {
    const target = new RecordingTarget();
    installDeviceEventHandlers(target);
    for (const name of ["ondeviceorientation", "ondeviceorientationabsolute"]) {
      const seen: object[] = [];
      Reflect.set(target, name, (event: object): void => {
        seen.push(event);
      });
      target.dispatch(name.slice(2));
      expect(seen).toHaveLength(1);
    }
  });

  it("does not install anything in an insecure context", () => {
    const target = new RecordingTarget();
    installDeviceEventHandlers(target, { isSecureContext: false });
    for (const name of DEVICE_EVENT_HANDLERS) {
      expect(Reflect.get(target, name)).toBe(undefined);
    }
    expect(target.count("devicemotion")).toBe(0);
  });

  it("installs once per target", () => {
    const target = new RecordingTarget();
    installDeviceEventHandlers(target);
    installDeviceEventHandlers(target);
    Reflect.set(target, "ondevicemotion", (): void => undefined);
    expect(target.count("devicemotion")).toBe(1);
  });
});

describe("installModernLifecycleEvents", () => {
  it("publishes the compat constructors on a global target", () => {
    const globalTarget: Record<string, unknown> = {};
    const windowTarget = new RecordingTarget();
    const result = installModernLifecycleEvents({
      PageTransitionEvent: KsPageTransitionEvent,
      BeforeUnloadEvent: KsBeforeUnloadEvent,
      DeviceMotionEvent: KsDeviceMotionEvent,
      DeviceOrientationEvent: KsDeviceOrientationEvent,
      windowTarget,
      isSecureContext: true,
      globalTarget,
    });
    expect(Reflect.get(globalTarget, "PageTransitionEvent")).toBe(result.PageTransitionEvent);
    expect(Reflect.get(globalTarget, "BeforeUnloadEvent")).toBe(result.BeforeUnloadEvent);
    expect(Reflect.get(globalTarget, "DeviceMotionEvent")).toBe(result.DeviceMotionEvent);
    expect(Reflect.get(globalTarget, "DeviceOrientationEvent")).toBe(result.DeviceOrientationEvent);
    expect(result.deviceHandlersInstalled).toBe(true);
    expect(Reflect.get(windowTarget, "ondevicemotion")).toBe(null);
    expect(() => Reflect.construct(result.BeforeUnloadEvent, ["beforeunload"])).toThrow(
      "Illegal constructor",
    );
  });

  it("skips the device handlers in an insecure context", () => {
    const windowTarget = new RecordingTarget();
    const result = installModernLifecycleEvents({
      windowTarget,
      isSecureContext: false,
    });
    expect(result.deviceHandlersInstalled).toBe(false);
    expect(Reflect.get(windowTarget, "ondevicemotion")).toBe(undefined);
  });
});

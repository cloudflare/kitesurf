// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { DOCUMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  makeChildrenCollection,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { resetCloseWatcherManager } from "../src/close-watcher.js";
import {
  Element,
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
import type { HTMLDetailsElement, HTMLDialogElement } from "../src/element/html-classes.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  invokePopoverTarget,
  isPopoverOpen,
  onNodeDisconnectedForPopover,
  onPopoverAttributeChanged,
  popoverLightDismissOnClick,
} from "../src/element/popover.js";
import { KsToggleEvent } from "../src/events/event.js";
import { NodeBase, type WrapperInfo } from "../src/node-base.js";
import { cache, resetRegistries } from "../src/registries.js";
import {
  listenerRegistry,
  setActiveElement,
  setDocumentId,
  setDocumentImpl,
  setMakeChildrenCollection,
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

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.makeNode(DOCUMENT_NODE, "#document", "")];
  }

  private makeNode(nodeType: number, nodeName: string, localName: string): FakeNode {
    return {
      nodeType,
      nodeName,
      localName,
      nodeValue: "",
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
    const index = siblings?.indexOf(id) ?? -1;
    if (index >= 0) siblings?.splice(index, 1);
    node.parent = -1;
  }

  documentNodeId(): number {
    return 0;
  }

  nodeInfo(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }

  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodeInfo(id);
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
      const at = this.nodes[i].attributes.indexOf("id");
      if (at >= 0 && this.nodes[i].attributes[at + 1] === id) return i;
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

  private matchesCompound(node: FakeNode, part: string): boolean {
    const plain = part.replace(/:not\([^)]*\)/g, "");
    const tagMatch = /^([a-zA-Z][a-zA-Z0-9-]*|\*)/.exec(plain);
    if (
      tagMatch &&
      tagMatch[1] !== "*" &&
      node.localName.toLowerCase() !== tagMatch[1].toLowerCase()
    ) {
      return false;
    }
    const attributePattern = /\[\s*([^\]=~^$*|\s]+)\s*(?:=\s*"?([^"\]]*)"?\s*)?\]/g;
    let match: RegExpExecArray | null;
    while ((match = attributePattern.exec(plain)) !== null) {
      const at = node.attributes.indexOf(match[1]);
      if (at < 0 || (match[2] !== undefined && node.attributes[at + 1] !== match[2])) return false;
    }
    return true;
  }

  private matchesSelector(node: FakeNode, selector: string): boolean {
    return selector
      .split(",")
      .some((part) => part.trim() !== "" && this.matchesCompound(node, part.trim()));
  }

  querySelectorAllInSubtree(rootId: number, selector: string): number[] {
    const out: number[] = [];
    const walk = (id: number): void => {
      for (const child of this.nodes[id]?.childIds ?? []) {
        const node = this.nodes[child];
        if (node?.nodeType === ELEMENT_NODE && this.matchesSelector(node, selector)) {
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
    return this.querySelectorAllInSubtree(id, "*");
  }

  createElement(tag: string): number {
    return this.push(this.makeNode(ELEMENT_NODE, tag.toUpperCase(), tag));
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
    if (at >= 0) node.attributes.splice(at, 2);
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
  insertedResourceDescendants(): number[] {
    return [];
  }
  setFocus(): void {}

  clearFocus(): void {}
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
  const cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
  const node = new cls(id, info, InternalElementCtorToken);
  wrappers.set(id, node);
  // Production nodeFor publishes the wrapper so listener lookup finds the same object.
  cache.set(id, node);
  return node;
}

const BRANDED = { brandOps: true, brandDuck: true, brandAttrs: true } as const;

finalizeInterface(NodeBase, idlInterfaceMeta("Node", BRANDED));
finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED));
finalizeInterface(HTMLElement, idlInterfaceMeta("HTMLElement", BRANDED));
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
  setMakeChildrenCollection(makeChildrenCollection);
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
  const bodyEl = page.createElement("body");
  if (!(bodyEl instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  body = bodyEl;
  fakeDom.appendChildNode(0, body._id);
}

function create<T extends HTMLElement = HTMLElement>(tag: string): T {
  const el = page.createElement(tag);
  if (!(el instanceof HTMLElement)) throw new Error(`expected <${tag}> to be an HTMLElement`);
  createdElements.push(el);
  return el as T;
}

function closeAllInteractives(): void {
  for (const el of createdElements) {
    if (el.localName === "dialog" && el.hasAttribute("open")) el.removeAttribute("open");
    else if (el.hasAttribute("popover")) el.hidePopover();
  }
  createdElements.length = 0;
}
beforeEach(async () => {
  await nextTask();
  closeAllInteractives();
  await nextTask();
  installDocument();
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

function recordToggleEvents(el: Element, isOpen: () => boolean): SeenToggle[] {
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
        openDuringEvent: isOpen(),
      });
    });
  }
  return seen;
}

function recordPopoverEvents(el: Element): SeenToggle[] {
  return recordToggleEvents(el, () => isPopoverOpen(el));
}

function recordDialogEvents(dialog: Element): SeenToggle[] {
  return recordToggleEvents(dialog, () => dialog.hasAttribute("open"));
}

function append<T extends HTMLElement>(tag: string, attrs: Record<string, string> = {}): T {
  const el = create<T>(tag);
  for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
  body.appendChild(el);
  return el;
}

function appendPopover(type = "auto"): HTMLElement {
  return append("div", { popover: type });
}

function appendDialog(attrs: Record<string, string> = {}): ShimDialog {
  return append<ShimDialog>("dialog", attrs);
}

function appendDetails(attrs: Record<string, string> = {}): ShimDetails {
  return append<ShimDetails>("details", attrs);
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  return "";
}

describe("popover lifecycle, validity and stacks", () => {
  it("fires beforetoggle synchronously, queues toggle, cancels opening, and coalesces", async () => {
    const popover = appendPopover();
    const seen = recordPopoverEvents(popover);
    popover.showPopover();
    expect([isPopoverOpen(popover), seen.length]).toEqual([true, 1]);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "closed",
      newState: "open",
      cancelable: true,
      trusted: true,
      openDuringEvent: false,
    });
    await nextTask();
    expect(seen).toMatchObject([
      { type: "beforetoggle" },
      { type: "toggle", oldState: "closed", newState: "open", openDuringEvent: true },
    ]);
    seen.length = 0;
    popover.hidePopover();
    expect([isPopoverOpen(popover), seen.length]).toEqual([false, 1]);
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "open",
      newState: "closed",
      cancelable: false,
      openDuringEvent: true,
    });
    await nextTask();
    expect(seen).toMatchObject([
      { type: "beforetoggle" },
      { type: "toggle", oldState: "open", newState: "closed", openDuringEvent: false },
    ]);
    const prevented = appendPopover();
    prevented.addEventListener("beforetoggle", (event) => event.preventDefault());
    const preventedSeen = recordPopoverEvents(prevented);
    prevented.showPopover();
    await nextTask();
    expect(isPopoverOpen(prevented)).toBe(false);
    expect(preventedSeen.filter((event) => event.type === "toggle")).toHaveLength(0);
    const coalesced = appendPopover();
    const coalescedSeen = recordPopoverEvents(coalesced);
    coalesced.showPopover();
    coalesced.hidePopover();
    await nextTask();
    expect(coalescedSeen.filter((event) => event.type === "toggle")).toMatchObject([
      { oldState: "closed", newState: "closed" },
    ]);
  });

  it("rejects invalid targets and honors stacks, light dismissal, source and manual isolation", async () => {
    const plain = append("div");
    for (const fn of [
      () => plain.showPopover(),
      () => plain.hidePopover(),
      () => plain.togglePopover(),
    ])
      expect(thrownName(fn)).toBe("NotSupportedError");
    const disconnected = create("div");
    disconnected.setAttribute("popover", "auto");
    expect(thrownName(() => disconnected.showPopover())).toBe("InvalidStateError");
    expect(() => disconnected.hidePopover()).not.toThrow();
    expect(thrownName(() => disconnected.togglePopover())).toBe("InvalidStateError");
    const dialog = appendDialog({ popover: "auto" });
    dialog.showModal();
    expect(thrownName(() => dialog.showPopover())).toBe("InvalidStateError");
    const detachedDialog = create<ShimDialog>("dialog");
    expect(thrownName(() => detachedDialog.showModal())).toBe("InvalidStateError");
    expect(() => detachedDialog.show()).not.toThrow();
    const first = appendPopover();
    const second = appendPopover();
    first.showPopover();
    second.showPopover();
    expect([isPopoverOpen(first), isPopoverOpen(second)]).toEqual([false, true]);
    const outer = appendPopover();
    const inner = create("div");
    inner.setAttribute("popover", "auto");
    outer.appendChild(inner);
    outer.showPopover();
    inner.showPopover();
    expect([isPopoverOpen(outer), isPopoverOpen(inner)]).toEqual([true, true]);
    popoverLightDismissOnClick(outer);
    expect([isPopoverOpen(outer), isPopoverOpen(inner)]).toEqual([true, false]);
    inner.showPopover();
    popoverLightDismissOnClick(inner);
    expect([isPopoverOpen(outer), isPopoverOpen(inner)]).toEqual([true, true]);
    popoverLightDismissOnClick(body);
    expect([isPopoverOpen(outer), isPopoverOpen(inner)]).toEqual([false, false]);
    const sourced = appendPopover();
    sourced.id = "sourced-popover";
    const invoker = append("button", { popovertarget: "sourced-popover" });
    const seen = recordPopoverEvents(sourced);
    invokePopoverTarget(invoker);
    await nextTask();
    expect(seen[0]?.source).toBe(invoker);
    popoverLightDismissOnClick(invoker);
    expect(isPopoverOpen(sourced)).toBe(true);
    seen.length = 0;
    const source = create("span");
    sourced.togglePopover({ force: false, source });
    await nextTask();
    expect(seen[0]?.source).toBe(source);
    const strict = appendPopover();
    expect(() => Reflect.apply(strict.showPopover, strict, [{ source: null }])).toThrow(TypeError);
    expect(Reflect.apply(strict.togglePopover, strict, [1])).toBe(true);
    expect(isPopoverOpen(strict)).toBe(true);
    expect(Reflect.apply(strict.togglePopover, strict, [0])).toBe(false);
    expect(isPopoverOpen(strict)).toBe(false);
    expect(Reflect.apply(strict.togglePopover, strict, ["yes"])).toBe(true);
    expect(Reflect.apply(strict.togglePopover, strict, [null])).toBe(false);
    expect(isPopoverOpen(strict)).toBe(false);
    const manual = appendPopover("manual");
    manual.showPopover();
    popoverLightDismissOnClick(body);
    expect(isPopoverOpen(manual)).toBe(true);
    const auto = appendPopover();
    auto.showPopover();
    expect([isPopoverOpen(manual), isPopoverOpen(auto)]).toEqual([true, true]);
  });

  it("hides on attribute removal/disconnect, rejects reentrant show, and toggles manual off", async () => {
    const byAttribute = appendPopover();
    byAttribute.showPopover();
    byAttribute.removeAttribute("popover");
    expect(isPopoverOpen(byAttribute)).toBe(false);
    expect(() => onPopoverAttributeChanged(byAttribute)).not.toThrow();
    const byRemoval = appendPopover();
    byRemoval.showPopover();
    onNodeDisconnectedForPopover(byRemoval);
    expect(isPopoverOpen(byRemoval)).toBe(false);
    const p1 = appendPopover("manual");
    const p2 = appendPopover("manual");
    let crossErr = "";
    p1.addEventListener("beforetoggle", () => {
      crossErr = thrownName(() => p2.showPopover());
    });
    p1.showPopover();
    expect([crossErr, isPopoverOpen(p1), isPopoverOpen(p2)]).toEqual([
      "InvalidStateError",
      true,
      false,
    ]);
    const p3 = appendPopover("manual");
    let selfErr = "";
    let calls = 0;
    p3.addEventListener("beforetoggle", () => {
      calls++;
      if (calls < 5) selfErr = thrownName(() => p3.showPopover());
    });
    p3.showPopover();
    expect([selfErr, calls, isPopoverOpen(p3)]).toEqual(["InvalidStateError", 1, true]);
    const manual = appendPopover("manual");
    manual.showPopover();
    expect(manual.togglePopover()).toBe(false);
    expect(isPopoverOpen(manual)).toBe(false);
    const open = appendPopover();
    const openSeen = recordPopoverEvents(open);
    open.showPopover();
    await nextTask();
    openSeen.length = 0;
    open.showPopover();
    await nextTask();
    expect(openSeen).toHaveLength(0);
    expect(isPopoverOpen(open)).toBe(true);
    const nameFirst = appendDetails({ name: "acc", open: "" });
    const nameSecond = appendDetails({ open: "" });
    nameSecond.setAttribute("name", "acc");
    expect([nameFirst.hasAttribute("open"), nameSecond.hasAttribute("open")]).toEqual([
      true,
      false,
    ]);
  });
});

describe("dialog lifecycle and light dismissal", () => {
  it("fires toggle events, cancels opening, propagates source, and clears modal state", async () => {
    const dialog = appendDialog();
    const seen = recordDialogEvents(dialog);
    dialog.show();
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
    const source = create("button");
    // The command only opens a closed dialog; close the modal first.
    dialog.close();
    await nextTask();
    seen.length = 0;
    openDialogFromCommand(dialog, true, source);
    await nextTask();
    expect(seen[0]).toMatchObject({ type: "beforetoggle", source });
    dialog.close(undefined);
    await nextTask();
    expect(seen.at(-1)).toMatchObject({ type: "toggle", source: null });
    const canceled = appendDialog();
    canceled.addEventListener("beforetoggle", (event) => event.preventDefault());
    canceled.showModal();
    await nextTask();
    expect([canceled.open, isDialogModal(canceled)]).toEqual([false, false]);
    const byAttribute = appendDialog();
    byAttribute.showModal();
    byAttribute.removeAttribute("open");
    expect(isDialogModal(byAttribute)).toBe(false);
    const byRemoval = appendDialog();
    byRemoval.showModal();
    onNodeDisconnectedForDialog(byRemoval);
    expect([isDialogModal(byRemoval), byRemoval.open]).toEqual([false, true]);
  });

  it("focuses the first focusable area and honors autofocus with a negative tabindex", () => {
    const dialog = appendDialog();
    const first = create<HTMLElement>("div");
    first.setAttribute("tabindex", "-1");
    const button = create<HTMLElement>("button");
    dialog.appendChild(first);
    dialog.appendChild(button);
    const focused: string[] = [];
    first.addEventListener("focus", () => focused.push("first"));
    button.addEventListener("focus", () => focused.push("button"));
    dialog.showModal();
    expect(focused).toEqual(["first"]);
    dialog.close();
    const autofocus = appendDialog();
    const other = create<HTMLElement>("button");
    const negative = create<HTMLElement>("div");
    negative.setAttribute("tabindex", "-1");
    negative.setAttribute("autofocus", "");
    autofocus.appendChild(other);
    autofocus.appendChild(negative);
    let target = "";
    other.addEventListener("focus", () => {
      target = "other";
    });
    negative.addEventListener("focus", () => {
      target = "negative";
    });
    autofocus.showModal();
    expect(target).toBe("negative");
    autofocus.close();
  });

  it("fires closing events in order and routes requestClose/light dismissal", async () => {
    const dialog = appendDialog();
    dialog.show();
    await nextTask();
    const order: string[] = [];
    const seen = recordDialogEvents(dialog);
    dialog.addEventListener("close", () => order.push("close"));
    dialog.close("done");
    expect(seen[0]).toMatchObject({
      type: "beforetoggle",
      oldState: "open",
      newState: "closed",
      cancelable: false,
      openDuringEvent: true,
    });
    expect([dialog.open, dialog.returnValue, order]).toEqual([false, "done", []]);
    await nextTask();
    expect(seen.map((event) => event.type)).toEqual(["beforetoggle", "toggle"]);
    expect(order).toEqual(["close"]);
    const requested = appendDialog();
    requested.showModal();
    await nextTask();
    const events: string[] = [];
    requested.addEventListener("cancel", () => events.push("cancel"));
    requested.addEventListener("close", () => events.push("close"));
    requested.requestClose();
    expect([events, requested.open]).toEqual([["cancel"], false]);
    await nextTask();
    expect(events).toEqual(["cancel", "close"]);
    const prevented = appendDialog();
    prevented.showModal();
    prevented.addEventListener("cancel", (event) => event.preventDefault());
    prevented.requestClose();
    expect(prevented.open).toBe(true);
    const reentrant = appendDialog();
    reentrant.showModal();
    let cancels = 0;
    reentrant.addEventListener("cancel", () => {
      cancels += 1;
      reentrant.requestClose();
    });
    reentrant.requestClose();
    expect([cancels, reentrant.open]).toEqual([1, false]);
    const closedbyNone = appendDialog({ closedby: "none" });
    closedbyNone.showModal();
    requestCloseDialog(closedbyNone, undefined, null);
    expect(closedbyNone.open).toBe(false);
    const any = appendDialog({ closedby: "any" });
    any.showModal();
    onDialogLightDismissClick(body);
    expect(any.open).toBe(false);
    const defaultDialog = appendDialog();
    defaultDialog.showModal();
    onDialogLightDismissClick(body);
    expect(defaultDialog.open).toBe(true);
    const anyInside = appendDialog({ closedby: "any" });
    const inside = append("button");
    anyInside.appendChild(inside);
    anyInside.showModal();
    onDialogLightDismissClick(inside);
    expect(anyInside.open).toBe(true);
    const noop = appendDialog();
    noop.show();
    await nextTask();
    const noopSeen = recordDialogEvents(noop);
    noop.show();
    await nextTask();
    expect(noopSeen).toHaveLength(0);
    const modal = appendDialog();
    modal.showModal();
    expect(thrownName(() => modal.show())).toBe("InvalidStateError");
    const modeless = appendDialog();
    modeless.show();
    expect(thrownName(() => modeless.showModal())).toBe("InvalidStateError");
  });
});

describe("details toggles, name groups and summary activation", () => {
  it("queues trusted toggle events, coalesces, and ignores same-state writes", async () => {
    const details = appendDetails();
    const seen: KsToggleEvent[] = [];
    details.addEventListener("toggle", (event) => {
      if (event instanceof KsToggleEvent) seen.push(event);
    });
    details.open = true;
    expect(seen).toHaveLength(0);
    await nextTask();
    expect(seen).toHaveLength(1);
    expect(Object.getPrototypeOf(seen[0])).toBe(KsToggleEvent.prototype);
    expect(seen[0]).toMatchObject({
      oldState: "closed",
      newState: "open",
      isTrusted: true,
      bubbles: false,
      cancelable: false,
    });
    const coalesced = appendDetails();
    const coalescedSeen: string[] = [];
    coalesced.addEventListener("toggle", (event) => {
      if (event instanceof KsToggleEvent) coalescedSeen.push(`${event.oldState}:${event.newState}`);
    });
    coalesced.open = true;
    coalesced.open = false;
    await nextTask();
    expect(coalescedSeen).toEqual(["closed:closed"]);
    const openDetails = appendDetails();
    openDetails.open = true;
    await nextTask();
    let openCount = 0;
    openDetails.addEventListener("toggle", () => {
      openCount += 1;
    });
    openDetails.open = true;
    await nextTask();
    expect(openCount).toBe(0);
    const closedDetails = appendDetails();
    let closedCount = 0;
    closedDetails.addEventListener("toggle", () => {
      closedCount += 1;
    });
    closedDetails.open = false;
    await nextTask();
    expect(closedCount).toBe(0);
  });

  it("scopes name groups by root, ignores empty names, closes inserted joins, and toggles first summaries", async () => {
    const first = appendDetails({ name: "group" });
    const second = appendDetails({ name: "group" });
    first.open = true;
    await nextTask();
    second.open = true;
    await nextTask();
    expect([first.open, second.open]).toEqual([false, true]);
    // A detached subtree is its own tree root, so its name group is separate from the document's.
    const scoped = create("div");
    const scopedFirst = create<ShimDetails>("details");
    scopedFirst.setAttribute("name", "group");
    scoped.appendChild(scopedFirst);
    const scopedSecond = create<ShimDetails>("details");
    scopedSecond.setAttribute("name", "group");
    scoped.appendChild(scopedSecond);
    const documentDetails = appendDetails({ name: "group" });
    scopedFirst.open = true;
    await nextTask();
    documentDetails.open = true;
    await nextTask();
    expect([scopedFirst.open, documentDetails.open]).toEqual([true, true]);
    scopedSecond.open = true;
    await nextTask();
    expect([scopedFirst.open, scopedSecond.open, documentDetails.open]).toEqual([
      false,
      true,
      true,
    ]);
    const emptyFirst = appendDetails({ name: "" });
    const emptySecond = appendDetails({ name: "" });
    emptyFirst.open = true;
    await nextTask();
    emptySecond.open = true;
    await nextTask();
    expect([emptyFirst.open, emptySecond.open]).toEqual([true, true]);
    const inserted = appendDetails({ name: "group", open: "" });
    onDetailsInserted(inserted);
    expect([documentDetails.open, inserted.open]).toEqual([true, false]);
    const joined = appendDetails({ open: "" });
    joined.setAttribute("name", "group");
    expect([documentDetails.hasAttribute("open"), joined.hasAttribute("open")]).toEqual([
      true,
      false,
    ]);
    const details = appendDetails();
    const firstSummary = create("summary");
    const secondSummary = create("summary");
    details.appendChild(firstSummary);
    details.appendChild(secondSummary);
    activateSummaryIfNeeded(secondSummary);
    await nextTask();
    expect(details.open).toBe(false);
    activateSummaryIfNeeded(firstSummary);
    await nextTask();
    expect(details.open).toBe(true);
    activateSummaryIfNeeded(firstSummary);
    await nextTask();
    expect(details.open).toBe(false);
    const interactiveDetails = appendDetails();
    const summary = create("summary");
    interactiveDetails.appendChild(summary);
    const button = create("button");
    summary.appendChild(button);
    activateSummaryIfNeeded(button);
    await nextTask();
    expect(interactiveDetails.open).toBe(false);
    const loneSummary = append("summary");
    activateSummaryIfNeeded(loneSummary);
    await nextTask();
    expect(loneSummary.parentElement).toBe(body);
  });
});

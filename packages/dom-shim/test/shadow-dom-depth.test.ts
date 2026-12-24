// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shadow DOM depth: currentScript guards, declarative serialization, clonable roots, manual slot
// assignment, attachShadow's allowlist, IDL gaps and normalize().

import { beforeEach, describe, expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import {
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  MATHML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import {
  DocumentFragmentImpl,
  ShadowRootImpl,
  makeChildrenCollection,
  makeNodeList,
  mintShadowRoot,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DocumentImpl } from "../src/document.js";
import { Element } from "../src/element/element.js";
import { HTMLTemplateElement } from "../src/element/html-classes.js";
import { InternalElementCtorToken } from "../src/element/html-element.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { resolveElementClass } from "../src/element/resolve.js";
import {
  HTMLSlotElement,
  cloneClonableShadowRoot,
  getHTMLOf,
  installShadowRootIdlGaps,
  installTemplateIdlGaps,
  isInShadowTree,
  manualAssignedSlotFor,
  resolveCurrentScriptForDocument,
  resolvedAssignedSlotFor,
} from "../src/element/shadow.js";
import { KsEvent } from "../src/events/event.js";
import type * as Idl from "../src/idl/types.generated.js";
import { CommentNode, GenericNode, NodeBase, TextNode } from "../src/node-base.js";
import {
  cache as wrapperCache,
  fragmentIds,
  nodeOwnerDoc,
  resetRegistries,
} from "../src/registries.js";
import {
  initState,
  setDocumentId,
  setDocumentImpl,
  setMakeChildrenCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
} from "../src/state.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import { FakeDom as BaseFakeDom } from "./forms-fake-dom.js";

function asDomHandle(stub: object): DomHandle {
  const value: unknown = stub;
  return value as DomHandle;
}

class FakeDom extends BaseFakeDom {
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  namedSlotOf = new Map<number, number>();

  createCDATASection(data: string): number {
    const id = this.createTextNode(data);
    const node = this.nodes[id];
    node.nodeType = CDATA_SECTION_NODE;
    node.nodeName = "#cdata-section";
    return id;
  }

  setTemplateContents(_templateId: number, _fragId: number): void {}
  nodeSubtree(_id: number, _depth: number, _computed: boolean): null {
    return null;
  }

  attachShadow(hostId: number, mode: string): number {
    if ((mode !== "open" && mode !== "closed") || !this.nodes[hostId] || this.hostRoots.has(hostId))
      return -1;
    const rootId = this.createDocumentFragment();
    this.shadowHosts.set(rootId, hostId);
    this.hostRoots.set(hostId, rootId);
    this.nodes[rootId].parent = hostId;
    return rootId;
  }

  shadowRootId(hostId?: number): number {
    return hostId === undefined ? -1 : (this.hostRoots.get(hostId) ?? -1);
  }
  shadowHostId = (rootId: number): number => this.shadowHosts.get(rootId) ?? -1;

  containingShadowRootId(nodeId?: number): number {
    let cur = nodeId ?? -1;
    for (let hops = 0; cur >= 0 && hops < 1024; hops++) {
      const parent = this.nodes[cur]?.parent ?? -1;
      if (parent < 0) return -1;
      if (this.shadowHosts.has(parent)) return parent;
      cur = parent;
    }
    return -1;
  }

  assignedNodesOf = (_slotId: number): number[] => [];
  assignedSlotOf(nodeId?: number): number {
    return nodeId === undefined ? -1 : (this.namedSlotOf.get(nodeId) ?? -1);
  }
  getHTML(nodeId: number): string {
    return this.hostRoots.has(nodeId) ? `fast:${nodeId}` : "";
  }

  outerHTML(nodeId: number): string {
    const n = this.nodes[nodeId];
    return n ? `<${n.localName}></${n.localName}>` : "";
  }
  outerHTMLWithoutScripting = (nodeId: number): string => this.outerHTML(nodeId);
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let documentId = -1;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrapperCache.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE && fragmentIds.has(id))
    node = new DocumentFragmentImpl(id, info);
  else if (info.nodeType === ELEMENT_NODE) {
    const Cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) node = new TextNode(id, info);
  else if (info.nodeType === COMMENT_NODE) node = new CommentNode(id, info);
  else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) node = mintShadowRoot(id, info);
  else node = new GenericNode(id, info);
  wrapperCache.set(id, node);
  if (info.nodeType !== DOCUMENT_NODE) nodeOwnerDoc.set(node, page);
  return node;
}

const BRANDED_NODE = { brandOps: true, brandDuck: true, brandAttrs: true };
installShadowRootIdlGaps(ShadowRootImpl.prototype);
finalizeInterface(ShadowRootImpl, idlInterfaceMeta("ShadowRoot", BRANDED_NODE));
installTemplateIdlGaps(HTMLTemplateElement.prototype);
finalizeInterface(HTMLTemplateElement, idlInterfaceMeta("HTMLTemplateElement", BRANDED_NODE));
finalizeInterface(HTMLSlotElement, idlInterfaceMeta("HTMLSlotElement", BRANDED_NODE));

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  fakeDom.shadowHosts.clear();
  fakeDom.hostRoots.clear();
  fakeDom.namedSlotOf.clear();
  documentId = fakeDom.documentNodeId();
  initState(asDomHandle(fakeDom), "about:blank", "");
  setDocumentId(documentId);
  setNodeFor(nodeFor);
  setNodePeek((id) => wrapperCache.get(id) ?? null);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeNodeList(makeNodeList);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  page = new DocumentImpl();
  setDocumentImpl(page);
  wrapperCache.set(documentId, page);
  const body = page.createElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(documentId, body._id);
});

type Attached = { host: Element; root: Idl.ShadowRoot; node: NodeBase };

function attach(
  mode: "open" | "closed",
  slotAssignment: Idl.SlotAssignmentMode = "named",
  extra: { delegatesFocus?: boolean; serializable?: boolean; clonable?: boolean } = {},
): Attached {
  const host = page.createElement("div");
  fakeDom.appendChildNode(documentId, host._id);
  const root = host.attachShadow({ mode, slotAssignment, ...extra });
  return { host, root, node: asNode(root) };
}

function attachManual(mode: "open" | "closed" = "open"): Attached & { slot: HTMLSlotElement } {
  const attached = attach(mode, "manual");
  const slot = createSlot();
  attached.node.appendChild(slot);
  return { ...attached, slot };
}

function asNode(value: unknown): NodeBase {
  if (!(value instanceof NodeBase)) throw new Error("expected a node wrapper");
  return value;
}

function createSlot(): HTMLSlotElement {
  const slot = page.createElement("slot");
  if (!(slot instanceof HTMLSlotElement)) throw new Error("expected an HTMLSlotElement");
  return slot;
}

const read = (target: object, name: string): unknown => Reflect.get(target, name);
const write = (target: object, name: string, value: unknown): void => {
  Reflect.set(target, name, value);
};

function withCustomElements(registry: object, run: () => void): void {
  const previous: unknown = Reflect.get(globalThis, "customElements");
  Reflect.set(globalThis, "customElements", registry);
  try {
    run();
  } finally {
    Reflect.set(globalThis, "customElements", previous);
  }
}

async function nextTask(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("shadow roots", () => {
  it("reports whether nodes sit in a shadow tree", () => {
    const { host, node: root } = attach("open");
    const inside = page.createElement("span");
    root.appendChild(inside);
    expect([
      isInShadowTree(host),
      isInShadowTree(inside),
      isInShadowTree(root),
      isInShadowTree(null),
    ]).toEqual([false, true, false, false]);
  });

  it("hides shadow scripts from currentScript and resolves moved candidates", () => {
    for (const mode of ["open", "closed"] as const) {
      const script = page.createElement("script");
      attach(mode).node.appendChild(script);
      expect(resolveCurrentScriptForDocument(script), mode).toBeNull();
    }
    const moved = page.createElement("script");
    const shadow = attach("open").node;
    shadow.appendChild(moved);
    expect(resolveCurrentScriptForDocument(moved)).toBeNull();
    shadow.removeChild(moved);
    page.body?.appendChild(moved);
    expect([resolveCurrentScriptForDocument(moved), resolveCurrentScriptForDocument(null)]).toEqual(
      [moved, null],
    );
  });
});

describe("declarative shadow roots", () => {
  it("serializes manual shadow roots with slotAssignment", () => {
    const manual = attach("open", "manual");
    manual.host.appendChild(page.createElement("span"));
    expect(getHTMLOf(manual.host, { shadowRoots: [manual.root] })).toBe(
      '<template shadowrootmode="open" shadowrootslotassignment="manual"></template><span></span>',
    );
  });

  it("selects included roots and rejects forged entries", () => {
    const named = attach("open", "named");
    const unrelated = attach("open", "manual");
    expect(getHTMLOf(named.host, { shadowRoots: [unrelated.root] })).toBe("");
    expect(getHTMLOf(named.host, {})).toBe(`fast:${named.host._id}`);
    const outer = attach("open", "manual");
    expect(() =>
      Reflect.apply(getHTMLOf, undefined, [outer.host, { shadowRoots: [{ _id: 1 }] }]),
    ).toThrow(TypeError);
  });

  it("clones clonable shadow roots", () => {
    const { host, node: root } = attach("open", "manual", { clonable: true });
    root.appendChild(page.createElement("input"));
    const clone = host.cloneNode(false);
    if (!(clone instanceof Element)) throw new Error("expected an element clone");
    const cloneChild = (child: NodeBase): NodeBase | null => {
      const copy = child.cloneNode(true);
      return copy instanceof NodeBase ? copy : null;
    };
    expect(cloneClonableShadowRoot(host, clone, cloneChild)).toBe(true);
    expect(clone.shadowRoot?.children[0]?.localName).toBe("input");
  });
});

describe("manual slot assignment", () => {
  it("exposes assign and assigns elements and text in order", () => {
    const descriptor = Object.getOwnPropertyDescriptor(HTMLSlotElement.prototype, "assign");
    expect([
      descriptor?.enumerable,
      descriptor?.writable,
      descriptor?.configurable,
      descriptor?.value.length,
    ]).toEqual([true, true, true, 0]);
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    const text = page.createTextNode("hi");
    host.appendChild(element);
    host.appendChild(text);
    slot.assign(element, text, element);
    expect([slot.assignedNodes(), slot.assignedElements()]).toEqual([[element, text], [element]]);
  });

  it("moves, clears and filters slot assignments", () => {
    const { host, node: root, slot } = attachManual();
    const second = createSlot();
    root.appendChild(second);
    const element = page.createElement("span");
    host.appendChild(element);
    slot.assign(element);
    second.assign(element);
    expect([slot.assignedNodes(), second.assignedNodes()]).toEqual([[], [element]]);
    second.assign();
    expect(second.assignedNodes()).toEqual([]);
    const detached = page.createElement("span");
    slot.assign(detached);
    expect(slot.assignedNodes()).toEqual([]);
    host.appendChild(detached);
    expect(slot.assignedNodes()).toEqual([detached]);
  });

  it("rejects values that are not Element or Text", () => {
    const { slot } = attachManual();
    const invalid = [
      page.createComment("x"),
      page.createDocumentFragment(),
      page,
      {},
      null,
      undefined,
      "text",
      42,
    ];
    for (const value of invalid) {
      expect(() => Reflect.apply(slot.assign, slot, [value])).toThrow(TypeError);
    }
  });

  it("flattens nested slots", () => {
    const { host, slot } = attachManual();
    const inner = createSlot();
    slot.appendChild(inner);
    const element = page.createElement("span");
    host.appendChild(element);
    inner.assign(element);
    expect(slot.assignedNodes({ flatten: true })).toEqual([element]);
  });

  it("fires slotchange asynchronously only on effective changes", async () => {
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    host.appendChild(element);
    let calls = 0;
    slot.addEventListener("slotchange", () => {
      calls += 1;
    });
    slot.assign(element);
    expect(calls).toBe(0);
    await nextTask();
    expect(calls).toBe(1);
    slot.assign(element);
    await nextTask();
    expect(calls).toBe(1);
    slot.assign();
    await nextTask();
    expect(calls).toBe(2);
  });

  it("activates assignments recorded before the node was appended", () => {
    const deferred = attachManual();
    const a = page.createElement("span");
    const b = page.createElement("span");
    deferred.slot.assign(b, a);
    deferred.host.append(a, b);
    expect(deferred.slot.assignedNodes()).toEqual([b, a]);
  });

  it("resolves assignedSlot for manual and named roots", () => {
    const { host, slot: slot1 } = attachManual();
    const div = page.createElement("div");
    host.appendChild(div);
    slot1.assign(div);
    const slot2 = createSlot();
    slot2.assign(div);
    expect([
      slot1.assignedNodes(),
      slot2.assignedNodes(),
      resolvedAssignedSlotFor(div._id),
    ]).toEqual([[], [], null]);
    const open = attachManual();
    const child = page.createElement("span");
    open.host.appendChild(child);
    open.slot.assign(child);
    expect(manualAssignedSlotFor(child._id)).toBe(open.slot);
    const closed = attachManual("closed");
    const closedChild = page.createElement("span");
    closed.host.appendChild(closedChild);
    closed.slot.assign(closedChild);
    expect([
      resolvedAssignedSlotFor(closedChild._id),
      manualAssignedSlotFor(closedChild._id),
    ]).toEqual([null, null]);
    const named = attach("open", "named");
    const namedSlot = createSlot();
    named.node.appendChild(namedSlot);
    const namedChild = page.createElement("span");
    named.host.appendChild(namedChild);
    fakeDom.namedSlotOf.set(namedChild._id, namedSlot._id);
    namedSlot.assign(namedChild);
    expect([
      resolvedAssignedSlotFor(namedChild._id),
      manualAssignedSlotFor(namedChild._id),
    ]).toEqual([namedSlot, null]);
  });
});

describe("attachShadow allowlist", () => {
  it("validates attachShadow host names", () => {
    for (const tag of "article aside blockquote body div footer h1 h2 h3 h4 h5 h6 header main nav p section span".split(
      " ",
    )) {
      expect(() => page.createElement(tag).attachShadow({ mode: "open" }), tag).not.toThrow();
    }
    for (const tag of "input button table img textarea select a-! font-face nohyphen".split(" ")) {
      expect(() => page.createElement(tag).attachShadow({ mode: "open" }), tag).toThrow(
        DOMException,
      );
    }
    for (const ns of [SVG_NS, MATHML_NS]) {
      expect(() => page.createElementNS(ns, "div").attachShadow({ mode: "open" })).toThrow(
        DOMException,
      );
    }
  });

  it("honours disabledFeatures", () => {
    class Disabled {
      static disabledFeatures = ["shadow"];
    }
    class CapitalDisabled {
      static disabledFeatures = ["SHADOW"];
    }
    const definitions: Record<string, unknown> = {
      "shadow-disabled-element": Disabled,
      "capital-shadow-disabled-element": CapitalDisabled,
    };
    withCustomElements({ get: (name: string) => definitions[name] ?? null }, () => {
      expect(() =>
        page.createElement("shadow-disabled-element").attachShadow({ mode: "open" }),
      ).toThrow("Shadow root is disabled for this custom element");
      expect(() =>
        page.createElement("capital-shadow-disabled-element").attachShadow({ mode: "open" }),
      ).not.toThrow();
    });
    const check = (localName: string, _is: string, feature: string): boolean =>
      feature === "shadow" && localName === "legacy-disabled";
    withCustomElements({ [Symbol.for("kitesurf.customElementDisabledFeatures")]: check }, () => {
      expect(() => page.createElement("legacy-disabled").attachShadow({ mode: "open" })).toThrow(
        DOMException,
      );
      expect(() => page.createElement("div").attachShadow({ mode: "open" })).not.toThrow();
    });
  });

  it("rejects invalid slotAssignment and customElementRegistry options", () => {
    const invalidHost = page.createElement("div");
    for (const options of [
      { mode: "open", slotAssignment: "invalid" },
      { mode: "open", customElementRegistry: "registry" },
    ]) {
      expect(() => Reflect.apply(invalidHost.attachShadow, invalidHost, [options])).toThrow(
        TypeError,
      );
    }
  });
});

describe("ShadowRoot IDL gaps", () => {
  it("installs and reports the gap accessors and methods", () => {
    const proto = ShadowRootImpl.prototype;
    for (const name of ["slotAssignment", "customElementRegistry", "fullscreenElement"]) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(
        [descriptor?.get instanceof Function, descriptor?.enumerable, descriptor?.configurable],
        name,
      ).toEqual([true, true, true]);
    }
    expect(Object.getOwnPropertyDescriptor(proto, "slotAssignment")?.set).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(proto, "customElementRegistry")?.set).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(proto, "fullscreenElement")?.set).toBeInstanceOf(
      Function,
    );
    expect(Object.getOwnPropertyDescriptor(proto, "getAnimations")?.value.length).toBe(0);
    const registry: { define?: unknown } = { define() {} };
    withCustomElements(registry, () => {
      expect(read(attach("open", "named").root, "customElementRegistry")).toBe(registry);
      const explicit = { define() {} };
      const root = page.createElement("div").attachShadow({
        mode: "open",
        customElementRegistry: explicit,
      });
      expect(read(root, "customElementRegistry")).toBe(explicit);
      const detached = page.createElement("div").attachShadow({
        mode: "open",
        customElementRegistry: null,
      });
      expect(read(detached, "customElementRegistry")).toBeNull();
    });
    const { host, root } = attach("open", "manual");
    expect([root.slotAssignment, read(root, "fullscreenElement"), root.getAnimations()]).toEqual([
      "manual",
      null,
      [],
    ]);
    expect(() => write(root, "fullscreenElement", host)).not.toThrow();
  });

  it("defaults onslotchange to null and registers the handler as a listener", () => {
    const { root } = attach("open", "named");
    expect(root.onslotchange).toBeNull();
    let calls = 0;
    root.onslotchange = () => {
      calls += 1;
    };
    root.dispatchEvent(new KsEvent("slotchange"));
    root.onslotchange = null;
    root.dispatchEvent(new KsEvent("slotchange"));
    expect(calls).toBe(1);
  });
});

describe("HTMLTemplateElement IDL gaps", () => {
  it("installs and reflects the template gaps", () => {
    const proto = HTMLTemplateElement.prototype;
    const members =
      "content htmlFor shadowRootMode shadowRootDelegatesFocus shadowRootClonable shadowRootSerializable shadowRootSlotAssignment shadowRootCustomElementRegistry".split(
        " ",
      );
    for (const name of members) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(
        [descriptor?.get instanceof Function, descriptor?.enumerable, descriptor?.configurable],
        name,
      ).toEqual([true, true, true]);
    }
    expect(Object.getOwnPropertyDescriptor(proto, "content")?.set).toBeUndefined();
    const template = page.createElement("template");
    if (!(template instanceof HTMLTemplateElement))
      throw new Error("expected an HTMLTemplateElement");
    const content = template.content;
    expect([content instanceof DocumentFragmentImpl, template.content]).toEqual([true, content]);
    expect(template.htmlFor).toBe("");
    template.htmlFor = "target-id";
    expect(template.getAttribute("for")).toBe("target-id");
    template.setAttribute("shadowrootmode", "OPEN");
    expect(read(template, "shadowRootMode")).toBe("open");
    write(template, "shadowRootMode", "Open");
    expect(template.getAttribute("shadowrootmode")).toBe("Open");
    expect(read(template, "shadowRootMode")).toBe("open");
    write(template, "shadowRootClonable", true);
    expect([
      read(template, "shadowRootDelegatesFocus"),
      read(template, "shadowRootClonable"),
      read(template, "shadowRootSerializable"),
    ]).toEqual([false, true, false]);
    template.setAttribute("shadowrootslotassignment", "MANUAL");
    expect(read(template, "shadowRootSlotAssignment")).toBe("manual");
    write(template, "shadowRootCustomElementRegistry", "registry-name");
    expect(read(template, "shadowRootCustomElementRegistry")).toBe("registry-name");
  });
});

describe("Node.normalize", () => {
  it("normalizes Text runs around non-Text nodes", () => {
    const parent = page.createElement("div");
    parent.append(page.createTextNode(""), page.createTextNode("a"), page.createTextNode(""));
    parent.normalize();
    expect([parent.childNodes.length, parent.firstChild?.textContent]).toEqual([1, "a"]);
    const run = page.createElement("div");
    const span = page.createElement("span");
    const tail = page.createElement("span");
    run.append(
      span,
      page.createTextNode("A"),
      page.createTextNode("BB"),
      page.createTextNode("CCC"),
      tail,
    );
    run.normalize();
    expect([
      run.childNodes.length,
      run.childNodes[0],
      run.childNodes[1]?.textContent,
      run.childNodes[2],
    ]).toEqual([3, span, "ABBCCC", tail]);
    const split = page.createElement("div");
    split.append(
      page.createTextNode("a"),
      page.createElement("span"),
      page.createTextNode("b"),
      page.createComment("x"),
      page.createTextNode("c"),
      page.createProcessingInstruction("p", ""),
      page.createTextNode("d"),
      asNode(nodeFor(fakeDom.createCDATASection("x"))),
      page.createTextNode("e"),
    );
    split.normalize();
    expect([0, 2, 4, 6, 8].map((i) => split.childNodes[i]?.textContent)).toEqual([
      "a",
      "b",
      "c",
      "d",
      "e",
    ]);
    const cdataParent = page.createElement("div");
    const emptyCdata = asNode(nodeFor(fakeDom.createCDATASection("")));
    const nonEmptyCdata = asNode(nodeFor(fakeDom.createCDATASection("x")));
    cdataParent.append(emptyCdata, nonEmptyCdata);
    cdataParent.normalize();
    expect([cdataParent.childNodes.length, emptyCdata.nodeType, nonEmptyCdata.nodeType]).toEqual([
      2,
      CDATA_SECTION_NODE,
      CDATA_SECTION_NODE,
    ]);
  });
});

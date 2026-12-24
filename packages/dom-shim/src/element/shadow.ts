// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements shadow roots and slots plus declarative shadow-root conversion.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { animationsFor, type KsAnimation } from "../animations.js";
import { DOCUMENT_FRAGMENT_NODE } from "../constants.js";
import type { ShadowRootImpl } from "../collections.js";
import { isValidCustomElementName } from "../custom-element-registry-idl.js";
import { dispatchTrustedOnKey } from "../events/dispatch.js";
import { KsEvent } from "../events/event.js";
import { registerManualSlotScanner } from "../events/slotchange.js";
import { installIdlHandlersOn } from "./event-handlers.js";
import { defineReflectedBoolean, defineReflectedEnum, defineReflectedString } from "./reflect.js";
import {
  customElementIsValue,
  declarativeShadowRoots,
  dom,
  inScriptlessDocument,
  isElementNode,
  ksGlobalByKey,
  liveDocument,
  nodeFor,
  registerDocumentResetHook,
  shadowRootFor,
  shadowRootModes,
  shadowRootOptions,
} from "../state.js";
import { ensureTemplateContent, isTemplateElement } from "../node-base.js";
import { nodeOwnerDoc, templateOfContent } from "../registries.js";
import { NodeBase, moveBefore, moveBeforeDetachedDocument } from "../node-base.js";
import { DocumentImpl, DetachedDocument } from "../document.js";
import { ELEMENT_NODE, HTML_NS, TEXT_NODE } from "../constants.js";
import { recordCdpMutation } from "../record.js";
import { Element } from "./element.js";
import { defineAttribute } from "./reflect.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";

declare module "../idl/types.generated.js" {
  interface HTMLTemplateElement {
    shadowRootMode: string;
    shadowRootDelegatesFocus: boolean;
    shadowRootSerializable: boolean;
    shadowRootSlotAssignment: string;
    shadowRootClonable: boolean;
    shadowRootCustomElementRegistry: string;
  }
}
declare module "../collections.js" {
  interface ShadowRootImpl {
    readonly customElementRegistry: unknown;
    fullscreenElement: Element | null;
  }
}

// tag-attributes.ts installs name.
interface HTMLSlotElement extends Pick<Idl.HTMLSlotElement, "name"> {}

function isSlotInShadowTree(slotId: number): boolean {
  try {
    return dom.containingShadowRootId(slotId) >= 0;
  } catch {
    return false;
  }
}

// ----- manual slot assignment ---------------------------------------------
// Per-document state, cleared on navigation so node ids from the previous document never answer
// for the new one.
const shadowRootStates = new Map<
  number,
  { slotAssignment: "named" | "manual"; registry: object | null | undefined }
>();
// A manual-mode slot's ordered nodes and last reported assignment, by slot id. A node that left
// the host or moved to another slot stays here until the next assign() filters it out.
const manualSlots = new Map<number, { nodes: NodeBase[]; snapshot: string }>();
const pendingSlotchangeSlots = new Set<number>();
let slotchangeScheduled = false;

registerDocumentResetHook(() => {
  shadowRootStates.clear();
  manualSlots.clear();
  pendingSlotchangeSlots.clear();
  slotchangeScheduled = false;
});

registerDocumentResetHook(() => {
  Object.assign(DocumentImpl.prototype, { moveBefore });
  Object.assign(DetachedDocument.prototype, { moveBefore: moveBeforeDetachedDocument });
});

function domNumber(method: (id: number) => number, id: number): number {
  try {
    return method.call(dom, id);
  } catch {
    return -1;
  }
}
function containingShadowRootOf(nodeId: number): number {
  return domNumber(dom.containingShadowRootId, nodeId);
}
function shadowHostOf(rootId: number): number {
  return domNumber(dom.shadowHostId, rootId);
}
function parentNodeId(nodeId: number): number {
  return domNumber(dom.parentId, nodeId);
}

function isManualShadowRoot(rootId: number): boolean {
  return shadowRootStates.get(rootId)?.slotAssignment === "manual";
}
function slotContaining(nodeId: number): number | undefined {
  for (const [slotId, record] of manualSlots) {
    if (record.nodes.some((node) => node._id === nodeId)) return slotId;
  }
  return undefined;
}

// A manual assignment only shows while the slot sits in a manual root and the node is still a
// direct child of that root's host and has not been handed to another slot.
function manualAssignedNodes(slotId: number): NodeBase[] {
  const rootId = containingShadowRootOf(slotId);
  if (!isManualShadowRoot(rootId)) return [];
  const hostId = shadowHostOf(rootId);
  if (hostId < 0) return [];
  return (manualSlots.get(slotId)?.nodes ?? []).filter((node) => parentNodeId(node._id) === hostId);
}

function manualSnapshot(slotId: number): string {
  return manualAssignedNodes(slotId)
    .map((node) => node._id)
    .join(",");
}

function scheduleSlotchange(slotId: number): void {
  // DOM §4.2.2.3 "signal a slot change": if a slot is itself assigned to an outer slot,
  // changing its slottables also signals slotchange on the outer slot.
  let cur: number | undefined = slotId;
  const visited = new Set<number>();
  while (cur !== undefined && !visited.has(cur)) {
    visited.add(cur);
    pendingSlotchangeSlots.add(cur);
    const outer = slotContaining(cur);
    cur =
      outer !== undefined && isManualShadowRoot(containingShadowRootOf(outer)) ? outer : undefined;
  }
  if (slotchangeScheduled) return;
  slotchangeScheduled = true;
  queueMicrotask(dispatchPendingSlotchanges);
}

function dispatchPendingSlotchanges(): void {
  slotchangeScheduled = false;
  const slotIds = Array.from(pendingSlotchangeSlots);
  pendingSlotchangeSlots.clear();
  // DOM §4.2.2.3: signal slotchange in tree order.
  if (slotIds.length > 1) {
    slotIds.sort((a, b) => {
      const na = nodeFor(a);
      const nb = nodeFor(b);
      if (!na || !nb || na === nb) return a - b;
      const pos = na.compareDocumentPosition(nb);
      if (pos & 4) return -1;
      if (pos & 2) return 1;
      return a - b;
    });
  }
  for (const slotId of slotIds) {
    try {
      dispatchTrustedOnKey(
        slotId,
        new KsEvent("slotchange", {
          bubbles: true,
          cancelable: false,
        }),
      );
    } catch {}
  }
}

// Re-checks manual-assignment slots when host children or slots in a manual root mutate.
registerManualSlotScanner((rootId: number): boolean => {
  if (!isManualShadowRoot(rootId)) return false;
  for (const [slotId, record] of manualSlots) {
    const next = manualSnapshot(slotId);
    if (record.snapshot === next) continue;
    record.snapshot = next;
    scheduleSlotchange(slotId);
  }
  return true;
});

// Only Element and Text are slottable. A ProcessingInstruction is backed by a text node, so
// Rust assigns it to a slot like one.
function directAssignedNodes(slotId: number): NodeBase[] {
  // A manual root takes its assignments from assign(), not from the wasm named-slot algorithm.
  if (isManualShadowRoot(containingShadowRootOf(slotId))) return manualAssignedNodes(slotId);
  return Array.from(dom.assignedNodesOf(slotId))
    .map((id) => nodeFor(id))
    .filter(
      (n): n is NodeBase => n !== null && (n.nodeType === ELEMENT_NODE || n.nodeType === TEXT_NODE),
    );
}

// DOM "find flattened slottables": a slot's assigned nodes, recursing through
// nested slots and using its own slottable children when nothing is assigned.
// https://dom.spec.whatwg.org/#find-flattened-slottables
function findFlattenedSlottables(slot: HTMLSlotElement, visited = new Set<number>()): NodeBase[] {
  if (!isSlotInShadowTree(slot._id) || visited.has(slot._id)) return [];
  visited.add(slot._id);
  let slottables = directAssignedNodes(slot._id);
  if (slottables.length === 0) {
    slottables = Array.from(slot.childNodes).filter(
      (n) => n.nodeType === ELEMENT_NODE || n.nodeType === TEXT_NODE,
    );
  }
  const result: NodeBase[] = [];
  for (const node of slottables) {
    if (node instanceof HTMLSlotElement && isSlotInShadowTree(node._id)) {
      result.push(...findFlattenedSlottables(node, visited));
    } else {
      result.push(node);
    }
  }
  visited.delete(slot._id);
  return result;
}

// Slots take their assigned nodes from the wasm DOM in named mode, and from assign() in a manual
// root. https://html.spec.whatwg.org/multipage/scripting.html#dom-slot-assign
class HTMLSlotElement extends HTMLElement implements Idl.HTMLSlotElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLSlotElement");
  }
  assignedNodes(options?: Idl.AssignedNodesOptions): Idl.Node[] {
    try {
      return options?.flatten ? findFlattenedSlottables(this) : directAssignedNodes(this._id);
    } catch {
      return [];
    }
  }
  assignedElements(options?: Idl.AssignedNodesOptions): Idl.Element[] {
    return this.assignedNodes(options).filter((n): n is Idl.Element => n.nodeType === ELEMENT_NODE);
  }
  // The rest parameter keeps assign.length at 0. Validation runs before any state changes, so a
  // rejected argument leaves the previous assignment intact.
  assign(...nodes: Array<NodeBase>): void {
    for (const node of nodes) {
      if (!isSlottableNode(node)) {
        throw new TypeError(
          "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type 'Element' or 'Text'.",
        );
      }
    }
    // assign() records the assignment wherever the slot is: a disconnected slot or one in a named
    // root keeps it for a later move into a manual root, and still unassigns from a manual slot
    // that held the node. https://html.spec.whatwg.org/multipage/scripting.html#dom-slot-assign
    const ordered = Array.from(new Map(nodes.map((node) => [node._id, node])).values());
    const ids = new Set(ordered.map((node) => node._id));
    const affected = new Set<number>();
    if (isManualShadowRoot(containingShadowRootOf(this._id))) affected.add(this._id);
    for (const [slotId, record] of manualSlots) {
      if (record.nodes.some((node) => ids.has(node._id))) {
        if (isManualShadowRoot(containingShadowRootOf(slotId))) affected.add(slotId);
      }
    }
    // The last reported assignment is the pre-change state; the first assign falls back to the
    // current effective one. Comparing against it is what makes slotchange coalescing exact.
    const before = new Map(
      [...affected].map((id) => [id, manualSlots.get(id)?.snapshot ?? manualSnapshot(id)]),
    );
    for (const record of manualSlots.values()) {
      record.nodes = record.nodes.filter((node) => !ids.has(node._id));
    }
    const current = manualSlots.get(this._id);
    if (current) current.nodes = ordered;
    else manualSlots.set(this._id, { nodes: ordered, snapshot: "" });
    for (const slotId of affected) {
      const record = manualSlots.get(slotId);
      if (!record) continue;
      const snapshot = manualSnapshot(slotId);
      if ((before.get(slotId) ?? "") === snapshot) continue;
      record.snapshot = snapshot;
      scheduleSlotchange(slotId);
    }
  }
}

// A manual assignment takes an Element or a Text; a comment, fragment, document or plain object
// is not slottable.
function isSlottableNode(value: unknown): value is NodeBase {
  return (
    value instanceof NodeBase &&
    typeof value._id === "number" &&
    (value.nodeType === ELEMENT_NODE || value.nodeType === TEXT_NODE)
  );
}

// The slot a node was manually assigned to, when that assignment is still in effect and the root
// is open. https://dom.spec.whatwg.org/#dom-slotable-assignedslot
export function manualAssignedSlotFor(nodeId: number): HTMLSlotElement | null {
  const slotId = slotContaining(nodeId);
  if (slotId === undefined) return null;
  const rootId = containingShadowRootOf(slotId);
  if (!isManualShadowRoot(rootId) || shadowHostOf(rootId) !== parentNodeId(nodeId)) return null;
  if (shadowRootModes.get(rootId) === "closed") return null;
  const slot = nodeFor(slotId);
  return slot instanceof HTMLSlotElement ? slot : null;
}

// The slot a node is assigned to: manual assignment in a manual root, the wasm algorithm in a
// named one. https://dom.spec.whatwg.org/#dom-slotable-assignedslot
export function resolvedAssignedSlotFor(nodeId: number): HTMLSlotElement | null {
  const parentId = parentNodeId(nodeId);
  if (parentId < 0) return null;
  const rootId = domNumber(dom.shadowRootId, parentId);
  if (rootId < 0 || shadowRootModes.get(rootId) === "closed") return null;
  // A manual root never falls through to the named-slot result the wasm tree still holds.
  if (isManualShadowRoot(rootId)) return manualAssignedSlotFor(nodeId);
  const slotId = domNumber(dom.assignedSlotOf, nodeId);
  if (slotId < 0) return null;
  const slot = nodeFor(slotId);
  return slot instanceof HTMLSlotElement ? slot : null;
}

// DOM §4.9: built-in HTML elements allowed to host a shadow root.
// https://dom.spec.whatwg.org/#dom-element-attachshadow
export const SHADOW_HOST_SAFELIST = new Set([
  "article",
  "aside",
  "blockquote",
  "body",
  "div",
  "footer",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "header",
  "main",
  "nav",
  "p",
  "section",
  "span",
]);

export function isValidShadowHostName(localName: string): boolean {
  return SHADOW_HOST_SAFELIST.has(localName) || isValidCustomElementName(localName);
}

function isIterableValue(value: unknown): value is Iterable<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    typeof Reflect.get(value, Symbol.iterator) === "function"
  );
}

// HTML §4.13.3: a definition whose `disabledFeatures` contains the exact string "shadow"
// forbids attachShadow. The registry's record is private, so the constructor is read through
// get(); a customized built-in is looked up by its `is` value.
function definitionDisablesShadow(registry: object, host: Element): boolean {
  if (host.namespaceURI !== HTML_NS) return false;
  const get: unknown = Reflect.get(registry, "get");
  if (typeof get !== "function") return false;
  const lookupKey = isValidCustomElementName(host.localName)
    ? host.localName
    : (customElementIsValue.get(host) ?? host.getAttribute("is") ?? "");
  if (lookupKey === "") return false;
  const ctor: unknown = Reflect.apply(get, registry, [lookupKey]);
  if (ctor === null || (typeof ctor !== "function" && typeof ctor !== "object")) return false;
  const features: unknown = Reflect.get(ctor, "disabledFeatures");
  if (features === null || (typeof features !== "object" && typeof features !== "function")) {
    return false;
  }
  if (!isIterableValue(features)) return false;
  for (const feature of features) if (feature === "shadow") return true;
  return false;
}

Object.defineProperty(Element.prototype, "attachShadow", {
  value: function attachShadow(this: Element, opts: Idl.ShadowRootInit) {
    if (this.nodeType !== ELEMENT_NODE) {
      throw new TypeError("Illegal invocation");
    }
    const mode = opts && opts.mode;
    if (mode !== "open" && mode !== "closed") {
      throw new TypeError(
        "Failed to execute 'attachShadow' on 'Element': mode must be 'open' or 'closed'",
      );
    }
    // WebIDL dictionary conversion: the enum and the registry are read before the algorithm, so a
    // bad value throws a TypeError rather than a NotSupportedError.
    const slotAssignment = opts.slotAssignment === undefined ? "named" : opts.slotAssignment;
    if (slotAssignment !== "named" && slotAssignment !== "manual") {
      throw new TypeError(
        `Failed to execute 'attachShadow' on 'Element': The provided value '${String(slotAssignment)}' is not a valid enum value of type SlotAssignmentMode.`,
      );
    }
    const customElementRegistry = opts.customElementRegistry;
    if (
      customElementRegistry !== undefined &&
      customElementRegistry !== null &&
      typeof customElementRegistry !== "object"
    ) {
      throw new TypeError(
        "Failed to execute 'attachShadow' on 'Element': Failed to read the 'customElementRegistry' property from 'ShadowRootInit'.",
      );
    }
    if (this.namespaceURI !== HTML_NS || !isValidShadowHostName(this.localName)) {
      throw new DOMException(
        "Failed to execute 'attachShadow' on 'Element': This element does not support attachShadow",
        "NotSupportedError",
      );
    }
    const existingId = dom.shadowRootId(this._id);
    if (existingId >= 0) {
      // DOM "attach a shadow root": a declarative root with the same mode is emptied, stops
      // being declarative, and is returned. Server-rendered web components (for example
      // NumberFlow) hydrate this way.
      if (declarativeShadowRoots.has(existingId) && shadowRootModes.get(existingId) === mode) {
        const existing = shadowRootFor(existingId);
        if (existing) {
          declarativeShadowRoots.delete(existingId);
          // replaceChildren puts the adopted-stylesheet mirrors back after emptying the root.
          existing.replaceChildren();
          return existing;
        }
      }
      throw new DOMException(
        "Shadow root cannot be created on a host which already hosts a shadow root",
        "NotSupportedError",
      );
    }
    // HTML §4.13.3: a custom element whose definition disables shadow roots cannot attach one.
    const customElements: unknown = ksGlobalByKey.customElements;
    const checkDisabled =
      customElements && typeof customElements === "object"
        ? Reflect.get(customElements, Symbol.for("kitesurf.customElementDisabledFeatures"))
        : undefined;
    if (typeof checkDisabled === "function") {
      const isAttr = customElementIsValue.get(this) ?? this.getAttribute("is") ?? "";
      const isDisabled = checkDisabled as (
        localName: string,
        isAttr: string,
        feature: string,
      ) => boolean;
      if (isDisabled(this.localName, isAttr, "shadow")) {
        throw new DOMException(
          "Failed to execute 'attachShadow' on 'Element': Shadow root is disabled for this custom element",
          "NotSupportedError",
        );
      }
    }
    if (
      customElements &&
      typeof customElements === "object" &&
      definitionDisablesShadow(customElements, this)
    ) {
      throw new DOMException(
        "Failed to execute 'attachShadow' on 'Element': Shadow root is disabled for this custom element",
        "NotSupportedError",
      );
    }
    const rootId = dom.attachShadow(this._id, mode);
    if (rootId < 0) {
      throw new DOMException("Unable to attach a shadow root here", "NotSupportedError");
    }
    shadowRootModes.set(rootId, mode);
    shadowRootStates.set(rootId, { slotAssignment, registry: customElementRegistry });
    shadowRootOptions.set(rootId, {
      delegatesFocus: Boolean(opts.delegatesFocus),
      serializable: Boolean(opts.serializable),
      clonable: Boolean(opts.clonable),
    });
    try {
      // Depth 0 keeps the event small whatever the root holds; clients request its children.
      const root = dom.nodeSubtree(rootId, 0, false);
      if (root) {
        recordCdpMutation({
          kind: "shadowRootPushed",
          hostId: this._id,
          root,
        });
      }
    } catch {}
    const root = shadowRootFor(rootId);
    // nodeFor wraps a new shadow root node as a ShadowRoot; returning null
    // here was a broken invariant, as mintedNode treats one.
    if (!root)
      throw new TypeError(`dom-shim: new shadow root ${rootId} did not wrap as a ShadowRoot`);
    // DOM "attach a shadow root": the root's node document is its host's. The
    // live document has no registry entry, so only a foreign host is stamped.
    const hostOwner = this.ownerDocument;
    if (hostOwner && hostOwner !== liveDocument()) nodeOwnerDoc.set(root, hostOwner);
    return root;
  },
  writable: true,
  enumerable: true,
  configurable: true,
});

defineAttribute(Element.prototype, "shadowRoot", {
  get() {
    // Query wasm state so shadow roots survive wrapper-cache eviction.
    const rootId = dom.shadowRootId(this._id);
    if (rootId < 0) return null;
    if (shadowRootModes.get(rootId) === "closed") return null;
    return shadowRootFor(rootId);
  },
});

// `contextHost` is the element a fragment was parsed into: during parsing it is the fragment's
// root, so a template that is its direct child never gives it a shadow root.
export function applyDeclarativeShadowRoots(
  root: Pick<Idl.Document, "querySelectorAll"> & { _id?: number },
  contextHost?: number,
  preScannedTemplateIds?: readonly number[],
): void {
  const rootId = typeof root._id === "number" ? root._id : 0;
  let rawMatches: ArrayLike<number> | null = null;
  let tpls: ArrayLike<unknown> | null = null;
  if (preScannedTemplateIds !== undefined) {
    // The caller already scanned the subtree, so the raw wasm query is skipped.
    if (preScannedTemplateIds.length === 0) return;
    const wrapped: Element[] = [];
    for (const id of preScannedTemplateIds) {
      const el = nodeFor(id);
      if (isElementNode(el)) wrapped.push(el);
    }
    tpls = wrapped;
  } else {
    // Fast path: raw wasm query sees through unsettled <template> subtrees too, so if no
    // `template[shadowrootmode]` exists anywhere under root, avoid settling ordinary templates.
    if (rootId >= 0) {
      try {
        rawMatches = dom.querySelectorAllInSubtree(rootId, "template[shadowrootmode]");
      } catch {
        rawMatches = null;
      }
      if (rawMatches && rawMatches.length === 0) return;
    }
    // Blitz parses declarative shadow templates as ordinary templates.
    try {
      tpls = root.querySelectorAll("template[shadowrootmode]");
    } catch {
      tpls = null;
    }
  }
  for (let i = 0; tpls && i < tpls.length; i++) {
    // The selector returns element wrappers, though NodeList types items as Node.
    const tpl = tpls[i] as Element;
    const hostNode = tpl.parentNode;
    if (!hostNode || hostNode.nodeType !== ELEMENT_NODE) continue;
    // nodeFor wraps every element node in an HTMLElement subclass, including namespace aliases.
    const host = hostNode as HTMLElement;
    if (host._id === contextHost) continue;
    const mode = (tpl.getAttribute("shadowrootmode") || "").toLowerCase();
    if (mode !== "open" && mode !== "closed") continue;
    const slotAssignRaw = (tpl.getAttribute("shadowrootslotassignment") || "").toLowerCase();
    // A host keeps its first declared root; a later template stays an ordinary template.
    if (dom.shadowRootId(host._id) >= 0) continue;
    let shadow: Idl.ShadowRoot;
    try {
      shadow = host.attachShadow({
        mode,
        delegatesFocus: tpl.hasAttribute("shadowrootdelegatesfocus"),
        slotAssignment: slotAssignRaw === "manual" ? "manual" : "named",
        serializable: tpl.hasAttribute("shadowrootserializable"),
        clonable: tpl.hasAttribute("shadowrootclonable"),
      });
    } catch {
      continue;
    }
    const declaredId = dom.shadowRootId(host._id);
    if (declaredId >= 0) declarativeShadowRoots.add(declaredId);
    try {
      const content = tpl.content;
      while (content && content.firstChild) shadow.appendChild(content.firstChild);
      tpl.remove();
    } catch {}
    // Nested declarations become reachable only after the outer template content moves.
    applyDeclarativeShadowRoots(shadow);
  }
  // If raw matches existed beyond top-level light DOM, they sit inside ordinary <template>
  // contents. Settle only the ancestor <template>s containing a declarative shadow template.
  if (!rawMatches || rawMatches.length === 0) return;
  const tplCount = tpls ? tpls.length : 0;
  if (rawMatches.length <= tplCount) return;
  const nestedTemplates = new Set<number>();
  for (let match = 0; match < rawMatches.length; match++) {
    const matchId = rawMatches[match];
    if (matchId === undefined) continue;
    let cur = matchId;
    for (let depth = 0; depth < 256; depth++) {
      const parent = domNumber(dom.parentId, cur);
      if (parent < 0 || parent === rootId) break;
      const templateId = templateOfContent.get(parent);
      if (templateId !== undefined) nestedTemplates.add(templateId);
      else if (isTemplateElement(parent)) nestedTemplates.add(parent);
      cur = templateId ?? parent;
    }
  }
  for (const tplId of nestedTemplates) {
    try {
      applyDeclarativeShadowRoots(ensureTemplateContent(tplId));
    } catch {}
  }
}

// ----- shadow-tree queries, retargeting and clonable roots ------------------
const MAX_RETARGET_HOPS = 256;

function shadowHostOfNode(node: object): Element | null {
  const host: unknown = Reflect.get(node, "host");
  return host instanceof Element ? host : null;
}

// A shadow root wrapper, as opposed to an ordinary DocumentFragment or template content.
function isShadowRootNodeLike(
  node: { readonly nodeType: number } | null | undefined,
): node is NodeBase {
  return node?.nodeType === DOCUMENT_FRAGMENT_NODE && shadowHostOfNode(node) instanceof Element;
}

/** True when `node` currently sits inside any shadow tree (open or closed). */
export function isInShadowTree(node: NodeBase | null | undefined): boolean {
  if (!node || typeof node._id !== "number" || node._id < 0) return false;
  return containingShadowRootOf(node._id) >= 0;
}

// HTML "execute the script block": a script in a shadow tree reports no currentScript, while one
// removed from the tree before it ran is ordinary again.
export function resolveCurrentScriptForDocument(candidate: Element | null): Element | null {
  if (!candidate) return null;
  return isInShadowTree(candidate) ? null : candidate;
}

// DOM §4.2.2 retargeting, walking to the host while the node's root is not an inclusive
// ancestor of the context root. https://dom.spec.whatwg.org/#retarget
function isShadowIncludingInclusiveAncestorNode(ancestor: NodeBase, node: NodeBase): boolean {
  let cur: NodeBase | null = node;
  for (let hops = 0; cur && hops < MAX_RETARGET_HOPS; hops++) {
    if (cur === ancestor) return true;
    const parent: NodeBase | DetachedDocument | null = cur.parentNode;
    if (parent && "_id" in parent) cur = parent;
    else if (isShadowRootNodeLike(cur)) cur = shadowHostOfNode(cur);
    else return false;
  }
  return false;
}

// CSSOM View hit testing reports Text nodes and the root itself; both retarget through the host.
export function retargetHitTestElement(
  rawHit: NodeBase | null,
  contextRoot: NodeBase,
): Element | null {
  let cur = rawHit;
  if (cur?.nodeType === TEXT_NODE) {
    const parent = cur.parentNode;
    cur = parent && "_id" in parent ? parent : null;
  }
  // A text child of a shadow root has no element inside that tree, so its flat-tree parent is
  // the shadow host.
  if (cur?.nodeType === DOCUMENT_FRAGMENT_NODE) cur = shadowHostOfNode(cur) ?? cur;
  if (!(cur instanceof Element)) return null;
  let element: Element = cur;
  for (let hops = 0; hops < MAX_RETARGET_HOPS; hops++) {
    const root = element.getRootNode();
    if (!isShadowRootNodeLike(root) || isShadowIncludingInclusiveAncestorNode(root, contextRoot)) {
      return element;
    }
    const host = shadowHostOfNode(root);
    if (!host) return element;
    element = host;
  }
  return element;
}

// The element stack `elementsFromPoint` answers, deduplicated after retargeting.
export function retargetHitTestElements(
  rawHits: ReadonlyArray<NodeBase | null>,
  contextRoot: NodeBase,
): Element[] {
  const out: Element[] = [];
  const seen = new Set<Element>();
  for (const raw of rawHits) {
    const element = retargetHitTestElement(raw, contextRoot);
    if (!element || seen.has(element)) continue;
    seen.add(element);
    out.push(element);
  }
  return out;
}

// DOM §4.5 "clone a node" step 5: a clonable root is deep-cloned onto the clone whatever the
// shallow flag said. The cloned root is not declarative, so a later attachShadow can replace it.
export function cloneClonableShadowRoot(
  source: NodeBase,
  target: NodeBase,
  cloneChild: (child: NodeBase) => NodeBase | null,
): boolean {
  if (!(source instanceof Element) || !(target instanceof Element)) return false;
  const srcRootId = dom.shadowRootId(source._id);
  const opts = shadowRootOptions.get(srcRootId);
  if (srcRootId < 0 || !opts?.clonable || dom.shadowRootId(target._id) >= 0) return false;
  const state = shadowRootStates.get(srcRootId);
  const registry = state?.registry;
  const cloned = target.attachShadow({
    mode: shadowRootModes.get(srcRootId) ?? "open",
    delegatesFocus: opts.delegatesFocus,
    serializable: opts.serializable,
    clonable: true,
    slotAssignment: state?.slotAssignment ?? "named",
    ...(registry !== undefined ? { customElementRegistry: registry } : {}),
  });
  for (const child of Array.from(shadowRootFor(srcRootId)?.childNodes ?? [])) {
    const clone = cloneChild(child);
    if (clone) cloned.appendChild(clone);
  }
  return true;
}

function shadowRootFlags(rootId: number): number {
  const options = shadowRootOptions.get(rootId);
  return (
    (shadowRootModes.get(rootId) === "closed" ? 1 : 0) |
    (options?.delegatesFocus ? 2 : 0) |
    (options?.serializable ? 4 : 0) |
    (options?.clonable ? 8 : 0)
  );
}

// ----- getHTML serialization with manual shadow roots ----------------------
// The declarative template's start tag, in the HTML serialization algorithm's attribute order:
// mode, delegatesFocus, serializable, slotAssignment, clonable.
export function formatDeclarativeShadowTemplateOpenTag(rootId: number): string {
  const opts = shadowRootOptions.get(rootId);
  const mode = shadowRootModes.get(rootId) === "closed" ? "closed" : "open";
  let tag = `<template shadowrootmode="${mode}"`;
  if (opts?.delegatesFocus) tag += ` shadowrootdelegatesfocus=""`;
  if (opts?.serializable) tag += ` shadowrootserializable=""`;
  if (shadowRootStates.get(rootId)?.slotAssignment === "manual") {
    tag += ` shadowrootslotassignment="manual"`;
  }
  if (opts?.clonable) tag += ` shadowrootclonable=""`;
  return tag + ">";
}

function outerHtmlOf(nodeId: number, scriptless: boolean): string {
  return scriptless ? dom.outerHTMLWithoutScripting(nodeId) : dom.outerHTML(nodeId);
}

// The wasm serializer cannot write shadowrootslotassignment, so a manual root makes the tree
// around it walk in JS while unmarked subtrees still serialize through the wasm path.
function serializeWithManualRoots(
  target: number,
  ids: readonly number[],
  scriptless: boolean,
): string {
  const included = new Set(ids);
  const manual = new Set(ids.filter((id) => shadowRootStates.get(id)?.slotAssignment === "manual"));
  const nonManual = ids.filter((id) => !manual.has(id));
  const nonManualRoots = Uint32Array.from(nonManual);
  const flags = Uint8Array.from(nonManual, shadowRootFlags);
  const marked = new Set<number>();
  for (const rootId of manual) {
    let cur = shadowHostOf(rootId);
    while (cur >= 0 && !marked.has(cur)) {
      marked.add(cur);
      const templateId = templateOfContent.get(cur);
      if (templateId !== undefined) {
        cur = templateId;
        continue;
      }
      const parent = dom.parentId(cur);
      cur = parent >= 0 ? parent : shadowHostOf(cur);
    }
  }
  function serializeNode(nodeId: number): string {
    if (isTemplateElement(nodeId)) ensureTemplateContent(nodeId);
    const outer = outerHtmlOf(nodeId, scriptless);
    const open = outer.slice(0, outer.indexOf(">") + 1);
    const node = nodeFor(nodeId);
    if (!(node instanceof Element) || outer.length === open.length) return outer;
    const isMarked = marked.has(nodeId);
    const rootId = isMarked ? dom.shadowRootId(nodeId) : -1;
    const template =
      rootId >= 0 && included.has(rootId)
        ? formatDeclarativeShadowTemplateOpenTag(rootId) + serializeChildren(rootId) + "</template>"
        : "";
    const inner = isMarked
      ? serializeChildren(nodeId)
      : dom.getHTML(nodeId, nonManualRoots, flags, scriptless);
    return open + template + inner + `</${node.localName}>`;
  }
  function serializeChildren(parentId: number): string {
    const id = isTemplateElement(parentId) ? ensureTemplateContent(parentId)._id : parentId;
    let out = "";
    for (const childId of dom.childIds(id)) out += serializeNode(childId);
    return out;
  }
  const targetNode = nodeFor(target);
  const ownRootId = targetNode instanceof Element ? dom.shadowRootId(target) : -1;
  let out = "";
  if (ownRootId >= 0 && included.has(ownRootId)) {
    out += formatDeclarativeShadowTemplateOpenTag(ownRootId);
    out += serializeChildren(ownRootId);
    out += "</template>";
  }
  return out + serializeChildren(target);
}

// https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-gethtml
export function getHTMLOf(node: Element, options: unknown): string {
  const fail = (what: string): never => {
    throw new TypeError(`Failed to execute 'getHTML': ${what}`);
  };
  let serializable = false;
  let listed: unknown[] = [];
  if (options !== undefined && options !== null) {
    if (typeof options !== "object" && typeof options !== "function") {
      fail("The provided value is not of type 'GetHTMLOptions'.");
    }
    serializable = Boolean(Reflect.get(options, "serializableShadowRoots"));
    const roots: unknown = Reflect.get(options, "shadowRoots");
    if (roots !== undefined) {
      if (typeof roots !== "object" || roots === null || !(Symbol.iterator in roots)) {
        fail("The provided value cannot be converted to a sequence.");
      }
      listed = Array.from(roots as Iterable<unknown>);
    }
  }
  const ids: number[] = [];
  const seen = new Set<number>();
  const add = (id: number): void => {
    if (seen.has(id)) return;
    seen.add(id);
    ids.push(id);
  };
  for (const root of listed) {
    // Only a real ShadowRoot wrapper counts, so a forged id cannot reach a closed root.
    const id: unknown = typeof root === "object" && root !== null ? Reflect.get(root, "_id") : null;
    if (typeof id !== "number" || shadowRootFor(id) !== root) {
      fail("Failed to convert value to 'ShadowRoot'.");
    }
    add(id as number);
  }
  const target = isTemplateElement(node._id) ? ensureTemplateContent(node._id)._id : node._id;
  if (serializable) {
    for (const id of dom.shadowRootsIn(target)) {
      if (shadowRootOptions.get(id)?.serializable) add(id);
    }
  }
  const scriptless = inScriptlessDocument(node);
  if (ids.some((id) => shadowRootStates.get(id)?.slotAssignment === "manual")) {
    return serializeWithManualRoots(target, ids, scriptless);
  }
  const flags = Uint8Array.from(ids, shadowRootFlags);
  return dom.getHTML(target, Uint32Array.from(ids), flags, scriptless);
}

export function setHTMLUnsafeOn(node: Element, html: unknown): void {
  node.innerHTML = String(html);
  const target = isTemplateElement(node._id) ? ensureTemplateContent(node._id) : node;
  applyDeclarativeShadowRoots(target, node._id);
}

// Defaults keep the WebIDL length: getHTML takes 0 required arguments.
// setHTMLUnsafe is installed by sanitizer.ts so options.sanitizer is honoured.
Element.prototype.getHTML = function getHTML(this: Element, options: unknown = undefined): string {
  return getHTMLOf(this, options);
};
Element.prototype.setHTMLUnsafe = function setHTMLUnsafe(this: Element, html: unknown): void {
  setHTMLUnsafeOn(this, html);
};
Object.assign(Element.prototype, { moveBefore });

// ----- IDL gap installers -------------------------------------------------
// The parent wiring calls these before finalizeInterface, which then brand-checks and re-shapes
// the members. Both installers are idempotent, and install only own, enumerable members.

let shadowRootIdlGapsInstalled = false;
let templateIdlGapsInstalled = false;

/** Installs ShadowRoot's non-sanitizer IDL gaps, and manual slot assignment, on its prototype. */
export function installShadowRootIdlGaps(shadowRootProto: ShadowRootImpl): void {
  if (shadowRootIdlGapsInstalled) return;
  shadowRootIdlGapsInstalled = true;
  defineAttribute(shadowRootProto, "slotAssignment", {
    get() {
      return shadowRootStates.get(this._id)?.slotAssignment ?? "named";
    },
  });
  defineAttribute(shadowRootProto, "customElementRegistry", {
    get() {
      const state = shadowRootStates.get(this._id);
      if (state && state.registry !== undefined) return state.registry;
      return ksGlobalByKey.customElements ?? null;
    },
  });
  // model.generated.ts marks fullscreenElement lenientSetter, so idl-conformance requires a
  // setter; nothing inside a shadow root is ever fullscreen.
  defineAttribute(shadowRootProto, "fullscreenElement", {
    get() {
      return null;
    },
    set() {},
  });
  Object.assign(shadowRootProto, {
    getAnimations(this: unknown): KsAnimation[] {
      return animationsFor(this, true);
    },
  });
  installIdlHandlersOn(shadowRootProto, ["onslotchange"] as const);
}

/** Installs all eight HTMLTemplateElement IDL gaps, including the declarative shadow DOM set. */
export function installTemplateIdlGaps(templateProto: Element & Idl.HTMLTemplateElement): void {
  if (templateIdlGapsInstalled) return;
  templateIdlGapsInstalled = true;
  defineAttribute(templateProto, "content", {
    get() {
      return ensureTemplateContent(this._id);
    },
  });
  defineReflectedString(templateProto, "htmlFor", "for");
  defineReflectedEnum(templateProto, "shadowRootMode", "shadowrootmode", ["open", "closed"]);
  defineReflectedBoolean(templateProto, "shadowRootDelegatesFocus", "shadowrootdelegatesfocus");
  defineReflectedBoolean(templateProto, "shadowRootClonable", "shadowrootclonable");
  defineReflectedBoolean(templateProto, "shadowRootSerializable", "shadowrootserializable");
  defineReflectedEnum(templateProto, "shadowRootSlotAssignment", "shadowrootslotassignment", [
    "named",
    "manual",
  ]);
  defineReflectedString(
    templateProto,
    "shadowRootCustomElementRegistry",
    "shadowrootcustomelementregistry",
  );
}

export { HTMLSlotElement };

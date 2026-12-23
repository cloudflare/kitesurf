// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements shadow roots and slots plus declarative shadow-root conversion.

import { animationsFor, type KsAnimation } from "../animations.js";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "../constants.js";
import { isValidCustomElementName } from "../custom-element-registry-idl.js";
import { dispatchTrustedOnKey } from "../events/dispatch.js";
import { KsEvent } from "../events/event.js";
import { registerManualSlotScanner } from "../events/slotchange.js";
import type * as Idl from "../idl/types.generated.js";
import {
  NodeBase,
  ensureTemplateContent,
  isTemplateElement,
  type WrapperInfo,
} from "../node-base.js";
import { nodeOwnerDoc } from "../registries.js";
import { recordCdpMutation } from "../record.js";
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
import { Element, elementAttributes } from "./element.js";
import { installIdlHandlersOn } from "./event-handlers.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";
import { asciiLowercaseFast, defineAttribute } from "./reflect.js";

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
const shadowRootSlotAssignment = new Map<number, "named" | "manual">();
// The registry attachShadow({ customElementRegistry }) was given, by root id. An absent entry
// means the root reads the global registry.
const shadowRootCustomElementRegistries = new Map<number, object | null>();
// A manual-mode slot's ordered nodes, by slot id. A node that left the host or moved to another
// slot stays here until the next assign(); manualAssignedNodes filters it out.
const manualSlotNodes = new Map<number, NodeBase[]>();
// node id -> slot id, for O(1) reassignment checks and assignedSlot lookups.
const manualNodeToSlot = new Map<number, number>();
// slot id -> comma-joined effective assigned node ids, for coalescing slotchange.
const manualSlotSnapshots = new Map<number, string>();

const pendingSlotchangeSlots = new Set<number>();
let slotchangeScheduled = false;

registerDocumentResetHook(() => {
  shadowRootSlotAssignment.clear();
  shadowRootCustomElementRegistries.clear();
  manualSlotNodes.clear();
  manualNodeToSlot.clear();
  manualSlotSnapshots.clear();
  pendingSlotchangeSlots.clear();
  slotchangeScheduled = false;
});

function containingShadowRootOf(nodeId: number): number {
  try {
    return dom.containingShadowRootId(nodeId);
  } catch {
    return -1;
  }
}

function shadowHostOf(rootId: number): number {
  try {
    return dom.shadowHostId(rootId);
  } catch {
    return -1;
  }
}

function parentNodeId(nodeId: number): number {
  try {
    return dom.parentId(nodeId);
  } catch {
    return -1;
  }
}

function isManualShadowRoot(rootId: number): boolean {
  return rootId >= 0 && shadowRootSlotAssignment.get(rootId) === "manual";
}

// A manual assignment only shows while the slot sits in a manual root and the node is still a
// direct child of that root's host and has not been handed to another slot.
function manualAssignedNodes(slotId: number): NodeBase[] {
  const candidates = manualSlotNodes.get(slotId);
  if (!candidates || candidates.length === 0) return [];
  // A disconnected slot, or one in a named root, keeps its recorded nodes for a later move into
  // a manual root but reports none while it is outside one.
  const rootId = containingShadowRootOf(slotId);
  if (!isManualShadowRoot(rootId)) return [];
  const hostId = shadowHostOf(rootId);
  if (hostId < 0) return [];
  const out: NodeBase[] = [];
  for (const node of candidates) {
    if (manualNodeToSlot.get(node._id) !== slotId) continue;
    if (parentNodeId(node._id) !== hostId) continue;
    out.push(node);
  }
  return out;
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
    const outer = manualNodeToSlot.get(cur);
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
  const seen = new Set<number>();
  try {
    for (const id of dom.querySelectorAllInSubtree(rootId, "slot")) seen.add(id);
  } catch {}
  for (const id of manualSlotSnapshots.keys()) seen.add(id);
  for (const slotId of seen) {
    const prev = manualSlotSnapshots.get(slotId) ?? "";
    const next = manualSnapshot(slotId);
    if (prev === next) continue;
    manualSlotSnapshots.set(slotId, next);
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
function findFlattenedSlottables(
  slot: HTMLSlotElement,
  activeStack = new Set<number>(),
): NodeBase[] {
  // activeStack holds the ancestor slots only, so a cycle stops while sibling slots still expand.
  if (!isSlotInShadowTree(slot._id) || activeStack.has(slot._id)) return [];
  activeStack.add(slot._id);
  try {
    let slottables = directAssignedNodes(slot._id);
    if (slottables.length === 0) {
      slottables = Array.from(slot.childNodes).filter(
        (n) => n.nodeType === ELEMENT_NODE || n.nodeType === TEXT_NODE,
      );
    }

    const result: NodeBase[] = [];
    for (const node of slottables) {
      if (node instanceof HTMLSlotElement && isSlotInShadowTree(node._id)) {
        result.push(...findFlattenedSlottables(node, activeStack));
      } else {
        result.push(node);
      }
    }
    return result;
  } finally {
    activeStack.delete(slot._id);
  }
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
    const ordered = dedupeSlottables(nodes);
    const affected = new Set<number>();
    if (isManualShadowRoot(containingShadowRootOf(this._id))) affected.add(this._id);
    for (const node of ordered) {
      const previousSlotId = manualNodeToSlot.get(node._id);
      if (previousSlotId === undefined || previousSlotId === this._id) continue;
      if (isManualShadowRoot(containingShadowRootOf(previousSlotId))) affected.add(previousSlotId);
    }
    // The last reported assignment is the pre-change state; the first assign falls back to the
    // current effective one. Comparing against it is what makes slotchange coalescing exact.
    const before = new Map<number, string>();
    for (const slotId of affected) {
      before.set(slotId, manualSlotSnapshots.get(slotId) ?? manualSnapshot(slotId));
    }

    clearSlotAssignment(this._id);
    for (const node of ordered) {
      const previousSlotId = manualNodeToSlot.get(node._id);
      if (previousSlotId !== undefined && previousSlotId !== this._id) {
        detachFromSlot(previousSlotId, node._id);
      }
      manualNodeToSlot.set(node._id, this._id);
    }
    if (ordered.length > 0) manualSlotNodes.set(this._id, ordered);
    else manualSlotNodes.delete(this._id);

    for (const slotId of affected) {
      const snapshot = manualSnapshot(slotId);
      if ((before.get(slotId) ?? "") === snapshot) continue;
      manualSlotSnapshots.set(slotId, snapshot);
      scheduleSlotchange(slotId);
    }
  }
}

// An ordered set: the first occurrence of a node wins.
function dedupeSlottables(nodes: Array<NodeBase>): NodeBase[] {
  const ordered: NodeBase[] = [];
  const seen = new Set<number>();
  for (const node of nodes) {
    if (seen.has(node._id)) continue;
    seen.add(node._id);
    ordered.push(node);
  }
  return ordered;
}

// Drops a slot's recorded nodes and the reverse lookups that still point at it.
function clearSlotAssignment(slotId: number): void {
  const previous = manualSlotNodes.get(slotId);
  if (!previous) return;
  for (const node of previous) {
    if (manualNodeToSlot.get(node._id) === slotId) manualNodeToSlot.delete(node._id);
  }
}

function detachFromSlot(slotId: number, nodeId: number): void {
  const list = manualSlotNodes.get(slotId);
  if (!list) return;
  const at = list.findIndex((candidate) => candidate._id === nodeId);
  if (at >= 0) list.splice(at, 1);
  if (list.length === 0) manualSlotNodes.delete(slotId);
}

// A manual assignment takes an Element or a Text; a comment, fragment, document or plain object
// is not slottable.
function isSlottableNode(value: unknown): value is NodeBase {
  if (!(value instanceof NodeBase)) return false;
  if (typeof value._id !== "number") return false;
  return value.nodeType === ELEMENT_NODE || value.nodeType === TEXT_NODE;
}

// The slot a node was manually assigned to, when that assignment is still in effect and the root
// is open. https://dom.spec.whatwg.org/#dom-slotable-assignedslot
function manualAssignedSlotFor(nodeId: number): HTMLSlotElement | null {
  const slotId = manualNodeToSlot.get(nodeId);
  if (slotId === undefined) return null;
  const rootId = containingShadowRootOf(slotId);
  if (!isManualShadowRoot(rootId)) return null;
  if (shadowHostOf(rootId) !== parentNodeId(nodeId)) return null;
  if (shadowRootModes.get(rootId) === "closed") return null;
  const slot = nodeFor(slotId);
  return slot instanceof HTMLSlotElement ? slot : null;
}

// The slot a node is assigned to: manual assignment in a manual root, the wasm algorithm in a
// named one. https://dom.spec.whatwg.org/#dom-slotable-assignedslot
function resolvedAssignedSlotFor(nodeId: number): HTMLSlotElement | null {
  const parentId = parentNodeId(nodeId);
  if (parentId < 0) return null;
  let rootId: number;
  try {
    rootId = dom.shadowRootId(parentId);
  } catch {
    return null;
  }
  if (rootId < 0) return null;
  if (shadowRootModes.get(rootId) === "closed") return null;
  // A manual root never falls through to the named-slot result the wasm tree still holds.
  if (isManualShadowRoot(rootId)) return manualAssignedSlotFor(nodeId);
  let slotId: number;
  try {
    slotId = dom.assignedSlotOf(nodeId);
  } catch {
    return null;
  }
  if (slotId < 0) return null;
  const slot = nodeFor(slotId);
  return slot instanceof HTMLSlotElement ? slot : null;
}

// DOM §4.9: built-in HTML elements allowed to host a shadow root.
// https://dom.spec.whatwg.org/#dom-element-attachshadow
const SHADOW_HOST_SAFELIST: ReadonlySet<string> = new Set([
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

function isValidShadowHostName(localName: string): boolean {
  return SHADOW_HOST_SAFELIST.has(localName) || isValidCustomElementName(localName);
}

// ShadowRootInit.slotAssignment: an omitted member takes the "named" default.
function shadowRootSlotAssignmentFrom(value: unknown): "named" | "manual" {
  if (value === undefined || value === "named") return "named";
  if (value === "manual") return "manual";
  throw new TypeError(
    `Failed to execute 'attachShadow' on 'Element': The provided value '${String(value)}' is not a valid enum value of type SlotAssignmentMode.`,
  );
}

// ShadowRootInit.customElementRegistry: null explicitly detaches the root from every registry.
function shadowRootRegistryFrom(value: unknown): object | null | undefined {
  if (value === undefined || value === null) return value;
  if (typeof value === "object") return value;
  throw new TypeError(
    "Failed to execute 'attachShadow' on 'Element': Failed to read the 'customElementRegistry' property from 'ShadowRootInit'.",
  );
}

// The `is` value a customized built-in was created with, else its attribute, else "".
function shadowHostIsValue(host: Element): string {
  return customElementIsValue.get(host) ?? host.getAttribute("is") ?? "";
}

function isIterableValue(value: object | Function): value is Iterable<unknown> {
  return typeof Reflect.get(value, Symbol.iterator) === "function";
}

// HTML §4.13.3: a definition whose `disabledFeatures` contains the exact string "shadow"
// forbids attachShadow. The registry's record is private, so the constructor is read through
// get(); a customized built-in is looked up by its `is` value.
function definitionDisablesShadow(registry: object, host: Element): boolean {
  const get = Reflect.get(registry, "get");
  if (typeof get !== "function") return false;
  const lookupKey = isValidCustomElementName(host.localName)
    ? host.localName
    : shadowHostIsValue(host);
  if (lookupKey === "") return false;
  const ctor: unknown = Reflect.apply(get, registry, [lookupKey]);
  if (ctor === null || (typeof ctor !== "function" && typeof ctor !== "object")) return false;
  const features: unknown = Reflect.get(ctor, "disabledFeatures");
  if (features === null || features === undefined) return false;
  if (typeof features !== "object" && typeof features !== "function") return false;
  if (!isIterableValue(features)) return false;
  for (const feature of features) {
    if (feature === "shadow") return true;
  }
  return false;
}

function isShadowDisabledForHost(host: Element): boolean {
  const customElements: unknown = ksGlobalByKey.customElements;
  if (!customElements || typeof customElements !== "object") return false;
  // The host seam some embeddings install: an explicit feature query on the registry.
  const check = Reflect.get(customElements, Symbol.for("kitesurf.customElementDisabledFeatures"));
  if (typeof check === "function") {
    const disabled: unknown = Reflect.apply(check, undefined, [
      host.localName,
      shadowHostIsValue(host),
      "shadow",
    ]);
    if (disabled === true) return true;
  }
  if (host.namespaceURI !== HTML_NS) return false;
  return definitionDisablesShadow(customElements, host);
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
    const slotAssignment = shadowRootSlotAssignmentFrom(opts.slotAssignment);
    const customElementRegistry = shadowRootRegistryFrom(opts.customElementRegistry);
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
    if (isShadowDisabledForHost(this)) {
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
    shadowRootSlotAssignment.set(rootId, slotAssignment);
    if (customElementRegistry !== undefined) {
      shadowRootCustomElementRegistries.set(rootId, customElementRegistry);
    }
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
function applyDeclarativeShadowRoots(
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
    for (let i = 0; i < preScannedTemplateIds.length; i++) {
      const el = nodeFor(preScannedTemplateIds[i]);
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
  for (let i = 0; i < rawMatches.length; i++) {
    let cur = rawMatches[i];
    let outerTpl = -1;
    for (let depth = 0; depth < 256; depth++) {
      let parent: number;
      try {
        parent = dom.parentId(cur);
      } catch {
        break;
      }
      if (parent < 0 || parent === rootId) break;
      if (isTemplateElement(parent)) outerTpl = parent;
      cur = parent;
    }
    if (outerTpl >= 0) nestedTemplates.add(outerTpl);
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
  return (
    !!node && node.nodeType === DOCUMENT_FRAGMENT_NODE && shadowHostOfNode(node) instanceof Element
  );
}

/** True when `node` currently sits inside any shadow tree (open or closed). */
function isInShadowTree(node: NodeBase | null | undefined): boolean {
  if (!node || typeof node._id !== "number" || node._id < 0) return false;
  return containingShadowRootOf(node._id) >= 0;
}

// HTML "execute the script block": a script in a shadow tree reports no currentScript, while one
// removed from the tree before it ran is ordinary again.
function resolveCurrentScriptForDocument(candidate: Element | null): Element | null {
  if (!candidate) return null;
  return isInShadowTree(candidate) ? null : candidate;
}

// DOM §4.2.2 retargeting, walking to the host while the node's root is not an inclusive
// ancestor of the context root. https://dom.spec.whatwg.org/#retarget
function isShadowIncludingInclusiveAncestorNode(ancestor: NodeBase, node: NodeBase): boolean {
  let cur: NodeBase | null = node;
  for (let hops = 0; cur && hops < MAX_RETARGET_HOPS; hops++) {
    if (cur === ancestor) return true;
    const parent: NodeBase["parentNode"] = cur.parentNode;
    if (parent && "_id" in parent) {
      cur = parent;
    } else if (isShadowRootNodeLike(cur)) {
      cur = shadowHostOfNode(cur);
    } else {
      break;
    }
  }
  return false;
}

// CSSOM View hit testing reports Text nodes and the root itself; both retarget through the host.
function retargetHitTestElement(rawHit: NodeBase | null, contextRoot: NodeBase): Element | null {
  let cur: NodeBase | null = rawHit;
  if (!cur) return null;
  if (cur.nodeType === TEXT_NODE) {
    const parent: NodeBase["parentNode"] = cur.parentNode;
    cur = parent && "_id" in parent ? parent : null;
  }
  // A text child of a shadow root has no element inside that tree, so its flat-tree parent is
  // the shadow host.
  if (cur && cur.nodeType === DOCUMENT_FRAGMENT_NODE) {
    const host = shadowHostOfNode(cur);
    if (host) cur = host;
  }
  if (!(cur instanceof Element)) return null;
  let element: Element = cur;
  for (let hops = 0; hops < MAX_RETARGET_HOPS; hops++) {
    const root = element.getRootNode();
    if (!isShadowRootNodeLike(root)) return element;
    if (isShadowIncludingInclusiveAncestorNode(root, contextRoot)) return element;
    const host = shadowHostOfNode(root);
    if (!host) return element;
    element = host;
  }
  return element;
}

// The element stack `elementsFromPoint` answers, deduplicated after retargeting.
function retargetHitTestElements(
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
function cloneClonableShadowRoot(
  source: NodeBase,
  target: NodeBase,
  cloneChild: (child: NodeBase) => NodeBase | null,
): boolean {
  if (!(source instanceof Element) || !(target instanceof Element)) return false;
  const srcRootId = dom.shadowRootId(source._id);
  if (srcRootId < 0) return false;
  const opts = shadowRootOptions.get(srcRootId);
  if (!opts?.clonable) return false;
  if (dom.shadowRootId(target._id) >= 0) return false;
  const registry = shadowRootCustomElementRegistries.get(srcRootId);
  const cloned = target.attachShadow({
    mode: shadowRootModes.get(srcRootId) ?? "open",
    delegatesFocus: opts.delegatesFocus,
    serializable: opts.serializable,
    clonable: true,
    slotAssignment: shadowRootSlotAssignment.get(srcRootId) ?? "named",
    ...(registry !== undefined ? { customElementRegistry: registry } : {}),
  });
  const srcRoot = shadowRootFor(srcRootId);
  if (srcRoot) {
    for (const child of Array.from(srcRoot.childNodes)) {
      const clone = cloneChild(child);
      if (clone) cloned.appendChild(clone);
    }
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
const MAX_SERIALIZE_NODES = 100_000;

const VOID_ELEMENTS: ReadonlySet<string> = new Set([
  "area",
  "base",
  "br",
  "col",
  "embed",
  "hr",
  "img",
  "input",
  "link",
  "meta",
  "param",
  "source",
  "track",
  "wbr",
]);

const RAW_TEXT_ELEMENTS: ReadonlySet<string> = new Set([
  "script",
  "style",
  "xmp",
  "iframe",
  "noembed",
  "noframes",
  "plaintext",
]);

const ATTRIBUTE_ESCAPES: Record<string, string> = {
  "&": "&amp;",
  '"': "&quot;",
  "<": "&lt;",
  ">": "&gt;",
  "\u00a0": "&nbsp;",
};

const TEXT_ESCAPES: Record<string, string> = {
  "&": "&amp;",
  "<": "&lt;",
  ">": "&gt;",
  "\u00a0": "&nbsp;",
};

function escapeAttributeValue(value: string): string {
  return value.replace(/[&"<>\u00a0]/g, (ch) => ATTRIBUTE_ESCAPES[ch] ?? ch);
}

function escapeTextContent(value: string): string {
  return value.replace(/[&<>\u00a0]/g, (ch) => TEXT_ESCAPES[ch] ?? ch);
}

function isRawTextElement(localName: string, scriptless: boolean): boolean {
  return RAW_TEXT_ELEMENTS.has(localName) || (!scriptless && localName === "noscript");
}

interface SerializeState {
  budget: number;
  includedRootIds: ReadonlySet<number>;
  scriptless: boolean;
}

// The declarative template's start tag, in the HTML serialization algorithm's attribute order:
// mode, delegatesFocus, serializable, slotAssignment, clonable.
function formatDeclarativeShadowTemplateOpenTag(rootId: number): string {
  const opts = shadowRootOptions.get(rootId);
  const mode = shadowRootModes.get(rootId) === "closed" ? "closed" : "open";
  let tag = `<template shadowrootmode="${mode}"`;
  if (opts?.delegatesFocus) tag += ` shadowrootdelegatesfocus=""`;
  if (opts?.serializable) tag += ` shadowrootserializable=""`;
  if (shadowRootSlotAssignment.get(rootId) === "manual") {
    tag += ` shadowrootslotassignment="manual"`;
  }
  if (opts?.clonable) tag += ` shadowrootclonable=""`;
  return tag + ">";
}

function serializeNode(node: NodeBase, state: SerializeState): string {
  if (state.budget <= 0) return "";
  state.budget -= 1;
  if (node instanceof Element) return serializeElement(node, state);
  switch (node.nodeType) {
    case TEXT_NODE:
      return escapeTextContent(node.data ?? "");
    case COMMENT_NODE:
      return `<!--${node.data ?? ""}-->`;
    case PROCESSING_INSTRUCTION_NODE:
      return `<?${node.nodeName} ${node.data ?? ""}?>`;
    default:
      return "";
  }
}

function serializeElement(element: Element, state: SerializeState): string {
  const tag = element.localName;
  let out = `<${tag}`;
  for (const name of element.getAttributeNames()) {
    const value = element.getAttribute(name);
    if (value === null) continue;
    out += ` ${name}="${escapeAttributeValue(value)}"`;
  }
  out += ">";
  if (VOID_ELEMENTS.has(tag)) return out;
  // A host's declarative template comes before its light DOM children.
  out += serializeShadowTemplateOf(element, state);
  out += serializeChildrenOf(element._id, state, isRawTextElement(tag, state.scriptless));
  return out + `</${tag}>`;
}

function serializeShadowTemplateOf(element: Element, state: SerializeState): string {
  const rootId = dom.shadowRootId(element._id);
  if (rootId < 0 || !state.includedRootIds.has(rootId)) return "";
  return (
    formatDeclarativeShadowTemplateOpenTag(rootId) +
    serializeChildrenOf(rootId, state, false) +
    "</template>"
  );
}

function serializeChildrenOf(nodeId: number, state: SerializeState, rawText: boolean): string {
  const parent = nodeFor(nodeId);
  if (!parent) return "";
  // A settled template keeps its children in its content fragment.
  const children = isTemplateElement(nodeId)
    ? ensureTemplateContent(nodeId).childNodes
    : parent.childNodes;
  let out = "";
  for (let i = 0; i < children.length; i++) {
    const child = children[i];
    if (!child) continue;
    if (rawText && child.nodeType === TEXT_NODE) {
      out += child.data ?? "";
      continue;
    }
    out += serializeNode(child, state);
  }
  return out;
}

// The HTML fragment serialization algorithm over `rootNode`'s children, used when a manual shadow
// root must be written and the wasm fast path cannot express shadowrootslotassignment.
function serializeSubtreeWithShadowRoots(
  rootNode: number,
  includedRootIds: ReadonlySet<number>,
  isScriptless: boolean,
): string {
  const state: SerializeState = {
    budget: MAX_SERIALIZE_NODES,
    includedRootIds,
    scriptless: isScriptless,
  };
  const node = nodeFor(rootNode);
  if (!node) return "";
  // getHTML on a host writes that host's own root before its light DOM children.
  const ownTemplate = node instanceof Element ? serializeShadowTemplateOf(node, state) : "";
  return ownTemplate + serializeChildrenOf(rootNode, state, false);
}

// https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-gethtml
function getHTMLOf(node: Element, options: unknown): string {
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
  // The wasm serializer cannot write shadowrootslotassignment, so one manual root anywhere in
  // the set moves the whole serialization to the JS walk.
  if (ids.some((id) => shadowRootSlotAssignment.get(id) === "manual")) {
    return serializeSubtreeWithShadowRoots(target, new Set(ids), scriptless);
  }
  const flags = Uint8Array.from(ids, shadowRootFlags);
  return dom.getHTML(target, Uint32Array.from(ids), flags, scriptless);
}

// Defaults keep the WebIDL length: getHTML takes 0 required arguments.
// setHTMLUnsafe is installed by sanitizer.ts so options.sanitizer is honoured.
Element.prototype.getHTML = function getHTML(this: Element, options: unknown = undefined): string {
  return getHTMLOf(this, options);
};

// ----- IDL gap installers -------------------------------------------------
// The parent wiring calls these before finalizeInterface, which then brand-checks and re-shapes
// the members. Both installers are idempotent, and install only own, enumerable members.

function requireShadowRootId(receiver: unknown): number {
  if (receiver === null || typeof receiver !== "object") {
    throw new TypeError("Illegal invocation");
  }
  const id: unknown = Reflect.get(receiver, "_id");
  if (typeof id !== "number") throw new TypeError("Illegal invocation");
  return id;
}

function requireElement(receiver: unknown): Element {
  if (!(receiver instanceof Element)) throw new TypeError("Illegal invocation");
  return receiver;
}

function defineOwnAccessor(
  proto: object,
  name: string,
  get: (this: unknown) => unknown,
  set?: (this: unknown, value: unknown) => void,
): void {
  const current = Object.getOwnPropertyDescriptor(proto, name);
  if (current && !current.configurable) return;
  Object.defineProperty(proto, name, {
    get,
    ...(set === undefined ? {} : { set }),
    enumerable: true,
    configurable: true,
  });
}

function templateAttribute(receiver: unknown, name: string): string | null {
  return elementAttributes.get.call(requireElement(receiver), name);
}

function setTemplateAttribute(receiver: unknown, name: string, value: string): void {
  elementAttributes.set.call(requireElement(receiver), name, value);
}

function templateBooleanAttribute(receiver: unknown, name: string): boolean {
  return elementAttributes.has.call(requireElement(receiver), name);
}

function setTemplateBooleanAttribute(receiver: unknown, name: string, value: unknown): void {
  const element = requireElement(receiver);
  if (value) elementAttributes.set.call(element, name, "");
  else elementAttributes.remove.call(element, name);
}

// A reflected enumerated attribute reads its canonical keyword and stores the raw input.
// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
function templateEnumAttribute(
  receiver: unknown,
  name: string,
  keywords: ReadonlySet<string>,
): string {
  const raw = templateAttribute(receiver, name);
  if (raw === null) return "";
  const lower = asciiLowercaseFast(raw);
  return keywords.has(lower) ? lower : "";
}

const TEMPLATE_SHADOW_ROOT_MODES: ReadonlySet<string> = new Set(["open", "closed"]);
const TEMPLATE_SLOT_ASSIGNMENT_MODES: ReadonlySet<string> = new Set(["named", "manual"]);

let shadowRootIdlGapsInstalled = false;
let templateIdlGapsInstalled = false;

/** Installs ShadowRoot's non-sanitizer IDL gaps, and manual slot assignment, on its prototype. */
function installShadowRootIdlGaps(shadowRootProto: object): void {
  if (shadowRootIdlGapsInstalled) return;
  shadowRootIdlGapsInstalled = true;
  defineOwnAccessor(shadowRootProto, "slotAssignment", function (this: unknown) {
    return shadowRootSlotAssignment.get(requireShadowRootId(this)) ?? "named";
  });
  defineOwnAccessor(shadowRootProto, "customElementRegistry", function (this: unknown) {
    const id = requireShadowRootId(this);
    if (shadowRootCustomElementRegistries.has(id)) {
      return shadowRootCustomElementRegistries.get(id) ?? null;
    }
    const registry: unknown = ksGlobalByKey.customElements;
    return registry === undefined ? null : registry;
  });
  // model.generated.ts marks fullscreenElement lenientSetter, so idl-conformance requires a
  // setter; nothing inside a shadow root is ever fullscreen.
  defineOwnAccessor(
    shadowRootProto,
    "fullscreenElement",
    function (this: unknown) {
      requireShadowRootId(this);
      return null;
    },
    function (this: unknown, _value: unknown) {},
  );
  Object.defineProperty(shadowRootProto, "getAnimations", {
    value: function getAnimations(this: unknown): KsAnimation[] {
      requireShadowRootId(this);
      return animationsFor(this, true);
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });
  installIdlHandlersOn(shadowRootProto, ["onslotchange"] as const);
}

/** Installs all eight HTMLTemplateElement IDL gaps, including the declarative shadow DOM set. */
function installTemplateIdlGaps(templateProto: object): void {
  if (templateIdlGapsInstalled) return;
  templateIdlGapsInstalled = true;
  defineOwnAccessor(templateProto, "content", function (this: unknown) {
    return ensureTemplateContent(requireElement(this)._id);
  });
  defineOwnAccessor(
    templateProto,
    "htmlFor",
    function (this: unknown) {
      return templateAttribute(this, "for") ?? "";
    },
    function (this: unknown, value: unknown) {
      setTemplateAttribute(this, "for", String(value));
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootMode",
    function (this: unknown) {
      return templateEnumAttribute(this, "shadowrootmode", TEMPLATE_SHADOW_ROOT_MODES);
    },
    function (this: unknown, value: unknown) {
      setTemplateAttribute(this, "shadowrootmode", String(value));
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootDelegatesFocus",
    function (this: unknown) {
      return templateBooleanAttribute(this, "shadowrootdelegatesfocus");
    },
    function (this: unknown, value: unknown) {
      setTemplateBooleanAttribute(this, "shadowrootdelegatesfocus", value);
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootClonable",
    function (this: unknown) {
      return templateBooleanAttribute(this, "shadowrootclonable");
    },
    function (this: unknown, value: unknown) {
      setTemplateBooleanAttribute(this, "shadowrootclonable", value);
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootSerializable",
    function (this: unknown) {
      return templateBooleanAttribute(this, "shadowrootserializable");
    },
    function (this: unknown, value: unknown) {
      setTemplateBooleanAttribute(this, "shadowrootserializable", value);
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootSlotAssignment",
    function (this: unknown) {
      return templateEnumAttribute(
        this,
        "shadowrootslotassignment",
        TEMPLATE_SLOT_ASSIGNMENT_MODES,
      );
    },
    function (this: unknown, value: unknown) {
      setTemplateAttribute(this, "shadowrootslotassignment", String(value));
    },
  );
  defineOwnAccessor(
    templateProto,
    "shadowRootCustomElementRegistry",
    function (this: unknown) {
      return templateAttribute(this, "shadowrootcustomelementregistry") ?? "";
    },
    function (this: unknown, value: unknown) {
      setTemplateAttribute(this, "shadowrootcustomelementregistry", String(value));
    },
  );
}

export {
  HTMLSlotElement,
  SHADOW_HOST_SAFELIST,
  applyDeclarativeShadowRoots,
  cloneClonableShadowRoot,
  formatDeclarativeShadowTemplateOpenTag,
  getHTMLOf,
  installShadowRootIdlGaps,
  installTemplateIdlGaps,
  isInShadowTree,
  isValidShadowHostName,
  manualAssignedSlotFor,
  resolvedAssignedSlotFor,
  resolveCurrentScriptForDocument,
  retargetHitTestElement,
  retargetHitTestElements,
};

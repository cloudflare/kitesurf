// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements shadow roots and slots plus declarative shadow-root conversion.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import {
  customElementIsValue,
  declarativeShadowRoots,
  dom,
  ksGlobalByKey,
  liveDocument,
  nodeFor,
  setApplyDeclarativeShadowRoots,
  shadowRootFlags,
  shadowRootFor,
  shadowRootModes,
} from "../state.js";
import { nodeOwnerDoc } from "../registries.js";
import type { NodeBase } from "../node-base.js";
import { ELEMENT_NODE, HTML_NS, TEXT_NODE } from "../constants.js";
import { recordCdpMutation } from "../record.js";
import { scheduleSlotchangeDelivery } from "../events/slotchange.js";
import { Element } from "./element.js";
import { defineAttribute } from "./reflect.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";

// tag-attributes.ts installs name.
interface HTMLSlotElement extends Pick<Idl.HTMLSlotElement, "name"> {}

function isSlotInShadowTree(slotId: number): boolean {
  try {
    return dom.containingShadowRootId(slotId) >= 0;
  } catch {
    return false;
  }
}

// Only Element and Text are slottable. A ProcessingInstruction is backed by a text node, so
// Rust assigns it to a slot like one.
function directAssignedNodes(slotId: number): NodeBase[] {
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
  return result;
}

// Slots take their assigned nodes from the wasm DOM. A manual-assignment root's
// assign() replaces the slot's author-ordered list.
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
  // DOM §4.2.3: every argument must be an Element or Text.
  // https://dom.spec.whatwg.org/#dom-htmlslotelement-assign
  assign(...nodes: Array<Idl.Element | Idl.Text>): void {
    const ids = new Uint32Array(nodes.length);
    for (let i = 0; i < nodes.length; i++) {
      const node: unknown = nodes[i];
      const nodeType =
        typeof node === "object" && node !== null ? Reflect.get(node, "nodeType") : undefined;
      const id = typeof node === "object" && node !== null ? Reflect.get(node, "_id") : undefined;
      if (
        (nodeType !== ELEMENT_NODE && nodeType !== TEXT_NODE) ||
        typeof id !== "number" ||
        id < 0
      ) {
        throw new TypeError(
          "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not an Element or Text",
        );
      }
      ids[i] = id;
    }
    dom.assignSlot(this._id, ids);
    scheduleSlotchangeDelivery();
  }
}
// DOM §4.9: built-in HTML elements allowed to host a shadow root.
// https://dom.spec.whatwg.org/#dom-element-attachshadow
const SHADOW_HOST_SAFELIST = new Set([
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

const FORBIDDEN_CUSTOM_ELEMENT_NAMES = new Set([
  "annotation-xml",
  "color-profile",
  "font-face",
  "font-face-src",
  "font-face-uri",
  "font-face-format",
  "font-face-name",
  "missing-glyph",
]);

function isValidShadowHostName(localName: string): boolean {
  if (SHADOW_HOST_SAFELIST.has(localName)) return true;
  return (
    /^[a-z][a-z0-9._-]*-[a-z0-9._-]*$/.test(localName) &&
    !FORBIDDEN_CUSTOM_ELEMENT_NAMES.has(localName)
  );
}

// Keep attachShadow on HTMLElement because DocumentFragmentImpl extends Element.
HTMLElement.prototype.attachShadow = function (this: HTMLElement, opts) {
  const mode = opts && opts.mode;
  if (mode !== "open" && mode !== "closed") {
    throw new TypeError(
      "Failed to execute 'attachShadow' on 'Element': mode must be 'open' or 'closed'",
    );
  }
  const rawSlotAssignment = opts?.slotAssignment;
  const slotAssignment: "named" | "manual" =
    rawSlotAssignment === undefined ? "named" : rawSlotAssignment;
  if (slotAssignment !== "named" && slotAssignment !== "manual") {
    throw new TypeError(
      "Failed to execute 'attachShadow' on 'Element': slotAssignment must be 'named' or 'manual'",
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
  const rootId = dom.attachShadow(this._id, mode, slotAssignment === "manual");
  if (rootId < 0) {
    throw new DOMException("Unable to attach a shadow root here", "NotSupportedError");
  }
  shadowRootModes.set(rootId, mode);
  shadowRootFlags.set(rootId, {
    delegatesFocus: Boolean(opts?.delegatesFocus),
    clonable: Boolean(opts?.clonable),
    serializable: Boolean(opts?.serializable),
    slotAssignment,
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
};

defineAttribute(Element.prototype, "shadowRoot", {
  get() {
    // Query wasm state so shadow roots survive wrapper-cache eviction.
    const rootId = dom.shadowRootId(this._id);
    if (rootId < 0) return null;
    if (shadowRootModes.get(rootId) === "closed") return null;
    return shadowRootFor(rootId);
  },
});

export function applyDeclarativeShadowRoots(root: Pick<Idl.Document, "querySelectorAll">): void {
  // Blitz parses declarative shadow templates as ordinary templates.
  let tpls: Idl.NodeList | null = null;
  try {
    tpls = root.querySelectorAll("template[shadowrootmode]");
  } catch {
    return;
  }
  if (tpls) {
    for (let i = 0; i < tpls.length; i++) {
      // The selector returns element wrappers, though NodeList types items as Node.
      const tpl = tpls[i] as Element;
      const hostNode = tpl.parentNode;
      if (!hostNode || hostNode.nodeType !== ELEMENT_NODE) continue;
      // nodeFor wraps every element node in an HTMLElement subclass, including namespace aliases.
      const host = hostNode as HTMLElement;
      const mode = (tpl.getAttribute("shadowrootmode") || "").toLowerCase();
      if (mode !== "open" && mode !== "closed") continue;
      // A host keeps its first declared root; a later template stays an ordinary template.
      if (dom.shadowRootId(host._id) >= 0) continue;
      let shadow: Idl.ShadowRoot;
      try {
        shadow = host.attachShadow({
          mode,
          delegatesFocus: tpl.hasAttribute("shadowrootdelegatesfocus"),
          slotAssignment: "named",
          clonable: tpl.hasAttribute("shadowrootclonable"),
          serializable: tpl.hasAttribute("shadowrootserializable"),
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
  }
  // A template's content is not in the document tree, so declarations inside it are only
  // reachable by recursing into every remaining template.
  let templates: Idl.NodeList | null = null;
  try {
    templates = root.querySelectorAll("template");
  } catch {
    return;
  }
  if (!templates) return;
  for (let i = 0; i < templates.length; i++) {
    const tpl = templates[i] as Element;
    let content: Idl.DocumentFragment | null = null;
    try {
      content = tpl.content ?? null;
    } catch {
      continue;
    }
    if (content) applyDeclarativeShadowRoots(content);
  }
}

// element.ts and collections.ts call this through state to avoid an import cycle.
setApplyDeclarativeShadowRoots(applyDeclarativeShadowRoots);

export { HTMLSlotElement };

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements shadow roots and slots plus declarative shadow-root conversion.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import type { ShadowRootImpl } from "../collections.js";
import {
  customElementIsValue,
  declarativeShadowRoots,
  dom,
  ksGlobalByKey,
  liveDocument,
  manualSlotAssignments,
  nodeFor,
  serializableShadowRoots,
  shadowRootFor,
  shadowRootModes,
  shadowRootSlotAssignments,
} from "../state.js";
import { nodeOwnerDoc } from "../registries.js";
import type { NodeBase } from "../node-base.js";
import { COMMENT_NODE, ELEMENT_NODE, HTML_NS, TEXT_NODE } from "../constants.js";
import { queueManualSignalSlot } from "../events/slotchange.js";
import { escapeHtmlText } from "../util/strings.js";
import { recordCdpMutation } from "../record.js";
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
  const manual = manualSlotAssignments.get(slotId);
  const ids = manual ?? Array.from(dom.assignedNodesOf(slotId));
  return ids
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

function isManualShadowRoot(root: unknown): boolean {
  if (!root || typeof root !== "object") return false;
  const id = (root as { _id?: unknown })._id;
  return typeof id === "number" && shadowRootSlotAssignments.get(id) === "manual";
}

// Slots take their assigned nodes from the wasm DOM unless assign() replaced
// them on a manual-assignment root; that list lives in state.ts so init clears it.
class HTMLSlotElement extends HTMLElement implements Idl.HTMLSlotElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLSlotElement");
  }
  assignedNodes(options?: Idl.AssignedNodesOptions): Idl.Node[] {
    const root = this.getRootNode();
    if (isManualShadowRoot(root)) {
      if (!options?.flatten) {
        const manual = manualSlotAssignments.get(this._id);
        if (!manual) return [];
        return manual.map((id) => nodeFor(id)).filter((n): n is NodeBase => n !== null);
      }
    }
    try {
      return options?.flatten ? findFlattenedSlottables(this) : directAssignedNodes(this._id);
    } catch {
      return [];
    }
  }
  assignedElements(options?: Idl.AssignedNodesOptions): Idl.Element[] {
    return this.assignedNodes(options).filter((n): n is Idl.Element => n.nodeType === ELEMENT_NODE);
  }
  // Only a slot in a manual-assignment shadow root accepts an assignment; the
  // wasm DOM keeps named assignment, so the list is used by assignedNodes above.
  // https://html.spec.whatwg.org/#dom-slot-assign
  assign(...nodes: Array<Idl.Element | Idl.Text>): void {
    const root = this.getRootNode();
    if (!isManualShadowRoot(root)) {
      throw new DOMException(
        "assign: the slot is not in a manual-assignment shadow root",
        "NotAllowedError",
      );
    }
    const ids: number[] = [];
    const seen = new Set<number>();
    for (const node of nodes) {
      const n = node as { nodeType?: unknown; _id?: unknown };
      if (
        !n ||
        typeof n !== "object" ||
        (n.nodeType !== ELEMENT_NODE && n.nodeType !== TEXT_NODE)
      ) {
        throw new TypeError("assign: argument is not an Element or Text node");
      }
      const id = n._id;
      if (typeof id !== "number") throw new TypeError("assign: argument has no node id");
      if (seen.has(id)) continue;
      seen.add(id);
      ids.push(id);
    }
    const prev = manualSlotAssignments.get(this._id) ?? [];
    const changed = prev.length !== ids.length || prev.some((id, i) => id !== ids[i]);
    manualSlotAssignments.set(this._id, ids);
    // A node belongs to one slot: drop it from any other slot's manual list
    // before publishing this one, and signal every slot whose list changed.
    for (const [slotId, list] of manualSlotAssignments) {
      if (slotId === this._id) continue;
      const next = list.filter((id) => !seen.has(id));
      if (next.length !== list.length) {
        manualSlotAssignments.set(slotId, next);
        queueManualSignalSlot(slotId);
      }
    }
    if (changed) queueManualSignalSlot(this._id);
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

// HTML §4.13.3: valid custom element name (ASCII lowercase start, contains '-',
// no ASCII uppercase, ASCII whitespace, NUL, '/', '>', or forbidden names).
// https://html.spec.whatwg.org/#valid-custom-element-name
function isValidCustomElementName(localName: string): boolean {
  if (localName.length < 2 || FORBIDDEN_CUSTOM_ELEMENT_NAMES.has(localName)) return false;
  const first = localName.charCodeAt(0);
  if (first < 0x61 || first > 0x7a) return false;
  let hasHyphen = false;
  for (let i = 1; i < localName.length; i++) {
    const c = localName.charCodeAt(i);
    if (c === 0x2d) {
      hasHyphen = true;
    } else if (
      (c >= 0x41 && c <= 0x5a) ||
      c === 0x00 ||
      c === 0x09 ||
      c === 0x0a ||
      c === 0x0c ||
      c === 0x0d ||
      c === 0x20 ||
      c === 0x2f ||
      c === 0x3e
    ) {
      return false;
    }
  }
  return hasHyphen;
}

function isValidShadowHostName(localName: string): boolean {
  return SHADOW_HOST_SAFELIST.has(localName) || isValidCustomElementName(localName);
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
    const slotAssignment = opts && opts.slotAssignment;
    if (slotAssignment !== undefined && slotAssignment !== "named" && slotAssignment !== "manual") {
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
          if (opts.serializable === true) serializableShadowRoots.add(existingId);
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
    const rootId = dom.attachShadow(this._id, mode);
    if (rootId < 0) {
      throw new DOMException("Unable to attach a shadow root here", "NotSupportedError");
    }
    shadowRootModes.set(rootId, mode);
    shadowRootSlotAssignments.set(rootId, slotAssignment === "manual" ? "manual" : "named");
    if (opts.serializable === true) serializableShadowRoots.add(rootId);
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
      const declaredSlotAssignment = (
        tpl.getAttribute("shadowrootslotassignment") || ""
      ).toLowerCase();
      let shadow: Idl.ShadowRoot;
      try {
        shadow = host.attachShadow({
          mode,
          delegatesFocus: tpl.hasAttribute("shadowrootdelegatesfocus"),
          slotAssignment: declaredSlotAssignment === "manual" ? "manual" : "named",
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
}

// setHTMLUnsafe parses like innerHTML and then converts the declarative shadow roots it created.
// The options argument (SetHTMLUnsafeOptions.sanitizer) is not implemented: the engine has no
// Sanitizer global, so markup is parsed as-is.
// https://html.spec.whatwg.org/#dom-element-sethtmlunsafe
Object.defineProperties(Element.prototype, {
  setHTMLUnsafe: {
    configurable: true,
    writable: true,
    value: function setHTMLUnsafe(this: Element, value: unknown): void {
      // setHTMLUnsafe has no [LegacyNullToEmptyString]: null parses as "null".
      this.innerHTML = value === null ? "null" : String(value);
      applyDeclarativeShadowRoots(this);
    },
  },
});

// ShadowRootImpl is defined in collections.ts, which imports this module before the class
// exists. Install the prototype method after that class is defined instead of at module load.
export function installShadowRootPrototypeMethods(proto: object): void {
  Object.defineProperties(proto, {
    setHTMLUnsafe: {
      configurable: true,
      writable: true,
      value: function setHTMLUnsafe(this: ShadowRootImpl, value: unknown): void {
        this.innerHTML = value === null ? "null" : String(value);
        applyDeclarativeShadowRoots(this);
      },
    },
  });
}

// getHTML serializes an element's children and, when asked, the shadow roots hosted inside.
// The wasm serializer writes each element's light children; a host's start tag is recovered by
// removing the light children and end tag from its outerHTML.
type GetHTMLContext = { serializable: boolean; listed: readonly unknown[] };

function isShadowRoot(value: unknown): value is Idl.ShadowRoot {
  return (
    value !== null &&
    typeof value === "object" &&
    typeof (value as { host?: unknown }).host === "object" &&
    typeof (value as { mode?: unknown }).mode === "string"
  );
}

function shouldSerializeShadowRoot(root: ShadowRootImpl, context: GetHTMLContext): boolean {
  if (context.listed.includes(root)) return true;
  return context.serializable && root.serializable === true;
}

function serializeNode(node: Idl.Node, context: GetHTMLContext): string {
  switch (node.nodeType) {
    case ELEMENT_NODE:
      return serializeElement(node as Element, context);
    case TEXT_NODE:
      return escapeHtmlText((node as { data?: unknown }).data);
    case COMMENT_NODE:
      return "<!--" + String((node as { data?: unknown }).data ?? "") + "-->";
    default:
      return "";
  }
}

function serializeChildren(node: Pick<Idl.Node, "childNodes">, context: GetHTMLContext): string {
  let out = "";
  const children = node.childNodes;
  for (let index = 0; index < children.length; index++) {
    out += serializeNode(children[index] as Idl.Node, context);
  }
  return out;
}

function serializeElement(element: Element, context: GetHTMLContext): string {
  const outer = element.outerHTML;
  let rootId = -1;
  try {
    rootId = dom.shadowRootId(element._id);
  } catch {
    rootId = -1;
  }
  if (rootId < 0) return outer;
  const root = shadowRootFor(rootId);
  if (!root || !shouldSerializeShadowRoot(root, context)) return outer;
  const inner = element.innerHTML;
  const endTag = "</" + element.localName + ">";
  const startLength = outer.length - inner.length - endTag.length;
  if (startLength < 0) return outer;
  const startTag = outer.slice(0, startLength);
  const serializable = serializableShadowRoots.has(rootId) ? " shadowrootserializable" : "";
  const template =
    '<template shadowrootmode="' +
    root.mode +
    '"' +
    serializable +
    ">" +
    serializeChildren(root, context) +
    "</template>";
  return startTag + template + serializeChildren(element, context) + endTag;
}

function getHTML(this: Element | ShadowRootImpl, options?: Idl.GetHTMLOptions): string {
  const init = (options ?? {}) as { serializableShadowRoots?: unknown; shadowRoots?: unknown };
  const listed: unknown[] = [];
  if (init.shadowRoots !== undefined) {
    const raw = init.shadowRoots;
    if (
      raw === null ||
      typeof raw !== "object" ||
      typeof (raw as Iterable<unknown>)[Symbol.iterator] !== "function"
    ) {
      throw new TypeError("getHTML: shadowRoots is not a sequence");
    }
    for (const value of raw as Iterable<unknown>) {
      if (!isShadowRoot(value)) {
        throw new TypeError("getHTML: shadowRoots contains a value that is not a ShadowRoot");
      }
      listed.push(value);
    }
  }
  return serializeChildren(this, { serializable: init.serializableShadowRoots === true, listed });
}

Object.defineProperties(Element.prototype, {
  getHTML: {
    configurable: true,
    writable: true,
    value: getHTML,
  },
});

Object.defineProperties(ShadowRootImpl.prototype, {
  getHTML: {
    configurable: true,
    writable: true,
    value: getHTML,
  },
});

export { HTMLSlotElement };

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tests a node for an HTML element interface by its tag, for the modules that cannot import the
// interface's class: element.ts and the helpers the interface modules import sit below them
// (MODULES.md "Initialization dependencies"). The tag comes from the same key resolveElementClass
// picks the wrapper's class by, so the test and the class agree.

import { elemNs, fragmentIds } from "../registries.js";
import { ELEMENT_NODE, HTML_NS, MATHML_NS, SVG_NS } from "../constants.js";
import { NodeBase } from "../node-base.js";

// Decides which namespace an element wrapper belongs to. An HTML-parsed <svg>
// has no elemNs entry, so the identity's namespace is the only record. Only SVG
// is singled out; MathML folds into HTML because a MathML <a> is an
// HTMLAnchorElement; any other namespace keeps its identity.
export function declaredElementNamespace(
  nodeId: number,
  info: { namespaceURI?: string | null },
): string | null {
  const entry = elemNs.get(nodeId);
  const declared = entry ? entry.ns : (info.namespaceURI ?? HTML_NS);
  // Only MathML folds into HTML, because a MathML <a> is an HTMLAnchorElement.
  // Any other foreign namespace must keep its identity, or a createElementNS
  // element would be wrapped as a concrete HTML interface.
  if (declared === SVG_NS) return SVG_NS;
  if (declared === MATHML_NS) return HTML_NS;
  return declared;
}
import type { Element } from "./element.js";
import type { HTMLObjectElement } from "./embedded.js";
import type { HTMLButtonElement } from "./forms/button.js";
import type { HTMLFieldSetElement, HTMLLegendElement } from "./forms/fieldset.js";
import type { HTMLFormElement } from "./forms/form.js";
import type { HTMLInputElement } from "./forms/input.js";
import type { HTMLLabelElement } from "./forms/label.js";
import type { HTMLMeterElement, HTMLProgressElement } from "./forms/meter.js";
import type { HTMLOutputElement } from "./forms/output.js";
import type { HTMLOptGroupElement, HTMLOptionElement, HTMLSelectElement } from "./forms/select.js";
import type { HTMLTextAreaElement } from "./forms/textarea.js";
import type { HTMLBodyElement, HTMLHeadElement } from "./html-classes.js";

interface HtmlTagMap {
  body: InstanceType<typeof HTMLBodyElement>;
  button: HTMLButtonElement;
  fieldset: HTMLFieldSetElement;
  form: HTMLFormElement;
  head: InstanceType<typeof HTMLHeadElement>;
  input: HTMLInputElement;
  label: HTMLLabelElement;
  legend: HTMLLegendElement;
  meter: HTMLMeterElement;
  object: HTMLObjectElement;
  optgroup: HTMLOptGroupElement;
  option: HTMLOptionElement;
  output: HTMLOutputElement;
  progress: HTMLProgressElement;
  select: HTMLSelectElement;
  textarea: HTMLTextAreaElement;
}

// The tag resolveElementClass looks an interface up by, or null outside the HTML namespace.
// A null namespace counts as HTML there, so it does here.
function htmlInterfaceTag(
  localName: unknown,
  namespaceURI: string | null | undefined,
): string | null {
  if (namespaceURI && namespaceURI !== HTML_NS) return null;
  return String(localName || "").toLowerCase();
}

// A wrapper nodeFor built from an element node, in any namespace. That includes the
// DocumentFragment stand-ins, which extend Element too.
function isNodeBase(node: unknown): node is NodeBase {
  return (
    node !== null &&
    (typeof node === "object" || typeof node === "function") &&
    NodeBase.prototype.isPrototypeOf(node)
  );
}

function isElementWrapper(node: unknown): node is Element {
  if (!isNodeBase(node)) return false;
  const info = node._info;
  return !!info && info.nodeType === ELEMENT_NODE;
}

// The interface tag of a shim element wrapper, from the inputs nodeFor gives resolveElementClass.
// Null for anything else: parsed-document elements are not NodeBase wrappers, and a
// DocumentFragment stand-in is an element only in wasm.
function htmlTagOf(node: unknown): string | null {
  if (!isElementWrapper(node)) return null;
  const { _id, _info } = node;
  if (fragmentIds.has(_id)) return null;
  // An HTML-parsed element has no namespace entry, so its identity is the only record of an
  // <svg> subtree. `declaredElementNamespace` owns that rule; do not re-derive it here.
  const namespaceURI = declaredElementNamespace(_id, _info);
  return htmlInterfaceTag(_info.localName, namespaceURI);
}

function isHtmlTag<K extends keyof HtmlTagMap>(node: unknown, tag: K): node is HtmlTagMap[K] {
  return htmlTagOf(node) === tag;
}

interface IdLookupRoot {
  getElementById(id: string): Element | null;
}

// A document, detached document, shadow root or fragment keeps an ID map over its own tree.
function isIdLookupRoot(root: unknown): root is IdLookupRoot {
  return (
    root !== null &&
    (typeof root === "object" || typeof root === "function") &&
    typeof Reflect.get(root, "getElementById") === "function"
  );
}

// A detached element is its own root and has no ID map, so walk its subtree, root included.
function firstElementWithId(root: Element, id: string): Element | null {
  if (root.getAttribute("id") === id) return root;
  const children = root.children;
  for (let i = 0; i < children.length; i++) {
    const child = children[i];
    if (!child) continue;
    const found = firstElementWithId(child, id);
    if (found) return found;
  }
  return null;
}

// A wrapper's nodeType is the only cheap element test here; importing state.ts's isElementNode
// would pull this module into a cycle it already sits above.
function isElementRoot(root: unknown): root is Element {
  if (root === null || typeof root !== "object") return false;
  return Reflect.get(root, "nodeType") === ELEMENT_NODE;
}

// An ID reference (label for, input list, popovertarget, aria-* element reflection) names an
// element in the referring element's own tree, so a shadow or detached tree never resolves an ID
// in the document. One copy, because every caller must agree on that rule.
// https://html.spec.whatwg.org/multipage/dom.html#dom-tree
function elementWithIdInTree(owner: { getRootNode(): unknown }, id: string): Element | null {
  let root: unknown;
  try {
    root = owner.getRootNode();
  } catch {
    return null;
  }
  if (isIdLookupRoot(root)) {
    try {
      return root.getElementById(id);
    } catch {
      return null;
    }
  }
  if (isElementRoot(root)) return firstElementWithId(root, id);
  return null;
}

export { elementWithIdInTree, htmlInterfaceTag, htmlTagOf, isElementWrapper, isHtmlTag };

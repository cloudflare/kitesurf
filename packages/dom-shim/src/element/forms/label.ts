// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLLabelElement control lookup and label-to-control association.

import type * as Idl from "../../idl/types.generated.js";
import { isElementNode } from "../../state.js";
import { isLabelable } from "./labelable.js";
import { HTMLElement } from "../html-element.js";
import type { Element } from "../element.js";

// https://html.spec.whatwg.org/#the-label-element: without a `for` attribute the labelled
// control is the first labelable element in the label's subtree, in tree order.
function firstLabelableDescendant(label: HTMLLabelElement): HTMLElement | null {
  const candidates = label.querySelectorAll(
    "button, input, select, textarea, output, progress, meter",
  );
  for (const candidate of candidates) {
    if (isLabelable(candidate)) return candidate;
  }
  return null;
}

// A disconnected element has no ID map, so its tree is walked from the root, root included.
function firstDescendantOrSelfWithId(root: Element, id: string): Element | null {
  if (root.getAttribute("id") === id) return root;
  const children = root.children;
  for (let i = 0; i < children.length; i++) {
    const child = children[i];
    if (!child) continue;
    const found = firstDescendantOrSelfWithId(child, id);
    if (found) return found;
  }
  return null;
}

interface IdLookupTree {
  getElementById(id: string): Element | null;
}

// A document, detached document, shadow root or fragment keeps an ID map over its own tree.
function isIdLookupTree(root: object): root is IdLookupTree {
  return typeof Reflect.get(root, "getElementById") === "function";
}

// https://html.spec.whatwg.org/#the-label-element: `for` names an ID in the label's own tree, so
// a label in a shadow root or a detached tree never resolves an ID in the document.
function elementWithIdInTree(label: HTMLLabelElement, id: string): Element | null {
  const root = label.getRootNode();
  if (isElementNode(root)) return firstDescendantOrSelfWithId(root, id);
  if (isIdLookupTree(root)) return root.getElementById(id);
  return null;
}

class HTMLLabelElement extends HTMLElement implements Idl.HTMLLabelElement {
  get htmlFor() {
    return this.getAttribute("for") || "";
  }
  set htmlFor(v) {
    this.setAttribute("for", String(v));
  }
  get control() {
    const forId = this.getAttribute("for");
    if (forId === null) return firstLabelableDescendant(this);
    // An empty `for` names no element and does not fall back to the label's descendants.
    if (forId === "") return null;
    const el = elementWithIdInTree(this, forId);
    return isLabelable(el) ? el : null;
  }
  get form() {
    const c = this.control;
    return c ? c.form : null;
  }
}

export { HTMLLabelElement };

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLLabelElement control lookup and label-to-control association.

import type * as Idl from "../../idl/types.generated.js";
import { ksInternals } from "../../internals.js";
import { isLabelable } from "./labelable.js";
import { elementWithIdInTree } from "../html-tag.js";
import { HTMLElement } from "../html-element.js";

// https://html.spec.whatwg.org/#the-label-element: without a `for` attribute the labelled
// control is the first labelable element in the label's subtree, in tree order.
const BUILTIN_CONTROLS = "button, input, select, textarea, output, progress, meter";
function firstLabelableDescendant(label: HTMLLabelElement): HTMLElement | null {
  // A form-associated custom element is labelable too, and it can have any name.
  // Without such a class the built-in names are enough.
  const candidates = label.querySelectorAll(ksInternals.isFormAssociated ? "*" : BUILTIN_CONTROLS);
  for (const candidate of candidates) {
    if (isLabelable(candidate)) return candidate;
  }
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
    // `for` names an ID in the label's own tree, so a label in a shadow root or a detached tree
    // never resolves an ID in the document.
    const el = elementWithIdInTree(this, forId);
    return isLabelable(el) ? el : null;
  }
  get form() {
    const c = this.control;
    return c ? c.form : null;
  }
}

export { HTMLLabelElement };

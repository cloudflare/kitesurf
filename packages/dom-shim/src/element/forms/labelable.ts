// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finds labelable controls and creates their live associated-label lists.

import { makeNodeList } from "../../state.js";
import type { NodeListCls } from "../../collections.js";
import { inputTypeOf } from "./input-state.js";
import { isFormAssociated } from "./listed.js";
import { htmlTagOf, isHtmlTag } from "../html-tag.js";
import type { Element } from "../element.js";
import type { HTMLElement } from "../html-element.js";

// https://html.spec.whatwg.org/#category-label
const LABELABLE_TAGS = new Set(["button", "meter", "output", "progress", "select", "textarea"]);
// Every labelable tag maps to an HTMLElement subclass.
function isLabelable(el: unknown): el is HTMLElement {
  if (isHtmlTag(el, "input")) return inputTypeOf(el) !== "hidden";
  const tag = htmlTagOf(el);
  return (tag !== null && LABELABLE_TAGS.has(tag)) || isFormAssociated(el);
}

const labelsNodeListCache = new WeakMap<Element, NodeListCls>();

interface QueryRoot {
  querySelectorAll(selector: string): Iterable<Element>;
}

// A document, detached document, shadow root, fragment or element root queries its own subtree.
function isQueryRoot(root: object): root is QueryRoot {
  return typeof Reflect.get(root, "querySelectorAll") === "function";
}

// https://html.spec.whatwg.org/#dom-lfe-labels: the labels are the HTML label elements in the
// control's tree whose labelled control is the control, in tree order.
function computeLabelsForControl(control: Element): Element[] {
  if (!isLabelable(control)) return [];
  const root = control.getRootNode();
  if (!isQueryRoot(root)) return [];
  const labels: Element[] = [];
  // The query skips the root itself, which can be a label in a detached tree.
  if (isHtmlTag(root, "label") && root.control === control) labels.push(root);
  for (const label of root.querySelectorAll("label")) {
    if (isHtmlTag(label, "label") && label.control === control) labels.push(label);
  }
  return labels;
}

function labelsForControl(control: Element): NodeListCls {
  let nl = labelsNodeListCache.get(control);
  if (!nl) {
    nl = makeNodeList(() => computeLabelsForControl(control), null, "label");
    labelsNodeListCache.set(control, nl);
  }
  return nl;
}

export { isLabelable, labelsForControl };

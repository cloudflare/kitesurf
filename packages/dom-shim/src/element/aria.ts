// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs Element's ARIA and role attribute reflections.

import { Element } from "./element.js";
import { brandedAccessorDescriptor } from "../webidl.js";
import { brandCheckFor, defineAttribute } from "./reflect.js";
import { elementWithIdInTree } from "./html-tag.js";
import {
  clearExplicitElement,
  getExplicitElement,
  getExplicitElementList,
  setExplicitElement,
  setExplicitElementList,
} from "./explicit-elements.js";

// The generated Element IDL leaves element-reflection attributes commented out,
// so declare the properties this module installs.
declare module "./element.js" {
  interface Element {
    ariaActiveDescendantElement: Element | null;
    ariaControlsElements: ReadonlyArray<Element> | null;
    ariaDescribedByElements: ReadonlyArray<Element> | null;
    ariaDetailsElements: ReadonlyArray<Element> | null;
    ariaErrorMessageElements: ReadonlyArray<Element> | null;
    ariaFlowToElements: ReadonlyArray<Element> | null;
    ariaLabelledByElements: ReadonlyArray<Element> | null;
    ariaOwnsElements: ReadonlyArray<Element> | null;
  }
}

// The ARIA reflections Element declares.
type AriaAttribute = Extract<keyof Element, `aria${string}` | "role">;

interface AriaSpec {
  attr: string;
  keywords?: string[];
  invalidVal?: string | null;
  defaultVal?: string | null;
  nonCanon?: Record<string, string | null>;
}
// ARIA 1.3 reflects aria-* as nullable DOMStrings without enum defaults. The
// keyword defaults here follow the tentative w3c/aria#2484 proposal instead.
// https://www.w3.org/TR/wai-aria-1.3/#x6-3-2-idl-reflection-of-aria-attributes
const ariaSpecs: Array<[AriaAttribute, AriaSpec]> = [
  ["role", { attr: "role" }],
  ["ariaBrailleLabel", { attr: "aria-braillelabel" }],
  ["ariaBrailleRoleDescription", { attr: "aria-brailleroledescription" }],
  ["ariaColCount", { attr: "aria-colcount" }],
  ["ariaColIndex", { attr: "aria-colindex" }],
  ["ariaColIndexText", { attr: "aria-colindextext" }],
  ["ariaColSpan", { attr: "aria-colspan" }],
  ["ariaDescription", { attr: "aria-description" }],
  ["ariaKeyShortcuts", { attr: "aria-keyshortcuts" }],
  ["ariaLabel", { attr: "aria-label" }],
  ["ariaLevel", { attr: "aria-level" }],
  ["ariaPlaceholder", { attr: "aria-placeholder" }],
  ["ariaPosInSet", { attr: "aria-posinset" }],
  ["ariaRelevant", { attr: "aria-relevant" }],
  ["ariaRoleDescription", { attr: "aria-roledescription" }],
  ["ariaRowCount", { attr: "aria-rowcount" }],
  ["ariaRowIndex", { attr: "aria-rowindex" }],
  ["ariaRowIndexText", { attr: "aria-rowindextext" }],
  ["ariaRowSpan", { attr: "aria-rowspan" }],
  ["ariaSetSize", { attr: "aria-setsize" }],
  ["ariaValueMax", { attr: "aria-valuemax" }],
  ["ariaValueMin", { attr: "aria-valuemin" }],
  ["ariaValueNow", { attr: "aria-valuenow" }],
  ["ariaValueText", { attr: "aria-valuetext" }],
  [
    "ariaAtomic",
    {
      attr: "aria-atomic",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: null,
    },
  ],
  [
    "ariaAutoComplete",
    {
      attr: "aria-autocomplete",
      keywords: ["inline", "list", "both", "none"],
      invalidVal: "none",
      defaultVal: "none",
    },
  ],
  [
    "ariaBusy",
    {
      attr: "aria-busy",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaChecked",
    {
      attr: "aria-checked",
      keywords: ["true", "false", "mixed"],
      nonCanon: { "": null },
      invalidVal: null,
      defaultVal: null,
    },
  ],
  [
    "ariaCurrent",
    {
      attr: "aria-current",
      keywords: ["page", "step", "location", "date", "time", "true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "true",
      defaultVal: "false",
    },
  ],
  [
    "ariaDisabled",
    {
      attr: "aria-disabled",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaExpanded",
    {
      attr: "aria-expanded",
      keywords: ["true", "false"],
      nonCanon: { "": null },
      invalidVal: null,
      defaultVal: null,
    },
  ],
  [
    "ariaHasPopup",
    {
      attr: "aria-haspopup",
      keywords: ["true", "false", "menu", "dialog", "listbox", "tree", "grid"],
      invalidVal: "false",
      defaultVal: null,
    },
  ],
  [
    "ariaHidden",
    {
      attr: "aria-hidden",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaInvalid",
    {
      attr: "aria-invalid",
      keywords: ["true", "false", "spelling", "grammar"],
      nonCanon: { "": "false" },
      invalidVal: "true",
      defaultVal: "false",
    },
  ],
  [
    "ariaLive",
    {
      attr: "aria-live",
      keywords: ["polite", "assertive", "off"],
      invalidVal: "off",
      defaultVal: "off",
    },
  ],
  [
    "ariaModal",
    {
      attr: "aria-modal",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaMultiLine",
    {
      attr: "aria-multiline",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaMultiSelectable",
    {
      attr: "aria-multiselectable",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaOrientation",
    {
      attr: "aria-orientation",
      keywords: ["horizontal", "vertical"],
      nonCanon: { "": null },
      invalidVal: null,
      defaultVal: null,
    },
  ],
  [
    "ariaPressed",
    {
      attr: "aria-pressed",
      keywords: ["true", "false", "mixed"],
      nonCanon: { "": null },
      invalidVal: null,
      defaultVal: null,
    },
  ],
  [
    "ariaReadOnly",
    {
      attr: "aria-readonly",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaRequired",
    {
      attr: "aria-required",
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
      defaultVal: "false",
    },
  ],
  [
    "ariaSelected",
    {
      attr: "aria-selected",
      keywords: ["true", "false"],
      nonCanon: { "": null },
      invalidVal: null,
      defaultVal: null,
    },
  ],
  [
    "ariaSort",
    {
      attr: "aria-sort",
      keywords: ["ascending", "descending", "other", "none"],
      invalidVal: "none",
      defaultVal: "none",
    },
  ],
];
function reflectAriaEnum(this: Element, spec: AriaSpec): string | null {
  if (!spec.keywords) {
    return this.hasAttribute(spec.attr) ? this.getAttribute(spec.attr) : null;
  }
  // ARIA 1.3 reflects every aria-* IDL attribute as nullable: a missing
  // content attribute is null, not the enumerated keyword's default.
  // https://www.w3.org/TR/wai-aria-1.3/#x6-3-2-idl-reflection-of-aria-attributes
  if (!this.hasAttribute(spec.attr)) return null;
  const raw = String(this.getAttribute(spec.attr) ?? "");
  if (spec.nonCanon && Object.prototype.hasOwnProperty.call(spec.nonCanon, raw)) {
    return spec.nonCanon[raw];
  }
  const lower = raw.toLowerCase();
  for (const kw of spec.keywords) {
    if (kw === lower) return kw;
  }
  return spec.invalidVal ?? null;
}
const ariaCheck = brandCheckFor(Element.prototype);
const ariaDescs: PropertyDescriptorMap = {};
for (const [idl, spec] of ariaSpecs) {
  ariaDescs[idl] = brandedAccessorDescriptor(
    idl,
    function (this: unknown): string | null {
      if (!ariaCheck(this)) throw new TypeError("Illegal invocation");
      return reflectAriaEnum.call(this as Element, spec);
    },
    function (this: unknown, value: unknown): void {
      if (!ariaCheck(this)) throw new TypeError("Illegal invocation");
      if (value === null || value === undefined) {
        (this as Element).removeAttribute(spec.attr);
      } else {
        (this as Element).setAttribute(spec.attr, String(value));
      }
    },
  );
}
Object.defineProperties(Element.prototype, ariaDescs);

function treeRootOf(element: Element): object {
  return element.getRootNode();
}

// A reference may point into the same tree or a shadow-including ancestor tree
// (a "lighter" scope); a descendant shadow tree is out of scope.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isInValidScope(referrer: Element, referenced: Element): boolean {
  const referencedRoot = treeRootOf(referenced);
  let root: object = treeRootOf(referrer);
  for (let hops = 0; hops < 64; hops++) {
    if (root === referencedRoot) return true;
    const host = Reflect.get(root, "host");
    if (!(host instanceof Element)) return false;
    root = treeRootOf(host);
  }
  return false;
}

interface ListCacheEntry {
  source: ReadonlyArray<Element> | null;
  attribute: string | null;
  signature: string;
  value: ReadonlyArray<Element>;
}
// The explicit list cache is keyed by attribute: one element holds several element-list
// reflections, and each keeps its own resolved array.
const listCache = new WeakMap<Element, Map<string, ListCacheEntry>>();

function reflectElement(this: Element, attribute: string): Element | null {
  const explicit = getExplicitElement(this, attribute);
  if (explicit) {
    // Element's attribute steps clear the reference, so a non-empty attribute here came
    // through a path they do not cover, such as an Attr node write.
    if (this.getAttribute(attribute) === "") {
      return isInValidScope(this, explicit) ? explicit : null;
    }
    clearExplicitElement(this, attribute);
  }
  const id = this.getAttribute(attribute);
  if (id === null) return null;
  const first = id.split(/[\t\n\f\r ]+/).find(Boolean);
  return first ? elementWithIdInTree(this, first) : null;
}

function setElement(this: Element, attribute: string, value: Element | null): void {
  const candidate: unknown = value;
  if (candidate == null) {
    clearExplicitElement(this, attribute);
    this.removeAttribute(attribute);
    return;
  }
  if (!(candidate instanceof Element)) {
    throw new TypeError(
      "Failed to set the '" + attribute + "' property: value must be an Element or null",
    );
  }
  // Element reflection always clears the content attribute, even when the
  // referenced element has an ID that would resolve back to it. Write it first:
  // Element's attribute steps clear the explicit reference for that attribute.
  this.setAttribute(attribute, "");
  setExplicitElement(this, attribute, candidate);
}

function isObjectLike(value: unknown): value is object {
  return value !== null && typeof value === "object";
}

function toElementSequence(value: ReadonlyArray<Element>): Element[] {
  if (!isObjectLike(value)) {
    throw new TypeError("Failed to set the element list property: value must be a sequence");
  }
  const iterator = Reflect.get(value, Symbol.iterator);
  if (typeof iterator !== "function") {
    throw new TypeError("Failed to set the element list property: value must be a sequence");
  }
  const items = Array.from(value);
  const elements: Element[] = [];
  for (const item of items) {
    if (!(item instanceof Element)) {
      throw new TypeError("Failed to set the element list property: items must be Elements");
    }
    elements.push(item);
  }
  return elements;
}

function listSignature(elements: ReadonlyArray<Element>): string {
  let signature = "";
  for (const element of elements) signature += element._id + ",";
  return signature;
}

function reflectElementList(this: Element, attribute: string): ReadonlyArray<Element> | null {
  let explicit = getExplicitElementList(this, attribute) ?? null;
  const attributeValue = this.getAttribute(attribute);
  if (explicit !== null && attributeValue !== "") {
    // Element's attribute steps clear the reference, so a non-empty attribute here came
    // through a path they do not cover, such as an Attr node write.
    clearExplicitElement(this, attribute);
    explicit = null;
  }
  let resolved: ReadonlyArray<Element>;
  if (explicit !== null) {
    resolved = explicit.filter((element) => isInValidScope(this, element));
  } else if (attributeValue !== null) {
    const out: Element[] = [];
    for (const id of attributeValue.split(/[\t\n\f\r ]+/)) {
      if (!id) continue;
      const element = elementWithIdInTree(this, id);
      if (element) out.push(element);
    }
    resolved = out;
  } else {
    return null;
  }

  const signature = listSignature(resolved);
  const cached = listCache.get(this)?.get(attribute);
  if (
    cached &&
    cached.source === explicit &&
    cached.attribute === attributeValue &&
    cached.signature === signature
  ) {
    return cached.value;
  }
  const value = Object.freeze(resolved);
  let byAttribute = listCache.get(this);
  if (!byAttribute) {
    byAttribute = new Map();
    listCache.set(this, byAttribute);
  }
  byAttribute.set(attribute, { source: explicit, attribute: attributeValue, signature, value });
  return value;
}

function setElementList(
  this: Element,
  attribute: string,
  value: ReadonlyArray<Element> | null,
): void {
  if (value === null) {
    clearExplicitElement(this, attribute);
    this.removeAttribute(attribute);
    return;
  }
  const elements = toElementSequence(value);
  // Element-list reflection always clears the content attribute. Write it first:
  // Element's attribute steps clear the explicit reference for that attribute.
  this.setAttribute(attribute, "");
  if (elements.length === 0) return;
  setExplicitElementList(this, attribute, elements);
}

for (const [property, attribute] of [
  ["ariaActiveDescendantElement", "aria-activedescendant"],
] as const) {
  defineAttribute(Element.prototype, property, {
    get(this: Element) {
      return reflectElement.call(this, attribute);
    },
    set(this: Element, value) {
      setElement.call(this, attribute, value);
    },
  });
}

for (const [property, attribute] of [
  ["ariaControlsElements", "aria-controls"],
  ["ariaDescribedByElements", "aria-describedby"],
  ["ariaDetailsElements", "aria-details"],
  ["ariaErrorMessageElements", "aria-errormessage"],
  ["ariaFlowToElements", "aria-flowto"],
  ["ariaLabelledByElements", "aria-labelledby"],
  ["ariaOwnsElements", "aria-owns"],
] as const) {
  defineAttribute(Element.prototype, property, {
    get(this: Element) {
      return reflectElementList.call(this, attribute);
    },
    set(this: Element, value) {
      setElementList.call(this, attribute, value);
    },
  });
}

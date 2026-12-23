// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs Element's ARIA and role attribute reflections.

import { registerDocumentResetHook } from "../state.js";
import { Element } from "./element.js";
import { asciiLowercaseFast, defineAttribute } from "./reflect.js";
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
    ariaActionsElements: ReadonlyArray<Element> | null;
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
  keywords: string[];
  invalidVal?: string | null;
  nonCanon?: Record<string, string | null>;
}
// ARIA 1.3 reflects aria-* as nullable DOMStrings: a missing content attribute
// is null, not a keyword default. Keyword canonicalization and invalid-value
// fallbacks follow the WAI-ARIA 1.3 reflection table.
// https://www.w3.org/TR/wai-aria-1.3/#x6-3-2-idl-reflection-of-aria-attributes
const ariaSpecs: Array<[AriaAttribute, AriaSpec?]> = [
  ["role"],
  ["ariaBrailleLabel"],
  ["ariaBrailleRoleDescription"],
  ["ariaColCount"],
  ["ariaColIndex"],
  ["ariaColIndexText"],
  ["ariaColSpan"],
  ["ariaDescription"],
  ["ariaKeyShortcuts"],
  ["ariaLabel"],
  ["ariaLevel"],
  ["ariaPlaceholder"],
  ["ariaPosInSet"],
  ["ariaRelevant"],
  ["ariaRoleDescription"],
  ["ariaRowCount"],
  ["ariaRowIndex"],
  ["ariaRowIndexText"],
  ["ariaRowSpan"],
  ["ariaSetSize"],
  ["ariaValueMax"],
  ["ariaValueMin"],
  ["ariaValueNow"],
  ["ariaValueText"],
  [
    "ariaAtomic",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaAutoComplete",
    {
      keywords: ["inline", "list", "both", "none"],
      invalidVal: "none",
    },
  ],
  [
    "ariaBusy",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaChecked",
    {
      keywords: ["true", "false", "mixed"],
      nonCanon: { "": null },
      invalidVal: null,
    },
  ],
  [
    "ariaCurrent",
    {
      keywords: ["page", "step", "location", "date", "time", "true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "true",
    },
  ],
  [
    "ariaDisabled",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaExpanded",
    {
      keywords: ["true", "false"],
      nonCanon: { "": null },
      invalidVal: null,
    },
  ],
  [
    "ariaHasPopup",
    {
      keywords: ["true", "false", "menu", "dialog", "listbox", "tree", "grid"],
      invalidVal: "false",
    },
  ],
  [
    "ariaHidden",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaInvalid",
    {
      keywords: ["true", "false", "spelling", "grammar"],
      nonCanon: { "": "false" },
      invalidVal: "true",
    },
  ],
  [
    "ariaLive",
    {
      keywords: ["polite", "assertive", "off"],
      invalidVal: "off",
    },
  ],
  [
    "ariaModal",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaMultiLine",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaMultiSelectable",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaOrientation",
    {
      keywords: ["horizontal", "vertical"],
      nonCanon: { "": null },
      invalidVal: null,
    },
  ],
  [
    "ariaPressed",
    {
      keywords: ["true", "false", "mixed"],
      nonCanon: { "": null },
      invalidVal: null,
    },
  ],
  [
    "ariaReadOnly",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaRequired",
    {
      keywords: ["true", "false"],
      nonCanon: { "": "false" },
      invalidVal: "false",
    },
  ],
  [
    "ariaSelected",
    {
      keywords: ["true", "false"],
      nonCanon: { "": null },
      invalidVal: null,
    },
  ],
  [
    "ariaSort",
    {
      keywords: ["ascending", "descending", "other", "none"],
      invalidVal: "none",
    },
  ],
];
function resolveEnumeratedAriaValue(spec: AriaSpec, raw: string): string | null {
  if (spec.nonCanon && Object.prototype.hasOwnProperty.call(spec.nonCanon, raw)) {
    return spec.nonCanon[raw] ?? null;
  }
  const lower = asciiLowercaseFast(raw);
  for (const keyword of spec.keywords) {
    if (keyword === lower) return keyword;
  }
  return spec.invalidVal ?? null;
}

function reflectAriaEnum(this: Element, attr: string, spec?: AriaSpec): string | null {
  if (spec === undefined) {
    return this.hasAttribute(attr) ? this.getAttribute(attr) : null;
  }
  // ARIA 1.3 reflects every aria-* IDL attribute as nullable: a missing
  // content attribute is null, not the enumerated keyword's default.
  // https://www.w3.org/TR/wai-aria-1.3/#x6-3-2-idl-reflection-of-aria-attributes
  if (!this.hasAttribute(attr)) return null;
  return resolveEnumeratedAriaValue(spec, String(this.getAttribute(attr) ?? ""));
}
// The content attribute is the hyphenated form of the IDL name: "aria-autocomplete"
// reflects as ariaAutoComplete. "role" is the one attribute without the prefix.
function ariaContentAttribute(idl: AriaAttribute): string {
  return idl === "role" ? "role" : `aria-${asciiLowercaseFast(idl.slice(4))}`;
}
for (const [idl, spec] of ariaSpecs) {
  const attr = ariaContentAttribute(idl);
  defineAttribute(Element.prototype, idl, {
    get() {
      return reflectAriaEnum.call(this, attr, spec);
    },
    set(value) {
      if (value === null || value === undefined) {
        this.removeAttribute(attr);
      } else {
        this.setAttribute(attr, String(value));
      }
    },
  });
}

// Bounds the shadow-including ancestor walk.
const MAX_ANCESTOR_HOPS = 256;

// A reference may point into the same tree or a shadow-including ancestor tree
// (a "lighter" scope); a descendant shadow tree is out of scope.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isInValidScope(referrer: Element, referenced: Element): boolean {
  const referencedRoot = referenced.getRootNode();
  let root: object = referrer.getRootNode();
  for (let hops = 0; hops < MAX_ANCESTOR_HOPS; hops++) {
    if (root === referencedRoot) return true;
    const host: object | null = Reflect.get(root, "host");
    if (!(host instanceof Element)) return false;
    const nextRoot = host.getRootNode();
    // A malformed host cycle would otherwise spin to the hop cap.
    if (nextRoot === root) return false;
    root = nextRoot;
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
let listCache = new WeakMap<Element, Map<string, ListCacheEntry>>();

registerDocumentResetHook(() => {
  // A new document reuses node ids, so resolved arrays must not answer for it.
  listCache = new WeakMap();
});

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
  // Single-element reflection looks up the exact ID; only element lists split
  // on ASCII whitespace.
  // https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
  const id = this.getAttribute(attribute);
  if (id === null || id === "") return null;
  return elementWithIdInTree(this, id);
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
  value: ReadonlyArray<Element> | null | undefined,
): void {
  // WebIDL converts null and undefined to the empty nullable value, which clears.
  if (value === null || value === undefined) {
    clearExplicitElement(this, attribute);
    this.removeAttribute(attribute);
    listCache.get(this)?.delete(attribute);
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
  ["ariaActionsElements", "aria-actions"],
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

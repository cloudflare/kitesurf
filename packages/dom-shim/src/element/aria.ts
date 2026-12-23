// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs Element's ARIA and role attribute reflections, and computes HTML-AAM
// implicit roles and Accname 1.2 accessible names.

import { ELEMENT_NODE, HTML_NS, TEXT_NODE } from "../constants.js";
import type { NodeBase } from "../node-base.js";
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
function resolveEnumeratedAriaValue(spec: AriaSpec, raw: string): string | null {
  if (spec.nonCanon && Object.prototype.hasOwnProperty.call(spec.nonCanon, raw)) {
    return spec.nonCanon[raw];
  }
  const lower = asciiLowercaseFast(raw);
  for (const keyword of spec.keywords ?? []) {
    if (keyword === lower) return keyword;
  }
  return spec.invalidVal ?? null;
}

function reflectAriaEnum(this: Element, spec: AriaSpec): string | null {
  if (!spec.keywords) {
    return this.hasAttribute(spec.attr) ? this.getAttribute(spec.attr) : null;
  }
  // ARIA 1.3 reflects every aria-* IDL attribute as nullable: a missing
  // content attribute is null, not the enumerated keyword's default.
  // https://www.w3.org/TR/wai-aria-1.3/#x6-3-2-idl-reflection-of-aria-attributes
  if (!this.hasAttribute(spec.attr)) return null;
  return resolveEnumeratedAriaValue(spec, String(this.getAttribute(spec.attr) ?? ""));
}
for (const [idl, spec] of ariaSpecs) {
  defineAttribute(Element.prototype, idl, {
    get() {
      return reflectAriaEnum.call(this, spec);
    },
    set(value) {
      if (value === null || value === undefined) {
        this.removeAttribute(spec.attr);
      } else {
        this.setAttribute(spec.attr, String(value));
      }
    },
  });
}

function treeRootOf(element: Element): object {
  return element.getRootNode();
}

// An ancestor walk bound for the contextual HTML-AAM roles and label collection.
const MAX_ANCESTOR_HOPS = 256;

// A reference may point into the same tree or a shadow-including ancestor tree
// (a "lighter" scope); a descendant shadow tree is out of scope.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isInValidScope(referrer: Element, referenced: Element): boolean {
  const referencedRoot = treeRootOf(referenced);
  let root: object = treeRootOf(referrer);
  for (let hops = 0; hops < MAX_ANCESTOR_HOPS; hops++) {
    if (root === referencedRoot) return true;
    const host: object | null = Reflect.get(root, "host");
    if (!(host instanceof Element)) return false;
    const nextRoot = treeRootOf(host);
    // A malformed host cycle would otherwise spin to the hop cap.
    if (nextRoot === root) return false;
    root = nextRoot;
  }
  return false;
}

/**
 * Checks whether `referenced` is in the same tree or a shadow-including ancestor tree.
 */
export function isAriaElementInValidScope(referrer: Element, referenced: Element): boolean {
  return isInValidScope(referrer, referenced);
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

// --- Enumerated ARIA values (w3c/aria#2484 defaults) ---

export type EnumeratedAriaProperty =
  | "ariaAtomic"
  | "ariaAutoComplete"
  | "ariaBusy"
  | "ariaChecked"
  | "ariaCurrent"
  | "ariaDisabled"
  | "ariaExpanded"
  | "ariaHasPopup"
  | "ariaHidden"
  | "ariaInvalid"
  | "ariaLive"
  | "ariaModal"
  | "ariaMultiLine"
  | "ariaMultiSelectable"
  | "ariaOrientation"
  | "ariaPressed"
  | "ariaReadOnly"
  | "ariaRequired"
  | "ariaSelected"
  | "ariaSort";

export interface AccnameOptions {
  /**
   * Visibility predicate, such as a computed `display: none` check. Defaults to
   * the `hidden` attribute, `aria-hidden="true"`, and inline `style` hiding.
   */
  isHidden?: (element: Element) => boolean;
}

function findAriaSpec(property: EnumeratedAriaProperty): AriaSpec | undefined {
  for (const [name, spec] of ariaSpecs) {
    if (name === property) return spec;
  }
  return undefined;
}

/** Resolves an enumerated ARIA attribute per w3c/aria#2484, including its default when absent. */
export function getEnumeratedAriaValue(
  element: Element,
  property: EnumeratedAriaProperty,
): string | null {
  const spec = findAriaSpec(property);
  if (spec === undefined) return null;
  if (!element.hasAttribute(spec.attr)) return spec.defaultVal ?? null;
  return resolveEnumeratedAriaValue(spec, String(element.getAttribute(spec.attr) ?? ""));
}

// --- HTML-AAM implicit roles and WAI-ARIA explicit role resolution ---

const VALID_CONCRETE_ROLES: ReadonlySet<string> = new Set([
  "alert",
  "alertdialog",
  "application",
  "article",
  "banner",
  "blockquote",
  "button",
  "caption",
  "cell",
  "checkbox",
  "code",
  "columnheader",
  "combobox",
  "complementary",
  "contentinfo",
  "definition",
  "deletion",
  "dialog",
  "document",
  "emphasis",
  "feed",
  "figure",
  "form",
  "generic",
  "grid",
  "gridcell",
  "group",
  "heading",
  "image",
  "insertion",
  "link",
  "list",
  "listbox",
  "listitem",
  "log",
  "main",
  "mark",
  "marquee",
  "math",
  "menu",
  "menubar",
  "menuitem",
  "menuitemcheckbox",
  "menuitemradio",
  "meter",
  "navigation",
  "none",
  "note",
  "option",
  "paragraph",
  "presentation",
  "progressbar",
  "radio",
  "radiogroup",
  "region",
  "row",
  "rowgroup",
  "rowheader",
  "scrollbar",
  "search",
  "searchbox",
  "separator",
  "slider",
  "spinbutton",
  "status",
  "strong",
  "subscript",
  "suggestion",
  "superscript",
  "switch",
  "tab",
  "table",
  "tablist",
  "tabpanel",
  "term",
  "textbox",
  "time",
  "timer",
  "toolbar",
  "tooltip",
  "tree",
  "treegrid",
  "treeitem",
]);

// Abstract roles are absent from the concrete set, so token fallback skips them.
const SYNONYM_ROLES: ReadonlyMap<string, string> = new Map([
  ["img", "image"],
  ["directory", "list"],
]);

const IMPLICIT_ROLE_BY_TAG: Readonly<Record<string, string>> = {
  address: "group",
  article: "article",
  blockquote: "blockquote",
  button: "button",
  caption: "caption",
  code: "code",
  dd: "definition",
  del: "deletion",
  details: "group",
  dfn: "term",
  dialog: "dialog",
  dt: "term",
  em: "emphasis",
  fieldset: "group",
  figure: "figure",
  h1: "heading",
  h2: "heading",
  h3: "heading",
  h4: "heading",
  h5: "heading",
  h6: "heading",
  hgroup: "group",
  hr: "separator",
  ins: "insertion",
  li: "listitem",
  main: "main",
  mark: "mark",
  math: "math",
  menu: "list",
  meter: "meter",
  nav: "navigation",
  ol: "list",
  optgroup: "group",
  option: "option",
  output: "status",
  p: "paragraph",
  progress: "progressbar",
  search: "search",
  strong: "strong",
  sub: "subscript",
  summary: "button",
  sup: "superscript",
  table: "table",
  tbody: "rowgroup",
  tfoot: "rowgroup",
  thead: "rowgroup",
  textarea: "textbox",
  time: "time",
  tr: "row",
  ul: "list",
  b: "generic",
  bdi: "generic",
  bdo: "generic",
  data: "generic",
  div: "generic",
  i: "generic",
  pre: "generic",
  q: "generic",
  samp: "generic",
  small: "generic",
  span: "generic",
  u: "generic",
};

const SECTIONING_CONTENT_TAGS: ReadonlySet<string> = new Set([
  "article",
  "aside",
  "nav",
  "section",
]);
const LANDMARK_SECTIONING_TAGS: ReadonlySet<string> = new Set([
  "article",
  "aside",
  "main",
  "nav",
  "section",
]);

// The global ARIA attributes whose presence defeats role="none"/"presentation".
const GLOBAL_ARIA_ATTRIBUTES: ReadonlyArray<string> = [
  "aria-label",
  "aria-labelledby",
  "aria-describedby",
  "aria-details",
  "aria-description",
  "aria-keyshortcuts",
  "aria-roledescription",
  "aria-live",
  "aria-atomic",
  "aria-busy",
  "aria-controls",
  "aria-current",
  "aria-flowto",
  "aria-haspopup",
  "aria-owns",
  "aria-relevant",
  "aria-braillelabel",
  "aria-brailleroledescription",
];

function htmlTagOf(element: Element): string {
  if (element.namespaceURI !== HTML_NS) return "";
  return asciiLowercaseFast(element.localName);
}

function normalizeWhitespace(value: string): string {
  return value.replace(/[\t\n\f\r ]+/g, " ").trim();
}

function attributeText(element: Element, name: string): string {
  return normalizeWhitespace(element.getAttribute(name) ?? "");
}

function ancestorElements(element: Element): Element[] {
  const out: Element[] = [];
  let parent = element.parentElement;
  for (let hops = 0; parent !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    out.push(parent);
    parent = parent.parentElement;
  }
  return out;
}

function childElements(element: Element): Element[] {
  return Array.from(element.children);
}

function hasAncestorTag(element: Element, tags: ReadonlySet<string>): boolean {
  for (const ancestor of ancestorElements(element)) {
    if (tags.has(htmlTagOf(ancestor))) return true;
  }
  return false;
}

function descendantElements(root: Element): Element[] {
  const out: Element[] = [];
  const pending = childElements(root);
  for (let index = 0; index < pending.length && out.length < MAX_ACCNAME_NODES; index++) {
    const next = pending[index];
    if (next === undefined) break;
    out.push(next);
    for (const child of childElements(next)) pending.push(child);
  }
  return out;
}

function roleTokens(element: Element): string[] {
  const raw = element.getAttribute("role");
  if (raw === null) return [];
  return raw
    .split(/[\t\n\f\r ]+/)
    .filter(Boolean)
    .map((token) => asciiLowercaseFast(token));
}

function firstExplicitRole(element: Element): string | null {
  for (const token of roleTokens(element)) {
    const synonym = SYNONYM_ROLES.get(token);
    if (synonym !== undefined) return synonym;
    if (VALID_CONCRETE_ROLES.has(token)) return token;
  }
  return null;
}

function isFocusable(element: Element): boolean {
  const tabindex = element.getAttribute("tabindex");
  if (tabindex !== null && /^[\t\n\f\r ]*[+-]?\d+[\t\n\f\r ]*$/.test(tabindex)) return true;
  switch (htmlTagOf(element)) {
    case "button":
    case "select":
    case "textarea":
    case "summary":
      return true;
    case "a":
    case "area":
      return element.hasAttribute("href");
    case "input":
      return asciiLowercaseFast(element.getAttribute("type") ?? "text") !== "hidden";
    default:
      return false;
  }
}

function hasPresentationalRoleConflict(element: Element): boolean {
  if (isFocusable(element)) return true;
  for (const name of GLOBAL_ARIA_ATTRIBUTES) {
    if (element.hasAttribute(name)) return true;
  }
  return element.ariaLabelledByElements !== null || element.ariaDescribedByElements !== null;
}

function implicitImageRole(element: Element, isHidden: (target: Element) => boolean): string {
  const alt = element.getAttribute("alt");
  if (alt !== null && alt === "") {
    // title alone does not rescue alt=""; an ARIA name does.
    return hasAuthorName(element, isHidden) ? "image" : "none";
  }
  return "image";
}

function implicitAsideRole(element: Element, isHidden: (target: Element) => boolean): string {
  if (!hasAncestorTag(element, SECTIONING_CONTENT_TAGS)) return "complementary";
  return hasAuthorName(element, isHidden) ? "complementary" : "generic";
}

function implicitInputRole(element: Element): string {
  const type = asciiLowercaseFast(element.getAttribute("type") ?? "text");
  switch (type) {
    case "hidden":
      return "";
    case "button":
    case "image":
    case "reset":
    case "submit":
      return "button";
    case "checkbox":
      return element.hasAttribute("switch") ? "switch" : "checkbox";
    case "radio":
      return "radio";
    case "range":
      return "slider";
    case "number":
      return "spinbutton";
    case "search":
      return element.hasAttribute("list") ? "combobox" : "searchbox";
    default:
      return element.hasAttribute("list") ? "combobox" : "textbox";
  }
}

function implicitSelectRole(element: Element): string {
  if (element.hasAttribute("multiple")) return "listbox";
  const size = Number(element.getAttribute("size"));
  return Number.isFinite(size) && size > 1 ? "listbox" : "combobox";
}

function implicitCellRole(element: Element): string {
  for (const ancestor of ancestorElements(element)) {
    if (htmlTagOf(ancestor) !== "table") continue;
    const role = firstExplicitRole(ancestor);
    return role === "grid" || role === "treegrid" ? "gridcell" : "cell";
  }
  return "cell";
}

function implicitHeaderCellRole(element: Element): string {
  const scope = asciiLowercaseFast(element.getAttribute("scope") ?? "");
  return scope === "row" || scope === "rowgroup" ? "rowheader" : "columnheader";
}

/** Computes the HTML-AAM 1.0 implicit ARIA role for `element`, or "" when unmapped. */
export function computeImplicitRole(element: Element, options?: AccnameOptions): string {
  const tag = htmlTagOf(element);
  if (tag === "") return "";
  const isHidden = options?.isHidden ?? defaultAccnameHidden;
  switch (tag) {
    case "a":
    case "area":
      return element.hasAttribute("href") ? "link" : "generic";
    case "img":
      return implicitImageRole(element, isHidden);
    case "aside":
      return implicitAsideRole(element, isHidden);
    case "header":
      return hasAncestorTag(element, LANDMARK_SECTIONING_TAGS) ? "generic" : "banner";
    case "footer":
      return hasAncestorTag(element, LANDMARK_SECTIONING_TAGS) ? "generic" : "contentinfo";
    case "section":
      return hasAuthorName(element, isHidden) ? "region" : "generic";
    case "form":
      return hasAuthorName(element, isHidden) ? "form" : "generic";
    case "input":
      return implicitInputRole(element);
    case "select":
      return implicitSelectRole(element);
    case "td":
      return implicitCellRole(element);
    case "th":
      return implicitHeaderCellRole(element);
    default:
      return IMPLICIT_ROLE_BY_TAG[tag] ?? "";
  }
}

/** Computes the effective WAI-ARIA 1.3 + HTML-AAM 1.0 role for `element`. */
export function computeAccessibleRole(element: Element, options?: AccnameOptions): string {
  const role = firstExplicitRole(element);
  if (role === null) return computeImplicitRole(element, options);
  if (role !== "none" && role !== "presentation") return role;
  // A focusable element or one with global ARIA keeps its native role.
  if (hasPresentationalRoleConflict(element)) return computeImplicitRole(element, options);
  return "none";
}

// --- Accname 1.2 + HTML-AAM 1.0 accessible name computation ---

const MAX_ACCNAME_DEPTH = 64;
const MAX_ACCNAME_NODES = 4096;

interface AccnameBudget {
  remaining: number;
}

interface AccnameContext {
  readonly visited: Set<Element>;
  readonly inLabelledBy: boolean;
  readonly isHidden: (element: Element) => boolean;
  readonly depth: number;
  readonly budget: AccnameBudget;
}

function newAccnameContext(
  isHidden: (element: Element) => boolean,
  inLabelledBy: boolean,
): AccnameContext {
  return {
    visited: new Set(),
    inLabelledBy,
    isHidden,
    depth: 0,
    budget: { remaining: MAX_ACCNAME_NODES },
  };
}

function childContext(ctx: AccnameContext, inLabelledBy: boolean): AccnameContext {
  return {
    visited: ctx.visited,
    inLabelledBy,
    isHidden: ctx.isHidden,
    depth: ctx.depth + 1,
    budget: ctx.budget,
  };
}

function defaultAccnameHidden(element: Element): boolean {
  if (element.hasAttribute("hidden")) return true;
  if (asciiLowercaseFast(element.getAttribute("aria-hidden") ?? "") === "true") return true;
  const style = element.getAttribute("style") ?? "";
  return /display\s*:\s*none/i.test(style) || /visibility\s*:\s*hidden/i.test(style);
}

function hasAuthorName(element: Element, isHidden: (target: Element) => boolean): boolean {
  if (attributeText(element, "aria-label") !== "") return true;
  const refs = element.ariaLabelledByElements;
  if (refs === null || refs.length === 0) return false;
  for (const ref of refs) {
    if (ref === element) continue;
    const ctx = newAccnameContext(isHidden, true);
    ctx.visited.add(element);
    if (computeRawName(ref, ctx) !== "") return true;
  }
  return false;
}

/** Computes the W3C Accname 1.2 + HTML-AAM 1.0 accessible name for `element`. */
export function computeAccessibleName(element: Element, options?: AccnameOptions): string {
  const isHidden = options?.isHidden ?? defaultAccnameHidden;
  return computeRawName(element, newAccnameContext(isHidden, false));
}

function computeRawName(element: Element, ctx: AccnameContext): string {
  if (ctx.depth > MAX_ACCNAME_DEPTH || ctx.budget.remaining <= 0) return "";
  if (ctx.visited.has(element)) return "";
  if (!ctx.inLabelledBy && ctx.isHidden(element)) return "";
  ctx.visited.add(element);
  ctx.budget.remaining -= 1;

  if (!ctx.inLabelledBy) {
    const labelledBy = computeLabelledBy(element, ctx);
    if (labelledBy !== "") return labelledBy;
  }

  const ariaLabel = attributeText(element, "aria-label");
  if (ariaLabel !== "") return ariaLabel;

  const tag = htmlTagOf(element);
  const hostName = hostLanguageName(element, tag, ctx);
  if (hostName !== null) return hostName;

  if (ctx.inLabelledBy || supportsNameFromContent(element, tag, ctx)) {
    const content = computeSubtreeName(element, ctx);
    if (content !== "") return content;
  }

  return attributeText(element, "title");
}

function computeLabelledBy(element: Element, ctx: AccnameContext): string {
  const refs = element.ariaLabelledByElements;
  if (refs === null || refs.length === 0) return "";
  const parts: string[] = [];
  for (const ref of refs) {
    // A self-reference names nothing; the visited set ends longer cycles.
    if (ref === element) continue;
    const name = computeRawName(ref, childContext(ctx, true));
    if (name !== "") parts.push(name);
  }
  return normalizeWhitespace(parts.join(" "));
}

function computeSubtreeName(element: Element, ctx: AccnameContext): string {
  let text = "";
  for (const child of Array.from(element.childNodes)) {
    text += subtreeChildText(child, ctx);
  }
  return normalizeWhitespace(text);
}

function subtreeChildText(child: NodeBase, ctx: AccnameContext): string {
  if (child.nodeType === TEXT_NODE) return child.nodeValue ?? "";
  if (child.nodeType !== ELEMENT_NODE || !(child instanceof Element)) return "";
  const tag = htmlTagOf(child);
  if (tag === "script" || tag === "style" || tag === "noscript" || tag === "template") return "";
  if (ctx.isHidden(child)) return "";
  if (tag === "input" || tag === "textarea" || tag === "select") {
    return embeddedControlValue(child);
  }
  return computeRawName(child, childContext(ctx, ctx.inLabelledBy));
}

function embeddedControlValue(control: Element): string {
  if (htmlTagOf(control) === "select") return selectedOptionText(control);
  const value: unknown = Reflect.get(control, "value");
  return typeof value === "string" ? value : "";
}

function selectedOptionText(select: Element): string {
  let first: Element | null = null;
  for (const option of descendantElements(select)) {
    if (htmlTagOf(option) !== "option") continue;
    if (first === null) first = option;
    if (option.hasAttribute("selected")) return normalizeWhitespace(option.textContent ?? "");
  }
  return first === null ? "" : normalizeWhitespace(first.textContent ?? "");
}

const NAME_FROM_CONTENT_TAGS: ReadonlySet<string> = new Set([
  "a",
  "summary",
  "label",
  "legend",
  "caption",
  "figcaption",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "td",
  "th",
  "li",
  "option",
  "dt",
  "dd",
]);

const NAME_FROM_CONTENT_ROLES: ReadonlySet<string> = new Set([
  "button",
  "cell",
  "checkbox",
  "columnheader",
  "gridcell",
  "heading",
  "link",
  "menuitem",
  "menuitemcheckbox",
  "menuitemradio",
  "option",
  "radio",
  "row",
  "rowheader",
  "switch",
  "tab",
  "tooltip",
  "treeitem",
]);

function supportsNameFromContent(element: Element, tag: string, ctx: AccnameContext): boolean {
  if (NAME_FROM_CONTENT_TAGS.has(tag)) return true;
  const role = computeAccessibleRole(element, { isHidden: ctx.isHidden });
  return NAME_FROM_CONTENT_ROLES.has(role);
}

const TEXT_LIKE_INPUT_TYPES: ReadonlySet<string> = new Set([
  "text",
  "search",
  "email",
  "tel",
  "url",
  "password",
  "number",
]);

function associatedLabelNames(control: Element, ctx: AccnameContext): string {
  const parts: string[] = [];
  for (const label of collectAssociatedLabels(control)) {
    const name = computeRawName(label, childContext(ctx, false));
    if (name !== "") parts.push(name);
  }
  return normalizeWhitespace(parts.join(" "));
}

function collectAssociatedLabels(control: Element): Element[] {
  const out: Element[] = [];
  const id = control.getAttribute("id") ?? "";
  if (id !== "") {
    for (const label of labelsWithFor(control, id)) out.push(label);
  }
  const encapsulating = encapsulatingLabel(control);
  if (encapsulating !== null && !out.includes(encapsulating)) out.push(encapsulating);
  return out;
}

function labelsWithFor(control: Element, id: string): Element[] {
  const root: object = control.getRootNode();
  const query: unknown = Reflect.get(root, "querySelectorAll");
  if (typeof query !== "function") return [];
  let list: unknown;
  try {
    list = Reflect.apply(query, root, ["label[for]"]);
  } catch {
    return [];
  }
  const out: Element[] = [];
  if (list === null || typeof list !== "object") return out;
  const length: unknown = Reflect.get(list, "length");
  if (typeof length !== "number") return out;
  for (let index = 0; index < length; index++) {
    const candidate: unknown = Reflect.get(list, index);
    if (candidate instanceof Element && candidate.getAttribute("for") === id) out.push(candidate);
  }
  return out;
}

function encapsulatingLabel(control: Element): Element | null {
  const id = control.getAttribute("id") ?? "";
  for (const ancestor of ancestorElements(control)) {
    if (htmlTagOf(ancestor) !== "label") continue;
    const forAttribute = ancestor.getAttribute("for");
    if (forAttribute === null) return ancestor;
    if (id !== "" && forAttribute === id) return ancestor;
  }
  return null;
}

function firstChildElementWithTag(element: Element, tag: string): Element | null {
  for (const child of childElements(element)) {
    if (htmlTagOf(child) === tag) return child;
  }
  return null;
}

function figureCaptionName(element: Element, ctx: AccnameContext): string {
  for (const ancestor of ancestorElements(element)) {
    if (htmlTagOf(ancestor) !== "figure") continue;
    for (const caption of childElements(ancestor)) {
      if (htmlTagOf(caption) !== "figcaption") continue;
      const name = computeRawName(caption, childContext(ctx, ctx.inLabelledBy));
      if (name !== "") return name;
    }
    return "";
  }
  return "";
}

function areaName(element: Element): string {
  if (element.hasAttribute("alt")) return attributeText(element, "alt");
  return attributeText(element, "title");
}

function imageName(element: Element, ctx: AccnameContext): string {
  // alt="" stops the fallback chain before title and <figcaption>.
  if (element.hasAttribute("alt")) return attributeText(element, "alt");
  const title = attributeText(element, "title");
  if (title !== "") return title;
  return figureCaptionName(element, ctx);
}

function legendName(element: Element, ctx: AccnameContext): string {
  const legend = firstChildElementWithTag(element, "legend");
  if (legend !== null) {
    const name = computeRawName(legend, childContext(ctx, ctx.inLabelledBy));
    if (name !== "") return name;
  }
  return attributeText(element, "title");
}

function figureName(element: Element, ctx: AccnameContext): string {
  for (const child of childElements(element)) {
    if (htmlTagOf(child) !== "figcaption") continue;
    const name = computeRawName(child, childContext(ctx, ctx.inLabelledBy));
    if (name !== "") return name;
  }
  return attributeText(element, "title");
}

function captionName(element: Element, ctx: AccnameContext): string {
  const caption = firstChildElementWithTag(element, "caption");
  if (caption !== null) {
    const name = computeRawName(caption, childContext(ctx, ctx.inLabelledBy));
    if (name !== "") return name;
  }
  return attributeText(element, "title");
}

function labelledControlName(element: Element, ctx: AccnameContext): string {
  const fromLabels = associatedLabelNames(element, ctx);
  if (fromLabels !== "") return fromLabels;
  return attributeText(element, "title");
}

function textareaName(element: Element, ctx: AccnameContext): string {
  const fromLabels = associatedLabelNames(element, ctx);
  if (fromLabels !== "") return fromLabels;
  const title = attributeText(element, "title");
  if (title !== "") return title;
  return attributeText(element, "placeholder");
}

function buttonInputName(element: Element, type: string): string {
  const value = element.getAttribute("value");
  if (value !== null) return normalizeWhitespace(value);
  if (type === "submit") return "Submit";
  if (type === "reset") return "Reset";
  return attributeText(element, "title");
}

function imageInputName(element: Element): string {
  const alt = attributeText(element, "alt");
  if (alt !== "") return alt;
  const value = attributeText(element, "value");
  if (value !== "") return value;
  const title = attributeText(element, "title");
  if (title !== "") return title;
  return "Submit";
}

function inputName(element: Element, ctx: AccnameContext): string {
  const type = asciiLowercaseFast(element.getAttribute("type") ?? "text");
  if (type === "submit" || type === "reset" || type === "button") {
    return buttonInputName(element, type);
  }
  if (type === "image") return imageInputName(element);
  const fromLabels = associatedLabelNames(element, ctx);
  if (fromLabels !== "") return fromLabels;
  const title = attributeText(element, "title");
  if (title !== "") return title;
  return TEXT_LIKE_INPUT_TYPES.has(type) ? attributeText(element, "placeholder") : "";
}

function hostLanguageName(element: Element, tag: string, ctx: AccnameContext): string | null {
  switch (tag) {
    case "area":
      return areaName(element);
    case "img":
      return imageName(element, ctx);
    case "input":
      return inputName(element, ctx);
    case "textarea":
      return textareaName(element, ctx);
    case "select":
    case "output":
      return labelledControlName(element, ctx);
    case "fieldset":
      return legendName(element, ctx);
    case "figure":
      return figureName(element, ctx);
    case "table":
      return captionName(element, ctx);
    case "button": {
      const fromLabels = associatedLabelNames(element, ctx);
      return fromLabels === "" ? null : fromLabels;
    }
    default:
      return null;
  }
}

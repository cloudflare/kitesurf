// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the HTML Sanitizer API and the safe/unsafe HTML insertion operations.
// Sanitization runs over an already-parsed tree in one iterative pass: regex tag stripping is
// bypassable through entity decoding, attribute quoting, and namespace switches, so a tree is
// the only input accepted. https://wicg.github.io/sanitizer-api/

import {
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  PROCESSING_INSTRUCTION_NODE,
  SVG_NS,
  TEXT_NODE,
} from "./constants.js";
import type { DetachedDocument } from "./document.js";
import type { Element } from "./element/element.js";
import { ALL_EVENT_HANDLERS } from "./event-handler-names.js";
import type * as Idl from "./idl/types.generated.js";
import type { NodeBase } from "./node-base.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

/** The subtree visit budget: a hostile tree cannot keep the sanitizer busy past this many nodes. */
const MAX_SANITIZE_NODES = 1_000_000;
/** The streaming buffer bound, in UTF-8 bytes, for one `stream*HTML` insertion. */
export const MAX_STREAM_HTML_BYTES = 16 * 1024 * 1024;

// --- Names, keys, and the built-in lists ------------------------------------

const XLINK_NS = "http://www.w3.org/1999/xlink";

interface Name {
  readonly namespace: string | null;
  readonly name: string;
}

/** An element entry with its per-element attribute allowlist and blocklist. */
interface ElementEntry extends Name {
  attributes: Map<string, Name> | null;
  removeAttributes: Map<string, Name> | null;
}

/** The element-level values every attribute check on one element shares. */
interface AttributeContext {
  readonly state: ConfigState;
  readonly safe: boolean;
  readonly elementNamespace: string;
  readonly elementKey: string;
  readonly rule: ElementEntry | undefined;
}

/** `createProcessingInstruction` stamps the target on the wrapper. */
interface ProcessingInstructionNode extends NodeBase {
  readonly target: string;
}

function nodeKey(namespace: string | null, localName: string): string {
  return `${namespace ?? ""}\u0000${localName}`;
}

function nameKey(entry: Name): string {
  return nodeKey(entry.namespace, entry.name);
}

function compareStrings(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

// Canonical ordering for `get()`: a null namespace sorts first, then namespaces and names compare
// by code unit. https://html.spec.whatwg.org/#compare-sanitizer-items
function compareNamespaceName(a: Name, b: Name): number {
  if (a.namespace !== b.namespace) {
    if (a.namespace === null) return -1;
    if (b.namespace === null) return 1;
    return compareStrings(a.namespace, b.namespace);
  }
  return compareStrings(a.name, b.name);
}

// The built-in safe baseline: the HTML elements marked unsafe by HTML, the obsolete `frame`
// element, and the SVG `script` and `use` elements. MathML has none, so an explicit MathML
// allowlist keeps `<math><script>`.
// https://html.spec.whatwg.org/#built-in-safe-baseline-configuration
const BASELINE_UNSAFE: readonly Name[] = [
  [HTML_NS, "base"],
  [HTML_NS, "embed"],
  [HTML_NS, "frame"],
  [HTML_NS, "iframe"],
  [HTML_NS, "object"],
  [HTML_NS, "script"],
  [SVG_NS, "script"],
  [SVG_NS, "use"],
].map(([namespace, name]) => ({ namespace, name }));
const BASELINE_UNSAFE_KEYS: ReadonlySet<string> = new Set(BASELINE_UNSAFE.map(nameKey));

// Every event handler content attribute the DOM knows about, from the shim's own handler surface so
// `removeUnsafe()` cannot drift from it. Safe mode strips exactly these names, as the
// specification's removeUnsafe() removes the event handler content attributes rather than every
// `on*` attribute, so a custom configuration that allows an unknown `onfoo` keeps it.
const EVENT_HANDLER_KEYS: ReadonlySet<string> = new Set(
  ALL_EVENT_HANDLERS.map((name) => nodeKey(null, name)),
);

// The built-in navigating URL attributes list: element-and-namespace specific pairs whose value is
// a URL the browser navigates to.
// https://html.spec.whatwg.org/#built-in-navigating-url-attributes-list
const NAVIGATING_URL_ATTRIBUTES: ReadonlySet<string> = new Set([
  nodeKey(nodeKey(HTML_NS, "a"), nodeKey(null, "href")),
  nodeKey(nodeKey(HTML_NS, "area"), nodeKey(null, "href")),
  nodeKey(nodeKey(HTML_NS, "button"), nodeKey(null, "formaction")),
  nodeKey(nodeKey(HTML_NS, "form"), nodeKey(null, "action")),
  nodeKey(nodeKey(HTML_NS, "input"), nodeKey(null, "formaction")),
  nodeKey(nodeKey(SVG_NS, "a"), nodeKey(null, "href")),
  nodeKey(nodeKey(SVG_NS, "a"), nodeKey(XLINK_NS, "href")),
  nodeKey(nodeKey(MATHML_NS, "a"), nodeKey(null, "href")),
]);

// SVG animation elements that can turn `attributeName` into an href for a later frame.
const ANIMATING_URL_ATTRIBUTES: ReadonlySet<string> = new Set(
  ["animate", "animateTransform", "set"].map((name) =>
    nodeKey(nodeKey(SVG_NS, name), nodeKey(null, "attributeName")),
  ),
);

// Reads a URL scheme in linear time. The URL Standard strips leading C0 controls and spaces and
// removes tab/LF/CR, so `"  JaVaScRiPt:"` and `"java\tscript:"` both reach "javascript". Returns
// null when no scheme ends before a character a scheme cannot contain.
function urlScheme(value: string): string | null {
  let index = 0;
  while (index < value.length && value.charCodeAt(index) <= 0x20) index++;
  let scheme = "";
  for (; index < value.length; index++) {
    const code = value.charCodeAt(index);
    if (code === 0x09 || code === 0x0a || code === 0x0d) continue;
    if (code === 0x3a) return scheme.length === 0 ? null : asciiLowercase(scheme);
    const letter = (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
    const digit = code >= 0x30 && code <= 0x39;
    if (!letter && !digit && code !== 0x2b && code !== 0x2d && code !== 0x2e) return null;
    scheme += String.fromCharCode(code);
  }
  return null;
}

// --- Attribute filtering ----------------------------------------------------

interface AttributeRecord extends Name {
  readonly localName: string;
  readonly value: string;
}

// Snapshots an element's attributes before filtering removes any: the live NamedNodeMap must not
// be mutated while it is being read.
function collectAttributes(element: Element): AttributeRecord[] {
  const records: AttributeRecord[] = [];
  const list = element.attributes;
  for (let index = 0; index < list.length; index++) {
    const attribute = list[index];
    if (!attribute) continue;
    records.push({
      name: attribute.name,
      localName: attribute.localName || attribute.name,
      namespace: attribute.namespaceURI || null,
      value: attribute.value,
    });
  }
  return records;
}

function isDangerousUrl(context: AttributeContext, attribute: AttributeRecord): boolean {
  // An explicitly unsafe configuration keeps `javascript:` URLs, as the API allows.
  if (context.state.javascriptURLs) return false;
  const pair = nodeKey(context.elementKey, nodeKey(attribute.namespace, attribute.localName));
  // An animation attribute that names an href is stripped even without a `javascript:` value.
  if (ANIMATING_URL_ATTRIBUTES.has(pair)) {
    return attribute.value === "href" || attribute.value === "xlink:href";
  }
  if (urlScheme(attribute.value) !== "javascript") return false;
  if (NAVIGATING_URL_ATTRIBUTES.has(pair)) return true;
  // MathML allows `href` (in no namespace or XLink) on any of its elements.
  return (
    context.elementNamespace === MATHML_NS &&
    attribute.localName === "href" &&
    (attribute.namespace === null || attribute.namespace === XLINK_NS)
  );
}

function attributeAllowed(context: AttributeContext, attribute: AttributeRecord): boolean {
  const { localName, namespace } = attribute;
  const key = nodeKey(namespace, localName);
  // Safe mode strips the event handler content attributes even when a custom configuration lists
  // them; `removeUnsafe()` removes the same names from the configuration.
  if (context.safe && EVENT_HANDLER_KEYS.has(key)) return false;
  // `srcdoc` carries a whole document, scripts included.
  if (context.safe && namespace === null && localName === "srcdoc") return false;
  if (context.rule?.removeAttributes?.has(key)) return false;
  const elementList = context.rule?.attributes ?? null;
  const state = context.state;
  if (state.attributes !== null) {
    // `data-*` is its own namespace in allowlist mode: the flag decides it.
    const listed = state.attributes.has(key) || (elementList?.has(key) ?? false);
    const dataAttribute = namespace === null && localName.startsWith("data-");
    if (!listed && !(dataAttribute && state.dataAttributes)) return false;
  } else {
    if (elementList !== null && !elementList.has(key)) return false;
    if (state.removeAttributes?.has(key)) return false;
  }
  return !isDangerousUrl(context, attribute);
}

// --- Configuration normalization --------------------------------------------

type ConfigError = (reason: string) => TypeError;

function constructorError(reason: string): TypeError {
  return new TypeError(`Failed to construct 'Sanitizer': ${reason}.`);
}

function memberError(operation: string): ConfigError {
  return (reason) => new TypeError(`Failed to execute '${operation}': ${reason}.`);
}

function normalizeNamespace(
  value: unknown,
  fallback: string | null,
  fail: ConfigError,
): string | null {
  if (value === undefined) return fallback;
  if (value === null) return null;
  if (typeof value === "string") return value.length === 0 ? null : value;
  throw fail("a namespace must be a string or null");
}

/** Reads a configuration dictionary entry's required non-empty string field. */
function readDictionaryEntry(
  raw: unknown,
  label: string,
  field: "name" | "target",
  fail: ConfigError,
): { dictionary: object; value: string } {
  if (typeof raw !== "object" || raw === null) throw fail(`${label} must be a string or an object`);
  const value: unknown = Reflect.get(raw, field);
  if (typeof value !== "string" || value.length === 0) throw fail(`${label} needs a ${field}`);
  return { dictionary: raw, value };
}

function normalizeAttribute(raw: unknown, fail: ConfigError): Name {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("an attribute name must not be empty");
    return { namespace: null, name: raw };
  }
  const { dictionary, value: name } = readDictionaryEntry(raw, "an attribute", "name", fail);
  return { name, namespace: normalizeNamespace(Reflect.get(dictionary, "namespace"), null, fail) };
}

/** Reads a sequence of entries into a map keyed by `keyOf`, throwing or skipping duplicates. */
function normalizeList<T>(
  raw: unknown,
  label: string,
  fail: ConfigError,
  duplicates: boolean,
  normalize: (value: unknown, fail: ConfigError) => T,
  keyOf: (entry: T) => string,
): Map<string, T> {
  if (!Array.isArray(raw)) throw fail(`${label} list must be a sequence`);
  const entries = new Map<string, T>();
  for (const value of raw as unknown[]) {
    const entry = normalize(value, fail);
    const key = keyOf(entry);
    if (entries.has(key)) {
      if (duplicates) throw fail(`${label} list cannot contain duplicates`);
      continue;
    }
    entries.set(key, entry);
  }
  return entries;
}

function normalizeAttributeList(
  raw: unknown,
  fail: ConfigError,
  duplicates = true,
): Map<string, Name> {
  return normalizeList(raw, "an attribute", fail, duplicates, normalizeAttribute, nameKey);
}

function normalizeElement(raw: unknown, fail: ConfigError, duplicates: boolean): ElementEntry {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("an element name must not be empty");
    return { namespace: HTML_NS, name: raw, attributes: null, removeAttributes: null };
  }
  const { dictionary, value: name } = readDictionaryEntry(raw, "an element", "name", fail);
  const namespace = normalizeNamespace(Reflect.get(dictionary, "namespace"), HTML_NS, fail);
  const attributes: unknown = Reflect.get(dictionary, "attributes");
  const removeAttributes: unknown = Reflect.get(dictionary, "removeAttributes");
  const list = (value: unknown): Map<string, Name> | null =>
    value === undefined ? null : normalizeAttributeList(value, fail, duplicates);
  return {
    namespace,
    name,
    attributes: list(attributes),
    removeAttributes: list(removeAttributes),
  };
}

function normalizeElementList(raw: unknown, fail: ConfigError): Map<string, ElementEntry> {
  const normalize = (value: unknown, failure: ConfigError): ElementEntry =>
    normalizeElement(value, failure, true);
  return normalizeList(raw, "an element", fail, true, normalize, nameKey);
}

function normalizeProcessingInstruction(raw: unknown, fail: ConfigError): string {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("a processing instruction target must not be empty");
    return raw;
  }
  return readDictionaryEntry(raw, "a processing instruction", "target", fail).value;
}

function readSequence(raw: object, key: string): unknown[] | null {
  const value: unknown = Reflect.get(raw, key);
  if (value === undefined || value === null) return null;
  if (!Array.isArray(value)) throw constructorError(`${key} must be a sequence`);
  return value;
}

function assertExclusive(left: unknown[] | null, right: unknown[] | null, label: string): void {
  if (left !== null && right !== null) {
    throw constructorError(`${label} cannot both be specified`);
  }
}

function booleanOption(value: unknown, fallback: boolean): boolean {
  return value === undefined ? fallback : Boolean(value);
}

/**
 * Reads a `SanitizerConfig`. `permissiveDefaults` selects the omitted-boolean defaults: the
 * constructor keeps them true, while safe insertion starts false and then calls `removeUnsafe()`.
 */
function readConfiguration(raw: object, permissiveDefaults: boolean): ConfigState {
  const elements = readSequence(raw, "elements");
  const removeElements = readSequence(raw, "removeElements");
  const replaceElements = readSequence(raw, "replaceWithChildrenElements");
  const processingInstructions = readSequence(raw, "processingInstructions");
  const removeProcessingInstructions = readSequence(raw, "removeProcessingInstructions");
  const attributes = readSequence(raw, "attributes");
  const removeAttributes = readSequence(raw, "removeAttributes");
  assertExclusive(elements, removeElements, "elements and removeElements");
  assertExclusive(attributes, removeAttributes, "attributes and removeAttributes");
  assertExclusive(
    processingInstructions,
    removeProcessingInstructions,
    "processingInstructions and removeProcessingInstructions",
  );
  const rawComments: unknown = Reflect.get(raw, "comments");
  const rawDataAttributes: unknown = Reflect.get(raw, "dataAttributes");
  const rawJavascriptUrls: unknown = Reflect.get(raw, "javascriptURLs");

  const state = new ConfigState();
  state.elements = elements === null ? null : normalizeElementList(elements, constructorError);
  for (const entry of state.elements?.values() ?? []) {
    // The canonical form of an allowed element always carries a `removeAttributes` list.
    if (entry.attributes === null && entry.removeAttributes === null) {
      entry.removeAttributes = new Map();
    }
  }
  state.removeElements =
    removeElements !== null
      ? normalizeElementList(removeElements, constructorError)
      : elements === null
        ? new Map()
        : null;
  state.replaceElements =
    replaceElements === null ? null : normalizeElementList(replaceElements, constructorError);
  for (const entry of state.replaceElements?.values() ?? []) {
    if (NON_REPLACEABLE_KEYS.has(nameKey(entry))) {
      throw constructorError(`${entry.name} cannot be replaced with its children`);
    }
  }
  const instructionList = processingInstructions ?? removeProcessingInstructions;
  if (instructionList !== null) {
    const targets = new Set(
      normalizeList(
        instructionList,
        "a processing instruction",
        constructorError,
        true,
        normalizeProcessingInstruction,
        (target) => target,
      ).keys(),
    );
    if (processingInstructions !== null) state.processingInstructions = targets;
    else state.removeProcessingInstructions = targets;
  } else if (permissiveDefaults) state.removeProcessingInstructions = new Set();
  else state.processingInstructions = new Set();
  state.attributes =
    attributes === null ? null : normalizeAttributeList(attributes, constructorError);
  state.removeAttributes =
    removeAttributes !== null
      ? normalizeAttributeList(removeAttributes, constructorError)
      : attributes === null
        ? new Map()
        : null;
  // `dataAttributes` only has meaning in allowlist mode; the canonicalization that adds an empty
  // `removeAttributes` must not silently drop an explicitly specified flag.
  if (state.attributes === null && rawDataAttributes !== undefined) {
    throw constructorError("dataAttributes cannot be combined with removeAttributes");
  }
  state.comments = booleanOption(rawComments, permissiveDefaults);
  state.dataAttributes = booleanOption(
    rawDataAttributes,
    state.attributes !== null && permissiveDefaults,
  );
  state.javascriptURLs = booleanOption(rawJavascriptUrls, permissiveDefaults);
  assertValidConfiguration(state);
  return state;
}

function intersects(left: Map<string, Name>, right: Map<string, Name>): boolean {
  for (const key of left.keys()) if (right.has(key)) return true;
  return false;
}

function isDataAttribute(entry: Name): boolean {
  return entry.namespace === null && entry.name.startsWith("data-");
}

function hasDataAttribute(entries: Map<string, Name> | null): boolean {
  for (const entry of entries?.values() ?? []) if (isDataAttribute(entry)) return true;
  return false;
}

function assertValidConfiguration(state: ConfigState): void {
  const elements = state.elements;
  const global = state.attributes;
  const removed = state.removeAttributes;
  // The three element lists are pairwise disjoint: an entry in two of them has no defined meaning.
  const union = new Set([
    ...(elements?.keys() ?? []),
    ...(state.removeElements?.keys() ?? []),
    ...(state.replaceElements?.keys() ?? []),
  ]);
  const total =
    (elements?.size ?? 0) + (state.removeElements?.size ?? 0) + (state.replaceElements?.size ?? 0);
  if (union.size !== total) {
    throw constructorError(
      "elements, removeElements, and replaceWithChildrenElements must be disjoint",
    );
  }
  for (const entry of elements?.values() ?? []) {
    const attributes = entry.attributes;
    const perElementRemoved = entry.removeAttributes;
    if (global !== null) {
      if (attributes !== null && intersects(global, attributes)) {
        throw constructorError("a global attribute cannot also be allowed on an element");
      }
      if (
        perElementRemoved !== null &&
        [...perElementRemoved.keys()].some((key) => !global.has(key))
      ) {
        throw constructorError(
          "an element's removeAttributes must be a subset of the global attributes",
        );
      }
      if (state.dataAttributes && hasDataAttribute(attributes)) {
        throw constructorError(
          "a data attribute cannot be allowed on an element while dataAttributes is true",
        );
      }
    } else if (removed !== null) {
      if (attributes !== null && perElementRemoved !== null) {
        throw constructorError("an element entry cannot have both attributes and removeAttributes");
      }
      if (attributes !== null && intersects(removed, attributes)) {
        throw constructorError("a removed attribute cannot also be allowed on an element");
      }
      if (perElementRemoved !== null && intersects(removed, perElementRemoved)) {
        throw constructorError("a removed attribute cannot also be removed per element");
      }
    }
  }
  if (global !== null && state.dataAttributes && hasDataAttribute(global)) {
    throw constructorError("a data attribute cannot be allowed while dataAttributes is true");
  }
}

// --- The built-in safe default configuration --------------------------------

// The global attribute list is the spec's: presentation attributes plus `dir`, `lang`, and `title`.
// `id`, `class`, and `style` are deliberately absent.
// https://html.spec.whatwg.org/#built-in-safe-default-configuration
const DEFAULT_ATTRIBUTES: readonly string[] = [
  "alignment-baseline",
  "baseline-shift",
  "clip-path",
  "clip-rule",
  "color",
  "color-interpolation",
  "cursor",
  "dir",
  "direction",
  "display",
  "displaystyle",
  "dominant-baseline",
  "fill",
  "fill-opacity",
  "fill-rule",
  "font-family",
  "font-size",
  "font-size-adjust",
  "font-stretch",
  "font-style",
  "font-variant",
  "font-weight",
  "lang",
  "letter-spacing",
  "marker-end",
  "marker-mid",
  "marker-start",
  "mathbackground",
  "mathcolor",
  "mathsize",
  "opacity",
  "paint-order",
  "pointer-events",
  "scriptlevel",
  "shape-rendering",
  "stop-color",
  "stop-opacity",
  "stroke",
  "stroke-dasharray",
  "stroke-dashoffset",
  "stroke-linecap",
  "stroke-linejoin",
  "stroke-miterlimit",
  "stroke-opacity",
  "stroke-width",
  "text-anchor",
  "text-decoration",
  "text-overflow",
  "text-rendering",
  "title",
  "transform",
  "transform-origin",
  "unicode-bidi",
  "vector-effect",
  "visibility",
  "white-space",
  "word-spacing",
  "writing-mode",
];

// Every element the built-in safe default configuration allows, per namespace, with the per-element
// attributes it grants on top of the global list. Elements with no extra attributes carry an empty
// allowlist so `get()` emits the canonical `attributes: []` form.
// https://html.spec.whatwg.org/#built-in-safe-default-configuration
const DEFAULT_ELEMENTS: Readonly<Record<string, Readonly<Record<string, readonly string[]>>>> = {
  [MATHML_NS]: {
    a: ["href", "hreflang", "type"],
    math: [],
    merror: [],
    mfrac: [],
    mi: [],
    mmultiscripts: [],
    mn: [],
    mo: [
      "fence",
      "form",
      "largeop",
      "lspace",
      "maxsize",
      "minsize",
      "movablelimits",
      "rspace",
      "separator",
      "stretchy",
      "symmetric",
    ],
    mover: ["accent"],
    mpadded: ["depth", "height", "lspace", "voffset", "width"],
    mphantom: [],
    mprescripts: [],
    mroot: [],
    mrow: [],
    ms: [],
    mspace: ["depth", "height", "width"],
    msqrt: [],
    mstyle: [],
    msub: [],
    msubsup: [],
    msup: [],
    mtable: [],
    mtd: ["columnspan", "rowspan"],
    mtext: [],
    mtr: [],
    munder: ["accentunder"],
    munderover: ["accent", "accentunder"],
    semantics: [],
  },
  [HTML_NS]: {
    a: ["href", "hreflang", "type"],
    abbr: [],
    address: [],
    article: [],
    aside: [],
    b: [],
    bdi: [],
    bdo: [],
    blockquote: ["cite"],
    body: [],
    br: [],
    caption: [],
    cite: [],
    code: [],
    col: ["span"],
    colgroup: ["span"],
    data: ["value"],
    dd: [],
    del: ["cite", "datetime"],
    dfn: [],
    div: [],
    dl: [],
    dt: [],
    em: [],
    figcaption: [],
    figure: [],
    footer: [],
    h1: [],
    h2: [],
    h3: [],
    h4: [],
    h5: [],
    h6: [],
    head: [],
    header: [],
    hgroup: [],
    hr: [],
    html: [],
    i: [],
    ins: ["cite", "datetime"],
    kbd: [],
    li: ["value"],
    main: [],
    mark: [],
    menu: [],
    nav: [],
    ol: ["reversed", "start", "type"],
    p: [],
    pre: [],
    q: [],
    rp: [],
    rt: [],
    ruby: [],
    s: [],
    samp: [],
    search: [],
    section: [],
    small: [],
    span: [],
    strong: [],
    sub: [],
    sup: [],
    table: [],
    tbody: [],
    td: ["colspan", "headers", "rowspan"],
    tfoot: [],
    th: ["abbr", "colspan", "headers", "rowspan", "scope"],
    thead: [],
    time: ["datetime"],
    title: [],
    tr: [],
    u: [],
    ul: [],
    var: [],
    wbr: [],
  },
  [SVG_NS]: {
    a: ["href", "hreflang", "type"],
    circle: ["cx", "cy", "pathLength", "r"],
    defs: [],
    desc: [],
    ellipse: ["cx", "cy", "pathLength", "rx", "ry"],
    foreignObject: ["height", "width", "x", "y"],
    g: [],
    line: ["pathLength", "x1", "x2", "y1", "y2"],
    marker: [
      "markerHeight",
      "markerUnits",
      "markerWidth",
      "orient",
      "preserveAspectRatio",
      "refX",
      "refY",
      "viewBox",
    ],
    metadata: [],
    path: ["d", "pathLength"],
    polygon: ["pathLength", "points"],
    polyline: ["pathLength", "points"],
    rect: ["height", "pathLength", "rx", "ry", "width", "x", "y"],
    svg: ["height", "preserveAspectRatio", "viewBox", "width", "x", "y"],
    text: ["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
    textPath: ["lengthAdjust", "method", "path", "side", "spacing", "startOffset", "textLength"],
    title: [],
    tspan: ["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
  },
};

function attributeMap(names: readonly string[]): Map<string, Name> {
  return new Map(names.map((name) => [nodeKey(null, name), { namespace: null, name }]));
}

function defaultSafeState(): ConfigState {
  const state = new ConfigState();
  state.elements = new Map<string, ElementEntry>();
  for (const [namespace, elements] of Object.entries(DEFAULT_ELEMENTS)) {
    for (const [name, attributes] of Object.entries(elements)) {
      const entry: ElementEntry = {
        namespace,
        name,
        attributes: attributeMap(attributes),
        removeAttributes: null,
      };
      state.elements.set(nameKey(entry), entry);
    }
  }
  state.attributes = attributeMap(DEFAULT_ATTRIBUTES);
  state.processingInstructions = new Set();
  return state;
}

// --- Sanitizer state and the tree walk --------------------------------------

/**
 * The canonical configuration. Every list is a Map keyed by `nodeKey`, so allow/deny checks are one
 * lookup and `get()` only has to sort the values.
 */
class ConfigState {
  elements: Map<string, ElementEntry> | null = null;
  removeElements: Map<string, Name> | null = null;
  replaceElements: Map<string, Name> | null = null;
  processingInstructions: Set<string> | null = null;
  removeProcessingInstructions: Set<string> | null = null;
  attributes: Map<string, Name> | null = null;
  removeAttributes: Map<string, Name> | null = null;
  comments = false;
  dataAttributes = false;
  javascriptURLs = false;
}

function pushChildren(stack: NodeBase[], node: NodeBase): void {
  const children = node.childNodes;
  for (let index = children.length - 1; index >= 0; index--) {
    const child = children[index];
    if (child) stack.push(child);
  }
}

/** The `.content` fragment of a `<template>`, which innerHTML-style parsing leaves unsanitized. */
function templateContent(
  node: Element,
  namespace: string | null,
  localName: string | null,
): NodeBase | null {
  if (namespace !== HTML_NS || localName !== "template") return null;
  return node.content ?? null;
}

/** Replaces an element with its children, then queues the children for sanitizing. */
function replaceElementWithChildren(node: Element, stack: NodeBase[]): void {
  const children = Array.from(node.childNodes);
  const parent: NodeBase | DetachedDocument | null = node.parentNode;
  for (const child of children) parent?.insertBefore(child, node);
  node.remove();
  for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
}

function sanitizeElement(
  node: Element,
  state: ConfigState,
  safe: boolean,
  stack: NodeBase[],
): void {
  const namespace = node.namespaceURI || HTML_NS;
  const localName = node.localName || "";
  const key = nodeKey(namespace, localName);
  if (safe && BASELINE_UNSAFE_KEYS.has(key)) return node.remove();
  // Replacing runs before the allowlist check: a page can unwrap an element it does not allow.
  if (state.replaceElements?.has(key)) return replaceElementWithChildren(node, stack);
  const rule = state.elements === null ? undefined : state.elements.get(key);
  const allowed = state.elements === null ? !state.removeElements?.has(key) : rule !== undefined;
  if (!allowed) return node.remove();
  const context: AttributeContext = {
    state,
    safe,
    elementNamespace: namespace,
    elementKey: key,
    rule,
  };
  for (const attribute of collectAttributes(node)) {
    if (!attributeAllowed(context, attribute)) node.removeAttribute(attribute.name);
  }
  const content = templateContent(node, namespace, localName);
  if (content !== null) pushChildren(stack, content);
  pushChildren(stack, node);
}

/**
 * Sanitizes every node under `root` in one iterative pass: O(N) node visits, O(A) attribute
 * visits, and no recursion, so a 5,000-level tree cannot overflow the call stack.
 */
function sanitizeSubtree(root: NodeBase, state: ConfigState, safe: boolean): void {
  const stack: NodeBase[] = [];
  pushChildren(stack, root);
  let visited = 0;
  for (let node = stack.pop(); node !== undefined; node = stack.pop()) {
    if (++visited > MAX_SANITIZE_NODES) {
      throw new RangeError(`Sanitizer: the subtree exceeds the ${MAX_SANITIZE_NODES} node limit.`);
    }
    if (node.nodeType === ELEMENT_NODE) {
      sanitizeElement(node as Element, state, safe, stack);
    } else if (node.nodeType === COMMENT_NODE) {
      if (!state.comments) node.remove();
    } else if (node.nodeType === PROCESSING_INSTRUCTION_NODE) {
      // Like elements: an allowlist keeps only listed targets, a blocklist keeps the rest.
      const target = (node as ProcessingInstructionNode).target;
      const allowList = state.processingInstructions;
      const allowed =
        allowList !== null
          ? allowList.has(target)
          : !(state.removeProcessingInstructions?.has(target) ?? false);
      if (!allowed) node.remove();
    } else if (node.nodeType !== TEXT_NODE && node.nodeType !== CDATA_SECTION_NODE) {
      // Documents, fragments, and doctypes: keep the node and sanitize its children.
      pushChildren(stack, node);
    }
  }
}

// --- Configuration mutation helpers -----------------------------------------

function mapDifference(entries: Map<string, Name>, removed: Map<string, Name>): Map<string, Name> {
  return new Map([...entries].filter(([key]) => !removed.has(key)));
}

function mapEquals(left: Map<string, Name> | null, right: Map<string, Name> | null): boolean {
  if (left === null || right === null) return left === right;
  if (left.size !== right.size) return false;
  for (const key of left.keys()) if (!right.has(key)) return false;
  return true;
}

/** Rewrites an allowed entry's attribute lists against the global lists in force. */
function canonicalizeAllowedAttributes(entry: ElementEntry, state: ConfigState): void {
  const global = state.attributes;
  if (global !== null) {
    if (entry.attributes !== null) {
      const kept = mapDifference(entry.attributes, global);
      entry.attributes = state.dataAttributes
        ? new Map([...kept].filter(([, attribute]) => !isDataAttribute(attribute)))
        : kept;
    }
    if (entry.removeAttributes !== null) {
      entry.removeAttributes = new Map(
        [...entry.removeAttributes].filter(([key]) => global.has(key)),
      );
    }
    return;
  }
  const blocked = state.removeAttributes ?? new Map<string, Name>();
  if (entry.attributes !== null) {
    entry.attributes = mapDifference(
      entry.attributes,
      new Map([...blocked, ...(entry.removeAttributes ?? [])]),
    );
    entry.removeAttributes = null;
  }
  if (entry.removeAttributes !== null) {
    entry.removeAttributes = mapDifference(entry.removeAttributes, blocked);
  }
}

/** Adds a processing instruction target to one list and drops it from the other. */
function toggleProcessingInstruction(
  state: ConfigState,
  pi: Idl.SanitizerPI,
  allow: boolean,
  operation: string,
): boolean {
  const target = normalizeProcessingInstruction(pi, memberError(operation));
  const removeFrom = allow ? state.removeProcessingInstructions : state.processingInstructions;
  const addTo = allow ? state.processingInstructions : state.removeProcessingInstructions;
  const removed = removeFrom?.delete(target) ?? false;
  if (addTo === null) {
    // A blocklist that was never set stays unset.
    if (!allow) return removed;
    state.processingInstructions = new Set([target]);
    return true;
  }
  if (addTo.has(target)) return removed;
  addTo.add(target);
  return true;
}

function setFlag(
  state: ConfigState,
  flag: "comments" | "dataAttributes" | "javascriptURLs",
  allow: boolean,
): boolean {
  const next = Boolean(allow);
  if (state[flag] === next) return false;
  state[flag] = next;
  return true;
}

/** Removes an attribute from every per-element allowlist and blocklist. */
function removeAttributeFromElementLists(state: ConfigState, key: string): boolean {
  let changed = false;
  for (const entry of state.elements?.values() ?? []) {
    if (entry.attributes?.delete(key)) changed = true;
    if (entry.removeAttributes?.delete(key)) changed = true;
  }
  return changed;
}

// One pass over every attribute list, then one pass over the event handler names, so the cost is
// O(N + E) rather than a linear scan per handler name.
function removeEventHandlersFromConfig(state: ConfigState): boolean {
  let changed = false;
  const strip = (entries: Map<string, Name> | null): void => {
    for (const key of [...(entries?.keys() ?? [])]) {
      if (!EVENT_HANDLER_KEYS.has(key)) continue;
      entries?.delete(key);
      changed = true;
    }
  };
  for (const entry of state.elements?.values() ?? []) {
    strip(entry.attributes);
    strip(entry.removeAttributes);
  }
  if (state.attributes !== null) {
    strip(state.attributes);
    return changed;
  }
  for (const name of ALL_EVENT_HANDLERS) {
    const key = nodeKey(null, name);
    if (state.removeAttributes === null || state.removeAttributes.has(key)) continue;
    state.removeAttributes.set(key, { namespace: null, name });
    changed = true;
  }
  return changed;
}

function removeElementFromConfig(state: ConfigState, entry: Name): boolean {
  const key = nameKey(entry);
  const fromReplace = state.replaceElements?.delete(key) ?? false;
  if (state.elements !== null) return state.elements.delete(key) || fromReplace;
  if (state.removeElements === null || state.removeElements.has(key)) return fromReplace;
  state.removeElements.set(key, { namespace: entry.namespace, name: entry.name });
  return true;
}

function sortedNames<T extends Name>(entries: Map<string, T>): T[] {
  return [...entries.values()].sort(compareNamespaceName);
}

function exportName(entry: Name): Idl.SanitizerAttributeNamespace {
  return { name: entry.name, namespace: entry.namespace };
}

function exportElement(entry: ElementEntry): Idl.SanitizerElementNamespaceWithAttributes {
  const exported: Idl.SanitizerElementNamespaceWithAttributes = {
    name: entry.name,
    namespace: entry.namespace,
  };
  if (entry.attributes !== null) {
    exported.attributes = sortedNames(entry.attributes).map(exportName);
  }
  if (entry.removeAttributes !== null) {
    exported.removeAttributes = sortedNames(entry.removeAttributes).map(exportName);
  }
  return exported;
}

function exportTargets(targets: Set<string>): Idl.SanitizerProcessingInstruction[] {
  return [...targets].sort(compareStrings).map((target) => ({ target }));
}

/** Returns a deep copy of the configuration: mutating it must not change the sanitizer. */
function exportConfig(state: ConfigState): Idl.SanitizerConfig {
  const config: Idl.SanitizerConfig = {};
  if (state.elements !== null) {
    config.elements = sortedNames(state.elements).map(exportElement);
  } else if (state.removeElements !== null) {
    config.removeElements = sortedNames(state.removeElements).map(exportName);
  }
  if (state.replaceElements !== null) {
    config.replaceWithChildrenElements = sortedNames(state.replaceElements).map(exportName);
  }
  if (state.processingInstructions !== null) {
    config.processingInstructions = exportTargets(state.processingInstructions);
  }
  if (state.removeProcessingInstructions !== null) {
    config.removeProcessingInstructions = exportTargets(state.removeProcessingInstructions);
  }
  if (state.attributes !== null) {
    config.attributes = sortedNames(state.attributes).map(exportName);
  }
  if (state.removeAttributes !== null) {
    config.removeAttributes = sortedNames(state.removeAttributes).map(exportName);
  }
  config.comments = state.comments;
  // `dataAttributes` only exists alongside an allowlist; a blocklist configuration omits it.
  if (state.attributes !== null) config.dataAttributes = state.dataAttributes;
  config.javascriptURLs = state.javascriptURLs;
  return config;
}

// --- Sanitizer --------------------------------------------------------------

const NON_REPLACEABLE_KEYS: ReadonlySet<string> = new Set([
  nodeKey(HTML_NS, "html"),
  nodeKey(SVG_NS, "svg"),
  nodeKey(MATHML_NS, "math"),
]);

class SanitizerImpl {
  readonly _state: ConfigState;

  /**
   * `state` is the internal fast path used by `resolveSanitizer` to install an already-built state
   * (a clone of a caller's sanitizer, or a dictionary canonicalized with safe defaults).
   */
  constructor(
    configuration?: Idl.SanitizerConfig | Idl.SanitizerPresets | null,
    state?: ConfigState,
  ) {
    if (state !== undefined) {
      this._state = state;
      return;
    }
    if (configuration === undefined || configuration === null || configuration === "default") {
      this._state = defaultSafeState();
      return;
    }
    if (typeof configuration === "string") {
      throw new TypeError("Failed to construct 'Sanitizer': invalid preset.");
    }
    if (typeof configuration !== "object") {
      throw constructorError('the configuration must be an object or "default"');
    }
    this._state = readConfiguration(configuration, true);
  }

  get(): Idl.SanitizerConfig {
    return exportConfig(this._state);
  }

  allowElement(element: Idl.SanitizerElementWithAttributes): boolean {
    const entry = normalizeElement(element, memberError("allowElement"), false);
    if (entry.attributes === null && entry.removeAttributes === null) {
      entry.removeAttributes = new Map();
    }
    const state = this._state;
    const key = nameKey(entry);
    if (state.elements === null) {
      // A blocklist cannot express per-element attribute lists; report no change instead.
      if (entry.attributes !== null || (entry.removeAttributes?.size ?? 0) > 0) return false;
      const replaced = state.replaceElements?.delete(key) ?? false;
      const removed = state.removeElements?.delete(key) ?? false;
      return replaced || removed;
    }
    const fromReplace = state.replaceElements?.delete(key) ?? false;
    // The entry replaces whatever per-element lists it had before; nothing is merged.
    canonicalizeAllowedAttributes(entry, state);
    const existing = state.elements.get(key);
    if (existing === undefined) {
      state.elements.set(key, entry);
      return true;
    }
    const unchanged =
      mapEquals(existing.attributes, entry.attributes) &&
      mapEquals(existing.removeAttributes, entry.removeAttributes);
    if (unchanged) return fromReplace;
    state.elements.set(key, entry);
    return true;
  }

  removeElement(element: Idl.SanitizerElement): boolean {
    return removeElementFromConfig(
      this._state,
      normalizeElement(element, memberError("removeElement"), false),
    );
  }

  replaceElementWithChildren(element: Idl.SanitizerElement): boolean {
    const entry = normalizeElement(element, memberError("replaceElementWithChildren"), false);
    const key = nameKey(entry);
    if (NON_REPLACEABLE_KEYS.has(key)) return false;
    const state = this._state;
    const fromAllowed = state.elements?.delete(key) ?? false;
    const fromBlocked = state.removeElements?.delete(key) ?? false;
    state.replaceElements ??= new Map();
    if (state.replaceElements.has(key)) return fromAllowed || fromBlocked;
    state.replaceElements.set(key, entry);
    return true;
  }

  allowProcessingInstruction(pi: Idl.SanitizerPI): boolean {
    return toggleProcessingInstruction(this._state, pi, true, "allowProcessingInstruction");
  }

  removeProcessingInstruction(pi: Idl.SanitizerPI): boolean {
    return toggleProcessingInstruction(this._state, pi, false, "removeProcessingInstruction");
  }

  allowAttribute(attribute: Idl.SanitizerAttribute): boolean {
    const entry = normalizeAttribute(attribute, memberError("allowAttribute"));
    const state = this._state;
    const key = nameKey(entry);
    if (state.attributes === null) return state.removeAttributes?.delete(key) ?? false;
    if (state.dataAttributes && isDataAttribute(entry)) return false;
    if (state.attributes.has(key)) return false;
    removeAttributeFromElementLists(state, key);
    state.attributes.set(key, entry);
    return true;
  }

  removeAttribute(attribute: Idl.SanitizerAttribute): boolean {
    const entry = normalizeAttribute(attribute, memberError("removeAttribute"));
    const state = this._state;
    const key = nameKey(entry);
    if (state.attributes !== null) {
      const removed = state.attributes.delete(key);
      return removeAttributeFromElementLists(state, key) || removed;
    }
    if (state.removeAttributes === null || state.removeAttributes.has(key)) return false;
    removeAttributeFromElementLists(state, key);
    state.removeAttributes.set(key, entry);
    return true;
  }

  setComments(allow: boolean): boolean {
    return setFlag(this._state, "comments", allow);
  }

  setDataAttributes(allow: boolean): boolean {
    return setFlag(this._state, "dataAttributes", allow);
  }

  setJavascriptURLs(allow: boolean): boolean {
    return setFlag(this._state, "javascriptURLs", allow);
  }

  /** Applies the built-in safe baseline: unsafe elements, event handler attributes, and
   * `javascript:` URLs. Returns true when the configuration changed.
   * https://html.spec.whatwg.org/#remove-unsafe
   */
  removeUnsafe(): boolean {
    const state = this._state;
    let changed = state.javascriptURLs;
    state.javascriptURLs = false;
    for (const entry of BASELINE_UNSAFE) {
      changed = removeElementFromConfig(state, entry) || changed;
    }
    return removeEventHandlersFromConfig(state) || changed;
  }
}

finalizeInterface(SanitizerImpl, idlInterfaceMeta("Sanitizer", { brandOps: true }));

export { SanitizerImpl as Sanitizer };

// --- Runtime wiring: parser hooks and receiver checks -----------------------

export interface SanitizerRuntimeHooks {
  parseFragment: (
    contextNode: unknown,
    html: string,
    scriptingOff: boolean,
    allowDeclarativeShadowRoots?: boolean,
  ) => unknown;
  parseDocument: (html: string, scriptingOff: boolean) => unknown;
  applyDeclarativeShadowRoots?: (root: unknown) => void;
}

export interface SanitizerInstallTargets {
  Element: Function & { readonly prototype: object };
  Document: Function & { readonly prototype: object };
  DocumentImpl?: Function & { readonly prototype: object };
  ShadowRoot: Function & { readonly prototype: object };
  CharacterData: Function & { readonly prototype: object };
  hooks: SanitizerRuntimeHooks;
}

let activeHooks: SanitizerRuntimeHooks | null = null;

function illegalInvocation(operation: string): TypeError {
  return new TypeError(`Failed to execute '${operation}': Illegal invocation.`);
}

function requireHooks(operation: string): SanitizerRuntimeHooks {
  if (activeHooks === null) throw illegalInvocation(operation);
  return activeHooks;
}

function asNode(value: unknown, operation: string): NodeBase {
  if (typeof value !== "object" || value === null) throw illegalInvocation(operation);
  const nodeType: unknown = Reflect.get(value, "nodeType");
  if (typeof nodeType !== "number") throw illegalInvocation(operation);
  return value as NodeBase;
}

/** Calls `replaceChildren`, `append`, or `prepend` on the insertion target of `node`. */
function callOnTarget(
  node: NodeBase,
  method: "replaceChildren" | "append" | "prepend",
  fragment: NodeBase,
): void {
  // HTML §8.5.2: setHTML/setHTMLUnsafe on a <template> replaces its content DocumentFragment.
  const element = node as Element;
  const target = templateContent(element, element.namespaceURI, element.localName) ?? node;
  target[method](fragment);
}

let defaultSanitizerInstance: SanitizerImpl | null = null;

function defaultSanitizer(): SanitizerImpl {
  return (defaultSanitizerInstance ??= new SanitizerImpl());
}

function readOptions(options: unknown, operation: string): object | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(
      `Failed to execute '${operation}': The provided value is not of type 'SetHTMLOptions'.`,
    );
  }
  return options;
}

// Resolves `options.sanitizer`. Safe operations always get a sanitizer (the default baseline when
// none was supplied) and never mutate a caller-supplied one; unsafe ones get null when none was
// supplied, meaning "insert as parsed".
function resolveSanitizer(
  options: unknown,
  safe: boolean,
  operation: string,
): SanitizerImpl | null {
  const parsed = readOptions(options, operation);
  const raw: unknown = parsed === null ? undefined : Reflect.get(parsed, "sanitizer");
  if (raw === undefined) return safe ? defaultSanitizer() : null;
  if (raw === "default") return defaultSanitizer();
  if (typeof raw === "string") {
    throw new TypeError(`Failed to execute '${operation}': invalid sanitizer preset.`);
  }
  if (raw instanceof SanitizerImpl) {
    if (!safe) return raw;
    // Safe insertion applies removeUnsafe() to a copy: the caller's Sanitizer stays untouched.
    const clone = new SanitizerImpl(undefined, readConfiguration(exportConfig(raw._state), false));
    clone.removeUnsafe();
    return clone;
  }
  if (typeof raw === "object" && raw !== null) {
    const instance = new SanitizerImpl(undefined, readConfiguration(raw, !safe));
    if (safe) instance.removeUnsafe();
    return instance;
  }
  throw new TypeError(`Failed to execute '${operation}': invalid sanitizer.`);
}

// --- HTML insertion operations ----------------------------------------------

type InsertionMode = "set" | "append" | "prepend" | "before" | "after" | "replace";

/** Sibling insertions parse in the parent's context; child insertions parse in the receiver's. */
function insertionContext(node: NodeBase, mode: InsertionMode): NodeBase | DetachedDocument | null {
  return mode === "set" || mode === "append" || mode === "prepend" ? node : node.parentNode;
}

function insertFragment(node: NodeBase, fragment: NodeBase, mode: InsertionMode): void {
  if (mode === "set" || mode === "append" || mode === "prepend") {
    callOnTarget(node, mode === "set" ? "replaceChildren" : mode, fragment);
    return;
  }
  const parent: NodeBase | DetachedDocument | null = node.parentNode;
  if (parent === null) return;
  const reference = mode === "after" ? node.nextSibling : node;
  parent.insertBefore(fragment, reference);
  if (mode === "replace") node.remove();
}

/** Parses in the insertion context, sanitizes, and inserts the fragment. */
function insertHTML(
  node: NodeBase,
  html: string,
  sanitizer: SanitizerImpl | null,
  safe: boolean,
  mode: InsertionMode,
  operation: string,
): void {
  const context = insertionContext(node, mode);
  if (context === null) return;
  const hooks = requireHooks(operation);
  // Never materialize declarative shadow roots before sanitizeSubtree runs: moving
  // template.content into a shadow root hides those nodes from childNodes traversal.
  const fragment = asNode(hooks.parseFragment(context, html, true, false), operation);
  if (sanitizer !== null) sanitizeSubtree(fragment, sanitizer._state, safe);
  if (!safe) hooks.applyDeclarativeShadowRoots?.(fragment);
  insertFragment(node, fragment, mode);
}

// --- Streaming insertion ----------------------------------------------------

interface HtmlStreamSink {
  write(chunk: string): void | Promise<void>;
  close(): void | Promise<void>;
  abort(reason: unknown): void | Promise<void>;
}

type WritableStreamConstructor = new (sink: HtmlStreamSink) => WritableStream<string>;

const utf8Encoder = new TextEncoder();

/**
 * Creates the writable stream behind a `stream*HTML` method. Chunks are buffered up to
 * `MAX_STREAM_HTML_BYTES` and inserted in one operation when the stream closes.
 */
function createHtmlStream(apply: (html: string) => void): WritableStream<string> {
  const chunks: string[] = [];
  let bytes = 0;
  const sink: HtmlStreamSink = {
    write(chunk) {
      bytes += utf8Encoder.encode(chunk).length;
      if (bytes > MAX_STREAM_HTML_BYTES) {
        chunks.length = 0;
        return Promise.reject(
          new RangeError(
            `stream*HTML: the buffered markup exceeds the ${MAX_STREAM_HTML_BYTES} byte limit.`,
          ),
        );
      }
      chunks.push(chunk);
    },
    close() {
      apply(chunks.join(""));
      chunks.length = 0;
    },
    abort() {
      chunks.length = 0;
    },
  };
  const constructor: unknown = Reflect.get(globalThis, "WritableStream");
  const Stream = constructor as WritableStreamConstructor;
  return new Stream(sink);
}

// --- Installation -----------------------------------------------------------

type HtmlOperation = (this: unknown, ...args: unknown[]) => unknown;

/** Names one operation and sets its IDL length. */
function nameOperation(operation: Function, name: string, length: number): void {
  const descriptor = (value: unknown): PropertyDescriptor => ({
    value,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(operation, "name", descriptor(name));
  Object.defineProperty(operation, "length", descriptor(length));
}

/**
 * Builds one insertion operation: sync and streaming, safe and unsafe all parse, sanitize and
 * insert through `insertHTML`. Streaming validates its options eagerly and inserts once on close.
 */
function createInsertionOperation(
  name: string,
  safe: boolean,
  mode: InsertionMode,
  stream: boolean,
): HtmlOperation {
  const operation = function (
    this: unknown,
    input: unknown,
    options: unknown = undefined,
  ): unknown {
    const node = asNode(this, name);
    if (stream) {
      const sanitizer = resolveSanitizer(input, safe, name);
      return createHtmlStream((html) => insertHTML(node, html, sanitizer, safe, mode, name));
    }
    const html = String(input);
    const sanitizer = resolveSanitizer(options, safe, name);
    insertHTML(node, html, sanitizer, safe, mode, name);
    return undefined;
  };
  nameOperation(operation, name, stream ? 0 : 1);
  return operation;
}

/** Builds `Document.parseHTML` or `Document.parseHTMLUnsafe`: parse, then sanitize if asked. */
function createParseOperation(name: string, safe: boolean): HtmlOperation {
  const operation = function (html: unknown, options: unknown = undefined): unknown {
    const hooks = requireHooks(name);
    const markup = String(html);
    const sanitizer = resolveSanitizer(options, safe, name);
    const document = asNode(hooks.parseDocument(markup, true), name);
    if (sanitizer !== null) sanitizeSubtree(document, sanitizer._state, safe);
    return document;
  };
  nameOperation(operation, name, 1);
  return operation;
}

// Every insertion operation: [mode, sync name, stream name].
const INSERTION_TABLE: readonly (readonly [InsertionMode, string, string])[] = [
  ["set", "setHTML", "streamHTML"],
  ["append", "appendHTML", "streamAppendHTML"],
  ["prepend", "prependHTML", "streamPrependHTML"],
  ["before", "beforeHTML", "streamBeforeHTML"],
  ["after", "afterHTML", "streamAfterHTML"],
  ["replace", "replaceWithHTML", "streamReplaceWithHTML"],
];

/** Builds the sync and streaming operations for the given modes, safe and unsafe variants. */
function insertionOperationsFor(modes: readonly InsertionMode[]): Record<string, HtmlOperation> {
  const operations: Record<string, HtmlOperation> = {};
  for (const [mode, sync, stream] of INSERTION_TABLE) {
    if (!modes.includes(mode)) continue;
    for (const safe of [true, false]) {
      const suffix = safe ? "" : "Unsafe";
      operations[sync + suffix] = createInsertionOperation(sync + suffix, safe, mode, false);
      operations[stream + suffix] = createInsertionOperation(stream + suffix, safe, mode, true);
    }
  }
  return operations;
}

const ELEMENT_HTML_OPERATIONS = insertionOperationsFor(INSERTION_TABLE.map(([mode]) => mode));
const SHADOW_ROOT_HTML_OPERATIONS = insertionOperationsFor(["set", "append", "prepend"]);
const CHARACTER_DATA_HTML_OPERATIONS = insertionOperationsFor(["before", "after", "replace"]);

/** Defines one operation without replacing a member another module owns. */
function defineOperation(target: object, name: string, operation: HtmlOperation): void {
  const existing = Object.getOwnPropertyDescriptor(target, name);
  // Never touch a member another module owns or a non-configurable one.
  if (existing !== undefined && (typeof existing.value === "function" || !existing.configurable)) {
    return;
  }
  Object.defineProperty(target, name, {
    value: operation,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

/** Installs the Sanitizer interface, the document parsers, and the insertion operations. */
export function installSanitizerApi(targets: SanitizerInstallTargets): {
  Sanitizer: typeof SanitizerImpl;
} {
  activeHooks = targets.hooks;
  const parseHTML = createParseOperation("parseHTML", true);
  const parseHTMLUnsafe = createParseOperation("parseHTMLUnsafe", false);
  for (const target of [targets.Document, targets.DocumentImpl]) {
    if (target === undefined) continue;
    defineOperation(target, "parseHTML", parseHTML);
    defineOperation(target, "parseHTMLUnsafe", parseHTMLUnsafe);
  }
  const prototypes: readonly (readonly [object, Record<string, HtmlOperation>])[] = [
    [targets.Element.prototype, ELEMENT_HTML_OPERATIONS],
    [targets.ShadowRoot.prototype, SHADOW_ROOT_HTML_OPERATIONS],
    [targets.CharacterData.prototype, CHARACTER_DATA_HTML_OPERATIONS],
  ];
  for (const [proto, operations] of prototypes) {
    for (const [name, operation] of Object.entries(operations)) {
      defineOperation(proto, name, operation);
    }
  }
  return { Sanitizer: SanitizerImpl };
}

// Sanitizes every node under `root` after resolving `options.sanitizer`. `safe` defaults to true,
// so unsafe elements, `on*` attributes, and dangerous URLs are removed on top of the config.
export function sanitizeTree(
  root: unknown,
  options?: Idl.SetHTMLOptions | Idl.SetHTMLUnsafeOptions,
  safe = true,
): void {
  const node = asNode(root, "sanitizeTree");
  const sanitizer = resolveSanitizer(options, safe, "sanitizeTree");
  if (sanitizer !== null) sanitizeSubtree(node, sanitizer._state, safe);
}

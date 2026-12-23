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
import type * as Idl from "./idl/types.generated.js";
import {
  EXTRA_EVENT_HANDLERS,
  GLOBAL_EVENT_HANDLERS,
  WINDOW_EVENT_HANDLERS,
} from "./event-handler-names.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

/** The subtree visit budget: a hostile tree cannot keep the sanitizer busy past this many nodes. */
const MAX_SANITIZE_NODES = 1_000_000;
/** The streaming buffer bound, in UTF-8 bytes, for one `stream*HTML` insertion. */
export const MAX_STREAM_HTML_BYTES = 16 * 1024 * 1024;

// Duck-typed node surface: the shim's wrappers and the test fixture both satisfy it structurally.
// Every member is optional; the entry points brand-check `nodeType` before touching the rest.

export interface SanitizerAttributeLike {
  readonly name?: string;
  readonly localName?: string;
  readonly namespaceURI?: string | null;
  readonly value?: string;
}

export interface SanitizerNodeLike {
  readonly nodeType: number;
  readonly localName?: string | null;
  readonly namespaceURI?: string | null;
  readonly nodeName?: string | null;
  readonly target?: string | null;
  readonly childNodes?: ArrayLike<SanitizerNodeLike> | null;
  readonly parentNode?: SanitizerNodeLike | null;
  readonly nextSibling?: SanitizerNodeLike | null;
  readonly content?: SanitizerNodeLike | null;
  readonly attributes?: ArrayLike<SanitizerAttributeLike> | null;
  getAttributeNames?(): string[];
  getAttribute?(name: string): string | null;
  removeAttribute?(name: string): void;
  remove?(): void;
  removeChild?(node: SanitizerNodeLike): unknown;
  insertBefore?(node: SanitizerNodeLike, child: SanitizerNodeLike | null): unknown;
  replaceChildren?(...nodes: unknown[]): void;
  append?(...nodes: unknown[]): void;
  prepend?(...nodes: unknown[]): void;
}

// --- Names, limits, and the baseline-unsafe set -----------------------------

function nodeKey(namespace: string | null, localName: string): string {
  return `${namespace ?? ""}\u0000${localName}`;
}

const XLINK_NS = "http://www.w3.org/1999/xlink";

// Canonical ordering for `get()`: a null namespace sorts first, then namespaces and names compare
// by code unit. https://html.spec.whatwg.org/#compare-sanitizer-items
function compareNamespaceName(
  a: { readonly namespace: string | null; readonly name: string },
  b: { readonly namespace: string | null; readonly name: string },
): number {
  if (a.namespace !== b.namespace) {
    if (a.namespace === null) return -1;
    if (b.namespace === null) return 1;
    return a.namespace < b.namespace ? -1 : 1;
  }
  return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
}

function compareTargets(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

interface SanitizerAttributeName {
  namespace: string | null;
  name: string;
}

interface SanitizerElementEntry {
  namespace: string | null;
  name: string;
  attributes: SanitizerAttributeName[] | null;
  removeAttributes: SanitizerAttributeName[] | null;
}

function elementEntry(
  namespace: string | null,
  name: string,
  attributes: readonly string[] | null = null,
): SanitizerElementEntry {
  return {
    namespace,
    name,
    attributes:
      attributes === null
        ? null
        : attributes.map((attribute) => ({ namespace: null, name: attribute })),
    removeAttributes: null,
  };
}

// The built-in safe baseline: the HTML elements marked unsafe by HTML, the obsolete `frame`
// element, and the SVG `script` and `use` elements. MathML has none, so an explicit MathML
// allowlist keeps `<math><script>`.
// https://html.spec.whatwg.org/#built-in-safe-baseline-configuration
const BASELINE_UNSAFE_ELEMENTS: readonly SanitizerElementEntry[] = [
  elementEntry(HTML_NS, "base"),
  elementEntry(HTML_NS, "embed"),
  elementEntry(HTML_NS, "frame"),
  elementEntry(HTML_NS, "iframe"),
  elementEntry(HTML_NS, "object"),
  elementEntry(HTML_NS, "script"),
  elementEntry(SVG_NS, "script"),
  elementEntry(SVG_NS, "use"),
];

const BASELINE_UNSAFE_KEYS = new Set(
  BASELINE_UNSAFE_ELEMENTS.map((entry) => nodeKey(entry.namespace, entry.name)),
);

// Every event handler content attribute the DOM knows about, in one deduplicated list so
// `removeUnsafe()` cannot drift from the shim's own event handler surface.
const EVENT_HANDLER_ATTRIBUTES: readonly string[] = [
  ...new Set<string>([...GLOBAL_EVENT_HANDLERS, ...WINDOW_EVENT_HANDLERS, ...EXTRA_EVENT_HANDLERS]),
].sort();

const EVENT_HANDLER_SET: ReadonlySet<string> = new Set(EVENT_HANDLER_ATTRIBUTES);

// The built-in navigating URL attributes list: element-and-namespace specific pairs whose value is
// a URL the browser navigates to.
// https://html.spec.whatwg.org/#built-in-navigating-url-attributes-list
const NAVIGATING_URL_ATTRIBUTES: ReadonlyMap<string, ReadonlySet<string>> = new Map([
  [nodeKey(HTML_NS, "a"), new Set([nodeKey(null, "href")])],
  [nodeKey(HTML_NS, "area"), new Set([nodeKey(null, "href")])],
  [nodeKey(HTML_NS, "button"), new Set([nodeKey(null, "formaction")])],
  [nodeKey(HTML_NS, "form"), new Set([nodeKey(null, "action")])],
  [nodeKey(HTML_NS, "input"), new Set([nodeKey(null, "formaction")])],
  [nodeKey(SVG_NS, "a"), new Set([nodeKey(null, "href"), nodeKey(XLINK_NS, "href")])],
  [nodeKey(MATHML_NS, "a"), new Set([nodeKey(null, "href")])],
]);

// SVG animation elements that can turn `attributeName` into an href for a later frame.
const ANIMATING_URL_ATTRIBUTES: ReadonlyMap<string, ReadonlySet<string>> = new Map([
  [nodeKey(SVG_NS, "animate"), new Set([nodeKey(null, "attributeName")])],
  [nodeKey(SVG_NS, "animateTransform"), new Set([nodeKey(null, "attributeName")])],
  [nodeKey(SVG_NS, "set"), new Set([nodeKey(null, "attributeName")])],
]);

// Reads a URL scheme in linear time. The URL Standard strips leading C0 controls and spaces and
// removes tab/LF/CR, so `"  JaVaScRiPt:"` and `"java\tscript:"` both reach "javascript". Returns
// null when no scheme ends before a character a scheme cannot contain.
function urlScheme(value: string): string | null {
  let index = 0;
  while (index < value.length) {
    const code = value.charCodeAt(index);
    if (code > 0x20) break;
    index++;
  }
  let scheme = "";
  while (index < value.length) {
    const code = value.charCodeAt(index);
    if (code === 0x09 || code === 0x0a || code === 0x0d) {
      index++;
      continue;
    }
    if (code === 0x3a) return scheme.length === 0 ? null : asciiLowercase(scheme);
    const isLetter = (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
    const isDigit = code >= 0x30 && code <= 0x39;
    const isSchemePunctuation = code === 0x2b || code === 0x2d || code === 0x2e;
    if (!isLetter && !isDigit && !isSchemePunctuation) return null;
    scheme += String.fromCharCode(code);
    index++;
  }
  return null;
}

function isEventAttributeName(name: string): boolean {
  return name.length > 2 && name.charCodeAt(0) === 0x6f && name.charCodeAt(1) === 0x6e;
}

/** Counts the UTF-8 bytes of a chunk without materializing the encoding. */
function utf8Length(text: string): number {
  let bytes = 0;
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index);
    if (code < 0x80) {
      bytes += 1;
    } else if (code < 0x800) {
      bytes += 2;
    } else if (code >= 0xd800 && code <= 0xdbff && index + 1 < text.length) {
      const next = text.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4;
        index++;
      } else {
        bytes += 3;
      }
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

// --- Attribute records ------------------------------------------------------

interface AttributeRecord {
  readonly name: string;
  readonly localName: string;
  readonly namespace: string | null;
  readonly value: string;
}

function attributeRecord(attribute: SanitizerAttributeLike): AttributeRecord {
  const name = typeof attribute.name === "string" ? attribute.name : "";
  const localName =
    typeof attribute.localName === "string" && attribute.localName.length > 0
      ? attribute.localName
      : name;
  const namespaceURI = attribute.namespaceURI;
  return {
    name,
    localName,
    namespace: typeof namespaceURI === "string" && namespaceURI.length > 0 ? namespaceURI : null,
    value: typeof attribute.value === "string" ? attribute.value : "",
  };
}

// Snapshots an element's attributes before filtering removes any: the live NamedNodeMap must not
// be mutated while it is being read.
function collectAttributes(element: SanitizerNodeLike): AttributeRecord[] {
  const records: AttributeRecord[] = [];
  const list = element.attributes;
  if (list) {
    const length = list.length;
    for (let index = 0; index < length; index++) {
      const attribute = list[index];
      if (attribute) records.push(attributeRecord(attribute));
    }
    if (records.length > 0) return records;
  }
  const names = typeof element.getAttributeNames === "function" ? element.getAttributeNames() : [];
  for (const name of names) {
    const value =
      typeof element.getAttribute === "function" ? (element.getAttribute(name) ?? "") : "";
    records.push({ name, localName: name, namespace: null, value });
  }
  return records;
}

function removeAttributeFrom(element: SanitizerNodeLike, attribute: AttributeRecord): void {
  if (typeof element.removeAttribute === "function") element.removeAttribute(attribute.name);
}

// --- Compiled configuration: every allow/deny check is one Set or Map lookup ---

interface CompiledElementRule {
  readonly attributes: Set<string> | null;
  readonly removeAttributes: Set<string>;
}

interface CompiledSanitizer {
  readonly elementRules: Map<string, CompiledElementRule> | null;
  readonly removeElements: Set<string>;
  readonly replaceElements: Set<string>;
  readonly processingInstructions: Set<string>;
  readonly removeProcessingInstructions: Set<string>;
  readonly attributes: Set<string> | null;
  readonly removeAttributes: Set<string>;
  readonly comments: boolean;
  readonly dataAttributes: boolean;
  readonly javascriptURLs: boolean;
}

function compileElementRule(entry: SanitizerElementEntry): CompiledElementRule {
  return {
    attributes:
      entry.attributes === null
        ? null
        : new Set(
            entry.attributes.map((attribute) => nodeKey(attribute.namespace, attribute.name)),
          ),
    removeAttributes: new Set(
      (entry.removeAttributes ?? []).map((attribute) =>
        nodeKey(attribute.namespace, attribute.name),
      ),
    ),
  };
}

function attributeKeySet(entries: SanitizerAttributeName[] | null): Set<string> | null {
  return entries === null
    ? null
    : new Set(entries.map((entry) => nodeKey(entry.namespace, entry.name)));
}

function elementKeySet(entries: SanitizerElementEntry[] | null): Set<string> {
  const keys = new Set<string>();
  for (const entry of entries ?? []) keys.add(nodeKey(entry.namespace, entry.name));
  return keys;
}

// --- Attribute filtering ----------------------------------------------------

function isDangerousUrl(
  elementNamespace: string,
  elementKey: string,
  attribute: AttributeRecord,
  config: CompiledSanitizer,
): boolean {
  // An explicitly unsafe configuration keeps `javascript:` URLs, as the API allows.
  if (config.javascriptURLs) return false;
  const attributeKey = nodeKey(attribute.namespace, attribute.localName);
  // An animation attribute that names an href is stripped even without a `javascript:` value.
  if (ANIMATING_URL_ATTRIBUTES.get(elementKey)?.has(attributeKey)) {
    return attribute.value === "href" || attribute.value === "xlink:href";
  }
  if (urlScheme(attribute.value) !== "javascript") return false;
  if (NAVIGATING_URL_ATTRIBUTES.get(elementKey)?.has(attributeKey)) return true;
  // MathML allows `href` (in no namespace or XLink) on any of its elements.
  return (
    elementNamespace === MATHML_NS &&
    attribute.localName === "href" &&
    (attribute.namespace === null || attribute.namespace === XLINK_NS)
  );
}

function attributeAllowed(
  elementNamespace: string,
  elementKey: string,
  rule: CompiledElementRule | undefined,
  attribute: AttributeRecord,
  config: CompiledSanitizer,
  safe: boolean,
): boolean {
  const namespace = attribute.namespace;
  const name = attribute.localName;
  const key = nodeKey(namespace, name);

  // `on*` is the primary script-execution vector in inserted markup, so safe mode strips it even
  // when a custom configuration lists it. `removeUnsafe()` removes the same names from the config.
  if (safe && namespace === null && isEventAttributeName(name)) return false;
  // `srcdoc` carries a whole document, scripts included.
  if (safe && namespace === null && name === "srcdoc") return false;

  if (rule !== undefined && rule.removeAttributes.has(key)) return false;

  const globalList = config.attributes;
  const elementList = rule === undefined ? null : rule.attributes;
  if (globalList !== null) {
    const allowedGlobally = globalList.has(key);
    const allowedOnElement = elementList !== null && elementList.has(key);
    if (!allowedGlobally && !allowedOnElement) {
      // `data-*` is its own namespace in allowlist mode: the flag decides it.
      const isDataAttribute = namespace === null && name.startsWith("data-");
      if (!isDataAttribute || config.dataAttributes !== true) return false;
    }
  } else {
    if (elementList !== null && !elementList.has(key)) return false;
    if (config.removeAttributes.has(key)) return false;
  }

  return !isDangerousUrl(elementNamespace, elementKey, attribute, config);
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

type DuplicatePolicy = "throw" | "dedupe";

function normalizeAttributeEntry(raw: unknown, fail: ConfigError): SanitizerAttributeName {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("an attribute name must not be empty");
    return { namespace: null, name: raw };
  }
  if (typeof raw !== "object" || raw === null) {
    throw fail("an attribute must be a string or an object");
  }
  const rawName: unknown = Reflect.get(raw, "name");
  if (typeof rawName !== "string" || rawName.length === 0) {
    throw fail("an attribute needs a name");
  }
  const namespace = normalizeNamespace(Reflect.get(raw, "namespace"), null, fail);
  return { namespace, name: rawName };
}

function attributeListHas(
  entries: readonly SanitizerAttributeName[],
  entry: SanitizerAttributeName,
): boolean {
  const key = nodeKey(entry.namespace, entry.name);
  return entries.some((candidate) => nodeKey(candidate.namespace, candidate.name) === key);
}

function normalizeAttributeList(
  raw: unknown,
  fail: ConfigError,
  duplicates: DuplicatePolicy,
): SanitizerAttributeName[] {
  if (!Array.isArray(raw)) throw fail("an attribute list must be a sequence");
  const entries: SanitizerAttributeName[] = [];
  for (const value of raw as unknown[]) {
    const entry = normalizeAttributeEntry(value, fail);
    if (attributeListHas(entries, entry)) {
      if (duplicates === "throw") throw fail("an attribute list cannot contain duplicates");
      continue;
    }
    entries.push(entry);
  }
  return entries;
}

function normalizeElementEntry(
  raw: unknown,
  fail: ConfigError,
  duplicates: DuplicatePolicy,
): SanitizerElementEntry {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("an element name must not be empty");
    return { namespace: HTML_NS, name: raw, attributes: null, removeAttributes: null };
  }
  if (typeof raw !== "object" || raw === null) {
    throw fail("an element must be a string or an object");
  }
  const rawName: unknown = Reflect.get(raw, "name");
  if (typeof rawName !== "string" || rawName.length === 0) {
    throw fail("an element needs a name");
  }
  const namespace = normalizeNamespace(Reflect.get(raw, "namespace"), HTML_NS, fail);
  const rawAttributes: unknown = Reflect.get(raw, "attributes");
  const rawRemoveAttributes: unknown = Reflect.get(raw, "removeAttributes");
  return {
    namespace,
    name: rawName,
    attributes:
      rawAttributes === undefined ? null : normalizeAttributeList(rawAttributes, fail, duplicates),
    removeAttributes:
      rawRemoveAttributes === undefined
        ? null
        : normalizeAttributeList(rawRemoveAttributes, fail, duplicates),
  };
}

function normalizeElementList(
  raw: unknown,
  fail: ConfigError,
  duplicates: DuplicatePolicy,
): SanitizerElementEntry[] {
  if (!Array.isArray(raw)) throw fail("an element list must be a sequence");
  const entries: SanitizerElementEntry[] = [];
  for (const value of raw as unknown[]) {
    const entry = normalizeElementEntry(value, fail, duplicates);
    if (findElementIndex(entries, entry) >= 0) {
      if (duplicates === "throw") throw fail("an element list cannot contain duplicates");
      continue;
    }
    entries.push(entry);
  }
  return entries;
}

function findElementIndex(entries: SanitizerElementEntry[], entry: SanitizerElementEntry): number {
  const key = nodeKey(entry.namespace, entry.name);
  return entries.findIndex((candidate) => nodeKey(candidate.namespace, candidate.name) === key);
}

function normalizeProcessingInstruction(raw: unknown, fail: ConfigError): string {
  if (typeof raw === "string") {
    if (raw.length === 0) throw fail("a processing instruction target must not be empty");
    return raw;
  }
  if (typeof raw !== "object" || raw === null) {
    throw fail("a processing instruction must be a string or an object");
  }
  const target: unknown = Reflect.get(raw, "target");
  if (typeof target !== "string" || target.length === 0) {
    throw fail("a processing instruction needs a target");
  }
  return target;
}

function normalizeProcessingInstructionList(
  raw: unknown,
  fail: ConfigError,
  duplicates: DuplicatePolicy,
): string[] {
  if (!Array.isArray(raw)) throw fail("a processing instruction list must be a sequence");
  const targets: string[] = [];
  for (const value of raw as unknown[]) {
    const target = normalizeProcessingInstruction(value, fail);
    if (targets.includes(target)) {
      if (duplicates === "throw")
        throw fail("a processing instruction list cannot contain duplicates");
      continue;
    }
    targets.push(target);
  }
  return targets;
}

function readSequence(value: unknown, key: string): unknown[] | null {
  if (value === undefined || value === null) return null;
  if (!Array.isArray(value)) throw constructorError(`${key} must be a sequence`);
  const sequence: unknown[] = value;
  return sequence;
}

/**
 * Reads a `SanitizerConfig`. `permissiveDefaults` selects the omitted-boolean defaults: the
 * constructor keeps them true, while safe insertion starts false and then calls `removeUnsafe()`.
 */
function readConfiguration(raw: object, permissiveDefaults: boolean): SanitizerState {
  const elements = readSequence(Reflect.get(raw, "elements"), "elements");
  const removeElements = readSequence(Reflect.get(raw, "removeElements"), "removeElements");
  const replaceElements = readSequence(
    Reflect.get(raw, "replaceWithChildrenElements"),
    "replaceWithChildrenElements",
  );
  const processingInstructions = readSequence(
    Reflect.get(raw, "processingInstructions"),
    "processingInstructions",
  );
  const removeProcessingInstructions = readSequence(
    Reflect.get(raw, "removeProcessingInstructions"),
    "removeProcessingInstructions",
  );
  const attributes = readSequence(Reflect.get(raw, "attributes"), "attributes");
  const removeAttributes = readSequence(Reflect.get(raw, "removeAttributes"), "removeAttributes");

  if (elements !== null && removeElements !== null) {
    throw constructorError("elements and removeElements cannot both be specified");
  }
  if (attributes !== null && removeAttributes !== null) {
    throw constructorError("attributes and removeAttributes cannot both be specified");
  }
  if (processingInstructions !== null && removeProcessingInstructions !== null) {
    throw constructorError(
      "processingInstructions and removeProcessingInstructions cannot both be specified",
    );
  }

  const rawComments: unknown = Reflect.get(raw, "comments");
  const rawDataAttributes: unknown = Reflect.get(raw, "dataAttributes");
  const rawJavascriptUrls: unknown = Reflect.get(raw, "javascriptURLs");

  const state = new SanitizerState();
  state.elements =
    elements === null ? null : normalizeElementList(elements, constructorError, "throw");
  if (state.elements !== null) canonicalizeElementEntries(state.elements);
  state.removeElements =
    removeElements !== null
      ? normalizeElementList(removeElements, constructorError, "throw")
      : elements === null
        ? []
        : null;
  state.replaceElements =
    replaceElements === null
      ? null
      : normalizeElementList(replaceElements, constructorError, "throw");
  if (state.replaceElements !== null) assertReplaceableElements(state.replaceElements);

  if (processingInstructions !== null) {
    state.processingInstructions = normalizeProcessingInstructionList(
      processingInstructions,
      constructorError,
      "throw",
    );
  } else if (removeProcessingInstructions !== null) {
    state.removeProcessingInstructions = normalizeProcessingInstructionList(
      removeProcessingInstructions,
      constructorError,
      "throw",
    );
  } else if (permissiveDefaults) {
    state.removeProcessingInstructions = [];
  } else {
    state.processingInstructions = [];
  }

  state.attributes =
    attributes === null ? null : normalizeAttributeList(attributes, constructorError, "throw");
  state.removeAttributes =
    removeAttributes !== null
      ? normalizeAttributeList(removeAttributes, constructorError, "throw")
      : attributes === null
        ? []
        : null;

  // `dataAttributes` only has meaning in allowlist mode; the canonicalization that adds an empty
  // `removeAttributes` must not silently drop an explicitly specified flag.
  if (state.attributes === null && rawDataAttributes !== undefined) {
    throw constructorError("dataAttributes cannot be combined with removeAttributes");
  }

  state.comments = rawComments === undefined ? permissiveDefaults : Boolean(rawComments);
  state.dataAttributes =
    rawDataAttributes === undefined
      ? state.attributes !== null && permissiveDefaults
      : Boolean(rawDataAttributes);
  state.javascriptURLs =
    rawJavascriptUrls === undefined ? permissiveDefaults : Boolean(rawJavascriptUrls);

  assertValidConfiguration(state);
  return state;
}

/** The canonical form of an allowed element always carries a `removeAttributes` list. */
function canonicalizeElementEntry(entry: SanitizerElementEntry): SanitizerElementEntry {
  if (entry.attributes === null && entry.removeAttributes === null) entry.removeAttributes = [];
  return entry;
}

function canonicalizeElementEntries(entries: SanitizerElementEntry[]): void {
  for (const entry of entries) canonicalizeElementEntry(entry);
}

const NON_REPLACEABLE_ELEMENTS: readonly SanitizerElementEntry[] = [
  elementEntry(HTML_NS, "html"),
  elementEntry(SVG_NS, "svg"),
  elementEntry(MATHML_NS, "math"),
];

function assertReplaceableElements(entries: readonly SanitizerElementEntry[]): void {
  for (const entry of entries) {
    const key = nodeKey(entry.namespace, entry.name);
    if (
      NON_REPLACEABLE_ELEMENTS.some(
        (candidate) => nodeKey(candidate.namespace, candidate.name) === key,
      )
    ) {
      throw constructorError(`${entry.name} cannot be replaced with its children`);
    }
  }
}

function isCustomDataAttribute(attribute: SanitizerAttributeName): boolean {
  return attribute.namespace === null && attribute.name.startsWith("data-");
}

function intersectsAttributes(
  left: readonly SanitizerAttributeName[],
  right: readonly SanitizerAttributeName[],
): boolean {
  return left.some((entry) => attributeListHas(right, entry));
}

function isSubsetOf(
  subset: readonly SanitizerAttributeName[],
  superset: readonly SanitizerAttributeName[],
): boolean {
  return subset.every((entry) => attributeListHas(superset, entry));
}

function assertValidConfiguration(state: SanitizerState): void {
  assertDisjointElements(state);
  const allowed = state.attributes;
  if (allowed !== null) {
    if (state.elements !== null) {
      for (const entry of state.elements) {
        if (entry.attributes !== null && intersectsAttributes(allowed, entry.attributes)) {
          throw constructorError("a global attribute cannot also be allowed on an element");
        }
        if (entry.removeAttributes !== null && !isSubsetOf(entry.removeAttributes, allowed)) {
          throw constructorError(
            "an element's removeAttributes must be a subset of the global attributes",
          );
        }
        if (
          state.dataAttributes &&
          entry.attributes !== null &&
          entry.attributes.some(isCustomDataAttribute)
        ) {
          throw constructorError(
            "a data attribute cannot be allowed on an element while dataAttributes is true",
          );
        }
      }
    }
    if (state.dataAttributes && allowed.some(isCustomDataAttribute)) {
      throw constructorError("a data attribute cannot be allowed while dataAttributes is true");
    }
    return;
  }

  const removed = state.removeAttributes;
  if (removed === null || state.elements === null) return;
  for (const entry of state.elements) {
    if (entry.attributes !== null && entry.removeAttributes !== null) {
      throw constructorError("an element entry cannot have both attributes and removeAttributes");
    }
    if (entry.attributes !== null && intersectsAttributes(removed, entry.attributes)) {
      throw constructorError("a removed attribute cannot also be allowed on an element");
    }
    if (entry.removeAttributes !== null && intersectsAttributes(removed, entry.removeAttributes)) {
      throw constructorError("a removed attribute cannot also be removed per element");
    }
  }
}

// The three element lists are pairwise disjoint: an entry in two of them has no defined meaning.
function assertDisjointElements(state: SanitizerState): void {
  const allowed = elementKeySet(state.elements);
  const removed = elementKeySet(state.removeElements);
  const replaced = elementKeySet(state.replaceElements);
  for (const key of allowed) {
    if (removed.has(key) || replaced.has(key)) {
      throw constructorError(
        "elements, removeElements, and replaceWithChildrenElements must be disjoint",
      );
    }
  }
  for (const key of removed) {
    if (replaced.has(key)) {
      throw constructorError(
        "elements, removeElements, and replaceWithChildrenElements must be disjoint",
      );
    }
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

interface DefaultElement {
  readonly namespace: string;
  readonly name: string;
  readonly attributes: readonly string[];
}

// Every element the built-in safe default configuration allows, with the per-element attributes it
// grants on top of the global list. Elements with no extra attributes carry an empty allowlist so
// `get()` emits the canonical `attributes: []` form.
const DEFAULT_ELEMENTS: readonly DefaultElement[] = [
  { namespace: MATHML_NS, name: "a", attributes: ["href", "hreflang", "type"] },
  { namespace: MATHML_NS, name: "math", attributes: [] },
  { namespace: MATHML_NS, name: "merror", attributes: [] },
  { namespace: MATHML_NS, name: "mfrac", attributes: [] },
  { namespace: MATHML_NS, name: "mi", attributes: [] },
  { namespace: MATHML_NS, name: "mmultiscripts", attributes: [] },
  { namespace: MATHML_NS, name: "mn", attributes: [] },
  {
    namespace: MATHML_NS,
    name: "mo",
    attributes: [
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
  },
  { namespace: MATHML_NS, name: "mover", attributes: ["accent"] },
  {
    namespace: MATHML_NS,
    name: "mpadded",
    attributes: ["depth", "height", "lspace", "voffset", "width"],
  },
  { namespace: MATHML_NS, name: "mphantom", attributes: [] },
  { namespace: MATHML_NS, name: "mprescripts", attributes: [] },
  { namespace: MATHML_NS, name: "mroot", attributes: [] },
  { namespace: MATHML_NS, name: "mrow", attributes: [] },
  { namespace: MATHML_NS, name: "ms", attributes: [] },
  { namespace: MATHML_NS, name: "mspace", attributes: ["depth", "height", "width"] },
  { namespace: MATHML_NS, name: "msqrt", attributes: [] },
  { namespace: MATHML_NS, name: "mstyle", attributes: [] },
  { namespace: MATHML_NS, name: "msub", attributes: [] },
  { namespace: MATHML_NS, name: "msubsup", attributes: [] },
  { namespace: MATHML_NS, name: "msup", attributes: [] },
  { namespace: MATHML_NS, name: "mtable", attributes: [] },
  { namespace: MATHML_NS, name: "mtd", attributes: ["columnspan", "rowspan"] },
  { namespace: MATHML_NS, name: "mtext", attributes: [] },
  { namespace: MATHML_NS, name: "mtr", attributes: [] },
  { namespace: MATHML_NS, name: "munder", attributes: ["accentunder"] },
  { namespace: MATHML_NS, name: "munderover", attributes: ["accent", "accentunder"] },
  { namespace: MATHML_NS, name: "semantics", attributes: [] },
  { namespace: HTML_NS, name: "a", attributes: ["href", "hreflang", "type"] },
  { namespace: HTML_NS, name: "abbr", attributes: [] },
  { namespace: HTML_NS, name: "address", attributes: [] },
  { namespace: HTML_NS, name: "article", attributes: [] },
  { namespace: HTML_NS, name: "aside", attributes: [] },
  { namespace: HTML_NS, name: "b", attributes: [] },
  { namespace: HTML_NS, name: "bdi", attributes: [] },
  { namespace: HTML_NS, name: "bdo", attributes: [] },
  { namespace: HTML_NS, name: "blockquote", attributes: ["cite"] },
  { namespace: HTML_NS, name: "body", attributes: [] },
  { namespace: HTML_NS, name: "br", attributes: [] },
  { namespace: HTML_NS, name: "caption", attributes: [] },
  { namespace: HTML_NS, name: "cite", attributes: [] },
  { namespace: HTML_NS, name: "code", attributes: [] },
  { namespace: HTML_NS, name: "col", attributes: ["span"] },
  { namespace: HTML_NS, name: "colgroup", attributes: ["span"] },
  { namespace: HTML_NS, name: "data", attributes: ["value"] },
  { namespace: HTML_NS, name: "dd", attributes: [] },
  { namespace: HTML_NS, name: "del", attributes: ["cite", "datetime"] },
  { namespace: HTML_NS, name: "dfn", attributes: [] },
  { namespace: HTML_NS, name: "div", attributes: [] },
  { namespace: HTML_NS, name: "dl", attributes: [] },
  { namespace: HTML_NS, name: "dt", attributes: [] },
  { namespace: HTML_NS, name: "em", attributes: [] },
  { namespace: HTML_NS, name: "figcaption", attributes: [] },
  { namespace: HTML_NS, name: "figure", attributes: [] },
  { namespace: HTML_NS, name: "footer", attributes: [] },
  { namespace: HTML_NS, name: "h1", attributes: [] },
  { namespace: HTML_NS, name: "h2", attributes: [] },
  { namespace: HTML_NS, name: "h3", attributes: [] },
  { namespace: HTML_NS, name: "h4", attributes: [] },
  { namespace: HTML_NS, name: "h5", attributes: [] },
  { namespace: HTML_NS, name: "h6", attributes: [] },
  { namespace: HTML_NS, name: "head", attributes: [] },
  { namespace: HTML_NS, name: "header", attributes: [] },
  { namespace: HTML_NS, name: "hgroup", attributes: [] },
  { namespace: HTML_NS, name: "hr", attributes: [] },
  { namespace: HTML_NS, name: "html", attributes: [] },
  { namespace: HTML_NS, name: "i", attributes: [] },
  { namespace: HTML_NS, name: "ins", attributes: ["cite", "datetime"] },
  { namespace: HTML_NS, name: "kbd", attributes: [] },
  { namespace: HTML_NS, name: "li", attributes: ["value"] },
  { namespace: HTML_NS, name: "main", attributes: [] },
  { namespace: HTML_NS, name: "mark", attributes: [] },
  { namespace: HTML_NS, name: "menu", attributes: [] },
  { namespace: HTML_NS, name: "nav", attributes: [] },
  { namespace: HTML_NS, name: "ol", attributes: ["reversed", "start", "type"] },
  { namespace: HTML_NS, name: "p", attributes: [] },
  { namespace: HTML_NS, name: "pre", attributes: [] },
  { namespace: HTML_NS, name: "q", attributes: [] },
  { namespace: HTML_NS, name: "rp", attributes: [] },
  { namespace: HTML_NS, name: "rt", attributes: [] },
  { namespace: HTML_NS, name: "ruby", attributes: [] },
  { namespace: HTML_NS, name: "s", attributes: [] },
  { namespace: HTML_NS, name: "samp", attributes: [] },
  { namespace: HTML_NS, name: "search", attributes: [] },
  { namespace: HTML_NS, name: "section", attributes: [] },
  { namespace: HTML_NS, name: "small", attributes: [] },
  { namespace: HTML_NS, name: "span", attributes: [] },
  { namespace: HTML_NS, name: "strong", attributes: [] },
  { namespace: HTML_NS, name: "sub", attributes: [] },
  { namespace: HTML_NS, name: "sup", attributes: [] },
  { namespace: HTML_NS, name: "table", attributes: [] },
  { namespace: HTML_NS, name: "tbody", attributes: [] },
  { namespace: HTML_NS, name: "td", attributes: ["colspan", "headers", "rowspan"] },
  { namespace: HTML_NS, name: "tfoot", attributes: [] },
  {
    namespace: HTML_NS,
    name: "th",
    attributes: ["abbr", "colspan", "headers", "rowspan", "scope"],
  },
  { namespace: HTML_NS, name: "thead", attributes: [] },
  { namespace: HTML_NS, name: "time", attributes: ["datetime"] },
  { namespace: HTML_NS, name: "title", attributes: [] },
  { namespace: HTML_NS, name: "tr", attributes: [] },
  { namespace: HTML_NS, name: "u", attributes: [] },
  { namespace: HTML_NS, name: "ul", attributes: [] },
  { namespace: HTML_NS, name: "var", attributes: [] },
  { namespace: HTML_NS, name: "wbr", attributes: [] },
  { namespace: SVG_NS, name: "a", attributes: ["href", "hreflang", "type"] },
  { namespace: SVG_NS, name: "circle", attributes: ["cx", "cy", "pathLength", "r"] },
  { namespace: SVG_NS, name: "defs", attributes: [] },
  { namespace: SVG_NS, name: "desc", attributes: [] },
  { namespace: SVG_NS, name: "ellipse", attributes: ["cx", "cy", "pathLength", "rx", "ry"] },
  { namespace: SVG_NS, name: "foreignObject", attributes: ["height", "width", "x", "y"] },
  { namespace: SVG_NS, name: "g", attributes: [] },
  { namespace: SVG_NS, name: "line", attributes: ["pathLength", "x1", "x2", "y1", "y2"] },
  {
    namespace: SVG_NS,
    name: "marker",
    attributes: [
      "markerHeight",
      "markerUnits",
      "markerWidth",
      "orient",
      "preserveAspectRatio",
      "refX",
      "refY",
      "viewBox",
    ],
  },
  { namespace: SVG_NS, name: "metadata", attributes: [] },
  { namespace: SVG_NS, name: "path", attributes: ["d", "pathLength"] },
  { namespace: SVG_NS, name: "polygon", attributes: ["pathLength", "points"] },
  { namespace: SVG_NS, name: "polyline", attributes: ["pathLength", "points"] },
  {
    namespace: SVG_NS,
    name: "rect",
    attributes: ["height", "pathLength", "rx", "ry", "width", "x", "y"],
  },
  {
    namespace: SVG_NS,
    name: "svg",
    attributes: ["height", "preserveAspectRatio", "viewBox", "width", "x", "y"],
  },
  {
    namespace: SVG_NS,
    name: "text",
    attributes: ["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
  },
  {
    namespace: SVG_NS,
    name: "textPath",
    attributes: ["lengthAdjust", "method", "path", "side", "spacing", "startOffset", "textLength"],
  },
  { namespace: SVG_NS, name: "title", attributes: [] },
  {
    namespace: SVG_NS,
    name: "tspan",
    attributes: ["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
  },
];

function defaultElementEntries(): SanitizerElementEntry[] {
  return DEFAULT_ELEMENTS.map((entry) =>
    elementEntry(entry.namespace, entry.name, entry.attributes),
  );
}

function defaultAttributeEntries(): SanitizerAttributeName[] {
  return DEFAULT_ATTRIBUTES.map((name) => ({ namespace: null, name }));
}

function defaultSafeState(): SanitizerState {
  const state = new SanitizerState();
  state.elements = defaultElementEntries();
  state.attributes = defaultAttributeEntries();
  state.processingInstructions = [];
  state.comments = false;
  state.dataAttributes = false;
  state.javascriptURLs = false;
  return state;
}

// --- Sanitizer state and the tree walk --------------------------------------

class SanitizerState {
  elements: SanitizerElementEntry[] | null = null;
  removeElements: SanitizerElementEntry[] | null = null;
  replaceElements: SanitizerElementEntry[] | null = null;
  processingInstructions: string[] | null = null;
  removeProcessingInstructions: string[] | null = null;
  attributes: SanitizerAttributeName[] | null = null;
  removeAttributes: SanitizerAttributeName[] | null = null;
  comments = false;
  dataAttributes = false;
  javascriptURLs = false;
  compiled: CompiledSanitizer | null = null;
}

function compileState(state: SanitizerState): CompiledSanitizer {
  if (state.compiled !== null) return state.compiled;
  let elementRules: Map<string, CompiledElementRule> | null = null;
  if (state.elements !== null) {
    elementRules = new Map<string, CompiledElementRule>();
    for (const entry of state.elements) {
      elementRules.set(nodeKey(entry.namespace, entry.name), compileElementRule(entry));
    }
  }
  const compiled: CompiledSanitizer = {
    elementRules,
    removeElements: elementKeySet(state.removeElements),
    replaceElements: elementKeySet(state.replaceElements),
    processingInstructions: new Set(state.processingInstructions ?? []),
    removeProcessingInstructions: new Set(state.removeProcessingInstructions ?? []),
    attributes: attributeKeySet(state.attributes),
    removeAttributes: attributeKeySet(state.removeAttributes) ?? new Set<string>(),
    comments: state.comments,
    dataAttributes: state.dataAttributes,
    javascriptURLs: state.javascriptURLs,
  };
  state.compiled = compiled;
  return compiled;
}

function elementNamespace(node: SanitizerNodeLike): string {
  const namespace = node.namespaceURI;
  return typeof namespace === "string" && namespace.length > 0 ? namespace : HTML_NS;
}

function elementLocalName(node: SanitizerNodeLike): string {
  const localName = node.localName;
  if (typeof localName === "string" && localName.length > 0) return localName;
  const name = typeof node.nodeName === "string" ? node.nodeName : "";
  const colon = name.indexOf(":");
  return colon >= 0 ? name.slice(colon + 1) : name;
}

function childNodesOf(node: SanitizerNodeLike): SanitizerNodeLike[] {
  const children = node.childNodes;
  const out: SanitizerNodeLike[] = [];
  if (!children) return out;
  for (let index = 0; index < children.length; index++) {
    const child = children[index];
    if (child) out.push(child);
  }
  return out;
}

function pushChildren(stack: SanitizerNodeLike[], node: SanitizerNodeLike): void {
  const children = node.childNodes;
  if (!children) return;
  for (let index = children.length - 1; index >= 0; index--) {
    const child = children[index];
    if (child) stack.push(child);
  }
}

function removeFromTree(node: SanitizerNodeLike): void {
  if (typeof node.remove === "function") {
    node.remove();
    return;
  }
  const parent = node.parentNode ?? null;
  if (parent !== null && typeof parent.removeChild === "function") parent.removeChild(node);
}

function processingInstructionTarget(node: SanitizerNodeLike): string {
  const target = node.target;
  if (typeof target === "string" && target.length > 0) return target;
  let name = typeof node.nodeName === "string" ? node.nodeName : "";
  if (name.startsWith("?")) name = name.slice(1);
  const space = name.indexOf(" ");
  return space >= 0 ? name.slice(0, space) : name;
}

function processingInstructionAllowed(node: SanitizerNodeLike, config: CompiledSanitizer): boolean {
  const target = processingInstructionTarget(node);
  if (config.removeProcessingInstructions.has(target)) return false;
  return config.processingInstructions.has(target);
}

/** The `.content` fragment of a `<template>`, which innerHTML-style parsing leaves unsanitized. */
function templateContent(
  node: SanitizerNodeLike,
  namespace: string,
  localName: string,
): SanitizerNodeLike | null {
  if (namespace !== HTML_NS || localName !== "template") return null;
  const content = node.content;
  if (!content || typeof content.nodeType !== "number") return null;
  return content;
}

/** Replaces an element with its children, then queues the children for sanitizing. */
function replaceElementWithChildren(node: SanitizerNodeLike, stack: SanitizerNodeLike[]): void {
  const children = childNodesOf(node);
  const parent = node.parentNode ?? null;
  if (parent !== null && typeof parent.insertBefore === "function") {
    for (const child of children) parent.insertBefore(child, node);
  }
  removeFromTree(node);
  for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
}

function sanitizeElement(
  node: SanitizerNodeLike,
  config: CompiledSanitizer,
  safe: boolean,
  stack: SanitizerNodeLike[],
): void {
  const namespace = elementNamespace(node);
  const localName = elementLocalName(node);
  const key = nodeKey(namespace, localName);

  if (safe && BASELINE_UNSAFE_KEYS.has(key)) {
    removeFromTree(node);
    return;
  }

  // Replacing runs before the allowlist check: a page can unwrap an element it does not allow.
  if (config.replaceElements.has(key)) {
    replaceElementWithChildren(node, stack);
    return;
  }

  const rule = config.elementRules === null ? undefined : config.elementRules.get(key);
  const allowed =
    config.elementRules === null ? !config.removeElements.has(key) : rule !== undefined;
  if (!allowed) {
    removeFromTree(node);
    return;
  }

  for (const attribute of collectAttributes(node)) {
    if (!attributeAllowed(namespace, key, rule, attribute, config, safe)) {
      removeAttributeFrom(node, attribute);
    }
  }

  const content = templateContent(node, namespace, localName);
  if (content !== null) pushChildren(stack, content);
  pushChildren(stack, node);
}

/**
 * Sanitizes every node under `root` in one iterative pass: O(N) node visits, O(A) attribute
 * visits, and no recursion, so a 5,000-level tree cannot overflow the call stack.
 */
function sanitizeSubtree(root: SanitizerNodeLike, config: CompiledSanitizer, safe: boolean): void {
  const stack: SanitizerNodeLike[] = [];
  pushChildren(stack, root);
  let visited = 0;
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) break;
    visited++;
    if (visited > MAX_SANITIZE_NODES) {
      throw new RangeError(`Sanitizer: the subtree exceeds the ${MAX_SANITIZE_NODES} node limit.`);
    }
    switch (node.nodeType) {
      case COMMENT_NODE:
        if (!config.comments) removeFromTree(node);
        break;
      case PROCESSING_INSTRUCTION_NODE:
        if (!processingInstructionAllowed(node, config)) removeFromTree(node);
        break;
      case TEXT_NODE:
      case CDATA_SECTION_NODE:
        break;
      case ELEMENT_NODE:
        sanitizeElement(node, config, safe, stack);
        break;
      default:
        // Documents, fragments, and doctypes: keep the node and sanitize its children.
        pushChildren(stack, node);
        break;
    }
  }
}

// --- Sanitizer --------------------------------------------------------------

function touchState(state: SanitizerState): void {
  state.compiled = null;
}

function addElementEntry(entries: SanitizerElementEntry[], entry: SanitizerElementEntry): boolean {
  if (findElementIndex(entries, entry) >= 0) return false;
  entries.push(entry);
  return true;
}

function removeElementEntry(
  entries: SanitizerElementEntry[],
  entry: SanitizerElementEntry,
): boolean {
  const index = findElementIndex(entries, entry);
  if (index < 0) return false;
  entries.splice(index, 1);
  return true;
}

function copyAttributeEntry(entry: SanitizerAttributeName): SanitizerAttributeName {
  return { namespace: entry.namespace, name: entry.name };
}

function copyElementEntry(entry: SanitizerElementEntry): SanitizerElementEntry {
  return {
    namespace: entry.namespace,
    name: entry.name,
    attributes: entry.attributes === null ? null : entry.attributes.map(copyAttributeEntry),
    removeAttributes:
      entry.removeAttributes === null ? null : entry.removeAttributes.map(copyAttributeEntry),
  };
}

function attributeListDifference(
  entries: readonly SanitizerAttributeName[],
  removed: readonly SanitizerAttributeName[],
): SanitizerAttributeName[] {
  return entries.filter((entry) => !attributeListHas(removed, entry)).map(copyAttributeEntry);
}

function attributeListIntersection(
  entries: readonly SanitizerAttributeName[],
  keep: readonly SanitizerAttributeName[],
): SanitizerAttributeName[] {
  return entries.filter((entry) => attributeListHas(keep, entry)).map(copyAttributeEntry);
}

function attributeListsEqual(
  left: readonly SanitizerAttributeName[] | null,
  right: readonly SanitizerAttributeName[] | null,
): boolean {
  if (left === null || right === null) return left === right;
  if (left.length !== right.length) return false;
  return left.every((entry) => attributeListHas(right, entry));
}

function elementEntriesEqual(left: SanitizerElementEntry, right: SanitizerElementEntry): boolean {
  return (
    left.name === right.name &&
    left.namespace === right.namespace &&
    attributeListsEqual(left.attributes, right.attributes) &&
    attributeListsEqual(left.removeAttributes, right.removeAttributes)
  );
}

function cloneSanitizerState(state: SanitizerState): SanitizerState {
  const copy = new SanitizerState();
  copy.elements = state.elements === null ? null : state.elements.map(copyElementEntry);
  copy.removeElements =
    state.removeElements === null ? null : state.removeElements.map(copyElementEntry);
  copy.replaceElements =
    state.replaceElements === null ? null : state.replaceElements.map(copyElementEntry);
  copy.processingInstructions =
    state.processingInstructions === null ? null : state.processingInstructions.slice();
  copy.removeProcessingInstructions =
    state.removeProcessingInstructions === null ? null : state.removeProcessingInstructions.slice();
  copy.attributes = state.attributes === null ? null : state.attributes.map(copyAttributeEntry);
  copy.removeAttributes =
    state.removeAttributes === null ? null : state.removeAttributes.map(copyAttributeEntry);
  copy.comments = state.comments;
  copy.dataAttributes = state.dataAttributes;
  copy.javascriptURLs = state.javascriptURLs;
  return copy;
}

function exportElement(entry: SanitizerElementEntry): Idl.SanitizerElementNamespaceWithAttributes {
  const exported: Idl.SanitizerElementNamespaceWithAttributes = {
    name: entry.name,
    namespace: entry.namespace,
  };
  if (entry.attributes !== null) {
    exported.attributes = sortedAttributes(entry.attributes).map(exportAttribute);
  }
  if (entry.removeAttributes !== null) {
    exported.removeAttributes = sortedAttributes(entry.removeAttributes).map(exportAttribute);
  }
  return exported;
}

function exportElementName(entry: SanitizerElementEntry): Idl.SanitizerElementNamespace {
  return { name: entry.name, namespace: entry.namespace };
}

function exportAttribute(entry: SanitizerAttributeName): Idl.SanitizerAttributeNamespace {
  return { name: entry.name, namespace: entry.namespace };
}

function sortedElements(entries: readonly SanitizerElementEntry[]): SanitizerElementEntry[] {
  return entries.slice().sort(compareNamespaceName);
}

function sortedAttributes(entries: readonly SanitizerAttributeName[]): SanitizerAttributeName[] {
  return entries.slice().sort(compareNamespaceName);
}

function sortedTargets(targets: readonly string[]): string[] {
  return targets.slice().sort(compareTargets);
}

class SanitizerImpl {
  readonly _state: SanitizerState;

  /**
   * `state` is the internal fast path used by `resolveSanitizer` to install an already-built state
   * (a clone of a caller's sanitizer, or a dictionary canonicalized with safe defaults).
   */
  constructor(
    configuration?: Idl.SanitizerConfig | Idl.SanitizerPresets | null,
    state?: SanitizerState,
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

  /** Returns a deep copy: mutating it must not change this sanitizer. */
  get(): Idl.SanitizerConfig {
    const state = this._state;
    const config: Idl.SanitizerConfig = {};
    if (state.elements !== null) {
      config.elements = sortedElements(state.elements).map(exportElement);
    } else if (state.removeElements !== null) {
      config.removeElements = sortedElements(state.removeElements).map(exportElementName);
    }
    if (state.replaceElements !== null) {
      config.replaceWithChildrenElements = sortedElements(state.replaceElements).map(
        exportElementName,
      );
    }
    if (state.processingInstructions !== null) {
      config.processingInstructions = sortedTargets(state.processingInstructions).map((target) => ({
        target,
      }));
    }
    if (state.removeProcessingInstructions !== null) {
      config.removeProcessingInstructions = sortedTargets(state.removeProcessingInstructions).map(
        (target) => ({ target }),
      );
    }
    if (state.attributes !== null) {
      config.attributes = sortedAttributes(state.attributes).map(exportAttribute);
    }
    if (state.removeAttributes !== null) {
      config.removeAttributes = sortedAttributes(state.removeAttributes).map(exportAttribute);
    }
    config.comments = state.comments;
    // `dataAttributes` only exists alongside an allowlist; a blocklist configuration omits it.
    if (state.attributes !== null) config.dataAttributes = state.dataAttributes;
    config.javascriptURLs = state.javascriptURLs;
    return config;
  }

  allowElement(element: Idl.SanitizerElementWithAttributes): boolean {
    const entry = canonicalizeElementEntry(
      normalizeElementEntry(element, memberError("allowElement"), "dedupe"),
    );
    const state = this._state;
    let changed = false;
    if (state.elements !== null) {
      let modified = false;
      if (state.replaceElements !== null) {
        modified = removeElementEntry(state.replaceElements, entry);
      }
      // The entry replaces whatever per-element lists it had before; nothing is merged.
      if (state.attributes !== null) {
        if (entry.attributes !== null) {
          let attributes = attributeListDifference(entry.attributes, state.attributes);
          if (state.dataAttributes) {
            attributes = attributes.filter((attribute) => !isCustomDataAttribute(attribute));
          }
          entry.attributes = attributes;
        }
        if (entry.removeAttributes !== null) {
          entry.removeAttributes = attributeListIntersection(
            entry.removeAttributes,
            state.attributes,
          );
        }
      } else {
        if (entry.attributes !== null) {
          const removeAttributes = entry.removeAttributes ?? [];
          entry.attributes = attributeListDifference(entry.attributes, removeAttributes);
          entry.removeAttributes = null;
          if (state.removeAttributes !== null) {
            entry.attributes = attributeListDifference(entry.attributes, state.removeAttributes);
          }
        }
        if (entry.removeAttributes !== null && state.removeAttributes !== null) {
          entry.removeAttributes = attributeListDifference(
            entry.removeAttributes,
            state.removeAttributes,
          );
        }
      }
      const index = findElementIndex(state.elements, entry);
      if (index < 0) {
        state.elements.push(entry);
        changed = true;
      } else if (!elementEntriesEqual(state.elements[index], entry)) {
        state.elements[index] = entry;
        changed = true;
      }
      changed = changed || modified;
    } else {
      // A blocklist cannot express per-element attribute lists; report no change instead.
      if (entry.attributes !== null || (entry.removeAttributes ?? []).length > 0) return false;
      if (state.replaceElements !== null && removeElementEntry(state.replaceElements, entry)) {
        changed = true;
      }
      if (state.removeElements !== null && removeElementEntry(state.removeElements, entry)) {
        changed = true;
      }
    }
    if (changed) touchState(state);
    return changed;
  }

  removeElement(element: Idl.SanitizerElement): boolean {
    const entry = normalizeElementEntry(element, memberError("removeElement"), "dedupe");
    const state = this._state;
    let changed = false;
    if (state.replaceElements !== null && removeElementEntry(state.replaceElements, entry)) {
      changed = true;
    }
    if (state.elements !== null) {
      if (removeElementEntry(state.elements, entry)) changed = true;
    } else if (state.removeElements !== null && addElementEntry(state.removeElements, entry)) {
      changed = true;
    }
    if (changed) touchState(state);
    return changed;
  }

  replaceElementWithChildren(element: Idl.SanitizerElement): boolean {
    const entry = normalizeElementEntry(
      element,
      memberError("replaceElementWithChildren"),
      "dedupe",
    );
    if (
      NON_REPLACEABLE_ELEMENTS.some(
        (candidate) =>
          nodeKey(candidate.namespace, candidate.name) === nodeKey(entry.namespace, entry.name),
      )
    ) {
      return false;
    }
    const state = this._state;
    let changed = false;
    if (state.elements !== null && removeElementEntry(state.elements, entry)) changed = true;
    if (state.removeElements !== null && removeElementEntry(state.removeElements, entry)) {
      changed = true;
    }
    if (state.replaceElements === null) state.replaceElements = [];
    if (addElementEntry(state.replaceElements, entry)) changed = true;
    if (changed) touchState(state);
    return changed;
  }

  allowProcessingInstruction(pi: Idl.SanitizerPI): boolean {
    const target = normalizeProcessingInstruction(pi, memberError("allowProcessingInstruction"));
    const state = this._state;
    let changed = false;
    if (state.processingInstructions === null) state.processingInstructions = [];
    if (!state.processingInstructions.includes(target)) {
      state.processingInstructions.push(target);
      changed = true;
    }
    if (state.removeProcessingInstructions !== null) {
      const index = state.removeProcessingInstructions.indexOf(target);
      if (index >= 0) {
        state.removeProcessingInstructions.splice(index, 1);
        changed = true;
      }
    }
    if (changed) touchState(state);
    return changed;
  }

  removeProcessingInstruction(pi: Idl.SanitizerPI): boolean {
    const target = normalizeProcessingInstruction(pi, memberError("removeProcessingInstruction"));
    const state = this._state;
    let changed = false;
    if (state.processingInstructions !== null) {
      const index = state.processingInstructions.indexOf(target);
      if (index >= 0) {
        state.processingInstructions.splice(index, 1);
        changed = true;
      }
    }
    if (state.removeProcessingInstructions !== null) {
      if (!state.removeProcessingInstructions.includes(target)) {
        state.removeProcessingInstructions.push(target);
        changed = true;
      }
    }
    if (changed) touchState(state);
    return changed;
  }

  allowAttribute(attribute: Idl.SanitizerAttribute): boolean {
    const entry = normalizeAttributeEntry(attribute, memberError("allowAttribute"));
    const state = this._state;
    if (state.attributes !== null) {
      if (state.dataAttributes && isCustomDataAttribute(entry)) return false;
      if (attributeListHas(state.attributes, entry)) return false;
      removeAttributeFromElementLists(state, entry);
      state.attributes.push(entry);
      touchState(state);
      return true;
    }
    if (state.removeAttributes === null) return false;
    if (!removeAttributeEntry(state.removeAttributes, entry)) return false;
    touchState(state);
    return true;
  }

  removeAttribute(attribute: Idl.SanitizerAttribute): boolean {
    const entry = normalizeAttributeEntry(attribute, memberError("removeAttribute"));
    const state = this._state;
    if (state.attributes !== null) {
      let changed = removeAttributeEntry(state.attributes, entry);
      if (removeAttributeFromElementLists(state, entry)) changed = true;
      if (changed) touchState(state);
      return changed;
    }
    if (state.removeAttributes === null) return false;
    if (attributeListHas(state.removeAttributes, entry)) return false;
    removeAttributeFromElementLists(state, entry);
    state.removeAttributes.push(entry);
    touchState(state);
    return true;
  }

  setComments(allow: boolean): boolean {
    const state = this._state;
    const next = Boolean(allow);
    if (state.comments === next) return false;
    state.comments = next;
    touchState(state);
    return true;
  }

  setDataAttributes(allow: boolean): boolean {
    const state = this._state;
    const next = Boolean(allow);
    if (state.dataAttributes === next) return false;
    state.dataAttributes = next;
    touchState(state);
    return true;
  }

  setJavascriptURLs(allow: boolean): boolean {
    const state = this._state;
    const next = Boolean(allow);
    if (state.javascriptURLs === next) return false;
    state.javascriptURLs = next;
    touchState(state);
    return true;
  }

  /** Applies the built-in safe baseline: unsafe elements, event handler attributes, and
   * `javascript:` URLs. Returns true when the configuration changed.
   * https://html.spec.whatwg.org/#remove-unsafe
   */
  removeUnsafe(): boolean {
    const state = this._state;
    let changed = false;
    for (const element of BASELINE_UNSAFE_ELEMENTS) {
      if (removeElementFromConfig(state, element)) changed = true;
    }
    if (removeEventHandlersFromConfig(state)) changed = true;
    if (state.javascriptURLs) {
      state.javascriptURLs = false;
      changed = true;
    }
    if (changed) touchState(state);
    return changed;
  }
}

function removeElementFromConfig(state: SanitizerState, entry: SanitizerElementEntry): boolean {
  let modified = false;
  if (state.replaceElements !== null && removeElementEntry(state.replaceElements, entry)) {
    modified = true;
  }
  if (state.elements !== null) {
    return removeElementEntry(state.elements, entry) || modified;
  }
  if (state.removeElements === null) return modified;
  if (findElementIndex(state.removeElements, entry) >= 0) return modified;
  state.removeElements.push({
    namespace: entry.namespace,
    name: entry.name,
    attributes: null,
    removeAttributes: null,
  });
  return true;
}

function isEventHandlerAttribute(attribute: SanitizerAttributeName): boolean {
  return attribute.namespace === null && EVENT_HANDLER_SET.has(attribute.name);
}

function removeAttributeEntry(
  entries: SanitizerAttributeName[],
  entry: SanitizerAttributeName,
): boolean {
  const key = nodeKey(entry.namespace, entry.name);
  const index = entries.findIndex(
    (candidate) => nodeKey(candidate.namespace, candidate.name) === key,
  );
  if (index < 0) return false;
  entries.splice(index, 1);
  return true;
}

/** Removes an attribute from every per-element allowlist and blocklist. */
function removeAttributeFromElementLists(
  state: SanitizerState,
  entry: SanitizerAttributeName,
): boolean {
  let changed = false;
  for (const element of state.elements ?? []) {
    if (element.attributes !== null && removeAttributeEntry(element.attributes, entry)) {
      changed = true;
    }
    if (
      element.removeAttributes !== null &&
      removeAttributeEntry(element.removeAttributes, entry)
    ) {
      changed = true;
    }
  }
  return changed;
}

// One pass over every attribute list, then one pass over the event handler names, so the cost is
// O(N + E) rather than a linear scan per handler name.
function removeEventHandlersFromConfig(state: SanitizerState): boolean {
  let changed = false;
  const stripList = (entries: SanitizerAttributeName[] | null): SanitizerAttributeName[] | null => {
    if (entries === null) return null;
    const kept = entries.filter((entry) => !isEventHandlerAttribute(entry));
    if (kept.length === entries.length) return entries;
    changed = true;
    return kept;
  };
  for (const element of state.elements ?? []) {
    element.attributes = stripList(element.attributes);
    element.removeAttributes = stripList(element.removeAttributes);
  }
  if (state.attributes !== null) {
    state.attributes = stripList(state.attributes);
    return changed;
  }
  if (state.removeAttributes === null) return changed;
  const keys = new Set(state.removeAttributes.map((entry) => nodeKey(entry.namespace, entry.name)));
  for (const name of EVENT_HANDLER_ATTRIBUTES) {
    const key = nodeKey(null, name);
    if (keys.has(key)) continue;
    keys.add(key);
    state.removeAttributes.push({ namespace: null, name });
    changed = true;
  }
  return changed;
}

function compiledStateOf(sanitizer: SanitizerImpl): CompiledSanitizer {
  return compileState(sanitizer._state);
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

function requireHooks(operation: string): SanitizerRuntimeHooks {
  if (activeHooks === null) throw illegalInvocation(operation);
  return activeHooks;
}

function illegalInvocation(operation: string): TypeError {
  return new TypeError(`Failed to execute '${operation}': Illegal invocation.`);
}

function asNode(value: unknown, operation: string): SanitizerNodeLike {
  if (typeof value !== "object" || value === null) throw illegalInvocation(operation);
  const nodeType: unknown = Reflect.get(value, "nodeType");
  if (typeof nodeType !== "number") throw illegalInvocation(operation);
  return value as SanitizerNodeLike;
}

function insertionTarget(node: SanitizerNodeLike): SanitizerNodeLike {
  // HTML §8.5.2: setHTML/setHTMLUnsafe on a <template> replaces its content DocumentFragment.
  const ns = typeof node.namespaceURI === "string" ? node.namespaceURI : "";
  const local = typeof node.localName === "string" ? node.localName : "";
  return templateContent(node, ns, local) ?? node;
}

function replaceChildrenOf(
  node: SanitizerNodeLike,
  fragment: SanitizerNodeLike,
  operation: string,
): void {
  const target = insertionTarget(node);
  const replaceChildren = target.replaceChildren;
  if (typeof replaceChildren !== "function") throw illegalInvocation(operation);
  replaceChildren.call(target, fragment);
}

function appendTo(node: SanitizerNodeLike, fragment: SanitizerNodeLike, operation: string): void {
  const target = insertionTarget(node);
  const append = target.append;
  if (typeof append !== "function") throw illegalInvocation(operation);
  append.call(target, fragment);
}

function prependTo(node: SanitizerNodeLike, fragment: SanitizerNodeLike, operation: string): void {
  const target = insertionTarget(node);
  const prepend = target.prepend;
  if (typeof prepend !== "function") throw illegalInvocation(operation);
  prepend.call(target, fragment);
}

function insertBeforeNode(
  parent: SanitizerNodeLike,
  fragment: SanitizerNodeLike,
  child: SanitizerNodeLike,
  operation: string,
): void {
  const insertBefore = parent.insertBefore;
  if (typeof insertBefore !== "function") throw illegalInvocation(operation);
  insertBefore.call(parent, fragment, child);
}

// --- Option resolution ------------------------------------------------------

let defaultSanitizerInstance: SanitizerImpl | null = null;

function defaultSanitizer(): SanitizerImpl {
  if (defaultSanitizerInstance === null) defaultSanitizerInstance = new SanitizerImpl();
  return defaultSanitizerInstance;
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

function createSanitizer(raw: object, permissiveDefaults: boolean): SanitizerImpl {
  return new SanitizerImpl(undefined, readConfiguration(raw, permissiveDefaults));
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
  if (parsed === null) return safe ? defaultSanitizer() : null;
  const raw: unknown = Reflect.get(parsed, "sanitizer");
  if (raw === undefined) return safe ? defaultSanitizer() : null;
  if (raw === "default") return defaultSanitizer();
  if (typeof raw === "string") {
    throw new TypeError(`Failed to execute '${operation}': invalid sanitizer preset.`);
  }
  if (raw instanceof SanitizerImpl) {
    if (!safe) return raw;
    // Safe insertion applies removeUnsafe() to a copy: the caller's Sanitizer stays untouched.
    const clone = new SanitizerImpl(undefined, cloneSanitizerState(raw._state));
    clone.removeUnsafe();
    return clone;
  }
  if (typeof raw === "object" && raw !== null) {
    const instance = createSanitizer(raw, !safe);
    if (safe) instance.removeUnsafe();
    return instance;
  }
  throw new TypeError(`Failed to execute '${operation}': invalid sanitizer.`);
}

function parseFragment(
  context: SanitizerNodeLike,
  html: string,
  sanitizer: SanitizerImpl | null,
  safe: boolean,
  operation: string,
): SanitizerNodeLike {
  const hooks = requireHooks(operation);
  // Never materialize declarative shadow roots before sanitizeSubtree runs: moving
  // template.content into a shadow root hides those nodes from childNodes traversal.
  const fragment = asNode(hooks.parseFragment(context, html, true, false), operation);
  if (sanitizer !== null) sanitizeSubtree(fragment, compiledStateOf(sanitizer), safe);
  if (!safe) hooks.applyDeclarativeShadowRoots?.(fragment);
  return fragment;
}

// --- HTML insertion operations ----------------------------------------------

type InsertionMode = "set" | "append" | "prepend" | "before" | "after" | "replace";

/** Sibling insertions parse in the parent's context; child insertions parse in the receiver's. */
function insertionContext(node: SanitizerNodeLike, mode: InsertionMode): SanitizerNodeLike | null {
  return mode === "set" || mode === "append" || mode === "prepend"
    ? node
    : (node.parentNode ?? null);
}

function insertFragment(
  node: SanitizerNodeLike,
  fragment: SanitizerNodeLike,
  mode: InsertionMode,
  operation: string,
): void {
  switch (mode) {
    case "set":
      replaceChildrenOf(node, fragment, operation);
      return;
    case "append":
      appendTo(node, fragment, operation);
      return;
    case "prepend":
      prependTo(node, fragment, operation);
      return;
    case "before": {
      const parent = node.parentNode ?? null;
      if (parent !== null) insertBeforeNode(parent, fragment, node, operation);
      return;
    }
    case "after":
      insertAfterNode(node, fragment, operation);
      return;
    case "replace":
      replaceNodeWithFragment(node, fragment, operation);
      return;
  }
}

function nameOperation(operation: Function, name: string): void {
  Object.defineProperty(operation, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

/** Builds one sync insertion operation; `safe` selects the default-baseline sanitizing. */
function createInsertionOperation(name: string, safe: boolean, mode: InsertionMode): HtmlOperation {
  const operation = function (this: unknown, input: unknown, options: unknown = undefined): void {
    const node = asNode(this, name);
    const html = String(input);
    const sanitizer = resolveSanitizer(options, safe, name);
    const context = insertionContext(node, mode);
    if (context === null) return;
    insertFragment(node, parseFragment(context, html, sanitizer, safe, name), mode, name);
  };
  nameOperation(operation, name);
  return operation;
}

/** Builds one `stream*HTML` operation, which buffers chunks and inserts once on close. */
function createStreamOperation(name: string, safe: boolean, mode: InsertionMode): HtmlOperation {
  const operation = function (this: unknown, options: unknown = undefined): WritableStream<string> {
    const node = asNode(this, name);
    const sanitizer = resolveSanitizer(options, safe, name);
    return createHtmlStream((html) => {
      const context = insertionContext(node, mode);
      if (context === null) return;
      insertFragment(node, parseFragment(context, html, sanitizer, safe, name), mode, name);
    });
  };
  nameOperation(operation, name);
  return operation;
}

// --- Streaming insertion ----------------------------------------------------

interface HtmlStreamSink {
  write(chunk: string): void | Promise<void>;
  close(): void | Promise<void>;
  abort(reason: unknown): void | Promise<void>;
}

type WritableStreamConstructor = new (sink: HtmlStreamSink) => WritableStream<string>;

class FallbackWriter implements WritableStreamDefaultWriter<string> {
  readonly closed: Promise<void> = Promise.resolve();
  readonly ready: Promise<void> = Promise.resolve();
  _stream: FallbackWritableStream;

  constructor(stream: FallbackWritableStream) {
    this._stream = stream;
  }

  get desiredSize(): number | null {
    return this._stream.locked ? 0 : null;
  }

  write(chunk?: string): Promise<void> {
    return this._stream.writeChunk(chunk === undefined ? "" : String(chunk));
  }

  close(): Promise<void> {
    return this._stream.closeStream();
  }

  abort(reason?: unknown): Promise<void> {
    return this._stream.abortStream(reason);
  }

  releaseLock(): void {
    this._stream.releaseWriter();
  }
}

/** The fallback used only where the host has no `WritableStream` global. */
class FallbackWritableStream implements WritableStream<string> {
  _writer: FallbackWriter | null = null;
  _sink: HtmlStreamSink;
  _closed = false;
  _error: unknown = null;

  constructor(sink: HtmlStreamSink) {
    this._sink = sink;
  }

  get locked(): boolean {
    return this._writer !== null;
  }

  getWriter(): WritableStreamDefaultWriter<string> {
    if (this._writer !== null) throw new TypeError("Invalid state: WritableStream is locked");
    const writer = new FallbackWriter(this);
    this._writer = writer;
    return writer;
  }

  abort(reason?: unknown): Promise<void> {
    return this.abortStream(reason);
  }

  close(): Promise<void> {
    return this.closeStream();
  }

  writeChunk(chunk: string): Promise<void> {
    if (this._error !== null) return Promise.reject(this._error);
    if (this._closed)
      return Promise.reject(new TypeError("Invalid state: WritableStream is closed"));
    const result = this._sink.write(chunk);
    if (result instanceof Promise) {
      return result.catch((error: unknown) => {
        this._error = error;
        throw error;
      });
    }
    return Promise.resolve();
  }

  closeStream(): Promise<void> {
    if (this._error !== null) return Promise.reject(this._error);
    if (this._closed)
      return Promise.reject(new TypeError("Invalid state: WritableStream is closed"));
    this._closed = true;
    const result = this._sink.close();
    return result instanceof Promise ? result : Promise.resolve();
  }

  abortStream(reason: unknown): Promise<void> {
    this._closed = true;
    this._error = reason;
    const result = this._sink.abort(reason);
    return result instanceof Promise ? result : Promise.resolve();
  }

  releaseWriter(): void {
    this._writer = null;
  }
}

/**
 * Creates the writable stream behind a `stream*HTML` method. Chunks are buffered up to
 * `MAX_STREAM_HTML_BYTES` and inserted in one operation when the stream closes.
 */
function createHtmlStream(apply: (html: string) => void): WritableStream<string> {
  const chunks: string[] = [];
  let bytes = 0;
  const sink: HtmlStreamSink = {
    write(chunk) {
      bytes += utf8Length(chunk);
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
      const html = chunks.join("");
      chunks.length = 0;
      apply(html);
    },
    abort() {
      chunks.length = 0;
    },
  };
  const constructor: unknown = Reflect.get(globalThis, "WritableStream");
  if (typeof constructor === "function") {
    const Stream = constructor as WritableStreamConstructor;
    return new Stream(sink);
  }
  return new FallbackWritableStream(sink);
}

function insertAfterNode(
  node: SanitizerNodeLike,
  fragment: SanitizerNodeLike,
  operation: string,
): void {
  const parent = node.parentNode ?? null;
  if (parent === null) return;
  const next = node.nextSibling ?? null;
  if (next === null) appendTo(parent, fragment, operation);
  else insertBeforeNode(parent, fragment, next, operation);
}

function replaceNodeWithFragment(
  node: SanitizerNodeLike,
  fragment: SanitizerNodeLike,
  operation: string,
): void {
  const parent = node.parentNode ?? null;
  if (parent === null) return;
  insertBeforeNode(parent, fragment, node, operation);
  removeFromTree(node);
}

// --- Document parsing -------------------------------------------------------

function parseHTMLOperation(html: unknown, options: unknown = undefined): unknown {
  const hooks = requireHooks("parseHTML");
  const markup = String(html);
  const sanitizer = resolveSanitizer(options, true, "parseHTML");
  const document = asNode(hooks.parseDocument(markup, true), "parseHTML");
  if (sanitizer !== null) sanitizeSubtree(document, compiledStateOf(sanitizer), true);
  return document;
}

function parseHTMLUnsafeOperation(html: unknown, options: unknown = undefined): unknown {
  const hooks = requireHooks("parseHTMLUnsafe");
  const markup = String(html);
  const sanitizer = resolveSanitizer(options, false, "parseHTMLUnsafe");
  const document = asNode(hooks.parseDocument(markup, true), "parseHTMLUnsafe");
  if (sanitizer !== null) sanitizeSubtree(document, compiledStateOf(sanitizer), false);
  return document;
}

// --- Installation -----------------------------------------------------------

type HtmlOperation = (this: unknown, ...args: unknown[]) => unknown;

const ELEMENT_HTML_OPERATIONS: Readonly<Record<string, HtmlOperation>> = {
  setHTML: createInsertionOperation("setHTML", true, "set"),
  setHTMLUnsafe: createInsertionOperation("setHTMLUnsafe", false, "set"),
  appendHTML: createInsertionOperation("appendHTML", true, "append"),
  prependHTML: createInsertionOperation("prependHTML", true, "prepend"),
  beforeHTML: createInsertionOperation("beforeHTML", true, "before"),
  afterHTML: createInsertionOperation("afterHTML", true, "after"),
  replaceWithHTML: createInsertionOperation("replaceWithHTML", true, "replace"),
  appendHTMLUnsafe: createInsertionOperation("appendHTMLUnsafe", false, "append"),
  prependHTMLUnsafe: createInsertionOperation("prependHTMLUnsafe", false, "prepend"),
  beforeHTMLUnsafe: createInsertionOperation("beforeHTMLUnsafe", false, "before"),
  afterHTMLUnsafe: createInsertionOperation("afterHTMLUnsafe", false, "after"),
  replaceWithHTMLUnsafe: createInsertionOperation("replaceWithHTMLUnsafe", false, "replace"),
  streamHTML: createStreamOperation("streamHTML", true, "set"),
  streamAppendHTML: createStreamOperation("streamAppendHTML", true, "append"),
  streamPrependHTML: createStreamOperation("streamPrependHTML", true, "prepend"),
  streamBeforeHTML: createStreamOperation("streamBeforeHTML", true, "before"),
  streamAfterHTML: createStreamOperation("streamAfterHTML", true, "after"),
  streamReplaceWithHTML: createStreamOperation("streamReplaceWithHTML", true, "replace"),
  streamHTMLUnsafe: createStreamOperation("streamHTMLUnsafe", false, "set"),
  streamAppendHTMLUnsafe: createStreamOperation("streamAppendHTMLUnsafe", false, "append"),
  streamPrependHTMLUnsafe: createStreamOperation("streamPrependHTMLUnsafe", false, "prepend"),
  streamBeforeHTMLUnsafe: createStreamOperation("streamBeforeHTMLUnsafe", false, "before"),
  streamAfterHTMLUnsafe: createStreamOperation("streamAfterHTMLUnsafe", false, "after"),
  streamReplaceWithHTMLUnsafe: createStreamOperation(
    "streamReplaceWithHTMLUnsafe",
    false,
    "replace",
  ),
};

const SHADOW_ROOT_HTML_OPERATIONS: Readonly<Record<string, HtmlOperation>> = {
  setHTML: ELEMENT_HTML_OPERATIONS.setHTML,
  setHTMLUnsafe: ELEMENT_HTML_OPERATIONS.setHTMLUnsafe,
  appendHTML: ELEMENT_HTML_OPERATIONS.appendHTML,
  prependHTML: ELEMENT_HTML_OPERATIONS.prependHTML,
  appendHTMLUnsafe: ELEMENT_HTML_OPERATIONS.appendHTMLUnsafe,
  prependHTMLUnsafe: ELEMENT_HTML_OPERATIONS.prependHTMLUnsafe,
  streamHTML: ELEMENT_HTML_OPERATIONS.streamHTML,
  streamAppendHTML: ELEMENT_HTML_OPERATIONS.streamAppendHTML,
  streamPrependHTML: ELEMENT_HTML_OPERATIONS.streamPrependHTML,
  streamHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamHTMLUnsafe,
  streamAppendHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamAppendHTMLUnsafe,
  streamPrependHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamPrependHTMLUnsafe,
};

const CHARACTER_DATA_HTML_OPERATIONS: Readonly<Record<string, HtmlOperation>> = {
  beforeHTML: ELEMENT_HTML_OPERATIONS.beforeHTML,
  afterHTML: ELEMENT_HTML_OPERATIONS.afterHTML,
  replaceWithHTML: ELEMENT_HTML_OPERATIONS.replaceWithHTML,
  beforeHTMLUnsafe: ELEMENT_HTML_OPERATIONS.beforeHTMLUnsafe,
  afterHTMLUnsafe: ELEMENT_HTML_OPERATIONS.afterHTMLUnsafe,
  replaceWithHTMLUnsafe: ELEMENT_HTML_OPERATIONS.replaceWithHTMLUnsafe,
  streamBeforeHTML: ELEMENT_HTML_OPERATIONS.streamBeforeHTML,
  streamAfterHTML: ELEMENT_HTML_OPERATIONS.streamAfterHTML,
  streamReplaceWithHTML: ELEMENT_HTML_OPERATIONS.streamReplaceWithHTML,
  streamBeforeHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamBeforeHTMLUnsafe,
  streamAfterHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamAfterHTMLUnsafe,
  streamReplaceWithHTMLUnsafe: ELEMENT_HTML_OPERATIONS.streamReplaceWithHTMLUnsafe,
};

function installOperation(proto: object, name: string, operation: HtmlOperation): void {
  const existing = Object.getOwnPropertyDescriptor(proto, name);
  if (existing !== undefined) {
    // Never replace a member another module owns, and never touch a non-configurable one.
    if (typeof existing.value === "function" || !existing.configurable) return;
  }
  Object.defineProperty(proto, name, {
    value: operation,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

function installStaticOperation(
  target: Function & { readonly prototype: object },
  name: string,
  operation: HtmlOperation,
): void {
  const existing = Object.getOwnPropertyDescriptor(target, name);
  if (existing !== undefined) {
    if (typeof existing.value === "function" || !existing.configurable) return;
  }
  Object.defineProperty(target, name, {
    value: operation,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

function installOperations(
  proto: object,
  operations: Readonly<Record<string, HtmlOperation>>,
): void {
  for (const name of Object.keys(operations)) installOperation(proto, name, operations[name]);
}

/** Installs the Sanitizer interface, the document parsers, and the insertion operations. */
export function installSanitizerApi(targets: SanitizerInstallTargets): {
  Sanitizer: typeof SanitizerImpl;
} {
  activeHooks = targets.hooks;
  installStaticOperation(targets.Document, "parseHTML", parseHTMLOperation);
  installStaticOperation(targets.Document, "parseHTMLUnsafe", parseHTMLUnsafeOperation);
  if (targets.DocumentImpl !== undefined) {
    installStaticOperation(targets.DocumentImpl, "parseHTML", parseHTMLOperation);
    installStaticOperation(targets.DocumentImpl, "parseHTMLUnsafe", parseHTMLUnsafeOperation);
  }
  installOperations(targets.Element.prototype, ELEMENT_HTML_OPERATIONS);
  installOperations(targets.ShadowRoot.prototype, SHADOW_ROOT_HTML_OPERATIONS);
  installOperations(targets.CharacterData.prototype, CHARACTER_DATA_HTML_OPERATIONS);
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
  if (sanitizer === null) return;
  sanitizeSubtree(node, compiledStateOf(sanitizer), safe);
}

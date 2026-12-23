// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// View Transitions and the CSS Properties & Values API: the page-realm objects, the
// per-document registered-property registry, and the @property / @view-transition
// CSSOM rule parsers. Rust owns cascade and raster snapshots; this module owns the
// JS, WebIDL, and CSSOM surface.

import type * as Idl from "./idl/types.generated.js";
import { cssEscape } from "./cssom-compat.js";
import { serializeCssString } from "./cssom-rules.js";
import { asciiLowercase, parseDeclarationText, splitDeclarations } from "./util/strings.js";
import { finalizeInterface } from "./webidl.js";

const MAX_REGISTERED_PROPERTIES = 4096;
const MAX_VIEW_TRANSITION_TYPES = 256;
const MAX_WAIT_UNTIL_PROMISES = 64;
const MAX_SYNTAX_COMPONENTS = 64;

export { MAX_REGISTERED_PROPERTIES, MAX_VIEW_TRANSITION_TYPES };

const INTERNAL_CONSTRUCT = Symbol("ks-view-transitions-internal");

const SUPPORTED_SYNTAX_TYPES: ReadonlySet<string> = new Set([
  "length",
  "number",
  "percentage",
  "length-percentage",
  "color",
  "image",
  "url",
  "integer",
  "angle",
  "time",
  "resolution",
  "transform-function",
  "custom-ident",
  "transform-list",
  "string",
]);

const CSS_WIDE_KEYWORDS: ReadonlySet<string> = new Set([
  "initial",
  "inherit",
  "unset",
  "revert",
  "revert-layer",
  "default",
]);

type DOMExceptionFactory = (message: string, name: string) => Error;

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

function makeDOMException(
  factory: DOMExceptionFactory | undefined,
  message: string,
  name: string,
): Error {
  return factory === undefined ? new DOMException(message, name) : factory(message, name);
}

function isCssWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

function trimCss(text: string): string {
  let start = 0;
  let end = text.length;
  while (start < end && isCssWhitespaceCode(text.charCodeAt(start))) start++;
  while (end > start && isCssWhitespaceCode(text.charCodeAt(end - 1))) end--;
  return start === 0 && end === text.length ? text : text.slice(start, end);
}

function isIdentCharCode(code: number): boolean {
  return (
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    (code >= 0x30 && code <= 0x39) ||
    code === 0x2d ||
    code === 0x5f ||
    code >= 0x80
  );
}

// The index just past the quoted string that starts at `start`, or -1 when unterminated.
function quotedStringEnd(text: string, start: number): number {
  const quote = text[start];
  let index = start + 1;
  while (index < text.length) {
    if (text[index] === "\\") {
      index += 2;
      continue;
    }
    if (text[index] === quote) return index + 1;
    index++;
  }
  return -1;
}

interface CssEscape {
  readonly value: string;
  readonly end: number;
}

// Reads one CSS escape at `index` (which points at the backslash). A backslash before a
// newline is not an escape inside an identifier, so it fails instead of continuing.
function readCssEscape(text: string, index: number): CssEscape | null {
  const next = text[index + 1];
  if (next === undefined) return null;
  if (isCssWhitespaceCode(next.charCodeAt(0))) return null;
  const hex = /^[0-9a-fA-F]{1,6}/.exec(text.slice(index + 1, index + 7));
  if (hex === null) return { value: next, end: index + 2 };
  const codePoint = Number.parseInt(hex[0], 16);
  let end = index + 1 + hex[0].length;
  if (end < text.length && isCssWhitespaceCode(text.charCodeAt(end))) end++;
  const invalid = codePoint === 0 || codePoint > 0x10ffff;
  const value =
    invalid || (codePoint >= 0xd800 && codePoint <= 0xdfff)
      ? "\uFFFD"
      : String.fromCodePoint(codePoint);
  return { value, end };
}

interface CssIdent {
  readonly value: string;
  readonly end: number;
}

// Reads a CSS identifier, unescaping it. Leading digits are not identifiers, so `10px`
// fails here and reaches the numeric matchers instead.
function readCssIdent(text: string, start: number): CssIdent | null {
  const first = text.charCodeAt(start);
  if (Number.isNaN(first) || (first >= 0x30 && first <= 0x39)) return null;
  if (first === 0x2d && isDigitCode(text.charCodeAt(start + 1))) return null;
  let index = start;
  let value = "";
  while (index < text.length) {
    const ch = text[index];
    if (ch === "\\") {
      const escape = readCssEscape(text, index);
      if (escape === null) return null;
      value += escape.value;
      index = escape.end;
      continue;
    }
    if (!isIdentCharCode(text.charCodeAt(index))) break;
    value += ch;
    index++;
  }
  if (index === start || value === "") return null;
  return { value, end: index };
}

function isDigitCode(code: number): boolean {
  return code >= 0x30 && code <= 0x39;
}

function readCssIdentValue(text: string): string | null {
  const ident = readCssIdent(text, 0);
  return ident !== null && ident.end === text.length ? ident.value : null;
}

interface CssString {
  readonly value: string;
  readonly end: number;
}

function readCssString(text: string, start: number): CssString | null {
  const quote = text[start];
  if (quote !== '"' && quote !== "'") return null;
  let index = start + 1;
  let value = "";
  while (index < text.length) {
    const ch = text[index];
    if (ch === quote) return { value, end: index + 1 };
    if (ch === "\\") {
      const escape = readCssEscape(text, index);
      if (escape === null) return null;
      value += escape.value;
      index = escape.end;
      continue;
    }
    if (ch === "\n" || ch === "\r" || ch === "\f") return null;
    value += ch;
    index++;
  }
  return null;
}

function readCssStringValue(text: string): string | null {
  const string = readCssString(text, 0);
  return string !== null && string.end === text.length ? string.value : null;
}

// The index of the `)` closing the `(` at `open`, or -1 when unbalanced.
function matchingParenEnd(text: string, open: number): number {
  let depth = 0;
  let index = open;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedStringEnd(text, index);
      if (end < 0) return -1;
      index = end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return index;
    }
    index++;
  }
  return -1;
}

// --- ViewTransitionTypeSet --------------------------------------------------

const typeSetStates = new WeakMap<object, Set<string>>();

function typeSetStateOf(self: object): Set<string> {
  const state = typeSetStates.get(self);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

/** The `setlike<DOMString>` type set a `ViewTransition` exposes through `types`. */
export class ViewTransitionTypeSetCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    typeSetStates.set(this, new Set());
  }

  get size(): number {
    return typeSetStateOf(this).size;
  }

  has(value: string): boolean {
    return typeSetStateOf(this).has(toDomString(value));
  }

  add(value: string): ViewTransitionTypeSetCls {
    const state = typeSetStateOf(this);
    const text = toDomString(value);
    if (!state.has(text) && state.size >= MAX_VIEW_TRANSITION_TYPES) return this;
    state.add(text);
    return this;
  }

  delete(value: string): boolean {
    return typeSetStateOf(this).delete(toDomString(value));
  }

  clear(): void {
    typeSetStateOf(this).clear();
  }

  forEach(
    callback: (value: string, key: string, set: ViewTransitionTypeSetCls) => void,
    thisArg?: unknown,
  ): void {
    const state = typeSetStateOf(this);
    if (typeof callback !== "function") {
      throw new TypeError("Failed to execute 'forEach': The callback provided is not callable.");
    }
    for (const value of state) callback.call(thisArg, value, value, this);
  }

  keys(): IterableIterator<string> {
    return typeSetStateOf(this).keys();
  }

  values(): IterableIterator<string> {
    return typeSetStateOf(this).values();
  }

  entries(): IterableIterator<[string, string]> {
    return typeSetStateOf(this).entries();
  }

  [Symbol.iterator](): IterableIterator<string> {
    return typeSetStateOf(this).values();
  }
}

finalizeInterface(ViewTransitionTypeSetCls, {
  name: "ViewTransitionTypeSet",
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
  methodLengths: {
    add: 1,
    has: 1,
    delete: 1,
    forEach: 1,
    clear: 0,
    keys: 0,
    values: 0,
    entries: 0,
  },
});

// --- ViewTransition ---------------------------------------------------------

interface PromiseState<T> {
  readonly promise: Promise<T>;
  settled: boolean;
  resolve(value: T | PromiseLike<T>): void;
  reject(reason?: unknown): void;
}

function createPromiseState<T>(): PromiseState<T> {
  let resolveFn: (value: T | PromiseLike<T>) => void = () => {};
  let rejectFn: (reason?: unknown) => void = () => {};
  const promise = new Promise<T>((resolve, reject) => {
    resolveFn = resolve;
    rejectFn = reject;
  });
  const state: PromiseState<T> = {
    promise,
    settled: false,
    resolve(value) {
      if (state.settled) return;
      state.settled = true;
      resolveFn(value);
    },
    reject(reason) {
      if (state.settled) return;
      state.settled = true;
      rejectFn(reason);
    },
  };
  // A skipped transition rejects ready; an unobserved rejection must not surface.
  promise.catch(() => {});
  return state;
}

type TransitionUpdateCallback = () => unknown;

interface ViewTransitionState {
  readonly root: object | null;
  readonly types: ViewTransitionTypeSetCls;
  readonly updateCallbackDone: PromiseState<undefined>;
  readonly ready: PromiseState<undefined>;
  readonly finished: PromiseState<undefined>;
  readonly waitUntilPromises: Promise<unknown>[];
  readonly isDocumentHidden: () => boolean;
  readonly scheduleFrame: (callback: () => void) => void;
  readonly createDOMException: DOMExceptionFactory | undefined;
  skipped: boolean;
  onClearActive: () => void;
}

const viewTransitionStates = new WeakMap<object, ViewTransitionState>();

function viewTransitionStateOf(self: object): ViewTransitionState {
  const state = viewTransitionStates.get(self);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

// Resolves finished once every waitUntil promise settles. waitUntil may append while
// the earlier batch is awaited, so each pass drains whatever is currently queued.
async function finishAfterWaitUntil(state: ViewTransitionState): Promise<void> {
  let consumed = 0;
  while (consumed < state.waitUntilPromises.length) {
    const pending = state.waitUntilPromises.slice(consumed);
    consumed = state.waitUntilPromises.length;
    await Promise.allSettled(pending);
  }
  if (!state.finished.settled) state.finished.resolve(undefined);
  state.onClearActive();
}

function failViewTransition(state: ViewTransitionState, error: unknown): void {
  if (!state.updateCallbackDone.settled) state.updateCallbackDone.reject(error);
  if (!state.ready.settled) state.ready.reject(error);
  if (!state.finished.settled) state.finished.reject(error);
  state.onClearActive();
}

/** One view transition, with the promise triple and type set WebIDL exposes. */
export class ViewTransitionCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
  }

  get updateCallbackDone(): Promise<undefined> {
    return viewTransitionStateOf(this).updateCallbackDone.promise;
  }

  get ready(): Promise<undefined> {
    return viewTransitionStateOf(this).ready.promise;
  }

  get finished(): Promise<undefined> {
    return viewTransitionStateOf(this).finished.promise;
  }

  skipTransition(): void {
    const state = viewTransitionStateOf(this);
    if (state.skipped || state.finished.settled) return;
    state.skipped = true;
    state.onClearActive();
    if (!state.ready.settled) {
      state.ready.reject(
        makeDOMException(state.createDOMException, "Transition was skipped", "AbortError"),
      );
    }
    // Before updateCallbackDone settles, the lifecycle owns finished.
    if (state.updateCallbackDone.settled) void finishAfterWaitUntil(state);
  }

  get types(): ViewTransitionTypeSetCls {
    return viewTransitionStateOf(this).types;
  }

  get transitionRoot(): object | null {
    return viewTransitionStateOf(this).root;
  }

  waitUntil(promise: unknown): void {
    const state = viewTransitionStateOf(this);
    if (state.finished.settled) return;
    if (state.waitUntilPromises.length >= MAX_WAIT_UNTIL_PROMISES) return;
    state.waitUntilPromises.push(Promise.resolve(promise));
  }
}

finalizeInterface(ViewTransitionCls, {
  name: "ViewTransition",
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
  methodLengths: { skipTransition: 0, waitUntil: 1 },
});

interface ParsedTransitionOptions {
  readonly update: TransitionUpdateCallback | null;
  readonly types: readonly string[];
}

function isUpdateCallback(value: unknown): value is TransitionUpdateCallback {
  return typeof value === "function";
}

// Consumes the `types` iterable by hand: a sequence<DOMString> accepts any iterable,
// and stopping at the cap keeps a hostile infinite iterator from running forever.
function readTransitionTypes(value: unknown): string[] {
  const iteratorMethod: unknown = Reflect.get(Object(value), Symbol.iterator);
  if (typeof iteratorMethod !== "function") {
    throw new TypeError(
      "Failed to execute 'startViewTransition': The 'types' member is not iterable.",
    );
  }
  const iterator: unknown = Reflect.apply(iteratorMethod, value, []);
  const types: string[] = [];
  if (iterator === null || typeof iterator !== "object") return types;
  const next: unknown = Reflect.get(iterator, "next");
  if (typeof next !== "function") return types;
  while (types.length < MAX_VIEW_TRANSITION_TYPES) {
    const step: unknown = Reflect.apply(next, iterator, []);
    if (step === null || typeof step !== "object") return types;
    if (Reflect.get(step, "done") === true) return types;
    types.push(toDomString(Reflect.get(step, "value")));
  }
  return types;
}

function parseTransitionOptions(callbackOptions: unknown): ParsedTransitionOptions {
  if (callbackOptions === undefined || callbackOptions === null) {
    return { update: null, types: [] };
  }
  if (isUpdateCallback(callbackOptions)) return { update: callbackOptions, types: [] };
  if (typeof callbackOptions !== "object") {
    throw new TypeError(
      "Failed to execute 'startViewTransition': The provided value is not a callback or options object.",
    );
  }
  const rawUpdate: unknown = Reflect.get(callbackOptions, "update");
  let update: TransitionUpdateCallback | null = null;
  if (rawUpdate !== undefined && rawUpdate !== null) {
    if (!isUpdateCallback(rawUpdate)) {
      throw new TypeError(
        "Failed to execute 'startViewTransition': The 'update' member is not callable.",
      );
    }
    update = rawUpdate;
  }
  const rawTypes: unknown = Reflect.get(callbackOptions, "types");
  const types = rawTypes === undefined || rawTypes === null ? [] : readTransitionTypes(rawTypes);
  return { update, types };
}

/** Host callbacks the document wiring supplies to the transition lifecycle. */
export interface ViewTransitionHost {
  readonly getDocumentElement: () => object | null;
  readonly isDocumentHidden?: () => boolean;
  readonly scheduleFrame?: (cb: () => void) => void;
  readonly createDOMException?: (message: string, name: string) => Error;
  readonly getTransitionRoot?: (target: object) => object | null;
}

const activeTransitions = new WeakMap<object, ViewTransitionCls>();

/** The transition currently running on `target`, or null. */
export function getActiveViewTransition(target: object): ViewTransitionCls | null {
  return activeTransitions.get(target) ?? null;
}

function resolveTransitionRoot(target: object, host: ViewTransitionHost): object | null {
  if (host.getTransitionRoot === undefined) return host.getDocumentElement();
  return host.getTransitionRoot(target);
}

function createViewTransitionState(
  target: object,
  types: readonly string[],
  host: ViewTransitionHost,
): ViewTransitionState {
  const typeSet = new ViewTransitionTypeSetCls(INTERNAL_CONSTRUCT);
  for (const type of types) typeSet.add(type);
  return {
    root: resolveTransitionRoot(target, host),
    types: typeSet,
    updateCallbackDone: createPromiseState<undefined>(),
    ready: createPromiseState<undefined>(),
    finished: createPromiseState<undefined>(),
    waitUntilPromises: [],
    isDocumentHidden: host.isDocumentHidden ?? (() => false),
    scheduleFrame: host.scheduleFrame ?? ((callback) => queueMicrotask(callback)),
    createDOMException: host.createDOMException,
    skipped: false,
    onClearActive: () => {},
  };
}

// https://drafts.csswg.org/css-view-transitions-2/#start-view-transition
async function runViewTransitionLifecycle(
  state: ViewTransitionState,
  update: TransitionUpdateCallback | null,
): Promise<void> {
  try {
    if (update !== null) await update();
  } catch (error) {
    failViewTransition(state, error);
    return;
  }
  state.updateCallbackDone.resolve(undefined);
  if (state.skipped || state.isDocumentHidden()) {
    if (!state.ready.settled) {
      state.ready.reject(
        makeDOMException(state.createDOMException, "Transition was skipped", "AbortError"),
      );
    }
    await finishAfterWaitUntil(state);
    return;
  }
  await new Promise<void>((resolve) => {
    state.scheduleFrame(() => resolve());
  });
  if (!state.skipped) state.ready.resolve(undefined);
  await finishAfterWaitUntil(state);
}

/** Starts a transition on a document or element; the installed methods call this. */
export function startViewTransitionFor(
  target: object,
  callbackOptions: unknown,
  host: ViewTransitionHost,
): ViewTransitionCls {
  const options = parseTransitionOptions(callbackOptions);
  const existing = activeTransitions.get(target);
  if (existing !== undefined) existing.skipTransition();
  const state = createViewTransitionState(target, options.types, host);
  const transition = new ViewTransitionCls(INTERNAL_CONSTRUCT);
  viewTransitionStates.set(transition, state);
  state.onClearActive = () => {
    if (activeTransitions.get(target) === transition) activeTransitions.delete(target);
  };
  activeTransitions.set(target, transition);
  // The update callback runs after startViewTransition returns, as the spec requires.
  queueMicrotask(() => {
    void runViewTransitionLifecycle(state, options.update);
  });
  return transition;
}

// --- CSS.registerProperty and the property registry ------------------------

/** One registered custom property, frozen after registration. */
export interface RegisteredPropertyDefinition {
  readonly name: string;
  readonly syntax: string;
  readonly inherits: boolean;
  readonly initialValue: string | null;
}

/** The per-document registry `CSS.registerProperty` writes into. */
export interface PropertyRegistry {
  register(definition: unknown): RegisteredPropertyDefinition;
  get(name: string): RegisteredPropertyDefinition | undefined;
  has(name: string): boolean;
  entries(): IterableIterator<[string, RegisteredPropertyDefinition]>;
  readonly size: number;
  clear(): void;
}

/** Builds a property registry; `createDOMException` lets the page's own exception class win. */
export function createPropertyRegistry(createDOMException?: DOMExceptionFactory): PropertyRegistry {
  const definitions = new Map<string, RegisteredPropertyDefinition>();
  const exception = (message: string, name: string): Error =>
    makeDOMException(createDOMException, message, name);
  return {
    register(definition: unknown): RegisteredPropertyDefinition {
      if (
        definition === null ||
        (typeof definition !== "object" && typeof definition !== "function")
      ) {
        throw new TypeError(
          "Failed to execute 'registerProperty' on 'CSS': The provided value is not a PropertyDefinition.",
        );
      }
      const rawName: unknown = Reflect.get(definition, "name");
      if (rawName === undefined) {
        throw new TypeError(
          "Failed to execute 'registerProperty' on 'CSS': Required member name is undefined.",
        );
      }
      const name = toDomString(rawName);
      if (!name.startsWith("--") || name.length <= 2) {
        throw exception("The name provided is not a valid custom property name.", "SyntaxError");
      }
      const rawSyntax: unknown = Reflect.get(definition, "syntax");
      const syntax = rawSyntax === undefined ? "*" : toDomString(rawSyntax);
      const parsedSyntax = parseSyntaxDefinition(syntax);
      if (parsedSyntax === null) {
        throw exception("The syntax provided is not valid.", "SyntaxError");
      }
      const rawInherits: unknown = Reflect.get(definition, "inherits");
      const inherits = rawInherits === undefined ? true : Boolean(rawInherits);
      const rawInitial: unknown = Reflect.get(definition, "initialValue");
      const initialValue = rawInitial === undefined ? null : toDomString(rawInitial);
      if (initialValue !== null && !validateInitialValue(parsedSyntax, initialValue)) {
        throw exception("The initial value provided is not valid.", "SyntaxError");
      }
      if (definitions.has(name)) {
        throw exception(
          "The name provided has already been registered.",
          "InvalidModificationError",
        );
      }
      if (definitions.size >= MAX_REGISTERED_PROPERTIES) {
        throw exception("Too many custom properties are registered.", "QuotaExceededError");
      }
      const registered: RegisteredPropertyDefinition = Object.freeze({
        name,
        syntax,
        inherits,
        initialValue,
      });
      definitions.set(name, registered);
      return registered;
    },
    get(name: string): RegisteredPropertyDefinition | undefined {
      return definitions.get(name);
    },
    has(name: string): boolean {
      return definitions.has(name);
    },
    entries(): IterableIterator<[string, RegisteredPropertyDefinition]> {
      return definitions.entries();
    },
    get size(): number {
      return definitions.size;
    },
    clear(): void {
      definitions.clear();
    },
  };
}

// --- Syntax strings and initial values -------------------------------------

/** One `|`-separated branch of a registered-property syntax string. */
export type SyntaxMultiplier = "" | "+" | "#";

export type SyntaxComponent =
  | { readonly kind: "type"; readonly name: string; readonly multiplier: SyntaxMultiplier }
  | { readonly kind: "custom-ident"; readonly multiplier: SyntaxMultiplier }
  | { readonly kind: "literal"; readonly ident: string; readonly multiplier: SyntaxMultiplier };

/** A parsed syntax string: `*`, or the alternation of its components. */
export interface ParsedSyntax {
  readonly kind: "universal" | "components";
  readonly components: readonly SyntaxComponent[];
}

function readMultiplier(rest: string): SyntaxMultiplier | null {
  if (rest === "") return "";
  return rest === "+" || rest === "#" ? rest : null;
}

function parseSyntaxComponent(text: string): SyntaxComponent | null {
  if (text === "") return null;
  if (text.startsWith("<")) {
    const close = text.indexOf(">");
    if (close < 0) return null;
    const name = text.slice(1, close);
    const multiplier = readMultiplier(text.slice(close + 1));
    if (multiplier === null) return null;
    if (name === "custom-ident") return { kind: "custom-ident", multiplier };
    if (!SUPPORTED_SYNTAX_TYPES.has(name)) return null;
    // A transform list is already a space-separated list, so it takes no multiplier.
    if (name === "transform-list" && multiplier !== "") return null;
    return { kind: "type", name, multiplier };
  }
  const ident = readCssIdent(text, 0);
  if (ident === null) return null;
  const multiplier = readMultiplier(text.slice(ident.end));
  if (multiplier === null) return null;
  if (CSS_WIDE_KEYWORDS.has(asciiLowercase(ident.value))) return null;
  return { kind: "literal", ident: ident.value, multiplier };
}

/** Parses a registered-property syntax string, or null when any branch is invalid. */
export function parseSyntaxDefinition(raw: string): ParsedSyntax | null {
  const text = trimCss(raw);
  if (text === "*") return { kind: "universal", components: [] };
  if (text === "") return null;
  const branches = text.split("|");
  if (branches.length > MAX_SYNTAX_COMPONENTS) return null;
  const components: SyntaxComponent[] = [];
  for (const branch of branches) {
    const component = parseSyntaxComponent(trimCss(branch));
    if (component === null) return null;
    components.push(component);
  }
  return { kind: "components", components };
}

const NUMBER_PATTERN = "[+-]?(?:\\d+(?:\\.\\d*)?|\\.\\d+)(?:[eE][+-]?\\d+)?";
const LENGTH_PATTERN = new RegExp(`^(?:0|(?:${NUMBER_PATTERN})(?:px|cm|mm|q|in|pt|pc))$`, "i");
const PERCENTAGE_PATTERN = new RegExp(`^(?:${NUMBER_PATTERN})%$`);
const NUMBER_PATTERN_FULL = new RegExp(`^(?:${NUMBER_PATTERN})$`);
const INTEGER_PATTERN = /^[+-]?\d+$/;
const ANGLE_PATTERN = new RegExp(`^(?:0|(?:${NUMBER_PATTERN})(?:deg|grad|rad|turn))$`, "i");
const TIME_PATTERN = new RegExp(`^(?:${NUMBER_PATTERN})(?:s|ms)$`, "i");
const RESOLUTION_PATTERN = new RegExp(
  "^(?:\\d+(?:\\.\\d*)?|\\.\\d+)(?:[eE][+-]?\\d+)?(?:dpi|dpcm|dppx|x)$",
  "i",
);
const HEX_COLOR_PATTERN = /^#(?:[0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;

const COLOR_FUNCTIONS: ReadonlySet<string> = new Set([
  "rgb",
  "rgba",
  "hsl",
  "hsla",
  "hwb",
  "lab",
  "lch",
  "oklab",
  "oklch",
  "color",
]);

const IMAGE_FUNCTIONS: ReadonlySet<string> = new Set([
  "url",
  "linear-gradient",
  "radial-gradient",
  "conic-gradient",
]);

const URL_FUNCTIONS: ReadonlySet<string> = new Set(["url"]);

const MATH_FUNCTIONS: ReadonlySet<string> = new Set([
  "calc",
  "min",
  "max",
  "clamp",
  "round",
  "mod",
  "rem",
  "abs",
  "sign",
  "sin",
  "cos",
  "tan",
  "asin",
  "acos",
  "atan",
  "atan2",
  "pow",
  "sqrt",
  "hypot",
  "log",
  "exp",
]);

const FONT_OR_CONTAINER_RELATIVE_UNIT =
  /(?:^|[^a-zA-Z0-9_-])(?:\d+(?:\.\d*)?|\.\d+)(?:em|rem|ex|rex|cap|rcap|ch|rch|ic|ric|lh|rlh|cqw|cqh|cqi|cqb|cqmin|cqmax)(?![a-zA-Z0-9_-])/i;

const VIEWPORT_RELATIVE_UNIT =
  /(?:^|[^a-zA-Z0-9_-])(?:\d+(?:\.\d*)?|\.\d+)(?:vw|vh|vi|vb|vmin|vmax|[sdl]v[whib]|[sdl]vmin|[sdl]vmax)(?![a-zA-Z0-9_-])/i;

const HAS_NUMERIC_LITERAL = /(?:^|[^a-zA-Z0-9_-])(?:\d+(?:\.\d*)?|\.\d+)/;

function stripSignCalls(text: string): string {
  let out = "";
  let index = 0;
  const lowered = asciiLowercase(text);
  while (index < text.length) {
    if (
      lowered.startsWith("sign(", index) &&
      (index === 0 || !isIdentCharCode(text.charCodeAt(index - 1)))
    ) {
      const close = matchingParenEnd(text, index + 4);
      if (close < 0) return text;
      out += "1";
      index = close + 1;
      continue;
    }
    out += text[index];
    index++;
  }
  return out;
}

function isMathValueForType(item: string, typeName: string): boolean {
  if (!isFunctionValue(item, MATH_FUNCTIONS)) return false;
  const open = item.indexOf("(");
  const inner = trimCss(item.slice(open + 1, -1));
  if (inner === "" || !HAS_NUMERIC_LITERAL.test(inner)) return false;
  if (FONT_OR_CONTAINER_RELATIVE_UNIT.test(inner)) return false;
  // Viewport units inside sign(...) resolve to a dimensionless number at computed-value time.
  if (VIEWPORT_RELATIVE_UNIT.test(stripSignCalls(inner))) return false;
  if (typeName === "angle") return /(?:deg|grad|rad|turn)(?![a-zA-Z0-9_-])/i.test(inner);
  if (typeName === "time") return /(?:ms|s)(?![a-zA-Z0-9_-])/i.test(inner);
  if (typeName === "resolution") return /(?:dpi|dpcm|dppx|x)(?![a-zA-Z0-9_-])/i.test(inner);
  if (typeName === "length") return /(?:px|cm|mm|q|in|pt|pc)(?![a-zA-Z0-9_-])/i.test(inner);
  if (typeName === "percentage") return inner.includes("%");
  if (typeName === "length-percentage") {
    return inner.includes("%") || /(?:px|cm|mm|q|in|pt|pc)(?![a-zA-Z0-9_-])/i.test(inner);
  }
  return true;
}

const TRANSFORM_FUNCTIONS: ReadonlySet<string> = new Set([
  "translate",
  "translatex",
  "translatey",
  "translatez",
  "translate3d",
  "scale",
  "scalex",
  "scaley",
  "scalez",
  "scale3d",
  "rotate",
  "rotatex",
  "rotatey",
  "rotatez",
  "rotate3d",
  "skew",
  "skewx",
  "skewy",
  "matrix",
  "matrix3d",
  "perspective",
]);

const NAMED_COLORS: ReadonlySet<string> = new Set(
  (
    "aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue " +
    "blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk " +
    "crimson cyan darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki " +
    "darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon darkseagreen " +
    "darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink deepskyblue " +
    "dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite " +
    "gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki " +
    "lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan " +
    "lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen " +
    "lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen " +
    "magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen " +
    "mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream " +
    "mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid " +
    "palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum " +
    "powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown " +
    "seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen " +
    "steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen"
  ).split(" "),
);

function isFunctionValue(item: string, names: ReadonlySet<string>): boolean {
  const ident = readCssIdent(item, 0);
  if (ident === null || !names.has(asciiLowercase(ident.value))) return false;
  if (item[ident.end] !== "(") return false;
  return matchingParenEnd(item, ident.end) === item.length - 1;
}

function isColorValue(item: string): boolean {
  if (HEX_COLOR_PATTERN.test(item)) return true;
  const ident = readCssIdent(item, 0);
  if (ident !== null && ident.end === item.length) {
    const lowered = asciiLowercase(ident.value);
    return lowered === "transparent" || NAMED_COLORS.has(lowered);
  }
  return isFunctionValue(item, COLOR_FUNCTIONS);
}

function isStringValue(item: string): boolean {
  const string = readCssString(item, 0);
  return string !== null && string.end === item.length;
}

function isTransformFunctionValue(item: string): boolean {
  return isFunctionValue(item, TRANSFORM_FUNCTIONS);
}

function isTransformListValue(item: string): boolean {
  let index = 0;
  let count = 0;
  while (index < item.length) {
    while (index < item.length && isCssWhitespaceCode(item.charCodeAt(index))) index++;
    if (index >= item.length) break;
    const ident = readCssIdent(item, index);
    if (ident === null || !TRANSFORM_FUNCTIONS.has(asciiLowercase(ident.value))) return false;
    if (item[ident.end] !== "(") return false;
    const close = matchingParenEnd(item, ident.end);
    if (close < 0) return false;
    index = close + 1;
    count++;
  }
  return count > 0;
}

function matchesSyntaxItem(component: SyntaxComponent, item: string): boolean {
  if (item === "") return false;
  if (component.kind === "literal") return readCssIdentValue(item) === component.ident;
  if (component.kind === "custom-ident") {
    const ident = readCssIdent(item, 0);
    if (ident === null || ident.end !== item.length) return false;
    return !CSS_WIDE_KEYWORDS.has(asciiLowercase(ident.value));
  }
  switch (component.name) {
    case "length":
      return LENGTH_PATTERN.test(item) || isMathValueForType(item, "length");
    case "percentage":
      return PERCENTAGE_PATTERN.test(item) || isMathValueForType(item, "percentage");
    case "length-percentage":
      return (
        LENGTH_PATTERN.test(item) ||
        PERCENTAGE_PATTERN.test(item) ||
        isMathValueForType(item, "length-percentage")
      );
    case "number":
      return (
        (NUMBER_PATTERN_FULL.test(item) && Number.isFinite(Number(item))) ||
        isMathValueForType(item, "number")
      );
    case "integer":
      return INTEGER_PATTERN.test(item) || isMathValueForType(item, "integer");
    case "angle":
      return ANGLE_PATTERN.test(item) || isMathValueForType(item, "angle");
    case "time":
      return TIME_PATTERN.test(item) || isMathValueForType(item, "time");
    case "resolution":
      return RESOLUTION_PATTERN.test(item) || isMathValueForType(item, "resolution");
    case "color":
      return isColorValue(item);
    case "image":
      return isFunctionValue(item, IMAGE_FUNCTIONS);
    case "url":
      return isFunctionValue(item, URL_FUNCTIONS);
    case "string":
      return isStringValue(item);
    case "transform-function":
      return isTransformFunctionValue(item);
    case "transform-list":
      return isTransformListValue(item);
    default:
      return false;
  }
}

type SplitMode = "space" | "comma";

// Splits on top-level separators, leaving quoted strings and (), [], {} groups intact.
function splitTopLevelItems(text: string, mode: SplitMode): string[] | null {
  const parts: string[] = [];
  let start = 0;
  let depth = 0;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedStringEnd(text, index);
      if (end < 0) return null;
      index = end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
      index++;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
      index++;
      continue;
    }
    const separator = mode === "comma" ? ch === "," : isCssWhitespaceCode(ch.charCodeAt(0));
    if (depth === 0 && separator) {
      parts.push(text.slice(start, index));
      index++;
      if (mode === "space") {
        while (index < text.length && isCssWhitespaceCode(text.charCodeAt(index))) index++;
      }
      start = index;
      continue;
    }
    index++;
  }
  parts.push(text.slice(start));
  return mode === "space" ? parts.filter((part) => trimCss(part) !== "") : parts;
}

function matchesSyntaxComponent(component: SyntaxComponent, value: string): boolean {
  if (component.multiplier === "") return matchesSyntaxItem(component, value);
  const items = splitTopLevelItems(value, component.multiplier === "+" ? "space" : "comma");
  if (items === null || items.length === 0) return false;
  return items.every((item) => matchesSyntaxItem(component, trimCss(item)));
}

// CSS Syntax §5.4.1: EOF auto-closes open blocks, so only a stray closer or an
// unterminated string makes a <declaration-value> unbalanced. A top-level `;` ends it.
function isBalancedDeclarationValue(value: string): boolean {
  const open: string[] = [];
  let index = 0;
  while (index < value.length) {
    const ch = value[index];
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = quotedStringEnd(value, index);
      if (end < 0) return false;
      index = end;
      continue;
    }
    if (ch === "/" && value[index + 1] === "*") {
      const close = value.indexOf("*/", index + 2);
      index = close < 0 ? value.length : close + 2;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      open.push(ch);
      index++;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      const expected = ch === ")" ? "(" : ch === "]" ? "[" : "{";
      if (open.pop() !== expected) return false;
      index++;
      continue;
    }
    if (open.length === 0 && ch === ";") return false;
    index++;
  }
  return true;
}

/**
 * Validates a registered property's initial value: a balanced declaration value that
 * matches one syntax branch, is not a CSS-wide keyword, and does not depend on var().
 */
export function validateInitialValue(syntax: ParsedSyntax, rawValue: string): boolean {
  const value = trimCss(rawValue);
  if (!isBalancedDeclarationValue(value)) return false;
  if (syntax.kind === "universal") return true;
  if (value === "") return false;
  const lowered = asciiLowercase(value);
  if (CSS_WIDE_KEYWORDS.has(lowered)) return false;
  if (lowered.includes("var(") || lowered.includes("env(")) return false;
  for (const component of syntax.components) {
    if (matchesSyntaxComponent(component, value)) return true;
  }
  return false;
}

// --- @property CSSOM rule --------------------------------------------------

/** The descriptors `@property` contributes to a CSSPropertyRule. */
export interface ParsedAtPropertyRule {
  readonly name: string;
  readonly syntax: string;
  readonly inherits: boolean;
  readonly initialValue: string | null;
}

interface CSSPropertyRuleState {
  readonly name: string;
  readonly syntax: string;
  readonly inherits: boolean;
  readonly initialValue: string | null;
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
}

const propertyRuleStates = new WeakMap<object, CSSPropertyRuleState>();

function propertyRuleStateOf(self: object): CSSPropertyRuleState {
  const state = propertyRuleStates.get(self);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

/** The `@property` rule object; the registry seam does not require it to be constructible. */
export class CSSPropertyRuleCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
  }

  get type(): number {
    propertyRuleStateOf(this);
    return 0;
  }

  get name(): string {
    return propertyRuleStateOf(this).name;
  }

  get syntax(): string {
    return propertyRuleStateOf(this).syntax;
  }

  get inherits(): boolean {
    return propertyRuleStateOf(this).inherits;
  }

  get initialValue(): string | null {
    return propertyRuleStateOf(this).initialValue;
  }

  get parentRule(): Idl.CSSRule | null {
    return propertyRuleStateOf(this).parentRule;
  }

  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return propertyRuleStateOf(this).parentStyleSheet;
  }

  get cssText(): string {
    const state = propertyRuleStateOf(this);
    const initial = state.initialValue === null ? "" : ` initial-value: ${state.initialValue};`;
    const syntax = serializeCssString(state.syntax);
    return `@property ${cssEscape(state.name)} { syntax: ${syntax}; inherits: ${state.inherits};${initial} }`;
  }

  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
}

finalizeInterface(CSSPropertyRuleCls, {
  name: "CSSPropertyRule",
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
});

export interface CSSPropertyRuleInit {
  readonly name: string;
  readonly syntax: string;
  readonly inherits: boolean;
  readonly initialValue?: string | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

/** Builds a CSSPropertyRule from parsed descriptors. */
export function createCSSPropertyRule(init: CSSPropertyRuleInit): CSSPropertyRuleCls {
  const rule = new CSSPropertyRuleCls(INTERNAL_CONSTRUCT);
  propertyRuleStates.set(rule, {
    name: init.name,
    syntax: init.syntax,
    inherits: init.inherits,
    initialValue: init.initialValue ?? null,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
  });
  return rule;
}

function parseCustomPropertyPrelude(prelude: string): string | null {
  const text = trimCss(prelude);
  if (text === "") return null;
  let value = "";
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === "\\") {
      const escape = readCssEscape(text, index);
      if (escape === null) return null;
      value += escape.value;
      index = escape.end;
      continue;
    }
    if (!isIdentCharCode(text.charCodeAt(index))) return null;
    value += ch;
    index++;
  }
  if (!value.startsWith("--") || value.length <= 2) return null;
  return value;
}

/** Parses one `@property <name> { ... }` prelude and descriptor block. */
export function parseAtPropertyRule(
  prelude: string,
  declText: string,
): ParsedAtPropertyRule | null {
  const name = parseCustomPropertyPrelude(prelude);
  if (name === null) return null;
  let syntax = "*";
  let inherits = true;
  let initialValue: string | null = null;
  for (const declaration of splitDeclarations(declText)) {
    const parsed = parseDeclarationText(declaration);
    if (parsed === null) continue;
    const descriptor = asciiLowercase(trimCss(parsed.name));
    const value = trimCss(parsed.value);
    if (descriptor === "syntax") {
      const parsedSyntax = readCssStringValue(value);
      if (parsedSyntax !== null) syntax = parsedSyntax;
      continue;
    }
    if (descriptor === "inherits") {
      const lowered = asciiLowercase(value);
      if (lowered === "true") inherits = true;
      else if (lowered === "false") inherits = false;
      continue;
    }
    if (descriptor === "initial-value" && value !== "") initialValue = value;
  }
  return { name, syntax, inherits, initialValue };
}

// --- @view-transition CSSOM rule -------------------------------------------

/** The descriptors `@view-transition` contributes to a CSSViewTransitionRule. */
export interface ParsedViewTransitionRule {
  readonly navigation: string | null;
  readonly types: readonly string[];
}

interface CSSViewTransitionRuleState {
  readonly navigation: string | null;
  readonly types: readonly string[];
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
}

const viewTransitionRuleStates = new WeakMap<object, CSSViewTransitionRuleState>();

function viewTransitionRuleStateOf(self: object): CSSViewTransitionRuleState {
  const state = viewTransitionRuleStates.get(self);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

/** The `@view-transition` rule object. */
export class CSSViewTransitionRuleCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
  }

  get type(): number {
    viewTransitionRuleStateOf(this);
    return 0;
  }

  // The navigation descriptor's initial value is `none`; an omitted descriptor
  // serializes away but still reads as the initial value.
  get navigation(): string {
    return viewTransitionRuleStateOf(this).navigation ?? "none";
  }

  get types(): readonly string[] {
    return viewTransitionRuleStateOf(this).types;
  }

  get parentRule(): Idl.CSSRule | null {
    return viewTransitionRuleStateOf(this).parentRule;
  }

  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return viewTransitionRuleStateOf(this).parentStyleSheet;
  }

  get cssText(): string {
    const state = viewTransitionRuleStateOf(this);
    const parts: string[] = [];
    if (state.navigation !== null) parts.push(`navigation: ${state.navigation};`);
    if (state.types.length > 0) parts.push(`types: ${state.types.join(" ")};`);
    return parts.length === 0 ? "@view-transition { }" : `@view-transition { ${parts.join(" ")} }`;
  }

  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
}

finalizeInterface(CSSViewTransitionRuleCls, {
  name: "CSSViewTransitionRule",
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
});

export interface CSSViewTransitionRuleInit {
  readonly navigation?: string | null;
  readonly types?: readonly string[];
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

/** Builds a CSSViewTransitionRule from parsed descriptors. */
export function createCSSViewTransitionRule(
  init: CSSViewTransitionRuleInit,
): CSSViewTransitionRuleCls {
  const types = Object.freeze((init.types ?? []).slice(0, MAX_VIEW_TRANSITION_TYPES));
  const rule = new CSSViewTransitionRuleCls(INTERNAL_CONSTRUCT);
  viewTransitionRuleStates.set(rule, {
    navigation: init.navigation ?? null,
    types,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
  });
  return rule;
}

// A `types` descriptor is a space-separated <custom-ident> list; one bad token drops
// the whole declaration so the earlier valid value (or the default) survives.
function parseViewTransitionTypes(value: string): readonly string[] | null {
  const text = trimCss(value);
  if (text === "") return [];
  const tokens = text.split(/[ \t\n\r\f]+/);
  if (tokens.length > MAX_VIEW_TRANSITION_TYPES) return null;
  const types: string[] = [];
  for (const token of tokens) {
    const ident = readCssIdentValue(token);
    if (ident === null) return null;
    const lowered = asciiLowercase(ident);
    if (lowered === "none" || CSS_WIDE_KEYWORDS.has(lowered)) return null;
    types.push(ident);
  }
  return types;
}

/** Parses an `@view-transition { ... }` descriptor block. */
export function parseViewTransitionRule(declText: string): ParsedViewTransitionRule {
  let navigation: string | null = null;
  let types: readonly string[] = [];
  for (const declaration of splitDeclarations(declText)) {
    const parsed = parseDeclarationText(declaration);
    if (parsed === null) continue;
    const descriptor = asciiLowercase(trimCss(parsed.name));
    const value = trimCss(parsed.value);
    if (descriptor === "navigation") {
      const lowered = asciiLowercase(value);
      if (lowered === "auto" || lowered === "none") navigation = lowered;
      continue;
    }
    if (descriptor === "types") {
      const parsedTypes = parseViewTransitionTypes(value);
      if (parsedTypes !== null) types = parsedTypes;
    }
  }
  return { navigation, types };
}

// --- Installation ----------------------------------------------------------

/** Options for `installViewTransitionsCompat`, spread over the document wiring. */
export interface ViewTransitionsInstallTargets extends ViewTransitionHost {
  readonly DocumentPrototype: object;
  readonly DetachedDocumentPrototype?: object;
  readonly ElementPrototype: object;
  readonly CSSRuleConstructor?: object;
  readonly CSSNamespace?: { registerProperty?(definition: unknown): void };
  readonly propertyRegistry?: PropertyRegistry;
}

export interface ViewTransitionsCompatInstall {
  readonly propertyRegistry: PropertyRegistry;
  readonly registerProperty: (definition: unknown) => void;
}

function installTransitionSurface(proto: object, host: ViewTransitionHost): void {
  const isTarget = (value: unknown): value is object =>
    value !== null && typeof value === "object" && proto.isPrototypeOf(value);
  Object.defineProperty(proto, "startViewTransition", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function startViewTransition(
      this: object,
      callbackOptions?: unknown,
    ): ViewTransitionCls {
      if (!isTarget(this)) throw new TypeError("Illegal invocation");
      return startViewTransitionFor(this, callbackOptions, host);
    },
  });
  Object.defineProperty(proto, "activeViewTransition", {
    configurable: true,
    enumerable: true,
    get(this: object): ViewTransitionCls | null {
      if (!isTarget(this)) throw new TypeError("Illegal invocation");
      return getActiveViewTransition(this);
    },
  });
}

function installRegisterProperty(
  namespace: { registerProperty?(definition: unknown): void },
  registry: PropertyRegistry,
): void {
  Object.defineProperty(namespace, "registerProperty", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function registerProperty(definition: unknown): undefined {
      registry.register(definition);
      return undefined;
    },
  });
}

function setRuleParent(ruleClass: { readonly prototype: object }, parent: object): void {
  const parentPrototype: unknown = Reflect.get(parent, "prototype");
  if (parentPrototype === null || typeof parentPrototype !== "object") return;
  if (Object.getPrototypeOf(ruleClass.prototype) !== parentPrototype) {
    Object.setPrototypeOf(ruleClass.prototype, parentPrototype);
  }
  if (Object.getPrototypeOf(ruleClass) !== parent) Object.setPrototypeOf(ruleClass, parent);
}

/** Installs the transition surface, the property registry, and the two CSS rule parents. */
export function installViewTransitionsCompat(
  targets: ViewTransitionsInstallTargets,
): ViewTransitionsCompatInstall {
  const registry = targets.propertyRegistry ?? createPropertyRegistry(targets.createDOMException);
  const documentHost: ViewTransitionHost = {
    getDocumentElement: targets.getDocumentElement,
    isDocumentHidden: targets.isDocumentHidden,
    scheduleFrame: targets.scheduleFrame,
    createDOMException: targets.createDOMException,
    getTransitionRoot: () => targets.getDocumentElement(),
  };
  const elementHost: ViewTransitionHost = {
    ...documentHost,
    getTransitionRoot: (target) => target,
  };
  installTransitionSurface(targets.DocumentPrototype, documentHost);
  if (targets.DetachedDocumentPrototype !== undefined) {
    installTransitionSurface(targets.DetachedDocumentPrototype, documentHost);
  }
  installTransitionSurface(targets.ElementPrototype, elementHost);
  if (targets.CSSNamespace !== undefined) {
    installRegisterProperty(targets.CSSNamespace, registry);
  }
  if (targets.CSSRuleConstructor !== undefined) {
    setRuleParent(CSSPropertyRuleCls, targets.CSSRuleConstructor);
    setRuleParent(CSSViewTransitionRuleCls, targets.CSSRuleConstructor);
  }
  return {
    propertyRegistry: registry,
    registerProperty(definition: unknown): void {
      registry.register(definition);
    },
  };
}

/** The interfaces `globals.ts` publishes for this module. */
export const VIEW_TRANSITIONS_INTERFACES = {
  ViewTransition: ViewTransitionCls,
  ViewTransitionTypeSet: ViewTransitionTypeSetCls,
  CSSPropertyRule: CSSPropertyRuleCls,
  CSSViewTransitionRule: CSSViewTransitionRuleCls,
} as const;

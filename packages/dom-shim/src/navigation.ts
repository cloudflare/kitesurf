// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the HTML Navigation API and the same-document navigation state machine behind
// `window.navigation`. https://html.spec.whatwg.org/multipage/nav-history-apis.html#navigation-api

import type * as Idl from "./idl/types.generated.js";
import { domExceptionFactory, defineAccessor, isObjectLike, stateOf } from "./idl-install.js";
import { KsEventTarget } from "./node-base.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsErrorEvent, KsEvent, isEventDefaultPrevented } from "./events/event.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export type {
  NavigationType,
  NavigationHistoryBehavior,
  NavigationFocusReset,
  NavigationScrollBehavior,
  NavigationOptions,
  NavigationNavigateOptions,
  NavigationReloadOptions,
  NavigationUpdateCurrentEntryOptions,
} from "./idl/types.generated.js";
export type NavigationInterceptHandler = () => unknown;
export type NavigationPrecommitHandler = (controller: NavigationPrecommitController) => unknown;
export interface NavigationInterceptOptions {
  precommitHandler?: NavigationPrecommitHandler;
  handler?: NavigationInterceptHandler;
  focusReset?: Idl.NavigationFocusReset;
  scroll?: Idl.NavigationScrollBehavior;
}
export interface NavigationResult {
  committed: Promise<NavigationHistoryEntry>;
  finished: Promise<NavigationHistoryEntry>;
}
export type NavigationCurrentEntryChangeEventInit = Idl.EventInit & {
  navigationType?: Idl.NavigationType | null;
  from: NavigationHistoryEntry;
};

/** The document-side operations the navigation state machine calls back into. */
export interface NavigationHost {
  getCurrentUrl(): string;
  getDocumentUrl?(): string;
  setCurrentUrl?(
    url: string,
    reason: "pushState" | "replaceState" | "hash" | "historyApi" | "navigate",
  ): void;
  onHistoryCommit?(navigationType: Idl.NavigationType, url: string, currentIndex: number): void;
  scrollTo?(x: number, y: number): void;
}

/** Keeps `window.history` and `window.navigation` on one entry list. */
export interface NavigationController {
  readonly navigation: Navigation;
  syncPush(url: string, state?: unknown): NavigationHistoryEntry;
  syncReplace(url: string, state?: unknown): NavigationHistoryEntry;
  syncTraverse(index: number): NavigationHistoryEntry | null;
  abortOngoing(): void;
}

interface EntryState {
  url: string | null;
  key: string;
  id: string;
  index: number;
  sameDocument: boolean;
  state: unknown;
}
interface Deferred<T> {
  readonly promise: Promise<T>;
  readonly resolve: (value: T) => void;
  readonly reject: (reason: unknown) => void;
}
interface OngoingNavigation {
  readonly abortController: AbortController;
  readonly destination: NavigationDestination;
  readonly from: NavigationHistoryEntry;
  readonly targetEntry: NavigationHistoryEntry | null;
  readonly hashChange: boolean;
  readonly documentUrl: string;
  readonly resultCommitted: Deferred<NavigationHistoryEntry>;
  readonly resultFinished: Deferred<NavigationHistoryEntry>;
  readonly transitionCommitted: Deferred<void>;
  readonly transitionFinished: Deferred<void>;
  readonly precommitHandlers: NavigationPrecommitHandler[];
  readonly handlers: NavigationInterceptHandler[];
  readonly performScroll: () => void;
  navigationType: Idl.NavigationType;
  committed: boolean;
  aborted: boolean;
  intercepted: boolean;
  scrolled: boolean;
  redirectCount: number;
  scroll: Idl.NavigationScrollBehavior | null;
}

// A navigation entry list is bounded so a script that navigates forever cannot grow the isolate.
const MAX_ENTRIES = 1000;
const MAX_HANDLERS = 256;
const MAX_REDIRECTS = 20;
const INTERNAL_CONSTRUCT = Symbol("kitesurfNavigationInternalConstruct");

// Captured before page scripts can replace them: navigation runs against the intrinsics the shim
// loaded with, not whatever the page installs later.
const NativeURL = URL;
const NativeAbortController = AbortController;
const NativeDOMException = DOMException;
const nativeStructuredClone =
  typeof globalThis.structuredClone === "function"
    ? globalThis.structuredClone.bind(globalThis)
    : null;
// `typeof globalThis` lacks the workerd globals workers-types declares as consts, so the bare
// `crypto` global is the one the shim reads.
const nativeRandomUUID = (() => {
  try {
    return typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID.bind(crypto)
      : null;
  } catch {
    return null;
  }
})();
const domException = domExceptionFactory(() => NativeDOMException);

let uuidCounter = 0;
function createUuid(): string {
  if (nativeRandomUUID) return nativeRandomUUID();
  // RFC4122 v4 shape from a monotonic counter plus randomness; only the format is observable.
  uuidCounter += 1;
  const suffix = Math.floor(Math.random() * 0xffffffff)
    .toString(16)
    .padStart(8, "0");
  const count = (uuidCounter >>> 0).toString(16).padStart(8, "0");
  return `00000000-0000-4000-8000-${(suffix + count).slice(0, 12)}`;
}

// Structured clone of a navigation state value, so later mutation of the caller's object never
// reaches the stored snapshot and a non-clonable value fails before any state changes.
function cloneState(value: unknown): unknown {
  if (value === undefined) return undefined;
  if (!nativeStructuredClone) {
    if (typeof value === "function" || typeof value === "symbol") {
      throw domException("Failed to clone navigation state.", "DataCloneError");
    }
    return value;
  }
  try {
    return nativeStructuredClone(value);
  } catch (error) {
    if (error instanceof NativeDOMException) throw error;
    throw domException("Failed to clone navigation state.", "DataCloneError");
  }
}

function dictionaryOrUndefined(value: unknown): object | undefined {
  if (value === undefined || value === null) return undefined;
  if (isObjectLike(value)) return value;
  throw new TypeError("The provided value is not of type 'object'.");
}
const readMember = (dict: object | undefined, member: string): unknown =>
  dict === undefined ? undefined : Reflect.get(dict, member);
const isObject = (value: unknown): value is object => typeof value === "object" && value !== null;
const isFormData = (value: unknown): value is Idl.FormData => isObject(value);
const isElement = (value: unknown): value is Idl.Element => isObject(value);
const toCallable =
  (value: Function) =>
  (...args: unknown[]) =>
    Reflect.apply(value, undefined, args);

function enumValue<T extends string>(raw: unknown, allowed: readonly T[], typeName: string): T {
  const value = String(raw);
  for (const candidate of allowed) if (value === candidate) return candidate;
  throw new TypeError(
    `The provided value '${value}' is not a valid enum value of type ${typeName}.`,
  );
}
const NAV_TYPES = ["push", "replace", "reload", "traverse"] as const;
const HISTORY_TYPES = ["auto", "push", "replace"] as const;
const TRANSITION_TYPES = ["after-transition", "manual"] as const;

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}
const earlyError = (error: unknown): NavigationResult => ({
  committed: Promise.reject(error),
  finished: Promise.reject(error),
});
const errorResult = (message: string, name: string): NavigationResult =>
  earlyError(domException(message, name));
const abortReason = (): Error => domException("Navigation was aborted.", "AbortError");
const methodError =
  (iface: string, method: string) =>
  (detail: string, name = "InvalidStateError"): Error =>
    domException(`Failed to execute '${method}' on '${iface}': ${detail}`, name);
const methodTypeError =
  (iface: string, method: string) =>
  (detail: string): TypeError =>
    new TypeError(`Failed to execute '${method}' on '${iface}': ${detail}`);
const redirectError = methodError("NavigationPrecommitController", "redirect");
const addHandlerError = methodError("NavigationPrecommitController", "addHandler");
const addHandlerTypeError = methodTypeError("NavigationPrecommitController", "addHandler");
const interceptError = methodError("NavigateEvent", "intercept");
const interceptTypeError = methodTypeError("NavigateEvent", "intercept");
const scrollError = methodError("NavigateEvent", "scroll");
const updateError = methodTypeError("Navigation", "updateCurrentEntry");
const constructError =
  (iface: string) =>
  (detail: string): TypeError =>
    new TypeError(`Failed to construct '${iface}': ${detail}`);
const navigateEventError = constructError("NavigateEvent");
const currentEntryChangeError = constructError("NavigationCurrentEntryChangeEvent");

function messageOf(reason: unknown): string {
  try {
    if (typeof reason === "string") return reason;
    const message = isObjectLike(reason) ? Reflect.get(reason, "message") : undefined;
    return typeof message === "string" ? message : String(reason);
  } catch {
    return "";
  }
}
function parseUrl(value: string, base?: string): URL | null {
  try {
    return new NativeURL(value, base);
  } catch {
    return null;
  }
}
function withoutFragment(url: URL): string {
  const href = url.href;
  const hash = href.indexOf("#");
  return hash < 0 ? href : href.slice(0, hash);
}
// Comparing full hrefs (rather than URL.hash) keeps the presence of an empty '#' significant.
function isFragmentChange(from: URL | null, to: URL | null): boolean {
  return (
    from !== null &&
    to !== null &&
    withoutFragment(from) === withoutFragment(to) &&
    from.href !== to.href
  );
}
// Opaque origins and javascript: URLs are never interceptable.
function sameOrigin(target: URL, base: URL | null): boolean {
  if (!base || target.protocol === "javascript:") return false;
  if (target.origin === "null" || base.origin === "null") return false;
  return target.origin === base.origin;
}
const historyReason = (
  type: Idl.NavigationType,
  hashChange: boolean,
): "pushState" | "replaceState" | "hash" | "historyApi" =>
  hashChange
    ? "hash"
    : type === "push"
      ? "pushState"
      : type === "replace"
        ? "replaceState"
        : "historyApi";
const isAbortSignal = (value: unknown): value is AbortSignal =>
  isObject(value) &&
  typeof Reflect.get(value, "aborted") === "boolean" &&
  typeof Reflect.get(value, "addEventListener") === "function";

// EventHandler IDL attributes are real listeners added when first set, so they keep their
// registration order against addEventListener calls and replacing one never moves it.
interface HandlerSlot {
  fn: Idl.EventHandler;
  readonly wrapper: (event: Idl.Event) => void;
}
const handlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();
const isHandler = (value: unknown): value is Idl.EventHandler =>
  typeof value === "function" || isObjectLike(value);
const isEventTarget = (value: unknown): value is KsEventTarget =>
  isObject(value) && typeof Reflect.get(value, "addEventListener") === "function";
function defineEventHandlers(proto: object, types: readonly string[]): void {
  for (const type of types) {
    defineAccessor(
      proto,
      "on" + type,
      function (this: unknown): Idl.EventHandler {
        return isObject(this) ? (handlerSlots.get(this)?.get(type)?.fn ?? null) : null;
      },
      function (this: unknown, value: unknown): void {
        if (!isEventTarget(this)) return;
        const target = this;
        const slots = handlerSlots.get(target) ?? new Map<string, HandlerSlot>();
        handlerSlots.set(target, slots);
        const prev = slots.get(type);
        if (!isHandler(value)) {
          slots.delete(type);
          if (prev) target.removeEventListener(type, prev.wrapper);
          return;
        }
        if (prev) {
          prev.fn = value;
          return;
        }
        const wrapper = (event: Idl.Event) => {
          const handler = slots.get(type)?.fn;
          const callable =
            typeof handler === "function"
              ? handler
              : isObjectLike(handler)
                ? Reflect.get(handler, "handleEvent")
                : undefined;
          if (typeof callable !== "function") return;
          const thisArg = typeof handler === "function" ? target : handler;
          if (Reflect.apply(callable, thisArg, [event]) === false) event.preventDefault();
        };
        slots.set(type, { fn: value, wrapper });
        target.addEventListener(type, wrapper);
      },
    );
  }
}

function recordAccessors<T extends object>(
  proto: object,
  states: WeakMap<object, T>,
  names: readonly (keyof T & string)[],
): void {
  for (const name of names) {
    defineAccessor(proto, name, function (this: unknown) {
      return stateOf(states, this)[name];
    });
  }
}

const entryStates = new WeakMap<object, EntryState>();
const activationStates = new WeakMap<
  object,
  {
    from: NavigationHistoryEntry | null;
    entry: NavigationHistoryEntry;
    navigationType: Idl.NavigationType;
  }
>();
interface NavigateEventState {
  navigationType: Idl.NavigationType;
  destination: NavigationDestination;
  canIntercept: boolean;
  userInitiated: boolean;
  hashChange: boolean;
  signal: AbortSignal;
  formData: Idl.FormData | null;
  downloadRequest: string | null;
  info: unknown;
  hasUAVisualTransition: boolean;
  sourceElement: Idl.Element | null;
  ongoing: OngoingNavigation | null;
}
const eventStates = new WeakMap<object, NavigateEventState>();
const changeStates = new WeakMap<
  object,
  { navigationType: Idl.NavigationType | null; from: NavigationHistoryEntry }
>();
const entryState = (target: object) => stateOf(entryStates, target);
const eventState = (target: object) => stateOf(eventStates, target);

function destinationFor(
  url: string,
  sameDocument: boolean,
  state: unknown,
  entry?: NavigationHistoryEntry,
  key = entry?.key ?? "",
): NavigationDestination {
  return new NavigationDestination(INTERNAL_CONSTRUCT, {
    url,
    key,
    id: entry?.id ?? "",
    index: entry?.index ?? -1,
    sameDocument,
    state,
  });
}
function entryFor(
  url: string | null,
  state: unknown,
  index: number,
  key = createUuid(),
): NavigationHistoryEntry {
  return new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
    url,
    key,
    id: createUuid(),
    index,
    sameDocument: true,
    state,
  });
}

export class NavigationHistoryEntry extends KsEventTarget {
  declare readonly url: string | null;
  declare readonly key: string;
  declare readonly id: string;
  declare readonly index: number;
  declare readonly sameDocument: boolean;
  declare ondispose: Idl.EventHandler;
  constructor(token: symbol, init: EntryState) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    entryStates.set(this, { ...init });
  }
  getState(): unknown {
    return cloneState(entryState(this).state);
  }
  _setIndex(index: number): void {
    entryState(this).index = index;
  }
  _setState(state: unknown): void {
    entryState(this).state = state;
  }
  _dispose(): void {
    const state = entryState(this);
    if (state.index === -1) return;
    state.index = -1;
    dispatchTrustedOnKey(this, new KsEvent("dispose", { bubbles: false, cancelable: false }));
  }
}

export class NavigationDestination {
  declare readonly url: string;
  declare readonly key: string;
  declare readonly id: string;
  declare readonly index: number;
  declare readonly sameDocument: boolean;
  constructor(token: symbol, init: EntryState) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    entryStates.set(this, { ...init, url: init.url ?? "" });
  }
  getState(): unknown {
    return cloneState(entryState(this).state);
  }
  _redirect(url: string, state: unknown): void {
    const record = entryState(this);
    record.url = url;
    record.state = state;
  }
  _setSameDocument(value: boolean): void {
    entryState(this).sameDocument = value;
  }
}

export class NavigationActivation {
  declare readonly from: NavigationHistoryEntry | null;
  declare readonly entry: NavigationHistoryEntry;
  declare readonly navigationType: Idl.NavigationType;
  constructor(
    token: symbol,
    init: {
      from: NavigationHistoryEntry | null;
      entry: NavigationHistoryEntry;
      navigationType: Idl.NavigationType;
    },
  ) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    activationStates.set(this, init);
  }
}

export class NavigationTransition {
  #ongoing: OngoingNavigation;
  constructor(token: symbol, ongoing: OngoingNavigation) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#ongoing = ongoing;
  }
  get navigationType(): Idl.NavigationType {
    return this.#ongoing.navigationType;
  }
  get from(): NavigationHistoryEntry {
    return this.#ongoing.from;
  }
  get to(): NavigationDestination {
    return this.#ongoing.destination;
  }
  get committed(): Promise<void> {
    return this.#ongoing.transitionCommitted.promise;
  }
  get finished(): Promise<void> {
    return this.#ongoing.transitionFinished.promise;
  }
}

export class NavigationPrecommitController {
  #ongoing: OngoingNavigation;
  constructor(token: symbol, ongoing: OngoingNavigation) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#ongoing = ongoing;
  }
  redirect(url: string, options?: Idl.NavigationNavigateOptions): void {
    const ongoing = this.#ongoing;
    if (ongoing.committed || ongoing.aborted)
      throw redirectError("the navigation is already committed or aborted.");
    if (ongoing.navigationType === "traverse" || ongoing.navigationType === "reload") {
      throw redirectError(`a ${ongoing.navigationType} navigation cannot be redirected.`);
    }
    if (ongoing.redirectCount >= MAX_REDIRECTS) throw redirectError("too many redirects.");
    const dict = dictionaryOrUndefined(options);
    const rawHistory = readMember(dict, "history");
    const behavior =
      rawHistory === undefined
        ? "auto"
        : enumValue(rawHistory, HISTORY_TYPES, "NavigationHistoryBehavior");
    const target = parseUrl(String(url), ongoing.documentUrl);
    if (!target) throw redirectError("invalid URL.", "SyntaxError");
    if (!sameOrigin(target, parseUrl(ongoing.documentUrl)))
      throw redirectError("the URL is cross-origin.", "SecurityError");
    // Clone before mutating so an unclonable state leaves the destination untouched.
    const state =
      dict !== undefined && "state" in dict
        ? cloneState(Reflect.get(dict, "state"))
        : ongoing.destination.getState();
    ongoing.redirectCount += 1;
    if (behavior !== "auto") ongoing.navigationType = behavior;
    ongoing.destination._redirect(target.href, state);
  }
  addHandler(handler: NavigationInterceptHandler): void {
    const ongoing = this.#ongoing;
    if (typeof handler !== "function") throw addHandlerTypeError("the handler is not a function.");
    if (ongoing.committed || ongoing.aborted)
      throw addHandlerError("the navigation is already committed or aborted.");
    if (ongoing.precommitHandlers.length + ongoing.handlers.length >= MAX_HANDLERS) {
      throw addHandlerError("too many handlers.");
    }
    ongoing.handlers.push(handler);
  }
}

function memberError(iface: string, member: string, typeName: string): TypeError {
  return new TypeError(
    `Failed to construct '${iface}': member ${member} is not of type ${typeName}.`,
  );
}
function requireMember<T>(
  dict: object,
  member: string,
  iface: string,
  typeName: string,
  is: (value: unknown) => value is T,
): T {
  const value: unknown = Reflect.get(dict, member);
  if (!is(value)) throw memberError(iface, member, typeName);
  return value;
}
function optionalObject<T>(
  dict: object,
  member: string,
  iface: string,
  typeName: string,
  is: (value: unknown) => value is T,
): T | null {
  const value: unknown = Reflect.get(dict, member);
  if (value === undefined || value === null) return null;
  if (!is(value)) throw memberError(iface, member, typeName);
  return value;
}

// A navigation event carries the realm's AbortController signal, which is the runtime
// AbortSignal rather than the generated IDL shape.
type NavigateEventInitLike = Omit<Idl.NavigateEventInit, "signal"> & {
  readonly signal: AbortSignal;
};

export class NavigateEvent extends KsEvent {
  declare readonly navigationType: Idl.NavigationType;
  declare readonly destination: NavigationDestination;
  declare readonly canIntercept: boolean;
  declare readonly userInitiated: boolean;
  declare readonly hashChange: boolean;
  declare readonly signal: AbortSignal;
  declare readonly formData: Idl.FormData | null;
  declare readonly downloadRequest: string | null;
  declare readonly info: unknown;
  declare readonly hasUAVisualTransition: boolean;
  declare readonly sourceElement: Idl.Element | null;
  constructor(type: string, eventInitDict: NavigateEventInitLike) {
    super(type, eventInitDict);
    if (arguments.length < 2) {
      throw navigateEventError(`2 arguments required, but only ${arguments.length} present.`);
    }
    const dict: unknown = eventInitDict;
    if (!isObjectLike(dict)) {
      throw navigateEventError("The provided value is not of type 'NavigateEventInit'.");
    }
    const destination = requireMember(
      dict,
      "destination",
      "NavigateEvent",
      "NavigationDestination",
      (v): v is NavigationDestination => v instanceof NavigationDestination,
    );
    const signal = requireMember(dict, "signal", "NavigateEvent", "AbortSignal", isAbortSignal);
    const formData = optionalObject(dict, "formData", "NavigateEvent", "FormData", isFormData);
    const sourceElement = optionalObject(
      dict,
      "sourceElement",
      "NavigateEvent",
      "Element",
      isElement,
    );
    const rawType: unknown = Reflect.get(dict, "navigationType");
    const rawDownload: unknown = Reflect.get(dict, "downloadRequest");
    eventStates.set(this, {
      navigationType:
        rawType === undefined ? "push" : enumValue(rawType, NAV_TYPES, "NavigationType"),
      destination,
      canIntercept: Boolean(Reflect.get(dict, "canIntercept")),
      userInitiated: Boolean(Reflect.get(dict, "userInitiated")),
      hashChange: Boolean(Reflect.get(dict, "hashChange")),
      signal,
      formData,
      downloadRequest:
        rawDownload === undefined || rawDownload === null ? null : String(rawDownload),
      info: Reflect.get(dict, "info"),
      hasUAVisualTransition: Boolean(Reflect.get(dict, "hasUAVisualTransition")),
      sourceElement,
      ongoing: null,
    });
  }
  intercept(options?: NavigationInterceptOptions): void {
    const state = eventState(this);
    const ongoing = state.ongoing;
    if (!this.isTrusted || !ongoing) throw interceptError("event is not trusted.", "SecurityError");
    if (!state.canIntercept)
      throw interceptError("navigation cannot be intercepted.", "SecurityError");
    if (this.eventPhase === 0 || this.defaultPrevented || ongoing.aborted) {
      throw interceptError("event is not actively being dispatched.");
    }
    const dict = dictionaryOrUndefined(options);
    const rawPrecommit = readMember(dict, "precommitHandler");
    const rawHandler = readMember(dict, "handler");
    const rawFocus = readMember(dict, "focusReset");
    const rawScroll = readMember(dict, "scroll");
    let precommit: NavigationPrecommitHandler | null = null;
    if (rawPrecommit !== undefined) {
      if (typeof rawPrecommit !== "function")
        throw interceptTypeError("precommitHandler is not a function.");
      if (!this.cancelable) throw interceptError("a precommit handler needs a cancelable event.");
      precommit = toCallable(rawPrecommit);
    }
    let handler: NavigationInterceptHandler | null = null;
    if (rawHandler !== undefined) {
      if (typeof rawHandler !== "function") throw interceptTypeError("handler is not a function.");
      handler = toCallable(rawHandler);
    }
    if (rawFocus !== undefined) enumValue(rawFocus, TRANSITION_TYPES, "NavigationFocusReset");
    const scroll =
      rawScroll === undefined
        ? null
        : enumValue(rawScroll, TRANSITION_TYPES, "NavigationScrollBehavior");
    const added = (precommit ? 1 : 0) + (handler ? 1 : 0);
    if (ongoing.precommitHandlers.length + ongoing.handlers.length + added > MAX_HANDLERS) {
      throw interceptError("too many handlers.");
    }
    ongoing.intercepted = true;
    if (precommit) ongoing.precommitHandlers.push(precommit);
    if (handler) ongoing.handlers.push(handler);
    if (scroll) ongoing.scroll = scroll;
    // An intercepted navigation never leaves the document, whatever the URL says.
    ongoing.destination._setSameDocument(true);
  }
  scroll(): void {
    const state = eventState(this);
    const ongoing = state.ongoing;
    if (!this.isTrusted || !ongoing) throw scrollError("event is not trusted.", "SecurityError");
    if (!ongoing.intercepted || !ongoing.committed || ongoing.scrolled || state.signal.aborted) {
      throw scrollError("the navigation is not ready to scroll.");
    }
    ongoing.scrolled = true;
    ongoing.performScroll();
  }
  _bind(ongoing: OngoingNavigation): void {
    eventState(this).ongoing = ongoing;
  }
}

export class NavigationCurrentEntryChangeEvent extends KsEvent {
  declare readonly navigationType: Idl.NavigationType | null;
  declare readonly from: NavigationHistoryEntry;
  constructor(type: string, eventInitDict: NavigationCurrentEntryChangeEventInit) {
    super(type, eventInitDict);
    if (arguments.length < 2) {
      throw currentEntryChangeError(`2 arguments required, but only ${arguments.length} present.`);
    }
    const dict: unknown = eventInitDict;
    if (!isObjectLike(dict)) {
      throw currentEntryChangeError(
        "The provided value is not of type 'NavigationCurrentEntryChangeEventInit'.",
      );
    }
    const from = requireMember(
      dict,
      "from",
      "NavigationCurrentEntryChangeEvent",
      "NavigationHistoryEntry",
      (v): v is NavigationHistoryEntry => v instanceof NavigationHistoryEntry,
    );
    const rawType: unknown = Reflect.get(dict, "navigationType");
    changeStates.set(this, {
      navigationType:
        rawType === undefined || rawType === null
          ? null
          : enumValue(rawType, NAV_TYPES, "NavigationType"),
      from,
    });
  }
}

export class Navigation extends KsEventTarget {
  #host: NavigationHost;
  #entries: NavigationHistoryEntry[];
  #index = 0;
  #transition: NavigationTransition | null = null;
  #activation: NavigationActivation;
  #ongoing: OngoingNavigation | null = null;
  declare onnavigate: Idl.EventHandler;
  declare onnavigatesuccess: Idl.EventHandler;
  declare onnavigateerror: Idl.EventHandler;
  declare oncurrententrychange: Idl.EventHandler;
  constructor(token: symbol, host: NavigationHost) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#host = host;
    const entry = entryFor(host.getCurrentUrl(), undefined, 0);
    this.#entries = [entry];
    this.#activation = new NavigationActivation(INTERNAL_CONSTRUCT, {
      from: null,
      entry,
      navigationType: "push",
    });
  }
  get currentEntry(): NavigationHistoryEntry | null {
    return this.#entries[this.#index] ?? null;
  }
  get transition(): NavigationTransition | null {
    return this.#transition;
  }
  get activation(): NavigationActivation {
    return this.#activation;
  }
  get canGoBack(): boolean {
    return this.#index > 0;
  }
  get canGoForward(): boolean {
    return this.#index >= 0 && this.#index < this.#entries.length - 1;
  }
  entries(): NavigationHistoryEntry[] {
    return this.#entries.slice();
  }

  updateCurrentEntry(options: Idl.NavigationUpdateCurrentEntryOptions): void {
    const dict: unknown = options;
    if (!isObjectLike(dict) || !("state" in dict))
      throw updateError("required member state is undefined.");
    const current = this.currentEntry;
    if (!current) throw domException("Document is not active.", "InvalidStateError");
    current._setState(cloneState(Reflect.get(dict, "state")));
    dispatchTrustedOnKey(
      this,
      new NavigationCurrentEntryChangeEvent("currententrychange", {
        navigationType: null,
        from: current,
      }),
    );
  }

  navigate(url: string, options?: Idl.NavigationNavigateOptions): NavigationResult {
    const dict = dictionaryOrUndefined(options);
    const rawHistory = readMember(dict, "history");
    const behavior =
      rawHistory === undefined
        ? "auto"
        : enumValue(rawHistory, HISTORY_TYPES, "NavigationHistoryBehavior");
    const info = readMember(dict, "info");
    const current = this.currentEntry;
    if (!current) return errorResult("Document is not fully active.", "InvalidStateError");
    const baseUrl = this.#baseUrl();
    const target = parseUrl(String(url), baseUrl);
    if (!target) return errorResult("Invalid URL.", "SyntaxError");
    let state: unknown;
    try {
      state =
        dict !== undefined && "state" in dict ? cloneState(Reflect.get(dict, "state")) : undefined;
    } catch (error) {
      return earlyError(error);
    }
    const currentUrl = parseUrl(current.url ?? baseUrl, baseUrl);
    const hashChange = isFragmentChange(currentUrl, target);
    const type: Idl.NavigationType = behavior === "replace" ? "replace" : "push";
    return this.#run(
      type,
      destinationFor(
        target.href,
        hashChange,
        state,
        undefined,
        type === "replace" ? current.key : "",
      ),
      sameOrigin(target, currentUrl),
      hashChange,
      info,
      current,
      null,
    );
  }

  reload(options?: Idl.NavigationReloadOptions): NavigationResult {
    const current = this.currentEntry;
    if (!current) return errorResult("Document is not fully active.", "InvalidStateError");
    const dict = dictionaryOrUndefined(options);
    let state: unknown;
    try {
      state =
        dict !== undefined && "state" in dict
          ? cloneState(Reflect.get(dict, "state"))
          : current.getState();
    } catch (error) {
      return earlyError(error);
    }
    return this.#run(
      "reload",
      destinationFor(current.url ?? this.#baseUrl(), false, state, current),
      true,
      false,
      readMember(dict, "info"),
      current,
      null,
    );
  }

  traverseTo(key: string, options?: Idl.NavigationOptions): NavigationResult {
    const current = this.currentEntry;
    if (!current) return errorResult("Document is not fully active.", "InvalidStateError");
    const target = this.#entries.find((entry) => entry.key === String(key));
    if (!target) return errorResult("No navigation entry with the given key.", "InvalidStateError");
    if (target === current)
      return { committed: Promise.resolve(target), finished: Promise.resolve(target) };
    const baseUrl = this.#baseUrl();
    const hashChange = isFragmentChange(
      parseUrl(current.url ?? baseUrl, baseUrl),
      parseUrl(target.url ?? baseUrl, baseUrl),
    );
    return this.#run(
      "traverse",
      destinationFor(target.url ?? baseUrl, target.sameDocument, target.getState(), target),
      target.sameDocument,
      hashChange,
      readMember(dictionaryOrUndefined(options), "info"),
      current,
      target,
    );
  }

  back(options?: Idl.NavigationOptions): NavigationResult {
    return this.#step(-1, "Cannot go back.", options);
  }
  forward(options?: Idl.NavigationOptions): NavigationResult {
    return this.#step(1, "Cannot go forward.", options);
  }
  #step(delta: number, message: string, options?: Idl.NavigationOptions): NavigationResult {
    const index = this.#index + delta;
    const entry = this.#entries[index];
    if (index < 0 || !entry) return errorResult(message, "InvalidStateError");
    return this.traverseTo(entry.key, options);
  }

  // window.history keeps the entry list in sync through these; they never dispatch navigate.
  _syncPush(url: string, state?: unknown): NavigationHistoryEntry {
    return this.#push(url, cloneState(state));
  }
  _syncReplace(url: string, state?: unknown): NavigationHistoryEntry {
    return this.#replace(url, cloneState(state));
  }
  _syncTraverse(index: number): NavigationHistoryEntry | null {
    if (!Number.isInteger(index) || index < 0 || index >= this.#entries.length) return null;
    this.#index = index;
    return this.#entries[index] ?? null;
  }
  // window.stop() aborts only an in-flight navigation.
  _abortOngoingByStop(): void {
    const ongoing = this.#ongoing;
    if (ongoing) this.#abort(ongoing, abortReason());
  }
  #baseUrl(): string {
    const url = this.#host.getDocumentUrl?.();
    return typeof url === "string" && url.length > 0 ? url : this.#host.getCurrentUrl();
  }
  #trim(): void {
    const excess = this.#entries.length - MAX_ENTRIES;
    if (excess <= 0) return;
    const removed = this.#entries.splice(0, excess);
    this.#index = Math.max(0, this.#index - excess);
    for (const stale of removed) stale._dispose();
    this.#entries.forEach((entry, index) => entry._setIndex(index));
  }
  #push(url: string, state: unknown): NavigationHistoryEntry {
    for (const stale of this.#entries.splice(this.#index + 1)) stale._dispose();
    const entry = entryFor(url, state, this.#entries.length);
    this.#entries.push(entry);
    this.#index = entry.index;
    this.#trim();
    return entry;
  }
  #replace(url: string, state: unknown): NavigationHistoryEntry {
    const previous = this.#entries[this.#index];
    const entry = entryFor(url, state, this.#index, previous?.key);
    this.#entries[this.#index] = entry;
    previous?._dispose();
    return entry;
  }
  #run(
    type: Idl.NavigationType,
    destination: NavigationDestination,
    canIntercept: boolean,
    hashChange: boolean,
    info: unknown,
    from: NavigationHistoryEntry,
    targetEntry: NavigationHistoryEntry | null,
  ): NavigationResult {
    const previous = this.#ongoing;
    if (previous) this.#abort(previous, abortReason());
    const resultCommitted = deferred<NavigationHistoryEntry>();
    const resultFinished = deferred<NavigationHistoryEntry>();
    const transitionCommitted = deferred<void>();
    const transitionFinished = deferred<void>();
    // Transition promises mirror result promises; marking them handled keeps an aborted
    // navigation from surfacing as an unhandled rejection while still rejecting for awaiters.
    void transitionCommitted.promise.catch(() => {});
    void transitionFinished.promise.catch(() => {});
    const abortController = new NativeAbortController();
    const ongoing: OngoingNavigation = {
      abortController,
      destination,
      from,
      targetEntry,
      hashChange,
      documentUrl: this.#baseUrl(),
      resultCommitted,
      resultFinished,
      transitionCommitted,
      transitionFinished,
      precommitHandlers: [],
      handlers: [],
      performScroll: () => this.#host.scrollTo?.(0, 0),
      navigationType: type,
      committed: false,
      aborted: false,
      intercepted: false,
      scrolled: false,
      redirectCount: 0,
      scroll: null,
    };
    const result: NavigationResult = {
      committed: resultCommitted.promise,
      finished: resultFinished.promise,
    };
    const event = new NavigateEvent("navigate", {
      bubbles: false,
      cancelable: true,
      navigationType: type,
      destination,
      canIntercept,
      userInitiated: false,
      hashChange,
      signal: abortController.signal,
      formData: null,
      downloadRequest: null,
      info,
      hasUAVisualTransition: false,
      sourceElement: null,
    });
    event._bind(ongoing);
    this.#ongoing = ongoing;
    dispatchTrustedOnKey(this, event);
    if (ongoing.aborted) return result;
    if (isEventDefaultPrevented(event)) {
      this.#abort(ongoing, abortReason());
      return result;
    }
    const sameDocument = hashChange || (type === "traverse" && destination.sameDocument);
    if (ongoing.intercepted || sameDocument) {
      this.#transition = new NavigationTransition(INTERNAL_CONSTRUCT, ongoing);
    }
    if (ongoing.precommitHandlers.length > 0) {
      this.#precommit(ongoing);
      return result;
    }
    if (ongoing.intercepted) {
      this.#afterCommit(ongoing, this.#commit(ongoing));
      return result;
    }
    if (sameDocument) {
      this.#settle(ongoing, this.#commit(ongoing), new KsEvent("navigatesuccess"));
      return result;
    }
    // An unintercepted cross-document navigation leaves this document: start a real load through
    // the same URL hook as location.href, and leave the promises pending.
    this.#host.setCurrentUrl?.(destination.url, "navigate");
    return result;
  }
  #runHandlers<T>(
    ongoing: OngoingNavigation,
    items: readonly T[],
    call: (item: T) => unknown,
    done: () => void,
  ): void {
    void Promise.all(
      items.map((item) => {
        try {
          return Promise.resolve(call(item));
        } catch (error) {
          return Promise.reject(error);
        }
      }),
    ).then(
      () => ongoing.aborted || done(),
      (reason: unknown) => {
        if (!ongoing.aborted) this.#abort(ongoing, reason);
      },
    );
  }
  #precommit(ongoing: OngoingNavigation): void {
    const controller = new NavigationPrecommitController(INTERNAL_CONSTRUCT, ongoing);
    this.#runHandlers(
      ongoing,
      ongoing.precommitHandlers,
      (handler) => handler(controller),
      () => this.#afterCommit(ongoing, this.#commit(ongoing)),
    );
  }
  #afterCommit(ongoing: OngoingNavigation, entry: NavigationHistoryEntry): void {
    if (ongoing.handlers.length === 0) {
      this.#finish(ongoing, entry);
      return;
    }
    this.#runHandlers(
      ongoing,
      ongoing.handlers,
      (handler) => handler(),
      () => this.#finish(ongoing, entry),
    );
  }
  #clear(ongoing: OngoingNavigation): void {
    this.#transition = null;
    if (this.#ongoing === ongoing) this.#ongoing = null;
  }
  #settle(ongoing: OngoingNavigation, entry: NavigationHistoryEntry, event: KsEvent | null): void {
    this.#clear(ongoing);
    if (event) dispatchTrustedOnKey(this, event);
    ongoing.resultFinished.resolve(entry);
    ongoing.transitionFinished.resolve(undefined);
  }
  #finish(ongoing: OngoingNavigation, entry: NavigationHistoryEntry): void {
    if (ongoing.scroll !== "manual" && !ongoing.scrolled) ongoing.performScroll();
    this.#settle(ongoing, entry, new KsEvent("navigatesuccess"));
  }
  #abort(ongoing: OngoingNavigation, reason: unknown): void {
    if (ongoing.aborted) return;
    ongoing.aborted = true;
    ongoing.abortController.abort(reason);
    this.#clear(ongoing);
    dispatchTrustedOnKey(
      this,
      new KsErrorEvent("navigateerror", { error: reason, message: messageOf(reason) }),
    );
    if (!ongoing.committed) {
      ongoing.resultCommitted.reject(reason);
      ongoing.transitionCommitted.reject(reason);
    }
    ongoing.resultFinished.reject(reason);
    ongoing.transitionFinished.reject(reason);
  }
  #commit(ongoing: OngoingNavigation): NavigationHistoryEntry {
    const { destination, from, navigationType: type } = ongoing;
    let entry: NavigationHistoryEntry;
    if (type === "push") entry = this.#push(destination.url, destination.getState());
    else if (type === "replace") entry = this.#replace(destination.url, destination.getState());
    else if (type === "reload") {
      from._setState(destination.getState());
      entry = from;
    } else {
      const target = ongoing.targetEntry;
      const index = target ? this.#entries.indexOf(target) : -1;
      if (target && index >= 0) this.#index = index;
      entry = target ?? from;
    }
    this.#host.onHistoryCommit?.(type, entry.url ?? "", this.#index);
    this.#host.setCurrentUrl?.(entry.url ?? "", historyReason(type, ongoing.hashChange));
    dispatchTrustedOnKey(
      this,
      new NavigationCurrentEntryChangeEvent("currententrychange", { navigationType: type, from }),
    );
    ongoing.committed = true;
    ongoing.resultCommitted.resolve(entry);
    ongoing.transitionCommitted.resolve(undefined);
    return entry;
  }
}

recordAccessors(NavigationHistoryEntry.prototype, entryStates, [
  "url",
  "key",
  "id",
  "index",
  "sameDocument",
]);
recordAccessors(NavigationDestination.prototype, entryStates, [
  "url",
  "key",
  "id",
  "index",
  "sameDocument",
]);
recordAccessors(NavigationActivation.prototype, activationStates, [
  "from",
  "entry",
  "navigationType",
]);
recordAccessors(NavigateEvent.prototype, eventStates, [
  "navigationType",
  "destination",
  "canIntercept",
  "userInitiated",
  "hashChange",
  "signal",
  "formData",
  "downloadRequest",
  "info",
  "hasUAVisualTransition",
  "sourceElement",
]);
recordAccessors(NavigationCurrentEntryChangeEvent.prototype, changeStates, [
  "navigationType",
  "from",
]);
defineEventHandlers(NavigationHistoryEntry.prototype, ["dispose"]);
defineEventHandlers(Navigation.prototype, [
  "navigate",
  "navigatesuccess",
  "navigateerror",
  "currententrychange",
]);

export const NAVIGATION_INTERFACES = {
  Navigation,
  NavigateEvent,
  NavigationHistoryEntry,
  NavigationDestination,
  NavigationTransition,
  NavigationActivation,
  NavigationCurrentEntryChangeEvent,
  NavigationPrecommitController,
} as const;
const FINALIZE: ReadonlyArray<
  [keyof typeof NAVIGATION_INTERFACES, typeof KsEventTarget | typeof KsEvent | undefined]
> = [
  ["Navigation", KsEventTarget],
  ["NavigateEvent", KsEvent],
  ["NavigationHistoryEntry", KsEventTarget],
  ["NavigationCurrentEntryChangeEvent", KsEvent],
  ["NavigationDestination", undefined],
  ["NavigationTransition", undefined],
  ["NavigationActivation", undefined],
  ["NavigationPrecommitController", undefined],
];
for (const [name, parent] of FINALIZE) {
  finalizeInterface(
    NAVIGATION_INTERFACES[name],
    idlInterfaceMeta(name, { parent, brandOps: true, brandAttrs: true }),
  );
}

/** Builds the `window.navigation` object and the history synchronization hooks that feed it. */
export function createNavigation(host: NavigationHost): NavigationController {
  const navigation = new Navigation(INTERNAL_CONSTRUCT, host);
  return {
    navigation,
    syncPush: (url, state) => navigation._syncPush(url, state),
    syncReplace: (url, state) => navigation._syncReplace(url, state),
    syncTraverse: (index) => navigation._syncTraverse(index),
    abortOngoing: () => navigation._abortOngoingByStop(),
  };
}

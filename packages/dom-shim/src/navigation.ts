// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the HTML Navigation API interfaces and the same-document navigation state machine
// that backs `window.navigation`.
// https://html.spec.whatwg.org/multipage/nav-history-apis.html#navigation-api

import type * as Idl from "./idl/types.generated.js";
import { KsEventTarget } from "./node-base.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsErrorEvent, KsEvent, isEventDefaultPrevented } from "./events/event.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export type NavigationType = "push" | "replace" | "reload" | "traverse";
export type NavigationHistoryBehavior = "auto" | "push" | "replace";
export type NavigationFocusReset = "after-transition" | "manual";
export type NavigationScrollBehavior = "after-transition" | "manual";

export type NavigationInterceptHandler = () => unknown;
export type NavigationPrecommitHandler = (controller: NavigationPrecommitController) => unknown;

export interface NavigationOptions {
  info?: unknown;
}
export interface NavigationNavigateOptions extends NavigationOptions {
  state?: unknown;
  history?: NavigationHistoryBehavior;
}
export interface NavigationReloadOptions extends NavigationOptions {
  state?: unknown;
}
export interface NavigationUpdateCurrentEntryOptions {
  state: unknown;
}
export interface NavigationInterceptOptions {
  precommitHandler?: NavigationPrecommitHandler;
  handler?: NavigationInterceptHandler;
  focusReset?: NavigationFocusReset;
  scroll?: NavigationScrollBehavior;
}
export interface NavigationResult {
  committed: Promise<NavigationHistoryEntry>;
  finished: Promise<NavigationHistoryEntry>;
}
export interface NavigateEventInit extends Idl.EventInit {
  navigationType?: NavigationType;
  destination: NavigationDestination;
  canIntercept?: boolean;
  userInitiated?: boolean;
  hashChange?: boolean;
  signal: AbortSignal;
  formData?: Idl.FormData | null;
  downloadRequest?: string | null;
  info?: unknown;
  hasUAVisualTransition?: boolean;
  sourceElement?: Idl.Element | null;
}
export interface NavigationCurrentEntryChangeEventInit extends Idl.EventInit {
  navigationType?: NavigationType | null;
  from: NavigationHistoryEntry;
}

/** The document-side operations the navigation state machine calls back into. */
export interface NavigationHost {
  getCurrentUrl(): string;
  getDocumentUrl?(): string;
  setCurrentUrl?(url: string, reason: "pushState" | "replaceState" | "hash" | "historyApi"): void;
  onHistoryCommit?(
    navigationType: NavigationType,
    url: string,
    state: unknown,
    currentIndex: number,
    maxEntries: number,
  ): void;
  scrollTo?(x: number, y: number): void;
  getScrollOffset?(): { x: number; y: number };
  isDocumentFullyActive?(): boolean;
  hasTransientActivation?(): boolean;
  onUninterceptedNavigation?(url: string, navigationType: NavigationType): void;
}

/** Keeps `window.history` and `window.navigation` on one entry list. */
export interface NavigationController {
  readonly navigation: Navigation;
  syncPush(url: string, state?: unknown): NavigationHistoryEntry;
  syncReplace(url: string, state?: unknown): NavigationHistoryEntry;
  syncTraverse(index: number): NavigationHistoryEntry | null;
  /** Aborts the in-flight navigation, as `window.stop()` does. A no-op when none is ongoing. */
  abortOngoing(): void;
  /** Starts a fragment navigation that dispatches `navigate`, so a page can intercept it. */
  fireHashChangeNavigation?(url: string): NavigationResult;
}

// One navigation lifetime's mutable state. `Navigation` owns the lifecycle transitions; the
// precommit controller and the navigate event only read and annotate it.
interface OngoingNavigation {
  readonly abortController: AbortController;
  readonly destination: NavigationDestination;
  readonly from: NavigationHistoryEntry;
  readonly targetEntry: NavigationHistoryEntry | null;
  readonly hashChange: boolean;
  readonly canIntercept: boolean;
  readonly documentUrl: string;
  readonly resultCommitted: Deferred<NavigationHistoryEntry>;
  readonly resultFinished: Deferred<NavigationHistoryEntry>;
  readonly transitionCommitted: Deferred<void>;
  readonly transitionFinished: Deferred<void>;
  readonly precommitHandlers: NavigationPrecommitHandler[];
  readonly handlers: NavigationInterceptHandler[];
  readonly performScroll: () => void;
  navigationType: NavigationType;
  committed: boolean;
  aborted: boolean;
  intercepted: boolean;
  scrolled: boolean;
  redirectCount: number;
  focusReset: NavigationFocusReset | null;
  scroll: NavigationScrollBehavior | null;
}

interface NavigationEntryInit {
  url: string | null;
  key: string;
  id: string;
  index: number;
  sameDocument: boolean;
  state: unknown;
}

interface NavigationRequest {
  navigationType: NavigationType;
  destination: NavigationDestination;
  canIntercept: boolean;
  hashChange: boolean;
  info: unknown;
  from: NavigationHistoryEntry;
  targetEntry: NavigationHistoryEntry | null;
}

interface Deferred<T> {
  readonly promise: Promise<T>;
  readonly resolve: (value: T) => void;
  readonly reject: (reason: unknown) => void;
}

// A navigation entry list is bounded so a script that navigates forever cannot grow the isolate.
const MAX_NAVIGATION_ENTRIES = 1000;
const MAX_INTERCEPT_HANDLERS = 256;
const MAX_PRECOMMIT_REDIRECTS = 20;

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
const nativeRandomUUID = captureRandomUuid();

function captureRandomUuid(): (() => string) | null {
  try {
    if (typeof crypto === "undefined" || typeof crypto.randomUUID !== "function") return null;
    return crypto.randomUUID.bind(crypto);
  } catch {
    return null;
  }
}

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
      throw new NativeDOMException("Failed to clone navigation state.", "DataCloneError");
    }
    return value;
  }
  try {
    return nativeStructuredClone(value);
  } catch (error) {
    if (error instanceof NativeDOMException) throw error;
    throw new NativeDOMException("Failed to clone navigation state.", "DataCloneError");
  }
}

function isDictionary(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function dictionaryOrUndefined(value: unknown): object | undefined {
  if (value === undefined || value === null) return undefined;
  if (isDictionary(value)) return value;
  throw new TypeError("The provided value is not of type 'object'.");
}

function readMember(dict: object | undefined, member: string): unknown {
  return dict === undefined ? undefined : Reflect.get(dict, member);
}

function toNavigationType(raw: unknown): NavigationType {
  switch (String(raw)) {
    case "push":
      return "push";
    case "replace":
      return "replace";
    case "reload":
      return "reload";
    case "traverse":
      return "traverse";
    default:
      throw new TypeError(
        `The provided value '${String(raw)}' is not a valid enum value of type NavigationType.`,
      );
  }
}

function toHistoryBehavior(raw: unknown): NavigationHistoryBehavior {
  const value = String(raw);
  if (value === "auto" || value === "push" || value === "replace") return value;
  throw new TypeError(
    `The provided value '${value}' is not a valid enum value of type NavigationHistoryBehavior.`,
  );
}

function toFocusReset(raw: unknown): NavigationFocusReset {
  const value = String(raw);
  if (value === "after-transition" || value === "manual") return value;
  throw new TypeError(
    `The provided value '${value}' is not a valid enum value of type NavigationFocusReset.`,
  );
}

function toScrollBehavior(raw: unknown): NavigationScrollBehavior {
  const value = String(raw);
  if (value === "after-transition" || value === "manual") return value;
  throw new TypeError(
    `The provided value '${value}' is not a valid enum value of type NavigationScrollBehavior.`,
  );
}

// Told by shape, as close-watcher.ts does: the page can replace the AbortSignal global, and an
// instanceof check would then miss a signal made before it did.
function isAbortSignal(value: unknown): value is AbortSignal {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function"
  );
}

// WebIDL converts these interface members by requiring an object, and the shim checks the same
// shape rather than branding, so a page-made FormData or Element is accepted.
function isFormDataObject(value: unknown): value is Idl.FormData {
  return typeof value === "object" && value !== null;
}
function isElementObject(value: unknown): value is Idl.Element {
  return typeof value === "object" && value !== null;
}

// Wraps a page function so the shim can call it without trusting its declared signature.
function toCallable(value: Function): (...args: unknown[]) => unknown {
  return (...args: unknown[]) => Reflect.apply(value, undefined, args);
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function earlyErrorResult(error: unknown): NavigationResult {
  return { committed: Promise.reject(error), finished: Promise.reject(error) };
}

function messageOf(reason: unknown): string {
  try {
    if (typeof reason === "string") return reason;
    if (reason !== null && typeof reason === "object") {
      const message: unknown = Reflect.get(reason, "message");
      if (typeof message === "string") return message;
    }
    return String(reason);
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

function urlWithoutFragment(url: URL): string {
  const href = url.href;
  const hashIndex = href.indexOf("#");
  return hashIndex < 0 ? href : href.slice(0, hashIndex);
}

// A navigation is a fragment navigation when the two URLs are identical apart from the fragment.
// Comparing full hrefs (rather than `URL.hash`) keeps the presence of an empty `#` significant.
function isFragmentChange(from: URL | null, to: URL | null): boolean {
  if (from === null || to === null) return false;
  return urlWithoutFragment(from) === urlWithoutFragment(to) && from.href !== to.href;
}

// An opaque origin ("null") is never same-origin with anything, and a `javascript:` URL is never
// interceptable, so both make `canIntercept` false.
function sameOrigin(target: URL, base: URL | null): boolean {
  if (!base) return false;
  if (target.protocol === "javascript:") return false;
  if (target.origin === "null" || base.origin === "null") return false;
  return target.origin === base.origin;
}

function historyUpdateReason(
  navigationType: NavigationType,
  hashChange: boolean,
): "pushState" | "replaceState" | "hash" | "historyApi" {
  if (hashChange) return "hash";
  switch (navigationType) {
    case "push":
      return "pushState";
    case "replace":
      return "replaceState";
    case "reload":
    case "traverse":
      return "historyApi";
  }
}

// EventHandler IDL attributes are real listeners added when first set, so they keep their
// registration order against addEventListener calls and replacing one never moves it.
interface EventHandlerSlot {
  readonly handlers: Map<string, Idl.EventHandler>;
  readonly wrappers: Map<string, (event: Idl.Event) => void>;
}

const eventHandlerSlots = new WeakMap<object, EventHandlerSlot>();

function isEventHandler(value: unknown): value is Idl.EventHandler {
  return typeof value === "function" || (typeof value === "object" && value !== null);
}

function eventHandlerSlotOf(target: object): EventHandlerSlot {
  let slot = eventHandlerSlots.get(target);
  if (!slot) {
    slot = { handlers: new Map(), wrappers: new Map() };
    eventHandlerSlots.set(target, slot);
  }
  return slot;
}

function readEventHandler(target: object, type: string): Idl.EventHandler {
  return eventHandlerSlots.get(target)?.handlers.get(type) ?? null;
}

function invokeEventHandler(target: object, type: string, event: Idl.Event): void {
  const handler = eventHandlerSlots.get(target)?.handlers.get(type);
  if (handler === undefined || handler === null) return;
  let result: unknown;
  if (typeof handler === "function") {
    result = Reflect.apply(handler, target, [event]);
  } else {
    const handleEvent: unknown = Reflect.get(Object(handler), "handleEvent");
    if (typeof handleEvent !== "function") return;
    result = Reflect.apply(handleEvent, handler, [event]);
  }
  if (result === false) event.preventDefault();
}

function writeEventHandler(target: KsEventTarget, type: string, value: unknown): void {
  const slot = eventHandlerSlotOf(target);
  const wrapper = slot.wrappers.get(type);
  if (!isEventHandler(value)) {
    slot.handlers.delete(type);
    if (!wrapper) return;
    slot.wrappers.delete(type);
    target.removeEventListener(type, wrapper);
    return;
  }
  slot.handlers.set(type, value);
  if (wrapper) return;
  const added = (event: Idl.Event) => invokeEventHandler(target, type, event);
  slot.wrappers.set(type, added);
  target.addEventListener(type, added);
}

class NavigationHistoryEntry extends KsEventTarget {
  #url: string | null;
  #key: string;
  #id: string;
  #index: number;
  #sameDocument: boolean;
  #serializedState: unknown;

  constructor(token: symbol, init: NavigationEntryInit) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#url = init.url;
    this.#key = init.key;
    this.#id = init.id;
    this.#index = init.index;
    this.#sameDocument = init.sameDocument;
    this.#serializedState = init.state;
  }

  get url(): string | null {
    return this.#url;
  }
  get key(): string {
    return this.#key;
  }
  get id(): string {
    return this.#id;
  }
  get index(): number {
    return this.#index;
  }
  get sameDocument(): boolean {
    return this.#sameDocument;
  }
  get ondispose(): Idl.EventHandler {
    return readEventHandler(this, "dispose");
  }
  set ondispose(value: Idl.EventHandler) {
    writeEventHandler(this, "dispose", value);
  }

  getState(): unknown {
    return cloneState(this.#serializedState);
  }

  _setIndex(index: number): void {
    this.#index = index;
  }

  _setState(cloned: unknown): void {
    this.#serializedState = cloned;
  }

  _setUrl(url: string): void {
    this.#url = url;
  }

  // Leaves the entry list for good: the entry object stays alive but is marked disposed.
  _dispose(): void {
    if (this.#index === -1) return;
    this.#index = -1;
    dispatchTrustedOnKey(this, new KsEvent("dispose", { bubbles: false, cancelable: false }));
  }
}

class NavigationDestination {
  #url: string;
  #key: string;
  #id: string;
  #index: number;
  #sameDocument: boolean;
  #serializedState: unknown;

  constructor(token: symbol, init: NavigationEntryInit) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#url = init.url ?? "";
    this.#key = init.key;
    this.#id = init.id;
    this.#index = init.index;
    this.#sameDocument = init.sameDocument;
    this.#serializedState = init.state;
  }

  get url(): string {
    return this.#url;
  }
  get key(): string {
    return this.#key;
  }
  get id(): string {
    return this.#id;
  }
  get index(): number {
    return this.#index;
  }
  get sameDocument(): boolean {
    return this.#sameDocument;
  }

  getState(): unknown {
    return cloneState(this.#serializedState);
  }

  _redirect(url: string, clonedState: unknown): void {
    this.#url = url;
    this.#serializedState = clonedState;
  }

  _setSameDocument(sameDocument: boolean): void {
    this.#sameDocument = sameDocument;
  }
}

class NavigationActivation {
  #from: NavigationHistoryEntry | null;
  #entry: NavigationHistoryEntry;
  #navigationType: NavigationType;

  constructor(
    token: symbol,
    init: {
      from: NavigationHistoryEntry | null;
      entry: NavigationHistoryEntry;
      navigationType: NavigationType;
    },
  ) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#from = init.from;
    this.#entry = init.entry;
    this.#navigationType = init.navigationType;
  }

  get from(): NavigationHistoryEntry | null {
    return this.#from;
  }
  get entry(): NavigationHistoryEntry {
    return this.#entry;
  }
  get navigationType(): NavigationType {
    return this.#navigationType;
  }
}

class NavigationTransition {
  // `navigationType` and `to` read live from the ongoing navigation: a precommit handler may
  // redirect it before commit, and the transition must report the redirected type and destination.
  #ongoing: OngoingNavigation | null;
  #navigationType: NavigationType;
  #from: NavigationHistoryEntry;
  #to: NavigationDestination;
  #committed: Promise<void>;
  #finished: Promise<void>;

  constructor(
    token: symbol,
    init: {
      navigationType: NavigationType;
      from: NavigationHistoryEntry;
      to: NavigationDestination;
      committed: Promise<void>;
      finished: Promise<void>;
      ongoing?: OngoingNavigation;
    },
  ) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#ongoing = init.ongoing ?? null;
    this.#navigationType = init.navigationType;
    this.#from = init.from;
    this.#to = init.to;
    this.#committed = init.committed;
    this.#finished = init.finished;
  }

  get navigationType(): NavigationType {
    return this.#ongoing === null ? this.#navigationType : this.#ongoing.navigationType;
  }
  get from(): NavigationHistoryEntry {
    return this.#from;
  }
  get to(): NavigationDestination {
    return this.#to;
  }
  get committed(): Promise<void> {
    return this.#committed;
  }
  get finished(): Promise<void> {
    return this.#finished;
  }
}

class NavigationPrecommitController {
  #ongoing: OngoingNavigation;

  constructor(token: symbol, ongoing: OngoingNavigation) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#ongoing = ongoing;
  }

  redirect(url: string, options?: NavigationNavigateOptions): void {
    const ongoing = this.#ongoing;
    if (ongoing.committed || ongoing.aborted) {
      throw new NativeDOMException(
        "Failed to execute 'redirect' on 'NavigationPrecommitController': the navigation is already committed or aborted.",
        "InvalidStateError",
      );
    }
    if (ongoing.navigationType === "traverse" || ongoing.navigationType === "reload") {
      throw new NativeDOMException(
        "Failed to execute 'redirect' on 'NavigationPrecommitController': a " +
          ongoing.navigationType +
          " navigation cannot be redirected.",
        "InvalidStateError",
      );
    }
    if (ongoing.redirectCount >= MAX_PRECOMMIT_REDIRECTS) {
      throw new NativeDOMException(
        "Failed to execute 'redirect' on 'NavigationPrecommitController': too many redirects.",
        "InvalidStateError",
      );
    }
    const dict = dictionaryOrUndefined(options);
    const rawHistory = readMember(dict, "history");
    const behavior = rawHistory === undefined ? "auto" : toHistoryBehavior(rawHistory);
    const target = parseUrl(String(url), ongoing.documentUrl);
    if (!target) {
      throw new NativeDOMException(
        "Failed to execute 'redirect' on 'NavigationPrecommitController': invalid URL.",
        "SyntaxError",
      );
    }
    if (!sameOrigin(target, parseUrl(ongoing.documentUrl))) {
      throw new NativeDOMException(
        "Failed to execute 'redirect' on 'NavigationPrecommitController': the URL is cross-origin.",
        "SecurityError",
      );
    }
    // Clone before mutating so an unclonable state leaves the destination untouched.
    let clonedState = ongoing.destination.getState();
    if (dict !== undefined && "state" in dict) clonedState = cloneState(Reflect.get(dict, "state"));
    ongoing.redirectCount += 1;
    if (behavior !== "auto") ongoing.navigationType = behavior;
    ongoing.destination._redirect(target.href, clonedState);
  }

  addHandler(handler: NavigationInterceptHandler): void {
    const ongoing = this.#ongoing;
    if (typeof handler !== "function") {
      throw new TypeError(
        "Failed to execute 'addHandler' on 'NavigationPrecommitController': the handler is not a function.",
      );
    }
    if (ongoing.committed || ongoing.aborted) {
      throw new NativeDOMException(
        "Failed to execute 'addHandler' on 'NavigationPrecommitController': the navigation is already committed or aborted.",
        "InvalidStateError",
      );
    }
    if (ongoing.precommitHandlers.length + ongoing.handlers.length >= MAX_INTERCEPT_HANDLERS) {
      throw new NativeDOMException(
        "Failed to execute 'addHandler' on 'NavigationPrecommitController': too many handlers.",
        "InvalidStateError",
      );
    }
    ongoing.handlers.push(handler);
  }
}

// The base Event constructor only reads bubbles/cancelable/composed; the event classes below
// validate every other member themselves so a bad dictionary names the interface it built.
function eventInitFrom(value: unknown): Idl.EventInit {
  if (!isDictionary(value)) return {};
  return {
    bubbles: Boolean(Reflect.get(value, "bubbles")),
    cancelable: Boolean(Reflect.get(value, "cancelable")),
    composed: Boolean(Reflect.get(value, "composed")),
  };
}

class NavigateEvent extends KsEvent {
  #navigationType: NavigationType;
  #destination: NavigationDestination;
  #canIntercept: boolean;
  #userInitiated: boolean;
  #hashChange: boolean;
  #signal: AbortSignal;
  #formData: Idl.FormData | null;
  #downloadRequest: string | null;
  #info: unknown;
  #hasUAVisualTransition: boolean;
  #sourceElement: Idl.Element | null;
  #ongoing: OngoingNavigation | null = null;

  constructor(type: string, eventInitDict: NavigateEventInit) {
    super(type, eventInitFrom(eventInitDict));
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to construct 'NavigateEvent': 2 arguments required, but only " +
          arguments.length +
          " present.",
      );
    }
    const dict: unknown = eventInitDict;
    if (!isDictionary(dict)) {
      throw new TypeError(
        "Failed to construct 'NavigateEvent': The provided value is not of type 'NavigateEventInit'.",
      );
    }
    const destination: unknown = Reflect.get(dict, "destination");
    if (!(destination instanceof NavigationDestination)) {
      throw new TypeError(
        "Failed to construct 'NavigateEvent': member destination is not of type NavigationDestination.",
      );
    }
    const signal: unknown = Reflect.get(dict, "signal");
    if (!isAbortSignal(signal)) {
      throw new TypeError(
        "Failed to construct 'NavigateEvent': member signal is not of type AbortSignal.",
      );
    }
    let formData: Idl.FormData | null = null;
    const rawFormData: unknown = Reflect.get(dict, "formData");
    if (rawFormData !== undefined && rawFormData !== null) {
      if (!isFormDataObject(rawFormData)) {
        throw new TypeError(
          "Failed to construct 'NavigateEvent': member formData is not of type FormData.",
        );
      }
      formData = rawFormData;
    }
    let sourceElement: Idl.Element | null = null;
    const rawSourceElement: unknown = Reflect.get(dict, "sourceElement");
    if (rawSourceElement !== undefined && rawSourceElement !== null) {
      if (!isElementObject(rawSourceElement)) {
        throw new TypeError(
          "Failed to construct 'NavigateEvent': member sourceElement is not of type Element.",
        );
      }
      sourceElement = rawSourceElement;
    }
    const rawNavigationType: unknown = Reflect.get(dict, "navigationType");
    const rawDownloadRequest: unknown = Reflect.get(dict, "downloadRequest");
    this.#navigationType =
      rawNavigationType === undefined ? "push" : toNavigationType(rawNavigationType);
    this.#destination = destination;
    this.#canIntercept = Boolean(Reflect.get(dict, "canIntercept"));
    this.#userInitiated = Boolean(Reflect.get(dict, "userInitiated"));
    this.#hashChange = Boolean(Reflect.get(dict, "hashChange"));
    this.#signal = signal;
    this.#formData = formData;
    this.#downloadRequest =
      rawDownloadRequest === undefined || rawDownloadRequest === null
        ? null
        : String(rawDownloadRequest);
    this.#info = Reflect.get(dict, "info");
    this.#hasUAVisualTransition = Boolean(Reflect.get(dict, "hasUAVisualTransition"));
    this.#sourceElement = sourceElement;
  }

  get navigationType(): NavigationType {
    return this.#navigationType;
  }
  get destination(): NavigationDestination {
    return this.#destination;
  }
  get canIntercept(): boolean {
    return this.#canIntercept;
  }
  get userInitiated(): boolean {
    return this.#userInitiated;
  }
  get hashChange(): boolean {
    return this.#hashChange;
  }
  get signal(): AbortSignal {
    return this.#signal;
  }
  get formData(): Idl.FormData | null {
    return this.#formData;
  }
  get downloadRequest(): string | null {
    return this.#downloadRequest;
  }
  get info(): unknown {
    return this.#info;
  }
  get hasUAVisualTransition(): boolean {
    return this.#hasUAVisualTransition;
  }
  get sourceElement(): Idl.Element | null {
    return this.#sourceElement;
  }

  intercept(options?: NavigationInterceptOptions): void {
    const ongoing = this.#ongoing;
    if (!this.isTrusted || !ongoing) {
      throw new NativeDOMException(
        "Failed to execute 'intercept' on 'NavigateEvent': event is not trusted.",
        "SecurityError",
      );
    }
    if (!this.#canIntercept) {
      throw new NativeDOMException(
        "Failed to execute 'intercept' on 'NavigateEvent': navigation cannot be intercepted.",
        "SecurityError",
      );
    }
    if (this.eventPhase === 0 || this.defaultPrevented || ongoing.aborted) {
      throw new NativeDOMException(
        "Failed to execute 'intercept' on 'NavigateEvent': event is not actively being dispatched.",
        "InvalidStateError",
      );
    }
    const dict = dictionaryOrUndefined(options);
    const rawPrecommitHandler = readMember(dict, "precommitHandler");
    const rawHandler = readMember(dict, "handler");
    const rawFocusReset = readMember(dict, "focusReset");
    const rawScroll = readMember(dict, "scroll");
    let precommitHandler: NavigationPrecommitHandler | null = null;
    if (rawPrecommitHandler !== undefined) {
      if (typeof rawPrecommitHandler !== "function") {
        throw new TypeError(
          "Failed to execute 'intercept' on 'NavigateEvent': precommitHandler is not a function.",
        );
      }
      if (!this.cancelable) {
        throw new NativeDOMException(
          "Failed to execute 'intercept' on 'NavigateEvent': a precommit handler needs a cancelable event.",
          "InvalidStateError",
        );
      }
      precommitHandler = toCallable(rawPrecommitHandler);
    }
    let handler: NavigationInterceptHandler | null = null;
    if (rawHandler !== undefined) {
      if (typeof rawHandler !== "function") {
        throw new TypeError(
          "Failed to execute 'intercept' on 'NavigateEvent': handler is not a function.",
        );
      }
      handler = toCallable(rawHandler);
    }
    const focusReset = rawFocusReset === undefined ? null : toFocusReset(rawFocusReset);
    const scroll = rawScroll === undefined ? null : toScrollBehavior(rawScroll);
    const added = (precommitHandler === null ? 0 : 1) + (handler === null ? 0 : 1);
    const registered = ongoing.precommitHandlers.length + ongoing.handlers.length;
    if (registered + added > MAX_INTERCEPT_HANDLERS) {
      throw new NativeDOMException(
        "Failed to execute 'intercept' on 'NavigateEvent': too many handlers.",
        "InvalidStateError",
      );
    }
    ongoing.intercepted = true;
    if (precommitHandler !== null) ongoing.precommitHandlers.push(precommitHandler);
    if (handler !== null) ongoing.handlers.push(handler);
    if (focusReset !== null) ongoing.focusReset = focusReset;
    if (scroll !== null) ongoing.scroll = scroll;
    // An intercepted navigation never leaves the document, whatever the URL says.
    ongoing.destination._setSameDocument(true);
  }

  scroll(): void {
    const ongoing = this.#ongoing;
    if (!this.isTrusted || !ongoing) {
      throw new NativeDOMException(
        "Failed to execute 'scroll' on 'NavigateEvent': event is not trusted.",
        "SecurityError",
      );
    }
    if (!ongoing.intercepted || !ongoing.committed || ongoing.scrolled || this.#signal.aborted) {
      throw new NativeDOMException(
        "Failed to execute 'scroll' on 'NavigateEvent': the navigation is not ready to scroll.",
        "InvalidStateError",
      );
    }
    ongoing.scrolled = true;
    ongoing.performScroll();
  }

  _bind(ongoing: OngoingNavigation): void {
    this.#ongoing = ongoing;
  }
}

class NavigationCurrentEntryChangeEvent extends KsEvent {
  #navigationType: NavigationType | null;
  #from: NavigationHistoryEntry;

  constructor(type: string, eventInitDict: NavigationCurrentEntryChangeEventInit) {
    super(type, eventInitFrom(eventInitDict));
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to construct 'NavigationCurrentEntryChangeEvent': 2 arguments required, but only " +
          arguments.length +
          " present.",
      );
    }
    const dict: unknown = eventInitDict;
    if (!isDictionary(dict)) {
      throw new TypeError(
        "Failed to construct 'NavigationCurrentEntryChangeEvent': The provided value is not of type 'NavigationCurrentEntryChangeEventInit'.",
      );
    }
    const from: unknown = Reflect.get(dict, "from");
    if (!(from instanceof NavigationHistoryEntry)) {
      throw new TypeError(
        "Failed to construct 'NavigationCurrentEntryChangeEvent': member from is not of type NavigationHistoryEntry.",
      );
    }
    const rawNavigationType: unknown = Reflect.get(dict, "navigationType");
    this.#from = from;
    this.#navigationType =
      rawNavigationType === undefined || rawNavigationType === null
        ? null
        : toNavigationType(rawNavigationType);
  }

  get navigationType(): NavigationType | null {
    return this.#navigationType;
  }
  get from(): NavigationHistoryEntry {
    return this.#from;
  }
}

class Navigation extends KsEventTarget {
  #host: NavigationHost;
  #entries: NavigationHistoryEntry[];
  #currentIndex = 0;
  #transition: NavigationTransition | null = null;
  #activation: NavigationActivation;
  #ongoing: OngoingNavigation | null = null;

  constructor(token: symbol, host: NavigationHost) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#host = host;
    const entry = new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
      url: host.getCurrentUrl(),
      key: createUuid(),
      id: createUuid(),
      index: 0,
      sameDocument: true,
      state: undefined,
    });
    this.#entries = [entry];
    this.#activation = new NavigationActivation(INTERNAL_CONSTRUCT, {
      from: null,
      entry,
      navigationType: "push",
    });
  }

  get currentEntry(): NavigationHistoryEntry | null {
    if (!this.#isDocumentFullyActive()) return null;
    const index = this.#currentIndex;
    return index >= 0 && index < this.#entries.length ? this.#entries[index] : null;
  }
  get transition(): NavigationTransition | null {
    return this.#transition;
  }
  get activation(): NavigationActivation {
    return this.#activation;
  }
  get canGoBack(): boolean {
    return this.#currentIndex > 0;
  }
  get canGoForward(): boolean {
    return this.#currentIndex >= 0 && this.#currentIndex < this.#entries.length - 1;
  }

  get onnavigate(): Idl.EventHandler {
    return readEventHandler(this, "navigate");
  }
  set onnavigate(value: Idl.EventHandler) {
    writeEventHandler(this, "navigate", value);
  }
  get onnavigatesuccess(): Idl.EventHandler {
    return readEventHandler(this, "navigatesuccess");
  }
  set onnavigatesuccess(value: Idl.EventHandler) {
    writeEventHandler(this, "navigatesuccess", value);
  }
  get onnavigateerror(): Idl.EventHandler {
    return readEventHandler(this, "navigateerror");
  }
  set onnavigateerror(value: Idl.EventHandler) {
    writeEventHandler(this, "navigateerror", value);
  }
  get oncurrententrychange(): Idl.EventHandler {
    return readEventHandler(this, "currententrychange");
  }
  set oncurrententrychange(value: Idl.EventHandler) {
    writeEventHandler(this, "currententrychange", value);
  }

  entries(): NavigationHistoryEntry[] {
    if (!this.#isDocumentFullyActive()) return [];
    return this.#entries.slice();
  }

  updateCurrentEntry(options: NavigationUpdateCurrentEntryOptions): void {
    const dict: unknown = options;
    if (!isDictionary(dict) || !("state" in dict)) {
      throw new TypeError(
        "Failed to execute 'updateCurrentEntry' on 'Navigation': required member state is undefined.",
      );
    }
    const current = this.currentEntry;
    if (!current) {
      throw new NativeDOMException("Document is not active.", "InvalidStateError");
    }
    const cloned = cloneState(Reflect.get(dict, "state"));
    current._setState(cloned);
    dispatchTrustedOnKey(
      this,
      new NavigationCurrentEntryChangeEvent("currententrychange", {
        navigationType: null,
        from: current,
      }),
    );
  }

  navigate(url: string, options?: NavigationNavigateOptions): NavigationResult {
    const dict = dictionaryOrUndefined(options);
    const rawHistory = readMember(dict, "history");
    const behavior = rawHistory === undefined ? "auto" : toHistoryBehavior(rawHistory);
    const info = readMember(dict, "info");
    const current = this.currentEntry;
    if (!current) {
      return earlyErrorResult(
        new NativeDOMException("Document is not fully active.", "InvalidStateError"),
      );
    }
    const baseUrl = this.#baseUrl();
    const target = parseUrl(String(url), baseUrl);
    if (!target) {
      return earlyErrorResult(new NativeDOMException("Invalid URL.", "SyntaxError"));
    }
    let clonedState: unknown = undefined;
    if (dict !== undefined && "state" in dict) {
      try {
        clonedState = cloneState(Reflect.get(dict, "state"));
      } catch (error) {
        return earlyErrorResult(error);
      }
    }
    const currentParsed = parseUrl(current.url ?? baseUrl, baseUrl);
    const canIntercept = sameOrigin(target, currentParsed);
    const hashChange = isFragmentChange(currentParsed, target);
    const navigationType: NavigationType = behavior === "replace" ? "replace" : "push";
    const destination = new NavigationDestination(INTERNAL_CONSTRUCT, {
      url: target.href,
      key: navigationType === "replace" ? current.key : "",
      id: "",
      index: -1,
      sameDocument: hashChange,
      state: clonedState,
    });
    return this.#runNavigation({
      navigationType,
      destination,
      canIntercept,
      hashChange,
      info,
      from: current,
      targetEntry: null,
    });
  }

  reload(options?: NavigationReloadOptions): NavigationResult {
    const current = this.currentEntry;
    if (!current) {
      return earlyErrorResult(
        new NativeDOMException("Document is not fully active.", "InvalidStateError"),
      );
    }
    const dict = dictionaryOrUndefined(options);
    let clonedState: unknown;
    if (dict !== undefined && "state" in dict) {
      try {
        clonedState = cloneState(Reflect.get(dict, "state"));
      } catch (error) {
        return earlyErrorResult(error);
      }
    } else {
      clonedState = current.getState();
    }
    const destination = new NavigationDestination(INTERNAL_CONSTRUCT, {
      url: current.url ?? this.#baseUrl(),
      key: current.key,
      id: current.id,
      index: current.index,
      sameDocument: false,
      state: clonedState,
    });
    return this.#runNavigation({
      navigationType: "reload",
      destination,
      canIntercept: true,
      hashChange: false,
      info: readMember(dict, "info"),
      from: current,
      targetEntry: null,
    });
  }

  traverseTo(key: string, options?: NavigationOptions): NavigationResult {
    const current = this.currentEntry;
    if (!current) {
      return earlyErrorResult(
        new NativeDOMException("Document is not fully active.", "InvalidStateError"),
      );
    }
    const keyString = String(key);
    let targetIndex = -1;
    for (let index = 0; index < this.#entries.length; index++) {
      if (this.#entries[index].key === keyString) {
        targetIndex = index;
        break;
      }
    }
    const targetEntry = targetIndex < 0 ? null : this.#entries[targetIndex];
    if (!targetEntry) {
      return earlyErrorResult(
        new NativeDOMException("No navigation entry with the given key.", "InvalidStateError"),
      );
    }
    if (targetEntry === current) {
      return { committed: Promise.resolve(targetEntry), finished: Promise.resolve(targetEntry) };
    }
    const baseUrl = this.#baseUrl();
    const targetParsed = parseUrl(targetEntry.url ?? baseUrl, baseUrl);
    const currentParsed = parseUrl(current.url ?? baseUrl, baseUrl);
    const hashChange = isFragmentChange(currentParsed, targetParsed);
    const destination = new NavigationDestination(INTERNAL_CONSTRUCT, {
      url: targetEntry.url ?? baseUrl,
      key: targetEntry.key,
      id: targetEntry.id,
      index: targetEntry.index,
      sameDocument: targetEntry.sameDocument,
      state: targetEntry.getState(),
    });
    return this.#runNavigation({
      navigationType: "traverse",
      destination,
      canIntercept: targetEntry.sameDocument,
      hashChange,
      info: readMember(dictionaryOrUndefined(options), "info"),
      from: current,
      targetEntry,
    });
  }

  back(options?: NavigationOptions): NavigationResult {
    if (!this.canGoBack) {
      return earlyErrorResult(new NativeDOMException("Cannot go back.", "InvalidStateError"));
    }
    return this.traverseTo(this.#entries[this.#currentIndex - 1].key, options);
  }

  forward(options?: NavigationOptions): NavigationResult {
    if (!this.canGoForward) {
      return earlyErrorResult(new NativeDOMException("Cannot go forward.", "InvalidStateError"));
    }
    return this.traverseTo(this.#entries[this.#currentIndex + 1].key, options);
  }

  // window.history keeps the entry list in sync through these; they never dispatch `navigate`,
  // so a pushState never starts a navigation of its own.
  _syncPush(url: string, state?: unknown): NavigationHistoryEntry {
    const cloned = cloneState(state);
    const removed = this.#entries.splice(this.#currentIndex + 1);
    for (const stale of removed) stale._dispose();
    const entry = new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
      url,
      key: createUuid(),
      id: createUuid(),
      index: this.#entries.length,
      sameDocument: true,
      state: cloned,
    });
    this.#entries.push(entry);
    this.#currentIndex = entry.index;
    this.#trimEntries();
    return entry;
  }

  _syncReplace(url: string, state?: unknown): NavigationHistoryEntry {
    const cloned = cloneState(state);
    const previous = this.#entries[this.#currentIndex];
    const entry = new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
      url,
      key: previous.key,
      id: createUuid(),
      index: this.#currentIndex,
      sameDocument: true,
      state: cloned,
    });
    this.#entries[this.#currentIndex] = entry;
    previous._dispose();
    return entry;
  }

  _syncTraverse(index: number): NavigationHistoryEntry | null {
    if (!Number.isInteger(index) || index < 0 || index >= this.#entries.length) return null;
    this.#currentIndex = index;
    return this.#entries[index];
  }

  // `window.stop()` entry point. Only an in-flight navigation can be aborted; otherwise this is a
  // no-op, so a page that calls stop() outside a navigation sees nothing.
  _abortOngoingByStop(): void {
    const ongoing = this.#ongoing;
    if (ongoing === null) return;
    this.#abortOngoing(ongoing, new NativeDOMException("Navigation was aborted.", "AbortError"));
  }

  // Fragment navigations (`location.hash = ...`, `<a href="#...">`) run through the same navigate
  // event machinery as `navigate()` so a page handler can intercept them.
  _fireHashChangeNavigation(url: string): NavigationResult {
    const current = this.currentEntry;
    if (!current) {
      return earlyErrorResult(
        new NativeDOMException("Document is not fully active.", "InvalidStateError"),
      );
    }
    const baseUrl = this.#baseUrl();
    const target = parseUrl(String(url), baseUrl);
    if (!target) {
      return earlyErrorResult(new NativeDOMException("Invalid URL.", "SyntaxError"));
    }
    const destination = new NavigationDestination(INTERNAL_CONSTRUCT, {
      url: target.href,
      key: "",
      id: "",
      index: -1,
      sameDocument: true,
      state: undefined,
    });
    return this.#runNavigation({
      navigationType: "push",
      destination,
      canIntercept: sameOrigin(target, parseUrl(current.url ?? baseUrl, baseUrl)),
      hashChange: true,
      info: undefined,
      from: current,
      targetEntry: null,
    });
  }

  #isDocumentFullyActive(): boolean {
    const check = this.#host.isDocumentFullyActive;
    if (typeof check !== "function") return true;
    try {
      return check.call(this.#host) !== false;
    } catch {
      return true;
    }
  }

  #baseUrl(): string {
    const documentUrl = this.#host.getDocumentUrl?.();
    if (typeof documentUrl === "string" && documentUrl.length > 0) return documentUrl;
    return this.#host.getCurrentUrl();
  }

  #hasTransientActivation(): boolean {
    try {
      return this.#host.hasTransientActivation?.() === true;
    } catch {
      return false;
    }
  }

  #scrollToOrigin(): void {
    try {
      this.#host.scrollTo?.(0, 0);
    } catch {}
  }

  // Evicts the oldest entries so a page that navigates forever cannot grow the list.
  #trimEntries(): void {
    const excess = this.#entries.length - MAX_NAVIGATION_ENTRIES;
    if (excess <= 0) return;
    const removed = this.#entries.splice(0, excess);
    this.#currentIndex = Math.max(0, this.#currentIndex - excess);
    for (const stale of removed) stale._dispose();
    for (let index = 0; index < this.#entries.length; index++) {
      this.#entries[index]._setIndex(index);
    }
  }

  #runNavigation(request: NavigationRequest): NavigationResult {
    const previous = this.#ongoing;
    if (previous) {
      this.#abortOngoing(previous, new NativeDOMException("Navigation was aborted.", "AbortError"));
    }
    const resultCommitted = deferred<NavigationHistoryEntry>();
    const resultFinished = deferred<NavigationHistoryEntry>();
    const transitionCommitted = deferred<void>();
    const transitionFinished = deferred<void>();
    // The transition promises mirror the result promises, and page code usually ignores them;
    // marking them handled keeps an aborted navigation from surfacing as an unhandled rejection
    // while still rejecting for anyone who does await them.
    void transitionCommitted.promise.catch(() => {});
    void transitionFinished.promise.catch(() => {});
    const abortController = new NativeAbortController();
    const ongoing: OngoingNavigation = {
      abortController,
      destination: request.destination,
      from: request.from,
      targetEntry: request.targetEntry,
      hashChange: request.hashChange,
      canIntercept: request.canIntercept,
      documentUrl: this.#baseUrl(),
      resultCommitted,
      resultFinished,
      transitionCommitted,
      transitionFinished,
      precommitHandlers: [],
      handlers: [],
      performScroll: () => this.#scrollToOrigin(),
      navigationType: request.navigationType,
      committed: false,
      aborted: false,
      intercepted: false,
      scrolled: false,
      redirectCount: 0,
      focusReset: null,
      scroll: null,
    };
    const result: NavigationResult = {
      committed: resultCommitted.promise,
      finished: resultFinished.promise,
    };
    const event = new NavigateEvent("navigate", {
      bubbles: false,
      cancelable: true,
      navigationType: ongoing.navigationType,
      destination: ongoing.destination,
      canIntercept: ongoing.canIntercept,
      userInitiated: this.#hasTransientActivation(),
      hashChange: ongoing.hashChange,
      signal: abortController.signal,
      formData: null,
      downloadRequest: null,
      info: request.info,
      hasUAVisualTransition: false,
      sourceElement: null,
    });
    event._bind(ongoing);
    this.#ongoing = ongoing;
    dispatchTrustedOnKey(this, event);
    if (ongoing.aborted) return result;
    if (isEventDefaultPrevented(event)) {
      this.#abortOngoing(ongoing, new NativeDOMException("Navigation was aborted.", "AbortError"));
      return result;
    }
    if (
      ongoing.intercepted ||
      ongoing.hashChange ||
      (ongoing.navigationType === "traverse" && ongoing.destination.sameDocument)
    ) {
      this.#transition = new NavigationTransition(INTERNAL_CONSTRUCT, {
        navigationType: ongoing.navigationType,
        from: request.from,
        to: ongoing.destination,
        committed: transitionCommitted.promise,
        finished: transitionFinished.promise,
        ongoing,
      });
    }
    if (ongoing.precommitHandlers.length > 0) {
      this.#runPrecommitHandlers(ongoing);
      return result;
    }
    if (ongoing.intercepted) {
      this.#afterCommit(ongoing, this.#commitOngoing(ongoing));
      return result;
    }
    if (ongoing.hashChange || ongoing.navigationType === "traverse") {
      this.#settleNavigation(ongoing, this.#commitOngoing(ongoing), new KsEvent("navigatesuccess"));
      return result;
    }
    try {
      this.#host.onUninterceptedNavigation?.(ongoing.destination.url, ongoing.navigationType);
    } catch {}
    // A cross-document navigation leaves this document, so only the promises are settled here.
    this.#settleNavigation(ongoing, this.#commitOngoing(ongoing), null);
    return result;
  }

  #runPrecommitHandlers(ongoing: OngoingNavigation): void {
    const controller = new NavigationPrecommitController(INTERNAL_CONSTRUCT, ongoing);
    const runs: Array<Promise<unknown>> = [];
    for (const handler of ongoing.precommitHandlers) {
      try {
        runs.push(Promise.resolve(handler(controller)));
      } catch (error) {
        runs.push(Promise.reject(error));
      }
    }
    void Promise.all(runs).then(
      () => {
        if (ongoing.aborted) return;
        this.#afterCommit(ongoing, this.#commitOngoing(ongoing));
      },
      (reason: unknown) => {
        if (!ongoing.aborted) this.#abortOngoing(ongoing, reason);
      },
    );
  }

  #afterCommit(ongoing: OngoingNavigation, entry: NavigationHistoryEntry): void {
    if (ongoing.handlers.length === 0) {
      this.#finishIntercepted(ongoing, entry);
      return;
    }
    const runs: Array<Promise<unknown>> = [];
    for (const handler of ongoing.handlers) {
      try {
        runs.push(Promise.resolve(handler()));
      } catch (error) {
        runs.push(Promise.reject(error));
      }
    }
    void Promise.all(runs).then(
      () => {
        if (!ongoing.aborted) this.#finishIntercepted(ongoing, entry);
      },
      (reason: unknown) => {
        if (!ongoing.aborted) this.#abortOngoing(ongoing, reason);
      },
    );
  }

  #settleNavigation(
    ongoing: OngoingNavigation,
    entry: NavigationHistoryEntry,
    completionEvent: KsEvent | null,
  ): void {
    this.#transition = null;
    if (this.#ongoing === ongoing) this.#ongoing = null;
    if (completionEvent) dispatchTrustedOnKey(this, completionEvent);
    ongoing.resultFinished.resolve(entry);
    ongoing.transitionFinished.resolve(undefined);
  }

  // Only an intercepted navigation runs the default scroll hook; a cross-document navigation
  // leaves this document instead.
  #finishIntercepted(ongoing: OngoingNavigation, entry: NavigationHistoryEntry): void {
    if (ongoing.scroll !== "manual" && !ongoing.scrolled) ongoing.performScroll();
    this.#settleNavigation(ongoing, entry, new KsEvent("navigatesuccess"));
  }

  #abortOngoing(ongoing: OngoingNavigation, reason: unknown): void {
    if (ongoing.aborted) return;
    ongoing.aborted = true;
    try {
      ongoing.abortController.abort(reason);
    } catch {}
    this.#transition = null;
    if (this.#ongoing === ongoing) this.#ongoing = null;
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

  // Applies the committed entry to the list, mirrors the URL to the host, and reports the change.
  #commitOngoing(ongoing: OngoingNavigation): NavigationHistoryEntry {
    const destination = ongoing.destination;
    const from = ongoing.from;
    const navigationType = ongoing.navigationType;
    let entry: NavigationHistoryEntry;
    if (navigationType === "push") {
      const removed = this.#entries.splice(this.#currentIndex + 1);
      for (const stale of removed) stale._dispose();
      entry = new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
        url: destination.url,
        key: createUuid(),
        id: createUuid(),
        index: this.#entries.length,
        sameDocument: true,
        state: destination.getState(),
      });
      this.#entries.push(entry);
      this.#currentIndex = entry.index;
      this.#trimEntries();
    } else if (navigationType === "replace") {
      const replaced = this.#entries[this.#currentIndex];
      entry = new NavigationHistoryEntry(INTERNAL_CONSTRUCT, {
        url: destination.url,
        key: replaced.key,
        id: createUuid(),
        index: this.#currentIndex,
        sameDocument: true,
        state: destination.getState(),
      });
      this.#entries[this.#currentIndex] = entry;
      replaced._dispose();
    } else if (navigationType === "reload") {
      from._setState(destination.getState());
      entry = from;
    } else {
      const target = ongoing.targetEntry;
      const targetIndex = target ? this.#entries.indexOf(target) : -1;
      if (target && targetIndex >= 0) this.#currentIndex = targetIndex;
      entry = target ?? from;
    }
    try {
      this.#host.onHistoryCommit?.(
        navigationType,
        entry.url ?? "",
        entry.getState(),
        this.#currentIndex,
        MAX_NAVIGATION_ENTRIES,
      );
    } catch {}
    try {
      this.#host.setCurrentUrl?.(
        entry.url ?? "",
        historyUpdateReason(navigationType, ongoing.hashChange),
      );
    } catch {}
    dispatchTrustedOnKey(
      this,
      new NavigationCurrentEntryChangeEvent("currententrychange", { navigationType, from }),
    );
    ongoing.committed = true;
    ongoing.resultCommitted.resolve(entry);
    ongoing.transitionCommitted.resolve(undefined);
    return entry;
  }
}

finalizeInterface(
  NavigationHistoryEntry,
  idlInterfaceMeta("NavigationHistoryEntry", {
    parent: KsEventTarget,
    brandOps: true,
    brandAttrs: true,
  }),
);
finalizeInterface(
  NavigationDestination,
  idlInterfaceMeta("NavigationDestination", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  NavigationTransition,
  idlInterfaceMeta("NavigationTransition", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  NavigationActivation,
  idlInterfaceMeta("NavigationActivation", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  NavigationPrecommitController,
  idlInterfaceMeta("NavigationPrecommitController", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  NavigateEvent,
  idlInterfaceMeta("NavigateEvent", { parent: KsEvent, brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  NavigationCurrentEntryChangeEvent,
  idlInterfaceMeta("NavigationCurrentEntryChangeEvent", {
    parent: KsEvent,
    brandOps: true,
    brandAttrs: true,
  }),
);
finalizeInterface(
  Navigation,
  idlInterfaceMeta("Navigation", { parent: KsEventTarget, brandOps: true, brandAttrs: true }),
);

/** Builds the `window.navigation` object and the history synchronization hooks that feed it. */
export function createNavigation(host: NavigationHost): NavigationController {
  const navigation = new Navigation(INTERNAL_CONSTRUCT, host);
  return {
    navigation,
    syncPush: (url, state) => navigation._syncPush(url, state),
    syncReplace: (url, state) => navigation._syncReplace(url, state),
    syncTraverse: (index) => navigation._syncTraverse(index),
    abortOngoing: () => navigation._abortOngoingByStop(),
    fireHashChangeNavigation: (url) => navigation._fireHashChangeNavigation(url),
  };
}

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

export {
  Navigation,
  NavigateEvent,
  NavigationHistoryEntry,
  NavigationDestination,
  NavigationTransition,
  NavigationActivation,
  NavigationCurrentEntryChangeEvent,
  NavigationPrecommitController,
};

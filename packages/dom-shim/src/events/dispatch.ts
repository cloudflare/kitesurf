// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Handles listener registration, propagation, trusted dispatch, and listener exceptions.

import {
  ksGlobal,
  ksGlobalByKey,
  WINDOW_KEY,
  windowObj,
  windowProxy,
  documentImpl,
  dom,
  DOCUMENT_ID,
  nodeFor,
  elementFor,
  listenerRegistry,
} from "../state.js";
import type { ListenerEntry } from "../state.js";
import type * as Idl from "../idl/types.generated.js";
import { activationListenerIds, liveWrapper } from "../registries.js";
import { hostIdToDoc } from "../registries.js";
import { ksSpan, safeEventType } from "../otel.js";
import type { PointerDispatchHook } from "./pointer-capture-live.js";
import {
  KsErrorEvent,
  type KsEvent,
  type EventState,
  EMPTY_ROOT_CHAIN,
  eventState,
  exposesRelatedTarget,
  isEventDefaultPrevented,
  isEventInPassiveListener,
  rootChainOf,
  setEventCurrentTarget,
  setEventInPassiveListener,
  setEventTarget,
  syncPointerSubEventTargets,
} from "./event.js";
import { noteListenerRemoved, noteListenerType } from "../transitions.js";
import { __ks_setEventTrusted, __ks_trustedFlags } from "../trust.js";
import { HTML_NS, MAX_SHADOW_ROOT_HOPS } from "../constants.js";

let contentAttrHydrator: ((target: Idl.EventTarget, type: string) => void) | null = null;
let eventListenerGate: (() => boolean) | null = null;
const eventsInFlight = new WeakSet<object>();
const MAX_EVENT_PATH_HOPS = 1024;

// HTML's error-reporting-mode flag is per global object, so a frame's onerror can throw into
// another frame while the first frame is still reporting.
const globalsInErrorReportingMode = new WeakSet<object>();

// PageScript's frame Function proxy tags every function it creates with the frame's window.
// Dispatch uses the tag to set that realm's window.event and to report its throws there.
const callbackRealms = new WeakMap<object, object>();

export function tagCallbackRealm(fn: object, win: object): void {
  callbackRealms.set(fn, win);
}

export function callbackRealmOf(fn: unknown): object | undefined {
  if (fn === null || (typeof fn !== "object" && typeof fn !== "function")) return undefined;
  return callbackRealms.get(fn);
}

// An EventTarget built inside a frame answers for that frame's document, so its listeners
// are skipped once the frame is no longer fully active.
const targetRealms = new WeakMap<object, object>();

export function tagTargetRealm(target: object, win: object): void {
  targetRealms.set(target, win);
}

export function targetRealmOf(target: unknown): object | undefined {
  if (target === null || (typeof target !== "object" && typeof target !== "function")) {
    return undefined;
  }
  return targetRealms.get(target);
}

let realmActiveChecker: ((win: object) => boolean) | null = null;

// PageScript knows when it detaches a frame; without a checker, the default reads the
// frame's own element and document, which the page can still mutate.
export function setRealmActiveChecker(fn: ((win: object) => boolean) | null): void {
  realmActiveChecker = fn;
}

// DOM §2.9 keeps one activation target per dispatch. The element module resolves it from the
// propagation path and dispatch runs its three hooks in the spec's order.
export interface ActivationHooks {
  readonly legacyPreActivation?: () => void;
  readonly activationBehavior?: (event: KsEvent) => void;
  readonly legacyCanceledActivation?: () => void;
}

export type ActivationResolver = (
  target: Idl.EventTarget,
  event: KsEvent,
  pathTargets: readonly Idl.EventTarget[],
) => ActivationHooks | null;

let activationResolver: ActivationResolver | null = null;

export function setActivationResolver(resolver: ActivationResolver | null): void {
  activationResolver = resolver;
}

interface DispatchMetadata {
  type: string;
  bubbles: boolean;
  cancelable: boolean;
  composed: boolean;
}

// A node id, WINDOW_KEY, or any non-node object target. The object case is keyed by identity,
// so a frame's window facade, which exposes no EventTarget members, is a valid dispatch key.
type EventTargetKey = number | string | Idl.EventTarget | object;

// One hop of a dispatch path, with the retargeted values fixed at dispatch start so a
// listener that moves nodes cannot change what later listeners see.
interface PropagationEntry {
  key: EventTargetKey;
  target: EventTargetKey;
  relatedTarget: EventTargetKey | null;
  inShadowTree: boolean;
  rootChain: ReadonlySet<number>;
}

export function setContentAttrHydrator(fn: (target: Idl.EventTarget, type: string) => void): void {
  contentAttrHydrator = fn;
}

export function setEventListenerGate(gate: (() => boolean) | null): void {
  eventListenerGate = gate;
}

export function isEventListenerAllowed(): boolean {
  return !eventListenerGate || eventListenerGate();
}

const objectListenerRegistry = new WeakMap<object, Map<string, ListenerEntry[]>>();

function isObjectKey(key: unknown): key is Idl.EventTarget {
  return typeof key === "object" && key !== null;
}

const nodeListenerRegistry = new WeakMap<object, Map<string, ListenerEntry[]>>();

// The events a mouse click fires at its target: a listener for one makes its element clickable
// in the accessibility tree, as Chrome's automation tree marks it.
export const ACTIVATION_EVENT_TYPES: ReadonlySet<string> = new Set([
  "click",
  "mousedown",
  "mouseup",
  "pointerdown",
  "pointerup",
  "auxclick",
]);

function hasActivationListener(byType: Map<string, ListenerEntry[]>): boolean {
  for (const type of ACTIVATION_EVENT_TYPES) {
    if ((byType.get(type)?.length ?? 0) > 0) return true;
  }
  return false;
}

export function activationListenerNodeIds(): number[] {
  const ids: number[] = [];
  for (const id of activationListenerIds) {
    const wrapper = liveWrapper(id);
    const byType = wrapper ? nodeListenerRegistry.get(wrapper) : undefined;
    if (byType && hasActivationListener(byType)) ids.push(id);
    else activationListenerIds.delete(id);
  }
  return ids;
}

export function listenersFor(
  key: EventTargetKey,
  type: string,
  create: boolean,
): ListenerEntry[] | null {
  if (typeof key === "number") {
    const wrapper = liveWrapper(key) ?? (create ? nodeFor(key) : undefined);
    if (!wrapper) return null;
    return listenersIn(nodeListenerRegistry, wrapper, type, create);
  }
  if (isObjectKey(key)) return listenersIn(objectListenerRegistry, key, type, create);
  return listenersIn(listenerRegistry, key, type, create);
}

function listenersIn<K>(
  registry: {
    get(k: K): Map<string, ListenerEntry[]> | undefined;
    set(k: K, v: Map<string, ListenerEntry[]>): unknown;
  },
  key: K,
  type: string,
  create: boolean,
): ListenerEntry[] | null {
  let byType = registry.get(key);
  if (!byType) {
    if (!create) return null;
    byType = new Map();
    registry.set(key, byType);
  }
  let list = byType.get(type);
  if (!list) {
    if (!create) return null;
    list = [];
    byType.set(type, list);
  }
  return list;
}

export interface NormalizedListenerOptions {
  capture: boolean;
  once: boolean;
  passive: boolean;
}

export function normalizeListenerOptions(options: unknown): NormalizedListenerOptions {
  if (options === null || options === undefined) {
    return { capture: false, once: false, passive: false };
  }
  if (typeof options === "object" || typeof options === "function") {
    return {
      capture: !!Reflect.get(options, "capture"),
      once: !!Reflect.get(options, "once"),
      passive: !!Reflect.get(options, "passive"),
    };
  }
  return { capture: !!options, once: false, passive: false };
}

export function listenerOptionsHadPassive(options: unknown): boolean {
  return (
    options != null &&
    typeof options === "object" &&
    "passive" in options &&
    options.passive !== undefined
  );
}

// Told by shape: the page can replace the AbortSignal global, and an instanceof check would
// then miss a signal made before it did.
function isAbortSignal(value: unknown): value is AbortSignal {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function"
  );
}

function extractListenerSignal(options: unknown): AbortSignal | undefined {
  if (options === null || options === undefined || typeof options !== "object") {
    return undefined;
  }
  if (!("signal" in options)) return undefined;
  const raw: unknown = Reflect.get(options, "signal");
  if (raw === undefined) return undefined;
  if (!isAbortSignal(raw)) {
    throw new TypeError(
      "Failed to execute 'addEventListener' on 'EventTarget': member signal is not of type AbortSignal.",
    );
  }
  return raw;
}

// Add a listener per DOM §2.7, validating and wiring `options.signal` when present.
// https://dom.spec.whatwg.org/#add-an-event-listener
export function addListener(
  key: EventTargetKey,
  type: unknown,
  listener: unknown,
  options: unknown,
  internal = false,
): void {
  if (typeof type !== "string") return;
  const opts = normalizeListenerOptions(options);
  const signal = extractListenerSignal(options);
  if (listener == null) return;
  if (typeof listener !== "function" && typeof listener !== "object") return;
  if (signal?.aborted) return;
  let passive = opts.passive;
  if (!listenerOptionsHadPassive(options)) {
    passive = defaultPassiveFor(key, type);
  }
  const list = listenersFor(key, type, true)!;
  for (const entry of list) {
    if (entry.listener === listener && entry.capture === opts.capture) return;
  }
  const entry: ListenerEntry = {
    listener,
    capture: opts.capture,
    once: opts.once,
    passive,
    ...(internal ? { internal: true } : {}),
  };
  if (signal) {
    const onAbort = () => removeListener(key, type, listener, opts.capture);
    signal.addEventListener("abort", onAbort, { once: true });
    entry.detachAbort = () => signal.removeEventListener("abort", onAbort);
  }
  list.push(entry);
  if (typeof key === "number" && ACTIVATION_EVENT_TYPES.has(type)) activationListenerIds.add(key);
  noteListenerType(type);
}

export function addInternalListener(
  target: Idl.EventTarget & { _id?: number },
  type: string,
  listener: Idl.EventListener,
  options?: Idl.AddEventListenerOptions | boolean,
): void {
  const key = typeof target._id === "number" ? target._id : target;
  addListener(key, type, listener, options, true);
}

export function defaultPassiveFor(key: EventTargetKey, type: string): boolean {
  if (type !== "touchstart" && type !== "touchmove" && type !== "wheel" && type !== "mousewheel") {
    return false;
  }
  if (key === WINDOW_KEY) return true;
  try {
    const doc = (windowObj && windowObj.document) || documentImpl;
    if (!doc) return false;
    if (key === doc._id) return true;
    const html = doc.documentElement;
    if (html && key === html._id) return true;
    const body = doc.body;
    if (body && key === body._id) return true;
  } catch {}
  return false;
}

export function removeListener(
  key: EventTargetKey,
  type: unknown,
  listener: unknown,
  options: unknown,
): void {
  if (typeof type !== "string") return;
  let capture = false;
  if (options !== null && options !== undefined) {
    if (typeof options === "object" || typeof options === "function") {
      capture = !!Reflect.get(options, "capture");
    } else {
      capture = !!options;
    }
  }
  const list = listenersFor(key, type, false);
  if (!list) return;
  for (let i = 0; i < list.length; i++) {
    const e = list[i];
    if (e.listener === listener && e.capture === capture) {
      e.detachAbort?.();
      e.detachAbort = undefined;
      list.splice(i, 1);
      noteListenerRemoved(type);
      return;
    }
  }
}

function flatParentId(nodeId: number): number {
  try {
    const slot = dom.assignedSlotOf(nodeId);
    if (slot >= 0) return slot;
  } catch {}
  try {
    const parent = dom.parentId(nodeId);
    return parent >= 0 && parent !== nodeId ? parent : -1;
  } catch {
    return -1;
  }
}

function shadowRootOf(nodeId: number): number {
  try {
    return dom.shadowHostId(nodeId) >= 0 ? nodeId : dom.containingShadowRootId(nodeId);
  } catch {
    return -1;
  }
}

// An HTML <form> in the propagation path. The namespace test is inline because importing
// isHtmlTag would close the cycle dispatch.ts -> element/html-tag.ts -> node-base.ts ->
// dispatch.ts; it counts a null namespace as HTML, which is how the parser-built wrappers read.
function isHtmlFormNode(nodeId: number): boolean {
  const el = elementFor(nodeId);
  if (el === null || el.localName !== "form") return false;
  const ns = el.namespaceURI;
  return !ns || ns === HTML_NS;
}

function isShadowNodeKey(key: EventTargetKey | null): boolean {
  return typeof key === "number" && shadowRootOf(key) >= 0;
}

function retargetId(aId: number, bKey: EventTargetKey): number {
  let a = aId;
  let safety = 0;
  while (safety++ < MAX_SHADOW_ROOT_HOPS) {
    const rootA = shadowRootOf(a);
    if (rootA < 0) return a;
    let contains = false;
    if (typeof bKey === "number") {
      let b = bKey;
      let s2 = 0;
      while (s2++ < MAX_SHADOW_ROOT_HOPS) {
        const rootB = shadowRootOf(b);
        if (rootB < 0) break;
        if (rootB === rootA) {
          contains = true;
          break;
        }
        let host = -1;
        try {
          host = dom.shadowHostId(rootB);
        } catch {}
        if (host < 0) break;
        b = host;
      }
    }
    if (contains) return a;
    let host = -1;
    try {
      host = dom.shadowHostId(rootA);
    } catch {}
    if (host < 0) return a;
    a = host;
  }
  return a;
}

function nonNodeEntry(key: EventTargetKey, origRelatedId: number): PropagationEntry {
  return {
    key,
    target: key,
    relatedTarget: origRelatedId >= 0 ? retargetId(origRelatedId, key) : null,
    inShadowTree: false,
    rootChain: EMPTY_ROOT_CHAIN,
  };
}

// Build the event path per DOM §2.9, with every shadow-adjusted value frozen here so the
// rest of dispatch never has to consult a tree a listener may have changed.
// https://dom.spec.whatwg.org/#concept-event-dispatch
export function propagationPath(
  targetKey: EventTargetKey,
  composed?: boolean,
  eventType?: string,
  origRelatedId = -1,
): PropagationEntry[] {
  if (targetKey === WINDOW_KEY) return [nonNodeEntry(WINDOW_KEY, origRelatedId)];
  if (isObjectKey(targetKey)) return [nonNodeEntry(targetKey, origRelatedId)];
  if (typeof targetKey !== "number") return [nonNodeEntry(WINDOW_KEY, origRelatedId)];

  const targetRootId = shadowRootOf(targetKey);
  // A non-composed event stops at the target's own shadow root.
  const stopAtRoot = composed === false ? targetRootId : -1;

  const path: PropagationEntry[] = [
    {
      key: targetKey,
      target: targetKey,
      relatedTarget: origRelatedId >= 0 ? retargetId(origRelatedId, targetKey) : null,
      inShadowTree: targetRootId >= 0,
      rootChain: rootChainOf(targetKey),
    },
  ];
  if (targetKey !== stopAtRoot) {
    let cur = flatParentId(targetKey);
    let safety = 0;
    while (cur != null && cur >= 0 && safety < MAX_EVENT_PATH_HOPS) {
      // A form's submit/reset event stops before an ancestor form: Chrome leaves the ancestor
      // form and everything above it out of the path, so a nested form's activation cannot run
      // the outer form's handlers. The target form itself is not in this loop.
      if ((eventType === "submit" || eventType === "reset") && isHtmlFormNode(cur)) break;
      const curRootId = shadowRootOf(cur);
      // A light-DOM hop encloses no shadow root, so it needs no chain and no allocation.
      const curChain = curRootId >= 0 ? rootChainOf(cur) : EMPTY_ROOT_CHAIN;
      const retargetedTarget = retargetId(targetKey, cur);
      const retargetedRelated = origRelatedId >= 0 ? retargetId(origRelatedId, cur) : null;
      // Step 5.9.5.3: stop when both target and relatedTarget retarget to this shadow host.
      if (retargetedTarget === cur && retargetedRelated === cur) break;
      path.push({
        key: cur,
        target: retargetedTarget,
        relatedTarget: retargetedRelated,
        inShadowTree: curRootId >= 0,
        rootChain: curChain,
      });
      if (cur === stopAtRoot) break;
      cur = flatParentId(cur);
      safety++;
    }
  }
  // Window is only in the path of a tree that reaches the page document.
  if (eventType !== "load" && path[path.length - 1].key === DOCUMENT_ID) {
    path.push({
      key: WINDOW_KEY,
      target: retargetId(targetKey, WINDOW_KEY),
      relatedTarget: origRelatedId >= 0 ? retargetId(origRelatedId, WINDOW_KEY) : null,
      inShadowTree: false,
      rootChain: EMPTY_ROOT_CHAIN,
    });
  }
  return path;
}

function setEventRelatedTarget(
  event: object & { relatedTarget?: unknown },
  value: Idl.EventTarget | null,
): void {
  if (exposesRelatedTarget(event)) eventState(event).relatedTarget = value;
  else event.relatedTarget = value;
}

function applyRetargeting(
  event: KsEvent,
  entry: PropagationEntry,
  targetKey: EventTargetKey,
  origRelatedId: number,
): boolean {
  const retargetedTarget = targetForKey(entry.target);
  setEventTarget(event, retargetedTarget);
  syncPointerSubEventTargets(event, retargetedTarget);
  if (origRelatedId >= 0) {
    setEventRelatedTarget(event, targetForKey(entry.relatedTarget));
    if (entry.relatedTarget === entry.target && origRelatedId !== targetKey) {
      return false;
    }
  }
  return true;
}

export function targetForKey(key: unknown): Idl.EventTarget | null {
  if (key === WINDOW_KEY) return windowProxy;
  if (isObjectKey(key)) return key;
  if (typeof key === "number") {
    const hostDoc = hostIdToDoc.get(key);
    if (hostDoc) return hostDoc;
    return nodeFor ? nodeFor(key) : null;
  }
  return null;
}

// The stack, else the message, of a thrown value, for the console.
function errorStackOrMessage(thrown: unknown): unknown {
  if (!thrown) return String(thrown);
  const stack: unknown = Reflect.get(Object(thrown), "stack");
  if (stack) return stack;
  const message: unknown = Reflect.get(Object(thrown), "message");
  return message ? message : String(thrown);
}

function isDispatchObject(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

export function reportException(thrown: unknown, targetWindow?: object): void {
  let win: object = globalThis;
  try {
    const windowValue: unknown = targetWindow ?? ksGlobal.window ?? globalThis;
    if (isDispatchObject(windowValue)) win = windowValue;
  } catch {}
  if (globalsInErrorReportingMode.has(win)) return;
  globalsInErrorReportingMode.add(win);
  try {
    const messageValue: unknown = thrown
      ? Reflect.get(Object(thrown), "message", thrown)
      : undefined;
    let message = "Uncaught " + String(thrown);
    if (messageValue) {
      if (typeof messageValue === "symbol") {
        throw new TypeError("Cannot convert a Symbol value to a string");
      }
      message = "Uncaught Error: " + String(messageValue);
    }
    const event = new KsErrorEvent("error", {
      message,
      error: thrown,
      cancelable: true,
      bubbles: false,
    });
    reportErrorEvent(win, event, message, thrown);
  } catch {
  } finally {
    globalsInErrorReportingMode.delete(win);
  }
}

// Dispatch the error event to a realm's `error` listeners, then run an `onerror` that the
// dispatch could not reach: a frame facade's dispatchEvent is a stub, and the embedder's
// window dispatches through the listener registry under its own key.
function reportErrorEvent(
  win: object,
  event: KsErrorEvent,
  message: string,
  thrown: unknown,
): void {
  const registryListeners = listenersFor(win, "error", false);
  const handledByRegistry = registryListeners !== null && registryListeners.length > 0;
  let dispatchedOnWin = false;
  if (handledByRegistry) {
    try {
      dispatchOnKey(win, event);
      dispatchedOnWin = true;
    } catch {}
  } else if (win === ksGlobal.window) {
    const dispatchEvent: unknown = Reflect.get(win, "dispatchEvent", win);
    if (typeof dispatchEvent === "function") {
      dispatchedOnWin = true;
      try {
        Reflect.apply(dispatchEvent, win, [event]);
      } catch {}
    }
  }
  const winHandler = readOnError(win);
  const globalHandler: unknown = ksGlobal.onerror || null;
  // A dispatched error event already ran the realm's onerror wrapper; only a distinct
  // global handler that dispatch cannot reach still runs here.
  const handler = dispatchedOnWin
    ? typeof globalHandler === "function" && globalHandler !== winHandler
      ? globalHandler
      : null
    : typeof winHandler === "function"
      ? winHandler
      : typeof globalHandler === "function"
        ? globalHandler
        : null;
  if (typeof handler === "function") invokeErrorHandler(win, handler, event, message, thrown);
}

function readOnError(win: object): unknown {
  try {
    return Reflect.get(win, "onerror", win) || null;
  } catch {
    return null;
  }
}

// HTML's onerror call takes the event's fields, sees the event on its own realm's `event`,
// and reports a throw to that realm so a second frame's handler still runs.
function invokeErrorHandler(
  win: object,
  handler: Function,
  event: KsErrorEvent,
  message: string,
  thrown: unknown,
): void {
  const realm = callbackRealmOf(handler) ?? win;
  const prevEvent = readRealmEvent(realm);
  writeRealmEvent(realm, event);
  try {
    Reflect.apply(handler, win, [message, "", 0, 0, thrown]);
  } catch (nested) {
    reportException(nested, realm);
  } finally {
    writeRealmEvent(realm, prevEvent);
  }
}

export function dispatchOnKey(
  targetKey: EventTargetKey | (() => EventTargetKey),
  event: unknown,
): boolean {
  return dispatchLocked(event, false, isKeyResolver(targetKey) ? targetKey : () => targetKey);
}

function isKeyResolver(key: unknown): key is () => EventTargetKey {
  return typeof key === "function";
}

export function dispatchTrustedOnKey(targetKey: EventTargetKey, event: unknown): boolean {
  return dispatchLocked(event, true, () => targetKey);
}

/**
 * Dispatches a trusted event to Window or its canonical node wrapper.
 * Invalid node targets throw `TypeError`.
 */
export function dispatchTrustedEvent(target: object | null, event: unknown): boolean {
  return dispatchLocked(event, true, () => {
    if (target === windowProxy) return WINDOW_KEY;
    // Only the canonical wrapper may dispatch a trusted event for a node ID.
    const candidates: unknown[] = target
      ? [Reflect.get(target, "_id"), Reflect.get(target, "_hostId")]
      : [];
    for (const key of candidates) {
      if (typeof key === "number" && targetForKey(key) === target) return key;
    }
    throw new TypeError("Invalid trusted event target");
  });
}

// Every event the shim constructs registers its trust flag, so the flag
// marks a KsEvent.
function assertEvent(event: unknown): asserts event is KsEvent {
  if (!isDispatchObject(event) || !__ks_trustedFlags.has(event)) {
    throw new TypeError("dispatchEvent: argument must be an Event");
  }
}

function snapshotDispatchMetadata(state: EventState): DispatchMetadata {
  // Freeze propagation flags at dispatch start; listeners cannot change a path already in flight.
  return {
    type: state.type,
    bubbles: state.bubbles,
    cancelable: state.cancelable,
    composed: state.composed,
  };
}

export function setPointerDispatchHook(hook: PointerDispatchHook | null): void {
  pointerDispatchHook = hook;
}

let pointerDispatchHook: PointerDispatchHook | null = null;

// Lock before reading page-owned properties: their getters can try to redispatch the event.
// Always restore dispatch state so a thrown getter cannot leave the event locked.
// Dispatch flags: https://dom.spec.whatwg.org/#concept-event-dispatch
function dispatchLocked(
  event: unknown,
  trusted: boolean,
  resolveTargetKey: () => EventTargetKey,
): boolean {
  assertEvent(event);
  const state = eventState(event);
  if (eventsInFlight.has(event)) {
    throw new DOMException("Event is already being dispatched", "InvalidStateError");
  }
  eventsInFlight.add(event);
  let targetKey: EventTargetKey | undefined;
  let effectiveKey: EventTargetKey | undefined;
  let dispatchedType: string | null = null;
  let clearTargets = false;
  let finalTarget: Idl.EventTarget | null = null;
  let finalRelated: Idl.EventTarget | null = null;
  let origRelated: unknown;
  let origRelatedId = -1;
  let relatedCaptured = false;
  let prevGlobalEvent: unknown;
  let prevWindowEvent: unknown;
  try {
    prevGlobalEvent = ksGlobal.event;
  } catch {}
  if (windowObj) {
    try {
      prevWindowEvent = "event" in windowObj ? windowObj.event : undefined;
    } catch {}
  }
  try {
    if (!state.initialized) {
      throw new DOMException("Event is uninitialized", "InvalidStateError");
    }
    targetKey = resolveTargetKey();
    const metadata = snapshotDispatchMetadata(state);
    dispatchedType = metadata.type;
    __ks_setEventTrusted(event, trusted);
    origRelated = Reflect.get(event, "relatedTarget");
    relatedCaptured = true;
    const relatedId: unknown = isDispatchObject(origRelated)
      ? Reflect.get(origRelated, "_id")
      : undefined;
    origRelatedId = typeof relatedId === "number" ? relatedId : -1;
    let key = targetKey;
    if (pointerDispatchHook !== null) {
      const retargeted = pointerDispatchHook.beforeDispatch(
        event,
        metadata.type,
        targetForKey(key),
        trusted,
      );
      if (retargeted !== null) {
        const retargetedId: unknown = Reflect.get(retargeted, "_id");
        if (typeof retargetedId === "number") key = retargetedId;
      }
    }
    effectiveKey = key;
    // DOM §2.9 steps 4-6: when target and relatedTarget retarget to the same node, dispatch
    // never starts, so no listener runs and the event is left cleared and re-initializable.
    if (origRelatedId >= 0 && origRelatedId !== key && retargetId(origRelatedId, key) === key) {
      clearTargets = true;
      return !(metadata.cancelable && isEventDefaultPrevented(event));
    }
    // The path, its retargeting, and the values dispatch leaves behind are all fixed here,
    // before any listener can move nodes. The spec's final steps clear target and
    // relatedTarget when the last path item is still inside a shadow tree.
    // https://dom.spec.whatwg.org/#concept-event-dispatch
    const path = propagationPath(key, metadata.composed, metadata.type, origRelatedId);
    const lastItem = path[path.length - 1];
    const finalTargetKey = lastItem ? lastItem.target : key;
    const finalRelatedKey = lastItem ? lastItem.relatedTarget : null;
    clearTargets = isShadowNodeKey(finalTargetKey) || isShadowNodeKey(finalRelatedKey);
    finalTarget = targetForKey(finalTargetKey);
    finalRelated = finalRelatedKey !== null ? targetForKey(finalRelatedKey) : null;
    const activationHooks = resolveActivationHooks(path, event, metadata);
    activationHooks?.legacyPreActivation?.();
    const result = ksSpan("dom.dispatchEvent", { event_type: safeEventType(metadata.type) }, () =>
      dispatchOnKeyInnerUnsafe(key, event, state, metadata, origRelatedId, path),
    );
    // DOM §2.9 steps 11-12: the dispatch flag, path and targets are cleared before the
    // activation behavior runs, so composedPath() is empty and oninput sees no target.
    resetDispatchFlags(state);
    if (clearTargets) {
      setEventTarget(event, null);
      if (relatedCaptured) setEventRelatedTarget(event, null);
    }
    runActivationHooks(activationHooks, event);
    return result;
  } finally {
    resetDispatchFlags(state);
    if (targetKey !== undefined) {
      try {
        setEventTarget(event, clearTargets ? null : finalTarget);
      } catch {}
    }
    if (relatedCaptured) {
      try {
        if (clearTargets) {
          setEventRelatedTarget(event, null);
        } else if (origRelatedId >= 0) {
          setEventRelatedTarget(event, finalRelated);
        } else {
          // Page code can store anything in relatedTarget; dispatch never checks it.
          setEventRelatedTarget(event, origRelated as Idl.EventTarget | null);
        }
      } catch {}
    }
    syncPointerSubEventTargets(event, clearTargets ? null : finalTarget);
    try {
      ksGlobal.event = prevGlobalEvent;
    } catch {}
    if (windowObj) {
      try {
        windowObj.event = prevWindowEvent;
      } catch {}
    }
    eventsInFlight.delete(event);
    if (pointerDispatchHook !== null && effectiveKey !== undefined && dispatchedType !== null) {
      pointerDispatchHook.afterDispatch(event, dispatchedType, targetForKey(effectiveKey), trusted);
    }
  }
}

// DOM §2.9 step 11: dispatch leaves the event re-initializable and its path unreadable.
function resetDispatchFlags(state: EventState): void {
  state.currentTarget = null;
  state.eventPhase = 0;
  state.stopPropagation = false;
  state.stopImmediatePropagation = false;
  state.dispatched = false;
  state.path = null;
  state.currentRootChain = null;
  state.inPassiveListener = false;
}

// Step 13: a canceled event runs the legacy-canceled-activation behavior instead.
function runActivationHooks(hooks: ActivationHooks | null, event: KsEvent): void {
  if (!hooks) return;
  if (isEventDefaultPrevented(event)) hooks.legacyCanceledActivation?.();
  else hooks.activationBehavior?.(event);
}

// The first node along the path with an activation behavior is the only one that runs, so a
// checkbox inside a label or an anchor cannot activate twice.
function resolveActivationHooks(
  path: readonly PropagationEntry[],
  event: KsEvent,
  metadata: DispatchMetadata,
): ActivationHooks | null {
  const resolver = activationResolver;
  if (!resolver || metadata.type !== "click") return null;
  const pathTargets: Idl.EventTarget[] = [];
  for (const entry of path) {
    const target = targetForKey(entry.key);
    if (target) pathTargets.push(target);
  }
  for (const target of pathTargets) {
    const hooks = resolver(target, event, pathTargets);
    if (hooks) return hooks;
  }
  return null;
}

function dispatchOnKeyInnerUnsafe(
  targetKey: EventTargetKey,
  event: KsEvent,
  state: EventState,
  metadata: DispatchMetadata,
  origRelatedId: number,
  path: PropagationEntry[],
): boolean {
  try {
    const handlerName = "on" + metadata.type;
    const bare = ksGlobalByKey[handlerName];
    if (typeof bare === "function" && windowProxy && windowProxy[handlerName] == null) {
      windowProxy[handlerName] = bare;
    }
  } catch {}
  state.dispatched = true;
  setEventTarget(event, targetForKey(targetKey));
  if (contentAttrHydrator) {
    for (const entry of path) {
      const t = targetForKey(entry.key);
      if (t) {
        try {
          contentAttrHydrator(t, metadata.type);
        } catch {}
      }
    }
  }
  const pathTargets: Array<{ target: Idl.EventTarget; rootChain: ReadonlySet<number> }> = [];
  for (const entry of path) {
    const target = targetForKey(entry.key);
    if (target) pathTargets.push({ target, rootChain: entry.rootChain });
  }
  state.path = pathTargets;

  // Pass 1 (capturing): outermost to target; retargeted hosts and target itself are AT_TARGET.
  for (let i = path.length - 1; i >= 0; i--) {
    if (state.stopPropagation) break;
    const entry = path[i];
    state.eventPhase = entry.target === entry.key ? 2 : 1;
    const list = listenersFor(entry.key, metadata.type, false);
    if (!list || list.length === 0) continue;
    if (!applyRetargeting(event, entry, targetKey, origRelatedId)) continue;
    invokeEntryListeners(entry, list, event, state, true);
  }

  // Pass 2 (bubbling): target to outermost; AT_TARGET entries fire even when bubbles is false.
  for (let i = 0; i < path.length; i++) {
    if (state.stopPropagation) break;
    const entry = path[i];
    const isAtTarget = entry.target === entry.key;
    if (!isAtTarget && !metadata.bubbles) continue;
    state.eventPhase = isAtTarget ? 2 : 3;
    const list = listenersFor(entry.key, metadata.type, false);
    if (!list || list.length === 0) continue;
    if (!applyRetargeting(event, entry, targetKey, origRelatedId)) continue;
    invokeEntryListeners(entry, list, event, state, false);
  }

  return !(metadata.cancelable && isEventDefaultPrevented(event));
}

// `window.event` is only visible to listeners outside the shadow trees in the path, and
// composedPath() reveals the closed roots the current listener can already see.
function invokeEntryListeners(
  entry: PropagationEntry,
  list: ListenerEntry[],
  event: KsEvent,
  state: EventState,
  capture: boolean,
): void {
  state.currentRootChain = entry.rootChain;
  setEventCurrentTarget(event, targetForKey(entry.key));
  invokeListeners(list, event, capture, entry.inShadowTree ? undefined : event);
}

// Any object or function listener can carry a realm tag: a frame's Function proxy tags
// functions, and a plain object listener from a frame is tagged as an object.
function listenerRealmObjectOf(listener: ListenerEntry["listener"]): object | undefined {
  if (listener === null || (typeof listener !== "object" && typeof listener !== "function")) {
    return undefined;
  }
  return listener;
}

function readGlobalEvent(): unknown {
  try {
    return ksGlobal.event;
  } catch {
    return undefined;
  }
}

function writeGlobalEvent(value: unknown): void {
  try {
    ksGlobal.event = value;
  } catch {}
}

function readWindowEvent(): unknown {
  if (!windowObj) return undefined;
  try {
    return "event" in windowObj ? windowObj.event : undefined;
  } catch {
    return undefined;
  }
}

function writeWindowEvent(value: unknown): void {
  if (!windowObj) return;
  try {
    windowObj.event = value;
  } catch {}
}

function readRealmEvent(win: object): unknown {
  try {
    return Reflect.get(win, "event");
  } catch {
    return undefined;
  }
}

function writeRealmEvent(win: object, value: unknown): void {
  try {
    Reflect.set(win, "event", value);
  } catch {}
}

function isRevokedProxyError(err: unknown): boolean {
  return err instanceof TypeError && /revoked/i.test(err.message);
}

// WebIDL prepares to run script in the callback's realm, so a TypeError a revoked Proxy
// raises belongs to that realm rather than the one dispatch happens to run in.
function realmTypeError(realm: object | undefined, message: string): TypeError {
  if (realm) {
    try {
      const ctor: unknown = Reflect.get(realm, "TypeError");
      if (typeof ctor === "function") {
        const constructed: TypeError = Reflect.construct(ctor, [message]);
        return constructed;
      }
    } catch {}
  }
  return new TypeError(message);
}

// A listener without a realm tag still has a prototype whose constructor names its realm,
// which is all a plain object built inside a frame leaves behind.
function prototypeRealmOf(listener: object): object | undefined {
  try {
    const proto: unknown = Object.getPrototypeOf(listener);
    if (!isDispatchObject(proto)) return undefined;
    const ctor: unknown = Reflect.get(proto, "constructor");
    return typeof ctor === "function" ? ctor : undefined;
  } catch {
    return undefined;
  }
}

// The realm a listener's TypeError belongs to: the tag is authoritative, and the prototype
// is only a fallback for an untagged object built inside a frame.
function listenerErrorRealm(
  listener: ListenerEntry["listener"],
  cbWin: object | undefined,
): object | undefined {
  if (cbWin) return cbWin;
  const realmObject = listenerRealmObjectOf(listener);
  return realmObject ? prototypeRealmOf(realmObject) : undefined;
}

function convertRevokedProxyError(
  err: unknown,
  listener: ListenerEntry["listener"],
  cbWin: object | undefined,
  operation: string,
): unknown {
  if (isRevokedProxyError(err)) {
    return realmTypeError(
      listenerErrorRealm(listener, cbWin),
      `Cannot perform '${operation}' on a proxy that has been revoked`,
    );
  }
  return err;
}

function invokeListenerCallback(
  listener: ListenerEntry["listener"],
  event: KsEvent,
  cbWin: object | undefined,
): void {
  if (typeof listener === "function") {
    try {
      Reflect.apply(listener, event.currentTarget, [event]);
    } catch (err) {
      throw convertRevokedProxyError(err, listener, cbWin, "apply");
    }
    return;
  }
  if (listener === null || typeof listener !== "object") return;
  let handleEvent: unknown;
  try {
    handleEvent = Reflect.get(listener, "handleEvent", listener);
  } catch (err) {
    throw convertRevokedProxyError(err, listener, cbWin, "get");
  }
  if (typeof handleEvent !== "function") {
    throw realmTypeError(
      listenerErrorRealm(listener, cbWin),
      "Failed to invoke EventListener: handleEvent is not a function",
    );
  }
  try {
    Reflect.apply(handleEvent, listener, [event]);
  } catch (err) {
    throw convertRevokedProxyError(err, listener, cbWin, "apply");
  }
}

// DOM §2.8 inner invoke: a listener whose realm, or whose target's realm, is no longer fully
// active is skipped, so a removed frame keeps no live listeners.
function isWindowFullyActive(win: object | undefined): boolean {
  if (!win) return true;
  if (realmActiveChecker) return realmActiveChecker(win);
  try {
    const frameEl: unknown = Reflect.get(win, "frameElement");
    if (isDispatchObject(frameEl) && Reflect.get(frameEl, "isConnected") === false) {
      return false;
    }
    const doc: unknown = Reflect.get(win, "document");
    if (isDispatchObject(doc) && Reflect.get(doc, "defaultView") === null) {
      return false;
    }
  } catch {}
  return true;
}

export function invokeListeners(
  list: ListenerEntry[],
  event: KsEvent,
  captureOnly: boolean | null,
  visible: unknown,
): void {
  // Listener changes do not alter this pass, but removed entries are skipped.
  const snapshot = list.slice();
  const state = eventState(event);
  // currentTarget is fixed for the whole pass, so its realm is read once.
  const targetWin = targetRealmOf(event.currentTarget);
  for (const entry of snapshot) {
    if (state.stopImmediatePropagation) return;
    if (captureOnly !== null && captureOnly !== entry.capture) continue;
    if (list.indexOf(entry) < 0) continue;
    if (!entry.internal && !isEventListenerAllowed()) continue;
    // A callback tagged with another realm sees that realm's window.event, and its throw is
    // reported there; the embedder's global event stays untouched.
    const realmObject = listenerRealmObjectOf(entry.listener);
    const cbWin = realmObject ? callbackRealmOf(realmObject) : undefined;
    // DOM §2.8 inner invoke: a detached target realm or callback realm runs no listener.
    if (!isWindowFullyActive(cbWin) || !isWindowFullyActive(targetWin)) {
      continue;
    }
    // Remove once-listeners before page code so reentrant dispatch cannot invoke them again.
    if (entry.once) {
      const idx = list.indexOf(entry);
      if (idx >= 0) {
        entry.detachAbort?.();
        entry.detachAbort = undefined;
        list.splice(idx, 1);
        noteListenerRemoved(event.type);
      }
    }
    let thrown: unknown = null;
    let threw = false;
    const prevPassive = isEventInPassiveListener(event);
    setEventInPassiveListener(event, !!entry.passive);
    let prevRealm: unknown;
    let prevGlobal: unknown;
    let prevWindow: unknown;
    if (cbWin) {
      prevRealm = readRealmEvent(cbWin);
      writeRealmEvent(cbWin, visible);
    } else {
      prevGlobal = readGlobalEvent();
      prevWindow = readWindowEvent();
      writeGlobalEvent(visible);
      writeWindowEvent(visible);
    }
    try {
      try {
        invokeListenerCallback(entry.listener, event, cbWin);
      } catch (err) {
        thrown = err;
        threw = true;
      }
      // The untagged window.event belongs to the embedder, not this event: restore it before
      // reportException so an onerror handler there sees the outer event.
      if (!cbWin) {
        writeGlobalEvent(prevGlobal);
        writeWindowEvent(prevWindow);
      }
      if (threw) {
        reportException(thrown, cbWin);
        try {
          console.error(
            "[kitesurf] event listener for",
            event.type,
            "threw:",
            errorStackOrMessage(thrown),
          );
        } catch {}
      }
    } finally {
      // A tagged callback's realm keeps the event through reporting, so a handler that runs
      // there still sees the event this listener saw.
      if (cbWin) writeRealmEvent(cbWin, prevRealm);
      else {
        writeGlobalEvent(prevGlobal);
        writeWindowEvent(prevWindow);
      }
      setEventInPassiveListener(event, prevPassive);
    }
  }
}

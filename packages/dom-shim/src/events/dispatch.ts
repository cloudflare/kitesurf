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
  ListenerRecord,
  LISTENER_CAPTURE,
  LISTENER_ONCE,
  LISTENER_PASSIVE,
  LISTENER_INTERNAL,
  LISTENER_REMOVED,
  LISTENER_HANDLER,
} from "../state.js";
import type { ListenerCallback, TargetListenerStore } from "../state.js";
import type * as Idl from "../idl/types.generated.js";
import { activationListenerIds, hasParsedHandle, liveWrapper } from "../registries.js";
import { hostIdToDoc } from "../registries.js";
import { isKsOtelArmed, ksSpan, safeEventType } from "../otel.js";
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
} from "./event.js";
import { noteListenerRemoved, noteListenerType } from "../transitions.js";
import { __ks_setEventTrusted, __ks_trustedFlags } from "../trust.js";
import { HTML_NS, MAX_SHADOW_ROOT_HOPS } from "../constants.js";

let contentAttrHydrator: ((target: Idl.EventTarget, type: string) => void) | null = null;
let eventListenerGate: (() => boolean) | null = null;
const eventsInFlight = new WeakSet<object>();
const MAX_EVENT_PATH_HOPS = 1024;

let inErrorReportingMode = false;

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

interface DispatchMetadata {
  type: string;
  bubbles: boolean;
  cancelable: boolean;
  composed: boolean;
}

// A node id, WINDOW_KEY, or a non-node EventTarget itself.
type EventTargetKey = number | string | Idl.EventTarget;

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

// One record directly for a single listener, a flat array up to the threshold, and a per-type Map
// only for heavy targets so common row and card elements avoid Map and array overhead.
const targetListeners = new WeakMap<object, TargetListenerStore>();
// Few listeners pass options.signal, so keeping abort cleanup out-of-band saves a slot per record.
const abortDetachers = new WeakMap<ListenerRecord, () => void>();
const LISTENER_MAP_THRESHOLD = 16;

type ListenerStoreKey = number | string | object;

function isObjectKey(key: unknown): key is Idl.EventTarget {
  return typeof key === "object" && key !== null;
}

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

function hasActivationListener(store: TargetListenerStore): boolean {
  if (store instanceof ListenerRecord) return ACTIVATION_EVENT_TYPES.has(store.type);
  if (Array.isArray(store)) {
    for (let i = 0; i < store.length; i++) {
      if (ACTIVATION_EVENT_TYPES.has(store[i].type)) return true;
    }
    return false;
  }
  for (const type of ACTIVATION_EVENT_TYPES) {
    if ((store.get(type)?.length ?? 0) > 0) return true;
  }
  return false;
}

export function activationListenerNodeIds(): number[] {
  const ids: number[] = [];
  for (const id of activationListenerIds) {
    const wrapper = liveWrapper(id);
    const store = wrapper ? targetListeners.get(wrapper) : undefined;
    if (store && hasActivationListener(store)) ids.push(id);
    else activationListenerIds.delete(id);
  }
  return ids;
}

// Only listeners that a page node takes are counted as they come.
// One that arrives with its node has to be counted then.
export function noteAdoptedListeners(node: object, nodeId: number): void {
  const store = targetListeners.get(node);
  if (store && hasActivationListener(store)) activationListenerIds.add(nodeId);
}

function storeKeyOf(key: ListenerStoreKey, materialize: boolean): object | string | null {
  if (typeof key === "number") return liveWrapper(key) ?? (materialize ? nodeFor(key) : null);
  return key;
}

function readStore(key: ListenerStoreKey): TargetListenerStore | undefined {
  if (typeof key === "number") {
    const wrapper = liveWrapper(key);
    return wrapper ? targetListeners.get(wrapper) : undefined;
  }
  return typeof key === "object" ? targetListeners.get(key) : listenerRegistry.get(key);
}

function writeStore(target: object | string, store: TargetListenerStore): void {
  if (typeof target === "object") targetListeners.set(target, store);
  else listenerRegistry.set(target, store);
}

function deleteStore(target: object | string): void {
  if (typeof target === "object") targetListeners.delete(target);
  else listenerRegistry.delete(target);
}

function storeListener(key: ListenerStoreKey, entry: ListenerRecord): void {
  const target = storeKeyOf(key, true);
  if (target === null) return;
  const existing =
    typeof target === "object" ? targetListeners.get(target) : listenerRegistry.get(target);
  if (existing === undefined) {
    writeStore(target, entry);
    return;
  }
  if (existing instanceof ListenerRecord) {
    writeStore(target, [existing, entry]);
    return;
  }
  if (Array.isArray(existing)) {
    if (existing.length < LISTENER_MAP_THRESHOLD) {
      existing.push(entry);
      return;
    }
    const byType = new Map<string, ListenerRecord[]>();
    for (let i = 0; i < existing.length; i++) {
      const rec = existing[i];
      const bucket = byType.get(rec.type);
      if (bucket) bucket.push(rec);
      else byType.set(rec.type, [rec]);
    }
    const bucket = byType.get(entry.type);
    if (bucket) bucket.push(entry);
    else byType.set(entry.type, [entry]);
    writeStore(target, byType);
    return;
  }
  const bucket = existing.get(entry.type);
  if (bucket) bucket.push(entry);
  else existing.set(entry.type, [entry]);
}

function hasMatchingListener(
  store: TargetListenerStore,
  type: string,
  listener: ListenerCallback,
  captureBit: number,
): boolean {
  const mask = LISTENER_CAPTURE | LISTENER_HANDLER;
  if (store instanceof ListenerRecord) {
    return (
      store.type === type && store.listener === listener && (store.flags & mask) === captureBit
    );
  }
  if (Array.isArray(store)) {
    for (let i = 0; i < store.length; i++) {
      const rec = store[i];
      if (rec.type === type && rec.listener === listener && (rec.flags & mask) === captureBit) {
        return true;
      }
    }
    return false;
  }
  const bucket = store.get(type);
  if (!bucket) return false;
  for (let i = 0; i < bucket.length; i++) {
    const rec = bucket[i];
    if (rec.listener === listener && (rec.flags & mask) === captureBit) return true;
  }
  return false;
}

function detachRecord(record: ListenerRecord): void {
  record.flags |= LISTENER_REMOVED;
  const detach = abortDetachers.get(record);
  if (detach) {
    abortDetachers.delete(record);
    detach();
  }
  noteListenerRemoved(record.type);
}

function removeFromStore(
  target: object | string,
  store: TargetListenerStore,
  type: string,
  matches: (record: ListenerRecord) => boolean,
): boolean {
  if (store instanceof ListenerRecord) {
    if (store.type !== type || !matches(store)) return false;
    deleteStore(target);
    detachRecord(store);
    return true;
  }
  if (Array.isArray(store)) {
    for (let i = 0; i < store.length; i++) {
      const rec = store[i];
      if (rec.type !== type || !matches(rec)) continue;
      store.splice(i, 1);
      if (store.length === 0) deleteStore(target);
      else if (store.length === 1) writeStore(target, store[0]);
      detachRecord(rec);
      return true;
    }
    return false;
  }
  const bucket = store.get(type);
  if (!bucket) return false;
  for (let i = 0; i < bucket.length; i++) {
    const rec = bucket[i];
    if (!matches(rec)) continue;
    bucket.splice(i, 1);
    if (bucket.length === 0) {
      store.delete(type);
      if (store.size === 0) deleteStore(target);
    }
    detachRecord(rec);
    return true;
  }
  return false;
}

function removeExactRecord(key: ListenerStoreKey, targetRecord: ListenerRecord): void {
  const target = storeKeyOf(key, false);
  if (target === null) return;
  const store =
    typeof target === "object" ? targetListeners.get(target) : listenerRegistry.get(target);
  if (!store) return;
  removeFromStore(target, store, targetRecord.type, (rec) => rec === targetRecord);
}

export function getIdlHandler(key: number | object, type: string): Function | null {
  const store = readStore(key);
  if (!store) return null;
  if (store instanceof ListenerRecord) {
    return store.type === type &&
      (store.flags & LISTENER_HANDLER) !== 0 &&
      typeof store.listener === "function"
      ? store.listener
      : null;
  }
  if (Array.isArray(store)) {
    for (let i = 0; i < store.length; i++) {
      const rec = store[i];
      if (
        rec.type === type &&
        (rec.flags & LISTENER_HANDLER) !== 0 &&
        typeof rec.listener === "function"
      ) {
        return rec.listener;
      }
    }
    return null;
  }
  const bucket = store.get(type);
  if (!bucket) return null;
  for (let i = 0; i < bucket.length; i++) {
    const rec = bucket[i];
    if ((rec.flags & LISTENER_HANDLER) !== 0 && typeof rec.listener === "function") {
      return rec.listener;
    }
  }
  return null;
}

// IDL handlers live in the same listener store under LISTENER_HANDLER so setting one adds no
// extra per-element slot object while staying isolated from addEventListener/removeEventListener.
export function setIdlHandler(key: number | object, type: string, handler: Function | null): void {
  const target = storeKeyOf(key, handler !== null);
  if (target !== null) {
    const store =
      typeof target === "object" ? targetListeners.get(target) : listenerRegistry.get(target);
    if (store) {
      removeFromStore(target, store, type, (rec) => (rec.flags & LISTENER_HANDLER) !== 0);
    }
  }
  if (handler === null) return;
  let flags = LISTENER_HANDLER;
  if (defaultPassiveFor(key, type)) flags |= LISTENER_PASSIVE;
  storeListener(key, new ListenerRecord(type, handler, flags));
  if (typeof key === "number" && ACTIVATION_EVENT_TYPES.has(type)) activationListenerIds.add(key);
  noteListenerType(type);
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
  let capture = false;
  let once = false;
  let passive = false;
  let hasPassive = false;
  let signal: AbortSignal | undefined;
  if (options !== undefined && options !== null) {
    if (typeof options === "object" || typeof options === "function") {
      capture = !!Reflect.get(options, "capture");
      once = !!Reflect.get(options, "once");
      const rawPassive: unknown = Reflect.get(options, "passive");
      passive = !!rawPassive;
      if (typeof options === "object") {
        hasPassive = rawPassive !== undefined;
        signal = extractListenerSignal(options);
      }
    } else {
      capture = !!options;
    }
  }
  if (listener == null) return;
  if (typeof listener !== "function" && typeof listener !== "object") return;
  if (signal?.aborted) return;
  if (!hasPassive) passive = defaultPassiveFor(key, type);
  const captureBit = capture ? LISTENER_CAPTURE : 0;
  const existing = readStore(key);
  if (existing && hasMatchingListener(existing, type, listener, captureBit)) return;
  const flags =
    captureBit |
    (once ? LISTENER_ONCE : 0) |
    (passive ? LISTENER_PASSIVE : 0) |
    (internal ? LISTENER_INTERNAL : 0);
  const entry = new ListenerRecord(type, listener, flags);
  if (signal) {
    const onAbort = (): void => removeListener(key, type, listener, capture);
    signal.addEventListener("abort", onAbort, { once: true });
    abortDetachers.set(entry, () => signal.removeEventListener("abort", onAbort));
  }
  storeListener(key, entry);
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

export function defaultPassiveFor(key: ListenerStoreKey, type: string): boolean {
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
  const target = storeKeyOf(key, false);
  if (target === null) return;
  const store =
    typeof target === "object" ? targetListeners.get(target) : listenerRegistry.get(target);
  if (!store) return;
  const captureBit = capture ? LISTENER_CAPTURE : 0;
  const mask = LISTENER_CAPTURE | LISTENER_HANDLER;
  removeFromStore(
    target,
    store,
    type,
    (rec) => rec.listener === listener && (rec.flags & mask) === captureBit,
  );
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

// A parsed document has no shadow trees to retarget for, and no window at the end of the path.
// Its nodes are their own keys.
function parsedPath(target: Idl.EventTarget, origRelatedId: number): PropagationEntry[] {
  const path: PropagationEntry[] = [];
  let node: unknown = target;
  while (isObjectKey(node) && path.length < MAX_EVENT_PATH_HOPS) {
    path.push({ ...nonNodeEntry(node, origRelatedId), target });
    node = Reflect.get(node, "parentNode");
  }
  return path;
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
  if (isObjectKey(targetKey)) {
    if (hasParsedHandle(targetKey)) return parsedPath(targetKey, origRelatedId);
    return [nonNodeEntry(targetKey, origRelatedId)];
  }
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
  setEventTarget(event, targetForKey(entry.target));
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
  if (inErrorReportingMode) return;
  inErrorReportingMode = true;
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
    const windowValue: unknown = targetWindow ?? ksGlobal.window ?? globalThis;
    const win = isDispatchObject(windowValue) ? windowValue : globalThis;
    if (win !== ksGlobal.window) {
      // A frame facade's dispatchEvent is a no-op stub, so invoke its onerror directly and
      // expose the error event on the realm that owns the handler.
      const frameHandler: unknown = Reflect.get(win, "onerror", win);
      if (typeof frameHandler === "function") {
        const realm = callbackRealmOf(frameHandler) ?? win;
        const prevEvent = readRealmEvent(realm);
        writeRealmEvent(realm, event);
        try {
          Reflect.apply(frameHandler, win, [message, "", 0, 0, thrown]);
        } catch {
        } finally {
          writeRealmEvent(realm, prevEvent);
        }
      }
      return;
    }
    const dispatchEvent: unknown = Reflect.get(win, "dispatchEvent", win);
    let dispatchedOnWin = false;
    if (typeof dispatchEvent === "function") {
      dispatchedOnWin = true;
      try {
        Reflect.apply(dispatchEvent, win, [event]);
      } catch {}
    }
    // Window's `onerror` handler is already invoked via `win.dispatchEvent(event)`
    // as an OnErrorEventHandler; only invoke `ksGlobal.onerror` as a fallback when
    // `win.dispatchEvent` was unavailable or a distinct global handler was set.
    const winHandler: unknown = Reflect.get(win, "onerror", win) || null;
    const globalHandler: unknown = ksGlobal.onerror || null;
    const handler = dispatchedOnWin
      ? typeof globalHandler === "function" && globalHandler !== winHandler
        ? globalHandler
        : null
      : typeof winHandler === "function"
        ? winHandler
        : typeof globalHandler === "function"
          ? globalHandler
          : null;
    if (handler) {
      try {
        Reflect.apply(handler, win, [message, "", 0, 0, thrown]);
      } catch {}
    }
  } catch {
  } finally {
    inErrorReportingMode = false;
  }
}

export function dispatchOnKey(
  targetKey: EventTargetKey | (() => EventTargetKey),
  event: unknown,
): boolean {
  return dispatchLocked(event, false, targetKey);
}

export function dispatchTrustedOnKey(targetKey: EventTargetKey, event: unknown): boolean {
  return dispatchLocked(event, true, targetKey);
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

// Lock before reading page-owned properties: their getters can try to redispatch the event.
// Always restore dispatch state so a thrown getter cannot leave the event locked.
// Dispatch flags: https://dom.spec.whatwg.org/#concept-event-dispatch
function dispatchLocked(
  event: unknown,
  trusted: boolean,
  resolveTargetKey: EventTargetKey | (() => EventTargetKey),
): boolean {
  assertEvent(event);
  const state = eventState(event);
  if (eventsInFlight.has(event)) {
    throw new DOMException("Event is already being dispatched", "InvalidStateError");
  }
  eventsInFlight.add(event);
  let targetKey: EventTargetKey | undefined;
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
    targetKey = typeof resolveTargetKey === "function" ? resolveTargetKey() : resolveTargetKey;
    const metadata = snapshotDispatchMetadata(state);
    __ks_setEventTrusted(event, trusted);
    origRelated = Reflect.get(event, "relatedTarget");
    relatedCaptured = true;
    const relatedId: unknown =
      isDispatchObject(origRelated) && !hasParsedHandle(origRelated)
        ? Reflect.get(origRelated, "_id")
        : undefined;
    origRelatedId = typeof relatedId === "number" ? relatedId : -1;
    // The path, its retargeting, and the values dispatch leaves behind are all fixed here,
    // before any listener can move nodes. The spec's final steps clear target and
    // relatedTarget when the last path item is still inside a shadow tree.
    // https://dom.spec.whatwg.org/#concept-event-dispatch
    const key = targetKey;
    const path = propagationPath(key, metadata.composed, metadata.type, origRelatedId);
    const lastItem = path[path.length - 1];
    const finalTargetKey = lastItem ? lastItem.target : key;
    const finalRelatedKey = lastItem ? lastItem.relatedTarget : null;
    clearTargets = isShadowNodeKey(finalTargetKey) || isShadowNodeKey(finalRelatedKey);
    finalTarget = targetForKey(finalTargetKey);
    finalRelated = finalRelatedKey !== null ? targetForKey(finalRelatedKey) : null;
    if (!isKsOtelArmed()) {
      return dispatchOnKeyInnerUnsafe(key, event, state, metadata, origRelatedId, path);
    }
    return ksSpan("dom.dispatchEvent", { event_type: safeEventType(metadata.type) }, () =>
      dispatchOnKeyInnerUnsafe(key, event, state, metadata, origRelatedId, path),
    );
  } finally {
    state.currentTarget = null;
    state.eventPhase = 0;
    state.stopPropagation = false;
    state.stopImmediatePropagation = false;
    // DOM §2.9 step 11: dispatch leaves the event re-initializable.
    state.dispatched = false;
    state.path = null;
    state.currentRootChain = null;
    state.inPassiveListener = false;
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
    try {
      ksGlobal.event = prevGlobalEvent;
    } catch {}
    if (windowObj) {
      try {
        windowObj.event = prevWindowEvent;
      } catch {}
    }
    eventsInFlight.delete(event);
  }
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
  // A parsed document has no browsing context, so its handler attributes never run. The nodes of a
  // path are all of one document.
  const isParsed = isObjectKey(targetKey) && hasParsedHandle(targetKey);
  if (contentAttrHydrator && !isParsed) {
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
    const store = readStore(entry.key);
    if (!store) continue;
    const matched = matchListenersForPhase(store, metadata.type, true);
    if (!matched) continue;
    if (!applyRetargeting(event, entry, targetKey, origRelatedId)) continue;
    invokeEntryListeners(entry, matched, event, state);
  }

  // Pass 2 (bubbling): target to outermost; AT_TARGET entries fire even when bubbles is false.
  for (let i = 0; i < path.length; i++) {
    if (state.stopPropagation) break;
    const entry = path[i];
    const isAtTarget = entry.target === entry.key;
    if (!isAtTarget && !metadata.bubbles) continue;
    state.eventPhase = isAtTarget ? 2 : 3;
    const store = readStore(entry.key);
    if (!store) continue;
    const matched = matchListenersForPhase(store, metadata.type, false);
    if (!matched) continue;
    if (!applyRetargeting(event, entry, targetKey, origRelatedId)) continue;
    invokeEntryListeners(entry, matched, event, state);
  }

  return !(metadata.cancelable && isEventDefaultPrevented(event));
}

function matchListenersForPhase(
  store: TargetListenerStore,
  type: string,
  capture: boolean,
): ListenerRecord | ListenerRecord[] | null {
  const captureBit = capture ? LISTENER_CAPTURE : 0;
  if (store instanceof ListenerRecord) {
    return store.type === type && (store.flags & LISTENER_CAPTURE) === captureBit ? store : null;
  }
  let first: ListenerRecord | null = null;
  let matches: ListenerRecord[] | null = null;
  if (Array.isArray(store)) {
    for (let i = 0; i < store.length; i++) {
      const rec = store[i];
      if (rec.type !== type || (rec.flags & LISTENER_CAPTURE) !== captureBit) continue;
      if (first === null) first = rec;
      else if (matches === null) matches = [first, rec];
      else matches.push(rec);
    }
  } else {
    const bucket = store.get(type);
    if (!bucket) return null;
    for (let i = 0; i < bucket.length; i++) {
      const rec = bucket[i];
      if ((rec.flags & LISTENER_CAPTURE) !== captureBit) continue;
      if (first === null) first = rec;
      else if (matches === null) matches = [first, rec];
      else matches.push(rec);
    }
  }
  return matches ?? first;
}

// `window.event` is only visible to listeners outside the shadow trees in the path, and
// composedPath() reveals the closed roots the current listener can already see.
function invokeEntryListeners(
  entry: PropagationEntry,
  matched: ListenerRecord | ListenerRecord[],
  event: KsEvent,
  state: EventState,
): void {
  state.currentRootChain = entry.rootChain;
  setEventCurrentTarget(event, targetForKey(entry.key));
  const visible = entry.inShadowTree ? undefined : event;
  if (matched instanceof ListenerRecord) {
    invokeRecord(entry.key, matched, event, state, visible);
    return;
  }
  for (let i = 0; i < matched.length; i++) {
    if (state.stopImmediatePropagation) return;
    invokeRecord(entry.key, matched[i], event, state, visible);
  }
}

function listenerCallbackOf(listener: ListenerCallback): unknown {
  return typeof listener === "function" ? listener : undefined;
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

function invokeListenerCallback(listener: ListenerCallback, event: KsEvent): void {
  if (typeof listener === "function") {
    listener.call(event.currentTarget, event);
    return;
  }
  if (!listener) return;
  const handleEvent = listener.handleEvent;
  if (typeof handleEvent === "function") handleEvent.call(listener, event);
  else if (handleEvent !== undefined) {
    throw new TypeError("Failed to invoke EventListener: handleEvent is not a function");
  }
}

function invokeRecord(
  key: ListenerStoreKey,
  entry: ListenerRecord,
  event: KsEvent,
  state: EventState,
  visible: unknown,
): void {
  if (state.stopImmediatePropagation) return;
  if ((entry.flags & LISTENER_REMOVED) !== 0) return;
  if ((entry.flags & LISTENER_INTERNAL) === 0 && !isEventListenerAllowed()) return;
  // Remove once-listeners before page code so reentrant dispatch cannot invoke them again.
  if ((entry.flags & LISTENER_ONCE) !== 0) removeExactRecord(key, entry);
  let thrown: unknown = null;
  let threw = false;
  const prevPassive = isEventInPassiveListener(event);
  setEventInPassiveListener(event, (entry.flags & LISTENER_PASSIVE) !== 0);
  // A callback tagged with another realm sees that realm's window.event, and its throw is
  // reported there; the embedder's global event stays untouched.
  const cbWin = callbackRealmOf(listenerCallbackOf(entry.listener));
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
      invokeListenerCallback(entry.listener, event);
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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs IDL event-handler properties and connects content attributes to listeners.

import { documentImpl as document, ksGlobal, ksGlobalByKey, windowProxy } from "../state.js";
import { ELEMENT_NODE } from "../constants.js";
import {
  ALL_EVENT_HANDLERS,
  WINDOW_EVENT_HANDLERS,
  LEGACY_LENIENT_THIS,
} from "../event-handler-names.js";
import type { EventHandlerName } from "../event-handler-names.js";
import { hasParsedHandle } from "../registries.js";
import { BRAND_WRAPPED } from "../webidl.js";
import { KEYED_BY_OBJECT } from "../node-base.js";
import { getIdlHandler, setContentAttrHydrator, setIdlHandler } from "../events/dispatch.js";

const idlEventHandlerNames = ALL_EVENT_HANDLERS;

type HandlerKeyTarget = {
  _id?: number;
  _hostId?: number;
  readonly [KEYED_BY_OBJECT]?: true;
};

type HandlerReceiver = HandlerKeyTarget & {
  nodeType: number;
  tagName?: unknown;
};

type ContentAttrTarget = HandlerKeyTarget & {
  _id: number;
  getAttribute(name: string): unknown;
  tagName?: unknown;
};

type AttributeHandlerElement = HandlerKeyTarget & {
  tagName?: unknown;
  getAttribute(name: string): string | null;
};

function handlerTargetKey(target: HandlerKeyTarget): number | object {
  if (typeof target._id === "number" && !target[KEYED_BY_OBJECT]) return target._id;
  if (typeof target._hostId === "number") return target._hostId;
  return target;
}

// Track explicit null assignments apart from hydratedAttrHandlers so policy resets cannot
// resurrect a content attribute that page script cleared.
const clearedHandlers = new WeakMap<object, string | Set<string>>();

function markHandlerCleared(target: object, eventType: string): void {
  const prev = clearedHandlers.get(target);
  if (prev === undefined) {
    clearedHandlers.set(target, eventType);
  } else if (typeof prev === "string") {
    if (prev !== eventType) clearedHandlers.set(target, new Set([prev, eventType]));
  } else {
    prev.add(eventType);
  }
}

function isHandlerCleared(target: object, eventType: string): boolean {
  const prev = clearedHandlers.get(target);
  return prev === eventType || (prev instanceof Set && prev.has(eventType));
}

const idlEventHandlerNameSet: ReadonlySet<string> = new Set(idlEventHandlerNames);

const windowForwardedEventNames = new Set([
  ...WINDOW_EVENT_HANDLERS,
  "onblur",
  "onerror",
  "onfocus",
  "onload",
  "onresize",
  "onscroll",
]);
let hydratedAttrHandlers = new WeakMap<object, Set<string>>();

/** Clears memoized content-attribute hydration after a script-policy toggle. */
export function resetInlineHandlerHydration(): void {
  hydratedAttrHandlers = new WeakMap<object, Set<string>>();
}

function isObjectLike(value: unknown): value is object {
  return value !== null && (typeof value === "object" || typeof value === "function");
}

function isContentAttrTarget(value: unknown): value is ContentAttrTarget {
  return (
    isObjectLike(value) &&
    Reflect.get(value, "nodeType") === ELEMENT_NODE &&
    typeof Reflect.get(value, "_id") === "number" &&
    typeof Reflect.get(value, "getAttribute") === "function"
  );
}

function markHandlerExplicitlySet(target: object, eventType: string) {
  try {
    let done = hydratedAttrHandlers.get(target);
    if (!done) {
      done = new Set();
      hydratedAttrHandlers.set(target, done);
    }
    done.add(eventType);
  } catch {}
}

setContentAttrHydrator((rawTarget: unknown, type: string) => {
  const propName = "on" + type;
  if (!idlEventHandlerNameSet.has(propName)) return;
  let target = rawTarget;
  if (rawTarget === windowProxy) {
    if (!windowForwardedEventNames.has(propName)) return;
    if (!document || !document.body) return;
    target = document.body;
  } else if (
    isObjectLike(target) &&
    Reflect.get(target, "nodeType") !== ELEMENT_NODE &&
    windowForwardedEventNames.has(propName)
  ) {
    try {
      if (Reflect.get(target, "window") === target && document && document.body) {
        target = document.body;
      }
    } catch {}
  }
  if (!isContentAttrTarget(target)) return;
  if (getIdlHandler(handlerTargetKey(target), type) !== null || isHandlerCleared(target, type)) {
    return;
  }
  let done = hydratedAttrHandlers.get(target);
  if (done && done.has(type)) return;
  if (!done) {
    done = new Set();
    hydratedAttrHandlers.set(target, done);
  }
  done.add(type);
  let val: unknown = null;
  try {
    val = target.getAttribute(propName);
  } catch {}
  if (typeof val === "string" && val) {
    try {
      installAttrEventHandler(target, propName, val);
    } catch {}
  }
});

// page-script owns the document's CSP; null admits every handler.
let inlineHandlerGate: ((name: string) => boolean) | null = null;

/** Installs the check an inline on* attribute must pass before it compiles. */
export function setInlineHandlerGate(gate: ((name: string) => boolean) | null): void {
  inlineHandlerGate = gate;
}

/**
 * Compiles the handler that an element's attribute names, unless a script set the property: also
 * after `el.onload = null` the attribute is still there, and must not come back.
 */
function installHandlerOfAttribute(element: AttributeHandlerElement, type: string): void {
  if (getIdlHandler(handlerTargetKey(element), type) !== null || isHandlerCleared(element, type)) {
    return;
  }
  const source = element.getAttribute("on" + type);
  if (source) installAttrEventHandler(element, "on" + type, source);
}

function installAttrEventHandler(
  element: { tagName?: unknown },
  name: string,
  source: string,
): void {
  if (inlineHandlerGate && !inlineHandlerGate(name)) return;
  let tag = "";
  try {
    tag = String(element.tagName || "").toLowerCase();
  } catch {}
  const forwardsToWindow =
    (tag === "body" || tag === "frameset") && windowForwardedEventNames.has(name);
  let fn;
  try {
    const Ctor = Function;
    const wrapped =
      "with(typeof window!=='undefined'?window:globalThis){" +
      "with(typeof document!=='undefined'?document:{}){" +
      "with(this){" +
      source +
      "}}}";
    fn = new Ctor("event", wrapped);
  } catch {
    return;
  }
  try {
    Reflect.set(element, name, fn);
  } catch {}
  if (forwardsToWindow) {
    forwardHandlerToWindow(name, fn);
  }
}

function forwardHandlerToWindow(name: string, fn: unknown) {
  try {
    ksGlobalByKey[name] = fn;
  } catch {}
  try {
    const win = ksGlobal.window;
    if (typeof win === "object" && win !== null && win !== globalThis) {
      Reflect.set(win, name, fn);
    }
  } catch {}
}

const handlerHasOwn = Object.prototype.hasOwnProperty;
function handlerReceiverOk(v: unknown): v is HandlerReceiver {
  return (
    v !== null &&
    typeof v === "object" &&
    !handlerHasOwn.call(v, "constructor") &&
    typeof Reflect.get(v, "nodeType") === "number"
  );
}

function nameHandlerAccessor<F extends Function>(fn: F, name: string): F {
  Object.defineProperty(fn, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Reflect.set(fn, BRAND_WRAPPED, true);
  return fn;
}

function isWindowForwardedReceiver(el: { tagName?: unknown }, propName: string) {
  if (!windowForwardedEventNames.has(propName)) return false;
  let tag = "";
  try {
    tag = String(el.tagName || "").toLowerCase();
  } catch {}
  // The body of a parsed document has no window to forward to.
  // Its handler would otherwise become one of the page's.
  return (tag === "body" || tag === "frameset") && !hasParsedHandle(el);
}

function windowHandlerValue(propName: string): unknown {
  const win: unknown = Reflect.get(globalThis, "window");
  if (win && (typeof win === "object" || typeof win === "function")) {
    return Reflect.get(win, propName) ?? null;
  }
  return null;
}

function installIdlHandlersOn(
  proto: object,
  names: readonly EventHandlerName[] = idlEventHandlerNames,
): void {
  const descs: PropertyDescriptorMap = Object.create(null);
  for (const propName of names) {
    const eventType = propName.slice(2);
    const lenient = LEGACY_LENIENT_THIS.has(propName);
    const getter = nameHandlerAccessor(function (this: unknown) {
      if (!handlerReceiverOk(this)) {
        if (lenient) return undefined;
        throw new TypeError("Illegal invocation");
      }
      if (isWindowForwardedReceiver(this, propName)) {
        return windowHandlerValue(propName);
      }
      return getIdlHandler(handlerTargetKey(this), eventType);
    }, "get " + propName);
    const setter = nameHandlerAccessor(function (this: unknown, value: unknown) {
      if (!handlerReceiverOk(this)) {
        if (lenient) return;
        throw new TypeError("Illegal invocation");
      }
      if (isWindowForwardedReceiver(this, propName)) {
        markHandlerExplicitlySet(this, eventType);
        forwardHandlerToWindow(propName, value);
        return;
      }
      const fn = typeof value === "function" ? value : null;
      if (fn === null) markHandlerCleared(this, eventType);
      setIdlHandler(handlerTargetKey(this), eventType, fn);
    }, "set " + propName);
    descs[propName] = {
      configurable: true,
      enumerable: true,
      get: getter,
      set: setter,
    };
  }
  Object.defineProperties(proto, descs);
}

export {
  idlEventHandlerNameSet,
  installAttrEventHandler,
  installHandlerOfAttribute,
  installIdlHandlersOn,
};

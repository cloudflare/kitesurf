// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reparents AbortSignal.prototype to the shim EventTarget and bridges its native listener store.
// Native signals keep workerd's listener store; every other receiver uses the shim's method. The
// wrapper stays on the shared EventTarget prototype, never on AbortSignal.prototype.

type EventTargetCtor = { new (): object; readonly prototype: object };

interface NativeTargetMethods {
  addEventListener: unknown;
  removeEventListener: unknown;
  dispatchEvent: unknown;
}

// Each bridged method with the IDL length its wrapper reports.
const BRIDGED_METHODS = [
  ["addEventListener", 2],
  ["removeEventListener", 2],
  ["dispatchEvent", 1],
] as const;
const objectIsPrototypeOf = Object.prototype.isPrototypeOf;
const wrappedAnyFunctions = new WeakSet<Function>();
const bridgedPrototypes = new WeakSet<object>();

function bridgeEventTargetMethods(
  EventTargetCtor: EventTargetCtor,
  abortSignalProto: object,
  nativeMethods: NativeTargetMethods,
): void {
  const targetProto = EventTargetCtor.prototype;
  if (bridgedPrototypes.has(targetProto)) return;
  for (const [method, length] of BRIDGED_METHODS) {
    const nativeMethod = nativeMethods[method];
    const descriptor = Object.getOwnPropertyDescriptor(targetProto, method);
    if (
      typeof nativeMethod !== "function" ||
      descriptor === undefined ||
      !descriptor.configurable ||
      typeof descriptor.value !== "function"
    ) {
      continue;
    }
    const previous = descriptor.value;
    const bridged = function (this: unknown): unknown {
      if (this !== null && this !== undefined && objectIsPrototypeOf.call(abortSignalProto, this)) {
        return Reflect.apply(nativeMethod, this, arguments);
      }
      return Reflect.apply(previous, this, arguments);
    };
    Object.defineProperty(bridged, "name", {
      value: previous.name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(bridged, "length", {
      value: length,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(targetProto, method, { ...descriptor, value: bridged });
    bridgedPrototypes.add(targetProto);
  }
}

function patchAbortSignalStatics(abortSignalCtor: object, abortSignalProto: object): void {
  const realAny = Reflect.get(abortSignalCtor, "any");
  if (typeof realAny === "function" && !wrappedAnyFunctions.has(realAny)) {
    // The IDL takes one argument, so the wrapper's length is 1 and a bare call is a TypeError.
    const anyFunction = function any(_signals: Iterable<AbortSignal>): AbortSignal {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'any' on 'AbortSignal': 1 argument required, but only 0 present.",
        );
      }
      return Reflect.apply(realAny, abortSignalCtor, arguments);
    };
    wrappedAnyFunctions.add(anyFunction);
    Object.defineProperty(abortSignalCtor, "any", {
      value: anyFunction,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
  // defer-shim.ts may already have replaced timeout; keep that wrapper and only fix its shape.
  for (const [name, length] of [
    ["abort", 0],
    ["timeout", 1],
  ] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(abortSignalCtor, name);
    const value = descriptor?.value;
    if (descriptor === undefined || typeof value !== "function") continue;
    if (!descriptor.enumerable) {
      Object.defineProperty(abortSignalCtor, name, { ...descriptor, enumerable: true });
    }
    if (value.length !== length) {
      Object.defineProperty(value, "length", {
        value: length,
        writable: false,
        enumerable: false,
        configurable: true,
      });
    }
  }
  Object.defineProperty(abortSignalProto, Symbol.toStringTag, {
    value: "AbortSignal",
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

export function patchAbortSignalInterface(
  targetGlobal: object,
  EventTargetCtor: EventTargetCtor,
): void {
  const abortSignalCtor = Reflect.get(targetGlobal, "AbortSignal");
  if (typeof abortSignalCtor !== "function") return;
  const abortSignalProto: unknown = Reflect.get(abortSignalCtor, "prototype");
  if (typeof abortSignalProto !== "object" || abortSignalProto === null) return;
  const originalProto: unknown = Object.getPrototypeOf(abortSignalProto);
  const nativeMethods: NativeTargetMethods = {
    addEventListener:
      originalProto && typeof originalProto === "object"
        ? Reflect.get(originalProto, "addEventListener")
        : undefined,
    removeEventListener:
      originalProto && typeof originalProto === "object"
        ? Reflect.get(originalProto, "removeEventListener")
        : undefined,
    dispatchEvent:
      originalProto && typeof originalProto === "object"
        ? Reflect.get(originalProto, "dispatchEvent")
        : undefined,
  };
  Object.setPrototypeOf(abortSignalCtor, EventTargetCtor);
  Object.setPrototypeOf(abortSignalProto, EventTargetCtor.prototype);
  bridgeEventTargetMethods(EventTargetCtor, abortSignalProto, nativeMethods);
  patchAbortSignalStatics(abortSignalCtor, abortSignalProto);
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the WebIDL shape of AbortController, AbortSignal and SharedWorker over the realm's
// natives. Reparenting AbortSignal.prototype to the shim EventTarget drops workerd's own listener
// store, so the bridge forwards native signals to the methods captured before the reparent.

// The realm's global object. PageScript's ShimGlobal and `typeof globalThis` are interfaces, which
// have no implicit index signature, so neither is assignable to `Record<PropertyKey, unknown>`.
// Every installer only reads and defines properties, so any object serves.
export type RealmGlobal = object;

// What `class ... extends` and the prototype walk need. `typeof EventTarget` in
// @cloudflare/workers-types is generic, and its construct signature rejects KsEventTarget.
export type RealmEventTargetConstructor = {
  new (): object;
  readonly prototype: object;
};

type AbortControllerConstructor = {
  new (): AbortController;
};

// The interface object's own members: its prototype and, read reflectively, its statics.
type RealmInterfaceObject = {
  readonly prototype: object;
};

type BridgedMethod = "addEventListener" | "removeEventListener" | "dispatchEvent";

interface NativeTargetMethods {
  readonly addEventListener: unknown;
  readonly removeEventListener: unknown;
  readonly dispatchEvent: unknown;
}

type LazyListener = [
  string,
  EventListenerOrEventListenerObject,
  EventTargetAddEventListenerOptions | boolean | undefined,
];

interface LazyControllerState {
  real: AbortController | null;
  aborted: boolean;
  reason: unknown;
  listeners: LazyListener[];
  fakeSignal: LazyAbortSignal | null;
}

// The stand-in signal a realm gets when workerd refuses a native controller in global scope.
interface LazyAbortSignal {
  readonly aborted: boolean;
  readonly reason: unknown;
  onabort: EventListener | null;
  throwIfAborted(): void;
  addEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: EventTargetAddEventListenerOptions | boolean,
  ): void;
  removeEventListener(
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: EventTargetEventListenerOptions | boolean,
  ): void;
  dispatchEvent(event: Event): boolean;
}

const BRIDGED_METHODS: readonly BridgedMethod[] = [
  "addEventListener",
  "removeEventListener",
  "dispatchEvent",
];

const BRIDGED_METHOD_LENGTHS: Readonly<Record<BridgedMethod, number>> = {
  addEventListener: 2,
  removeEventListener: 2,
  dispatchEvent: 1,
};

// Marks an installed class so a realm that already carries it is not wrapped again.
const LAZY_MARKER = Symbol.for("ks.lazyAbortController");
const objectIsPrototypeOf = Object.prototype.isPrototypeOf;

// One install per realm object and per wrapper: a second pass would wrap the wrapper.
const lazyInstalledRealms = new WeakSet<object>();
const sharedWorkerInstalledRealms = new WeakSet<object>();
const wrappedAnyFunctions = new WeakSet<Function>();
const bridgedEventTargetPrototypes = new WeakSet<object>();

// Keyed by AbortSignal.prototype so a later call with another EventTarget still knows the native
// methods captured before the first reparent.
const nativeTargetMethods = new WeakMap<object, NativeTargetMethods>();
const controllerState = new WeakMap<object, LazyControllerState>();

function realmProperty(targetGlobal: RealmGlobal, key: string): unknown {
  return Reflect.get(targetGlobal, key);
}

function isAbortControllerConstructor(value: unknown): value is AbortControllerConstructor {
  return typeof value === "function";
}

function isInterfaceObject(value: unknown): value is RealmInterfaceObject {
  return typeof value === "function" && typeof Reflect.get(value, "prototype") === "object";
}

function isDOMExceptionConstructor(value: unknown): value is typeof DOMException {
  return typeof value === "function";
}

function domExceptionConstructor(targetGlobal: RealmGlobal): typeof DOMException {
  const candidate = realmProperty(targetGlobal, "DOMException");
  return isDOMExceptionConstructor(candidate) ? candidate : DOMException;
}

function makeAbortError(targetGlobal: RealmGlobal): DOMException {
  return new (domExceptionConstructor(targetGlobal))("The operation was aborted.", "AbortError");
}

// The native controller is built on first use: constructing one in module scope is refused.
function ensureReal(
  state: LazyControllerState,
  Controller: AbortControllerConstructor,
): AbortController | null {
  if (state.real !== null) return state.real;
  let controller: AbortController;
  try {
    controller = new Controller();
  } catch {
    return null;
  }
  for (const [type, listener, options] of state.listeners) {
    try {
      controller.signal.addEventListener(type, listener, options);
    } catch {}
  }
  state.listeners.length = 0;
  if (state.aborted) {
    try {
      controller.abort(state.reason);
    } catch {}
  }
  state.real = controller;
  return controller;
}

function invokeListener(listener: EventListenerOrEventListenerObject, target: unknown): void {
  const event = { type: "abort", target };
  try {
    if (typeof listener === "function") Reflect.apply(listener, target, [event]);
    else Reflect.apply(listener.handleEvent, listener, [event]);
  } catch {}
}

function fakeSignalFor(state: LazyControllerState, targetGlobal: RealmGlobal): LazyAbortSignal {
  if (state.fakeSignal !== null) return state.fakeSignal;
  const signal: LazyAbortSignal = {
    get aborted(): boolean {
      return state.aborted;
    },
    get reason(): unknown {
      return state.reason;
    },
    onabort: null,
    throwIfAborted(): void {
      if (!state.aborted) return;
      throw state.reason === undefined ? makeAbortError(targetGlobal) : state.reason;
    },
    addEventListener(
      type: string,
      listener: EventListenerOrEventListenerObject | null,
      options?: EventTargetAddEventListenerOptions | boolean,
    ): void {
      if (listener === null) return;
      state.listeners.push([type, listener, options]);
      if (state.real === null) return;
      try {
        state.real.signal.addEventListener(type, listener, options);
      } catch {}
    },
    removeEventListener(type: string, listener: EventListenerOrEventListenerObject | null): void {
      state.listeners = state.listeners.filter(
        ([eventType, registered]) => eventType !== type || registered !== listener,
      );
    },
    dispatchEvent(): boolean {
      return false;
    },
  };
  state.fakeSignal = signal;
  return signal;
}

function fireAbort(state: LazyControllerState): void {
  const signal = state.fakeSignal;
  for (const [type, listener] of state.listeners) {
    if (type === "abort") invokeListener(listener, signal);
  }
  if (signal === null || typeof signal.onabort !== "function") return;
  try {
    Reflect.apply(signal.onabort, signal, [{ type: "abort", target: signal }]);
  } catch {}
}

export function installLazyAbortController(targetGlobal: RealmGlobal = globalThis): void {
  if (lazyInstalledRealms.has(targetGlobal)) return;
  const candidate = realmProperty(targetGlobal, "AbortController");
  if (!isAbortControllerConstructor(candidate)) return;
  // Annotated so the class methods below keep the narrowed constructor type.
  const Controller: AbortControllerConstructor = candidate;
  if (Reflect.get(Controller, LAZY_MARKER) === true) {
    lazyInstalledRealms.add(targetGlobal);
    return;
  }

  class LazyAbortController {
    constructor() {
      controllerState.set(this, {
        real: null,
        aborted: false,
        reason: undefined,
        listeners: [],
        fakeSignal: null,
      });
    }

    get signal(): AbortSignal | LazyAbortSignal {
      const state = controllerState.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      const real = ensureReal(state, Controller);
      if (real !== null) return real.signal;
      return fakeSignalFor(state, targetGlobal);
    }

    abort(reason: unknown = undefined): void {
      const state = controllerState.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      const real = ensureReal(state, Controller);
      if (real !== null) {
        // Forward the call as received: abort(null) keeps a null reason.
        if (arguments.length === 0) real.abort();
        else real.abort(reason);
        return;
      }
      if (state.aborted) return;
      state.aborted = true;
      state.reason = reason !== undefined ? reason : makeAbortError(targetGlobal);
      fireAbort(state);
    }
  }

  Object.defineProperty(LazyAbortController, "name", {
    value: "AbortController",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(LazyAbortController, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(LazyAbortController, LAZY_MARKER, { value: true });
  Object.defineProperty(LazyAbortController.prototype, Symbol.toStringTag, {
    value: "AbortController",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const signalGetter = Object.getOwnPropertyDescriptor(
    LazyAbortController.prototype,
    "signal",
  )?.get;
  if (signalGetter !== undefined) {
    Object.defineProperty(LazyAbortController.prototype, "signal", {
      get: signalGetter,
      enumerable: true,
      configurable: true,
    });
  }
  const abortMethod = Object.getOwnPropertyDescriptor(
    LazyAbortController.prototype,
    "abort",
  )?.value;
  if (typeof abortMethod === "function") {
    Object.defineProperty(abortMethod, "length", {
      value: 0,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(LazyAbortController.prototype, "abort", {
      value: abortMethod,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
  Object.defineProperty(targetGlobal, "AbortController", {
    value: LazyAbortController,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  lazyInstalledRealms.add(targetGlobal);
}

function nativeMethodsFor(
  abortSignalProto: object,
  EventTargetCtor: RealmEventTargetConstructor,
): NativeTargetMethods {
  const captured = nativeTargetMethods.get(abortSignalProto);
  if (captured !== undefined) return captured;
  const originalProto: unknown = Object.getPrototypeOf(abortSignalProto);
  if (
    typeof originalProto !== "object" ||
    originalProto === null ||
    originalProto === EventTargetCtor.prototype
  ) {
    return {
      addEventListener: undefined,
      removeEventListener: undefined,
      dispatchEvent: undefined,
    };
  }
  const methods: NativeTargetMethods = {
    addEventListener: Reflect.get(originalProto, "addEventListener"),
    removeEventListener: Reflect.get(originalProto, "removeEventListener"),
    dispatchEvent: Reflect.get(originalProto, "dispatchEvent"),
  };
  nativeTargetMethods.set(abortSignalProto, methods);
  return methods;
}

// Native signals keep workerd's listener store; every other receiver uses the shim's method. The
// wrapper stays on the shared EventTarget prototype, never on AbortSignal.prototype.
function bridgeEventTargetMethods(
  EventTargetCtor: RealmEventTargetConstructor,
  abortSignalProto: object,
  nativeMethods: NativeTargetMethods,
): void {
  const targetProto = EventTargetCtor.prototype;
  if (bridgedEventTargetPrototypes.has(targetProto)) return;
  let bridgedAny = false;
  for (const method of BRIDGED_METHODS) {
    const nativeMethod = nativeMethods[method];
    const descriptor = Object.getOwnPropertyDescriptor(targetProto, method);
    if (typeof nativeMethod !== "function") continue;
    if (descriptor === undefined || !descriptor.configurable) continue;
    if (typeof descriptor.value !== "function") continue;
    bridgedAny = true;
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
      value: BRIDGED_METHOD_LENGTHS[method],
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(targetProto, method, { ...descriptor, value: bridged });
  }
  if (bridgedAny) bridgedEventTargetPrototypes.add(targetProto);
}

function patchAbortSignalStatics(
  abortSignalCtor: RealmInterfaceObject,
  abortSignalProto: object,
): void {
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
  if (Reflect.get(abortSignalProto, Symbol.toStringTag) !== "AbortSignal") {
    Object.defineProperty(abortSignalProto, Symbol.toStringTag, {
      value: "AbortSignal",
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
}

export function patchAbortSignalInterface(
  targetGlobal: RealmGlobal,
  EventTargetCtor: RealmEventTargetConstructor,
): void {
  const abortSignalCtor = realmProperty(targetGlobal, "AbortSignal");
  if (!isInterfaceObject(abortSignalCtor)) return;
  const abortSignalProto = abortSignalCtor.prototype;
  // Capture the native methods before the prototype moves off workerd's EventTarget.
  const nativeMethods = nativeMethodsFor(abortSignalProto, EventTargetCtor);
  if (Object.getPrototypeOf(abortSignalCtor) !== EventTargetCtor) {
    Object.setPrototypeOf(abortSignalCtor, EventTargetCtor);
  }
  if (Object.getPrototypeOf(abortSignalProto) !== EventTargetCtor.prototype) {
    Object.setPrototypeOf(abortSignalProto, EventTargetCtor.prototype);
  }
  bridgeEventTargetMethods(EventTargetCtor, abortSignalProto, nativeMethods);
  patchAbortSignalStatics(abortSignalCtor, abortSignalProto);
}

export function installSharedWorkerInterface(
  targetGlobal: RealmGlobal,
  EventTargetCtor: RealmEventTargetConstructor,
): void {
  if (sharedWorkerInstalledRealms.has(targetGlobal)) return;

  class SharedWorker extends EventTargetCtor {
    constructor(_scriptURL: unknown, _options: unknown = undefined) {
      super();
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'SharedWorker': 1 argument required, but only 0 present.",
        );
      }
      // Workers are not supported, and the e2e suite expects the SecurityError it always threw.
      throw new (domExceptionConstructor(targetGlobal))(
        "Failed to construct 'SharedWorker': workers are not supported",
        "SecurityError",
      );
    }

    get port(): unknown {
      throw new TypeError("Illegal invocation");
    }

    get onerror(): unknown {
      throw new TypeError("Illegal invocation");
    }

    set onerror(_value: unknown) {
      throw new TypeError("Illegal invocation");
    }
  }

  Object.defineProperty(SharedWorker, "name", {
    value: "SharedWorker",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(SharedWorker, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(SharedWorker.prototype, Symbol.toStringTag, {
    value: "SharedWorker",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  for (const name of ["port", "onerror"] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(SharedWorker.prototype, name);
    if (descriptor === undefined || descriptor.enumerable) continue;
    Object.defineProperty(SharedWorker.prototype, name, { ...descriptor, enumerable: true });
  }
  Object.defineProperty(targetGlobal, "SharedWorker", {
    value: SharedWorker,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  sharedWorkerInstalledRealms.add(targetGlobal);
}

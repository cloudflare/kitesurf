// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL member installers shared by the DOM shim, page-script and worker-script realms. The
// module imports nothing, so a realm without the wasm DOM can load it.
// https://webidl.spec.whatwg.org/#interface-prototype-object

const ILLEGAL_INVOCATION = "Illegal invocation";
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";
const INTERNAL_CONSTRUCT = Symbol("kitesurf.idl.internal");
const isPrototypeOf = Object.prototype.isPrototypeOf;

export type IdlMethod = (this: unknown, ...args: unknown[]) => unknown;
export type IdlGetter = (this: unknown) => unknown;
export type IdlSetter = (this: unknown, value: unknown) => void;
export type IdlConstructor = Function & { readonly prototype: object };
export type DomExceptionConstructor = new (message?: string, name?: string) => Error;
export type DomExceptionFactory = (message: string, name: string) => Error;

/** WebIDL `object`: a non-null object or a function. */
export function isObjectLike(value: unknown): value is object {
  return value !== null && (typeof value === "object" || typeof value === "function");
}

/** WebIDL receiver brand check: the interface prototype is in the receiver's chain. */
export function hasBrand(proto: object, receiver: unknown): boolean {
  // isPrototypeOf answers false for a primitive, so `!= null` only narrows the argument.
  return receiver != null && isPrototypeOf.call(proto, receiver);
}

/** The receiver's entry in `states`; a receiver the realm never created is a foreign object. */
export function stateOf<T>(states: WeakMap<object, T>, receiver: unknown): T {
  if (typeof receiver !== "object" || receiver === null) {
    throw new TypeError(ILLEGAL_INVOCATION);
  }
  const state = states.get(receiver);
  if (state === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return state;
}

/** WebIDL ToString: String(), but a Symbol is rejected where String() would not. */
export function toDomString(value: unknown): string {
  if (typeof value !== "symbol") return String(value);
  throw new TypeError("Cannot convert a Symbol value to a string");
}

/**
 * WebIDL error construction. `read` runs per error so a realm that exposes DOMException lazily, or
 * not at all, keeps its own type; without a constructor the error is an Error carrying the name.
 */
export function domExceptionFactory(
  read: () => DomExceptionConstructor | undefined,
): DomExceptionFactory {
  return (message, name) => {
    const ctor = read();
    if (ctor !== undefined) return new ctor(message, name);
    const error = new Error(message);
    error.name = name;
    return error;
  };
}

/** Installs a WebIDL operation: enumerable and writable, with its name and length pinned. */
export function defineMethod(
  target: object,
  name: string,
  method: IdlMethod,
  length: number,
): void {
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", { value: length, configurable: true });
  Object.defineProperty(target, name, {
    value: method,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

/** Installs a WebIDL attribute; `set` undefined leaves the attribute read-only. */
export function defineAccessor(
  target: object,
  name: string,
  get: IdlGetter,
  set?: IdlSetter,
): void {
  Object.defineProperty(get, "name", { value: `get ${name}`, configurable: true });
  if (set !== undefined) {
    Object.defineProperty(set, "name", { value: `set ${name}`, configurable: true });
  }
  Object.defineProperty(target, name, {
    get,
    set,
    enumerable: true,
    configurable: true,
  });
}

/** Installs a read-only WebIDL attribute. */
export function defineGetter(target: object, name: string, get: IdlGetter): void {
  defineAccessor(target, name, get);
}

/** Installs a non-enumerable global constructor. */
export function defineGlobal(
  global: Record<PropertyKey, unknown>,
  name: string,
  value: unknown,
): void {
  Object.defineProperty(global, name, { value, writable: true, configurable: true });
}

/** Creates an interface object that only the module's token can construct. */
export function makeInterface(
  name: string,
  initialize?: (newTarget: Function) => unknown,
  parent?: { readonly prototype: object },
): IdlConstructor {
  const ctor = function (this: unknown, token?: unknown): unknown {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError(ILLEGAL_CONSTRUCTOR);
    return initialize?.(new.target ?? ctor);
  };
  Object.defineProperty(ctor, "name", { value: name, configurable: true });
  Object.defineProperty(ctor, "length", { value: 0, configurable: true });
  Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
  if (parent !== undefined) {
    Object.setPrototypeOf(ctor, parent);
    Object.setPrototypeOf(ctor.prototype, parent.prototype);
  }
  return ctor;
}

/** Constructs an instance of a module-private interface object. */
export function constructInterface(ctor: IdlConstructor): object {
  return Reflect.construct(ctor, [INTERNAL_CONSTRUCT]);
}

/** Installs a getter backed by a WeakMap state entry. */
export function defineStateGetter<S>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  read: (state: S) => unknown,
): void {
  defineGetter(proto, name, function (this: unknown): unknown {
    return read(stateOf(states, this));
  });
}

/** Installs a state-backed operation without receiver brand or argument checks. */
export function defineStateMethod<S>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  length: number,
  run: (state: S, args: readonly unknown[], receiver: unknown) => unknown,
): void {
  defineMethod(
    proto,
    name,
    function (this: unknown, ...args: unknown[]): unknown {
      return run(stateOf(states, this), args, this);
    },
    length,
  );
}

/** Installs a state-backed operation with receiver brand and argument-count checks. */
export function defineBrandedMethod<S>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  length: number,
  run: (state: S, args: readonly unknown[], receiver: unknown) => unknown,
): void {
  defineMethod(
    proto,
    name,
    function (this: unknown, ...args: unknown[]): unknown {
      if (!hasBrand(proto, this)) throw new TypeError(ILLEGAL_INVOCATION);
      if (args.length < length) {
        throw new TypeError(
          `Failed to execute '${name}': ${length} argument(s) required, but only ${args.length} present.`,
        );
      }
      return run(stateOf(states, this), args, this);
    },
    length,
  );
}

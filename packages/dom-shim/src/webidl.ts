// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finalizes shim interface names, prototype chains, descriptors, and receiver-brand checks.

import type { WebIdlRuntimeInterface } from "./idl/model.js";
import { WEBIDL_RUNTIME } from "./idl/runtime.generated.js";

// A class or interface object: a constructor, so its prototype is an object.
type InterfaceObject = Function & { readonly prototype: object };
export interface InterfaceMeta {
  name: string;
  length?: number;
  constants?: Record<string, number | boolean>;
  methodLengths?: Record<string, number>;
  staticMethodLengths?: Record<string, number>;
  brandOps?: boolean;
  brandAttrs?: boolean;
  brandDuck?: boolean;
  parent?: InterfaceObject;
  strictInstance?: boolean;
  promiseOps?: string[];
}

export const BRAND_WRAPPED = Symbol("ks-brand-wrapped");
const brandWrapped = new WeakSet<object>();

export function markBrandWrapped(fn: object): void {
  brandWrapped.add(fn);
}

export function finalizeBrandedAccessor<F extends Function>(fn: F, label: string): F {
  Object.defineProperty(fn, "name", {
    value: label,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  markBrandWrapped(fn);
  return fn;
}

export function brandedAccessorDescriptor(
  propName: string,
  get: () => unknown,
  set?: (value: never) => void,
): PropertyDescriptor {
  return {
    configurable: true,
    enumerable: true,
    get: finalizeBrandedAccessor(get, `get ${propName}`),
    set: set ? finalizeBrandedAccessor(set, `set ${propName}`) : undefined,
  };
}

function isBrandWrapped(fn: object): boolean {
  return brandWrapped.has(fn) || Reflect.get(fn, BRAND_WRAPPED) === true;
}

const finalizedNames = new WeakMap<object, string>();

const isProtoOf = Object.prototype.isPrototypeOf;
const hasOwn = Object.prototype.hasOwnProperty;

export function makeBrandCheck(proto: object, duck: boolean | undefined): (v: unknown) => boolean {
  // isPrototypeOf answers false for a primitive, so `v != null` keeps
  // the result and gives the call its Object.
  if (!duck) return (v) => v != null && isProtoOf.call(proto, v);
  return (v) =>
    (v != null && isProtoOf.call(proto, v)) ||
    (v !== null &&
      typeof v === "object" &&
      !hasOwn.call(v, "constructor") &&
      typeof Reflect.get(v, "nodeType") === "number");
}

function brandWrapOp(
  fn: Function,
  required: number | undefined,
  check: (v: unknown) => boolean,
  promiseReturning?: boolean,
  expectedLength?: number,
): Function {
  if (isBrandWrapped(fn)) return fn;
  const wrapped = function (this: unknown) {
    if (!check(this)) {
      const err = new TypeError("Illegal invocation");
      if (promiseReturning) return Promise.reject(err);
      throw err;
    }
    if (required !== undefined && arguments.length < required) {
      const err = new TypeError(
        `Failed to execute '${fn.name}': ${required} argument` +
          (required === 1 ? "" : "s") +
          ` required, but only ${arguments.length} present.`,
      );
      if (promiseReturning) return Promise.reject(err);
      throw err;
    }
    // eslint-disable-next-line prefer-rest-params
    const result: unknown = fn.apply(this, arguments);
    return result;
  };
  const len = expectedLength ?? fn.length;
  Object.defineProperty(wrapped, "name", {
    value: fn.name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (len !== 0) {
    Object.defineProperty(wrapped, "length", {
      value: len,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  markBrandWrapped(wrapped);
  return wrapped;
}

function brandWrapGetter(
  fn: Function,
  key: string,
  check: (v: unknown) => boolean,
): (this: unknown) => unknown {
  const wrapped = function (this: unknown): unknown {
    if (!check(this)) throw new TypeError("Illegal invocation");
    return fn.call(this);
  };
  Object.defineProperty(wrapped, "name", {
    value: `get ${key}`,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (fn.length !== 0) {
    Object.defineProperty(wrapped, "length", {
      value: fn.length,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  markBrandWrapped(wrapped);
  return wrapped;
}

function brandWrapSetter(
  fn: Function,
  key: string,
  check: (v: unknown) => boolean,
): (this: unknown, v: unknown) => void {
  const wrapped = function (this: unknown, v: unknown): void {
    if (!check(this)) throw new TypeError("Illegal invocation");
    fn.call(this, v);
  };
  Object.defineProperty(wrapped, "name", {
    value: `set ${key}`,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (fn.length !== 1) {
    Object.defineProperty(wrapped, "length", {
      value: fn.length,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  markBrandWrapped(wrapped);
  return wrapped;
}

function canRedefine(obj: object, key: PropertyKey): boolean {
  const cur = Object.getOwnPropertyDescriptor(obj, key);
  return !cur || cur.configurable === true;
}

function redefine(obj: object, key: PropertyKey, desc: PropertyDescriptor): void {
  if (!canRedefine(obj, key)) return;
  Object.defineProperty(obj, key, desc);
}

/** Applies pinned WebIDL names, prototype links, descriptors, and receiver checks to a class. */
export function finalizeInterface(C: InterfaceObject, meta: InterfaceMeta): void {
  const proto = C.prototype;
  const prior = finalizedNames.get(C);
  if (prior !== undefined && prior !== meta.name) return;

  const ctorDescs: PropertyDescriptorMap = {};
  let hasCtorUpdates = false;
  if (prior === undefined) {
    finalizedNames.set(C, meta.name);
  }
  if (meta.parent) {
    if (Object.getPrototypeOf(C) !== meta.parent) {
      Object.setPrototypeOf(C, meta.parent);
    }
    if (Object.getPrototypeOf(proto) !== meta.parent.prototype) {
      Object.setPrototypeOf(proto, meta.parent.prototype);
    }
  }
  if ((meta.parent || meta.strictInstance) && !hasOwn.call(C, Symbol.hasInstance)) {
    ctorDescs[Symbol.hasInstance] = {
      value: (v: unknown) => v != null && proto.isPrototypeOf(v),
      writable: false,
      enumerable: false,
      configurable: true,
    };
    hasCtorUpdates = true;
  }
  if (C.name !== meta.name && canRedefine(C, "name")) {
    ctorDescs.name = {
      value: meta.name,
      writable: false,
      enumerable: false,
      configurable: true,
    };
    hasCtorUpdates = true;
  }
  if (meta.length !== undefined && C.length !== meta.length && canRedefine(C, "length")) {
    ctorDescs.length = {
      value: meta.length,
      writable: false,
      enumerable: false,
      configurable: true,
    };
    hasCtorUpdates = true;
  }

  const protoDescs: PropertyDescriptorMap = {};
  let hasProtoUpdates = false;
  const protoKeys = Object.getOwnPropertyNames(proto);
  const hasMemberKeys = protoKeys.some((key) => key !== "constructor");
  const check =
    hasMemberKeys && (meta.brandOps || meta.brandAttrs)
      ? makeBrandCheck(proto, meta.brandDuck)
      : null;
  const promiseOps = meta.promiseOps && meta.promiseOps.length > 0 ? meta.promiseOps : null;

  if (hasMemberKeys)
    for (const key of protoKeys) {
      if (key === "constructor" || key.startsWith("_")) continue;
      const d = Object.getOwnPropertyDescriptor(proto, key);
      if (!d) continue;
      const rawLen = meta.methodLengths?.[key];
      const expectedLen = typeof rawLen === "number" ? rawLen : undefined;
      if (!d.configurable) {
        if (
          expectedLen !== undefined &&
          typeof d.value === "function" &&
          d.value.length !== expectedLen
        ) {
          redefine(d.value, "length", {
            value: expectedLen,
            writable: false,
            enumerable: false,
            configurable: true,
          });
        }
        continue;
      }
      let changed = !d.enumerable;
      d.enumerable = true;
      if (typeof d.value === "function") {
        if (meta.brandOps && check && !isBrandWrapped(d.value)) {
          d.value = brandWrapOp(
            d.value,
            expectedLen,
            check,
            promiseOps ? promiseOps.includes(key) : false,
            expectedLen,
          );
          changed = true;
        } else if (expectedLen !== undefined && d.value.length !== expectedLen) {
          redefine(d.value, "length", {
            value: expectedLen,
            writable: false,
            enumerable: false,
            configurable: true,
          });
        }
      }
      if (meta.brandAttrs && check) {
        if (d.get && !isBrandWrapped(d.get)) {
          d.get = brandWrapGetter(d.get, key, check);
          changed = true;
        }
        if (d.set && !isBrandWrapped(d.set)) {
          d.set = brandWrapSetter(d.set, key, check);
          changed = true;
        }
      }
      if (changed) {
        protoDescs[key] = d;
        hasProtoUpdates = true;
      }
    }

  if (canRedefine(proto, Symbol.toStringTag)) {
    protoDescs[Symbol.toStringTag] = {
      value: meta.name,
      writable: false,
      enumerable: false,
      configurable: true,
    };
    hasProtoUpdates = true;
  }
  if (meta.constants) {
    for (const k of Object.keys(meta.constants)) {
      const desc: PropertyDescriptor = {
        value: meta.constants[k],
        writable: false,
        enumerable: true,
        configurable: false,
      };
      if (canRedefine(C, k)) {
        ctorDescs[k] = desc;
        hasCtorUpdates = true;
      }
      if (canRedefine(proto, k)) {
        protoDescs[k] = desc;
        hasProtoUpdates = true;
      }
    }
  }
  const it = Object.getOwnPropertyDescriptor(proto, Symbol.iterator);
  if (it && it.enumerable && it.configurable) {
    it.enumerable = false;
    protoDescs[Symbol.iterator] = it;
    hasProtoUpdates = true;
  }
  if (meta.staticMethodLengths) {
    for (const name of Object.keys(meta.staticMethodLengths)) {
      const d = Object.getOwnPropertyDescriptor(C, name);
      if (!d || typeof d.value !== "function" || !d.configurable) continue;
      const expectedLen = meta.staticMethodLengths[name];
      if (!isBrandWrapped(d.value)) {
        d.value = brandWrapOp(d.value, expectedLen, () => true, false, expectedLen);
      } else if (d.value.length !== expectedLen) {
        redefine(d.value, "length", {
          value: expectedLen,
          writable: false,
          enumerable: false,
          configurable: true,
        });
      }
      d.enumerable = true;
      ctorDescs[name] = d;
      hasCtorUpdates = true;
    }
  }

  if (hasCtorUpdates) Object.defineProperties(C, ctorDescs);
  if (hasProtoUpdates) Object.defineProperties(proto, protoDescs);
}

export type IdlInterfaceName = keyof typeof WEBIDL_RUNTIME;

interface BaseIdlMeta {
  length: number;
  constants?: Record<string, number | boolean>;
  methodLengths?: Record<string, number>;
  staticMethodLengths?: Record<string, number>;
  promiseOps?: string[];
}

const baseIdlMetaCache = new Map<IdlInterfaceName, BaseIdlMeta>();

function getBaseIdlMeta(name: IdlInterfaceName): BaseIdlMeta {
  const cached = baseIdlMetaCache.get(name);
  if (cached) return cached;
  const own: WebIdlRuntimeInterface = WEBIDL_RUNTIME[name];
  const parentBase =
    own.parent !== undefined && hasOwn.call(WEBIDL_RUNTIME, own.parent)
      ? getBaseIdlMeta(own.parent as IdlInterfaceName)
      : undefined;
  let methodLengths = parentBase?.methodLengths;
  if (own.methodLengths && Object.keys(own.methodLengths).length > 0) {
    const merged: Record<string, number> = Object.create(methodLengths ?? null);
    Object.assign(merged, own.methodLengths);
    methodLengths = merged;
  }
  let promiseOps = parentBase?.promiseOps;
  if (own.promiseOps && own.promiseOps.length > 0) {
    const merged = new Set(promiseOps ?? []);
    for (const op of own.promiseOps) merged.add(op);
    promiseOps = [...merged];
  }
  const base: BaseIdlMeta = {
    length: own.length,
    constants:
      own.constants && Object.keys(own.constants).length > 0 ? { ...own.constants } : undefined,
    methodLengths,
    staticMethodLengths:
      own.staticMethodLengths && Object.keys(own.staticMethodLengths).length > 0
        ? { ...own.staticMethodLengths }
        : undefined,
    promiseOps,
  };
  baseIdlMetaCache.set(name, base);
  return base;
}

export function idlInterfaceMeta(
  name: IdlInterfaceName,
  extra: Omit<Partial<InterfaceMeta>, "name"> = {},
): InterfaceMeta {
  const base = getBaseIdlMeta(name);
  if (!extra.constants && !extra.methodLengths && !extra.staticMethodLengths && !extra.promiseOps) {
    return {
      length: base.length,
      ...extra,
      name,
      constants: base.constants,
      methodLengths: base.methodLengths,
      staticMethodLengths: base.staticMethodLengths,
      promiseOps: base.promiseOps,
    };
  }
  const promiseOps =
    base.promiseOps || extra.promiseOps
      ? [...new Set([...(base.promiseOps ?? []), ...(extra.promiseOps ?? [])])]
      : undefined;
  return {
    length: base.length,
    ...extra,
    name,
    constants:
      base.constants || extra.constants ? { ...base.constants, ...extra.constants } : undefined,
    methodLengths: extra.methodLengths
      ? Object.assign(
          Object.create(base.methodLengths ?? null) as Record<string, number>,
          extra.methodLengths,
        )
      : base.methodLengths,
    staticMethodLengths:
      base.staticMethodLengths || extra.staticMethodLengths
        ? { ...base.staticMethodLengths, ...extra.staticMethodLengths }
        : undefined,
    promiseOps,
  };
}

interface GeneratedInterfaceMeta {
  readonly name: string;
  readonly parent?: string;
  readonly length: number;
  readonly constructible: boolean;
  readonly methodLengths: Readonly<Record<string, number>>;
  readonly staticMethodLengths: Readonly<Record<string, number>>;
  readonly iterable?: "pair" | "value" | null;
}

function generatedInterfaceObject(
  implementation: InterfaceObject,
  constructible: boolean,
): InterfaceObject {
  const exposed = function (this: unknown) {
    if (!constructible || !new.target) throw new TypeError("Illegal constructor");
    const instance: unknown = Reflect.construct(implementation, Array.from(arguments), new.target);
    return instance;
  };
  for (const key of Reflect.ownKeys(implementation)) {
    if (key === "name" || key === "length" || key === "prototype") continue;
    const descriptor = Object.getOwnPropertyDescriptor(implementation, key);
    if (descriptor) Object.defineProperty(exposed, key, descriptor);
  }
  Object.defineProperty(exposed, "prototype", {
    value: implementation.prototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(implementation.prototype, "constructor", {
    value: exposed,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  return exposed;
}

export function finalizeGeneratedInterfaces(
  globals: Record<string, unknown>,
  interfaces: readonly GeneratedInterfaceMeta[],
): void {
  for (const meta of interfaces) {
    const implementation = globals[meta.name];
    if (typeof implementation !== "function" || !implementation.prototype) continue;
    globals[meta.name] = generatedInterfaceObject(implementation, meta.constructible);
  }
  for (const meta of interfaces) {
    const C = globals[meta.name];
    if (typeof C !== "function" || !C.prototype) continue;
    const parent = meta.parent ? globals[meta.parent] : undefined;
    finalizeInterface(C, {
      name: meta.name,
      length: meta.length,
      ...(typeof parent === "function" ? { parent } : {}),
      methodLengths: meta.methodLengths,
      staticMethodLengths: meta.staticMethodLengths,
      brandOps: true,
      brandAttrs: true,
    });
  }
  const byName = new Map(interfaces.map((meta) => [meta.name, meta]));
  for (const meta of interfaces) {
    const C = globals[meta.name];
    if (typeof C !== "function" || !C.prototype) continue;
    let parent = meta.parent ? byName.get(meta.parent) : undefined;
    while (parent) {
      const parentInterface = globals[parent.name];
      for (const name of Object.keys(parent.staticMethodLengths)) {
        if (hasOwn.call(C, name)) continue;
        // getOwnPropertyDescriptor's own TypeError for a missing parent.
        if (parentInterface == null)
          throw new TypeError("Cannot convert undefined or null to object");
        const descriptor = Object.getOwnPropertyDescriptor(Object(parentInterface), name);
        if (descriptor) Object.defineProperty(C, name, descriptor);
      }
      parent = parent.parent ? byName.get(parent.parent) : undefined;
    }
    if (meta.iterable === "pair") {
      Object.defineProperty(C.prototype, Symbol.iterator, {
        value: C.prototype.entries,
        writable: true,
        enumerable: false,
        configurable: true,
      });
    } else if (meta.iterable === "value") {
      for (const name of ["entries", "keys", "values", "forEach"] as const) {
        Object.defineProperty(C.prototype, name, {
          value: Array.prototype[name],
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
      Object.defineProperty(C.prototype, Symbol.iterator, {
        value: Array.prototype[Symbol.iterator],
        writable: true,
        enumerable: false,
        configurable: true,
      });
    }
  }
}

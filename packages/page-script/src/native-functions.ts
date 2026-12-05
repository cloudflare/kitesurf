// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Engine-provided functions are JS shims, so they stringified as their minified source. A
// browser prints NativeFunction syntax for built-ins, and isNative checks rely on it.

import { getInternalState } from "./internal-state.js";

const nativeNames = new WeakMap<object, string>();
const realToString = Function.prototype.toString;
const nativeReflectOwnKeys = Reflect.ownKeys;
const nativeGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
const nativeGetPrototypeOf = Object.getPrototypeOf;
const nativeHasOwnProperty = Object.prototype.hasOwnProperty;
const nativeDefineProperty = Object.defineProperty;
const nativeArrayIsArray = Array.isArray;
const nativeArrayBufferIsView = ArrayBuffer.isView;

// Standard JS and platform built-ins that Kitesurf leaves untouched on globalThis.
// Captured at module load before installGlobals() replaces any of them, so markEngineFunctions
// skips walking thousands of already-native prototype methods.
const UNMODIFIED_BUILTIN_NAMES = [
  "Object",
  "Function",
  "Array",
  "Number",
  "Boolean",
  "String",
  "Symbol",
  "BigInt",
  "Math",
  "Date",
  "RegExp",
  "Error",
  "EvalError",
  "RangeError",
  "ReferenceError",
  "SyntaxError",
  "TypeError",
  "URIError",
  "AggregateError",
  "Map",
  "Set",
  "WeakMap",
  "WeakSet",
  "WeakRef",
  "FinalizationRegistry",
  "Promise",
  "Proxy",
  "Reflect",
  "JSON",
  "Intl",
  "Atomics",
  "ArrayBuffer",
  "SharedArrayBuffer",
  "DataView",
  "Int8Array",
  "Uint8Array",
  "Uint8ClampedArray",
  "Int16Array",
  "Uint16Array",
  "Int32Array",
  "Uint32Array",
  "Float16Array",
  "Float32Array",
  "Float64Array",
  "BigInt64Array",
  "BigUint64Array",
  "ReadableStream",
  "WritableStream",
  "TransformStream",
  "ByteLengthQueuingStrategy",
  "CountQueuingStrategy",
  "CompressionStream",
  "DecompressionStream",
  "TextEncoder",
  "TextDecoder",
  "TextEncoderStream",
  "TextDecoderStream",
  "URLSearchParams",
  "AbortController",
  "SubtleCrypto",
  "CryptoKey",
  "DigestStream",
  "FixedLengthStream",
  "IdentityTransformStream",
  "isFinite",
  "isNaN",
  "parseFloat",
  "parseInt",
  "decodeURI",
  "decodeURIComponent",
  "encodeURI",
  "encodeURIComponent",
  "escape",
  "unescape",
] as const;

const unmodifiedBuiltins = new Set<unknown>();
for (const key of UNMODIFIED_BUILTIN_NAMES) {
  const value: unknown = Reflect.get(globalThis, key);
  if ((typeof value === "object" && value !== null) || typeof value === "function") {
    unmodifiedBuiltins.add(value);
  }
}

function propertyName(key: string | symbol): string {
  return typeof key === "symbol" ? `[${key.description ?? ""}]` : key;
}

// Records the native display name without eagerly decompiling every function via realToString.
export function markNative(fn: unknown, name: string, accessor = false): void {
  if (typeof fn !== "function" || nativeNames.has(fn)) return;
  let own: string;
  try {
    own = typeof fn.name === "string" ? fn.name : "";
  } catch {
    return;
  }
  const bound = own.startsWith("bound ");
  const effective = accessor || !own || bound ? name : own;
  if (!effective) return;
  nativeNames.set(fn, effective);
  if (own !== effective) {
    try {
      nativeDefineProperty(fn, "name", { value: effective, configurable: true });
    } catch {}
  }
}

// The classic script bundle renames each top-level function declaration to keep it hoisted
// (engine/src/eval/script-bundle.ts); toString shows the name the page wrote.
const renamedFunctions = new WeakMap<object, { internal: string; name: string }>();

export function markRenamed(fn: unknown, internal: string, name: string): void {
  if (typeof fn === "function") renamedFunctions.set(fn, { internal, name });
}

let toStringInstalled = false;
export function installNativeToString(): void {
  if (toStringInstalled) return;
  toStringInstalled = true;
  const { toString } = {
    toString(this: unknown): string {
      if ((typeof this === "function" || typeof this === "object") && this !== null) {
        const name = nativeNames.get(this);
        if (name !== undefined) return `function ${name}() { [native code] }`;
        const renamed = renamedFunctions.get(this);
        if (renamed !== undefined) {
          const src = realToString.call(this as () => void);
          const at = src.indexOf(renamed.internal);
          if (at !== -1)
            return src.slice(0, at) + renamed.name + src.slice(at + renamed.internal.length);
        }
      }
      return realToString.call(this as () => void);
    },
  };
  nativeNames.set(toString, "toString");
  Object.defineProperty(Function.prototype, "toString", {
    value: toString,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  getInternalState().markNative = markNative;
  getInternalState().markRenamed = markRenamed;
}

// Walks each engine root eagerly before page scripts run, skipping unmodified V8 built-ins so
// methods added later by page code on DOM prototypes or host objects are never misclassified.
export function markEngineFunctions(roots: readonly unknown[]): void {
  const MAX_OBJECT_TRAVERSAL_DEPTH = 1;
  const MAX_PROTOTYPE_CHAIN_HOPS = 8;
  const seen = new Set<object>();
  const visit = (obj: unknown, depth: number): void => {
    if ((typeof obj !== "object" && typeof obj !== "function") || obj === null) return;
    if (
      obj === Object.prototype ||
      obj === Function.prototype ||
      unmodifiedBuiltins.has(obj) ||
      seen.has(obj)
    ) {
      return;
    }
    seen.add(obj);
    const isFn = typeof obj === "function";
    let keys: (string | symbol)[];
    try {
      keys = nativeReflectOwnKeys(obj);
    } catch {
      return;
    }
    for (const key of keys) {
      if (isFn && (key === "length" || key === "name" || key === "prototype")) continue;
      try {
        const d = nativeGetOwnPropertyDescriptor(obj, key);
        if (d) visitDescriptor(propertyName(key), key, d, depth);
      } catch {}
    }
  };
  const visitDescriptor = (
    name: string,
    key: string | symbol,
    d: PropertyDescriptor,
    depth: number,
  ): void => {
    if (d.get) markNative(d.get, `get ${name}`, true);
    if (d.set) markNative(d.set, `set ${name}`, true);
    const value: unknown = d.value;
    if (typeof value === "function") {
      if (unmodifiedBuiltins.has(value)) return;
      markNative(value, name);
      if (key !== "constructor") visit(value, depth);
      const proto: unknown = nativeHasOwnProperty.call(value, "prototype") ? value.prototype : null;
      visitChain(proto, depth);
    } else if (
      value &&
      typeof value === "object" &&
      !unmodifiedBuiltins.has(value) &&
      depth < MAX_OBJECT_TRAVERSAL_DEPTH &&
      !nativeArrayIsArray(value) &&
      !nativeArrayBufferIsView(value)
    ) {
      visit(value, depth + 1);
      visitChain(nativeGetPrototypeOf(value), depth + 1);
    }
  };
  const visitChain = (proto: unknown, depth: number): void => {
    try {
      for (
        let prototype = proto, hops = 0;
        prototype && hops < MAX_PROTOTYPE_CHAIN_HOPS;
        prototype = nativeGetPrototypeOf(prototype), hops++
      ) {
        visit(prototype, depth);
      }
    } catch {}
  };
  for (const root of roots) {
    visit(root, 0);
    try {
      if ((typeof root === "object" || typeof root === "function") && root !== null) {
        visitChain(nativeGetPrototypeOf(root), 0);
      }
    } catch {}
  }
}

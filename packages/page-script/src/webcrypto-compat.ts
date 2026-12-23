// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CryptoKey structured serialization for page-script. Native structuredClone
// throws DataCloneError on a CryptoKey, so the wrapper swaps each key for a
// sentinel id, clones the graph natively, then rebuilds cloned key handles.

export interface CryptoKeyCloneContext {
  readonly keys: Map<number, CryptoKey>;
  readonly clones: Map<number, CryptoKey>;
  readonly sentinel?: string;
}

export interface WebCryptoCompatOptions {
  readonly wrapStructuredClone?: boolean;
  readonly wrapSubtleCrypto?: boolean;
  readonly patchCryptoKeyPrototype?: boolean;
}

type StructuredCloneFunction = (value: unknown, options?: unknown) => unknown;

type SubtleMethodName =
  | "encrypt"
  | "decrypt"
  | "sign"
  | "verify"
  | "exportKey"
  | "deriveBits"
  | "deriveKey"
  | "wrapKey"
  | "unwrapKey";

const DEFAULT_CRYPTO_KEY_SENTINEL = "__ksCryptoKeyCloneId__";
let cryptoSentinelSeq = 0;

function createCryptoKeySentinel(): string {
  cryptoSentinelSeq += 1;
  try {
    const cryptoObj: unknown = Reflect.get(globalThis, "crypto");
    const getRandomValues: unknown =
      typeof cryptoObj === "object" && cryptoObj !== null
        ? Reflect.get(cryptoObj, "getRandomValues")
        : undefined;
    if (typeof getRandomValues === "function") {
      const bytes = new Uint8Array(16);
      Reflect.apply(getRandomValues, cryptoObj, [bytes]);
      let hex = "";
      for (const byte of bytes) hex += byte.toString(16).padStart(2, "0");
      return `__ks_ck_${cryptoSentinelSeq}_${hex}__`;
    }
  } catch {
    /* fall back when crypto.getRandomValues is unavailable */
  }
  return `__ks_ck_${cryptoSentinelSeq}_${Math.random().toString(36).slice(2)}_${Math.random().toString(36).slice(2)}__`;
}

function sentinelOf(ctx: CryptoKeyCloneContext): string {
  return ctx.sentinel ?? DEFAULT_CRYPTO_KEY_SENTINEL;
}

const CRYPTO_KEY_CLONE_MAP = new WeakMap<object, CryptoKey>();

const CRYPTO_KEY_GETTERS: readonly string[] = ["type", "extractable", "algorithm", "usages"];

const PATCHED_CRYPTO_KEY_PROTOTYPES = new WeakSet<object>();

const PATCHED_SUBTLE_OBJECTS = new WeakSet<object>();

const WRAPPED_STRUCTURED_CLONES = new WeakSet<object>();

const DEFAULT_MAX_NODES = 100_000;

const LEAF_OBJECT_TAGS = new Set([
  "[object ArrayBuffer]",
  "[object SharedArrayBuffer]",
  "[object Blob]",
  "[object File]",
  "[object Date]",
  "[object RegExp]",
  "[object Error]",
]);

function isObject(value: unknown): value is object {
  return typeof value === "object" && value !== null;
}

function isPlainObject(value: object): boolean {
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function isStructuredCloneFunction(value: unknown): value is StructuredCloneFunction {
  return typeof value === "function";
}

function isOpaqueCloneValue(value: object): boolean {
  if (ArrayBuffer.isView(value)) return true;
  const nodeType: unknown = Reflect.get(value, "nodeType");
  if (typeof nodeType === "number") return true;
  return LEAF_OBJECT_TAGS.has(Object.prototype.toString.call(value));
}

function pushIfObject(value: unknown, out: object[]): void {
  if (isObject(value)) out.push(value);
}

function pushCloneChildren(value: object, out: object[]): void {
  if (Array.isArray(value)) {
    for (const item of value) pushIfObject(item, out);
    return;
  }
  if (value instanceof Map) {
    for (const [key, entry] of value) {
      pushIfObject(key, out);
      pushIfObject(entry, out);
    }
    return;
  }
  if (value instanceof Set) {
    for (const item of value) pushIfObject(item, out);
    return;
  }
  if (!isPlainObject(value)) return;
  for (const key of Object.keys(value)) pushIfObject(Reflect.get(value, key), out);
}

export function isCryptoKeyLike(value: unknown, cryptoKeyCtor?: unknown): value is CryptoKey {
  if (!isObject(value)) return false;
  if (CRYPTO_KEY_CLONE_MAP.has(value)) return true;
  const ctor: unknown =
    typeof cryptoKeyCtor === "function" ? cryptoKeyCtor : Reflect.get(globalThis, "CryptoKey");
  if (typeof ctor === "function") {
    try {
      return value instanceof ctor;
    } catch {
      return false;
    }
  }
  return Object.prototype.toString.call(value) === "[object CryptoKey]";
}

export function unwrapCryptoKey<T>(value: T): T {
  if (!isObject(value)) return value;
  const nativeKey = CRYPTO_KEY_CLONE_MAP.get(value);
  if (nativeKey === undefined) return value;
  return (nativeKey ?? value) as T;
}

export function createClonedCryptoKey(nativeKey: CryptoKey, cryptoKeyPrototype: object): CryptoKey {
  const clone = Object.create(cryptoKeyPrototype) as CryptoKey;
  const native = unwrapCryptoKey(nativeKey);
  CRYPTO_KEY_CLONE_MAP.set(clone, native);
  // Some hosts (workerd) keep the members as own data properties instead of
  // prototype accessors, so the clone needs its own forwarding members.
  for (const name of CRYPTO_KEY_GETTERS) {
    Object.defineProperty(clone, name, {
      get: (): unknown => Reflect.get(native, name),
      enumerable: true,
      configurable: true,
    });
  }
  return clone;
}

export function containsCryptoKey(value: unknown, maxNodes = DEFAULT_MAX_NODES): boolean {
  if (!isObject(value)) return false;
  if (isCryptoKeyLike(value)) return true;
  const seen = new WeakSet<object>();
  const stack: object[] = [value];
  let visited = 0;
  while (stack.length > 0) {
    const current = stack.pop();
    if (current === undefined) break;
    if (seen.has(current)) continue;
    seen.add(current);
    visited++;
    if (visited > maxNodes) return true;
    if (isCryptoKeyLike(current)) return true;
    if (isOpaqueCloneValue(current)) continue;
    pushCloneChildren(current, stack);
  }
  return false;
}

function encodeValue(
  value: unknown,
  ctx: CryptoKeyCloneContext,
  keyIds: Map<CryptoKey, number>,
  memo: Map<object, unknown>,
): unknown {
  if (!isObject(value)) return value;
  if (isCryptoKeyLike(value)) {
    let id = keyIds.get(value);
    if (id === undefined) {
      id = ctx.keys.size;
      keyIds.set(value, id);
      ctx.keys.set(id, unwrapCryptoKey(value));
    }
    return { [sentinelOf(ctx)]: id };
  }
  const memoized = memo.get(value);
  if (memoized !== undefined) return memoized;
  if (Array.isArray(value)) {
    const out: unknown[] = new Array(value.length);
    memo.set(value, out);
    for (let index = 0; index < value.length; index++) {
      if (index in value) out[index] = encodeValue(value[index], ctx, keyIds, memo);
    }
    return out;
  }
  if (value instanceof Map) {
    const out = new Map<unknown, unknown>();
    memo.set(value, out);
    for (const [key, entry] of value) {
      out.set(encodeValue(key, ctx, keyIds, memo), encodeValue(entry, ctx, keyIds, memo));
    }
    return out;
  }
  if (value instanceof Set) {
    const out = new Set<unknown>();
    memo.set(value, out);
    for (const item of value) out.add(encodeValue(item, ctx, keyIds, memo));
    return out;
  }
  if (!isPlainObject(value) || isOpaqueCloneValue(value)) return value;
  const out: Record<string, unknown> = {};
  memo.set(value, out);
  for (const key of Object.keys(value)) {
    out[key] = encodeValue(Reflect.get(value, key), ctx, keyIds, memo);
  }
  return out;
}

export function encodeCryptoKeys(value: unknown, ctx: CryptoKeyCloneContext): unknown {
  return encodeValue(value, ctx, new Map<CryptoKey, number>(), new Map<object, unknown>());
}

function readCryptoKeySentinel(value: object, sentinel: string): number | null {
  if (!isPlainObject(value)) return null;
  if (!Object.prototype.hasOwnProperty.call(value, sentinel)) return null;
  const id: unknown = Reflect.get(value, sentinel);
  if (typeof id !== "number") return null;
  if (Object.keys(value).length !== 1) return null;
  return id;
}

function clonedKeyFor(
  id: number,
  ctx: CryptoKeyCloneContext,
  cryptoKeyPrototype: object,
): CryptoKey {
  const existing = ctx.clones.get(id);
  if (existing !== undefined) return existing;
  const nativeKey = ctx.keys.get(id);
  if (nativeKey === undefined) {
    throw new DOMException("CryptoKey could not be cloned.", "DataCloneError");
  }
  const clone = createClonedCryptoKey(nativeKey, cryptoKeyPrototype);
  ctx.clones.set(id, clone);
  return clone;
}

function decodeValue(
  value: unknown,
  ctx: CryptoKeyCloneContext,
  cryptoKeyPrototype: object,
  seen: WeakSet<object>,
): unknown {
  if (!isObject(value)) return value;
  const id = readCryptoKeySentinel(value, sentinelOf(ctx));
  if (id !== null) return clonedKeyFor(id, ctx, cryptoKeyPrototype);
  if (seen.has(value)) return value;
  seen.add(value);
  if (Array.isArray(value)) {
    for (let index = 0; index < value.length; index++) {
      value[index] = decodeValue(value[index], ctx, cryptoKeyPrototype, seen);
    }
    return value;
  }
  if (value instanceof Map) {
    const entries = Array.from(value.entries());
    value.clear();
    for (const [key, entry] of entries) {
      value.set(
        decodeValue(key, ctx, cryptoKeyPrototype, seen),
        decodeValue(entry, ctx, cryptoKeyPrototype, seen),
      );
    }
    return value;
  }
  if (value instanceof Set) {
    const items = Array.from(value.values());
    value.clear();
    for (const item of items) value.add(decodeValue(item, ctx, cryptoKeyPrototype, seen));
    return value;
  }
  if (!isPlainObject(value) || isOpaqueCloneValue(value)) return value;
  const record = value as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    record[key] = decodeValue(record[key], ctx, cryptoKeyPrototype, seen);
  }
  return value;
}

export function decodeCryptoKeys(
  value: unknown,
  ctx: CryptoKeyCloneContext,
  cryptoKeyPrototype: object,
): unknown {
  return decodeValue(value, ctx, cryptoKeyPrototype, new WeakSet<object>());
}

function cryptoKeyPrototypeFrom(cryptoKeyCtor: unknown, keys: Map<number, CryptoKey>): object {
  if (typeof cryptoKeyCtor === "function") {
    const prototype: unknown = Reflect.get(cryptoKeyCtor, "prototype");
    if (isObject(prototype)) return prototype;
  }
  for (const key of keys.values()) {
    const prototype = Object.getPrototypeOf(key);
    if (isObject(prototype)) return prototype;
  }
  return Object.prototype;
}

export function wrapStructuredCloneForCryptoKey<
  F extends (value: unknown, options?: unknown) => unknown,
>(nativeStructuredClone: F, cryptoKeyCtor: unknown): F {
  const wrapped = function structuredClone(value: unknown, options?: unknown): unknown {
    if (!containsCryptoKey(value)) return nativeStructuredClone(value, options);
    const ctx: CryptoKeyCloneContext = {
      keys: new Map(),
      clones: new Map(),
      sentinel: createCryptoKeySentinel(),
    };
    try {
      const encoded = encodeCryptoKeys(value, ctx);
      const cloned = nativeStructuredClone(encoded, options);
      if (ctx.keys.size === 0) return cloned;
      const prototype = cryptoKeyPrototypeFrom(cryptoKeyCtor, ctx.keys);
      return decodeCryptoKeys(cloned, ctx, prototype);
    } finally {
      ctx.keys.clear();
      ctx.clones.clear();
    }
  };
  return wrapped as F;
}

function unwrapKeyAt(args: unknown[], index: number): void {
  if (index < args.length) args[index] = unwrapCryptoKey(args[index]);
}

function unwrapAlgorithmPublic(algorithm: unknown): unknown {
  if (!isObject(algorithm)) return algorithm;
  const publicValue: unknown = Reflect.get(algorithm, "public");
  if (publicValue === undefined) return algorithm;
  const unwrapped = unwrapCryptoKey(publicValue);
  if (unwrapped === publicValue) return algorithm;
  return { ...algorithm, public: unwrapped };
}

function unwrapAlgorithmPublicAt(args: unknown[], index: number): void {
  if (index < args.length) args[index] = unwrapAlgorithmPublic(args[index]);
}

const SUBTLE_ARG_UNWRAPPERS: Record<SubtleMethodName, (args: unknown[]) => void> = {
  encrypt: (args) => unwrapKeyAt(args, 1),
  decrypt: (args) => unwrapKeyAt(args, 1),
  sign: (args) => unwrapKeyAt(args, 1),
  verify: (args) => unwrapKeyAt(args, 1),
  exportKey: (args) => unwrapKeyAt(args, 1),
  deriveBits: (args) => {
    unwrapAlgorithmPublicAt(args, 0);
    unwrapKeyAt(args, 1);
  },
  deriveKey: (args) => {
    unwrapAlgorithmPublicAt(args, 0);
    unwrapKeyAt(args, 1);
  },
  wrapKey: (args) => {
    unwrapKeyAt(args, 1);
    unwrapKeyAt(args, 2);
  },
  unwrapKey: (args) => unwrapKeyAt(args, 2),
};

function patchCryptoKeyPrototype(cryptoKeyCtor: unknown): void {
  if (typeof cryptoKeyCtor !== "function") return;
  const prototype: unknown = Reflect.get(cryptoKeyCtor, "prototype");
  if (!isObject(prototype) || PATCHED_CRYPTO_KEY_PROTOTYPES.has(prototype)) return;
  PATCHED_CRYPTO_KEY_PROTOTYPES.add(prototype);
  for (const name of CRYPTO_KEY_GETTERS) {
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    if (descriptor === undefined || typeof descriptor.get !== "function") continue;
    const nativeGetter = descriptor.get;
    try {
      Object.defineProperty(prototype, name, {
        ...descriptor,
        get: function (this: unknown): unknown {
          return Reflect.apply(nativeGetter, unwrapCryptoKey(this), []);
        },
      });
    } catch {
      /* host may lock the descriptor */
    }
  }
}

function patchSubtleCrypto(subtle: object): void {
  if (PATCHED_SUBTLE_OBJECTS.has(subtle)) return;
  PATCHED_SUBTLE_OBJECTS.add(subtle);
  for (const name of Object.keys(SUBTLE_ARG_UNWRAPPERS) as SubtleMethodName[]) {
    const native = Reflect.get(subtle, name);
    if (typeof native !== "function") continue;
    const unwrap = SUBTLE_ARG_UNWRAPPERS[name];
    try {
      Object.defineProperty(subtle, name, {
        value: function (this: unknown, ...args: unknown[]): unknown {
          unwrap(args);
          return Reflect.apply(native, this, args);
        },
        writable: true,
        enumerable: false,
        configurable: true,
      });
    } catch {
      /* host may lock the method */
    }
  }
}

export function installWebCryptoCompat(
  targetGlobal?: object,
  options?: WebCryptoCompatOptions,
): void {
  const globalObject = targetGlobal ?? globalThis;
  const cryptoKeyCtor: unknown = Reflect.get(globalObject, "CryptoKey");
  if (options?.patchCryptoKeyPrototype ?? true) patchCryptoKeyPrototype(cryptoKeyCtor);
  if (options?.wrapSubtleCrypto ?? true) {
    const cryptoObject: unknown = Reflect.get(globalObject, "crypto");
    if (isObject(cryptoObject)) {
      const subtle: unknown = Reflect.get(cryptoObject, "subtle");
      if (isObject(subtle)) patchSubtleCrypto(subtle);
    }
  }
  if (options?.wrapStructuredClone ?? true) {
    const nativeClone: unknown = Reflect.get(globalObject, "structuredClone");
    if (isStructuredCloneFunction(nativeClone) && !WRAPPED_STRUCTURED_CLONES.has(nativeClone)) {
      const wrapped = wrapStructuredCloneForCryptoKey(nativeClone, cryptoKeyCtor);
      WRAPPED_STRUCTURED_CLONES.add(wrapped);
      Reflect.set(globalObject, "structuredClone", wrapped);
    }
  }
}

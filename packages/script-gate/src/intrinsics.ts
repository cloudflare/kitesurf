// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Built-ins captured at module load, before page code runs. Page scripts share this realm and
// can replace String, RegExp, Array, Set and Map methods, so response text must never reach
// those lookups: every call below goes straight to the original function.

type Method<Self, Args extends unknown[], Result> = (this: Self, ...args: Args) => Result;

const defineProperty = Object.defineProperty;
const objectCreate = Object.create;
const objectSetPrototypeOf = Object.setPrototypeOf;
const NativePromise: PromiseConstructor = Promise;
const nativeArrayBufferPrototype = ArrayBuffer.prototype;

interface DataDescriptor {
  value: unknown;
  writable: boolean;
  enumerable: boolean;
  configurable: boolean;
}

// A descriptor inherits from Object.prototype unless its prototype is removed.
function defineOwn(target: object, key: PropertyKey, value: unknown): void {
  const descriptor = objectCreate(null) as DataDescriptor;
  descriptor.value = value;
  descriptor.writable = true;
  descriptor.enumerable = true;
  descriptor.configurable = true;
  defineProperty(target, key, descriptor);
}

// Async functions resolve returned objects through `then`, so decisions must not inherit it.
export function nullPrototype<T extends object>(value: T): T {
  objectSetPrototypeOf(value, null);
  return value;
}

// `await` reads promise.constructor and calls a replaced then unless it sees the intrinsic.
export function awaitable<T>(promise: Promise<T>): Promise<T> {
  defineOwn(promise, "constructor", NativePromise);
  return promise;
}

// An own undefined `then` stops async return resolution from consulting Object.prototype.
export function nonThenable<T extends object>(value: T): T {
  defineOwn(value, "then", undefined);
  return value;
}

// `bind.bind(call)` returns a function that invokes its argument with the first parameter as
// `this`; all three intrinsics are captured at module load.
const uncurryThis = Function.prototype.bind.bind(Function.prototype.call) as <
  Self,
  Args extends unknown[],
  Result,
>(
  method: Method<Self, Args, Result>,
) => (self: Self, ...args: Args) => Result;

// An accessor missing at load is a broken runtime, so fail here rather than read the
// page-replaceable property on each call.
function getterOf<Result>(label: string, proto: object, name: string): (self: unknown) => Result {
  const getter = Object.getOwnPropertyDescriptor(proto, name)?.get;
  if (typeof getter !== "function") {
    throw new Error(`script-gate: ${label}.${name} getter unavailable at load`);
  }
  return uncurryThis<unknown, [], Result>(getter);
}

function setterOf(
  label: string,
  proto: object,
  name: string,
): (self: unknown, value: string) => void {
  const setter = Object.getOwnPropertyDescriptor(proto, name)?.set;
  if (typeof setter !== "function") {
    throw new Error(`script-gate: ${label}.${name} setter unavailable at load`);
  }
  return uncurryThis<unknown, [string], void>(setter);
}

export const NativeMap: MapConstructor = Map;
export const NativeNumber: NumberConstructor = Number;
export const NativeSet: SetConstructor = Set;
export const NativeString: StringConstructor = String;
export const NativeTextEncoder: typeof TextEncoder = TextEncoder;
export const NativeURL: typeof URL = URL;
export const NativeUint8Array: Uint8ArrayConstructor = Uint8Array;
export const NativeUint16Array: Uint16ArrayConstructor = Uint16Array;
export const NativeUint32Array: Uint32ArrayConstructor = Uint32Array;
export const NativeBigInt: BigIntConstructor = BigInt;
export const bigIntAsUintN = BigInt.asUintN;

export const arrayPop = uncurryThis(Array.prototype.pop);
// Array.prototype.push assigns through Set, so an Array.prototype index setter swallows elements.
export function arrayPush<T>(self: T[], ...values: T[]): number {
  let length = self.length;
  for (let index = 0; index < values.length; index++) {
    defineOwn(self, length, values[index]);
    length += 1;
  }
  return length;
}
export const mapForEach = uncurryThis(Map.prototype.forEach);
export const mapGet = uncurryThis(Map.prototype.get);
export const mapHas = uncurryThis(Map.prototype.has);
export const mapSet = uncurryThis(Map.prototype.set);
export const mapSize = getterOf<number>("Map.prototype", Map.prototype, "size");
export const regExpExec = uncurryThis(RegExp.prototype.exec);
export const setAdd = uncurryThis(Set.prototype.add);
export const setForEach = uncurryThis(Set.prototype.forEach);
export const setHas = uncurryThis(Set.prototype.has);
export const setSize = getterOf<number>("Set.prototype", Set.prototype, "size");
export const stringCharAt = uncurryThis(String.prototype.charAt);
export const stringCharCodeAt = uncurryThis(String.prototype.charCodeAt);
export const stringCodePointAt = uncurryThis(String.prototype.codePointAt);
export const stringEndsWith = uncurryThis(String.prototype.endsWith);
export const stringIndexOf = uncurryThis(String.prototype.indexOf);
export const stringLastIndexOf = uncurryThis(String.prototype.lastIndexOf);
export const stringSlice = uncurryThis(String.prototype.slice);
// String.prototype.split consults Symbol.split on the separator, which page code can replace.
export function stringSplit(value: string, separator: string): string[] {
  const parts: string[] = [];
  if (separator === "") {
    for (let index = 0; index < value.length; index++) {
      arrayPush(parts, stringCharAt(value, index));
    }
    return parts;
  }
  let start = 0;
  for (;;) {
    const found = stringIndexOf(value, separator, start);
    if (found < 0) break;
    arrayPush(parts, stringSlice(value, start, found));
    start = found + separator.length;
  }
  arrayPush(parts, stringSlice(value, start));
  return parts;
}
export const stringStartsWith = uncurryThis(String.prototype.startsWith);
export const stringToLowerCase = uncurryThis(String.prototype.toLowerCase);
export const stringTrim = uncurryThis(String.prototype.trim);
export const stringFromCharCode = String.fromCharCode;
export const stringFromCodePoint = String.fromCodePoint;
export const uint8ArraySet = uncurryThis(Uint8Array.prototype.set);
export const textEncoderEncode = uncurryThis(TextEncoder.prototype.encode);
export const jsonStringify = JSON.stringify;
export const nativeAtob = globalThis.atob;
export const nativeBtoa = globalThis.btoa;
export const nativeDecodeURIComponent = decodeURIComponent;
export const objectIs = Object.is;

interface SubtleDigest {
  digest(algorithm: string, data: BufferSource): Promise<ArrayBuffer>;
}

type SubtleDigestMethod = (
  this: SubtleDigest,
  algorithm: string,
  data: BufferSource,
) => Promise<ArrayBuffer>;

// Workerd resolves a native digest promise by looking up `then` on the ArrayBuffer it
// settles with, so a page-defined Object.prototype.then could forge the digest. Shadow it
// on the native prototype before page code runs so the lookup stops there.
function shadowArrayBufferThen(): void {
  const proto = nativeArrayBufferPrototype;
  if (Object.getOwnPropertyDescriptor(proto, "then") !== undefined) return;
  const descriptor = objectCreate(null) as DataDescriptor;
  descriptor.value = undefined;
  descriptor.writable = false;
  descriptor.enumerable = false;
  descriptor.configurable = false;
  defineProperty(proto, "then", descriptor);
}

// Capture WebCrypto at module load: page code can replace SubtleCrypto.prototype.digest.
export function captureSubtleDigest():
  | ((algorithm: string, data: BufferSource) => Promise<ArrayBuffer>)
  | null {
  const cryptoApi = (globalThis as { crypto?: { subtle?: SubtleDigest } }).crypto;
  const subtle = cryptoApi?.subtle;
  if (!subtle) return null;
  const method = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(subtle), "digest")?.value;
  if (typeof method !== "function") return null;
  shadowArrayBufferThen();
  const callDigest = uncurryThis(method as SubtleDigestMethod);
  return (algorithm, data) => callDigest(subtle, algorithm, data);
}

const URL_PROTO = URL.prototype;
export const urlHref = getterOf<string>("URL.prototype", URL_PROTO, "href");
export const urlHostname = getterOf<string>("URL.prototype", URL_PROTO, "hostname");
export const urlOrigin = getterOf<string>("URL.prototype", URL_PROTO, "origin");
export const urlPathname = getterOf<string>("URL.prototype", URL_PROTO, "pathname");
export const urlPort = getterOf<string>("URL.prototype", URL_PROTO, "port");
export const urlProtocol = getterOf<string>("URL.prototype", URL_PROTO, "protocol");
export const urlToString = uncurryThis(URL.prototype.toString);
export const urlHashSet = setterOf("URL.prototype", URL_PROTO, "hash");
export const urlPasswordSet = setterOf("URL.prototype", URL_PROTO, "password");
export const urlProtocolSet = setterOf("URL.prototype", URL_PROTO, "protocol");
export const urlUsernameSet = setterOf("URL.prototype", URL_PROTO, "username");

// for...of, spread and array destructuring read the replaceable Array iterator, so the helpers
// below walk by index instead.
export function arrayEvery<T>(self: readonly T[], test: (value: T) => boolean): boolean {
  for (let index = 0; index < self.length; index++) {
    if (!test(self[index]!)) return false;
  }
  return true;
}

export function arrayFilter<T>(self: readonly T[], keep: (value: T) => boolean): T[] {
  const out: T[] = [];
  for (let index = 0; index < self.length; index++) {
    const value = self[index]!;
    if (keep(value)) arrayPush(out, value);
  }
  return out;
}

export function arrayIncludes<T>(self: readonly T[], value: T): boolean {
  for (let index = 0; index < self.length; index++) {
    if (objectIs(self[index], value)) return true;
  }
  return false;
}

export function arrayJoin(self: readonly string[], separator: string): string {
  let out = "";
  for (let index = 0; index < self.length; index++) {
    if (index > 0) out += separator;
    out += self[index]!;
  }
  return out;
}

export function arrayMap<T, U>(self: readonly T[], fn: (value: T) => U): U[] {
  const out: U[] = [];
  for (let index = 0; index < self.length; index++) arrayPush(out, fn(self[index]!));
  return out;
}

export function arraySome<T>(self: readonly T[], test: (value: T) => boolean): boolean {
  for (let index = 0; index < self.length; index++) {
    if (test(self[index]!)) return true;
  }
  return false;
}

export function arrayTail<T>(self: readonly T[]): T[] {
  const out: T[] = [];
  for (let index = 1; index < self.length; index++) arrayPush(out, self[index]!);
  return out;
}

export function arrayConcat<T>(first: readonly T[], second: readonly T[]): T[] {
  const out: T[] = [];
  for (let index = 0; index < first.length; index++) arrayPush(out, first[index]!);
  for (let index = 0; index < second.length; index++) arrayPush(out, second[index]!);
  return out;
}

export function setToArray<T>(set: Set<T>): T[] {
  const out: T[] = [];
  setForEach(set, (value: T) => {
    arrayPush(out, value);
  });
  return out;
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Applies the WebIDL ECMAScript binding the shim's generated interfaces leave out: DOMException
// descriptors, class strings, @@unscopables, [PutForwards] setters, and BufferSource guards.

export interface BufferSourceValidationOptions {
  readonly allowShared?: boolean;
  readonly allowResizable?: boolean;
  readonly allowDetached?: boolean;
}

export interface IntConversionOptions {
  readonly enforceRange?: boolean;
  readonly clamp?: boolean;
}

type Accessor = () => unknown;

interface DOMExceptionRecord {
  readonly name: string;
  readonly message: string;
}

// WebIDL §3.2.4: every code unit must fit in one byte.
export function toByteString(value: unknown): string {
  const string = toDOMString(value);
  for (let index = 0; index < string.length; index++) {
    if (string.charCodeAt(index) > 0xff) {
      throw new TypeError("Value is not a valid ByteString.");
    }
  }
  return string;
}

// WebIDL §3.2.3, including [LegacyNullToEmptyString].
export function toDOMString(value: unknown, legacyNullToEmptyString = false): string {
  if (legacyNullToEmptyString && value === null) return "";
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// WebIDL §3.2.9: a restricted double rejects NaN and the infinities.
export function toDouble(value: unknown): number {
  const number = toNumber(value);
  if (!Number.isFinite(number)) {
    throw new TypeError("The provided double value is non-finite.");
  }
  return number;
}

// WebIDL §3.2.11: a restricted float also rejects values that overflow float32.
export function toFloat(value: unknown): number {
  const single = Math.fround(toNumber(value));
  if (!Number.isFinite(single)) {
    throw new TypeError("The provided float value is non-finite.");
  }
  return single;
}

// WebIDL §3.2.21: one Symbol.iterator lookup, then iterator-protocol stepping.
export function toSequence<T>(value: unknown, convertItem: (item: unknown) => T): T[] {
  if (!isObjectLike(value)) {
    throw new TypeError("Value is not iterable");
  }
  const method: unknown = Reflect.get(value, Symbol.iterator);
  if (typeof method !== "function") {
    throw new TypeError("Value is not iterable");
  }
  const iterator: unknown = Reflect.apply(method, value, []);
  if (!isObjectLike(iterator)) {
    throw new TypeError("Iterator result is not an object");
  }
  const items: T[] = [];
  for (;;) {
    const nextMethod: unknown = Reflect.get(iterator, "next");
    if (typeof nextMethod !== "function") {
      throw new TypeError("Iterator has no next method");
    }
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (!isObjectLike(step)) {
      throw new TypeError("Iterator result is not an object");
    }
    if (Boolean(Reflect.get(step, "done"))) break;
    items.push(convertItem(Reflect.get(step, "value")));
  }
  return items;
}

// WebIDL §3.2.10: an unrestricted double accepts NaN and the infinities.
export function toUnrestrictedDouble(value: unknown): number {
  return toNumber(value);
}

// WebIDL §3.2.5: replace lone surrogates with U+FFFD in one pass.
export function toUSVString(value: unknown): string {
  const string = toDOMString(value);
  const length = string.length;
  let firstSurrogate = -1;
  for (let index = 0; index < length; index++) {
    const code = string.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdfff) {
      firstSurrogate = index;
      break;
    }
  }
  if (firstSurrogate === -1) return string;

  const parts: string[] = [];
  let chunkStart = 0;
  let index = firstSurrogate;
  while (index < length) {
    const code = string.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = index + 1 < length ? string.charCodeAt(index + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        index += 2;
        continue;
      }
      parts.push(string.slice(chunkStart, index), "\uFFFD");
      index += 1;
      chunkStart = index;
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) {
      parts.push(string.slice(chunkStart, index), "\uFFFD");
      index += 1;
      chunkStart = index;
      continue;
    }
    index += 1;
  }
  parts.push(string.slice(chunkStart));
  return parts.join("");
}

// WebIDL §3.2.7-3.2.12: integer conversion with enforce-range, clamp, or modulo wrap.
export function toWebIdlInteger(
  value: unknown,
  bitLength: 8 | 16 | 32,
  signed: boolean,
  options?: IntConversionOptions,
): number {
  const number = toNumber(value);
  const modulus = 2 ** bitLength;
  const minimum = signed ? -(2 ** (bitLength - 1)) : 0;
  const maximum = signed ? 2 ** (bitLength - 1) - 1 : modulus - 1;

  if (options?.enforceRange) {
    if (!Number.isFinite(number)) {
      throw new TypeError("The provided value is non-finite.");
    }
    const truncated = Math.trunc(number);
    if (truncated < minimum || truncated > maximum) {
      throw new TypeError("The provided value is outside the range of the type.");
    }
    return truncated === 0 ? 0 : truncated;
  }

  if (options?.clamp) {
    if (Number.isNaN(number)) return 0;
    const clamped = Math.min(Math.max(number, minimum), maximum);
    return roundHalfToEven(clamped);
  }

  if (!Number.isFinite(number) || number === 0) return 0;
  let integer = Math.trunc(number) % modulus;
  if (integer < 0) integer += modulus;
  if (signed && integer >= 2 ** (bitLength - 1)) integer -= modulus;
  return integer === 0 ? 0 : integer;
}

// Reads the real resizable/growable slot with captured getters so expando properties cannot spoof.
export function isResizableOrGrowableBuffer(buffer: unknown): boolean {
  if (!isObjectLike(buffer)) return false;
  const arrayBufferValue = readGetter(arrayBufferResizableGetter, buffer);
  if (arrayBufferValue !== undefined) return arrayBufferValue === true;
  const sharedArrayBufferValue = readGetter(sharedArrayBufferGrowableGetter, buffer);
  if (sharedArrayBufferValue !== undefined) return sharedArrayBufferValue === true;
  return readBoolean(buffer, "resizable") || readBoolean(buffer, "growable");
}

// WebIDL BufferSource: ArrayBuffer, SharedArrayBuffer, or a view, with the requested allowances.
export function validateBufferSource(
  value: unknown,
  options?: BufferSourceValidationOptions,
): ArrayBuffer | SharedArrayBuffer | ArrayBufferView {
  let buffer: ArrayBuffer | SharedArrayBuffer;
  if (ArrayBuffer.isView(value)) {
    buffer = value.buffer;
  } else if (value instanceof ArrayBuffer) {
    buffer = value;
  } else if (typeof SharedArrayBuffer === "function" && value instanceof SharedArrayBuffer) {
    buffer = value;
  } else {
    throw new TypeError("Expected an ArrayBuffer or ArrayBufferView");
  }

  if (!options?.allowShared && typeof SharedArrayBuffer === "function" && isSharedBuffer(buffer)) {
    throw new TypeError("SharedArrayBuffer is not allowed");
  }
  if (!options?.allowResizable && isResizableOrGrowableBuffer(buffer)) {
    throw new TypeError("Resizable or growable buffer is not allowed");
  }
  if (!options?.allowDetached && Reflect.get(buffer, "detached") === true) {
    throw new TypeError("ArrayBuffer is detached");
  }
  return value;
}

export const CHILD_NODE_UNSCOPABLES = ["before", "after", "replaceWith", "remove"] as const;
export const PARENT_NODE_UNSCOPABLES = ["prepend", "append", "replaceChildren"] as const;
export const ELEMENT_UNSCOPABLES = [...CHILD_NODE_UNSCOPABLES, ...PARENT_NODE_UNSCOPABLES] as const;

// WebIDL §2.8.1: the 25 legacy exception codes, including the three removed names.
export const DOM_EXCEPTION_CONSTANTS: Readonly<Record<string, number>> = Object.freeze({
  INDEX_SIZE_ERR: 1,
  DOMSTRING_SIZE_ERR: 2,
  HIERARCHY_REQUEST_ERR: 3,
  WRONG_DOCUMENT_ERR: 4,
  INVALID_CHARACTER_ERR: 5,
  NO_DATA_ALLOWED_ERR: 6,
  NO_MODIFICATION_ALLOWED_ERR: 7,
  NOT_FOUND_ERR: 8,
  NOT_SUPPORTED_ERR: 9,
  INUSE_ATTRIBUTE_ERR: 10,
  INVALID_STATE_ERR: 11,
  SYNTAX_ERR: 12,
  INVALID_MODIFICATION_ERR: 13,
  NAMESPACE_ERR: 14,
  INVALID_ACCESS_ERR: 15,
  VALIDATION_ERR: 16,
  TYPE_MISMATCH_ERR: 17,
  SECURITY_ERR: 18,
  NETWORK_ERR: 19,
  ABORT_ERR: 20,
  URL_MISMATCH_ERR: 21,
  QUOTA_EXCEEDED_ERR: 22,
  TIMEOUT_ERR: 23,
  INVALID_NODE_TYPE_ERR: 24,
  DATA_CLONE_ERR: 25,
});

// WebIDL §2.8.1: only the names still in the table carry a legacy code.
export const DOM_EXCEPTION_LEGACY_CODES: Readonly<Record<string, number>> = Object.freeze({
  IndexSizeError: 1,
  HierarchyRequestError: 3,
  WrongDocumentError: 4,
  InvalidCharacterError: 5,
  NoModificationAllowedError: 7,
  NotFoundError: 8,
  NotSupportedError: 9,
  InUseAttributeError: 10,
  InvalidStateError: 11,
  SyntaxError: 12,
  InvalidModificationError: 13,
  NamespaceError: 14,
  InvalidAccessError: 15,
  TypeMismatchError: 17,
  SecurityError: 18,
  NetworkError: 19,
  AbortError: 20,
  URLMismatchError: 21,
  QuotaExceededError: 22,
  TimeoutError: 23,
  InvalidNodeTypeError: 24,
  DataCloneError: 25,
});

// WebIDL §3.7.3: interface objects whose constructor always throws.
export function createIllegalConstructor(name: string, parent?: Function): Function {
  const constructor = function (this: unknown): never {
    throw new TypeError("Illegal constructor");
  };
  const parentPrototype: unknown =
    parent === undefined ? undefined : Reflect.get(parent, "prototype");
  const prototype: object = Object.create(
    isObjectLike(parentPrototype) ? parentPrototype : Object.prototype,
  );
  Object.defineProperty(prototype, "constructor", {
    value: constructor,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(prototype, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(constructor, "prototype", {
    value: prototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(constructor, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(constructor, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (parent !== undefined) Object.setPrototypeOf(constructor, parent);
  return constructor;
}

// WebIDL §3.7.3: a callback interface object is a function without a .prototype.
export function createLegacyCallbackInterface(
  name: string,
  constants: Readonly<Record<string, number>>,
): Function {
  const callback = {
    [name](): never {
      throw new TypeError("Illegal constructor");
    },
  }[name];
  Object.defineProperty(callback, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(callback, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  for (const key of Object.keys(constants)) {
    Object.defineProperty(callback, key, {
      value: constants[key],
      writable: false,
      enumerable: true,
      configurable: false,
    });
  }
  return callback;
}

// WebIDL §3.7.6: the @@toStringTag own property of an interface prototype object.
export function defineClassString(prototype: object, tag: string): void {
  const current = Object.getOwnPropertyDescriptor(prototype, Symbol.toStringTag);
  if (current && !current.configurable) return;
  Object.defineProperty(prototype, Symbol.toStringTag, {
    value: tag,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

// WebIDL §3.7.6: [PutForwards] forwards through the getter, then sets the target attribute.
export function definePutForwardsSetter(
  prototype: object,
  attributeName: string,
  targetAttributeName: string,
): void {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, attributeName);
  if (!descriptor || typeof descriptor.get !== "function" || !descriptor.configurable) return;
  Object.defineProperty(prototype, attributeName, {
    get: descriptor.get,
    set(this: unknown, value: unknown): void {
      if (!isObjectLike(this)) throw new TypeError("Illegal invocation");
      const target: unknown = Reflect.get(this, attributeName, this);
      if (!isObjectLike(target)) {
        throw new TypeError("The [PutForwards] attribute's value is not an object");
      }
      Reflect.set(target, targetAttributeName, value, target);
    },
    enumerable: descriptor.enumerable,
    configurable: true,
  });
}

// WebIDL §3.7.6: [Replaceable] keeps the prototype accessor until an instance assigns it.
export function defineReplaceableAccessor(
  target: object,
  name: string,
  getter: (this: unknown) => unknown,
): void {
  Object.defineProperty(target, name, {
    get: getter,
    set(this: unknown, value: unknown): void {
      const receiver: unknown = this === null || this === undefined ? target : this;
      if (!isObjectLike(receiver)) throw new TypeError("Illegal invocation");
      Object.defineProperty(receiver, name, {
        value,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    },
    enumerable: true,
    configurable: true,
  });
}

// WebIDL §3.7.6: [Unscopable] members live on a null-prototype @@unscopables object.
export function defineUnscopables(prototype: object, names: readonly string[]): void {
  const unscopables: Record<string, boolean> = Object.create(null);
  for (const name of names) unscopables[name] = true;
  const current = Object.getOwnPropertyDescriptor(prototype, Symbol.unscopables);
  if (current && !current.configurable) return;
  Object.defineProperty(prototype, Symbol.unscopables, {
    value: unscopables,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

// WebIDL §2.8: constants, brand-checked accessors, Error inheritance, and the stack accessor.
export function patchDOMException(targetGlobal: Record<string, unknown>): void {
  const native = targetGlobal.DOMException;
  if (typeof native !== "function") return;
  const nativePrototype: unknown = Reflect.get(native, "prototype");
  if (!isObjectLike(nativePrototype)) return;

  ensureErrorStackAccessor();

  // Probe before any mutation: a class host resolves super() through its [[Prototype]].
  if (!isWrappedFunction(native) && hostDOMExceptionNeedsPatch(native, nativePrototype)) {
    defineGlobalProperty(
      targetGlobal,
      "DOMException",
      installDOMExceptionWrapper(native, nativePrototype),
    );
  }

  const exposed = targetGlobal.DOMException;
  if (typeof exposed !== "function") return;
  const exposedPrototype: unknown = Reflect.get(exposed, "prototype");
  if (!isObjectLike(exposedPrototype)) return;
  defineGlobalProperty(targetGlobal, "DOMException", exposed);
  ensureDOMExceptionChain(exposed, exposedPrototype);
  installDOMExceptionConstants(exposed, exposedPrototype);
  defineClassString(exposedPrototype, "DOMException");
}

// Rejects resizable ArrayBuffers and growable SharedArrayBuffers where the IDL omits the attribute.
export function patchAllowResizableApis(targetGlobal: Record<string, unknown>): void {
  patchResponseConstructor(targetGlobal);
  patchEncodeInto(targetGlobal);
}

export interface WebIdlBindingPatchOptions {
  readonly interfaces?: Readonly<Record<string, unknown>>;
  readonly namedPropertiesObject?: object | null;
  readonly nodeFilterConstants?: Readonly<Record<string, number>>;
  readonly stripOwnHasInstanceFrom?: readonly string[];
  readonly patchDOMException?: boolean;
  readonly patchAllowResizable?: boolean;
}

const REL_LIST_ELEMENTS = [
  "HTMLAnchorElement",
  "HTMLAreaElement",
  "HTMLFormElement",
  "HTMLLinkElement",
] as const;

const wrappedFunctions = new WeakSet<object>();
const domExceptionRecords = new WeakMap<object, DOMExceptionRecord>();
const stackRecords = new WeakMap<object, string>();
const isPrototypeOf = Object.prototype.isPrototypeOf;

function markWrapped(value: object): void {
  wrappedFunctions.add(value);
}

function isWrappedFunction(value: unknown): boolean {
  return typeof value === "function" && wrappedFunctions.has(value);
}

function isObjectLike(value: unknown): value is object {
  return value !== null && (typeof value === "object" || typeof value === "function");
}

function isSharedBuffer(buffer: object): boolean {
  return typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;
}

function readBoolean(target: object, key: string): boolean {
  try {
    return Reflect.get(target, key) === true;
  } catch {
    return false;
  }
}

function readGetter(getter: Accessor | undefined, receiver: object): unknown {
  if (getter === undefined) return undefined;
  try {
    return Reflect.apply(getter, receiver, []);
  } catch {
    return undefined;
  }
}

function accessorGetter(target: object, key: PropertyKey): Accessor | undefined {
  const descriptor = Object.getOwnPropertyDescriptor(target, key);
  const getter: unknown = descriptor?.get;
  return typeof getter === "function" ? (getter as Accessor) : undefined;
}

function toNumber(value: unknown): number {
  if (typeof value === "symbol" || typeof value === "bigint") {
    throw new TypeError("Cannot convert a Symbol or BigInt value to a number");
  }
  return Number(value);
}

function roundHalfToEven(value: number): number {
  const lower = Math.floor(value);
  const fraction = value - lower;
  let rounded: number;
  if (fraction < 0.5) rounded = lower;
  else if (fraction > 0.5) rounded = lower + 1;
  else rounded = lower % 2 === 0 ? lower : lower + 1;
  return rounded === 0 ? 0 : rounded;
}

function defineAccessor(target: object, key: PropertyKey, get: Accessor): void {
  const current = Object.getOwnPropertyDescriptor(target, key);
  if (current && !current.configurable) return;
  Object.defineProperty(target, key, {
    get,
    set: undefined,
    enumerable: true,
    configurable: true,
  });
}

function defineGlobalProperty(
  targetGlobal: Record<string, unknown>,
  name: string,
  value: unknown,
): void {
  const current = Object.getOwnPropertyDescriptor(targetGlobal, name);
  if (current && !current.configurable) {
    if (current.writable === true) Reflect.set(targetGlobal, name, value);
    else if (typeof current.set === "function") Reflect.apply(current.set, targetGlobal, [value]);
    return;
  }
  Object.defineProperty(targetGlobal, name, {
    value,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

function installConstant(target: object, name: string, value: number): void {
  const current = Object.getOwnPropertyDescriptor(target, name);
  if (current) {
    if (
      current.value === value &&
      current.writable === false &&
      current.enumerable === true &&
      current.configurable === false
    ) {
      return;
    }
    if (!current.configurable) return;
  }
  Object.defineProperty(target, name, {
    value,
    writable: false,
    enumerable: true,
    configurable: false,
  });
}

function installDOMExceptionConstants(constructor: Function, prototype: object): void {
  for (const name of Object.keys(DOM_EXCEPTION_CONSTANTS)) {
    const value = DOM_EXCEPTION_CONSTANTS[name];
    installConstant(constructor, name, value);
    installConstant(prototype, name, value);
  }
}

function ensureDOMExceptionChain(constructor: Function, prototype: object): void {
  if (Object.getPrototypeOf(constructor) !== Function.prototype) {
    Object.setPrototypeOf(constructor, Function.prototype);
  }
  if (Object.getPrototypeOf(prototype) !== Error.prototype) {
    Object.setPrototypeOf(prototype, Error.prototype);
  }
}

function ensureErrorStackAccessor(): void {
  const current = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
  if (current && typeof current.get === "function" && typeof current.set === "function") return;
  if (current && !current.configurable) return;

  const get = function (this: unknown): string {
    if (!isObjectLike(this)) return "";
    return stackRecords.get(this) ?? "";
  };
  const set = function (this: unknown, value: unknown): void {
    if (!isObjectLike(this)) throw new TypeError("Illegal invocation");
    // SetterThatIgnoresPrototypeProperties: never replace the accessor on Error.prototype.
    if (this === Error.prototype) return;
    Object.defineProperty(this, "stack", {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  Object.defineProperty(Error.prototype, "stack", {
    get,
    set,
    enumerable: false,
    configurable: true,
  });
}

function readDOMExceptionRecord(receiver: unknown): DOMExceptionRecord | undefined {
  return isObjectLike(receiver) ? domExceptionRecords.get(receiver) : undefined;
}

function callNativeAccessor(
  getter: Accessor | undefined,
  prototype: object,
  receiver: unknown,
): unknown {
  // Only a native instance may use the captured host getter; anything else is an illegal receiver.
  if (getter === undefined || !isObjectLike(receiver)) {
    throw new TypeError("Illegal invocation");
  }
  if (!Reflect.apply(isPrototypeOf, prototype, [receiver])) {
    throw new TypeError("Illegal invocation");
  }
  return Reflect.apply(getter, receiver, []);
}

function captureStack(instance: object): string {
  // A host stack getter that throws leaves no usable string; construction must still succeed.
  try {
    const value: unknown = Reflect.get(instance, "stack");
    if (typeof value === "string") return value;
    return value === undefined ? "" : String(value);
  } catch {
    return "";
  }
}

function deleteOwnProperties(target: object, keys: readonly string[]): void {
  for (const key of keys) {
    const descriptor = Object.getOwnPropertyDescriptor(target, key);
    if (descriptor && descriptor.configurable) Reflect.deleteProperty(target, key);
  }
}

function installDOMExceptionWrapper(native: Function, nativePrototype: object): Function {
  const nativeNameGetter = accessorGetter(nativePrototype, "name");
  const nativeMessageGetter = accessorGetter(nativePrototype, "message");
  const nativeCodeGetter = accessorGetter(nativePrototype, "code");

  defineAccessor(nativePrototype, "name", function (this: unknown): unknown {
    const record = readDOMExceptionRecord(this);
    return record === undefined
      ? callNativeAccessor(nativeNameGetter, nativePrototype, this)
      : record.name;
  });
  defineAccessor(nativePrototype, "message", function (this: unknown): unknown {
    const record = readDOMExceptionRecord(this);
    return record === undefined
      ? callNativeAccessor(nativeMessageGetter, nativePrototype, this)
      : record.message;
  });
  defineAccessor(nativePrototype, "code", function (this: unknown): unknown {
    const record = readDOMExceptionRecord(this);
    if (record === undefined) {
      return callNativeAccessor(nativeCodeGetter, nativePrototype, this);
    }
    return DOM_EXCEPTION_LEGACY_CODES[record.name] ?? 0;
  });

  const ownToString = Object.getOwnPropertyDescriptor(nativePrototype, "toString");
  if (ownToString && ownToString.configurable) {
    Reflect.deleteProperty(nativePrototype, "toString");
  }

  const wrapper = function DOMException(
    this: unknown,
    message: unknown = "",
    name: unknown = "Error",
  ): unknown {
    if (new.target === undefined) throw new TypeError("Illegal constructor");
    const messageString = toDOMString(message);
    const nameString = toDOMString(name);
    const instance: unknown = Reflect.construct(native, [messageString, nameString], new.target);
    if (isObjectLike(instance)) {
      const stack = captureStack(instance);
      deleteOwnProperties(instance, ["name", "message", "code", "stack"]);
      domExceptionRecords.set(instance, { name: nameString, message: messageString });
      stackRecords.set(instance, stack);
    }
    return instance;
  };

  Object.defineProperty(wrapper, "name", {
    value: "DOMException",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapper, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapper, "prototype", {
    value: nativePrototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  const constructorDescriptor = Object.getOwnPropertyDescriptor(nativePrototype, "constructor");
  if (!constructorDescriptor || constructorDescriptor.configurable) {
    Object.defineProperty(nativePrototype, "constructor", {
      value: wrapper,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }
  markWrapped(wrapper);
  return wrapper;
}

function hostDOMExceptionNeedsPatch(native: Function, nativePrototype: object): boolean {
  const hasOwn = Object.prototype.hasOwnProperty;
  const probe: unknown = Reflect.construct(native, ["m", "SyntaxError"]);
  if (!isObjectLike(probe)) return true;
  for (const key of ["name", "message", "code", "stack"]) {
    if (hasOwn.call(probe, key)) return true;
  }
  const nameDescriptor = Object.getOwnPropertyDescriptor(nativePrototype, "name");
  if (!nameDescriptor || typeof nameDescriptor.get !== "function") return true;
  if (nameDescriptor.enumerable !== true || nameDescriptor.set !== undefined) return true;
  try {
    Reflect.apply(nameDescriptor.get, {}, []);
    return true;
  } catch {
    // A brand-checking getter rejects the empty receiver, which is what WebIDL requires.
  }
  const removed: unknown = Reflect.construct(native, ["m", "DOMStringSizeError"]);
  if (!isObjectLike(removed) || Reflect.get(removed, "code") !== 0) return true;
  return hasOwn.call(nativePrototype, "toString");
}

function interfacePrototype(
  interfaces: Readonly<Record<string, unknown>>,
  name: string,
): object | undefined {
  const constructor = interfaces[name];
  if (typeof constructor !== "function") return undefined;
  const prototype: unknown = Reflect.get(constructor, "prototype");
  return isObjectLike(prototype) ? prototype : undefined;
}

function deriveNamedPropertiesObject(targetGlobal: Record<string, unknown>): object | undefined {
  const windowConstructor = targetGlobal.Window;
  if (typeof windowConstructor !== "function") return undefined;
  const prototype: unknown = Reflect.get(windowConstructor, "prototype");
  if (!isObjectLike(prototype)) return undefined;
  const parent = Object.getPrototypeOf(prototype);
  if (!isObjectLike(parent) || parent === Object.prototype) return undefined;
  if (typeof EventTarget === "function" && parent === EventTarget.prototype) return undefined;
  return parent;
}

function hasCorrectClassString(prototype: object, tag: string): boolean {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, Symbol.toStringTag);
  return (
    descriptor !== undefined &&
    descriptor.value === tag &&
    descriptor.writable === false &&
    descriptor.enumerable === false &&
    descriptor.configurable === true
  );
}

function patchBlobClassString(targetGlobal: Record<string, unknown>): void {
  const blob = targetGlobal.Blob;
  if (typeof blob !== "function") return;
  const prototype: unknown = Reflect.get(blob, "prototype");
  if (!isObjectLike(prototype) || hasCorrectClassString(prototype, "Blob")) return;
  defineClassString(prototype, "Blob");
}

function patchURLSearchParamsIterator(targetGlobal: Record<string, unknown>): void {
  const searchParams = targetGlobal.URLSearchParams;
  if (typeof searchParams !== "function") return;
  const instance: unknown = Reflect.construct(searchParams, []);
  if (!isObjectLike(instance)) return;
  const entries: unknown = Reflect.get(instance, "entries");
  if (typeof entries !== "function") return;
  const iterator: unknown = Reflect.apply(entries, instance, []);
  if (!isObjectLike(iterator)) return;
  const prototype = Object.getPrototypeOf(iterator);
  if (!isObjectLike(prototype) || hasCorrectClassString(prototype, "URLSearchParams Iterator")) {
    return;
  }
  defineClassString(prototype, "URLSearchParams Iterator");
}

function readNumericConstants(value: unknown): Record<string, number> | undefined {
  if (!isObjectLike(value)) return undefined;
  const constants: Record<string, number> = {};
  for (const key of Object.keys(value)) {
    const entry: unknown = Reflect.get(value, key);
    if (typeof entry === "number") constants[key] = entry;
  }
  return constants;
}

function patchNodeFilter(
  targetGlobal: Record<string, unknown>,
  options: WebIdlBindingPatchOptions,
): void {
  const existing = targetGlobal.NodeFilter;
  if (typeof existing === "function") return;
  const constants = options.nodeFilterConstants ?? readNumericConstants(existing);
  if (constants === undefined) return;
  defineGlobalProperty(
    targetGlobal,
    "NodeFilter",
    createLegacyCallbackInterface("NodeFilter", constants),
  );
}

function applyUnscopables(
  interfaces: Readonly<Record<string, unknown>>,
  name: string,
  unscopables: readonly string[],
): void {
  const prototype = interfacePrototype(interfaces, name);
  if (prototype) defineUnscopables(prototype, unscopables);
}

function patchUnscopables(
  targetGlobal: Record<string, unknown>,
  options: WebIdlBindingPatchOptions,
): void {
  const interfaces = options.interfaces ?? targetGlobal;
  applyUnscopables(interfaces, "Element", ELEMENT_UNSCOPABLES);
  applyUnscopables(interfaces, "CharacterData", CHILD_NODE_UNSCOPABLES);
  applyUnscopables(interfaces, "DocumentType", CHILD_NODE_UNSCOPABLES);
  applyUnscopables(interfaces, "Document", PARENT_NODE_UNSCOPABLES);
  applyUnscopables(interfaces, "DocumentFragment", PARENT_NODE_UNSCOPABLES);
}

function patchPutForwardsAttribute(
  prototype: object,
  attributeName: string,
  targetAttributeName: string,
): void {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, attributeName);
  if (!descriptor || typeof descriptor.get !== "function") return;
  definePutForwardsSetter(prototype, attributeName, targetAttributeName);
}

function patchPutForwards(
  targetGlobal: Record<string, unknown>,
  options: WebIdlBindingPatchOptions,
): void {
  const interfaces = options.interfaces ?? targetGlobal;
  const htmlElement = interfacePrototype(interfaces, "HTMLElement");
  if (htmlElement) patchPutForwardsAttribute(htmlElement, "style", "cssText");
  for (const name of REL_LIST_ELEMENTS) {
    const prototype = interfacePrototype(interfaces, name);
    if (prototype) patchPutForwardsAttribute(prototype, "relList", "value");
  }
}

function stripOwnHasInstance(
  targetGlobal: Record<string, unknown>,
  options: WebIdlBindingPatchOptions,
): void {
  const names = options.stripOwnHasInstanceFrom;
  if (names === undefined) return;
  const interfaces = options.interfaces ?? targetGlobal;
  for (const name of names) {
    const constructor = interfaces[name];
    if (typeof constructor !== "function") continue;
    const descriptor = Object.getOwnPropertyDescriptor(constructor, Symbol.hasInstance);
    if (descriptor && descriptor.configurable) {
      Reflect.deleteProperty(constructor, Symbol.hasInstance);
    }
  }
}

function isBufferSource(value: unknown): boolean {
  if (ArrayBuffer.isView(value)) return true;
  if (value instanceof ArrayBuffer) return true;
  return typeof SharedArrayBuffer === "function" && value instanceof SharedArrayBuffer;
}

function patchResponseConstructor(targetGlobal: Record<string, unknown>): void {
  const original = targetGlobal.Response;
  if (typeof original !== "function" || isWrappedFunction(original)) return;
  const originalPrototype: unknown = Reflect.get(original, "prototype");
  if (!isObjectLike(originalPrototype)) return;

  const wrapper = function (this: unknown, ...args: unknown[]): unknown {
    if (new.target === undefined) throw new TypeError("Illegal constructor");
    if (args.length > 0 && isBufferSource(args[0])) {
      validateBufferSource(args[0], { allowShared: false, allowResizable: false });
    }
    return Reflect.construct(original, args, new.target);
  };
  for (const key of Reflect.ownKeys(original)) {
    if (key === "name" || key === "length" || key === "prototype") continue;
    const descriptor = Object.getOwnPropertyDescriptor(original, key);
    if (descriptor) Object.defineProperty(wrapper, key, descriptor);
  }
  Object.defineProperty(wrapper, "prototype", {
    value: originalPrototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(wrapper, "name", {
    value: "Response",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapper, "length", {
    value: original.length,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const constructorDescriptor = Object.getOwnPropertyDescriptor(originalPrototype, "constructor");
  if (!constructorDescriptor || constructorDescriptor.configurable) {
    Object.defineProperty(originalPrototype, "constructor", {
      value: wrapper,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }
  markWrapped(wrapper);
  defineGlobalProperty(targetGlobal, "Response", wrapper);
}

function patchEncodeInto(targetGlobal: Record<string, unknown>): void {
  const encoder = targetGlobal.TextEncoder;
  if (typeof encoder !== "function") return;
  const prototype: unknown = Reflect.get(encoder, "prototype");
  if (!isObjectLike(prototype)) return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "encodeInto");
  if (!descriptor || typeof descriptor.value !== "function") return;
  if (isWrappedFunction(descriptor.value)) return;

  const original = descriptor.value;
  const wrapper = function (this: unknown, ...args: unknown[]): unknown {
    if (args.length >= 2) {
      validateBufferSource(args[1], {
        allowShared: true,
        allowResizable: false,
        allowDetached: true,
      });
    }
    return Reflect.apply(original, this, args);
  };
  Object.defineProperty(wrapper, "name", {
    value: "encodeInto",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapper, "length", {
    value: 2,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  markWrapped(wrapper);
  Object.defineProperty(prototype, "encodeInto", {
    value: wrapper,
    writable: descriptor.writable,
    enumerable: descriptor.enumerable,
    configurable: descriptor.configurable,
  });
}

function globalRecord(): Record<string, unknown> {
  return globalThis as Record<string, unknown>;
}

/** Installs every WebIDL binding patch on one realm's global, idempotently. */
export function installWebIdlBindingPatches(
  targetGlobal?: Record<string, unknown>,
  options: WebIdlBindingPatchOptions = {},
): void {
  const scope = targetGlobal ?? globalRecord();
  if (options.patchDOMException !== false) patchDOMException(scope);
  if (options.patchAllowResizable !== false) patchAllowResizableApis(scope);
  patchBlobClassString(scope);
  patchURLSearchParamsIterator(scope);
  const namedPropertiesObject = options.namedPropertiesObject ?? deriveNamedPropertiesObject(scope);
  if (namedPropertiesObject) defineClassString(namedPropertiesObject, "WindowProperties");
  patchNodeFilter(scope, options);
  patchUnscopables(scope, options);
  patchPutForwards(scope, options);
  stripOwnHasInstance(scope, options);
}

// Captured before any page code can override the accessors on the prototypes.
const arrayBufferResizableGetter: Accessor | undefined = accessorGetter(
  ArrayBuffer.prototype,
  "resizable",
);
const sharedArrayBufferGrowableGetter: Accessor | undefined =
  typeof SharedArrayBuffer === "function"
    ? accessorGetter(SharedArrayBuffer.prototype, "growable")
    : undefined;

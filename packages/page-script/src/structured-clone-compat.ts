// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Owns page structuredClone: one table of special types and one iterative graph walk.
// Encode reads each property once into a copy, then the copy is cloned natively; decode runs
// only when a special type was encoded.

import { getBlobMimeType, setBlobMimeType } from "./mime-type.ts";

type CloneFunction = (value: unknown, options?: unknown) => unknown;
type Getter = (this: object) => unknown;

export interface StructuredCloneHooks {
  isDomNode?(value: object): boolean;
  isBridged?(value: object): boolean;
  bridgeEverMinted?(): boolean;
}

interface CloneState {
  readonly target: object;
  readonly specials: readonly SpecialType[];
  readonly tagKey: string;
  readonly portIndexes: Map<object, number> | null;
  readonly keyIds: Map<CryptoKey, number>;
  readonly keys: Map<number, CryptoKey>;
  readonly clones: Map<number, CryptoKey>;
  readonly hooks: StructuredCloneHooks | undefined;
  readonly bridgedActive: boolean;
  readonly nativeValues: WeakMap<object, boolean>;
  revivedPorts: readonly object[];
  foundSpecial: boolean;
}

interface SpecialType {
  match(node: object, state: CloneState): boolean;
  encode(node: object, state: CloneState): Record<string, unknown>;
  decode(record: Record<string, unknown>, state: CloneState): unknown;
}

interface Installed {
  readonly target: object;
  readonly previous: CloneFunction;
  specials: SpecialType[];
  hooks?: StructuredCloneHooks;
}

const installedByTarget = new WeakMap<object, Installed>();
const CRYPTO_KEY_CLONE_MAP = new WeakMap<object, CryptoKey>();
const CRYPTO_KEY_GETTERS = ["type", "extractable", "algorithm", "usages"] as const;
const POINT_NAMES = ["x", "y", "z", "w"] as const;
const RECT_NAMES = ["x", "y", "width", "height"] as const;
const QUAD_NAMES = ["p1", "p2", "p3", "p4"] as const;
const MATRIX_2D_NAMES = ["a", "b", "c", "d", "e", "f"] as const;
const MATRIX_3D_NAMES = [
  "m11",
  "m12",
  "m13",
  "m14",
  "m21",
  "m22",
  "m23",
  "m24",
  "m31",
  "m32",
  "m33",
  "m34",
  "m41",
  "m42",
  "m43",
  "m44",
] as const;
const MATRIX_NAMES = ["is2D", ...MATRIX_2D_NAMES, ...MATRIX_3D_NAMES] as const;
const NATIVE_CLONE_TAGS = new Set([
  "[object Blob]",
  "[object SharedArrayBuffer]",
  "[object Number]",
  "[object String]",
  "[object Boolean]",
  "[object BigInt]",
  "[object Symbol]",
  "[object Promise]",
  "[object WeakMap]",
  "[object WeakSet]",
  "[object URL]",
  "[object URLSearchParams]",
]);

function randomTag(): string {
  const bytes = new Uint8Array(16);
  try {
    const cryptoObject: unknown = Reflect.get(globalThis, "crypto");
    const getRandomValues: unknown =
      typeof cryptoObject === "object" && cryptoObject !== null
        ? Reflect.get(cryptoObject, "getRandomValues")
        : undefined;
    if (typeof getRandomValues !== "function") throw new Error("getRandomValues unavailable");
    Reflect.apply(getRandomValues, cryptoObject, [bytes]);
  } catch {
    for (let index = 0; index < bytes.length; index++) {
      bytes[index] = Math.floor(Math.random() * 256);
    }
  }
  return `__ks_sc_${Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

function prototypeOf(ctor: unknown): object | null {
  if (typeof ctor !== "function") return null;
  const prototype: unknown = Reflect.get(ctor, "prototype");
  return typeof prototype === "object" && prototype !== null ? prototype : null;
}

function isInstanceOf(value: unknown, ctor: unknown): boolean {
  return (
    typeof ctor === "function" &&
    value !== null &&
    (typeof value === "object" || typeof value === "function") &&
    value instanceof ctor
  );
}

function captureGetters(ctor: unknown, names: readonly string[]): Record<string, Getter | null> {
  const getters: Record<string, Getter | null> = {};
  const prototype = prototypeOf(ctor);
  for (const name of names) {
    const descriptor =
      prototype === null ? undefined : Object.getOwnPropertyDescriptor(prototype, name);
    getters[name] = typeof descriptor?.get === "function" ? descriptor.get : null;
  }
  return getters;
}

function readMember(getters: Record<string, Getter | null>, node: object, name: string): unknown {
  const getter = getters[name] ?? null;
  return getter === null ? Reflect.get(node, name) : getter.call(node);
}

function readNames(
  getters: Record<string, Getter | null>,
  node: object,
  names: readonly string[],
): Record<string, unknown> {
  const values: Record<string, unknown> = {};
  for (const name of names) values[name] = readMember(getters, node, name);
  return values;
}

function construct(ctor: unknown, args: unknown[]): object {
  if (typeof ctor !== "function") throw new TypeError("Constructor is not available");
  return Reflect.construct(ctor, args);
}

function isPlainRecord(node: object): boolean {
  const prototype: object | null = Object.getPrototypeOf(node);
  return prototype === Object.prototype || prototype === null;
}

function isBridgedRecord(node: object, state: CloneState): boolean {
  if (!state.bridgedActive) return false;
  const hooks = state.hooks;
  if (hooks?.isBridged?.(node) !== true) return false;
  const prototype = Object.getPrototypeOf(node);
  return prototype === null || hooks.isBridged(prototype) === true;
}

function isNativeCloneValue(node: object, state: CloneState): boolean {
  const cached = state.nativeValues.get(node);
  if (cached !== undefined) return cached;
  const native =
    ArrayBuffer.isView(node) ||
    node instanceof Date ||
    node instanceof RegExp ||
    node instanceof Error ||
    node instanceof ArrayBuffer ||
    NATIVE_CLONE_TAGS.has(Object.prototype.toString.call(node));
  state.nativeValues.set(node, native);
  return native;
}

// A WebIDL platform object without serialization steps is not cloneable. Its prototype carries
// the interface's Symbol.toStringTag, so it does not read as a plain object.
// https://html.spec.whatwg.org/#structuredserializeinternal
function isPlatformObject(node: object): boolean {
  return Object.prototype.toString.call(node) !== "[object Object]";
}

function isDomNodeValue(node: object, hooks: StructuredCloneHooks | undefined): boolean {
  if (hooks?.isDomNode !== undefined) {
    return hooks.isDomNode(node) && typeof Reflect.get(node, "nodeType") === "number";
  }
  const prototype = Object.getPrototypeOf(node);
  if (prototype === null || !("nodeType" in prototype)) return false;
  return typeof Reflect.get(node, "nodeType") === "number";
}

function domException(target: object, message: string, name: string): Error {
  const ctor: unknown = Reflect.get(target, "DOMException");
  if (typeof ctor === "function") return Reflect.construct(ctor, [message, name]) as Error;
  const error = new Error(message);
  error.name = name;
  return error;
}

function addSpecial(
  specials: SpecialType[],
  match: SpecialType["match"],
  encode: SpecialType["encode"],
  decode: SpecialType["decode"],
): void {
  specials.push({ match, encode, decode });
}

function addGeometry(target: object, specials: SpecialType[]): void {
  const valueTypes = [
    ["DOMPoint", "DOMPointReadOnly", POINT_NAMES],
    ["DOMPointReadOnly", "DOMPointReadOnly", POINT_NAMES],
    ["DOMRect", "DOMRectReadOnly", RECT_NAMES],
    ["DOMRectReadOnly", "DOMRectReadOnly", RECT_NAMES],
  ] as const;
  for (const [ctorName, getterCtorName, names] of valueTypes) {
    const ctor: unknown = Reflect.get(target, ctorName);
    if (typeof ctor !== "function") continue;
    const getters = captureGetters(Reflect.get(target, getterCtorName), names);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, ctor),
      (node) => readNames(getters, node, names),
      (record) =>
        construct(
          ctor,
          names.map((name) => record[name]),
        ),
    );
  }
  const quadCtor: unknown = Reflect.get(target, "DOMQuad");
  if (typeof quadCtor === "function") {
    const quadGetters = captureGetters(quadCtor, QUAD_NAMES);
    const pointGetters = captureGetters(Reflect.get(target, "DOMPointReadOnly"), POINT_NAMES);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, quadCtor),
      (node) => {
        const values: Record<string, unknown> = {};
        for (const name of QUAD_NAMES) {
          const point = readMember(quadGetters, node, name);
          values[name] =
            point !== null && typeof point === "object"
              ? readNames(pointGetters, point, POINT_NAMES)
              : { x: 0, y: 0, z: 0, w: 1 };
        }
        return values;
      },
      (record) => construct(quadCtor, [record.p1, record.p2, record.p3, record.p4]),
    );
  }
  for (const ctorName of ["DOMMatrix", "DOMMatrixReadOnly"] as const) {
    const ctor: unknown = Reflect.get(target, ctorName);
    if (typeof ctor !== "function") continue;
    const getters = captureGetters(Reflect.get(target, "DOMMatrixReadOnly"), MATRIX_NAMES);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, ctor),
      (node) => {
        const is2D = readMember(getters, node, "is2D") === true;
        const names = is2D ? MATRIX_2D_NAMES : MATRIX_3D_NAMES;
        return { is2D, v: names.map((name) => readMember(getters, node, name)) };
      },
      (record) => construct(ctor, [record.v]),
    );
  }
}

function addFileAndBlob(target: object, specials: SpecialType[]): void {
  const fileCtor: unknown = Reflect.get(target, "File");
  const blobCtor: unknown = Reflect.get(target, "Blob");
  const blobGetters = captureGetters(blobCtor, ["type", "size"]);
  const blobPrototype = prototypeOf(blobCtor);
  const blobSlice: unknown =
    blobPrototype === null ? undefined : Reflect.get(blobPrototype, "slice");
  if (typeof fileCtor === "function") {
    const fileGetters = captureGetters(fileCtor, ["name", "lastModified"]);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, fileCtor),
      (node) => {
        const size = Number(readMember(blobGetters, node, "size"));
        const backing =
          typeof blobSlice === "function" ? Reflect.apply(blobSlice, node, [0, size, ""]) : node;
        return {
          blob: backing,
          name: readMember(fileGetters, node, "name"),
          lastModified: readMember(fileGetters, node, "lastModified"),
          type: getBlobMimeType(node) ?? readMember(blobGetters, node, "type"),
        };
      },
      (record, state) => {
        const file = construct(Reflect.get(state.target, "File"), [
          [record.blob],
          record.name,
          { type: record.type, lastModified: record.lastModified },
        ]);
        setBlobMimeType(file, String(record.type ?? ""));
        return file;
      },
    );
  }
  if (typeof blobCtor === "function") {
    addSpecial(
      specials,
      (node) => getBlobMimeType(node) !== undefined && isInstanceOf(node, blobCtor),
      (node) => ({ blob: node, type: getBlobMimeType(node) }),
      (record, state) => {
        const blob = record.blob;
        if (blob === null || typeof blob !== "object") {
          throw domException(state.target, "Blob could not be cloned", "DataCloneError");
        }
        setBlobMimeType(blob, String(record.type ?? ""));
        return blob;
      },
    );
  }
}

function isCryptoKeyLike(value: unknown, ctor: unknown): value is CryptoKey {
  if (typeof value !== "object" || value === null) return false;
  if (CRYPTO_KEY_CLONE_MAP.has(value)) return true;
  if (typeof ctor !== "function")
    return Object.prototype.toString.call(value) === "[object CryptoKey]";
  try {
    return value instanceof ctor;
  } catch {
    return false;
  }
}

function createClonedCryptoKey(nativeKey: CryptoKey, prototype: object): CryptoKey {
  const clone = Object.create(prototype) as CryptoKey;
  const native = unwrapCryptoKey(nativeKey);
  CRYPTO_KEY_CLONE_MAP.set(clone, native);
  // Some hosts keep the members as own data properties instead of prototype accessors.
  for (const name of CRYPTO_KEY_GETTERS) {
    Object.defineProperty(clone, name, {
      get: (): unknown => Reflect.get(native, name),
      enumerable: true,
      configurable: false,
    });
  }
  return clone;
}

export function unwrapCryptoKey<T>(value: T): T {
  if (typeof value !== "object" || value === null) return value;
  const nativeKey = CRYPTO_KEY_CLONE_MAP.get(value);
  return nativeKey === undefined ? value : (nativeKey as T);
}

function addRealmTypes(target: object, specials: SpecialType[]): void {
  const exceptionCtor: unknown = Reflect.get(target, "DOMException");
  if (typeof exceptionCtor === "function") {
    const getters = captureGetters(exceptionCtor, ["name", "message"]);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, exceptionCtor),
      (node) => ({
        name: readMember(getters, node, "name"),
        message: readMember(getters, node, "message"),
      }),
      (record) => construct(exceptionCtor, [record.message, record.name]),
    );
  }
  const portCtor: unknown = Reflect.get(target, "MessagePort");
  if (typeof portCtor === "function") {
    addSpecial(
      specials,
      (node, state) => isInstanceOf(node, portCtor) && state.portIndexes?.has(node) === true,
      (node, state) => ({ index: state.portIndexes?.get(node) ?? -1 }),
      (record, state) => {
        const port =
          typeof record.index === "number" ? state.revivedPorts[record.index] : undefined;
        if (port === undefined) {
          throw domException(state.target, "MessagePort is already detached", "DataCloneError");
        }
        return port;
      },
    );
  }
  const cryptoKeyCtor: unknown = Reflect.get(target, "CryptoKey");
  if (
    typeof cryptoKeyCtor === "function" ||
    typeof Reflect.get(globalThis, "CryptoKey") === "function"
  ) {
    addSpecial(
      specials,
      (node) => isCryptoKeyLike(node, cryptoKeyCtor),
      (node, state) => {
        const key = unwrapCryptoKey(node as CryptoKey);
        let id = state.keyIds.get(key);
        if (id === undefined) {
          id = state.keys.size;
          state.keyIds.set(key, id);
          state.keys.set(id, key);
        }
        return { id };
      },
      (record, state) => {
        const id = record.id;
        if (typeof id !== "number") {
          throw domException(state.target, "CryptoKey could not be cloned.", "DataCloneError");
        }
        const existing = state.clones.get(id);
        if (existing !== undefined) return existing;
        const nativeKey = state.keys.get(id);
        if (nativeKey === undefined) {
          throw domException(state.target, "CryptoKey could not be cloned.", "DataCloneError");
        }
        const prototype = prototypeOf(Reflect.get(state.target, "CryptoKey"));
        const clone = createClonedCryptoKey(
          nativeKey,
          prototype ?? Object.getPrototypeOf(nativeKey),
        );
        state.clones.set(id, clone);
        return clone;
      },
    );
  }
  const imageDataCtor: unknown = Reflect.get(target, "ImageData");
  if (typeof imageDataCtor === "function") {
    const getters = captureGetters(imageDataCtor, ["data", "width", "height", "colorSpace"]);
    addSpecial(
      specials,
      (node) => isInstanceOf(node, imageDataCtor),
      (node) => ({
        data: readMember(getters, node, "data"),
        width: readMember(getters, node, "width"),
        height: readMember(getters, node, "height"),
        colorSpace: readMember(getters, node, "colorSpace") ?? "srgb",
      }),
      (record) =>
        construct(imageDataCtor, [
          record.data,
          record.width,
          record.height,
          { colorSpace: record.colorSpace },
        ]),
    );
  }
}

function buildSpecials(target: object): SpecialType[] {
  const specials: SpecialType[] = [];
  addGeometry(target, specials);
  addFileAndBlob(target, specials);
  addRealmTypes(target, specials);
  return specials;
}

function matchSpecial(value: object, state: CloneState): number {
  for (let index = 0; index < state.specials.length; index++) {
    if (state.specials[index]?.match(value, state) === true) return index;
  }
  return -1;
}

function createState(installed: Installed, portIndexes: Map<object, number> | null): CloneState {
  const hooks = installed.hooks;
  return {
    target: installed.target,
    specials: installed.specials,
    tagKey: randomTag(),
    portIndexes,
    keyIds: new Map(),
    keys: new Map(),
    clones: new Map(),
    hooks,
    bridgedActive: hooks?.isBridged !== undefined && (hooks.bridgeEverMinted?.() ?? true),
    nativeValues: new WeakMap(),
    revivedPorts: [],
    foundSpecial: false,
  };
}

function needsWalk(value: unknown, state: CloneState): boolean {
  if (value === null || typeof value !== "object") return false;
  if (Array.isArray(value) || value instanceof Map || value instanceof Set) return true;
  if (isPlainRecord(value) || isBridgedRecord(value, state)) return true;
  if (isDomNodeValue(value, state.hooks)) return true;
  if (matchSpecial(value, state) !== -1) return true;
  return !isNativeCloneValue(value, state);
}

type EncodeFrame =
  | { kind: "record"; source: object; target: object; keys: string[]; index: number }
  | {
      kind: "map";
      target: Map<unknown, unknown>;
      entries: Array<[unknown, unknown]>;
      index: number;
      keyDone: boolean;
      key?: unknown;
    }
  | { kind: "set"; target: Set<unknown>; items: unknown[]; index: number };

function encodeGraph(root: unknown, state: CloneState): unknown {
  const memo = new WeakMap<object, unknown>();
  const stack: EncodeFrame[] = [];
  const pushRecord = (source: object, target: object): void => {
    stack.push({ kind: "record", source, target, keys: Object.keys(source), index: 0 });
  };
  const convert = (value: unknown): unknown => {
    if (value === null || typeof value !== "object") return value;
    const cached = memo.get(value);
    if (cached !== undefined) return cached;
    if (Array.isArray(value)) {
      const copy = new Array(value.length);
      memo.set(value, copy);
      pushRecord(value, copy);
      return copy;
    }
    if (isPlainRecord(value) || isBridgedRecord(value, state)) {
      const copy: Record<string, unknown> = {};
      memo.set(value, copy);
      pushRecord(value, copy);
      return copy;
    }
    if (isDomNodeValue(value, state.hooks)) {
      throw domException(state.target, "Node object could not be cloned.", "DataCloneError");
    }
    const index = matchSpecial(value, state);
    if (index !== -1) {
      const record = state.specials[index]?.encode(value, state) ?? {};
      memo.set(value, record);
      state.foundSpecial = true;
      Object.defineProperty(record, state.tagKey, {
        value: index,
        writable: true,
        enumerable: true,
        configurable: true,
      });
      return record;
    }
    // A value bridged in from the host realm (a native builtin or engine object) goes to the
    // native clone as it is: the native clone throws DataCloneError for what it cannot take,
    // instead of a copy that silently loses the object's kind or its entries.
    if (state.bridgedActive && state.hooks?.isBridged?.(value) === true) return value;
    if (value instanceof Map) {
      const copy = new Map<unknown, unknown>();
      memo.set(value, copy);
      stack.push({
        kind: "map",
        target: copy,
        entries: [...value],
        index: 0,
        keyDone: false,
      });
      return copy;
    }
    if (value instanceof Set) {
      const copy = new Set<unknown>();
      memo.set(value, copy);
      stack.push({ kind: "set", target: copy, items: [...value], index: 0 });
      return copy;
    }
    if (isNativeCloneValue(value, state)) return value;
    if (isPlatformObject(value)) {
      throw domException(state.target, "The object could not be cloned.", "DataCloneError");
    }
    const copy: Record<string, unknown> = {};
    memo.set(value, copy);
    pushRecord(value, copy);
    return copy;
  };
  const result = convert(root);
  while (stack.length > 0) {
    const frame = stack[stack.length - 1];
    if (frame === undefined) break;
    if (frame.kind === "record") {
      if (frame.index >= frame.keys.length) {
        stack.pop();
        continue;
      }
      const key = frame.keys[frame.index++] ?? "";
      const child = convert(Reflect.get(frame.source, key));
      Object.defineProperty(frame.target, key, {
        value: child,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    } else if (frame.kind === "map") {
      if (frame.index >= frame.entries.length) {
        stack.pop();
        continue;
      }
      const entry = frame.entries[frame.index];
      if (entry === undefined) {
        stack.pop();
        continue;
      }
      if (!frame.keyDone) {
        frame.key = convert(entry[0]);
        frame.keyDone = true;
      } else {
        const item = convert(entry[1]);
        frame.target.set(frame.key, item);
        frame.key = undefined;
        frame.keyDone = false;
        frame.index++;
      }
    } else {
      if (frame.index >= frame.items.length) {
        stack.pop();
        continue;
      }
      const item = frame.items[frame.index++] ?? undefined;
      frame.target.add(convert(item));
    }
  }
  return result;
}

function decodeGraph(root: unknown, state: CloneState): unknown {
  const memo = new WeakMap<object, unknown>();
  const frames: Array<{ node: object; kind: "record" | "map" | "set" }> = [];
  const revive = (value: unknown): unknown => {
    if (value === null || typeof value !== "object") return value;
    const cached = memo.get(value);
    if (cached !== undefined) return cached;
    if (isPlainRecord(value) && Object.prototype.hasOwnProperty.call(value, state.tagKey)) {
      const index: unknown = Reflect.get(value, state.tagKey);
      const special = typeof index === "number" ? state.specials[index] : undefined;
      if (special !== undefined) {
        const revived = special.decode(value as Record<string, unknown>, state);
        memo.set(value, revived);
        return revived;
      }
    }
    if (
      Array.isArray(value) ||
      value instanceof Map ||
      value instanceof Set ||
      isPlainRecord(value)
    ) {
      memo.set(value, value);
      const kind = value instanceof Map ? "map" : value instanceof Set ? "set" : "record";
      frames.push({ node: value, kind });
      return value;
    }
    return value;
  };
  const result = revive(root);
  while (frames.length > 0) {
    const frame = frames.pop();
    if (frame === undefined) break;
    if (frame.kind === "map") {
      const map = frame.node as Map<unknown, unknown>;
      const entries = [...map];
      map.clear();
      for (const [key, item] of entries) map.set(revive(key), revive(item));
    } else if (frame.kind === "set") {
      const set = frame.node as Set<unknown>;
      const items = [...set];
      set.clear();
      for (const item of items) set.add(revive(item));
    } else {
      for (const key of Object.keys(frame.node)) {
        Object.defineProperty(frame.node, key, {
          value: revive(Reflect.get(frame.node, key)),
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
    }
  }
  return result;
}

function readTransferItems(options: unknown): object[] | null {
  if (options === undefined) return [];
  if (options === null || (typeof options !== "object" && typeof options !== "function")) {
    return null;
  }
  const transfer: unknown = Reflect.get(options, "transfer");
  if (transfer === undefined) return [];
  if (transfer === null || (typeof transfer !== "object" && typeof transfer !== "function")) {
    return null;
  }
  const iterator: unknown = Reflect.get(transfer, Symbol.iterator);
  if (typeof iterator !== "function") return null;
  const items: object[] = [];
  for (const item of transfer as Iterable<unknown>) {
    if (typeof item !== "object" || item === null) {
      throw new TypeError("The provided value is not of type 'object'.");
    }
    items.push(item);
  }
  return items;
}

function planTransfer(
  target: object,
  transfer: readonly object[],
): { ports: object[]; buffers: object[] } {
  const seen = new Set<object>();
  const ports: object[] = [];
  const buffers: object[] = [];
  const portCtor: unknown = Reflect.get(target, "MessagePort");
  const bufferCtor: unknown = Reflect.get(target, "ArrayBuffer");
  for (const item of transfer) {
    if (seen.has(item)) {
      throw domException(target, "Duplicate transferable in transfer list", "DataCloneError");
    }
    seen.add(item);
    if (isInstanceOf(item, portCtor)) ports.push(item);
    else if (isInstanceOf(item, bufferCtor)) buffers.push(item);
    else throw domException(target, "Value is not transferable", "DataCloneError");
  }
  return { ports, buffers };
}

function isDetachedPort(port: object): boolean {
  return Reflect.get(port, "_closed") === true || Reflect.get(port, "_detached") === true;
}

function transferPort(port: object): object {
  const transfer: unknown = Reflect.get(port, "__ksTransfer");
  return typeof transfer === "function" ? (Reflect.apply(transfer, port, []) as object) : port;
}

function cloneValue(
  installed: Installed,
  value: unknown,
  transfer: readonly object[],
): { value: unknown; ports: readonly object[] } {
  const { ports, buffers } = planTransfer(installed.target, transfer);
  const portIndexes = new Map<object, number>();
  for (const [index, port] of ports.entries()) portIndexes.set(port, index);
  const state = createState(installed, ports.length > 0 ? portIndexes : null);
  if (transfer.length === 0 && !needsWalk(value, state)) {
    return { value: installed.previous(value), ports: [] };
  }
  const encoded = encodeGraph(value, state);
  for (const buffer of buffers) {
    if (Reflect.get(buffer, "detached") === true) {
      throw domException(installed.target, "ArrayBuffer is already detached", "DataCloneError");
    }
  }
  for (const port of ports) {
    if (isDetachedPort(port)) {
      throw domException(installed.target, "MessagePort is already detached", "DataCloneError");
    }
  }
  const cloned =
    buffers.length > 0
      ? installed.previous(encoded, { transfer: buffers })
      : installed.previous(encoded);
  const revived = ports.map(transferPort);
  state.revivedPorts = revived;
  return { value: state.foundSpecial ? decodeGraph(cloned, state) : cloned, ports: revived };
}

function runClone(installed: Installed, value: unknown, options: unknown): unknown {
  const transfer = readTransferItems(options);
  if (transfer === null) return installed.previous(value, options);
  return cloneValue(installed, value, transfer).value;
}

/**
 * Installs or refreshes the page structuredClone wrapper on target. Later installs rebuild the
 * special-type table from the realm's constructors, so constructors installed later are picked up.
 */
export function installStructuredCloneCompat(target: object, hooks?: StructuredCloneHooks): void {
  const existing = installedByTarget.get(target);
  if (existing !== undefined) {
    existing.specials = buildSpecials(target);
    if (hooks !== undefined) existing.hooks = hooks;
    return;
  }
  const current: unknown = Reflect.get(target, "structuredClone");
  if (typeof current !== "function") return;
  const installed: Installed = {
    target,
    // The native function throws when its receiver is any object other than the global.
    previous: (current as CloneFunction).bind(undefined),
    specials: buildSpecials(target),
    hooks,
  };
  installedByTarget.set(target, installed);
  const wrapper = function structuredClone(value: unknown, options?: unknown): unknown {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'structuredClone': 1 argument required, but only 0 present.",
      );
    }
    return runClone(installed, value, options);
  };
  try {
    Object.defineProperty(target, "structuredClone", {
      value: wrapper,
      writable: true,
      configurable: true,
    });
  } catch {
    Reflect.set(target, "structuredClone", wrapper);
  }
}

/** Clones a window.postMessage payload with its transfer list and returns the revived ports. */
export function cloneWithTransfer(
  target: object,
  message: unknown,
  transfer: readonly object[],
): { value: unknown; ports: readonly object[] } {
  const installed = installedByTarget.get(target);
  if (installed === undefined) throw new TypeError("structuredClone is not available");
  return cloneValue(installed, message, transfer);
}

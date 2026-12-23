// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebMessaging and structuredClone compatibility patches for the page realm.

import { getBlobMimeType, setBlobMimeType } from "./mime-type.ts";
import { state } from "./state.ts";

const INSTALLED = Symbol.for("kitesurf.webMessagingCompat");
const MAX_SCAN_NODES = 100_000;
const EMPTY_PORTS: readonly unknown[] = Object.freeze([]);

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
const EXCEPTION_NAMES = ["name", "message"] as const;
const FILE_NAMES = ["name", "lastModified"] as const;
const BLOB_NAMES = ["type", "size"] as const;

type RealmGlobal = Record<PropertyKey, unknown>;
type Callable = (...args: unknown[]) => unknown;
type Getter = (this: object) => unknown;
type MemberGetters = Readonly<Record<string, Getter | undefined>>;
type MemberMethod = (this: object, ...args: unknown[]) => unknown;
type TaskQueue = (task: () => void) => void;

/** The realm the patches install into and the hooks they need from it. */
export interface WebMessagingCompatEnv {
  /** Target global object (globalThis in page-script or a test realm object). */
  readonly global: RealmGlobal;
  /** The Window instance whose postMessage should be enhanced (defaults to global.window). */
  readonly window?: object | null;
  /** Returns the current document origin ("null" when opaque). */
  readonly getOrigin?: () => string;
  /** Task scheduler for window.postMessage delivery; defaults to a captured setTimeout. */
  readonly queueTask?: (task: () => void) => void;
  /** Blob MIME WeakMap accessors; defaults to the ./mime-type.ts helpers. */
  readonly blobMime?: BlobMimeAccess;
}

interface BlobMimeAccess {
  get(blob: object): string | undefined;
  set(blob: object, mimeType: string): void;
}

interface CloneConstructors {
  readonly DOMPoint: unknown;
  readonly DOMPointReadOnly: unknown;
  readonly DOMRect: unknown;
  readonly DOMRectReadOnly: unknown;
  readonly DOMQuad: unknown;
  readonly DOMMatrix: unknown;
  readonly DOMMatrixReadOnly: unknown;
  readonly DOMException: unknown;
  readonly File: unknown;
  readonly Blob: unknown;
  readonly ArrayBuffer: unknown;
}

interface CloneGetters {
  readonly point: MemberGetters;
  readonly rect: MemberGetters;
  readonly quad: MemberGetters;
  readonly matrix: MemberGetters;
  readonly exception: MemberGetters;
  readonly file: MemberGetters;
  readonly blob: MemberGetters;
  readonly blobSlice: MemberMethod | null;
}

interface CompatContext {
  readonly env: WebMessagingCompatEnv;
  readonly blobMime: BlobMimeAccess;
  readonly constructors: CloneConstructors;
  readonly getters: CloneGetters;
  readonly frozenPorts: WeakMap<object, readonly unknown[]>;
  readonly userActivations: WeakMap<object, unknown>;
  readonly undefinedDataEvents: WeakSet<object>;
  readonly queueTask: TaskQueue;
  readonly getOrigin: () => string;
  previousClone: Callable;
}

interface SerializedMessage {
  readonly value: unknown;
  readonly ports: readonly object[];
}

interface PostMessageCall {
  readonly message: unknown;
  readonly targetOrigin: string;
  readonly transfer: object[];
}

type GeometryKind =
  | "DOMPoint"
  | "DOMPointReadOnly"
  | "DOMRect"
  | "DOMRectReadOnly"
  | "DOMQuad"
  | "DOMMatrix"
  | "DOMMatrixReadOnly";

let tagNonce = 0;

function nextTagKey(): string {
  tagNonce += 1;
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
      return `__ks_sc_${tagNonce}_${hex}`;
    }
  } catch {
    /* fall back when crypto.getRandomValues is unavailable */
  }
  return `__ks_sc_${tagNonce}_${Math.random().toString(36).slice(2)}_${Math.random().toString(36).slice(2)}`;
}

function callableOf(value: unknown): Callable | null {
  return typeof value === "function" ? (value as Callable) : null;
}

function prototypeOf(ctor: unknown): object | null {
  if (typeof ctor !== "function") return null;
  const prototype: unknown = Reflect.get(ctor, "prototype");
  return typeof prototype === "object" && prototype !== null ? prototype : null;
}

function isInstanceOf(value: unknown, ctor: unknown): boolean {
  if (typeof ctor !== "function") return false;
  if (value === null || (typeof value !== "object" && typeof value !== "function")) return false;
  return value instanceof ctor;
}

function construct(ctor: unknown, args: unknown[]): object {
  if (typeof ctor !== "function") throw new TypeError("Constructor is not available");
  const instance: object = Reflect.construct(ctor, args);
  return instance;
}

function captureGetters(ctor: unknown, names: readonly string[]): MemberGetters {
  const prototype = prototypeOf(ctor);
  const getters: Record<string, Getter> = {};
  if (prototype === null) return getters;
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    const getter = descriptor?.get;
    if (typeof getter === "function") getters[name] = getter;
  }
  return getters;
}

function captureMethod(ctor: unknown, name: string): MemberMethod | null {
  const prototype = prototypeOf(ctor);
  if (prototype === null) return null;
  const value = Reflect.get(prototype, name);
  return typeof value === "function" ? (value as MemberMethod) : null;
}

function readMember(getters: MemberGetters, target: object, name: string): unknown {
  const getter = getters[name];
  return getter === undefined ? Reflect.get(target, name) : getter.call(target);
}

function isPlainRecord(node: object): boolean {
  const prototype: object | null = Object.getPrototypeOf(node);
  return prototype === Object.prototype || prototype === null;
}

function setGlobal(target: RealmGlobal, name: string, value: unknown): void {
  try {
    Object.defineProperty(target, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {
    Reflect.set(target, name, value);
  }
}

function createDomException(ctx: CompatContext, message: string, name: string): Error {
  const ctor = ctx.env.global.DOMException;
  if (typeof ctor === "function") {
    const exception: Error = Reflect.construct(ctor, [message, name]);
    return exception;
  }
  const error = new Error(message);
  error.name = name;
  return error;
}

function defaultOrigin(env: WebMessagingCompatEnv): () => string {
  return (): string => {
    const win = env.window;
    if (win === null || win === undefined) return "null";
    const location = Reflect.get(win, "location");
    if (location === null || typeof location !== "object") return "null";
    const origin = Reflect.get(location, "origin");
    return origin === undefined ? "null" : String(origin);
  };
}

function defaultQueue(env: WebMessagingCompatEnv): TaskQueue {
  const captured = callableOf(env.global.setTimeout);
  return (task: () => void): void => {
    if (captured !== null) captured(task, 0);
    else setTimeout(task, 0);
  };
}

function isMessagePort(ctx: CompatContext, value: unknown): value is object {
  return isInstanceOf(value, ctx.env.global.MessagePort);
}

function isArrayBuffer(ctx: CompatContext, value: object): boolean {
  return isInstanceOf(value, ctx.constructors.ArrayBuffer);
}

function isDetachedPort(port: object): boolean {
  return Reflect.get(port, "_closed") === true || Reflect.get(port, "_detached") === true;
}

function transferPort(port: object): object {
  const transfer: unknown = Reflect.get(port, "__ksTransfer");
  if (typeof transfer !== "function") return port;
  const revived: object = Reflect.apply(transfer, port, []);
  return revived;
}

function isExtendedCloneable(ctx: CompatContext, node: object): boolean {
  const ctors = ctx.constructors;
  if (isInstanceOf(node, ctors.DOMPoint)) return true;
  if (isInstanceOf(node, ctors.DOMPointReadOnly)) return true;
  if (isInstanceOf(node, ctors.DOMRect)) return true;
  if (isInstanceOf(node, ctors.DOMRectReadOnly)) return true;
  if (isInstanceOf(node, ctors.DOMQuad)) return true;
  if (isInstanceOf(node, ctors.DOMMatrix)) return true;
  if (isInstanceOf(node, ctors.DOMMatrixReadOnly)) return true;
  if (isInstanceOf(node, ctors.DOMException)) return true;
  if (isInstanceOf(node, ctors.File)) return true;
  if (isInstanceOf(node, ctors.Blob)) return ctx.blobMime.get(node) !== undefined;
  return false;
}

function classifyGeometry(ctx: CompatContext, node: object): GeometryKind | null {
  const ctors = ctx.constructors;
  if (isInstanceOf(node, ctors.DOMPoint)) return "DOMPoint";
  if (isInstanceOf(node, ctors.DOMPointReadOnly)) return "DOMPointReadOnly";
  if (isInstanceOf(node, ctors.DOMRect)) return "DOMRect";
  if (isInstanceOf(node, ctors.DOMRectReadOnly)) return "DOMRectReadOnly";
  if (isInstanceOf(node, ctors.DOMQuad)) return "DOMQuad";
  if (isInstanceOf(node, ctors.DOMMatrix)) return "DOMMatrix";
  if (isInstanceOf(node, ctors.DOMMatrixReadOnly)) return "DOMMatrixReadOnly";
  return null;
}

// Returns true when an own enumerable accessor is encountered so `needsCompatEncoding` falls
// back to the compat encoder (which reads each property once without double-invoking getters).
function collectScanChildren(node: object, stack: unknown[]): boolean {
  if (Array.isArray(node)) {
    for (let index = 0; index < node.length; index++) {
      const descriptor = Object.getOwnPropertyDescriptor(node, index);
      if (descriptor === undefined) continue;
      if ("value" in descriptor) stack.push(descriptor.value);
      else return true;
    }
    return false;
  }
  if (node instanceof Map) {
    for (const [key, value] of node) {
      stack.push(key);
      stack.push(value);
    }
    return false;
  }
  if (node instanceof Set) {
    for (const value of node) stack.push(value);
    return false;
  }
  if (!isPlainRecord(node)) return false;
  for (const key of Object.keys(node)) {
    const descriptor = Object.getOwnPropertyDescriptor(node, key);
    if (descriptor === undefined) continue;
    if ("value" in descriptor) stack.push(descriptor.value);
    else return true;
  }
  return false;
}

function needsCompatEncoding(ctx: CompatContext, value: unknown): boolean {
  if (value === null || typeof value !== "object") return false;
  const seen = new WeakSet<object>();
  const stack: unknown[] = [value];
  let budget = MAX_SCAN_NODES;
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === null || typeof node !== "object") continue;
    if (seen.has(node)) continue;
    seen.add(node);
    if (budget-- <= 0) return true;
    if (isExtendedCloneable(ctx, node)) return true;
    if (collectScanChildren(node, stack)) return true;
  }
  return false;
}

function pointValues(ctx: CompatContext, node: object): Record<string, unknown> {
  return {
    x: readMember(ctx.getters.point, node, "x"),
    y: readMember(ctx.getters.point, node, "y"),
    z: readMember(ctx.getters.point, node, "z"),
    w: readMember(ctx.getters.point, node, "w"),
  };
}

function quadValues(ctx: CompatContext, node: object): Record<string, unknown> {
  const values: Record<string, unknown> = {};
  for (const name of QUAD_NAMES) {
    const point = readMember(ctx.getters.quad, node, name);
    values[name] =
      point !== null && typeof point === "object"
        ? pointValues(ctx, point)
        : { x: 0, y: 0, z: 0, w: 1 };
  }
  return values;
}

function matrixValues(ctx: CompatContext, node: object): Record<string, unknown> {
  const is2D = readMember(ctx.getters.matrix, node, "is2D") === true;
  const names: readonly string[] = is2D ? MATRIX_2D_NAMES : MATRIX_3D_NAMES;
  const values: unknown[] = [];
  for (const name of names) values.push(readMember(ctx.getters.matrix, node, name));
  return { is2D, v: values };
}

function encodeRecord(
  ctx: CompatContext,
  node: object,
  tagKey: string,
): Record<string, unknown> | null {
  const kind = classifyGeometry(ctx, node);
  if (kind !== null) {
    const record: Record<string, unknown> = { [tagKey]: kind };
    if (kind === "DOMPoint" || kind === "DOMPointReadOnly") {
      Object.assign(record, pointValues(ctx, node));
    } else if (kind === "DOMRect" || kind === "DOMRectReadOnly") {
      record.x = readMember(ctx.getters.rect, node, "x");
      record.y = readMember(ctx.getters.rect, node, "y");
      record.width = readMember(ctx.getters.rect, node, "width");
      record.height = readMember(ctx.getters.rect, node, "height");
    } else if (kind === "DOMQuad") {
      Object.assign(record, quadValues(ctx, node));
    } else {
      Object.assign(record, matrixValues(ctx, node));
    }
    return record;
  }
  if (isInstanceOf(node, ctx.constructors.DOMException)) {
    return {
      [tagKey]: "DOMException",
      name: readMember(ctx.getters.exception, node, "name"),
      message: readMember(ctx.getters.exception, node, "message"),
    };
  }
  if (isInstanceOf(node, ctx.constructors.File)) {
    const size = Number(readMember(ctx.getters.blob, node, "size"));
    const slice = ctx.getters.blobSlice;
    const backing: unknown = slice === null ? node : slice.call(node, 0, size, "");
    return {
      [tagKey]: "File",
      blob: backing,
      name: readMember(ctx.getters.file, node, "name"),
      lastModified: readMember(ctx.getters.file, node, "lastModified"),
      type: ctx.blobMime.get(node) ?? readMember(ctx.getters.blob, node, "type"),
    };
  }
  const mimeType = ctx.blobMime.get(node);
  if (mimeType !== undefined && isInstanceOf(node, ctx.constructors.Blob)) {
    return { [tagKey]: "Blob", blob: node, type: mimeType };
  }
  return null;
}

function encodeValue(
  ctx: CompatContext,
  value: unknown,
  memo: WeakMap<object, unknown>,
  tagKey: string,
  ports: ReadonlyMap<object, number>,
): unknown {
  if (value === null || typeof value !== "object") return value;
  const cached = memo.get(value);
  if (cached !== undefined) return cached;
  const portIndex = ports.get(value);
  if (portIndex !== undefined) return { [tagKey]: "Port", index: portIndex };
  const record = encodeRecord(ctx, value, tagKey);
  if (record !== null) {
    memo.set(value, record);
    return record;
  }
  if (Array.isArray(value)) {
    const copy: unknown[] = new Array(value.length);
    memo.set(value, copy);
    for (const key of Object.keys(value)) {
      Object.defineProperty(copy, key, {
        value: encodeValue(ctx, Reflect.get(value, key), memo, tagKey, ports),
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    return copy;
  }
  if (value instanceof Map) {
    const copy = new Map<unknown, unknown>();
    memo.set(value, copy);
    for (const [key, item] of value) {
      copy.set(
        encodeValue(ctx, key, memo, tagKey, ports),
        encodeValue(ctx, item, memo, tagKey, ports),
      );
    }
    return copy;
  }
  if (value instanceof Set) {
    const copy = new Set<unknown>();
    memo.set(value, copy);
    for (const item of value) copy.add(encodeValue(ctx, item, memo, tagKey, ports));
    return copy;
  }
  if (!isPlainRecord(value)) return value;
  const copy: Record<string, unknown> = {};
  memo.set(value, copy);
  for (const key of Object.keys(value)) {
    Object.defineProperty(copy, key, {
      value: encodeValue(ctx, Reflect.get(value, key), memo, tagKey, ports),
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
  return copy;
}

function decodeValue(
  ctx: CompatContext,
  value: unknown,
  memo: WeakMap<object, unknown>,
  tagKey: string,
  ports: readonly object[],
): unknown {
  function revive(record: Record<string, unknown>, kind: string): object {
    switch (kind) {
      case "Port": {
        const index = record.index;
        const port = typeof index === "number" ? ports[index] : undefined;
        if (port === undefined) {
          throw createDomException(ctx, "MessagePort is already detached", "DataCloneError");
        }
        return port;
      }
      case "DOMPoint":
      case "DOMPointReadOnly": {
        const ctor =
          kind === "DOMPoint" ? ctx.constructors.DOMPoint : ctx.constructors.DOMPointReadOnly;
        return construct(ctor, [record.x, record.y, record.z, record.w]);
      }
      case "DOMRect":
      case "DOMRectReadOnly": {
        const ctor =
          kind === "DOMRect" ? ctx.constructors.DOMRect : ctx.constructors.DOMRectReadOnly;
        return construct(ctor, [record.x, record.y, record.width, record.height]);
      }
      case "DOMQuad":
        return construct(ctx.constructors.DOMQuad, [record.p1, record.p2, record.p3, record.p4]);
      case "DOMMatrix":
      case "DOMMatrixReadOnly": {
        const ctor =
          kind === "DOMMatrix" ? ctx.constructors.DOMMatrix : ctx.constructors.DOMMatrixReadOnly;
        return construct(ctor, [record.v]);
      }
      case "DOMException":
        return construct(ctx.constructors.DOMException, [record.message, record.name]);
      case "File": {
        const file = construct(ctx.constructors.File, [
          [record.blob],
          record.name,
          { type: record.type, lastModified: record.lastModified },
        ]);
        ctx.blobMime.set(file, String(record.type ?? ""));
        return file;
      }
      case "Blob": {
        const blob = record.blob;
        if (blob === null || typeof blob !== "object") {
          throw createDomException(ctx, "Blob could not be cloned", "DataCloneError");
        }
        ctx.blobMime.set(blob, String(record.type ?? ""));
        return blob;
      }
      default:
        throw createDomException(ctx, "Unknown clone record", "DataCloneError");
    }
  }

  function walk(node: unknown): unknown {
    if (node === null || typeof node !== "object") return node;
    if (memo.has(node)) return memo.get(node);
    const kind: unknown = Reflect.get(node, tagKey);
    if (typeof kind === "string") {
      const revived = revive(node as Record<string, unknown>, kind);
      memo.set(node, revived);
      return revived;
    }
    if (Array.isArray(node)) {
      memo.set(node, node);
      for (const key of Object.keys(node)) {
        Object.defineProperty(node, key, {
          value: walk(Reflect.get(node, key)),
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
      return node;
    }
    if (node instanceof Map) {
      memo.set(node, node);
      const entries = [...node];
      node.clear();
      for (const [key, item] of entries) node.set(walk(key), walk(item));
      return node;
    }
    if (node instanceof Set) {
      memo.set(node, node);
      const items = [...node];
      node.clear();
      for (const item of items) node.add(walk(item));
      return node;
    }
    if (isPlainRecord(node)) {
      memo.set(node, node);
      for (const key of Object.keys(node)) {
        Object.defineProperty(node, key, {
          value: walk(Reflect.get(node, key)),
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
      return node;
    }
    return node;
  }

  return walk(value);
}

function serializeWithTransfer(
  ctx: CompatContext,
  message: unknown,
  transfer: readonly object[],
): SerializedMessage {
  const seen = new Set<object>();
  const buffers: object[] = [];
  const ports: object[] = [];
  for (const item of transfer) {
    if (seen.has(item)) {
      throw createDomException(ctx, "Duplicate transferable in transfer list", "DataCloneError");
    }
    seen.add(item);
    if (isMessagePort(ctx, item)) {
      ports.push(item);
      continue;
    }
    if (isArrayBuffer(ctx, item)) {
      buffers.push(item);
      continue;
    }
    throw createDomException(ctx, "Value is not transferable", "DataCloneError");
  }
  // A transfer list forces the copy: it reads each getter once before native checks detachment.
  if (transfer.length === 0 && !needsCompatEncoding(ctx, message)) {
    return { value: ctx.previousClone(message), ports: [] };
  }
  const tagKey = nextTagKey();
  const portIndexes = new Map<object, number>();
  for (const [index, port] of ports.entries()) portIndexes.set(port, index);
  const encoded = encodeValue(ctx, message, new WeakMap(), tagKey, portIndexes);
  // workerd ignores an already-detached buffer in the transfer list, so the post-serialization
  // check runs here; the getters above have already run, which is the order HTML requires.
  for (const buffer of buffers) {
    if (Reflect.get(buffer, "detached") === true) {
      throw createDomException(ctx, "ArrayBuffer is already detached", "DataCloneError");
    }
  }
  const cloned =
    buffers.length > 0
      ? ctx.previousClone(encoded, { transfer: buffers })
      : ctx.previousClone(encoded);
  for (const port of ports) {
    if (isDetachedPort(port)) {
      throw createDomException(ctx, "MessagePort is already detached", "DataCloneError");
    }
  }
  const revived = ports.map(transferPort);
  return { value: decodeValue(ctx, cloned, new WeakMap(), tagKey, revived), ports: revived };
}

function readTransferItems(options: unknown): object[] | null {
  if (options === undefined) return [];
  if (options === null || (typeof options !== "object" && typeof options !== "function")) {
    return null;
  }
  const transfer = Reflect.get(options, "transfer");
  if (transfer === undefined) return [];
  if (transfer === null || (typeof transfer !== "object" && typeof transfer !== "function")) {
    return null;
  }
  const iterator = Reflect.get(transfer, Symbol.iterator);
  if (typeof iterator !== "function") return null;
  const items: object[] = [];
  for (const item of transfer) {
    if (typeof item !== "object" || item === null) {
      throw new TypeError("The provided value is not of type 'object'.");
    }
    items.push(item);
  }
  return items;
}

function installStructuredClone(ctx: CompatContext): void {
  const previous = callableOf(ctx.env.global.structuredClone);
  if (previous === null) return;
  ctx.previousClone = previous;
  const compat = function structuredClone(value: unknown, options?: unknown): unknown {
    const transfer = readTransferItems(options);
    if (transfer === null) return previous(value, options);
    if (transfer.length === 0 && (value === null || typeof value !== "object")) {
      return previous(value);
    }
    return serializeWithTransfer(ctx, value, transfer).value;
  };
  setGlobal(ctx.env.global, "structuredClone", compat);
}

function convertMessagePorts(ctx: CompatContext, raw: unknown, label: string): readonly unknown[] {
  if (raw === undefined) return EMPTY_PORTS;
  if (raw === null || (typeof raw !== "object" && typeof raw !== "function")) {
    throw new TypeError(
      `Failed to read the 'ports' property from '${label}': The provided value cannot be converted to a sequence.`,
    );
  }
  const iterator = Reflect.get(raw, Symbol.iterator);
  if (typeof iterator !== "function") {
    throw new TypeError(
      `Failed to read the 'ports' property from '${label}': The provided value cannot be converted to a sequence.`,
    );
  }
  const ports: unknown[] = [];
  for (const item of raw as Iterable<unknown>) {
    if (!isMessagePort(ctx, item)) {
      throw new TypeError(
        `Failed to read the 'ports' property from '${label}': The provided value is not of type 'MessagePort'.`,
      );
    }
    ports.push(item);
  }
  return Object.freeze(ports);
}

function validateMessageSource(ctx: CompatContext, source: unknown): unknown {
  if (source === undefined || source === null) return null;
  if (typeof source !== "object" && typeof source !== "function") {
    throw new TypeError(
      "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventSource'.",
    );
  }
  if (source === ctx.env.window || source === ctx.env.global) return source;
  if (isMessagePort(ctx, source)) return source;
  const WindowCtor = ctx.env.global.Window;
  if (isInstanceOf(source, WindowCtor)) return source;
  if (typeof Reflect.get(source, "postMessage") === "function") return source;
  throw new TypeError(
    "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventSource'.",
  );
}

function installInitMessageEvent(
  ctx: CompatContext,
  Base: unknown,
  prototype: object,
  original: Function,
): void {
  const compat = function initMessageEvent(this: object, ...args: unknown[]): void {
    if (!isInstanceOf(this, Base)) throw new TypeError("Illegal invocation");
    if (args.length < 1) {
      throw new TypeError(
        "Failed to execute 'initMessageEvent' on 'MessageEvent': 1 argument required, but only 0 present.",
      );
    }
    const ports = convertMessagePorts(ctx, args[7], "initMessageEvent");
    Reflect.apply(original, this, args);
    if (Reflect.get(this, "eventPhase") === 0) ctx.frozenPorts.set(this, ports);
  };
  Object.defineProperty(compat, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "initMessageEvent");
  if (descriptor === undefined) return;
  Object.defineProperty(prototype, "initMessageEvent", { ...descriptor, value: compat });
}

function installMessageEventPrototype(ctx: CompatContext, Base: unknown, prototype: object): void {
  const dataDescriptor = Object.getOwnPropertyDescriptor(prototype, "data");
  const originalData = dataDescriptor?.get ?? null;
  if (originalData !== null) {
    Object.defineProperty(prototype, "data", {
      get: function data(this: object): unknown {
        if (ctx.undefinedDataEvents.has(this)) return undefined;
        return originalData.call(this);
      },
      set: undefined,
      enumerable: true,
      configurable: true,
    });
  }
  const portsDescriptor = Object.getOwnPropertyDescriptor(prototype, "ports");
  const originalPorts = portsDescriptor?.get ?? null;
  Object.defineProperty(prototype, "ports", {
    get: function ports(this: object): readonly unknown[] {
      const frozen = ctx.frozenPorts.get(this);
      if (frozen !== undefined) return frozen;
      if (originalPorts !== null) return originalPorts.call(this);
      throw new TypeError("Illegal invocation");
    },
    set: undefined,
    enumerable: true,
    configurable: true,
  });
  Object.defineProperty(prototype, "userActivation", {
    get: function userActivation(this: object): unknown {
      if (!isInstanceOf(this, Base)) throw new TypeError("Illegal invocation");
      return ctx.userActivations.get(this) ?? null;
    },
    set: undefined,
    enumerable: true,
    configurable: true,
  });
  const originalInit: unknown = Reflect.get(prototype, "initMessageEvent");
  if (typeof originalInit === "function") {
    installInitMessageEvent(ctx, Base, prototype, originalInit);
  }
}

function installMessageEvent(ctx: CompatContext): void {
  const Base = ctx.env.global.MessageEvent;
  if (typeof Base !== "function") return;
  const prototype = prototypeOf(Base);
  if (prototype === null) return;
  installMessageEventPrototype(ctx, Base, prototype);
  const wrapped = new Proxy(Base, {
    construct(target, args, newTarget): object {
      if (args.length < 1) {
        throw new TypeError(
          "Failed to construct 'MessageEvent': 1 argument required, but only 0 present.",
        );
      }
      const init = args[1];
      if (
        init !== undefined &&
        init !== null &&
        typeof init !== "object" &&
        typeof init !== "function"
      ) {
        throw new TypeError(
          "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventInit'.",
        );
      }
      const initSource = init ?? {};
      const bubbles = Reflect.get(initSource, "bubbles");
      const cancelable = Reflect.get(initSource, "cancelable");
      const composed = Reflect.get(initSource, "composed");
      const data = Reflect.get(initSource, "data");
      const origin = Reflect.get(initSource, "origin");
      const lastEventId = Reflect.get(initSource, "lastEventId");
      const source = validateMessageSource(ctx, Reflect.get(initSource, "source"));
      const ports = convertMessagePorts(ctx, Reflect.get(initSource, "ports"), "MessageEventInit");
      const userActivation = Reflect.get(initSource, "userActivation");
      const dictionary = {
        bubbles,
        cancelable,
        composed,
        data,
        origin,
        lastEventId,
        source,
        ports,
      };
      const event: object = Reflect.construct(target, [args[0], dictionary], newTarget);
      ctx.frozenPorts.set(event, ports);
      ctx.userActivations.set(event, userActivation ?? null);
      return event;
    },
  });
  Object.defineProperty(prototype, "constructor", {
    value: wrapped,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapped, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(wrapped, "name", {
    value: "MessageEvent",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  setGlobal(ctx.env.global, "MessageEvent", wrapped);
}

function checkTargetOrigin(ctx: CompatContext, raw: unknown): string {
  const origin = raw === undefined ? "/" : String(raw);
  if (origin === "*" || origin === "/") return origin;
  try {
    const parsed = new URL(origin);
    return parsed.origin;
  } catch {
    throw createDomException(
      ctx,
      `Failed to execute 'postMessage' on 'Window': Invalid target origin '${origin}'.`,
      "SyntaxError",
    );
  }
}

function convertTransfer(ctx: CompatContext, raw: unknown): object[] {
  if (raw === undefined) return [];
  if (raw === null || (typeof raw !== "object" && typeof raw !== "function")) {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
    );
  }
  const iterator = Reflect.get(raw, Symbol.iterator);
  if (typeof iterator !== "function") {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
    );
  }
  const items: object[] = [];
  for (const item of raw as Iterable<unknown>) {
    if (typeof item !== "object" || item === null) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'Window': The provided value is not of type 'object'.",
      );
    }
    items.push(item);
  }
  return items;
}

function parsePostMessageArgs(ctx: CompatContext, args: readonly unknown[]): PostMessageCall {
  if (args.length === 0) {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.",
    );
  }
  const second = args[1];
  const dictionary =
    args.length < 3 &&
    (second === undefined ||
      second === null ||
      typeof second === "object" ||
      typeof second === "function");
  const options = second ?? {};
  const rawOrigin = dictionary ? Reflect.get(options, "targetOrigin") : second;
  const rawTransfer = dictionary ? Reflect.get(options, "transfer") : args[2];
  return {
    message: args[0],
    targetOrigin: checkTargetOrigin(ctx, rawOrigin),
    transfer: convertTransfer(ctx, rawTransfer),
  };
}

function markTrusted(event: object): void {
  const descriptor = Object.getOwnPropertyDescriptor(event, "isTrusted");
  if (descriptor !== undefined && descriptor.configurable === false) return;
  try {
    Object.defineProperty(event, "isTrusted", {
      value: true,
      enumerable: true,
      configurable: false,
    });
  } catch {}
}

function dispatchTrusted(target: object, event: object): void {
  try {
    Reflect.apply(state.dispatchTrustedEvent, undefined, [target, event]);
    return;
  } catch {
    const fallback = callableOf(Reflect.get(target, "dispatchEvent"));
    if (fallback !== null) fallback.call(target, event);
  }
}

function deliverMessage(
  ctx: CompatContext,
  win: object,
  origin: string,
  data: unknown,
  ports: readonly object[],
): void {
  const Ctor = ctx.env.global.MessageEvent;
  if (typeof Ctor !== "function") return;
  const event: object = Reflect.construct(Ctor, ["message", { data, origin, source: win, ports }]);
  if (data === undefined) ctx.undefinedDataEvents.add(event);
  markTrusted(event);
  dispatchTrusted(win, event);
}

function installWindowPostMessage(ctx: CompatContext): void {
  const win = ctx.env.window;
  if (win === null || win === undefined) return;
  if (typeof Reflect.get(win, "postMessage") !== "function") return;
  const compat = function postMessage(this: unknown, ...args: unknown[]): void {
    const call = parsePostMessageArgs(ctx, args);
    const serialized = serializeWithTransfer(ctx, call.message, call.transfer);
    const origin = ctx.getOrigin();
    if (call.targetOrigin !== "*" && call.targetOrigin !== "/" && call.targetOrigin !== origin) {
      return;
    }
    const data = serialized.value;
    const ports = serialized.ports;
    ctx.queueTask((): void => {
      deliverMessage(ctx, win, origin, data, ports);
    });
  };
  Object.defineProperty(compat, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Reflect.set(win, "postMessage", compat);
  if (ctx.env.global !== win) Reflect.set(ctx.env.global, "postMessage", compat);
}

function portTransferItems(args: readonly unknown[]): unknown[] {
  const options = args[1];
  if (options === undefined || options === null) return [];
  if (typeof options !== "object" && typeof options !== "function") return [];
  const iterator = Reflect.get(options, Symbol.iterator);
  if (typeof iterator === "function") return Array.from(options as Iterable<unknown>);
  const transfer = Reflect.get(options, "transfer");
  if (transfer === undefined || transfer === null) return [];
  if (typeof transfer !== "object" && typeof transfer !== "function") return [];
  const transferIterator = Reflect.get(transfer, Symbol.iterator);
  if (typeof transferIterator !== "function") return [];
  return Array.from(transfer as Iterable<unknown>);
}

function installPortPostMessage(ctx: CompatContext): void {
  const prototype = prototypeOf(ctx.env.global.MessagePort);
  if (prototype === null) return;
  const native: unknown = Reflect.get(prototype, "postMessage");
  if (typeof native !== "function") return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "postMessage");
  if (descriptor === undefined) return;
  const compat = function postMessage(this: unknown, ...args: unknown[]): void {
    if (!isMessagePort(ctx, this)) {
      Reflect.apply(native, this, args);
      return;
    }
    const closed = Reflect.get(this, "_closed") === true || Reflect.get(this, "_detached") === true;
    if (!closed) {
      Reflect.apply(native, this, args);
      return;
    }
    // The closed port still validates and serializes, then drops the message before
    // transferring its ports, so the detach step is repeated here.
    Reflect.apply(native, this, args);
    for (const item of portTransferItems(args)) {
      if (isMessagePort(ctx, item) && !isDetachedPort(item)) transferPort(item);
    }
  };
  Object.defineProperty(compat, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(prototype, "postMessage", { ...descriptor, value: compat });
}

/** Installs the WebMessaging and structuredClone patches for one realm: MessageEvent validation
 * and userActivation, geometry/DOMException/File/Blob cloning, MessagePort transfer,
 * window.postMessage delivery, and closed-port detachment. Idempotent per target global. */
export function installWebMessagingCompat(env: WebMessagingCompatEnv): void {
  if (Reflect.get(env.global, INSTALLED) === true) return;
  const constructors: CloneConstructors = {
    DOMPoint: env.global.DOMPoint,
    DOMPointReadOnly: env.global.DOMPointReadOnly,
    DOMRect: env.global.DOMRect,
    DOMRectReadOnly: env.global.DOMRectReadOnly,
    DOMQuad: env.global.DOMQuad,
    DOMMatrix: env.global.DOMMatrix,
    DOMMatrixReadOnly: env.global.DOMMatrixReadOnly,
    DOMException: env.global.DOMException,
    File: env.global.File,
    Blob: env.global.Blob,
    ArrayBuffer: env.global.ArrayBuffer,
  };
  const getters: CloneGetters = {
    point: captureGetters(constructors.DOMPointReadOnly, POINT_NAMES),
    rect: captureGetters(constructors.DOMRectReadOnly, RECT_NAMES),
    quad: captureGetters(constructors.DOMQuad, QUAD_NAMES),
    matrix: captureGetters(constructors.DOMMatrixReadOnly, MATRIX_NAMES),
    exception: captureGetters(constructors.DOMException, EXCEPTION_NAMES),
    file: captureGetters(constructors.File, FILE_NAMES),
    blob: captureGetters(constructors.Blob, BLOB_NAMES),
    blobSlice: captureMethod(constructors.Blob, "slice"),
  };
  const ctx: CompatContext = {
    env,
    blobMime: env.blobMime ?? { get: getBlobMimeType, set: setBlobMimeType },
    constructors,
    getters,
    frozenPorts: new WeakMap(),
    userActivations: new WeakMap(),
    undefinedDataEvents: new WeakSet(),
    queueTask: env.queueTask ?? defaultQueue(env),
    getOrigin: env.getOrigin ?? defaultOrigin(env),
    previousClone: (): unknown => {
      throw new TypeError("structuredClone is not available");
    },
  };
  installMessageEvent(ctx);
  installStructuredClone(ctx);
  installWindowPostMessage(ctx);
  installPortPostMessage(ctx);
  Reflect.set(env.global, INSTALLED, true);
}

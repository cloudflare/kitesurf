// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// File API shims shared by Window (page-script) and DedicatedWorker (worker-script).

import {
  extractMimeCharset,
  getBlobMimeType,
  normalizeBlobType,
  setBlobMimeType,
} from "./mime-type.ts";
import { ksEventCtors, ksGlobal, ksGlobalByKey, state } from "./state.ts";

type BlobPartValue = Blob | ArrayBuffer | ArrayBufferView | string;
type BufferBytesBridge = (value: unknown) => Uint8Array | undefined;
type FileReaderMode = "text" | "arrayBuffer" | "dataURL" | "binaryString";
type EventLike = { preventDefault(): void };
type ShimEventTarget = InstanceType<typeof ksGlobal.EventTarget>;

interface EventTargetLike {
  addEventListener(type: string, listener: (event: EventLike) => void): void;
  removeEventListener(type: string, listener: (event: EventLike) => void): void;
}

type HandlerSlot = { fn: object; wrapper: (this: EventTargetLike, event: EventLike) => void };

interface ParsedBlobOptions {
  endings: "transparent" | "native";
  type: string;
}

interface ParsedFileOptions extends ParsedBlobOptions {
  lastModified?: number;
}

interface FileReaderState {
  readyState: number;
  result: string | ArrayBuffer | null;
  error: Error | null;
  gen: number;
}

interface ProgressDetail {
  lengthComputable: boolean;
  loaded: number;
  total: number;
}

const NativeTextDecoder = ksGlobal.TextDecoder;
const BINARY_STRING_CHUNK = 32 * 1024;
const FILE_READER_EMPTY = 0;
const FILE_READER_LOADING = 1;
const FILE_READER_DONE = 2;
const eventHandlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();

// IDL event handler attributes: the handler is a listener added when first set, so dispatch runs
// it in registration order with target and currentTarget set. [LegacyTreatNonObjectAsNull] keeps
// a non-callable object in the slot, which then does nothing when the event fires.
export function defineEventHandlerAttributes(
  brand: abstract new (...args: never[]) => EventTargetLike,
  types: readonly string[],
): void {
  for (const type of types) {
    Object.defineProperty(brand.prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: unknown): object | null {
        if (!(this instanceof brand)) throw new TypeError("Illegal invocation");
        return eventHandlerSlots.get(this)?.get(type)?.fn ?? null;
      },
      set(this: unknown, value: unknown): void {
        if (!(this instanceof brand)) throw new TypeError("Illegal invocation");
        let slots = eventHandlerSlots.get(this);
        const slot = slots?.get(type);
        if (!isObjectLike(value)) {
          if (slot) {
            slots?.delete(type);
            this.removeEventListener(type, slot.wrapper);
          }
          return;
        }
        if (slot) {
          slot.fn = value;
          return;
        }
        if (!slots) {
          slots = new Map();
          eventHandlerSlots.set(this, slots);
        }
        const wrapper = function (this: EventTargetLike, event: EventLike): void {
          const fn = eventHandlerSlots.get(this)?.get(type)?.fn;
          if (typeof fn !== "function") return;
          if (Reflect.apply(fn, this, [event]) === false) event.preventDefault();
        };
        slots.set(type, { fn: value, wrapper });
        this.addEventListener(type, wrapper);
      },
    });
  }
}

function isObjectLike(value: unknown): value is object {
  return value !== null && (typeof value === "object" || typeof value === "function");
}

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// WebIDL USVString: replace lone UTF-16 surrogates with U+FFFD while preserving valid pairs.
function toUsvString(input: string): string {
  const len = input.length;
  let result = "";
  let sliceStart = 0;
  for (let i = 0; i < len; i++) {
    const code = input.charCodeAt(i);
    if (code < 0xd800 || code > 0xdfff) continue;
    if (code <= 0xdbff && i + 1 < len) {
      const next = input.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        i++;
        continue;
      }
    }
    result += input.slice(sliceStart, i) + "\ufffd";
    sliceStart = i + 1;
  }
  return sliceStart === 0 ? input : result + input.slice(sliceStart);
}

function toNumberChecked(value: unknown): number {
  if (typeof value === "symbol" || typeof value === "bigint") {
    throw new TypeError("Cannot convert value to a number");
  }
  return Number(value);
}

// WebIDL `long long` conversion (truncate toward zero, NaN/Infinity -> 0, wrap mod 2^64).
function toWebIdlLongLong(value: unknown): number {
  const num = toNumberChecked(value);
  if (!Number.isFinite(num) || num === 0) return 0;
  const truncated = Math.trunc(num);
  if (truncated >= -Number.MAX_SAFE_INTEGER && truncated <= Number.MAX_SAFE_INTEGER) {
    return truncated === 0 ? 0 : truncated;
  }
  return Number(BigInt.asIntN(64, BigInt(truncated)));
}

// WebIDL `[Clamp] long long` conversion (round ties to even, clamp extremes).
function clampLongLong(value: unknown): number {
  const num = toNumberChecked(value);
  if (Number.isNaN(num)) return 0;
  if (num <= -Number.MAX_SAFE_INTEGER) return -Number.MAX_SAFE_INTEGER;
  if (num >= Number.MAX_SAFE_INTEGER) return Number.MAX_SAFE_INTEGER;
  const floor = Math.floor(num);
  const diff = num - floor;
  if (diff < 0.5) return floor === 0 ? 0 : floor;
  if (diff > 0.5) return floor + 1 === 0 ? 0 : floor + 1;
  const rounded = floor % 2 === 0 ? floor : floor + 1;
  return rounded === 0 ? 0 : rounded;
}

function convertBlobPart(
  item: unknown,
  nativeBlob: typeof Blob,
  bridgeBufferBytes?: BufferBytesBridge,
): BlobPartValue {
  if (item instanceof nativeBlob) return item;
  if (item instanceof ArrayBuffer) {
    return item.detached ? new Uint8Array(0) : item;
  }
  if (ArrayBuffer.isView(item)) {
    if (item.buffer instanceof ArrayBuffer && item.buffer.detached) {
      return new Uint8Array(0);
    }
    return item;
  }
  if (bridgeBufferBytes && isObjectLike(item)) {
    const bridged = bridgeBufferBytes(item);
    if (bridged !== undefined) return bridged;
  }
  return toUsvString(toDomString(item));
}

// WebIDL `sequence<BlobPart>`: iterate via @@iterator and convert each element before advancing.
function convertBlobParts(
  input: unknown,
  ctorName: string,
  nativeBlob: typeof Blob,
  bridgeBufferBytes?: BufferBytesBridge,
): BlobPartValue[] {
  if (!isObjectLike(input)) {
    throw new TypeError(
      `Failed to construct '${ctorName}': The provided value cannot be converted to a sequence.`,
    );
  }
  const iterMethod: unknown = Reflect.get(input, Symbol.iterator, input);
  if (typeof iterMethod !== "function") {
    throw new TypeError(
      `Failed to construct '${ctorName}': The object must have a callable @@iterator property.`,
    );
  }
  const iterator: unknown = Reflect.apply(iterMethod, input, []);
  if (!isObjectLike(iterator)) {
    throw new TypeError(`Failed to construct '${ctorName}': Iterator is not an object.`);
  }
  const nextMethod: unknown = Reflect.get(iterator, "next", iterator);
  if (typeof nextMethod !== "function") {
    throw new TypeError(`Failed to construct '${ctorName}': Iterator has no callable next method.`);
  }
  const parts: BlobPartValue[] = [];
  let done = false;
  while (!done) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (!isObjectLike(step)) {
      throw new TypeError(`Failed to construct '${ctorName}': Iterator result is not an object.`);
    }
    done = Boolean(Reflect.get(step, "done", step));
    if (!done) {
      parts.push(convertBlobPart(Reflect.get(step, "value", step), nativeBlob, bridgeBufferBytes));
    }
  }
  return parts;
}

function parseEndings(rawEndings: unknown, ctorName: string): "transparent" | "native" {
  if (rawEndings === undefined) return "transparent";
  const endings = toDomString(rawEndings);
  if (endings === "transparent" || endings === "native") return endings;
  throw new TypeError(
    `Failed to construct '${ctorName}': The provided value '${endings}' is not a valid enum value of type EndingType.`,
  );
}

function parseBlobOptions(options: unknown, ctorName: string): ParsedBlobOptions {
  if (options === undefined || options === null) {
    return { endings: "transparent", type: "" };
  }
  if (!isObjectLike(options)) {
    throw new TypeError(`Failed to construct '${ctorName}': parameter 2 is not an object.`);
  }
  // WebIDL dictionary members are read in lexicographic order: endings, then type.
  const endings = parseEndings(Reflect.get(options, "endings", options), ctorName);
  const rawType: unknown = Reflect.get(options, "type", options);
  const type = rawType === undefined ? "" : normalizeBlobType(toDomString(rawType));
  return { endings, type };
}

function parseFileOptions(options: unknown): ParsedFileOptions {
  if (options === undefined || options === null) {
    return { endings: "transparent", type: "" };
  }
  if (!isObjectLike(options)) {
    throw new TypeError("Failed to construct 'File': parameter 3 is not an object.");
  }
  // WebIDL dictionary members are read in lexicographic order: endings, lastModified, type.
  const endings = parseEndings(Reflect.get(options, "endings", options), "File");
  const rawLastModified: unknown = Reflect.get(options, "lastModified", options);
  const lastModified =
    rawLastModified === undefined ? undefined : toWebIdlLongLong(rawLastModified);
  const rawType: unknown = Reflect.get(options, "type", options);
  const type = rawType === undefined ? "" : normalizeBlobType(toDomString(rawType));
  if (lastModified !== undefined) {
    return { endings, lastModified, type };
  }
  return { endings, type };
}

function definePrototypeConstructor(prototype: object, ctor: object, interfaceName: string): void {
  try {
    Object.defineProperty(prototype, "constructor", {
      value: ctor,
      configurable: true,
      writable: true,
    });
  } catch (error) {
    console.warn("[kitesurf-blob] failed to set prototype constructor", {
      interfaceName,
      error,
    });
  }
}

export function installBlobShim(bridgeBufferBytes?: BufferBytesBridge): void {
  const nativeBlob = ksGlobal.Blob;
  if (typeof nativeBlob !== "function") return;
  const nativeFile = ksGlobal.File;

  for (const ctor of [nativeBlob, nativeFile]) {
    if (typeof ctor !== "function") continue;
    const descriptor = Object.getOwnPropertyDescriptor(ctor.prototype, "type");
    const getType = descriptor?.get;
    if (getType && descriptor?.configurable) {
      Object.defineProperty(ctor.prototype, "type", {
        ...descriptor,
        get(this: object): string {
          const mimeType = getBlobMimeType(this);
          if (mimeType !== undefined) return mimeType;
          return normalizeBlobType(String(Reflect.apply(getType, this, [])));
        },
      });
    }
  }

  const nativeSlice = nativeBlob.prototype.slice;
  const sliceDescriptor = Object.getOwnPropertyDescriptor(nativeBlob.prototype, "slice");
  if (sliceDescriptor?.configurable && typeof nativeSlice === "function") {
    Object.defineProperty(nativeBlob.prototype, "slice", {
      ...sliceDescriptor,
      value: function slice(
        this: Blob,
        start: unknown = undefined,
        end: unknown = undefined,
        contentType: unknown = undefined,
      ): Blob {
        if (!(this instanceof nativeBlob)) {
          throw new TypeError("Illegal invocation");
        }
        const clampedStart = start === undefined ? undefined : clampLongLong(start);
        const clampedEnd = end === undefined ? undefined : clampLongLong(end);
        const normalizedType =
          contentType === undefined ? "" : normalizeBlobType(toDomString(contentType));
        const sliced: Blob = Reflect.apply(nativeSlice, this, [
          clampedStart,
          clampedEnd,
          normalizedType,
        ]);
        setBlobMimeType(sliced, normalizedType);
        return sliced;
      },
    });
  }

  const nativeArrayBuffer = nativeBlob.prototype.arrayBuffer;
  const textDescriptor = Object.getOwnPropertyDescriptor(nativeBlob.prototype, "text");
  if (textDescriptor?.configurable && typeof nativeArrayBuffer === "function") {
    Object.defineProperty(nativeBlob.prototype, "text", {
      ...textDescriptor,
      value: async function text(this: Blob): Promise<string> {
        const buffer: ArrayBuffer = await Reflect.apply(nativeArrayBuffer, this, []);
        return new NativeTextDecoder("utf-8").decode(buffer);
      },
    });
  }

  const blobProxy = new Proxy(nativeBlob, {
    construct(target, args, newTarget): Blob {
      const parts =
        args.length >= 1 && args[0] !== undefined
          ? convertBlobParts(args[0], "Blob", nativeBlob, bridgeBufferBytes)
          : [];
      const options = parseBlobOptions(args[1], "Blob");
      const instance: Blob = Reflect.construct(target, [parts, options], newTarget);
      setBlobMimeType(instance, options.type);
      return instance;
    },
  });
  definePrototypeConstructor(nativeBlob.prototype, blobProxy, "Blob");
  ksGlobalByKey["Blob"] = blobProxy;

  if (typeof nativeFile === "function") {
    const fileProxy = new Proxy(nativeFile, {
      construct(target, args, newTarget): File {
        if (args.length < 2) {
          throw new TypeError(
            `Failed to construct 'File': 2 arguments required, but only ${args.length} present.`,
          );
        }
        const parts = convertBlobParts(args[0], "File", nativeBlob, bridgeBufferBytes);
        const fileName = toUsvString(toDomString(args[1]));
        const options = parseFileOptions(args[2]);
        const instance: File = Reflect.construct(target, [parts, fileName, options], newTarget);
        setBlobMimeType(instance, options.type);
        return instance;
      },
    });
    definePrototypeConstructor(nativeFile.prototype, fileProxy, "File");
    ksGlobalByKey["File"] = fileProxy;
  }
}

function bytesToBinaryString(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += BINARY_STRING_CHUNK) {
    out += Reflect.apply(String.fromCharCode, null, bytes.subarray(i, i + BINARY_STRING_CHUNK));
  }
  return out;
}

function tryDecodeText(bytes: Uint8Array, label: string): string | null {
  try {
    return new NativeTextDecoder(label).decode(bytes);
  } catch {
    return null;
  }
}

// FileAPI readAsText decoding: BOM sniff first, then explicit encoding arg, then blob.type
// charset parameter, finally UTF-8.
function decodeBlobText(bytes: Uint8Array, encodingArg: unknown, blobType: string): string {
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return new NativeTextDecoder("utf-8").decode(bytes);
  }
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
    return new NativeTextDecoder("utf-16be").decode(bytes);
  }
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
    return new NativeTextDecoder("utf-16le").decode(bytes);
  }
  if (encodingArg !== undefined) {
    const decoded = tryDecodeText(bytes, toDomString(encodingArg));
    if (decoded !== null) return decoded;
  }
  const charset = extractMimeCharset(blobType);
  if (charset !== null) {
    const decoded = tryDecodeText(bytes, charset);
    if (decoded !== null) return decoded;
  }
  return new NativeTextDecoder("utf-8").decode(bytes);
}

function createDomException(message: string, name: string): Error {
  const ctor = ksGlobalByKey["DOMException"];
  if (typeof ctor === "function") {
    const instance: Error = Reflect.construct(ctor, [message, name]);
    return instance;
  }
  if (name === "TypeError") return new TypeError(message);
  const err = new Error(message);
  err.name = name;
  return err;
}

function formatReadResult(
  bytes: Uint8Array,
  buffer: ArrayBuffer,
  mode: FileReaderMode,
  encoding: unknown,
  blobType: string,
  encodeBase64: (data: string) => string,
): string | ArrayBuffer {
  if (mode === "arrayBuffer") return buffer;
  if (mode === "text") return decodeBlobText(bytes, encoding, blobType);
  const binary = bytesToBinaryString(bytes);
  if (mode === "binaryString") return binary;
  const mime = blobType || "application/octet-stream";
  return `data:${mime};base64,${encodeBase64(binary)}`;
}

function isReadableBlob(value: unknown): value is Blob {
  return isObjectLike(value) && typeof Reflect.get(value, "arrayBuffer", value) === "function";
}

export function installFileReader(): void {
  if (typeof ksGlobalByKey["FileReader"] === "function") return;
  const EventTargetBase = ksGlobal.EventTarget;
  // Captured at install time (after worker scope wraps setTimeout) so reads stay tracked.
  const scheduleTask = globalThis.setTimeout;
  const encodeBase64 = (data: string): string => globalThis.btoa(data);
  const states = new WeakMap<object, FileReaderState>();

  const requireState = (receiver: unknown): FileReaderState => {
    if (!isObjectLike(receiver)) throw new TypeError("Illegal invocation");
    const readerState = states.get(receiver);
    if (!readerState) throw new TypeError("Illegal invocation");
    return readerState;
  };

  const fireEvent = (target: ShimEventTarget, type: string, detail?: ProgressDetail): void => {
    const EventCtor = ksEventCtors.Event ?? ksGlobal.Event;
    let event: InstanceType<typeof EventCtor>;
    try {
      event = new EventCtor(type, { bubbles: false, cancelable: false });
      if (detail) Object.assign(event, detail);
    } catch {
      return;
    }
    try {
      target.dispatchEvent(event);
    } catch {}
  };

  const startRead = (
    reader: ShimEventTarget,
    readerState: FileReaderState,
    blob: unknown,
    mode: FileReaderMode,
    encoding: unknown,
  ): void => {
    if (readerState.readyState === FILE_READER_LOADING) {
      throw createDomException(
        "Failed to read on 'FileReader': The object is already busy reading Blobs.",
        "InvalidStateError",
      );
    }
    const readGeneration = ++readerState.gen;
    const later = (callback: () => void): void => {
      scheduleTask(() => {
        if (readerState.gen !== readGeneration) return;
        callback();
      }, 0);
    };
    if (!isReadableBlob(blob)) {
      readerState.error = createDomException("Argument is not a Blob", "TypeError");
      readerState.readyState = FILE_READER_DONE;
      queueMicrotask(() => {
        if (readerState.gen !== readGeneration) return;
        fireEvent(reader, "error");
        if (readerState.gen === readGeneration) {
          later(() => fireEvent(reader, "loadend"));
        }
      });
      return;
    }

    readerState.readyState = FILE_READER_LOADING;
    readerState.result = null;
    readerState.error = null;
    later(() => {
      fireEvent(reader, "loadstart", { lengthComputable: false, loaded: 0, total: 0 });
    });

    const blobType = typeof blob.type === "string" ? blob.type : "";
    Promise.resolve()
      .then(() => blob.arrayBuffer())
      .then((buffer: ArrayBuffer) => {
        if (readerState.gen !== readGeneration) return;
        const bytes = new Uint8Array(buffer);
        const result = formatReadResult(bytes, buffer, mode, encoding, blobType, encodeBase64);
        const detail: ProgressDetail = {
          lengthComputable: true,
          loaded: bytes.length,
          total: bytes.length,
        };
        const finishLoad = (): void => {
          later(() => {
            readerState.result = result;
            readerState.readyState = FILE_READER_DONE;
            fireEvent(reader, "load", detail);
            if (readerState.gen === readGeneration) {
              later(() => fireEvent(reader, "loadend", detail));
            }
          });
        };
        // Empty blobs fire loadstart -> load -> loadend without a progress event.
        if (bytes.length > 0) {
          later(() => {
            fireEvent(reader, "progress", detail);
            if (readerState.gen === readGeneration) finishLoad();
          });
        } else {
          finishLoad();
        }
      })
      .catch((error: unknown) => {
        if (readerState.gen !== readGeneration) return;
        later(() => {
          readerState.error = error instanceof Error ? error : new Error(String(error));
          readerState.readyState = FILE_READER_DONE;
          fireEvent(reader, "error");
          if (readerState.gen === readGeneration) {
            later(() => fireEvent(reader, "loadend"));
          }
        });
      });
  };

  class FileReaderCls extends EventTargetBase {
    constructor() {
      super();
      states.set(this, {
        readyState: FILE_READER_EMPTY,
        result: null,
        error: null,
        gen: 0,
      });
    }

    get readyState(): number {
      return requireState(this).readyState;
    }

    get result(): string | ArrayBuffer | null {
      return requireState(this).result;
    }

    get error(): Error | null {
      return requireState(this).error;
    }

    readAsText(blob: Blob, encoding: string | undefined = undefined): void {
      startRead(this, requireState(this), blob, "text", encoding);
    }

    readAsArrayBuffer(blob: Blob): void {
      startRead(this, requireState(this), blob, "arrayBuffer", undefined);
    }

    readAsDataURL(blob: Blob): void {
      startRead(this, requireState(this), blob, "dataURL", undefined);
    }

    readAsBinaryString(blob: Blob): void {
      startRead(this, requireState(this), blob, "binaryString", undefined);
    }

    abort(): void {
      const readerState = requireState(this);
      if (
        readerState.readyState === FILE_READER_EMPTY ||
        readerState.readyState === FILE_READER_DONE
      ) {
        readerState.result = null;
        return;
      }
      const abortGen = ++readerState.gen;
      readerState.readyState = FILE_READER_DONE;
      readerState.result = null;
      fireEvent(this, "abort");
      if (readerState.gen === abortGen && readerState.readyState !== FILE_READER_LOADING) {
        fireEvent(this, "loadend");
      }
    }
  }

  for (const [name, value] of [
    ["EMPTY", FILE_READER_EMPTY],
    ["LOADING", FILE_READER_LOADING],
    ["DONE", FILE_READER_DONE],
  ] as const) {
    const constantDescriptor: PropertyDescriptor = {
      value,
      writable: false,
      enumerable: true,
      configurable: false,
    };
    Object.defineProperty(FileReaderCls, name, constantDescriptor);
    Object.defineProperty(FileReaderCls.prototype, name, constantDescriptor);
  }

  for (const name of [
    "readyState",
    "result",
    "error",
    "readAsText",
    "readAsArrayBuffer",
    "readAsDataURL",
    "readAsBinaryString",
    "abort",
  ]) {
    const descriptor = Object.getOwnPropertyDescriptor(FileReaderCls.prototype, name);
    if (descriptor) {
      Object.defineProperty(FileReaderCls.prototype, name, { ...descriptor, enumerable: true });
    }
  }

  defineEventHandlerAttributes(FileReaderCls, [
    "loadstart",
    "progress",
    "load",
    "abort",
    "error",
    "loadend",
  ]);

  try {
    Object.defineProperty(FileReaderCls, "name", { value: "FileReader" });
    Object.defineProperty(FileReaderCls.prototype, Symbol.toStringTag, {
      value: "FileReader",
      writable: false,
      enumerable: false,
      configurable: true,
    });
  } catch {}

  ksGlobalByKey["FileReader"] = FileReaderCls;
}

export function installBlobUrlMethods(): void {
  const urlCtor = ksGlobal.URL;
  if (typeof urlCtor !== "function") return;
  // An opaque document's blobs carry its opaque origin, so their URLs serialize as
  // blob:null/<uuid> and no other document can resolve them.
  const blobOrigin = state.documentOrigin === "" ? "null" : state.documentOrigin;
  // Bound now, so page or worker code that replaces `crypto` cannot make blob URLs guessable.
  const cryptoObj = ksGlobal.crypto;
  const randomUUID = cryptoObj.randomUUID.bind(cryptoObj);
  try {
    Object.defineProperty(urlCtor, "createObjectURL", {
      value: function createObjectURL(blob: unknown): string {
        if (!isReadableBlob(blob)) {
          throw new TypeError("URL.createObjectURL: argument is not a Blob/MediaSource");
        }
        const url = `blob:${blobOrigin}/${randomUUID()}`;
        state.blobUrls.set(url, blob);
        return url;
      },
      writable: true,
      configurable: true,
      enumerable: true,
    });
    Object.defineProperty(urlCtor, "revokeObjectURL", {
      value: function revokeObjectURL(url: unknown): void {
        state.blobUrls.delete(toDomString(url));
      },
      writable: true,
      configurable: true,
      enumerable: true,
    });
  } catch {}
}

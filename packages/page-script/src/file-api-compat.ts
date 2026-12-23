// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs WebIDL-compatible Blob, File, and FileReader behavior over the runtime.

import { domExceptionFactory, isObjectLike, toDomString } from "@kitesurf/dom-shim/idl-install";
import { defineEventHandlerAttributes } from "./event-handler-attributes.ts";
import { normalizeBlobType, setBlobMimeType } from "./mime-type.ts";

export interface FileApiCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly EventTarget?: typeof EventTarget;
  readonly ProgressEvent?: new (
    type: string,
    init?: EventInit & { lengthComputable?: boolean; loaded?: number; total?: number },
  ) => Event;
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly queueTask?: (task: () => void) => void;
}

const INSTALLED = Symbol.for("kitesurf.fileApiCompat");
const NativeDOMException = DOMException;
const LONG_LONG_LIMIT = 9007199254740991;
const utf8Decoder = new TextDecoder("utf-8");
const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;
const ZERO_PROGRESS = { lengthComputable: false, loaded: 0, total: 0 };
const FILE_READER_EVENTS = ["loadstart", "progress", "load", "abort", "error", "loadend"];

type ReadType = "arrayBuffer" | "binaryString" | "dataURL" | "text";
type BlobPartLike = ArrayBuffer | ArrayBufferView | string | Blob;
type BlobPartCheck = (value: unknown) => value is Blob;

export function toUSVString(input: string): string {
  return input.replace(LONE_SURROGATE, "\uFFFD");
}

export function clampLongLong(value: unknown): number {
  if (typeof value === "bigint") throw new TypeError("Cannot convert a BigInt value to a number");
  const numeric = Number(value);
  if (Number.isNaN(numeric)) return 0;
  const bounded = Math.min(Math.max(numeric, -LONG_LONG_LIMIT), LONG_LONG_LIMIT);
  const floor = Math.floor(bounded);
  const fraction = bounded - floor;
  let rounded: number;
  if (fraction < 0.5) rounded = floor;
  else if (fraction > 0.5) rounded = floor + 1;
  else rounded = floor % 2 === 0 ? floor : floor + 1;
  return rounded === 0 ? 0 : rounded;
}

function toLongLong(value: unknown): number {
  if (typeof value === "bigint") throw new TypeError("Cannot convert a BigInt value to a number");
  const numeric = Number(value);
  if (!Number.isFinite(numeric) || numeric === 0) return 0;
  const truncated = Math.trunc(numeric);
  if (Math.abs(truncated) <= Number.MAX_SAFE_INTEGER) return truncated;
  return Number(BigInt.asIntN(64, BigInt(truncated)));
}

function convertBlobParts(rawParts: unknown, isBlobPart: BlobPartCheck): BlobPartLike[] {
  if (!isObjectLike(rawParts))
    throw new TypeError("Failed to construct: blobParts is not an object");
  const method = Reflect.get(rawParts, Symbol.iterator);
  if (typeof method !== "function")
    throw new TypeError("Failed to construct: blobParts is not iterable");
  const iterator: unknown = Reflect.apply(method, rawParts, []);
  if (!isObjectLike(iterator))
    throw new TypeError("Failed to construct: blobParts iterator is not an object");
  const next = Reflect.get(iterator, "next");
  if (typeof next !== "function")
    throw new TypeError("Failed to construct: blobParts iterator has no next method");
  const parts: BlobPartLike[] = [];
  for (;;) {
    const step: unknown = Reflect.apply(next, iterator, []);
    if (step === null || typeof step !== "object") {
      throw new TypeError("Failed to construct: blobParts iterator result is not an object");
    }
    if (Reflect.get(step, "done")) return parts;
    parts.push(convertBlobPart(Reflect.get(step, "value"), isBlobPart));
  }
}

// Convert each element immediately: array mutation inside toString() must be visible to the next
// iterator step (Blob-constructor.any.js pop/unshift cases).
function convertBlobPart(item: unknown, isBlobPart: BlobPartCheck): BlobPartLike {
  if (isBlobPart(item) || item instanceof ArrayBuffer || ArrayBuffer.isView(item)) return item;
  return toUSVString(toDomString(item));
}

function readBlobOptions(options: unknown, interfaceName: string, withLastModified: boolean) {
  if (options === undefined || options === null) {
    return { endings: undefined, lastModified: undefined, type: "" };
  }
  if (!isObjectLike(options)) {
    throw new TypeError(`Failed to construct '${interfaceName}': options is not an object`);
  }
  const rawEndings: unknown = Reflect.get(options, "endings");
  const endings = rawEndings === undefined ? undefined : toDomString(rawEndings);
  if (endings !== undefined && endings !== "transparent" && endings !== "native") {
    throw new TypeError(`Failed to construct '${interfaceName}': invalid endings value`);
  }
  const rawModified: unknown = withLastModified ? Reflect.get(options, "lastModified") : undefined;
  const lastModified = rawModified === undefined ? undefined : toLongLong(rawModified);
  const rawType: unknown = Reflect.get(options, "type");
  const type = rawType === undefined ? "" : normalizeBlobType(toDomString(rawType));
  return { endings, lastModified, type };
}

function defineInterface(
  interfaceObject: Function,
  base: Function,
  name: string,
  length: number,
): void {
  const prototype = Reflect.get(base, "prototype");
  Object.defineProperties(interfaceObject, {
    prototype: { value: prototype, writable: false },
    length: { value: length, configurable: true },
    name: { value: name, configurable: true },
  });
}

function createCompatConstructor(
  base: Function,
  name: "Blob" | "File",
  length: number,
  isBlobPart: BlobPartCheck,
): Function {
  const Compat = function (
    this: unknown,
    first?: unknown,
    second?: unknown,
    third?: unknown,
  ): object {
    if (!new.target) throw new TypeError(`Constructor ${name} requires 'new'`);
    if (name === "File" && arguments.length < 2) {
      throw new TypeError("Failed to construct 'File': 2 arguments required");
    }
    const parts = name === "Blob" && first === undefined ? [] : convertBlobParts(first, isBlobPart);
    const { endings, lastModified, type } = readBlobOptions(
      name === "File" ? third : second,
      name,
      name === "File",
    );
    const args: unknown[] =
      name === "File"
        ? [
            parts,
            toUSVString(toDomString(second)),
            lastModified === undefined ? { endings, type } : { endings, type, lastModified },
          ]
        : [parts, { endings, type }];
    const instance = Reflect.construct(base, args, new.target);
    setBlobMimeType(instance, type);
    return instance;
  };
  defineInterface(Compat, base, name, length);
  return Compat;
}

function installBlobPrototypeMethods(base: typeof Blob): void {
  const prototype = base.prototype;
  const sliceMethod: unknown = Reflect.get(prototype, "slice");
  const arrayBufferMethod: unknown = Reflect.get(prototype, "arrayBuffer");
  if (typeof sliceMethod !== "function" || typeof arrayBufferMethod !== "function") return;
  const slice = function slice(
    this: unknown,
    start?: unknown,
    end?: unknown,
    contentType?: unknown,
  ): Blob {
    if (!(this instanceof base)) throw new TypeError("Illegal invocation");
    const size = Number(Reflect.get(prototype, "size", this));
    const offset = (value: unknown, fallback: number): number => {
      const clamped = value === undefined ? fallback : clampLongLong(value);
      return clamped < 0 ? Math.max(size + clamped, 0) : Math.min(clamped, size);
    };
    const type = contentType === undefined ? "" : normalizeBlobType(toDomString(contentType));
    const sliced: Blob = Reflect.apply(sliceMethod, this, [
      offset(start, 0),
      offset(end, size),
      type,
    ]);
    setBlobMimeType(sliced, type);
    return sliced;
  };
  // A poisoned Object.prototype.then hijacks any JS promise resolved with an object, so the
  // native primitive-resolving text() is delegated to instead of a JS promise chain.
  const nativeText: unknown = Reflect.get(prototype, "text");
  const text = function text(this: unknown): Promise<string> {
    if (!(this instanceof base)) return Promise.reject(new TypeError("Illegal invocation"));
    if (typeof nativeText === "function" && "then" in Object.prototype) {
      return Reflect.apply(nativeText, this, []) as Promise<string>;
    }
    const buffer: Promise<ArrayBuffer> = Reflect.apply(arrayBufferMethod, this, []);
    return buffer.then((value) => utf8Decoder.decode(value));
  };
  for (const [name, value] of [
    ["slice", slice],
    ["text", text],
  ] as const) {
    Object.defineProperty(prototype, name, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
    Object.defineProperties(value, {
      length: { value: 0, configurable: true },
      name: { value: name, configurable: true },
    });
  }
}

function charsetFromType(type: string): string | null {
  const marker = /;\s*charset\s*=\s*/i.exec(type);
  if (marker === null) return null;
  let value = type.slice(marker.index + marker[0].length);
  const semicolon = value.indexOf(";");
  if (semicolon >= 0) value = value.slice(0, semicolon);
  value = value.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
  if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) value = value.slice(1, -1);
  return value === "" ? null : value;
}

function decodeTextWith(
  constructor: typeof TextDecoder,
  bytes: Uint8Array,
  encoding: string,
  type: string,
): string {
  let bom: string | null = null;
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf)
    bom = "utf-8";
  else if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) bom = "utf-16be";
  else if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) bom = "utf-16le";
  for (const label of [bom, encoding, charsetFromType(type), "utf-8"]) {
    if (label === null || label === "") continue;
    try {
      return new constructor(label).decode(bytes);
    } catch {
      // Invalid encoding label: try the next candidate.
    }
  }
  return "";
}

function toBinaryString(bytes: Uint8Array): string {
  let result = "";
  for (const byte of bytes) result += String.fromCharCode(byte);
  return result;
}

function installFileReader(
  env: FileApiCompatEnv,
  global: Record<PropertyKey, unknown>,
  isBlobPart: BlobPartCheck,
): void {
  const eventTargetBase = env.EventTarget ?? (global.EventTarget as typeof EventTarget | undefined);
  if (typeof eventTargetBase !== "function") return;
  const eventConstructor = env.ProgressEvent ?? env.global.ProgressEvent ?? env.global.Event;
  if (typeof eventConstructor !== "function") return;
  const domException = domExceptionFactory(() => env.DOMException ?? NativeDOMException);
  const queueTask =
    env.queueTask ??
    ((task: () => void): void => {
      setTimeout(task, 0);
    });
  const nativeBtoa = typeof btoa === "function" ? btoa.bind(globalThis) : null;
  const fire = (
    reader: EventTarget,
    type: string,
    init: { lengthComputable: boolean; loaded: number; total: number },
  ): void => {
    reader.dispatchEvent(
      Reflect.construct(eventConstructor, [type, { bubbles: false, cancelable: false, ...init }]),
    );
  };
  class FileReaderCompat extends eventTargetBase {
    static EMPTY = 0;
    static LOADING = 1;
    static DONE = 2;
    readyState = 0;
    result: string | ArrayBuffer | null = null;
    error: Error | null = null;
    #generation = 0;
    readAsArrayBuffer(blob: unknown): void {
      this.#read(blob, "readAsArrayBuffer", "arrayBuffer", "", arguments.length);
    }
    readAsBinaryString(blob: unknown): void {
      this.#read(blob, "readAsBinaryString", "binaryString", "", arguments.length);
    }
    readAsText(blob: unknown): void {
      this.#read(blob, "readAsText", "text", arguments[1], arguments.length);
    }
    readAsDataURL(blob: unknown): void {
      this.#read(blob, "readAsDataURL", "dataURL", "", arguments.length);
    }
    #read(
      blob: unknown,
      method: string,
      readType: ReadType,
      encoding: unknown,
      argumentCount: number,
    ): void {
      if (argumentCount < 1)
        throw new TypeError(`Failed to execute '${method}' on 'FileReader': 1 argument required`);
      if (!isBlobPart(blob)) {
        throw new TypeError(
          `Failed to execute '${method}' on 'FileReader': parameter 1 is not of type 'Blob'.`,
        );
      }
      if (this.readyState === 1) {
        throw domException(
          `Failed to execute '${method}' on 'FileReader': The object is already busy reading Blobs.`,
          "InvalidStateError",
        );
      }
      const generation = ++this.#generation;
      this.readyState = 1;
      this.result = null;
      this.error = null;
      const loadstart = { lengthComputable: true, loaded: 0, total: blob.size };
      queueMicrotask(() => {
        if (this.#generation === generation) fire(this, "loadstart", loadstart);
      });
      const fail = (error: unknown): void => {
        if (this.#generation !== generation) return;
        this.error = error instanceof Error ? error : new Error(String(error));
        this.result = null;
        this.readyState = 2;
        fire(this, "error", ZERO_PROGRESS);
        if (this.#generation === generation) fire(this, "loadend", ZERO_PROGRESS);
      };
      blob.arrayBuffer().then(
        (buffer: ArrayBuffer) => {
          if (this.#generation !== generation) return;
          const bytes = new Uint8Array(buffer);
          let result: string | ArrayBuffer;
          try {
            if (readType === "arrayBuffer") result = bytes.buffer as ArrayBuffer;
            else if (readType === "binaryString") result = toBinaryString(bytes);
            else if (readType === "dataURL") {
              const base64 = nativeBtoa === null ? "" : nativeBtoa(toBinaryString(bytes));
              result = `data:${blob.type === "" ? "application/octet-stream" : blob.type};base64,${base64}`;
            } else {
              const label =
                argumentCount >= 2 && encoding !== undefined ? toDomString(encoding) : "";
              result = decodeTextWith(TextDecoder, bytes, label, blob.type);
            }
          } catch (error) {
            fail(error);
            return;
          }
          const progress = { lengthComputable: true, loaded: bytes.length, total: blob.size };
          if (bytes.length > 0) {
            fire(this, "progress", progress);
            if (this.#generation !== generation) return;
          }
          queueTask(() => {
            if (this.#generation !== generation) return;
            this.result = result;
            this.readyState = 2;
            fire(this, "load", progress);
            if (this.#generation !== generation) return;
            // Dispatch `loadend` in a following task so promise handlers attached after `load`
            // (such as WPT EventWatcher chains) register before `loadend` arrives.
            queueTask(() => {
              if (this.#generation === generation) fire(this, "loadend", progress);
            });
          });
        },
        (error: unknown) => fail(error),
      );
    }
    abort(): void {
      if (this.readyState === 0 || this.readyState === 2) {
        this.result = null;
        return;
      }
      const abortGeneration = ++this.#generation;
      this.readyState = 2;
      this.result = null;
      fire(this, "abort", ZERO_PROGRESS);
      if (this.#generation === abortGeneration) fire(this, "loadend", ZERO_PROGRESS);
    }
  }
  defineEventHandlerAttributes({
    proto: FileReaderCompat.prototype,
    types: FILE_READER_EVENTS,
    EventTarget: eventTargetBase,
    requireReceiver: (receiver) => {
      if (!(receiver instanceof FileReaderCompat)) throw new TypeError("Illegal invocation");
      return receiver;
    },
  });
  Object.defineProperties(FileReaderCompat.prototype, {
    EMPTY: { value: 0, enumerable: true },
    LOADING: { value: 1, enumerable: true },
    DONE: { value: 2, enumerable: true },
  });
  Object.defineProperty(FileReaderCompat, "name", { value: "FileReader", configurable: true });
  global.FileReader = FileReaderCompat;
}

export function installFileApiCompat(env: FileApiCompatEnv): void {
  const global = env.global;
  if (Reflect.get(global, INSTALLED) === true) return;
  let isBlobPart: BlobPartCheck = (value): value is Blob => value instanceof Blob;
  const baseBlob = global.Blob as typeof Blob | undefined;
  if (typeof baseBlob === "function") {
    isBlobPart = (value): value is Blob => value instanceof baseBlob;
    installBlobPrototypeMethods(baseBlob);
    global.Blob = createCompatConstructor(baseBlob, "Blob", 0, isBlobPart);
  }
  const baseFile = global.File as typeof File | undefined;
  if (typeof baseFile === "function") {
    global.File = createCompatConstructor(baseFile, "File", 2, isBlobPart);
  }
  installFileReader(env, global, isBlobPart);
  Object.defineProperty(global, INSTALLED, { value: true, enumerable: false, configurable: false });
}

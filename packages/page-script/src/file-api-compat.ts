// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs WebIDL-compatible Blob, File, FileList, and FileReader behavior over the runtime:
// sequence and dictionary conversion, BOM-aware text decoding, clamped slice offsets, inherited
// FileList attributes, and the FileReader read state machine.

import { normalizeBlobType, setBlobMimeType } from "./mime-type.ts";

// ProgressEventInit is absent from the workers lib; mirror the DOM dictionary.
interface ProgressEventInit extends EventInit {
  lengthComputable?: boolean;
  loaded?: number;
  total?: number;
}

export interface FileApiCompatEnv {
  /** Target global object (globalThis in page-script or a test realm object). */
  readonly global: Record<PropertyKey, unknown>;
  /** EventTarget base class for FileReader (defaults to global.EventTarget). */
  readonly EventTarget?: typeof EventTarget;
  /** ProgressEvent constructor (defaults to global.ProgressEvent, fallback global.Event). */
  readonly ProgressEvent?: new (type: string, init?: ProgressEventInit) => Event;
  /** DOMException constructor (defaults to global.DOMException). */
  readonly DOMException?: new (message?: string, name?: string) => Error;
  /** Optional task scheduler for FileReader async delivery (defaults to captured setTimeout). */
  readonly queueTask?: (task: () => void) => void;
}

const INSTALLED = Symbol.for("kitesurf.fileApiCompat");
const BINARY_STRING_CHUNK = 32 * 1024;
const LONG_LONG_LIMIT = 9007199254740991;
const LONG_LONG_MODULUS = 1n << 64n;
const LONG_LONG_HALF = 1n << 63n;
const utf8Decoder = new TextDecoder("utf-8");

type BlobPartLike = ArrayBuffer | ArrayBufferView | string | Blob;
type BlobPartCheck = (value: unknown) => value is Blob;
type ReadType = "arrayBuffer" | "binaryString" | "dataURL" | "text";
type Ending = "transparent" | "native";

interface ProgressInit {
  lengthComputable: boolean;
  loaded: number;
  total: number;
}

interface FileReaderState {
  readyState: 0 | 1 | 2;
  result: string | ArrayBuffer | null;
  error: Error | null;
  generation: number;
}

interface HandlerSlot {
  value: object | ((event: Event) => void);
  wrapper: (event: Event) => void;
}

interface ReadJob {
  reader: EventTarget;
  state: FileReaderState;
  generation: number;
  readType: ReadType;
  encoding: string;
  blobType: string;
  total: number;
}

interface ReaderRuntime {
  queueTask: (task: () => void) => void;
  queueMicrotask: (task: () => void) => void;
  isBlob: BlobPartCheck;
  fire: (reader: EventTarget, type: string, init: ProgressInit) => void;
  busyError: (method: string) => Error;
  toBinaryString: (bytes: Uint8Array) => string;
  toDataUrl: (bytes: Uint8Array, type: string) => string;
  decodeText: (bytes: Uint8Array, encoding: string, type: string) => string;
}

const READ_METHOD_NAMES: Record<ReadType, string> = {
  arrayBuffer: "readAsArrayBuffer",
  binaryString: "readAsBinaryString",
  dataURL: "readAsDataURL",
  text: "readAsText",
};

const FILE_READER_EVENTS = ["loadstart", "progress", "load", "abort", "error", "loadend"];
const FILE_READER_METHOD_LENGTHS: Record<string, number> = {
  readAsArrayBuffer: 1,
  readAsBinaryString: 1,
  readAsText: 1,
  readAsDataURL: 1,
  abort: 0,
};
const FILE_READER_CONSTANTS: Record<string, number> = { EMPTY: 0, LOADING: 1, DONE: 2 };

const readerStates = new WeakMap<object, FileReaderState>();
const handlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();

/** WebIDL USVString conversion: replace lone surrogates with U+FFFD, without normalization. */
export function toUSVString(input: string): string {
  const length = input.length;
  let hasSurrogate = false;
  for (let index = 0; index < length; index += 1) {
    const code = input.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdfff) {
      hasSurrogate = true;
      break;
    }
  }
  if (!hasSurrogate) return input;

  let output = "";
  let chunkStart = 0;
  for (let index = 0; index < length; index += 1) {
    const code = input.charCodeAt(index);
    if (code < 0xd800 || code > 0xdfff) continue;
    if (code <= 0xdbff && index + 1 < length) {
      const next = input.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        index += 1;
        continue;
      }
    }
    output += input.slice(chunkStart, index) + "\uFFFD";
    chunkStart = index + 1;
  }
  return output + input.slice(chunkStart);
}

/** WebIDL [Clamp] long long conversion with round-half-to-even, bounded to the safe range. */
export function clampLongLong(value: unknown): number {
  if (typeof value === "bigint") throw new TypeError("Cannot convert a BigInt value to a number");
  const numeric = Number(value);
  if (Number.isNaN(numeric)) return 0;

  const bounded = Math.min(Math.max(numeric, -LONG_LONG_LIMIT), LONG_LONG_LIMIT);
  const floor = Math.floor(bounded);
  const fraction = bounded - floor;
  if (fraction < 0.5) return floor === 0 ? 0 : floor;
  if (fraction > 0.5) return floor + 1 === 0 ? 0 : floor + 1;
  return floor % 2 === 0 ? (floor === 0 ? 0 : floor) : floor + 1;
}

function toLongLong(value: unknown): number {
  if (typeof value === "bigint") throw new TypeError("Cannot convert a BigInt value to a number");
  const numeric = Number(value);
  if (!Number.isFinite(numeric) || numeric === 0) return 0;

  const truncated = Math.trunc(numeric);
  if (Math.abs(truncated) <= Number.MAX_SAFE_INTEGER) return truncated;
  const unsigned =
    ((BigInt(truncated) % LONG_LONG_MODULUS) + LONG_LONG_MODULUS) % LONG_LONG_MODULUS;
  const signed = unsigned >= LONG_LONG_HALF ? unsigned - LONG_LONG_MODULUS : unsigned;
  return Number(signed);
}

// String() special-cases symbols; WebIDL ToString throws for them.
function toDOMString(value: unknown): string {
  if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
}

function convertBlobParts(rawParts: unknown, isBlobPart: BlobPartCheck): BlobPartLike[] {
  if (rawParts === null || (typeof rawParts !== "object" && typeof rawParts !== "function")) {
    throw new TypeError("Failed to construct: blobParts is not an object");
  }
  const iteratorMethod = Reflect.get(rawParts, Symbol.iterator);
  if (typeof iteratorMethod !== "function") {
    throw new TypeError("Failed to construct: blobParts is not iterable");
  }
  const iterator: unknown = Reflect.apply(iteratorMethod, rawParts, []);
  if (iterator === null || (typeof iterator !== "object" && typeof iterator !== "function")) {
    throw new TypeError("Failed to construct: blobParts iterator is not an object");
  }
  const next = Reflect.get(iterator, "next");
  if (typeof next !== "function") {
    throw new TypeError("Failed to construct: blobParts iterator has no next method");
  }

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
  if (isBlobPart(item)) return item;
  if (item instanceof ArrayBuffer) return item;
  if (ArrayBuffer.isView(item)) return item;
  return toUSVString(toDOMString(item));
}

function requireDictionary(options: unknown, interfaceName: string): object | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(`Failed to construct '${interfaceName}': options is not an object`);
  }
  return options;
}

function readEndings(options: object, interfaceName: string): Ending | undefined {
  const raw = Reflect.get(options, "endings");
  if (raw === undefined) return undefined;
  const endings = toDOMString(raw);
  if (endings !== "transparent" && endings !== "native") {
    throw new TypeError(`Failed to construct '${interfaceName}': invalid endings value`);
  }
  return endings;
}

function readType(options: object): string {
  const raw = Reflect.get(options, "type");
  return raw === undefined ? "" : normalizeBlobType(toDOMString(raw));
}

function readLastModified(options: object): number | undefined {
  const raw = Reflect.get(options, "lastModified");
  return raw === undefined ? undefined : toLongLong(raw);
}

function defineInterface(
  interfaceObject: Function,
  base: Function,
  name: string,
  length: number,
): void {
  const prototype = Reflect.get(base, "prototype");
  Object.defineProperty(interfaceObject, "prototype", { value: prototype, writable: false });
  Object.defineProperty(interfaceObject, "length", { value: length, configurable: true });
  Object.defineProperty(interfaceObject, "name", { value: name, configurable: true });
  Object.defineProperty(interfaceObject, Symbol.hasInstance, {
    configurable: true,
    value: (value: unknown): boolean => value instanceof base,
  });
  if (prototype !== null && (typeof prototype === "object" || typeof prototype === "function")) {
    Object.defineProperty(prototype, "constructor", {
      value: interfaceObject,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }
}

function createBlobConstructor(base: typeof Blob): Function {
  const isBlobPart: BlobPartCheck = (value) => value instanceof base;
  const BlobCompat = function BlobCompat(blobParts?: unknown, options?: unknown): Blob {
    if (!new.target) throw new TypeError("Constructor Blob requires 'new'");
    const parts = blobParts === undefined ? [] : convertBlobParts(blobParts, isBlobPart);
    const dictionary = requireDictionary(options, "Blob");
    let endings: Ending | undefined;
    let type = "";
    if (dictionary !== null) {
      endings = readEndings(dictionary, "Blob");
      type = readType(dictionary);
    }
    const instance: Blob = Reflect.construct(base, [parts, { endings, type }], new.target);
    setBlobMimeType(instance, type);
    return instance;
  };
  defineInterface(BlobCompat, base, "Blob", 0);
  return BlobCompat;
}

function createFileConstructor(base: typeof File, isBlobPart: BlobPartCheck): Function {
  const FileCompat = function FileCompat(
    fileBits?: unknown,
    fileName?: unknown,
    options?: unknown,
  ): File {
    if (!new.target) throw new TypeError("Constructor File requires 'new'");
    if (arguments.length < 2) {
      throw new TypeError("Failed to construct 'File': 2 arguments required");
    }
    const parts = convertBlobParts(fileBits, isBlobPart);
    const name = toUSVString(toDOMString(fileName));
    const dictionary = requireDictionary(options, "File");
    let endings: Ending | undefined;
    let lastModified: number | undefined;
    let type = "";
    if (dictionary !== null) {
      endings = readEndings(dictionary, "File");
      lastModified = readLastModified(dictionary);
      type = readType(dictionary);
    }
    const fileOptions: FileOptions = { endings, type };
    if (lastModified !== undefined) fileOptions.lastModified = lastModified;
    const instance: File = Reflect.construct(base, [parts, name, fileOptions], new.target);
    setBlobMimeType(instance, type);
    return instance;
  };
  defineInterface(FileCompat, base, "File", 2);
  return FileCompat;
}

function relativeOffset(value: number, size: number): number {
  return value < 0 ? Math.max(size + value, 0) : Math.min(value, size);
}

function installBlobPrototypeMethods(base: typeof Blob): void {
  const prototype = base.prototype;
  const sliceMethod: unknown = Reflect.get(prototype, "slice");
  const arrayBufferMethod: unknown = Reflect.get(prototype, "arrayBuffer");
  const textMethod: unknown = Reflect.get(prototype, "text");
  const bytesMethod: unknown = Reflect.get(prototype, "bytes");
  if (typeof sliceMethod !== "function" || typeof arrayBufferMethod !== "function") return;

  const sizeGetter = Object.getOwnPropertyDescriptor(prototype, "size")?.get;
  const sizeOf = (value: object): number => {
    const size =
      sizeGetter === undefined ? Reflect.get(value, "size") : Reflect.apply(sizeGetter, value, []);
    return Number(size);
  };

  const slice = function slice(
    this: unknown,
    start?: unknown,
    end?: unknown,
    contentType?: unknown,
  ): Blob {
    if (!(this instanceof base)) throw new TypeError("Illegal invocation");
    const size = sizeOf(this);
    const relativeStart = relativeOffset(start === undefined ? 0 : clampLongLong(start), size);
    const relativeEnd = relativeOffset(end === undefined ? size : clampLongLong(end), size);
    const type = contentType === undefined ? "" : normalizeBlobType(toDOMString(contentType));
    const sliced: Blob = Reflect.apply(sliceMethod, this, [relativeStart, relativeEnd, type]);
    setBlobMimeType(sliced, type);
    return sliced;
  };

  // A poisoned Object.prototype.then hijacks any JS promise resolved with an object, so the
  // native primitive-resolving text()/bytes() are delegated to instead of a JS promise chain.
  const text = function text(this: unknown): Promise<string> {
    if (!(this instanceof base)) return Promise.reject(new TypeError("Illegal invocation"));
    if (typeof textMethod === "function" && "then" in Object.prototype) {
      const delegated: Promise<string> = Reflect.apply(textMethod, this, []);
      return delegated;
    }
    const buffer: Promise<ArrayBuffer> = Reflect.apply(arrayBufferMethod, this, []);
    return buffer.then((value) => utf8Decoder.decode(value));
  };

  const bytes = function bytes(this: unknown): Promise<Uint8Array> {
    if (!(this instanceof base)) return Promise.reject(new TypeError("Illegal invocation"));
    if (typeof bytesMethod === "function" && "then" in Object.prototype) {
      const delegated: Promise<Uint8Array> = Reflect.apply(bytesMethod, this, []);
      return delegated;
    }
    const buffer: Promise<ArrayBuffer> = Reflect.apply(arrayBufferMethod, this, []);
    return buffer.then((value) => new Uint8Array(value));
  };

  for (const [name, value] of [
    ["slice", slice],
    ["text", text],
    ["bytes", bytes],
  ] as const) {
    Object.defineProperty(prototype, name, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
    Object.defineProperty(value, "length", { value: 0, configurable: true });
    Object.defineProperty(value, "name", { value: name, configurable: true });
  }
}

function wrapFilesGetter(
  target: unknown,
  wrap: (raw: object) => object,
  unwrap: WeakMap<object, object>,
): void {
  if (typeof target !== "function") return;
  const prototype = Reflect.get(target, "prototype");
  if (prototype === null || typeof prototype !== "object") return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "files");
  if (descriptor === undefined || descriptor.configurable !== true) return;
  const originalGet = descriptor.get;
  const originalSet = descriptor.set;
  if (typeof originalGet !== "function") return;

  Object.defineProperty(prototype, "files", {
    configurable: true,
    enumerable: descriptor.enumerable === true,
    get(this: unknown): unknown {
      const raw = Reflect.apply(originalGet, this, []);
      if (raw === null || typeof raw !== "object") return raw;
      return wrap(raw);
    },
    set:
      typeof originalSet === "function"
        ? function set(this: unknown, value: unknown): void {
            const unwrapped =
              value !== null && typeof value === "object" ? unwrap.get(value) : undefined;
            Reflect.apply(originalSet, this, [unwrapped === undefined ? value : unwrapped]);
          }
        : undefined,
  });
}

function installFileList(global: Record<PropertyKey, unknown>): void {
  const fileListConstructor = global.FileList;
  if (typeof fileListConstructor !== "function") return;
  const prototype = Reflect.get(fileListConstructor, "prototype");
  if (prototype === null || typeof prototype !== "object") return;

  const lengthOf = function fileListLength(this: unknown): number {
    if (this === null || typeof this !== "object" || !(this instanceof fileListConstructor)) {
      throw new TypeError("Illegal invocation");
    }
    let count = 0;
    while (Object.hasOwn(this, String(count))) count += 1;
    return count;
  };
  Object.defineProperty(prototype, "length", {
    configurable: true,
    enumerable: true,
    get: lengthOf,
  });

  const item = function item(this: unknown, index?: unknown): unknown {
    if (this === null || typeof this !== "object" || !(this instanceof fileListConstructor)) {
      throw new TypeError("Illegal invocation");
    }
    if (arguments.length < 1) throw new TypeError("FileList.item: 1 argument required");
    const offset = Number(index) >>> 0;
    return offset < lengthOf.call(this) ? Reflect.get(this, String(offset)) : null;
  };
  Object.defineProperty(prototype, "item", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: item,
  });
  Object.defineProperty(item, "length", { value: 1, configurable: true });
  Object.defineProperty(item, "name", { value: "item", configurable: true });

  Object.defineProperty(prototype, Symbol.toStringTag, {
    configurable: true,
    enumerable: false,
    writable: false,
    value: "FileList",
  });

  // A KsFileList carries a non-configurable own `length`, so a Proxy cannot hide it; copy the
  // indexed files onto a FileList.prototype object instead and cache identity per raw list.
  const rawToWrapped = new WeakMap<object, object>();
  const wrappedToRaw = new WeakMap<object, object>();
  const wrapFileList = (raw: object): object => {
    const cached = rawToWrapped.get(raw);
    if (cached !== undefined) return cached;
    const wrapped: object = Object.create(prototype);
    const size = Number(Reflect.get(raw, "length"));
    for (let index = 0; index < size; index += 1) {
      Object.defineProperty(wrapped, String(index), {
        value: Reflect.get(raw, String(index)),
        writable: false,
        enumerable: true,
        configurable: true,
      });
    }
    rawToWrapped.set(raw, wrapped);
    wrappedToRaw.set(wrapped, raw);
    return wrapped;
  };

  wrapFilesGetter(global.HTMLInputElement, wrapFileList, wrappedToRaw);
  wrapFilesGetter(global.DataTransfer, wrapFileList, wrappedToRaw);

  const FileListCompat = function FileListCompat(): never {
    throw new TypeError("Illegal constructor");
  };
  Object.defineProperty(FileListCompat, "prototype", { value: prototype, writable: false });
  Object.defineProperty(FileListCompat, "length", { value: 0 });
  Object.defineProperty(FileListCompat, "name", { value: "FileList" });
  Object.defineProperty(prototype, "constructor", {
    value: FileListCompat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  global.FileList = FileListCompat;
}

function isHttpWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20;
}

function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespace(value.charCodeAt(start))) start += 1;
  while (end > start && isHttpWhitespace(value.charCodeAt(end - 1))) end -= 1;
  return value.slice(start, end);
}

function charsetFromType(type: string): string | null {
  const marker = /;\s*charset\s*=\s*/i.exec(type);
  if (marker === null) return null;
  let value = type.slice(marker.index + marker[0].length);
  const semicolon = value.indexOf(";");
  if (semicolon >= 0) value = value.slice(0, semicolon);
  value = trimHttpWhitespace(value);
  if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) {
    value = value.slice(1, -1);
  }
  return value === "" ? null : value;
}

function sniffBom(bytes: Uint8Array): string | null {
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return "utf-8";
  }
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  return null;
}

function createDecoder(constructor: typeof TextDecoder, label: string): TextDecoder | null {
  try {
    return new constructor(label);
  } catch {
    return null;
  }
}

function decodeTextWith(
  constructor: typeof TextDecoder,
  bytes: Uint8Array,
  encoding: string,
  type: string,
): string {
  const bomEncoding = sniffBom(bytes);
  if (bomEncoding !== null) return new constructor(bomEncoding).decode(bytes);
  if (encoding !== "") {
    const explicit = createDecoder(constructor, encoding);
    if (explicit !== null) return explicit.decode(bytes);
  }
  const charset = charsetFromType(type);
  if (charset !== null) {
    const fromType = createDecoder(constructor, charset);
    if (fromType !== null) return fromType.decode(bytes);
  }
  return new constructor("utf-8").decode(bytes);
}

function toBinaryString(bytes: Uint8Array): string {
  let result = "";
  for (let index = 0; index < bytes.length; index += BINARY_STRING_CHUNK) {
    const chunk: string = Reflect.apply(
      String.fromCharCode,
      null,
      bytes.subarray(index, index + BINARY_STRING_CHUNK),
    );
    result += chunk;
  }
  return result;
}

function toEncodingLabel(value: unknown, argumentCount: number): string {
  if (argumentCount < 2 || value === undefined) return "";
  if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
}

function readerState(reader: object): FileReaderState {
  const state = readerStates.get(reader);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function startRead(
  runtime: ReaderRuntime,
  reader: EventTarget,
  blob: unknown,
  readType: ReadType,
  encoding: unknown,
  argumentCount: number,
): void {
  const state = readerState(reader);
  const method = READ_METHOD_NAMES[readType];
  if (argumentCount < 1) {
    throw new TypeError(`Failed to execute '${method}' on 'FileReader': 1 argument required`);
  }
  if (!runtime.isBlob(blob)) {
    throw new TypeError(
      `Failed to execute '${method}' on 'FileReader': parameter 1 is not of type 'Blob'.`,
    );
  }
  if (state.readyState === 1) throw runtime.busyError(method);

  const job: ReadJob = {
    reader,
    state,
    generation: state.generation + 1,
    readType,
    encoding: readType === "text" ? toEncodingLabel(encoding, argumentCount) : "",
    blobType: blob.type,
    total: blob.size,
  };
  state.generation = job.generation;
  state.readyState = 1;
  state.result = null;
  state.error = null;

  runtime.queueMicrotask(() => {
    if (state.generation !== job.generation) return;
    runtime.fire(reader, "loadstart", { lengthComputable: false, loaded: 0, total: 0 });
  });
  blob.arrayBuffer().then(
    (buffer: ArrayBuffer) => finishRead(runtime, job, buffer),
    (error: unknown) => failRead(runtime, job, error),
  );
}

function finishRead(runtime: ReaderRuntime, job: ReadJob, buffer: ArrayBuffer): void {
  const { state, generation } = job;
  if (state.generation !== generation) return;

  const bytes = new Uint8Array(buffer);
  let result: string | ArrayBuffer;
  try {
    result = decodeReadResult(runtime, job, bytes);
  } catch (error) {
    failRead(runtime, job, error);
    return;
  }

  if (bytes.length > 0) {
    runtime.fire(job.reader, "progress", {
      lengthComputable: true,
      loaded: bytes.length,
      total: job.total,
    });
    if (state.generation !== generation) return;
  }

  runtime.queueTask(() => {
    if (state.generation !== generation) return;
    state.result = result;
    state.readyState = 2;
    runtime.fire(job.reader, "load", {
      lengthComputable: true,
      loaded: bytes.length,
      total: job.total,
    });
    if (state.generation !== generation) return;
    // Dispatch `loadend` in a following task so promise handlers attached after `load`
    // (such as WPT EventWatcher chains) register before `loadend` arrives.
    runtime.queueTask(() => {
      if (state.generation !== generation) return;
      runtime.fire(job.reader, "loadend", {
        lengthComputable: true,
        loaded: bytes.length,
        total: job.total,
      });
    });
  });
}

function failRead(runtime: ReaderRuntime, job: ReadJob, error: unknown): void {
  const { state, generation } = job;
  if (state.generation !== generation) return;
  state.error = error instanceof Error ? error : new Error(String(error));
  state.result = null;
  state.readyState = 2;
  runtime.fire(job.reader, "error", { lengthComputable: false, loaded: 0, total: 0 });
  if (state.generation !== generation) return;
  runtime.fire(job.reader, "loadend", { lengthComputable: false, loaded: 0, total: 0 });
}

function decodeReadResult(
  runtime: ReaderRuntime,
  job: ReadJob,
  bytes: Uint8Array,
): string | ArrayBuffer {
  switch (job.readType) {
    case "arrayBuffer":
      return bytes.buffer as ArrayBuffer;
    case "binaryString":
      return runtime.toBinaryString(bytes);
    case "dataURL":
      return runtime.toDataUrl(bytes, job.blobType);
    case "text":
      return runtime.decodeText(bytes, job.encoding, job.blobType);
  }
}

function abortRead(runtime: ReaderRuntime, reader: EventTarget): void {
  const state = readerState(reader);
  if (state.readyState === 0 || state.readyState === 2) {
    state.result = null;
    return;
  }
  const abortGeneration = ++state.generation;
  state.readyState = 2;
  state.result = null;
  runtime.fire(reader, "abort", { lengthComputable: false, loaded: 0, total: 0 });
  if (state.generation !== abortGeneration) return;
  runtime.fire(reader, "loadend", { lengthComputable: false, loaded: 0, total: 0 });
}

function resolveProgressEventFactory(
  env: FileApiCompatEnv,
): ((type: string, init: ProgressEventInit) => Event) | null {
  const candidates: unknown[] = [env.ProgressEvent, env.global.ProgressEvent, env.global.Event];
  for (const candidate of candidates) {
    if (typeof candidate !== "function") continue;
    return (type, init) => {
      const event: Event = Reflect.construct(candidate, [type, init]);
      return event;
    };
  }
  return null;
}

function resolveErrorConstructor(env: FileApiCompatEnv): Function {
  const candidates: unknown[] = [env.DOMException, env.global.DOMException, DOMException];
  for (const candidate of candidates) {
    if (typeof candidate === "function") return candidate;
  }
  return TypeError;
}

function installFileReader(
  env: FileApiCompatEnv,
  global: Record<PropertyKey, unknown>,
  isBlobPart: BlobPartCheck,
): void {
  const eventTargetBase = env.EventTarget ?? (global.EventTarget as typeof EventTarget | undefined);
  if (typeof eventTargetBase !== "function") return;
  const progressEventFactory = resolveProgressEventFactory(env);
  if (progressEventFactory === null) return;

  const BaseEventTarget = eventTargetBase;
  const errorConstructor = resolveErrorConstructor(env);
  const nativeSetTimeout = setTimeout.bind(globalThis);
  const nativeQueueTask =
    env.queueTask ??
    ((task: () => void): void => {
      nativeSetTimeout(task, 0);
    });
  const nativeQueueMicrotask = queueMicrotask.bind(globalThis);
  const nativeBtoa = typeof btoa === "function" ? btoa.bind(globalThis) : null;
  const NativeTextDecoder = TextDecoder;

  const runtime: ReaderRuntime = {
    queueTask: nativeQueueTask,
    queueMicrotask: nativeQueueMicrotask,
    isBlob: isBlobPart,
    fire: (reader, type, init) => {
      const event = progressEventFactory(type, {
        bubbles: false,
        cancelable: false,
        lengthComputable: init.lengthComputable,
        loaded: init.loaded,
        total: init.total,
      });
      reader.dispatchEvent(event);
    },
    busyError: (method) => {
      const error: Error = Reflect.construct(errorConstructor, [
        `Failed to execute '${method}' on 'FileReader': The object is already busy reading Blobs.`,
        "InvalidStateError",
      ]);
      return error;
    },
    toBinaryString,
    toDataUrl: (bytes, type) => {
      const base64 = nativeBtoa === null ? "" : nativeBtoa(toBinaryString(bytes));
      return `data:${type === "" ? "application/octet-stream" : type};base64,${base64}`;
    },
    decodeText: (bytes, encoding, type) => decodeTextWith(NativeTextDecoder, bytes, encoding, type),
  };

  class FileReaderCompat extends BaseEventTarget {
    constructor() {
      super();
      readerStates.set(this, { readyState: 0, result: null, error: null, generation: 0 });
    }
    get readyState(): number {
      return readerState(this).readyState;
    }
    get result(): string | ArrayBuffer | null {
      return readerState(this).result;
    }
    get error(): Error | null {
      return readerState(this).error;
    }
    readAsArrayBuffer(blob: unknown): void {
      startRead(runtime, this, blob, "arrayBuffer", "", arguments.length);
    }
    readAsBinaryString(blob: unknown): void {
      startRead(runtime, this, blob, "binaryString", "", arguments.length);
    }
    readAsText(blob: unknown, encoding?: unknown): void {
      startRead(runtime, this, blob, "text", encoding, arguments.length);
    }
    readAsDataURL(blob: unknown): void {
      startRead(runtime, this, blob, "dataURL", "", arguments.length);
    }
    abort(): void {
      abortRead(runtime, this);
    }
  }

  // Workerd's native EventTarget.dispatchEvent automatically invokes `this["on" + event.type]`
  // ahead of registered listeners and with the wrong receiver; suppress that native lookup once
  // per dispatch so our ordered addEventListener wrapper owns invocation, ordering, and `this`.
  let nativeInvokesOnHandlers = false;
  try {
    const probe = new BaseEventTarget();
    Object.defineProperty(probe, "on__ks_fr_probe", {
      configurable: true,
      get() {
        return () => {
          nativeInvokesOnHandlers = true;
        };
      },
    });
    probe.dispatchEvent(progressEventFactory("__ks_fr_probe", { bubbles: false }));
  } catch {}

  const suppressNativeOnOnce = new WeakMap<object, string>();
  if (nativeInvokesOnHandlers) {
    const baseDispatchEvent = BaseEventTarget.prototype.dispatchEvent;
    Object.defineProperty(FileReaderCompat.prototype, "dispatchEvent", {
      configurable: true,
      enumerable: true,
      writable: true,
      value: function dispatchEvent(this: EventTarget, event: Event): boolean {
        if (typeof event?.type === "string") {
          const previous = suppressNativeOnOnce.get(this);
          suppressNativeOnOnce.set(this, event.type);
          try {
            return Reflect.apply(baseDispatchEvent, this, [event]) as boolean;
          } finally {
            if (previous === undefined) suppressNativeOnOnce.delete(this);
            else suppressNativeOnOnce.set(this, previous);
          }
        }
        return Reflect.apply(baseDispatchEvent, this, [event]) as boolean;
      },
    });
  }

  for (const eventType of FILE_READER_EVENTS) {
    Object.defineProperty(FileReaderCompat.prototype, `on${eventType}`, {
      configurable: true,
      enumerable: true,
      get(this: unknown): unknown {
        if (!(this instanceof FileReaderCompat)) throw new TypeError("Illegal invocation");
        if (nativeInvokesOnHandlers && suppressNativeOnOnce.get(this) === eventType) {
          suppressNativeOnOnce.delete(this);
          return null;
        }
        return handlerSlots.get(this)?.get(eventType)?.value ?? null;
      },
      set(this: unknown, value: unknown): void {
        if (!(this instanceof FileReaderCompat)) throw new TypeError("Illegal invocation");
        let slots = handlerSlots.get(this);
        const slot = slots?.get(eventType);
        const isObjectOrFunction =
          typeof value === "function" || (typeof value === "object" && value !== null);
        if (!isObjectOrFunction) {
          if (slot !== undefined && slots !== undefined) {
            slots.delete(eventType);
            this.removeEventListener(eventType, slot.wrapper);
          }
          return;
        }
        const stored = value as object | ((event: Event) => void);
        if (slot !== undefined) {
          slot.value = stored;
          return;
        }
        if (slots === undefined) {
          slots = new Map();
          handlerSlots.set(this, slots);
        }
        const wrapper = (event: Event): void => {
          const current = handlerSlots.get(this)?.get(eventType)?.value;
          if (typeof current !== "function") return;
          Reflect.apply(current, this, [event]);
        };
        slots.set(eventType, { value: stored, wrapper });
        this.addEventListener(eventType, wrapper);
      },
    });
  }

  for (const name of Object.keys(FILE_READER_CONSTANTS)) {
    const descriptor: PropertyDescriptor = {
      value: FILE_READER_CONSTANTS[name],
      writable: false,
      enumerable: true,
      configurable: false,
    };
    Object.defineProperty(FileReaderCompat, name, descriptor);
    Object.defineProperty(FileReaderCompat.prototype, name, descriptor);
  }

  for (const name of Object.keys(FILE_READER_METHOD_LENGTHS)) {
    const descriptor = Object.getOwnPropertyDescriptor(FileReaderCompat.prototype, name);
    if (descriptor === undefined) continue;
    Object.defineProperty(FileReaderCompat.prototype, name, { ...descriptor, enumerable: true });
    const method = descriptor.value;
    if (typeof method === "function") {
      Object.defineProperty(method, "length", {
        value: FILE_READER_METHOD_LENGTHS[name],
        configurable: true,
      });
    }
  }

  for (const name of ["readyState", "result", "error"]) {
    const descriptor = Object.getOwnPropertyDescriptor(FileReaderCompat.prototype, name);
    if (descriptor === undefined) continue;
    Object.defineProperty(FileReaderCompat.prototype, name, { ...descriptor, enumerable: true });
  }

  Object.defineProperty(FileReaderCompat.prototype, Symbol.toStringTag, {
    configurable: true,
    enumerable: false,
    writable: false,
    value: "FileReader",
  });
  Object.defineProperty(FileReaderCompat, "length", { value: 0, configurable: true });
  Object.defineProperty(FileReaderCompat, "name", { value: "FileReader", configurable: true });
  global.FileReader = FileReaderCompat;
}

/**
 * Installs FileAPI WebIDL and behavioral compatibility over Blob, File, FileList, and FileReader.
 * Idempotent per target global via a Symbol marker.
 */
export function installFileApiCompat(env: FileApiCompatEnv): void {
  const global = env.global;
  if (Reflect.get(global, INSTALLED) === true) return;

  let isBlobPart: BlobPartCheck = (value): value is Blob => value instanceof Blob;
  const baseBlob = global.Blob as typeof Blob | undefined;
  if (typeof baseBlob === "function") {
    isBlobPart = (value): value is Blob => value instanceof baseBlob;
    installBlobPrototypeMethods(baseBlob);
    global.Blob = createBlobConstructor(baseBlob);
  }

  const baseFile = global.File as typeof File | undefined;
  if (typeof baseFile === "function") {
    global.File = createFileConstructor(baseFile, isBlobPart);
  }

  installFileList(global);
  installFileReader(env, global, isBlobPart);

  Object.defineProperty(global, INSTALLED, { value: true, enumerable: false, configurable: false });
}

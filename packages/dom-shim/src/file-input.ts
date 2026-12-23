// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Stores file-input selections and implements the File, FileList, and DataTransfer wrappers.

// Multipart encoding is synchronous, so wrapped Files snapshot readable parts at construction.
// Opaque Blobs submit an empty body but keep their name and type.

import type * as Idl from "./idl/types.generated.js";
import { ksGlobal, ksGlobalByKey } from "./state.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export const fileInputFiles: Map<number, File[]> = new Map();

const FILELIST_GUARD = Symbol("kitesurf-filelist-guard");

// FileList is a FileAPI interface: the generated types have it, but the
// conformance model leaves it out.
export class KsFileList implements Idl.FileList {
  declare readonly length: number;
  // The constructor stores the files as own index properties.
  readonly [index: number]: File;
  constructor(guard: symbol, files: File[]) {
    if (guard !== FILELIST_GUARD) {
      throw new TypeError("Illegal constructor");
    }
    Object.assign(this, files);
    Object.defineProperty(this, "length", {
      value: files.length,
      writable: false,
      enumerable: false,
    });
  }
  item(index: number): File | null {
    const i = Number(index) >>> 0;
    return this[i] ?? null;
  }
  [Symbol.iterator](): Iterator<File, undefined> {
    let i = 0;
    return {
      next: () => {
        const value = this[i++];
        return value === undefined ? { value: undefined, done: true } : { value, done: false };
      },
    };
  }
  get [Symbol.toStringTag](): string {
    return "FileList";
  }
}

function makeFileList(files: File[]): KsFileList {
  return new KsFileList(FILELIST_GUARD, files.slice());
}

// input.files returns the same FileList until the selection changes.
// setInputFiles always installs a fresh array, so caching per array
// tracks selection changes.
const listCache: WeakMap<File[], KsFileList> = new WeakMap();

export function fileListFor(files: File[]): KsFileList {
  let list = listCache.get(files);
  if (!list) {
    list = makeFileList(files);
    listCache.set(files, list);
  }
  return list;
}

export function getInputFiles(nodeId: number): File[] {
  let arr = fileInputFiles.get(nodeId);
  if (!arr) {
    arr = [];
    fileInputFiles.set(nodeId, arr);
  }
  return arr;
}

export function setInputFiles(nodeId: number, files: File[]): void {
  fileInputFiles.set(nodeId, files.slice());
  fileInputLists.delete(nodeId);
}

// `input.files = list` keeps the list's identity (WPT files.html: "FileList
// should not be copied"). The parallel array feeds the submission encoders.
export const fileInputLists = new Map<number, KsFileList>();

export function setInputFileList(nodeId: number, list: KsFileList): void {
  const files: File[] = [];
  for (const file of list) files.push(file);
  fileInputFiles.set(nodeId, files);
  fileInputLists.set(nodeId, list);
}

export function isKsFileList(v: unknown): v is KsFileList {
  return v instanceof KsFileList;
}

// Capture File and TextEncoder before page code can replace the globals.
// The wrapper below keeps File's prototype chain, so native methods work.
const NativeFile: typeof File = ksGlobal.File;
const encoder: TextEncoder = new ksGlobal.TextEncoder();

type BlobParts = ConstructorParameters<typeof Blob>[0];

// Blob parts cross the page boundary as values with a dynamic iterator.
const isIterable = (v: unknown): v is Iterable<unknown> =>
  v != null && typeof (v as { [Symbol.iterator]?: unknown })[Symbol.iterator] === "function";

// Returns the parts as a Latin-1 binary string, or null when a part is an
// opaque Blob whose content can only be read asynchronously. Every code
// unit must be at most 0xFF because the parent decodes the string byte by
// byte, so string parts go through UTF-8 first.
function snapshotBits(bits: unknown): string | null {
  if (!isIterable(bits)) return "";
  let out = "";
  for (const part of bits) {
    if (typeof part === "string") {
      out += binaryString(encoder.encode(part));
    } else if (part instanceof ArrayBuffer) {
      out += binaryString(new Uint8Array(part));
    } else if (ArrayBuffer.isView(part)) {
      out += binaryString(new Uint8Array(part.buffer, part.byteOffset, part.byteLength));
    } else {
      // Wrapped KsFile instances carry their synchronous snapshot under this key.
      const nested = part ? (part as { __ksBits?: unknown }).__ksBits : undefined;
      if (typeof nested !== "string") return null;
      out += nested;
    }
  }
  return out;
}

const BINARY_STRING_CHUNK = 32 * 1024;
// Reflect.apply takes the typed array as an array-like of char codes.
export function binaryString(u8: Uint8Array): string {
  let s = "";
  for (let i = 0; i < u8.length; i += BINARY_STRING_CHUNK) {
    s += Reflect.apply(String.fromCharCode, null, u8.subarray(i, i + BINARY_STRING_CHUNK));
  }
  return s;
}

// jsg checks blob parts with V8 IsArray(), which does not unwrap Boa's
// lazy array proxies. Materialize them before passing them to jsg.
function materializeParts(bits: BlobParts): BlobParts {
  return Array.isArray(bits) ? Array.from(bits) : bits;
}

export class KsFile extends NativeFile {
  declare readonly __ksBits: string | null;
  // A File minted by the runtime itself must still pass `instanceof File`
  // in page code.
  static override [Symbol.hasInstance](v: unknown): boolean {
    return v instanceof NativeFile;
  }
  constructor(bits: BlobParts, name: string, options?: ConstructorParameters<typeof File>[2]) {
    bits = materializeParts(bits);
    super(bits, name, options);
    // null: the content is not readable synchronously.
    Object.defineProperty(this, "__ksBits", {
      value: snapshotBits(bits),
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
}

// DataTransfer, DataTransferItem and DataTransferItemList: one authoritative drag
// data store shared by drag, clipboard and input.files polyfills.
const MAX_DATA_TRANSFER_ITEMS = 1024;
const MAX_ARRAY_INDEX = 0xfffffffe;
const ASCII_WHITESPACE = "\t\n\f\r ";

const DROP_EFFECTS = ["none", "copy", "link", "move"] as const;
const EFFECT_ALLOWEDS = [
  "none",
  "copy",
  "copyLink",
  "copyMove",
  "link",
  "linkMove",
  "move",
  "all",
  "uninitialized",
] as const;
type DropEffect = (typeof DROP_EFFECTS)[number];
type EffectAllowed = (typeof EFFECT_ALLOWEDS)[number];
const DROP_EFFECT_SET: ReadonlySet<string> = new Set<string>(DROP_EFFECTS);
const EFFECT_ALLOWED_SET: ReadonlySet<string> = new Set<string>(EFFECT_ALLOWEDS);

function trimAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && ASCII_WHITESPACE.includes(value.charAt(start))) start++;
  while (end > start && ASCII_WHITESPACE.includes(value.charAt(end - 1))) end--;
  return value.slice(start, end);
}

// An array index key is a canonical integer in 0..2**32-2; "01" and "-1" are not.
function isArrayIndexKey(key: string): number | null {
  if (key.length === 0 || key.length > 10) return null;
  const index = Number(key);
  if (!Number.isInteger(index) || index < 0 || index > MAX_ARRAY_INDEX) return null;
  return String(index) === key ? index : null;
}

function indexOfKey(key: PropertyKey): number | null {
  return typeof key === "string" ? isArrayIndexKey(key) : null;
}

function domException(message: string, name: string): Error {
  const ctor: typeof DOMException | undefined = ksGlobal.DOMException;
  if (ctor !== undefined) return new ctor(message, name);
  const error = new Error(message);
  error.name = name;
  return error;
}

function requireArguments(
  iface: string,
  operation: string,
  required: number,
  present: number,
): void {
  if (present >= required) return;
  const plural = required === 1 ? "argument" : "arguments";
  throw new TypeError(
    `Failed to execute '${operation}' on '${iface}': ${required} ${plural} required, but only ` +
      `${present} present.`,
  );
}

interface StoreEntry {
  readonly kind: "string" | "file";
  readonly type: string;
  readonly stringData: string | null;
  readonly fileData: File | null;
  readonly item: KsDataTransferItem;
}

type StoreEntryFields = Omit<StoreEntry, "item">;

interface DataTransferStore {
  readonly entries: StoreEntry[];
  dropEffect: DropEffect;
  effectAllowed: EffectAllowed;
  typesCache: readonly string[] | null;
  filesCache: KsFileList | null;
  itemList: KsDataTransferItemList | null;
}

interface ItemState {
  entry: StoreEntry | null;
}

const ITEM_TOKEN = Symbol("kitesurf-data-transfer-item");
const ITEM_LIST_TOKEN = Symbol("kitesurf-data-transfer-item-list");

const itemStates = new WeakMap<object, ItemState>();
const itemListStores = new WeakMap<object, DataTransferStore>();
const dataTransferStores = new WeakMap<object, DataTransferStore>();

function stateOf<T>(map: WeakMap<object, T>, receiver: unknown): T {
  if (receiver === null || typeof receiver !== "object") {
    throw new TypeError("Illegal invocation");
  }
  const state = map.get(receiver);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

export class KsDataTransferItem implements Idl.DataTransferItem {
  constructor(token?: symbol, state?: ItemState) {
    if (token !== ITEM_TOKEN || state === undefined) throw new TypeError("Illegal constructor");
    itemStates.set(this, state);
  }

  get kind(): string {
    return stateOf(itemStates, this).entry?.kind ?? "";
  }

  get type(): string {
    return stateOf(itemStates, this).entry?.type ?? "";
  }

  getAsFile(): File | null {
    const entry = stateOf(itemStates, this).entry;
    return entry !== null && entry.kind === "file" ? entry.fileData : null;
  }

  getAsString(callback?: Idl.FunctionStringCallback | null): void {
    const entry = stateOf(itemStates, this).entry;
    if (callback === null || callback === undefined) return;
    if (typeof callback !== "function") {
      throw new TypeError(
        "Failed to execute 'getAsString' on 'DataTransferItem': parameter 1 is not of type " +
          "'FunctionStringCallback'.",
      );
    }
    if (entry === null || entry.kind !== "string") return;
    const data = entry.stringData ?? "";
    queueMicrotask(() => callback(data));
  }
}

export class KsDataTransferItemList implements Idl.DataTransferItemList {
  constructor(token?: symbol, store?: DataTransferStore) {
    if (token !== ITEM_LIST_TOKEN || store === undefined) {
      throw new TypeError("Illegal constructor");
    }
    return createItemListProxy(this, store);
  }

  get length(): number {
    return stateOf(itemListStores, this).entries.length;
  }

  add(data: string, type: string): KsDataTransferItem | null;
  add(data: File): KsDataTransferItem | null;
  add(data: string | File, type: string | undefined = undefined): KsDataTransferItem | null {
    const store = stateOf(itemListStores, this);
    if (arguments.length >= 2) return addStringItem(store, String(data), String(type));
    if (data instanceof KsFile || data instanceof ksGlobal.File) {
      return addEntry(store, {
        kind: "file",
        type: String(data.type ?? ""),
        stringData: null,
        fileData: data,
      });
    }
    throw new TypeError(
      "Failed to execute 'add' on 'DataTransferItemList': parameter 1 is not of type 'File'.",
    );
  }

  remove(index: number): void {
    const store = stateOf(itemListStores, this);
    requireArguments("DataTransferItemList", "remove", 1, arguments.length);
    const position = Number(index) >>> 0;
    if (position >= store.entries.length) return;
    removeEntryAt(store, position);
  }

  clear(): void {
    const store = stateOf(itemListStores, this);
    if (store.entries.length === 0) return;
    for (const entry of store.entries) disableEntryItem(entry);
    store.entries.length = 0;
    store.typesCache = null;
    store.filesCache = null;
  }

  *[Symbol.iterator](): IterableIterator<KsDataTransferItem> {
    for (const entry of stateOf(itemListStores, this).entries) yield entry.item;
  }
}

function createItemListProxy(
  target: KsDataTransferItemList,
  store: DataTransferStore,
): KsDataTransferItemList {
  const entryAt = (index: number): StoreEntry | undefined =>
    index < store.entries.length ? store.entries[index] : undefined;
  const proxy = new Proxy(target, {
    get(list, key, receiver) {
      const index = indexOfKey(key);
      if (index !== null) return entryAt(index)?.item;
      return Reflect.get(list, key, receiver);
    },
    has(list, key) {
      const index = indexOfKey(key);
      if (index !== null) return entryAt(index) !== undefined;
      return Reflect.has(list, key);
    },
    set(list, key, value) {
      if (indexOfKey(key) !== null) return false;
      return Reflect.set(list, key, value);
    },
    getOwnPropertyDescriptor(list, key) {
      const index = indexOfKey(key);
      if (index !== null) {
        const entry = entryAt(index);
        return entry === undefined
          ? undefined
          : { value: entry.item, writable: false, enumerable: true, configurable: true };
      }
      return Reflect.getOwnPropertyDescriptor(list, key);
    },
    ownKeys(list) {
      const keys = new Set<string | symbol>();
      for (let i = 0; i < store.entries.length; i++) keys.add(String(i));
      for (const key of Reflect.ownKeys(list)) keys.add(key);
      return [...keys];
    },
  });
  itemListStores.set(proxy, store);
  return proxy;
}

function disableEntryItem(entry: StoreEntry): void {
  const state = itemStates.get(entry.item);
  if (state !== undefined) state.entry = null;
}

function addEntry(store: DataTransferStore, fields: StoreEntryFields): KsDataTransferItem {
  if (store.entries.length >= MAX_DATA_TRANSFER_ITEMS) {
    throw domException("The drag data store is full.", "QuotaExceededError");
  }
  const state: ItemState = { entry: null };
  const item = new KsDataTransferItem(ITEM_TOKEN, state);
  const entry: StoreEntry = { ...fields, item };
  state.entry = entry;
  store.entries.push(entry);
  store.typesCache = null;
  if (fields.kind === "file") store.filesCache = null;
  return item;
}

function addStringItem(store: DataTransferStore, data: string, type: string): KsDataTransferItem {
  const normalized = asciiLowercase(type);
  if (store.entries.some((entry) => entry.kind === "string" && entry.type === normalized)) {
    throw domException(`An item already exists for type '${normalized}'.`, "NotSupportedError");
  }
  return addEntry(store, {
    kind: "string",
    type: normalized,
    stringData: data,
    fileData: null,
  });
}

function removeEntryAt(store: DataTransferStore, position: number): void {
  const removed = store.entries.splice(position, 1)[0];
  if (removed === undefined) return;
  disableEntryItem(removed);
  store.typesCache = null;
  if (removed.kind === "file") store.filesCache = null;
}

function removeStringEntry(store: DataTransferStore, type: string): void {
  const index = store.entries.findIndex((entry) => entry.kind === "string" && entry.type === type);
  if (index < 0) return;
  removeEntryAt(store, index);
}

function clearStringEntries(store: DataTransferStore): void {
  const kept = store.entries.filter((entry) => {
    if (entry.kind !== "string") return true;
    disableEntryItem(entry);
    return false;
  });
  if (kept.length === store.entries.length) return;
  store.entries.length = 0;
  store.entries.push(...kept);
  store.typesCache = null;
}

function isEffect<T extends string>(set: ReadonlySet<string>, value: unknown): value is T {
  return typeof value === "string" && set.has(value);
}

export class KsDataTransfer implements Idl.DataTransfer {
  constructor() {
    const store: DataTransferStore = {
      entries: [],
      dropEffect: "none",
      effectAllowed: "none",
      typesCache: null,
      filesCache: null,
      itemList: null,
    };
    dataTransferStores.set(this, store);
  }

  get dropEffect(): string {
    return stateOf(dataTransferStores, this).dropEffect;
  }

  set dropEffect(value: string) {
    const store = stateOf(dataTransferStores, this);
    if (isEffect<DropEffect>(DROP_EFFECT_SET, value)) store.dropEffect = value;
  }

  get effectAllowed(): string {
    return stateOf(dataTransferStores, this).effectAllowed;
  }

  set effectAllowed(value: string) {
    const store = stateOf(dataTransferStores, this);
    if (isEffect<EffectAllowed>(EFFECT_ALLOWED_SET, value)) store.effectAllowed = value;
  }

  get items(): KsDataTransferItemList {
    const store = stateOf(dataTransferStores, this);
    if (store.itemList === null) {
      store.itemList = new KsDataTransferItemList(ITEM_LIST_TOKEN, store);
    }
    return store.itemList;
  }

  get types(): readonly string[] {
    const store = stateOf(dataTransferStores, this);
    const cached = store.typesCache;
    if (cached !== null) return cached;
    const types: string[] = [];
    let hasFile = false;
    for (const entry of store.entries) {
      if (entry.kind === "string") types.push(entry.type);
      else hasFile = true;
    }
    if (hasFile) types.push("Files");
    const frozen = Object.freeze(types);
    store.typesCache = frozen;
    return frozen;
  }

  get files(): KsFileList {
    const store = stateOf(dataTransferStores, this);
    const files: File[] = [];
    for (const entry of store.entries) {
      if (entry.kind === "file" && entry.fileData !== null) files.push(entry.fileData);
    }
    const cached = store.filesCache;
    if (
      cached !== null &&
      cached.length === files.length &&
      files.every((f, i) => cached[i] === f)
    ) {
      return cached;
    }
    return (store.filesCache = fileListFor(files));
  }

  setData(format: string, data: string): void {
    const store = stateOf(dataTransferStores, this);
    requireArguments("DataTransfer", "setData", 2, arguments.length);
    const normalized = normalizeDataTransferFormat(format, false).format;
    removeStringEntry(store, normalized);
    addEntry(store, {
      kind: "string",
      type: normalized,
      stringData: String(data),
      fileData: null,
    });
  }

  getData(format: string): string {
    const store = stateOf(dataTransferStores, this);
    requireArguments("DataTransfer", "getData", 1, arguments.length);
    const normalized = normalizeDataTransferFormat(format, true);
    for (const entry of store.entries) {
      if (entry.kind !== "string" || entry.type !== normalized.format) continue;
      const value = entry.stringData ?? "";
      return normalized.convertToUrl ? extractFirstUriFromList(value) : value;
    }
    return "";
  }

  clearData(format: string | undefined = undefined): void {
    const store = stateOf(dataTransferStores, this);
    if (arguments.length === 0 || format === undefined) {
      clearStringEntries(store);
      return;
    }
    removeStringEntry(store, normalizeDataTransferFormat(format, false).format);
  }

  setDragImage(image: Idl.Element, _x: number, _y: number): void {
    stateOf(dataTransferStores, this);
    requireArguments("DataTransfer", "setDragImage", 3, arguments.length);
    if (Reflect.get(image, "nodeType") !== 1) {
      throw new TypeError(
        "Failed to execute 'setDragImage' on 'DataTransfer': parameter 1 is not of type 'Element'.",
      );
    }
  }
}

export function normalizeDataTransferFormat(
  format: string,
  forGetData: boolean,
): { readonly format: string; readonly convertToUrl: boolean } {
  const raw = String(format);
  const trimmedLower = asciiLowercase(trimAsciiWhitespace(raw));
  if (trimmedLower === "text") return { format: "text/plain", convertToUrl: false };
  if (trimmedLower === "url") return { format: "text/uri-list", convertToUrl: forGetData };
  if (forGetData && trimmedLower.startsWith("text/uri-list;")) {
    return { format: "text/uri-list", convertToUrl: false };
  }
  return { format: asciiLowercase(raw), convertToUrl: false };
}

export function extractFirstUriFromList(uriList: string): string {
  for (const line of uriList.split(/\r?\n/u)) {
    if (line.length === 0 || line.startsWith("#")) continue;
    return line;
  }
  return "";
}

for (const [cls, name] of [
  [KsDataTransfer, "DataTransfer"],
  [KsDataTransferItem, "DataTransferItem"],
  [KsDataTransferItemList, "DataTransferItemList"],
] as const) {
  finalizeInterface(cls, idlInterfaceMeta(name, { brandOps: true }));
}

// The classes keep their Ks prefix in source; the exposed names match the
// platform for feature detection and idlharness.
Object.defineProperty(KsFile, "name", { value: "File" });
Object.defineProperty(KsFileList, "name", { value: "FileList" });

// Materialize bridged parts before calling the native Blob constructor.
// KsBlob reuses NativeBlob.prototype so Blob methods stay visible and
// native blobs keep their prototype identity when passed to the shim.
const NativeBlob: typeof Blob = ksGlobal.Blob;
function KsBlob(
  this: unknown,
  bits?: BlobParts,
  options?: ConstructorParameters<typeof Blob>[1],
): Blob {
  if (!new.target) throw new TypeError("Constructor Blob requires 'new'");
  // The native constructor supplies Blob's runtime brand at this boundary.
  return Reflect.construct(NativeBlob, [materializeParts(bits), options], new.target) as Blob;
}
// Match the native descriptor shapes: idlharness asserts that prototype is
// non-writable and that the interface object's length and name match the IDL.
Object.defineProperty(KsBlob, "prototype", {
  value: NativeBlob.prototype,
  writable: false,
});
Object.defineProperty(KsBlob, "length", { value: NativeBlob.length });
Object.defineProperty(NativeBlob.prototype, "constructor", {
  value: KsBlob,
  writable: true,
  enumerable: false,
  configurable: true,
});
Object.defineProperty(KsBlob, "name", { value: "Blob" });

ksGlobal.FileList = KsFileList;
ksGlobal.DataTransfer = KsDataTransfer;
ksGlobal.DataTransferItem = KsDataTransferItem;
ksGlobal.DataTransferItemList = KsDataTransferItemList;
ksGlobal.File = KsFile;
// Through the untyped view: KsBlob is a function constructor over NativeBlob.prototype, which
// TypeScript cannot see as `typeof Blob`. Readers keep `typeof Blob`, which page code gets.
ksGlobalByKey.Blob = KsBlob;

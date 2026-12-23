// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Touch, DataTransfer, DragEvent and ClipboardEvent compatibility: real
// TouchLists, one authoritative drag data store, and WebIDL init validation.
// Everything is exported as installers so the central wiring stays small.

import type * as Idl from "../idl/types.generated.js";
import { KsDataTransfer, KsFile, fileListFor, type KsFileList } from "../file-input.js";
import { TouchImpl, createTouchList, type TouchListImpl } from "../misc-web-apis.js";
import { ksGlobal } from "../state.js";
import { KsDragEvent, KsEvent, KsTouchEvent } from "./event.js";

const MAX_TOUCH_LIST_ITEMS = 64;
const MAX_DATA_TRANSFER_ITEMS = 1024;
const MAX_ARRAY_INDEX = 0xfffffffe;
const ASCII_WHITESPACE = "\t\n\f\r ";

const DROP_EFFECTS: ReadonlySet<string> = new Set(["none", "copy", "link", "move"]);
const EFFECT_ALLOWEDS: ReadonlySet<string> = new Set([
  "none",
  "copy",
  "copyLink",
  "copyMove",
  "link",
  "linkMove",
  "move",
  "all",
  "uninitialized",
]);

const EVENT_INIT_KEYS = ["bubbles", "cancelable", "composed"] as const;
const UI_EVENT_INIT_KEYS: readonly string[] = [
  ...EVENT_INIT_KEYS,
  "view",
  "detail",
  "sourceCapabilities",
  "which",
];
const MODIFIER_INIT_KEYS: readonly string[] = [
  "ctrlKey",
  "shiftKey",
  "altKey",
  "metaKey",
  "modifierAltGraph",
  "modifierCapsLock",
  "modifierFn",
  "modifierFnLock",
  "modifierHyper",
  "modifierNumLock",
  "modifierScrollLock",
  "modifierSuper",
  "modifierSymbol",
  "modifierSymbolLock",
];
const TOUCH_EVENT_INIT_KEYS: readonly string[] = [...UI_EVENT_INIT_KEYS, ...MODIFIER_INIT_KEYS];
const MOUSE_EVENT_INIT_KEYS: readonly string[] = [
  ...TOUCH_EVENT_INIT_KEYS,
  "screenX",
  "screenY",
  "clientX",
  "clientY",
  "button",
  "buttons",
  "relatedTarget",
  "movementX",
  "movementY",
  "pageX",
  "pageY",
  "pseudoTarget",
];

// ---------------------------------------------------------------------------
// WebIDL helpers

function asciiLowercase(value: string): string {
  let out = "";
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    out += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : value[i];
  }
  return out;
}

function trimAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && ASCII_WHITESPACE.includes(value[start])) start++;
  while (end > start && ASCII_WHITESPACE.includes(value[end - 1])) end--;
  return value.slice(start, end);
}

// An array index key is a canonical integer in 0..2**32-2; "01" and "-1" are not.
function isArrayIndexKey(key: string): number | null {
  if (key.length === 0 || key.length > 10) return null;
  const index = Number(key);
  if (!Number.isInteger(index) || index < 0 || index > MAX_ARRAY_INDEX) return null;
  return String(index) === key ? index : null;
}

function assertDictionaryInit(init: unknown, iface: string): object | null {
  if (init === undefined || init === null) return null;
  if (typeof init !== "object" && typeof init !== "function") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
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

function readInitMembers(dict: object | null, keys: readonly string[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (dict === null) return out;
  for (const key of keys) {
    const value: unknown = Reflect.get(dict, key);
    if (value !== undefined) out[key] = value;
  }
  return out;
}

const isProtoOf = Object.prototype.isPrototypeOf;

function isBrandedReceiver(receiver: unknown, proto: object): receiver is object {
  if (receiver === null) return false;
  if (typeof receiver !== "object" && typeof receiver !== "function") return false;
  return isProtoOf.call(proto, receiver) === true;
}

function defineGlobal(target: Record<string, unknown>, name: string, value: unknown): void {
  const current = Object.getOwnPropertyDescriptor(target, name);
  if (current !== undefined && !current.configurable) return;
  Object.defineProperty(target, name, {
    value,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

// ---------------------------------------------------------------------------
// Touch / TouchList / TouchEvent

interface TouchEventLists {
  readonly touches: TouchListImpl;
  readonly targetTouches: TouchListImpl;
  readonly changedTouches: TouchListImpl;
}

type TouchListMember = "touches" | "targetTouches" | "changedTouches";

// The TouchList proxy from misc-web-apis exposes indexed gets and `in`, so this
// outer proxy only adds the own-key and descriptor traps WebIDL also implies.
function enhanceTouchListProxy(list: TouchListImpl, items: readonly TouchImpl[]): TouchListImpl {
  const indices: string[] = [];
  for (let i = 0; i < items.length; i++) indices.push(String(i));
  return new Proxy(list, {
    get(target, key) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null) return index < items.length ? items[index] : undefined;
      }
      // Reading through the target keeps the list's WeakMap brand check intact.
      const value: unknown = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
    has(target, key) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null) return index < items.length;
      }
      return Reflect.has(target, key);
    },
    getOwnPropertyDescriptor(target, key) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null && index < items.length) {
          return {
            value: items[index],
            writable: false,
            enumerable: true,
            configurable: true,
          };
        }
      }
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
    ownKeys(target) {
      const keys = new Set<string | symbol>(indices);
      for (const key of Reflect.ownKeys(target)) keys.add(key);
      return [...keys];
    },
  });
}

function makeIndexedTouchList(items: readonly TouchImpl[]): TouchListImpl {
  return enhanceTouchListProxy(createTouchList(items), items);
}

function isTouchValue(value: unknown, TouchCtor: typeof TouchImpl): value is TouchImpl {
  return value instanceof TouchImpl || value instanceof TouchCtor;
}

function isIterableObject(value: object): value is Iterable<unknown> {
  return typeof Reflect.get(value, Symbol.iterator) === "function";
}

function normalizeTouchSequence(
  raw: unknown,
  memberName: string,
  TouchCtor: typeof TouchImpl,
): readonly TouchImpl[] {
  if (raw === undefined) return [];
  if (raw === null || (typeof raw !== "object" && typeof raw !== "function")) {
    throw new TypeError(`Failed to construct 'TouchEvent': member ${memberName} is not iterable.`);
  }
  if (!isIterableObject(raw)) {
    throw new TypeError(`Failed to construct 'TouchEvent': member ${memberName} is not iterable.`);
  }
  const items: TouchImpl[] = [];
  for (const value of raw) {
    if (items.length >= MAX_TOUCH_LIST_ITEMS) break;
    if (!isTouchValue(value, TouchCtor)) {
      throw new TypeError(
        `Failed to construct 'TouchEvent': member ${memberName} contains a non-Touch value.`,
      );
    }
    items.push(value);
  }
  return items;
}

const touchEventLists = new WeakMap<object, TouchEventLists>();
const patchedTouchEventProtos = new WeakSet<object>();

function touchEventListsOf(receiver: unknown, proto: object): TouchEventLists {
  if (!isBrandedReceiver(receiver, proto)) throw new TypeError("Illegal invocation");
  const existing = touchEventLists.get(receiver);
  if (existing !== undefined) return existing;
  // A createEvent()-built TouchEvent has no init, so it gets stable empty lists.
  const created: TouchEventLists = {
    touches: makeIndexedTouchList([]),
    targetTouches: makeIndexedTouchList([]),
    changedTouches: makeIndexedTouchList([]),
  };
  touchEventLists.set(receiver, created);
  return created;
}

function defineTouchListAccessor(proto: object, name: TouchListMember): void {
  const getter = function (this: unknown): TouchListImpl {
    return touchEventListsOf(this, proto)[name];
  };
  Object.defineProperty(getter, "name", {
    value: `get ${name}`,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, name, {
    get: getter,
    set: undefined,
    enumerable: true,
    configurable: true,
  });
}

function installTouchListAccessors(proto: object): void {
  if (patchedTouchEventProtos.has(proto)) return;
  patchedTouchEventProtos.add(proto);
  defineTouchListAccessor(proto, "touches");
  defineTouchListAccessor(proto, "targetTouches");
  defineTouchListAccessor(proto, "changedTouches");
}

interface NormalizedTouchEventInit {
  readonly init: Idl.TouchEventInit;
  readonly lists: TouchEventLists;
}

function normalizeTouchEventInit(
  dict: object | null,
  TouchCtor: typeof TouchImpl,
): NormalizedTouchEventInit {
  const readMember = (name: TouchListMember): unknown =>
    dict === null ? undefined : Reflect.get(dict, name);
  const touches = normalizeTouchSequence(readMember("touches"), "touches", TouchCtor);
  const targetTouches = normalizeTouchSequence(
    readMember("targetTouches"),
    "targetTouches",
    TouchCtor,
  );
  const changedTouches = normalizeTouchSequence(
    readMember("changedTouches"),
    "changedTouches",
    TouchCtor,
  );
  const init: Idl.TouchEventInit = {
    ...readInitMembers(dict, TOUCH_EVENT_INIT_KEYS),
    touches: [],
    targetTouches: [],
    changedTouches: [],
  };
  return {
    init,
    lists: {
      touches: makeIndexedTouchList(touches),
      targetTouches: makeIndexedTouchList(targetTouches),
      changedTouches: makeIndexedTouchList(changedTouches),
    },
  };
}

const compatTouchEvents = new WeakMap<Function, typeof KsTouchEvent>();

export function createCompatTouchEvent(
  BaseTouchEvent: typeof KsTouchEvent = KsTouchEvent,
  TouchCtor: typeof TouchImpl = TouchImpl,
): typeof KsTouchEvent {
  const cached = compatTouchEvents.get(BaseTouchEvent);
  if (cached !== undefined) return cached;
  installTouchListAccessors(BaseTouchEvent.prototype);
  const compat = new Proxy(BaseTouchEvent, {
    construct(target, args, newTarget) {
      const argv: readonly unknown[] = args;
      if (argv.length < 1) {
        throw new TypeError(
          "Failed to construct 'TouchEvent': 1 argument required, but only 0 present.",
        );
      }
      const dict = assertDictionaryInit(argv[1], "TouchEvent");
      const normalized = normalizeTouchEventInit(dict, TouchCtor);
      const event: object = Reflect.construct(
        target,
        [String(argv[0]), normalized.init],
        newTarget,
      );
      touchEventLists.set(event, normalized.lists);
      return event;
    },
  });
  Object.defineProperty(BaseTouchEvent.prototype, "constructor", {
    value: compat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  compatTouchEvents.set(BaseTouchEvent, compat);
  return compat;
}

// ---------------------------------------------------------------------------
// DataTransfer store

type DropEffect = "none" | "copy" | "link" | "move";
type EffectAllowed =
  | "none"
  | "copy"
  | "copyLink"
  | "copyMove"
  | "link"
  | "linkMove"
  | "move"
  | "all"
  | "uninitialized";

interface StoreEntry {
  readonly kind: "string" | "file";
  readonly type: string;
  readonly stringData: string | null;
  readonly fileData: File | null;
  readonly item: CompatDataTransferItem;
}

interface DataTransferStore {
  readonly entries: StoreEntry[];
  dropEffect: DropEffect;
  effectAllowed: EffectAllowed;
  typesCache: readonly string[] | null;
  filesCache: KsFileList | null;
  filesSnapshot: readonly File[] | null;
  itemList: CompatDataTransferItemList | null;
}

interface ItemState {
  entry: StoreEntry | null;
}

interface StoreEntryFields {
  readonly kind: "string" | "file";
  readonly type: string;
  readonly stringData: string | null;
  readonly fileData: File | null;
}

const ITEM_TOKEN = Symbol("kitesurf-data-transfer-item");
const ITEM_LIST_TOKEN = Symbol("kitesurf-data-transfer-item-list");

const itemStates = new WeakMap<object, ItemState>();
const itemListStores = new WeakMap<object, DataTransferStore>();
const dataTransferStores = new WeakMap<object, DataTransferStore>();

function itemStateOf(receiver: unknown): ItemState {
  if (receiver === null || typeof receiver !== "object") {
    throw new TypeError("Illegal invocation");
  }
  const state = itemStates.get(receiver);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function itemEntryOf(receiver: unknown): StoreEntry | null {
  return itemStateOf(receiver).entry;
}

function itemListStoreOf(receiver: unknown): DataTransferStore {
  if (receiver === null || typeof receiver !== "object") {
    throw new TypeError("Illegal invocation");
  }
  const store = itemListStores.get(receiver);
  if (store === undefined) throw new TypeError("Illegal invocation");
  return store;
}

function dataTransferStoreOf(receiver: unknown): DataTransferStore {
  if (receiver === null || typeof receiver !== "object") {
    throw new TypeError("Illegal invocation");
  }
  const store = dataTransferStores.get(receiver);
  if (store === undefined) throw new TypeError("Illegal invocation");
  return store;
}

export class CompatDataTransferItem implements Idl.DataTransferItem {
  constructor(token: symbol | undefined = undefined, state: ItemState | undefined = undefined) {
    if (token !== ITEM_TOKEN || state === undefined) throw new TypeError("Illegal constructor");
    itemStates.set(this, state);
  }

  get kind(): string {
    return itemEntryOf(this)?.kind ?? "";
  }

  get type(): string {
    return itemEntryOf(this)?.type ?? "";
  }

  getAsFile(): File | null {
    const entry = itemEntryOf(this);
    return entry !== null && entry.kind === "file" ? entry.fileData : null;
  }

  getAsString(callback?: Idl.FunctionStringCallback | null): void {
    const entry = itemEntryOf(this);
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

  get [Symbol.toStringTag](): string {
    return "DataTransferItem";
  }
}

export class CompatDataTransferItemList implements Idl.DataTransferItemList {
  constructor(
    token: symbol | undefined = undefined,
    store: DataTransferStore | undefined = undefined,
  ) {
    if (token !== ITEM_LIST_TOKEN || store === undefined) {
      throw new TypeError("Illegal constructor");
    }
    return createItemListProxy(this, store);
  }

  get length(): number {
    return itemListStoreOf(this).entries.length;
  }

  add(data: string, type: string): CompatDataTransferItem | null;
  add(data: File): CompatDataTransferItem | null;
  add(data: string | File, type: string | undefined = undefined): CompatDataTransferItem | null {
    const store = itemListStoreOf(this);
    if (arguments.length >= 2) return addStringItem(store, String(data), String(type));
    if (isFileLike(data)) return addFileItem(store, data);
    throw new TypeError(
      "Failed to execute 'add' on 'DataTransferItemList': parameter 1 is not of type 'File'.",
    );
  }

  remove(index: number): void {
    const store = itemListStoreOf(this);
    requireArguments("DataTransferItemList", "remove", 1, arguments.length);
    const position = Number(index) >>> 0;
    if (position >= store.entries.length) return;
    removeEntryAt(store, position);
  }

  clear(): void {
    const store = itemListStoreOf(this);
    if (store.entries.length === 0) return;
    for (const entry of store.entries) disableEntryItem(entry);
    store.entries.length = 0;
    store.typesCache = null;
    invalidateFiles(store);
  }

  *[Symbol.iterator](): IterableIterator<CompatDataTransferItem> {
    for (const entry of itemListStoreOf(this).entries) yield entry.item;
  }

  get [Symbol.toStringTag](): string {
    return "DataTransferItemList";
  }
}

function createItemListProxy(
  target: CompatDataTransferItemList,
  store: DataTransferStore,
): CompatDataTransferItemList {
  const proxy = new Proxy(target, {
    get(list, key, receiver) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null)
          return index < store.entries.length ? store.entries[index].item : undefined;
      }
      return Reflect.get(list, key, receiver);
    },
    has(list, key) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null) return index < store.entries.length;
      }
      return Reflect.has(list, key);
    },
    set(list, key, value) {
      if (typeof key === "string" && isArrayIndexKey(key) !== null) return false;
      return Reflect.set(list, key, value);
    },
    getOwnPropertyDescriptor(list, key) {
      if (typeof key === "string") {
        const index = isArrayIndexKey(key);
        if (index !== null) {
          return index < store.entries.length
            ? {
                value: store.entries[index].item,
                writable: false,
                enumerable: true,
                configurable: true,
              }
            : undefined;
        }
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

function isFileLike(value: unknown): value is File {
  return value instanceof KsFile || value instanceof ksGlobal.File;
}

function disableEntryItem(entry: StoreEntry): void {
  const state = itemStates.get(entry.item);
  if (state !== undefined) state.entry = null;
}

function invalidateFiles(store: DataTransferStore): void {
  store.filesCache = null;
  store.filesSnapshot = null;
}

function addEntry(store: DataTransferStore, fields: StoreEntryFields): CompatDataTransferItem {
  if (store.entries.length >= MAX_DATA_TRANSFER_ITEMS) {
    throw domException("The drag data store is full.", "QuotaExceededError");
  }
  const state: ItemState = { entry: null };
  const item = new CompatDataTransferItem(ITEM_TOKEN, state);
  const entry: StoreEntry = { ...fields, item };
  state.entry = entry;
  store.entries.push(entry);
  store.typesCache = null;
  if (fields.kind === "file") invalidateFiles(store);
  return item;
}

function addStringItem(
  store: DataTransferStore,
  data: string,
  type: string,
): CompatDataTransferItem {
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

function addFileItem(store: DataTransferStore, file: File): CompatDataTransferItem {
  return addEntry(store, {
    kind: "file",
    type: String(file.type ?? ""),
    stringData: null,
    fileData: file,
  });
}

function removeEntryAt(store: DataTransferStore, position: number): void {
  const removed = store.entries.splice(position, 1);
  for (const entry of removed) {
    disableEntryItem(entry);
    store.typesCache = null;
    if (entry.kind === "file") invalidateFiles(store);
  }
}

function removeStringEntry(store: DataTransferStore, type: string): void {
  const index = store.entries.findIndex((entry) => entry.kind === "string" && entry.type === type);
  if (index < 0) return;
  removeEntryAt(store, index);
}

function clearStringEntries(store: DataTransferStore): void {
  const kept: StoreEntry[] = [];
  let removed = false;
  for (const entry of store.entries) {
    if (entry.kind === "string") {
      disableEntryItem(entry);
      removed = true;
    } else {
      kept.push(entry);
    }
  }
  if (!removed) return;
  store.entries.length = 0;
  for (const entry of kept) store.entries.push(entry);
  store.typesCache = null;
}

function isDropEffect(value: unknown): value is DropEffect {
  return typeof value === "string" && DROP_EFFECTS.has(value);
}

function isEffectAllowed(value: unknown): value is EffectAllowed {
  return typeof value === "string" && EFFECT_ALLOWEDS.has(value);
}

export class CompatDataTransfer implements Idl.DataTransfer {
  constructor() {
    const store: DataTransferStore = {
      entries: [],
      dropEffect: "none",
      effectAllowed: "none",
      typesCache: null,
      filesCache: null,
      filesSnapshot: null,
      itemList: null,
    };
    dataTransferStores.set(this, store);
  }

  get dropEffect(): string {
    return dataTransferStoreOf(this).dropEffect;
  }

  set dropEffect(value: string) {
    const store = dataTransferStoreOf(this);
    if (isDropEffect(value)) store.dropEffect = value;
  }

  get effectAllowed(): string {
    return dataTransferStoreOf(this).effectAllowed;
  }

  set effectAllowed(value: string) {
    const store = dataTransferStoreOf(this);
    if (isEffectAllowed(value)) store.effectAllowed = value;
  }

  get items(): CompatDataTransferItemList {
    const store = dataTransferStoreOf(this);
    if (store.itemList === null) {
      store.itemList = new CompatDataTransferItemList(ITEM_LIST_TOKEN, store);
    }
    return store.itemList;
  }

  get types(): readonly string[] {
    const store = dataTransferStoreOf(this);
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
    const store = dataTransferStoreOf(this);
    const files: File[] = [];
    for (const entry of store.entries) {
      if (entry.kind === "file" && entry.fileData !== null) files.push(entry.fileData);
    }
    const cached = store.filesCache;
    const snapshot = store.filesSnapshot;
    if (cached !== null && snapshot !== null && sameFiles(snapshot, files)) return cached;
    store.filesCache = fileListFor(files);
    store.filesSnapshot = files;
    return store.filesCache;
  }

  setData(format: string, data: string): void {
    const store = dataTransferStoreOf(this);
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
    const store = dataTransferStoreOf(this);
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
    const store = dataTransferStoreOf(this);
    if (arguments.length === 0 || format === undefined) {
      clearStringEntries(store);
      return;
    }
    removeStringEntry(store, normalizeDataTransferFormat(format, false).format);
  }

  setDragImage(image: Idl.Element, _x: number, _y: number): void {
    dataTransferStoreOf(this);
    requireArguments("DataTransfer", "setDragImage", 3, arguments.length);
    if (Reflect.get(image, "nodeType") !== 1) {
      throw new TypeError(
        "Failed to execute 'setDragImage' on 'DataTransfer': parameter 1 is not of type 'Element'.",
      );
    }
  }

  get [Symbol.toStringTag](): string {
    return "DataTransfer";
  }
}

function sameFiles(left: readonly File[], right: readonly File[]): boolean {
  if (left.length !== right.length) return false;
  return left.every((file, index) => file === right[index]);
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

// ---------------------------------------------------------------------------
// DragEvent / ClipboardEvent

export interface ClipboardEventInit extends Idl.EventInit {
  clipboardData?: Idl.DataTransfer | null;
}

export type DataTransferPredicate = (value: unknown) => value is Idl.DataTransfer;

function defaultIsDataTransfer(value: unknown): value is Idl.DataTransfer {
  return value instanceof CompatDataTransfer || value instanceof KsDataTransfer;
}

const compatDragEvents = new WeakMap<Function, typeof KsDragEvent>();

type DragEventInitArg = NonNullable<ConstructorParameters<typeof KsDragEvent>[1]>;

function readDataTransferMember(
  dict: object | null,
  isDataTransfer: DataTransferPredicate,
): Idl.DataTransfer | null {
  const value: unknown = dict === null ? undefined : Reflect.get(dict, "dataTransfer");
  if (value === undefined || value === null) return null;
  if (!isDataTransfer(value)) {
    throw new TypeError(
      "Failed to construct 'DragEvent': member dataTransfer is not of type 'DataTransfer'.",
    );
  }
  return value;
}

export function createCompatDragEvent(
  BaseDragEvent: typeof KsDragEvent = KsDragEvent,
  isDataTransfer: DataTransferPredicate = defaultIsDataTransfer,
): typeof KsDragEvent {
  const cached = compatDragEvents.get(BaseDragEvent);
  if (cached !== undefined) return cached;
  const compat = new Proxy(BaseDragEvent, {
    construct(target, args, newTarget) {
      const argv: readonly unknown[] = args;
      if (argv.length < 1) {
        throw new TypeError(
          "Failed to construct 'DragEvent': 1 argument required, but only 0 present.",
        );
      }
      const dict = assertDictionaryInit(argv[1], "DragEvent");
      const dataTransfer = readDataTransferMember(dict, isDataTransfer);
      const safeInit: DragEventInitArg = {
        ...readInitMembers(dict, MOUSE_EVENT_INIT_KEYS),
        dataTransfer,
      };
      return Reflect.construct(target, [String(argv[0]), safeInit], newTarget);
    },
  });
  Object.defineProperty(BaseDragEvent.prototype, "constructor", {
    value: compat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  compatDragEvents.set(BaseDragEvent, compat);
  return compat;
}

const clipboardEventData = new WeakMap<object, Idl.DataTransfer | null>();

function readClipboardDataMember(dict: object | null): Idl.DataTransfer | null {
  const value: unknown = dict === null ? undefined : Reflect.get(dict, "clipboardData");
  if (value === undefined || value === null) return null;
  if (!defaultIsDataTransfer(value)) {
    throw new TypeError(
      "Failed to construct 'ClipboardEvent': member clipboardData is not of type 'DataTransfer'.",
    );
  }
  return value;
}

export class KsClipboardEvent extends KsEvent {
  constructor(type: string, init?: ClipboardEventInit | null) {
    super(type, init);
    requireArguments("ClipboardEvent", "constructor", 1, arguments.length);
    const dict = assertDictionaryInit(init, "ClipboardEvent");
    clipboardEventData.set(this, readClipboardDataMember(dict));
  }

  get clipboardData(): Idl.DataTransfer | null {
    if (!isBrandedReceiver(this, KsClipboardEvent.prototype)) {
      throw new TypeError("Illegal invocation");
    }
    return clipboardEventData.get(this) ?? null;
  }
}

Object.defineProperty(KsClipboardEvent, "name", {
  value: "ClipboardEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});
// The IDL constructor takes one required argument, so the interface length is 1.
Object.defineProperty(KsClipboardEvent, "length", {
  value: 1,
  writable: false,
  enumerable: false,
  configurable: true,
});
Object.defineProperty(KsClipboardEvent.prototype, Symbol.toStringTag, {
  value: "ClipboardEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});

// ---------------------------------------------------------------------------
// Master installer

export interface TouchDataTransferCompatTargets {
  readonly TouchEvent?: typeof KsTouchEvent;
  readonly Touch?: typeof TouchImpl;
  readonly DragEvent?: typeof KsDragEvent;
  readonly globalTarget?: Record<string, unknown>;
}

export interface TouchDataTransferCompatResult {
  readonly TouchEvent: typeof KsTouchEvent;
  readonly DataTransfer: typeof CompatDataTransfer;
  readonly DataTransferItem: typeof CompatDataTransferItem;
  readonly DataTransferItemList: typeof CompatDataTransferItemList;
  readonly DragEvent: typeof KsDragEvent;
  readonly ClipboardEvent: typeof KsClipboardEvent;
}

export function installTouchDataTransferCompat(
  targets?: TouchDataTransferCompatTargets,
): TouchDataTransferCompatResult {
  const TouchEvent = createCompatTouchEvent(
    targets?.TouchEvent ?? KsTouchEvent,
    targets?.Touch ?? TouchImpl,
  );
  const DragEvent = createCompatDragEvent(targets?.DragEvent ?? KsDragEvent);
  const result: TouchDataTransferCompatResult = {
    TouchEvent,
    DataTransfer: CompatDataTransfer,
    DataTransferItem: CompatDataTransferItem,
    DataTransferItemList: CompatDataTransferItemList,
    DragEvent,
    ClipboardEvent: KsClipboardEvent,
  };
  const globalTarget = targets?.globalTarget;
  if (globalTarget !== undefined) {
    defineGlobal(globalTarget, "TouchEvent", TouchEvent);
    defineGlobal(globalTarget, "DragEvent", DragEvent);
    defineGlobal(globalTarget, "DataTransfer", CompatDataTransfer);
    defineGlobal(globalTarget, "DataTransferItem", CompatDataTransferItem);
    defineGlobal(globalTarget, "DataTransferItemList", CompatDataTransferItemList);
    defineGlobal(globalTarget, "ClipboardEvent", KsClipboardEvent);
  }
  return result;
}

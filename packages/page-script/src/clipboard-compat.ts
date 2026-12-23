// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Async Clipboard API compatibility: Clipboard, ClipboardItem, ClipboardEvent, and
// ClipboardChangeEvent over an injected realm. Clipboard data lives per origin in a bounded LRU,
// so no page object survives a write and the store cannot grow without limit.

export interface ClipboardEventTargetLike {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

export interface ClipboardEventLike {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly composed: boolean;
}

export interface ClipboardBlobLike {
  readonly size: number;
  readonly type: string;
  text(): Promise<string>;
  arrayBuffer(): Promise<ArrayBuffer>;
}

export type ClipboardPermissionState = "granted" | "denied" | "prompt";

export interface ClipboardCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  readonly EventTarget: {
    new (): ClipboardEventTargetLike;
    readonly prototype: ClipboardEventTargetLike;
  };
  readonly Event: {
    new (
      type: string,
      init?: { bubbles?: boolean; cancelable?: boolean; composed?: boolean },
    ): ClipboardEventLike;
    readonly prototype: ClipboardEventLike;
  };
  readonly Blob?: {
    new (
      parts?: readonly (string | ArrayBuffer | ArrayBufferView | ClipboardBlobLike)[],
      options?: { type?: string },
    ): ClipboardBlobLike;
    readonly prototype: object;
  };
  readonly DataTransfer?: { readonly prototype: object };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly getOrigin?: () => string;
  readonly isDocumentFocused?: () => boolean;
  readonly hasUserActivation?: () => boolean;
  readonly queryPermission?: (
    name: "clipboard-read" | "clipboard-write",
  ) => ClipboardPermissionState;
}

export interface ClipboardCompatHandle {
  readonly Clipboard: Function | null;
  readonly ClipboardItem: Function | null;
  readonly ClipboardEvent: Function;
  readonly ClipboardChangeEvent: Function;
  readonly clipboard: object | null;
  reset(): void;
}

type ClipboardBlobConstructor = new (
  parts?: readonly (string | ArrayBuffer | ArrayBufferView | ClipboardBlobLike)[],
  options?: { type?: string },
) => ClipboardBlobLike;

interface ParsedMime {
  readonly type: string;
  readonly subtype: string;
  readonly hasParams: boolean;
}

interface ParsedClipboardType {
  readonly canonical: string;
  readonly isWebCustom: boolean;
  readonly mime: ParsedMime;
}

interface StoredRepresentation {
  readonly type: string;
  readonly bytes: Uint8Array;
}

interface StoredClipboardEntry {
  readonly representations: readonly StoredRepresentation[];
  readonly types: readonly string[];
}

interface ClipboardItemState {
  readonly entries: ReadonlyMap<string, unknown>;
  readonly types: readonly string[];
  readonly presentationStyle: string;
}

interface ClipboardState {
  changeId: bigint;
}

interface ClipboardEventState {
  readonly clipboardData: object | null;
}

interface ClipboardChangeEventState {
  readonly types: readonly string[];
  readonly changeId: bigint;
}

const MAX_CLIPBOARD_ORIGINS = 64;
const MAX_CLIPBOARD_ITEMS = 1;
const MAX_REPRESENTATIONS_PER_ITEM = 32;
const MAX_CLIPBOARD_BYTES = 16 * 1024 * 1024;
const MAX_MIME_LENGTH = 256;
const TEXT_PLAIN = "text/plain";
const SUPPORTED_STANDARD_TYPES: ReadonlySet<string> = new Set([
  "text/plain",
  "text/html",
  "image/png",
  "text/uri-list",
  "image/svg+xml",
]);

// Intrinsics a page could replace after install: capture them so later writes still behave.
const NativePromise = Promise;
const freeze = Object.freeze;
const objectKeys = Object.keys;
const reflectGet = Reflect.get;
const isPrototypeOf = Object.prototype.isPrototypeOf;
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

const clipboardStore = new Map<string, StoredClipboardEntry>();

function isHttpTokenChar(code: number): boolean {
  if (code >= 0x30 && code <= 0x39) return true;
  if (code >= 0x41 && code <= 0x5a) return true;
  if (code >= 0x61 && code <= 0x7a) return true;
  switch (code) {
    case 0x21:
    case 0x23:
    case 0x24:
    case 0x25:
    case 0x26:
    case 0x27:
    case 0x2a:
    case 0x2b:
    case 0x2d:
    case 0x2e:
    case 0x5e:
    case 0x5f:
    case 0x60:
    case 0x7c:
    case 0x7e:
      return true;
    default:
      return false;
  }
}

function isToken(text: string): boolean {
  if (text.length === 0) return false;
  for (let index = 0; index < text.length; index += 1) {
    if (!isHttpTokenChar(text.charCodeAt(index))) return false;
  }
  return true;
}

function parseRawMime(input: string): ParsedMime | null {
  if (input.length === 0 || input.length > MAX_MIME_LENGTH) return null;
  const slash = input.indexOf("/");
  if (slash <= 0) return null;
  const type = input.slice(0, slash);
  if (!isToken(type)) return null;
  const rest = input.slice(slash + 1);
  const semicolon = rest.indexOf(";");
  const subtype = semicolon >= 0 ? rest.slice(0, semicolon) : rest;
  if (!isToken(subtype)) return null;
  return { type, subtype, hasParams: semicolon >= 0 };
}

function parseClipboardType(raw: string): ParsedClipboardType | null {
  if (raw.startsWith("web ")) {
    const mime = parseRawMime(raw.slice(4));
    if (mime === null) return null;
    return { canonical: raw, isWebCustom: true, mime };
  }
  const mime = parseRawMime(raw);
  if (mime === null) return null;
  return { canonical: raw, isWebCustom: false, mime };
}

function isBinaryClipboardType(raw: string): boolean {
  const parsed = parseClipboardType(raw);
  if (parsed === null) return true;
  if (parsed.isWebCustom) return false;
  const lower = `${parsed.mime.type.toLowerCase()}/${parsed.mime.subtype.toLowerCase()}`;
  if (lower === "image/svg+xml") return false;
  return !lower.startsWith("text/");
}

function isBlobValue(
  value: unknown,
  constructor: ClipboardBlobConstructor | undefined,
): value is ClipboardBlobLike {
  if (typeof value !== "object" || value === null) return false;
  if (constructor !== undefined && value instanceof constructor) return true;
  return (
    typeof reflectGet(value, "arrayBuffer") === "function" &&
    typeof reflectGet(value, "text") === "function"
  );
}

function touchEntry(origin: string, entry: StoredClipboardEntry): void {
  clipboardStore.delete(origin);
  clipboardStore.set(origin, entry);
  while (clipboardStore.size > MAX_CLIPBOARD_ORIGINS) {
    const oldest = clipboardStore.keys().next();
    if (oldest.done === true) return;
    clipboardStore.delete(oldest.value);
  }
}

export function resetClipboardStore(origin?: string): void {
  if (origin === undefined) {
    clipboardStore.clear();
    return;
  }
  clipboardStore.delete(origin);
}

function readDictionary(value: unknown): object {
  if (value === undefined || value === null) return {};
  if (typeof value !== "object") {
    throw new TypeError("The provided value is not a dictionary.");
  }
  return value;
}

function readStringSequence(value: unknown): readonly string[] {
  if (value === undefined || value === null) return freeze<string[]>([]);
  if (typeof value !== "object") throw new TypeError("The provided value is not a sequence.");
  const values = iterateAll(value);
  if (values === null) throw new TypeError("The provided value is not iterable.");
  const strings: string[] = [];
  for (const entry of values) strings.push(String(entry));
  return freeze(strings);
}

function iterateAll(value: object): unknown[] | null {
  const iteratorMethod = reflectGet(value, Symbol.iterator);
  if (typeof iteratorMethod !== "function") return null;
  const iterator: unknown = Reflect.apply(iteratorMethod, value, []);
  if (typeof iterator !== "object" || iterator === null) return null;
  const nextMethod = reflectGet(iterator, "next");
  if (typeof nextMethod !== "function") return null;
  const values: unknown[] = [];
  for (;;) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (typeof step !== "object" || step === null) return null;
    if (reflectGet(step, "done") === true) return values;
    values.push(reflectGet(step, "value"));
  }
}

function collectItems(value: object): unknown[] | null {
  const iteratorMethod = reflectGet(value, Symbol.iterator);
  if (typeof iteratorMethod !== "function") return null;
  const iterator: unknown = Reflect.apply(iteratorMethod, value, []);
  if (typeof iterator !== "object" || iterator === null) return null;
  const nextMethod = reflectGet(iterator, "next");
  if (typeof nextMethod !== "function") return null;
  const items: unknown[] = [];
  while (items.length <= MAX_CLIPBOARD_ITEMS) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (typeof step !== "object" || step === null) return null;
    if (reflectGet(step, "done") === true) return items;
    items.push(reflectGet(step, "value"));
  }
  return items;
}

function readPresentationStyle(options: unknown): string {
  if (options === undefined || options === null) return "unspecified";
  if (typeof options !== "object") throw new TypeError("ClipboardItem options must be an object.");
  const style = reflectGet(options, "presentationStyle");
  if (style === undefined || style === null) return "unspecified";
  const value = String(style);
  if (value === "unspecified" || value === "inline" || value === "attachment") return value;
  throw new TypeError(`'${value}' is not a valid presentationStyle.`);
}

async function resolveItemValue(value: unknown): Promise<unknown> {
  if (value instanceof NativePromise) return await value;
  return value;
}

function makeEnumerable(prototype: object, names: readonly string[]): void {
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    if (descriptor === undefined) continue;
    Object.defineProperty(prototype, name, { ...descriptor, enumerable: true });
  }
}

export function installClipboardCompat(env: ClipboardCompatEnv): ClipboardCompatHandle {
  const globalObject = env.global;
  const eventTargetPrototype = env.EventTarget.prototype;
  const eventConstructor = env.Event;
  const blobConstructor = env.Blob;
  const domExceptionConstructor = env.DOMException;
  const dataTransferPrototype = env.DataTransfer?.prototype;
  const secureContext =
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  const originOf = env.getOrigin ?? ((): string => "");
  const queryPermission = env.queryPermission;
  const isFocused = env.isDocumentFocused;

  const hasUserActivation = env.hasUserActivation;

  const itemStates = new WeakMap<object, ClipboardItemState>();
  const clipboardStates = new WeakMap<object, ClipboardState>();
  const eventStates = new WeakMap<object, ClipboardEventState>();
  const changeEventStates = new WeakMap<object, ClipboardChangeEventState>();

  function makeDomException(message: string, name: string): Error {
    if (domExceptionConstructor !== undefined) return new domExceptionConstructor(message, name);
    const error = new Error(message);
    error.name = name;
    return error;
  }

  function dispatchOn(target: object, event: object): void {
    const dispatch = reflectGet(eventTargetPrototype, "dispatchEvent");
    if (typeof dispatch !== "function") return;
    Reflect.apply(dispatch, target, [event]);
  }

  function requirePermission(name: "clipboard-read" | "clipboard-write"): void {
    if (queryPermission === undefined) return;
    const state = queryPermission(name);
    if (state === "granted") return;
    // Fail closed: clipboard-read requires an explicit grant; clipboard-write in "prompt" state
    // requires transient user activation so background scripts cannot clobber the clipboard.
    if (name === "clipboard-write" && state === "prompt" && hasUserActivation?.() === true) {
      return;
    }
    throw makeDomException(
      "The request is not allowed by the user agent or the platform in the current context.",
      "NotAllowedError",
    );
  }

  function requireFocus(): void {
    if (isFocused === undefined) return;
    if (isFocused() !== false) return;
    throw makeDomException("Document is not focused.", "NotAllowedError");
  }

  function normalizeClipboardData(value: unknown): object | null {
    if (value === undefined || value === null) return null;
    if (typeof value !== "object") throw new TypeError("clipboardData must be a DataTransfer.");
    if (dataTransferPrototype === undefined) return value;
    if (isPrototypeOf.call(dataTransferPrototype, value)) return value;
    throw new TypeError("clipboardData must be a DataTransfer.");
  }

  function constructEvent<T extends object>(type: unknown, dict: object, newTarget: Function): T {
    return Reflect.construct(
      eventConstructor,
      [
        String(type),
        {
          bubbles: Boolean(reflectGet(dict, "bubbles")),
          cancelable: Boolean(reflectGet(dict, "cancelable")),
          composed: Boolean(reflectGet(dict, "composed")),
        },
      ],
      newTarget,
    );
  }

  async function representationBytes(type: string, value: unknown): Promise<Uint8Array> {
    if (typeof value === "string") {
      if (isBinaryClipboardType(type)) {
        throw new TypeError(`ClipboardItem '${type}' requires a Blob.`);
      }
      return textEncoder.encode(value);
    }
    if (isBlobValue(value, blobConstructor)) {
      return new Uint8Array(await value.arrayBuffer());
    }
    throw new TypeError("ClipboardItem data must be a Blob or DOMString.");
  }

  async function materializeRepresentations(
    state: ClipboardItemState,
  ): Promise<StoredRepresentation[]> {
    const representations: StoredRepresentation[] = [];
    let totalBytes = 0;
    for (const [type, rawValue] of state.entries) {
      const value = await resolveItemValue(rawValue);
      const bytes = await representationBytes(type, value);
      totalBytes += bytes.byteLength;
      if (totalBytes > MAX_CLIPBOARD_BYTES) {
        throw makeDomException("Clipboard payload exceeds size limit.", "QuotaExceededError");
      }
      representations.push({ type, bytes });
    }
    return representations;
  }

  function commit(target: object, state: ClipboardState, entry: StoredClipboardEntry): void {
    touchEntry(originOf(), entry);
    state.changeId += 1n;
    dispatchOn(
      target,
      new ClipboardChangeEvent("clipboardchange", {
        types: entry.types,
        changeId: state.changeId,
      }),
    );
  }

  class ClipboardChangeEvent {
    constructor(type: unknown, eventInitDict: unknown = {}) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'ClipboardChangeEvent': 1 argument required.");
      }
      const dict = readDictionary(eventInitDict);
      const types = readStringSequence(reflectGet(dict, "types"));
      const rawChangeId = reflectGet(dict, "changeId");
      const changeId = rawChangeId === undefined || rawChangeId === null ? 0n : BigInt(rawChangeId);
      const event = constructEvent<ClipboardChangeEvent>(type, dict, new.target);
      changeEventStates.set(event, { types, changeId });
      return event;
    }

    get types(): readonly string[] {
      const state = changeEventStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      return state.types;
    }

    get changeId(): bigint {
      const state = changeEventStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      return state.changeId;
    }
  }

  class ClipboardEvent {
    constructor(type: unknown, eventInitDict: unknown = {}) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'ClipboardEvent': 1 argument required.");
      }
      const dict = readDictionary(eventInitDict);
      const clipboardData = normalizeClipboardData(reflectGet(dict, "clipboardData"));
      const event = constructEvent<ClipboardEvent>(type, dict, new.target);
      eventStates.set(event, { clipboardData });
      return event;
    }

    get clipboardData(): object | null {
      const state = eventStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      return state.clipboardData;
    }
  }

  class ClipboardItem {
    constructor(items: unknown, options: unknown = {}) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'ClipboardItem': 1 argument required.");
      }
      if (typeof items !== "object" || items === null) {
        throw new TypeError(
          "Failed to construct 'ClipboardItem': The provided value is not an object.",
        );
      }
      const presentationStyle = readPresentationStyle(options);
      const keys = objectKeys(items);
      if (keys.length === 0) {
        throw new TypeError("Failed to construct 'ClipboardItem': The provided value is empty.");
      }
      if (keys.length > MAX_REPRESENTATIONS_PER_ITEM) {
        throw new RangeError("ClipboardItem has too many representations.");
      }
      const entries = new Map<string, unknown>();
      for (const key of keys) {
        if (parseClipboardType(key) === null) {
          throw new TypeError(`Failed to construct 'ClipboardItem': '${key}' is not a valid type.`);
        }
        entries.set(key, reflectGet(items, key));
      }
      itemStates.set(this, { entries, types: freeze(keys), presentationStyle });
    }

    get types(): readonly string[] {
      const state = itemStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      return state.types;
    }

    get presentationStyle(): string {
      const state = itemStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      return state.presentationStyle;
    }

    async getType(type: unknown): Promise<ClipboardBlobLike> {
      const state = itemStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'getType': 1 argument required.");
      }
      const key = String(type);
      if (parseClipboardType(key) === null) {
        throw new TypeError(`'${key}' is not a valid clipboard MIME type.`);
      }
      if (!state.entries.has(key)) {
        throw makeDomException("The type was not found.", "NotFoundError");
      }
      const value = await resolveItemValue(state.entries.get(key));
      if (isBlobValue(value, blobConstructor)) return value;
      if (typeof value === "string") {
        if (blobConstructor === undefined) throw new TypeError("Blob is not available.");
        return new blobConstructor([value], { type: key });
      }
      throw new TypeError("ClipboardItem data must be a Blob or DOMString.");
    }

    static supports(type: unknown): boolean {
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'supports': 1 argument required.");
      }
      const raw = String(type);
      if (raw.length > MAX_MIME_LENGTH) return false;
      if (raw !== raw.trim()) return false;
      const parsed = parseClipboardType(raw);
      if (parsed === null) return false;
      if (parsed.mime.hasParams) return false;
      if (parsed.isWebCustom) return true;
      const canonical = `${parsed.mime.type.toLowerCase()}/${parsed.mime.subtype.toLowerCase()}`;
      return SUPPORTED_STANDARD_TYPES.has(canonical);
    }
  }

  class Clipboard {
    constructor() {
      throw new TypeError("Illegal constructor");
    }

    async read(): Promise<object[]> {
      const state = clipboardStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      requirePermission("clipboard-read");
      requireFocus();
      const origin = originOf();
      const entry = clipboardStore.get(origin);
      if (entry === undefined) return [];
      touchEntry(origin, entry);
      if (blobConstructor === undefined) throw new TypeError("Blob is not available.");
      const record: Record<string, ClipboardBlobLike> = {};
      for (const representation of entry.representations) {
        record[representation.type] = new blobConstructor([representation.bytes], {
          type: representation.type,
        });
      }
      return [new ClipboardItem(record)];
    }

    async readText(): Promise<string> {
      const state = clipboardStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      requirePermission("clipboard-read");
      requireFocus();
      const origin = originOf();
      const entry = clipboardStore.get(origin);
      if (entry === undefined) return "";
      touchEntry(origin, entry);
      for (const representation of entry.representations) {
        if (representation.type === TEXT_PLAIN) return textDecoder.decode(representation.bytes);
      }
      return "";
    }

    async write(data: unknown): Promise<undefined> {
      const state = clipboardStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      requirePermission("clipboard-write");
      requireFocus();
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'write' on 'Clipboard': 1 argument required.");
      }
      if (typeof data !== "object" || data === null) {
        throw new TypeError(
          "Failed to execute 'write' on 'Clipboard': The provided value is not iterable.",
        );
      }
      const collected = collectItems(data);
      if (collected === null) {
        throw new TypeError(
          "Failed to execute 'write' on 'Clipboard': The provided value is not iterable.",
        );
      }
      const items: object[] = [];
      for (const element of collected) {
        if (typeof element !== "object" || element === null || !itemStates.has(element)) {
          throw new TypeError("Failed to execute 'write' on 'Clipboard': Invalid ClipboardItem.");
        }
        items.push(element);
      }
      if (items.length > MAX_CLIPBOARD_ITEMS) {
        throw makeDomException(
          "Writing more than one ClipboardItem is not supported.",
          "NotAllowedError",
        );
      }
      const first = items[0];
      if (first === undefined) {
        touchEntry(originOf(), { representations: [], types: freeze<string[]>([]) });
        return undefined;
      }
      const itemState = itemStates.get(first);
      if (itemState === undefined) {
        throw new TypeError("Failed to execute 'write' on 'Clipboard': Invalid ClipboardItem.");
      }
      const representations = await materializeRepresentations(itemState);
      const types = freeze(representations.map((representation) => representation.type));
      commit(this, state, { representations, types });
      return undefined;
    }

    async writeText(data: unknown): Promise<undefined> {
      const state = clipboardStates.get(this);
      if (state === undefined) throw new TypeError("Illegal invocation");
      requirePermission("clipboard-write");
      requireFocus();
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required.");
      }
      const bytes = textEncoder.encode(String(data));
      if (bytes.byteLength > MAX_CLIPBOARD_BYTES) {
        throw makeDomException("Clipboard payload exceeds size limit.", "QuotaExceededError");
      }
      commit(this, state, {
        representations: [{ type: TEXT_PLAIN, bytes }],
        types: freeze([TEXT_PLAIN]),
      });
      return undefined;
    }
  }

  Object.setPrototypeOf(ClipboardChangeEvent.prototype, eventConstructor.prototype);
  Object.setPrototypeOf(ClipboardChangeEvent, eventConstructor);
  Object.setPrototypeOf(ClipboardEvent.prototype, eventConstructor.prototype);
  Object.setPrototypeOf(ClipboardEvent, eventConstructor);
  Object.setPrototypeOf(Clipboard.prototype, eventTargetPrototype);
  Object.setPrototypeOf(Clipboard, env.EventTarget);

  Object.defineProperty(ClipboardItem.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ClipboardItem",
  });
  Object.defineProperty(ClipboardEvent.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ClipboardEvent",
  });
  Object.defineProperty(ClipboardChangeEvent.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "ClipboardChangeEvent",
  });
  Object.defineProperty(Clipboard.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "Clipboard",
  });

  makeEnumerable(ClipboardItem.prototype, ["types", "presentationStyle", "getType"]);
  makeEnumerable(ClipboardEvent.prototype, ["clipboardData"]);
  makeEnumerable(ClipboardChangeEvent.prototype, ["types", "changeId"]);
  makeEnumerable(Clipboard.prototype, ["read", "readText", "write", "writeText"]);

  // Run the EventTarget constructor with Clipboard as new.target: the instance gets the base
  // class's internal slots while keeping Clipboard.prototype and its illegal constructor.
  const clipboardInstance: object = Reflect.construct(env.EventTarget, [], Clipboard);
  clipboardStates.set(clipboardInstance, { changeId: 0n });

  globalObject.ClipboardEvent = ClipboardEvent;
  globalObject.ClipboardChangeEvent = ClipboardChangeEvent;

  if (secureContext) {
    globalObject.Clipboard = Clipboard;
    globalObject.ClipboardItem = ClipboardItem;
    const navigatorPrototype: object | null =
      env.navigatorProto ?? Object.getPrototypeOf(env.navigator);
    const clipboardTarget = navigatorPrototype === null ? env.navigator : navigatorPrototype;
    Object.defineProperty(clipboardTarget, "clipboard", {
      configurable: true,
      enumerable: true,
      get(): object {
        return clipboardInstance;
      },
    });
  }

  return {
    Clipboard: secureContext ? Clipboard : null,
    ClipboardItem: secureContext ? ClipboardItem : null,
    ClipboardEvent,
    ClipboardChangeEvent,
    clipboard: secureContext ? clipboardInstance : null,
    reset(): void {
      clipboardStore.delete(originOf());
      const state = clipboardStates.get(clipboardInstance);
      if (state !== undefined) state.changeId = 0n;
    },
  };
}

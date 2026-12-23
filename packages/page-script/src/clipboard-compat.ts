// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Async Clipboard compatibility over an injected realm. The store holds one origin's data at a
// time and drops it when the origin differs.

import {
  constructInterface,
  defineMethod,
  defineStateGetter,
  domExceptionFactory,
  makeInterface,
  stateOf,
} from "@kitesurf/dom-shim/idl-install";

type BlobCtor = new (
  parts?: readonly (string | ArrayBuffer | ArrayBufferView)[],
  options?: { type?: string },
) => Blob;
type StoredRepresentation = { type: string; bytes: Uint8Array };
type StoredEntry = {
  origin: string;
  representations: readonly StoredRepresentation[];
  types: readonly string[];
};
type ItemState = {
  entries: ReadonlyMap<string, unknown>;
  types: readonly string[];
  presentationStyle: string;
};

export interface ClipboardCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  // The realm's constructors: the page shim's, not the host's generic types.
  readonly EventTarget: { new (): EventTarget; readonly prototype: EventTarget };
  readonly Event: { new (type: string, init?: EventInit): Event; readonly prototype: Event };
  readonly Blob?: BlobCtor;
  readonly DataTransfer?: { readonly prototype: object };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly getOrigin?: () => string;
  readonly isDocumentFocused?: () => boolean;
  readonly hasUserActivation?: () => boolean;
  readonly queryPermission?: (
    name: "clipboard-read" | "clipboard-write",
  ) => "granted" | "denied" | "prompt";
}

const MAX_CLIPBOARD_ITEMS = 1;
const MAX_REPRESENTATIONS_PER_ITEM = 32;
const MAX_CLIPBOARD_BYTES = 16 * 1024 * 1024;
const MAX_MIME_LENGTH = 256;
const TEXT_PLAIN = "text/plain";
const SUPPORTED_STANDARD_TYPES = new Set(
  "text/plain text/html image/png text/uri-list image/svg+xml".split(" "),
);
const MIME_PATTERN =
  /^([!#$%&'*+\-.^_\x60|~0-9A-Za-z]+)\/([!#$%&'*+\-.^_\x60|~0-9A-Za-z]+)(;[\s\S]*)?$/;

// Intrinsics a page could replace after install: capture them so later writes still behave.
const NativePromise = Promise;
const freeze = Object.freeze;
const objectKeys = Object.keys;
const reflectGet = Reflect.get;
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

let stored: StoredEntry | null = null;

function parseType(
  raw: string,
): { type: string; subtype: string; hasParams: boolean; isWebCustom: boolean } | null {
  const isWebCustom = raw.startsWith("web ");
  const body = isWebCustom ? raw.slice(4) : raw;
  if (body.length === 0 || body.length > MAX_MIME_LENGTH) return null;
  const match = MIME_PATTERN.exec(body);
  return match === null
    ? null
    : {
        type: match[1] ?? "",
        subtype: match[2] ?? "",
        hasParams: match[3] !== undefined,
        isWebCustom,
      };
}

function isBinaryType(raw: string): boolean {
  const parsed = parseType(raw);
  if (parsed === null) return true;
  if (parsed.isWebCustom) return false;
  const lower = `${parsed.type.toLowerCase()}/${parsed.subtype.toLowerCase()}`;
  return lower !== "image/svg+xml" && !lower.startsWith("text/");
}

export function resetClipboardStore(origin?: string): void {
  if (origin === undefined || stored?.origin === origin) stored = null;
}

function readDictionary(value: unknown): object {
  if (value === undefined || value === null) return {};
  if (typeof value !== "object") throw new TypeError("The provided value is not a dictionary.");
  return value;
}

function collectIterable(value: object, max: number): unknown[] | null {
  const iteratorMethod = reflectGet(value, Symbol.iterator);
  if (typeof iteratorMethod !== "function") return null;
  const iterator: unknown = Reflect.apply(iteratorMethod, value, []);
  if (typeof iterator !== "object" || iterator === null) return null;
  const nextMethod = reflectGet(iterator, "next");
  if (typeof nextMethod !== "function") return null;
  const values: unknown[] = [];
  while (values.length < max) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (typeof step !== "object" || step === null) return null;
    if (reflectGet(step, "done") === true) return values;
    values.push(reflectGet(step, "value"));
  }
  return values;
}

function readStringSequence(value: unknown): readonly string[] {
  if (value === undefined || value === null) return freeze<string[]>([]);
  if (typeof value !== "object") throw new TypeError("The provided value is not a sequence.");
  const values = collectIterable(value, Infinity);
  if (values === null) throw new TypeError("The provided value is not iterable.");
  return freeze(values.map((entry) => String(entry)));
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

const resolveItemValue = async (value: unknown): Promise<unknown> =>
  value instanceof NativePromise ? await value : value;

export function installClipboardCompat(env: ClipboardCompatEnv): { reset(): void } {
  const blobConstructor = env.Blob;
  const dataTransferPrototype = env.DataTransfer?.prototype;
  const secureContext =
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  const originOf = env.getOrigin ?? ((): string => "");
  const makeDomException = domExceptionFactory(() => env.DOMException);
  const itemStates = new WeakMap<object, ItemState>();
  const clipboardStates = new WeakMap<object, { changeId: bigint }>();
  const eventStates = new WeakMap<object, { clipboardData: object | null }>();
  const changeEventStates = new WeakMap<object, { types: readonly string[]; changeId: bigint }>();

  const currentEntry = (): StoredEntry | null => {
    if (stored !== null && stored.origin !== originOf()) stored = null;
    return stored;
  };
  const requirePermission = (name: "clipboard-read" | "clipboard-write"): void => {
    if (env.queryPermission === undefined) return;
    const state = env.queryPermission(name);
    if (state === "granted") return;
    if (name === "clipboard-write" && state === "prompt" && env.hasUserActivation?.() === true)
      return;
    throw makeDomException(
      "The request is not allowed by the user agent or the platform in the current context.",
      "NotAllowedError",
    );
  };
  const requireFocus = (): void => {
    if (env.isDocumentFocused?.() === false)
      throw makeDomException("Document is not focused.", "NotAllowedError");
  };
  const isBlob = (value: unknown): value is Blob => {
    if (typeof value !== "object" || value === null) return false;
    return (
      (blobConstructor !== undefined && value instanceof blobConstructor) ||
      (typeof reflectGet(value, "arrayBuffer") === "function" &&
        typeof reflectGet(value, "text") === "function")
    );
  };
  const materialize = async (state: ItemState): Promise<StoredRepresentation[]> => {
    const representations: StoredRepresentation[] = [];
    let totalBytes = 0;
    for (const [type, rawValue] of state.entries) {
      const value = await resolveItemValue(rawValue);
      let bytes: Uint8Array;
      if (typeof value === "string") {
        if (isBinaryType(type)) throw new TypeError(`ClipboardItem '${type}' requires a Blob.`);
        bytes = textEncoder.encode(value);
      } else if (isBlob(value)) {
        bytes = new Uint8Array(await value.arrayBuffer());
      } else {
        throw new TypeError("ClipboardItem data must be a Blob or DOMString.");
      }
      totalBytes += bytes.byteLength;
      if (totalBytes > MAX_CLIPBOARD_BYTES)
        throw makeDomException("Clipboard payload exceeds size limit.", "QuotaExceededError");
      representations.push({ type, bytes });
    }
    return representations;
  };
  // A receiver the realm created is an object; stateOf has already rejected anything else.
  const receiverOf = (receiver: unknown): object => {
    if (typeof receiver !== "object" || receiver === null) {
      throw new TypeError("Illegal invocation");
    }
    return receiver;
  };
  const commit = (
    target: object,
    state: { changeId: bigint },
    entry: Omit<StoredEntry, "origin">,
  ): void => {
    stored = { origin: originOf(), ...entry };
    state.changeId += 1n;
    const dispatch = reflectGet(env.EventTarget.prototype, "dispatchEvent");
    const event = new ClipboardChangeEvent("clipboardchange", {
      types: entry.types,
      changeId: state.changeId,
    });
    if (typeof dispatch === "function") Reflect.apply(dispatch, target, [event]);
  };

  class ClipboardChangeEvent {
    constructor(type: unknown, eventInitDict: unknown = {}) {
      if (arguments.length < 1)
        throw new TypeError("Failed to construct 'ClipboardChangeEvent': 1 argument required.");
      const dict = readDictionary(eventInitDict);
      const types = readStringSequence(reflectGet(dict, "types"));
      const raw = reflectGet(dict, "changeId");
      const event = Reflect.construct(
        env.Event,
        [
          String(type),
          {
            bubbles: Boolean(reflectGet(dict, "bubbles")),
            cancelable: Boolean(reflectGet(dict, "cancelable")),
            composed: Boolean(reflectGet(dict, "composed")),
          },
        ],
        new.target,
      );
      changeEventStates.set(event, {
        types,
        changeId: raw === undefined || raw === null ? 0n : BigInt(raw),
      });
      return event;
    }
  }
  defineStateGetter(
    ClipboardChangeEvent.prototype,
    "types",
    changeEventStates,
    (state) => state.types,
  );
  defineStateGetter(
    ClipboardChangeEvent.prototype,
    "changeId",
    changeEventStates,
    (state) => state.changeId,
  );

  class ClipboardEvent {
    constructor(type: unknown, eventInitDict: unknown = {}) {
      if (arguments.length < 1)
        throw new TypeError("Failed to construct 'ClipboardEvent': 1 argument required.");
      const dict = readDictionary(eventInitDict);
      const rawData = reflectGet(dict, "clipboardData");
      let clipboardData: object | null = null;
      if (rawData !== undefined && rawData !== null) {
        if (typeof rawData !== "object")
          throw new TypeError("clipboardData must be a DataTransfer.");
        if (
          dataTransferPrototype !== undefined &&
          !Object.prototype.isPrototypeOf.call(dataTransferPrototype, rawData)
        )
          throw new TypeError("clipboardData must be a DataTransfer.");
        clipboardData = rawData;
      }
      const event = Reflect.construct(
        env.Event,
        [
          String(type),
          {
            bubbles: Boolean(reflectGet(dict, "bubbles")),
            cancelable: Boolean(reflectGet(dict, "cancelable")),
            composed: Boolean(reflectGet(dict, "composed")),
          },
        ],
        new.target,
      );
      eventStates.set(event, { clipboardData });
      return event;
    }
  }
  defineStateGetter(
    ClipboardEvent.prototype,
    "clipboardData",
    eventStates,
    (state) => state.clipboardData,
  );

  class ClipboardItem {
    constructor(items: unknown, options: unknown = {}) {
      if (arguments.length < 1)
        throw new TypeError("Failed to construct 'ClipboardItem': 1 argument required.");
      if (typeof items !== "object" || items === null)
        throw new TypeError(
          "Failed to construct 'ClipboardItem': The provided value is not an object.",
        );
      const presentationStyle = readPresentationStyle(options);
      const keys = objectKeys(items);
      if (keys.length === 0)
        throw new TypeError("Failed to construct 'ClipboardItem': The provided value is empty.");
      if (keys.length > MAX_REPRESENTATIONS_PER_ITEM)
        throw new RangeError("ClipboardItem has too many representations.");
      const entries = new Map<string, unknown>();
      for (const key of keys) {
        if (parseType(key) === null)
          throw new TypeError(`Failed to construct 'ClipboardItem': '${key}' is not a valid type.`);
        entries.set(key, reflectGet(items, key));
      }
      itemStates.set(this, { entries, types: freeze(keys), presentationStyle });
    }
    static supports(type: unknown): boolean {
      if (arguments.length < 1)
        throw new TypeError("Failed to execute 'supports': 1 argument required.");
      const raw = String(type);
      if (raw.length > MAX_MIME_LENGTH || raw !== raw.trim()) return false;
      const parsed = parseType(raw);
      if (parsed === null || parsed.hasParams) return false;
      if (parsed.isWebCustom) return true;
      return SUPPORTED_STANDARD_TYPES.has(
        `${parsed.type.toLowerCase()}/${parsed.subtype.toLowerCase()}`,
      );
    }
  }
  defineStateGetter(ClipboardItem.prototype, "types", itemStates, (state) => state.types);
  defineStateGetter(
    ClipboardItem.prototype,
    "presentationStyle",
    itemStates,
    (state) => state.presentationStyle,
  );
  defineMethod(
    ClipboardItem.prototype,
    "getType",
    async function (this: unknown, type?: unknown): Promise<Blob> {
      const state = stateOf(itemStates, this);
      if (arguments.length < 1)
        throw new TypeError("Failed to execute 'getType': 1 argument required.");
      const key = String(type);
      if (parseType(key) === null)
        throw new TypeError(`'${key}' is not a valid clipboard MIME type.`);
      if (!state.entries.has(key))
        throw makeDomException("The type was not found.", "NotFoundError");
      const value = await resolveItemValue(state.entries.get(key));
      if (isBlob(value)) return value;
      if (typeof value === "string") {
        if (blobConstructor === undefined) throw new TypeError("Blob is not available.");
        return new blobConstructor([value], { type: key });
      }
      throw new TypeError("ClipboardItem data must be a Blob or DOMString.");
    },
    1,
  );

  const Clipboard = makeInterface(
    "Clipboard",
    (newTarget) => Reflect.construct(env.EventTarget, [], newTarget),
    env.EventTarget,
  );
  const clipboardInstance = constructInterface(Clipboard);
  clipboardStates.set(clipboardInstance, { changeId: 0n });
  defineMethod(
    Clipboard.prototype,
    "read",
    async function (this: unknown): Promise<object[]> {
      stateOf(clipboardStates, this);
      requirePermission("clipboard-read");
      requireFocus();
      const entry = currentEntry();
      if (entry === null) return [];
      if (blobConstructor === undefined) throw new TypeError("Blob is not available.");
      const record: Record<string, Blob> = {};
      for (const representation of entry.representations) {
        record[representation.type] = new blobConstructor([representation.bytes], {
          type: representation.type,
        });
      }
      return [new ClipboardItem(record)];
    },
    0,
  );
  defineMethod(
    Clipboard.prototype,
    "readText",
    async function (this: unknown): Promise<string> {
      stateOf(clipboardStates, this);
      requirePermission("clipboard-read");
      requireFocus();
      const entry = currentEntry();
      if (entry === null) return "";
      for (const representation of entry.representations) {
        if (representation.type === TEXT_PLAIN) return textDecoder.decode(representation.bytes);
      }
      return "";
    },
    0,
  );
  defineMethod(
    Clipboard.prototype,
    "write",
    async function (this: unknown, data?: unknown): Promise<undefined> {
      const self = receiverOf(this);
      const state = stateOf(clipboardStates, self);
      requirePermission("clipboard-write");
      requireFocus();
      if (arguments.length < 1)
        throw new TypeError("Failed to execute 'write' on 'Clipboard': 1 argument required.");
      if (typeof data !== "object" || data === null)
        throw new TypeError(
          "Failed to execute 'write' on 'Clipboard': The provided value is not iterable.",
        );
      const collected = collectIterable(data, MAX_CLIPBOARD_ITEMS + 1);
      if (collected === null)
        throw new TypeError(
          "Failed to execute 'write' on 'Clipboard': The provided value is not iterable.",
        );
      const items: ItemState[] = [];
      for (const element of collected) {
        const itemState =
          typeof element === "object" && element !== null ? itemStates.get(element) : undefined;
        if (itemState === undefined)
          throw new TypeError("Failed to execute 'write' on 'Clipboard': Invalid ClipboardItem.");
        items.push(itemState);
      }
      if (items.length > MAX_CLIPBOARD_ITEMS)
        throw makeDomException(
          "Writing more than one ClipboardItem is not supported.",
          "NotAllowedError",
        );
      const first = items[0];
      if (first === undefined) {
        stored = { origin: originOf(), representations: [], types: freeze<string[]>([]) };
        return undefined;
      }
      const representations = await materialize(first);
      commit(self, state, {
        representations,
        types: freeze(representations.map((entry) => entry.type)),
      });
      return undefined;
    },
    1,
  );
  defineMethod(
    Clipboard.prototype,
    "writeText",
    async function (this: unknown, data?: unknown): Promise<undefined> {
      const self = receiverOf(this);
      const state = stateOf(clipboardStates, self);
      requirePermission("clipboard-write");
      requireFocus();
      if (arguments.length < 1)
        throw new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required.");
      const bytes = textEncoder.encode(String(data));
      if (bytes.byteLength > MAX_CLIPBOARD_BYTES)
        throw makeDomException("Clipboard payload exceeds size limit.", "QuotaExceededError");
      commit(self, state, {
        representations: [{ type: TEXT_PLAIN, bytes }],
        types: freeze([TEXT_PLAIN]),
      });
      return undefined;
    },
    1,
  );

  Object.setPrototypeOf(ClipboardChangeEvent.prototype, env.Event.prototype);
  Object.setPrototypeOf(ClipboardChangeEvent, env.Event);
  Object.setPrototypeOf(ClipboardEvent.prototype, env.Event.prototype);
  Object.setPrototypeOf(ClipboardEvent, env.Event);
  for (const [ctor, name] of [
    [ClipboardItem, "ClipboardItem"],
    [ClipboardEvent, "ClipboardEvent"],
    [ClipboardChangeEvent, "ClipboardChangeEvent"],
  ] as const) {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
  }
  env.global.ClipboardEvent = ClipboardEvent;
  env.global.ClipboardChangeEvent = ClipboardChangeEvent;
  if (secureContext) {
    env.global.Clipboard = Clipboard;
    env.global.ClipboardItem = ClipboardItem;
    const navigatorPrototype: object | null =
      env.navigatorProto ?? Object.getPrototypeOf(env.navigator);
    const clipboardTarget = navigatorPrototype === null ? env.navigator : navigatorPrototype;
    Object.defineProperty(clipboardTarget, "clipboard", {
      configurable: true,
      enumerable: true,
      get: (): object => clipboardInstance,
    });
  }
  return {
    reset(): void {
      if (stored?.origin === originOf()) stored = null;
      const state = clipboardStates.get(clipboardInstance);
      if (state !== undefined) state.changeId = 0n;
    },
  };
}

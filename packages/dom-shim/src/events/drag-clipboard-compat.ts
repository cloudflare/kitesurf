// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DragEvent and ClipboardEvent WebIDL init validation over the shim's event classes.
// DataTransfer lives in file-input.ts with File and FileList.

import type * as Idl from "../idl/types.generated.js";
import { KsDataTransfer, KsDataTransferItem, KsDataTransferItemList } from "../file-input.js";
import { KsDragEvent, KsEvent } from "./event.js";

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
const MOUSE_EVENT_INIT_KEYS: readonly string[] = [
  ...UI_EVENT_INIT_KEYS,
  ...MODIFIER_INIT_KEYS,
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

function assertDictionaryInit(init: unknown, iface: string): object | null {
  if (init === undefined || init === null) return null;
  if (typeof init !== "object" && typeof init !== "function") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
}

export interface ClipboardEventInit extends Idl.EventInit {
  clipboardData?: Idl.DataTransfer | null;
}

export type DataTransferPredicate = (value: unknown) => value is Idl.DataTransfer;

function defaultIsDataTransfer(value: unknown): value is Idl.DataTransfer {
  return value instanceof KsDataTransfer;
}

const compatDragEvents = new WeakMap<Function, typeof KsDragEvent>();

type DragEventInitArg = NonNullable<ConstructorParameters<typeof KsDragEvent>[1]>;

function readDataTransferMember(
  dict: object | null,
  iface: "DragEvent" | "ClipboardEvent",
  member: "dataTransfer" | "clipboardData",
  isDataTransfer: DataTransferPredicate,
): Idl.DataTransfer | null {
  const value: unknown = dict === null ? undefined : Reflect.get(dict, member);
  if (value === undefined || value === null) return null;
  if (!isDataTransfer(value)) {
    throw new TypeError(
      `Failed to construct '${iface}': member ${member} is not of type 'DataTransfer'.`,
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
      const dataTransfer = readDataTransferMember(
        dict,
        "DragEvent",
        "dataTransfer",
        isDataTransfer,
      );
      const members: Record<string, unknown> = {};
      if (dict !== null) {
        for (const key of MOUSE_EVENT_INIT_KEYS) {
          const value: unknown = Reflect.get(dict, key);
          if (value !== undefined) members[key] = value;
        }
      }
      const safeInit: DragEventInitArg = { ...members, dataTransfer };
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

export class KsClipboardEvent extends KsEvent {
  constructor(type: string, init?: ClipboardEventInit | null) {
    super(type, init);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'constructor' on 'ClipboardEvent': 1 argument required, but only 0 " +
          "present.",
      );
    }
    const dict = assertDictionaryInit(init, "ClipboardEvent");
    clipboardEventData.set(
      this,
      readDataTransferMember(dict, "ClipboardEvent", "clipboardData", defaultIsDataTransfer),
    );
  }

  get clipboardData(): Idl.DataTransfer | null {
    if (!Object.prototype.isPrototypeOf.call(KsClipboardEvent.prototype, this)) {
      throw new TypeError("Illegal invocation");
    }
    return clipboardEventData.get(this) ?? null;
  }
}

// The IDL constructor takes one required argument, so the interface length is 1.
Object.defineProperties(KsClipboardEvent, {
  name: { value: "ClipboardEvent", writable: false, enumerable: false, configurable: true },
  length: { value: 1, writable: false, enumerable: false, configurable: true },
});
Object.defineProperty(KsClipboardEvent.prototype, Symbol.toStringTag, {
  value: "ClipboardEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});

export interface DragClipboardCompatResult {
  readonly DragEvent: typeof KsDragEvent;
  readonly ClipboardEvent: typeof KsClipboardEvent;
  readonly DataTransfer: typeof KsDataTransfer;
  readonly DataTransferItem: typeof KsDataTransferItem;
  readonly DataTransferItemList: typeof KsDataTransferItemList;
}

/** Builds the DragEvent and ClipboardEvent compat interfaces plus the DataTransfer classes. */
export function createDragClipboardCompat(
  BaseDragEvent: typeof KsDragEvent = KsDragEvent,
): DragClipboardCompatResult {
  return {
    DragEvent: createCompatDragEvent(BaseDragEvent),
    ClipboardEvent: KsClipboardEvent,
    DataTransfer: KsDataTransfer,
    DataTransferItem: KsDataTransferItem,
    DataTransferItemList: KsDataTransferItemList,
  };
}

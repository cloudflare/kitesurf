// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Publishes the modern event interfaces the pinned IDL requires but the shim did
// not define: ToggleEvent, CommandEvent, FormDataEvent, PageSwapEvent,
// PageRevealEvent and ProgressEvent, plus MouseEvent's CSSOM View offsets and
// the device-orientation permission entry points.

import type * as Idl from "../idl/types.generated.js";
import { FormData as KsFormData } from "../form-data.js";
import { finalizeInterface, idlInterfaceMeta } from "../webidl.js";
import { KsDeviceMotionEvent, KsDeviceOrientationEvent, KsEvent, KsMouseEvent } from "./event.js";

type InterfaceObject = Function & { readonly prototype: object };

export class KsToggleEvent extends KsEvent implements Idl.ToggleEvent {
  readonly #oldState: string;
  readonly #newState: string;
  readonly #source: Idl.Element | null;

  // Arguments are checked after super() because a class with private fields
  // cannot run statements before its super() call.
  constructor(type: string, init?: Idl.ToggleEventInit | null) {
    super(type, init);
    requireArguments("ToggleEvent", 1, arguments.length);
    const dict = initDictionary(init, "ToggleEvent");
    this.#oldState = domStringMember(dict, "oldState");
    this.#newState = domStringMember(dict, "newState");
    this.#source = elementOrNull(initMember(dict, "source"), "ToggleEvent", "source");
  }

  get oldState(): string {
    return this.#oldState;
  }

  get newState(): string {
    return this.#newState;
  }

  get source(): Idl.Element | null {
    return this.#source;
  }
}

export class KsCommandEvent extends KsEvent implements Idl.CommandEvent {
  readonly #source: Idl.Element | null;
  readonly #command: string;

  constructor(type: string, init?: Idl.CommandEventInit | null) {
    super(type, init);
    requireArguments("CommandEvent", 1, arguments.length);
    const dict = initDictionary(init, "CommandEvent");
    this.#source = elementOrNull(initMember(dict, "source"), "CommandEvent", "source");
    this.#command = domStringMember(dict, "command");
  }

  get source(): Idl.Element | null {
    return this.#source;
  }

  get command(): string {
    return this.#command;
  }
}

const REQUIRED_FORM_DATA =
  "Failed to construct 'FormDataEvent': Failed to read the 'formData' property from " +
  "'FormDataEventInit': Required member is undefined.";
const CONVERT_FORM_DATA =
  "Failed to construct 'FormDataEvent': Failed to read the 'formData' property from " +
  "'FormDataEventInit': Failed to convert value to 'FormData'.";

export class KsFormDataEvent extends KsEvent implements Idl.FormDataEvent {
  readonly #formData: Idl.FormData;

  // FormDataEventInit and its formData member are both required (HTML §4.10.21.4).
  constructor(type: string, init: Idl.FormDataEventInit) {
    super(type, init);
    requireArguments("FormDataEvent", 2, arguments.length);
    const dict = initDictionary(init, "FormDataEvent");
    const formData = initMember(dict, "formData");
    if (formData === undefined || formData === null) throw new TypeError(REQUIRED_FORM_DATA);
    if (!isFormData(formData)) throw new TypeError(CONVERT_FORM_DATA);
    this.#formData = formData;
  }

  get formData(): Idl.FormData {
    return this.#formData;
  }
}

export class KsPageSwapEvent extends KsEvent implements Idl.PageSwapEvent {
  readonly #activation: Idl.NavigationActivation | null;
  readonly #viewTransition: unknown;

  constructor(type: string, init?: Idl.PageSwapEventInit | null) {
    super(type, init);
    requireArguments("PageSwapEvent", 1, arguments.length);
    const dict = initDictionary(init, "PageSwapEvent");
    this.#activation = objectOrNull(initMember(dict, "activation"), "PageSwapEvent", "activation");
    this.#viewTransition = objectOrNull(
      initMember(dict, "viewTransition"),
      "PageSwapEvent",
      "viewTransition",
    );
  }

  get activation(): Idl.NavigationActivation | null {
    return this.#activation;
  }

  get viewTransition(): unknown {
    return this.#viewTransition;
  }
}

export class KsPageRevealEvent extends KsEvent implements Idl.PageRevealEvent {
  readonly #viewTransition: unknown;

  constructor(type: string, init?: Idl.PageRevealEventInit | null) {
    super(type, init);
    requireArguments("PageRevealEvent", 1, arguments.length);
    const dict = initDictionary(init, "PageRevealEvent");
    this.#viewTransition = objectOrNull(
      initMember(dict, "viewTransition"),
      "PageRevealEvent",
      "viewTransition",
    );
  }

  get viewTransition(): unknown {
    return this.#viewTransition;
  }
}

export class KsProgressEvent extends KsEvent implements Idl.ProgressEvent {
  readonly #lengthComputable: boolean;
  readonly #loaded: number;
  readonly #total: number;

  constructor(type: string, init?: Idl.ProgressEventInit | null) {
    super(type, init);
    requireArguments("ProgressEvent", 1, arguments.length);
    const dict = initDictionary(init, "ProgressEvent");
    this.#lengthComputable = Boolean(initMember(dict, "lengthComputable"));
    this.#loaded = doubleMember(dict, "loaded", "ProgressEvent");
    this.#total = doubleMember(dict, "total", "ProgressEvent");
  }

  get lengthComputable(): boolean {
    return this.#lengthComputable;
  }

  get loaded(): number {
    return this.#loaded;
  }

  get total(): number {
    return this.#total;
  }
}

// CSSOM View §11.1 gives MouseEvent an offsetX/offsetY pair, and UI Events keeps
// the legacy layerX/layerY pair that the pinned IDL still lists.
export function patchMouseEventPrototype(mouseEventCtor: InterfaceObject = KsMouseEvent): void {
  const ctor = mouseEventCtor;
  defineAccessor(ctor, "offsetX", function offsetX(this: unknown) {
    return offsetCoordinate(this, ctor, "x");
  });
  defineAccessor(ctor, "offsetY", function offsetY(this: unknown) {
    return offsetCoordinate(this, ctor, "y");
  });
  defineAccessor(ctor, "layerX", function layerX(this: unknown) {
    return pageCoordinate(this, ctor, "x");
  });
  defineAccessor(ctor, "layerY", function layerY(this: unknown) {
    return pageCoordinate(this, ctor, "y");
  });
}

// DeviceOrientation's static requestPermission() only exists on secure, interactive
// windows; the shim has no permission prompt, so it grants and never rejects.
export function patchDeviceEventPermissions(
  deviceMotionCtor: InterfaceObject = KsDeviceMotionEvent,
  deviceOrientationCtor: InterfaceObject = KsDeviceOrientationEvent,
): void {
  defineRequestPermission(deviceMotionCtor);
  defineRequestPermission(deviceOrientationCtor);
}

export interface ModernEventGlobalsTarget {
  ToggleEvent?: unknown;
  CommandEvent?: unknown;
  FormDataEvent?: unknown;
  PageSwapEvent?: unknown;
  PageRevealEvent?: unknown;
  ProgressEvent?: unknown;
  MouseEvent?: InterfaceObject;
  DeviceMotionEvent?: InterfaceObject;
  DeviceOrientationEvent?: InterfaceObject;
  Event?: InterfaceObject;
}

export function installModernEventIdlGaps(target?: ModernEventGlobalsTarget): {
  ToggleEvent: typeof KsToggleEvent;
  CommandEvent: typeof KsCommandEvent;
  FormDataEvent: typeof KsFormDataEvent;
  PageSwapEvent: typeof KsPageSwapEvent;
  PageRevealEvent: typeof KsPageRevealEvent;
  ProgressEvent: typeof KsProgressEvent;
} {
  const parent = target?.Event ?? KsEvent;
  finalizeInterface(KsToggleEvent, idlInterfaceMeta("ToggleEvent", { parent, brandAttrs: true }));
  finalizeInterface(KsCommandEvent, idlInterfaceMeta("CommandEvent", { parent, brandAttrs: true }));
  finalizeInterface(
    KsFormDataEvent,
    idlInterfaceMeta("FormDataEvent", { parent, brandAttrs: true }),
  );
  finalizeInterface(
    KsPageSwapEvent,
    idlInterfaceMeta("PageSwapEvent", { parent, brandAttrs: true }),
  );
  finalizeInterface(
    KsPageRevealEvent,
    idlInterfaceMeta("PageRevealEvent", { parent, brandAttrs: true }),
  );
  finalizeInterface(
    KsProgressEvent,
    idlInterfaceMeta("ProgressEvent", { parent, brandAttrs: true }),
  );
  patchMouseEventPrototype(target?.MouseEvent);
  patchDeviceEventPermissions(target?.DeviceMotionEvent, target?.DeviceOrientationEvent);
  if (target) {
    defineGlobal(target, "ToggleEvent", KsToggleEvent);
    defineGlobal(target, "CommandEvent", KsCommandEvent);
    defineGlobal(target, "FormDataEvent", KsFormDataEvent);
    defineGlobal(target, "PageSwapEvent", KsPageSwapEvent);
    defineGlobal(target, "PageRevealEvent", KsPageRevealEvent);
    defineGlobal(target, "ProgressEvent", KsProgressEvent);
  }
  return {
    ToggleEvent: KsToggleEvent,
    CommandEvent: KsCommandEvent,
    FormDataEvent: KsFormDataEvent,
    PageSwapEvent: KsPageSwapEvent,
    PageRevealEvent: KsPageRevealEvent,
    ProgressEvent: KsProgressEvent,
  };
}

const EMPTY_INIT: object = Object.freeze({});

function requireArguments(iface: string, required: number, present: number): void {
  if (present >= required) return;
  const plural = required === 1 ? "argument" : "arguments";
  throw new TypeError(
    `Failed to construct '${iface}': ${required} ${plural} required, but only ${present} present.`,
  );
}

// WebIDL dictionary conversion: a primitive is not a dictionary and throws.
function initDictionary(init: unknown, iface: string): object {
  if (init === undefined || init === null) return EMPTY_INIT;
  if (typeof init !== "object") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
}

function initMember(init: object, member: string): unknown {
  return Reflect.get(init, member);
}

function domStringMember(init: object, member: string): string {
  const value = initMember(init, member);
  return value === undefined ? "" : String(value);
}

// The shim's Element instances carry nodeType 1, so a foreign object can be
// rejected without importing the Element class into this module.
function elementOrNull(value: unknown, iface: string, member: string): Idl.Element | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "object" || Reflect.get(value, "nodeType") !== 1) {
    throw new TypeError(`Failed to construct '${iface}': member ${member} is not of type Element.`);
  }
  return value as Idl.Element;
}

function objectOrNull(value: unknown, iface: string, member: string): object | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "object" && typeof value !== "function") {
    throw new TypeError(`Failed to construct '${iface}': member ${member} is not of type object.`);
  }
  return value;
}

// WebIDL `double` rejects the non-finite values and preserves every other one.
function doubleMember(init: object, member: string, iface: string): number {
  const value = initMember(init, member);
  if (value === undefined) return 0;
  const n = Number(value);
  if (!Number.isFinite(n)) {
    throw new TypeError(
      `Failed to construct '${iface}': Failed to read the '${member}' property from ` +
        `'${iface}Init': The provided double value is non-finite.`,
    );
  }
  return n === 0 ? 0 : n;
}

function isFormData(value: unknown): value is Idl.FormData {
  if (value instanceof KsFormData) return true;
  const globalFormData: unknown = Reflect.get(globalThis, "FormData");
  return typeof globalFormData === "function" && value instanceof globalFormData;
}

interface MouseEventCoordinates {
  readonly clientX: number;
  readonly clientY: number;
  readonly pageX: number;
  readonly pageY: number;
  readonly target: unknown;
  readonly eventPhase: number;
}

function assertMouseEventReceiver(receiver: unknown, ctor: InterfaceObject): MouseEventCoordinates {
  if (
    receiver === null ||
    (typeof receiver !== "object" && typeof receiver !== "function") ||
    !ctor.prototype.isPrototypeOf(receiver)
  ) {
    throw new TypeError("Illegal invocation");
  }
  return receiver as MouseEventCoordinates;
}

// The target's border box origin, or null when the target cannot report one.
function rectOrigin(target: unknown): { left: number; top: number } | null {
  if (target === null || typeof target !== "object") return null;
  if (Reflect.get(target, "nodeType") !== 1) return null;
  const getRect: unknown = Reflect.get(target, "getBoundingClientRect");
  if (typeof getRect !== "function") return null;
  const rect: unknown = Reflect.apply(getRect, target, []);
  if (rect === null || typeof rect !== "object") return null;
  const left: unknown = Reflect.get(rect, "left");
  const top: unknown = Reflect.get(rect, "top");
  if (typeof left !== "number" || typeof top !== "number") return null;
  return { left, top };
}

function offsetCoordinate(receiver: unknown, ctor: InterfaceObject, axis: "x" | "y"): number {
  const event = assertMouseEventReceiver(receiver, ctor);
  const client = axis === "x" ? event.clientX : event.clientY;
  const page = axis === "x" ? event.pageX : event.pageY;
  // An event that has not been dispatched reports its page coordinate.
  if (event.target == null && event.eventPhase === 0) return page;
  const origin = rectOrigin(event.target);
  if (origin === null) return client;
  const offset = client - (axis === "x" ? origin.left : origin.top);
  return Number.isFinite(offset) ? offset : client;
}

function pageCoordinate(receiver: unknown, ctor: InterfaceObject, axis: "x" | "y"): number {
  const event = assertMouseEventReceiver(receiver, ctor);
  return axis === "x" ? event.pageX : event.pageY;
}

function defineAccessor(ctor: InterfaceObject, name: string, get: (this: unknown) => number): void {
  const current = Object.getOwnPropertyDescriptor(ctor.prototype, name);
  if (current && !current.configurable) return;
  Object.defineProperty(ctor.prototype, name, {
    get,
    set: undefined,
    enumerable: true,
    configurable: true,
  });
}

function defineRequestPermission(ctor: InterfaceObject | undefined): void {
  if (!ctor) return;
  const current = Object.getOwnPropertyDescriptor(ctor, "requestPermission");
  if (current && !current.configurable) return;
  Object.defineProperty(ctor, "requestPermission", {
    value: function requestPermission(): Promise<"granted"> {
      return Promise.resolve("granted");
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

function defineGlobal(target: object, name: string, value: unknown): void {
  const current = Object.getOwnPropertyDescriptor(target, name);
  if (current && !current.configurable) return;
  Object.defineProperty(target, name, {
    value,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pointer Events Level 3 and Input Events compatibility: tilt/spherical angle
// conversion, WebIDL init coercion, the SecureContext gate on getCoalescedEvents,
// InputEvent.dataTransfer with frozen target ranges, and pointer capture.
// Everything is exported as installers so the central wiring stays small.

import type * as Idl from "../idl/types.generated.js";
import { KsInputEvent, KsPointerEvent } from "./event.js";

type InterfaceObject = Function & { readonly prototype: object };
type CaptureEventType = "gotpointercapture" | "lostpointercapture";

const RAD_TO_DEG = 180 / Math.PI;
const HALF_PI = Math.PI / 2;
const THREE_HALF_PI = (3 * Math.PI) / 2;
const TWO_PI = 2 * Math.PI;
const QUADRANT_EPSILON = 1e-12;
const MAX_ACTIVE_POINTERS = 64;
const MAX_POINTER_SUB_EVENTS = 64;
const MAX_TARGET_RANGES = 64;
const EMPTY_INIT: object = Object.freeze({});

// ---------------------------------------------------------------------------
// Pointer angle conversion (Pointer Events Level 3 §4.1.1)

export interface PointerAnglesInput {
  readonly tiltX?: unknown;
  readonly tiltY?: unknown;
  readonly altitudeAngle?: unknown;
  readonly azimuthAngle?: unknown;
}

export interface ResolvedPointerAngles {
  readonly tiltX: number;
  readonly tiltY: number;
  readonly altitudeAngle: number;
  readonly azimuthAngle: number;
}

function normalizeZero(value: number): number {
  return value === 0 ? 0 : value;
}

function nearQuadrant(value: number, target: number): boolean {
  return Math.abs(value - target) <= QUADRANT_EPSILON;
}

export function tiltToSpherical(
  tiltX: number,
  tiltY: number,
): { altitudeAngle: number; azimuthAngle: number } {
  const x = normalizeZero(tiltX);
  const y = normalizeZero(tiltY);
  const tiltXRad = (x * Math.PI) / 180;
  const tiltYRad = (y * Math.PI) / 180;
  return {
    altitudeAngle: altitudeFromTilt(x, y, tiltXRad, tiltYRad),
    azimuthAngle: azimuthFromTilt(x, y, tiltXRad, tiltYRad),
  };
}

function azimuthFromTilt(x: number, y: number, xRad: number, yRad: number): number {
  if (x === 0) return y > 0 ? HALF_PI : y < 0 ? THREE_HALF_PI : 0;
  if (y === 0) return x < 0 ? Math.PI : 0;
  if (Math.abs(x) === 90 || Math.abs(y) === 90) return 0;
  const azimuth = Math.atan2(Math.tan(yRad), Math.tan(xRad));
  return azimuth < 0 ? azimuth + TWO_PI : azimuth;
}

function altitudeFromTilt(x: number, y: number, xRad: number, yRad: number): number {
  if (Math.abs(x) === 90 || Math.abs(y) === 90) return 0;
  if (x === 0) return HALF_PI - Math.abs(yRad);
  if (y === 0) return HALF_PI - Math.abs(xRad);
  const tanX = Math.tan(xRad);
  const tanY = Math.tan(yRad);
  return Math.atan(1 / Math.sqrt(tanX * tanX + tanY * tanY));
}

export function sphericalToTilt(
  altitudeAngle: number,
  azimuthAngle: number,
): { tiltX: number; tiltY: number } {
  const altitude = normalizeZero(altitudeAngle);
  const azimuth = normalizeZero(azimuthAngle);
  if (altitude === 0) return tiltAtHorizon(azimuth);
  if (Math.abs(altitude - HALF_PI) <= QUADRANT_EPSILON) return { tiltX: 0, tiltY: 0 };
  const tanAltitude = Math.tan(altitude);
  const tiltX = Math.round(Math.atan(Math.cos(azimuth) / tanAltitude) * RAD_TO_DEG);
  const tiltY = Math.round(Math.atan(Math.sin(azimuth) / tanAltitude) * RAD_TO_DEG);
  return { tiltX: normalizeZero(tiltX), tiltY: normalizeZero(tiltY) };
}

function tiltAtHorizon(azimuthAngle: number): { tiltX: number; tiltY: number } {
  const azimuth = ((azimuthAngle % TWO_PI) + TWO_PI) % TWO_PI;
  if (nearQuadrant(azimuth, 0) || nearQuadrant(azimuth, TWO_PI)) return { tiltX: 90, tiltY: 0 };
  if (nearQuadrant(azimuth, HALF_PI)) return { tiltX: 0, tiltY: 90 };
  if (nearQuadrant(azimuth, Math.PI)) return { tiltX: -90, tiltY: 0 };
  if (nearQuadrant(azimuth, THREE_HALF_PI)) return { tiltX: 0, tiltY: -90 };
  return {
    tiltX: Math.cos(azimuth) >= 0 ? 90 : -90,
    tiltY: Math.sin(azimuth) >= 0 ? 90 : -90,
  };
}

export function resolvePointerAngles(
  init: PointerAnglesInput | null | undefined,
): ResolvedPointerAngles {
  const hasTilt = init?.tiltX !== undefined || init?.tiltY !== undefined;
  const hasSpherical = init?.altitudeAngle !== undefined || init?.azimuthAngle !== undefined;
  if (!hasTilt && !hasSpherical) {
    return { tiltX: 0, tiltY: 0, altitudeAngle: HALF_PI, azimuthAngle: 0 };
  }
  const tiltX = init?.tiltX === undefined ? 0 : toLong(init.tiltX);
  const tiltY = init?.tiltY === undefined ? 0 : toLong(init.tiltY);
  const altitudeAngle =
    init?.altitudeAngle === undefined
      ? HALF_PI
      : toFiniteDouble(init.altitudeAngle, "altitudeAngle");
  const azimuthAngle =
    init?.azimuthAngle === undefined ? 0 : toFiniteDouble(init.azimuthAngle, "azimuthAngle");
  // A mixed init keeps both provided sets verbatim; each omitted member defaults.
  if (hasTilt && hasSpherical) return { tiltX, tiltY, altitudeAngle, azimuthAngle };
  if (hasTilt) {
    const spherical = tiltToSpherical(tiltX, tiltY);
    return { tiltX, tiltY, ...spherical };
  }
  return { ...sphericalToTilt(altitudeAngle, azimuthAngle), altitudeAngle, azimuthAngle };
}

// ---------------------------------------------------------------------------
// WebIDL coercion helpers

function initDictionary(init: unknown, iface: string): object {
  if (init === undefined || init === null) return EMPTY_INIT;
  if (typeof init !== "object" && typeof init !== "function") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
}

function toLong(value: unknown): number {
  return Number(value) | 0;
}

function toFiniteDouble(value: unknown, member: string): number {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) {
    throw new TypeError(
      `Failed to construct 'PointerEvent': member ${member} is a non-finite number.`,
    );
  }
  return numeric === 0 ? 0 : numeric;
}

export interface NormalizedPointerEventInit extends Idl.PointerEventInit {
  coalescedEvents: Idl.PointerEvent[];
  predictedEvents: Idl.PointerEvent[];
}

function copyEventDict(dict: object, keys: readonly string[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const key of keys) {
    const value: unknown = Reflect.get(dict, key);
    if (value !== undefined) out[key] = value;
  }
  return out;
}

const MOUSE_EVENT_INIT_KEYS = [
  "bubbles",
  "cancelable",
  "composed",
  "view",
  "detail",
  "screenX",
  "screenY",
  "clientX",
  "clientY",
  "ctrlKey",
  "shiftKey",
  "altKey",
  "metaKey",
  "button",
  "buttons",
  "relatedTarget",
  "movementX",
  "movementY",
  "offsetX",
  "offsetY",
  "pageX",
  "pageY",
  "layerX",
  "layerY",
] as const;

const INPUT_EVENT_INIT_KEYS = [
  "bubbles",
  "cancelable",
  "composed",
  "view",
  "detail",
  "data",
  "isComposing",
  "inputType",
] as const;

export function normalizePointerEventInit(init: unknown): NormalizedPointerEventInit {
  const dict = initDictionary(init, "PointerEvent");
  const normalized: NormalizedPointerEventInit = {
    ...copyEventDict(dict, MOUSE_EVENT_INIT_KEYS),
    coalescedEvents: [],
    predictedEvents: [],
  };
  const angles = resolvePointerAngles(dict as PointerAnglesInput);
  normalized.pointerId = toLong(Reflect.get(dict, "pointerId"));
  const width: unknown = Reflect.get(dict, "width");
  const height: unknown = Reflect.get(dict, "height");
  const pressure: unknown = Reflect.get(dict, "pressure");
  const tangentialPressure: unknown = Reflect.get(dict, "tangentialPressure");
  normalized.width = toFiniteDouble(width === undefined ? 1 : width, "width");
  normalized.height = toFiniteDouble(height === undefined ? 1 : height, "height");
  normalized.pressure = toFiniteDouble(pressure === undefined ? 0 : pressure, "pressure");
  normalized.tangentialPressure = toFiniteDouble(
    tangentialPressure === undefined ? 0 : tangentialPressure,
    "tangentialPressure",
  );
  normalized.tiltX = angles.tiltX;
  normalized.tiltY = angles.tiltY;
  normalized.twist = toLong(Reflect.get(dict, "twist"));
  normalized.altitudeAngle = angles.altitudeAngle;
  normalized.azimuthAngle = angles.azimuthAngle;
  const pointerType: unknown = Reflect.get(dict, "pointerType");
  normalized.pointerType = pointerType === undefined ? "" : String(pointerType);
  normalized.isPrimary = Boolean(Reflect.get(dict, "isPrimary"));
  normalized.persistentDeviceId = toLong(Reflect.get(dict, "persistentDeviceId"));
  normalized.coalescedEvents = readPointerSubEvents(
    Reflect.get(dict, "coalescedEvents"),
    "coalescedEvents",
  );
  normalized.predictedEvents = readPointerSubEvents(
    Reflect.get(dict, "predictedEvents"),
    "predictedEvents",
  );
  return normalized;
}

function readPointerSubEvents(value: unknown, member: string): Idl.PointerEvent[] {
  if (value === undefined) return [];
  if (value === null || typeof value !== "object" || !(Symbol.iterator in value)) {
    throw new TypeError(`Failed to construct 'PointerEvent': member ${member} is not iterable.`);
  }
  const events: Idl.PointerEvent[] = [];
  for (const item of value as Iterable<unknown>) {
    if (events.length >= MAX_POINTER_SUB_EVENTS) break;
    if (item === null || typeof item !== "object") {
      throw new TypeError(
        `Failed to construct 'PointerEvent': member ${member} contains a non-event value.`,
      );
    }
    events.push(item as Idl.PointerEvent);
  }
  return events;
}

// ---------------------------------------------------------------------------
// PointerEvent wrapper and SecureContext gate

const compatPointerEvents = new WeakMap<Function, typeof KsPointerEvent>();

// A proxy keeps the real interface prototype chain (PointerEvent.prototype's
// [[Prototype]] stays MouseEvent.prototype) while normalizing every init.
export function createCompatPointerEvent(
  baseCtor: typeof KsPointerEvent = KsPointerEvent,
): typeof KsPointerEvent {
  const cached = compatPointerEvents.get(baseCtor);
  if (cached !== undefined) return cached;
  const compat = new Proxy(baseCtor, {
    construct(target, args, newTarget) {
      if (args.length < 1) {
        throw new TypeError(
          "Failed to construct 'PointerEvent': 1 argument required, but only 0 present.",
        );
      }
      return Reflect.construct(target, [args[0], normalizePointerEventInit(args[1])], newTarget);
    },
  });
  Object.defineProperty(baseCtor.prototype, "constructor", {
    value: compat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  compatPointerEvents.set(baseCtor, compat);
  return compat;
}

const pointerMethodBackups = new WeakMap<object, PropertyDescriptor>();

function definePointerMethod(proto: object, value: Function): void {
  Object.defineProperty(proto, "getCoalescedEvents", {
    value,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

// In a non-secure context the operation is absent from the interface; the
// backup restores the original descriptor if the same realm later becomes secure.
export function applyPointerSecureContextGate(
  pointerEventProto: object,
  isSecureContext: boolean,
): void {
  const current = Object.getOwnPropertyDescriptor(pointerEventProto, "getCoalescedEvents");
  if (isSecureContext) {
    const currentValue: unknown = current?.value;
    if (typeof currentValue === "function") {
      definePointerMethod(pointerEventProto, currentValue);
      return;
    }
    const backup = pointerMethodBackups.get(pointerEventProto);
    if (backup !== undefined) {
      Object.defineProperty(pointerEventProto, "getCoalescedEvents", backup);
      return;
    }
    const inherited: unknown = Reflect.get(pointerEventProto, "getCoalescedEvents");
    if (typeof inherited === "function") {
      definePointerMethod(pointerEventProto, function getCoalescedEvents(this: unknown): unknown[] {
        const result: unknown = Reflect.apply(inherited, this, []);
        return Array.isArray(result) ? result : [];
      });
    }
    return;
  }
  if (current === undefined || !current.configurable) return;
  pointerMethodBackups.set(pointerEventProto, current);
  Reflect.deleteProperty(pointerEventProto, "getCoalescedEvents");
}

// ---------------------------------------------------------------------------
// InputEvent compatibility

export interface StaticRangeLike {
  readonly startContainer: unknown;
  readonly startOffset: number;
  readonly endContainer: unknown;
  readonly endOffset: number;
  readonly collapsed: boolean;
}

const inputEventDataTransfer = new WeakMap<object, Idl.DataTransfer | null>();
const inputEventFrozenRanges = new WeakMap<object, readonly StaticRangeLike[]>();
const patchedInputEventProtos = new WeakSet<object>();

interface ShimInputEventInit extends Idl.InputEventInit {
  targetRanges?: unknown[];
}

function toDataTransfer(value: unknown): Idl.DataTransfer | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "object") {
    throw new TypeError(
      "Failed to construct 'InputEvent': member dataTransfer is not of type 'DataTransfer'.",
    );
  }
  const globalCtor: unknown = Reflect.get(globalThis, "DataTransfer");
  if (typeof globalCtor === "function" && value instanceof globalCtor) {
    return value as Idl.DataTransfer;
  }
  if (Reflect.get(value, "types") !== undefined && Reflect.get(value, "items") !== undefined) {
    return value as Idl.DataTransfer;
  }
  throw new TypeError(
    "Failed to construct 'InputEvent': member dataTransfer is not of type 'DataTransfer'.",
  );
}

function toStaticRangeLike(value: unknown): StaticRangeLike {
  if (value === null || typeof value !== "object") {
    throw new TypeError(
      "Failed to construct 'InputEvent': member targetRanges contains a non-StaticRange value.",
    );
  }
  const startContainer: unknown = Reflect.get(value, "startContainer");
  const endContainer: unknown = Reflect.get(value, "endContainer");
  const startOffset: unknown = Reflect.get(value, "startOffset");
  const endOffset: unknown = Reflect.get(value, "endOffset");
  if (startContainer === undefined || endContainer === undefined) {
    throw new TypeError(
      "Failed to construct 'InputEvent': member targetRanges contains a non-StaticRange value.",
    );
  }
  if (
    typeof startOffset !== "number" ||
    !Number.isFinite(startOffset) ||
    typeof endOffset !== "number" ||
    !Number.isFinite(endOffset)
  ) {
    throw new TypeError(
      "Failed to construct 'InputEvent': member targetRanges contains a non-StaticRange value.",
    );
  }
  return {
    startContainer,
    startOffset,
    endContainer,
    endOffset,
    collapsed: startContainer === endContainer && startOffset === endOffset,
  };
}

function toStaticRangeList(value: unknown): StaticRangeLike[] {
  if (value === null || typeof value !== "object" || !(Symbol.iterator in value)) {
    throw new TypeError("Failed to construct 'InputEvent': member targetRanges is not iterable.");
  }
  const ranges: StaticRangeLike[] = [];
  for (const item of value as Iterable<unknown>) {
    if (ranges.length >= MAX_TARGET_RANGES) break;
    ranges.push(toStaticRangeLike(item));
  }
  return ranges;
}

interface PreparedInputEventInit {
  readonly init: ShimInputEventInit;
  readonly dataTransfer: Idl.DataTransfer | null;
  readonly frozenRanges: readonly StaticRangeLike[] | null;
}

function prepareInputEventInit(init: unknown, present: number): PreparedInputEventInit {
  if (present < 1) {
    throw new TypeError(
      "Failed to construct 'InputEvent': 1 argument required, but only 0 present.",
    );
  }
  const dict = initDictionary(init, "InputEvent");
  const normalized = copyEventDict(dict, INPUT_EVENT_INIT_KEYS) as ShimInputEventInit;
  const rawRanges: unknown = Reflect.get(dict, "targetRanges");
  const frozenRanges = rawRanges === undefined ? null : toStaticRangeList(rawRanges);
  normalized.targetRanges = frozenRanges ?? [];
  const dataTransfer = toDataTransfer(Reflect.get(dict, "dataTransfer"));
  return { init: normalized, dataTransfer, frozenRanges };
}

function isInstance(proto: object, receiver: unknown): boolean {
  return (
    receiver !== null &&
    (typeof receiver === "object" || typeof receiver === "function") &&
    proto.isPrototypeOf(receiver)
  );
}

function dataTransferGetter(this: unknown): Idl.DataTransfer | null {
  return inputEventDataTransfer.get(this as object) ?? null;
}

export function patchInputEventPrototype(inputEventCtor: InterfaceObject = KsInputEvent): void {
  const proto = inputEventCtor.prototype;
  if (patchedInputEventProtos.has(proto)) return;
  patchedInputEventProtos.add(proto);
  const getter = function getDataTransfer(this: unknown): Idl.DataTransfer | null {
    if (!isInstance(proto, this)) throw new TypeError("Illegal invocation");
    return dataTransferGetter.call(this);
  };
  Object.defineProperty(getter, "name", {
    value: "get dataTransfer",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, "dataTransfer", {
    get: getter,
    set: undefined,
    enumerable: true,
    configurable: true,
  });
  wrapGetTargetRanges(proto);
}

function wrapGetTargetRanges(proto: object): void {
  const original: unknown = Reflect.get(proto, "getTargetRanges");
  if (typeof original !== "function") return;
  const wrapped = function getTargetRanges(this: unknown): readonly StaticRangeLike[] {
    if (!isInstance(proto, this)) throw new TypeError("Illegal invocation");
    const frozen = inputEventFrozenRanges.get(this as object);
    if (frozen !== undefined) return [...frozen];
    const result: unknown = Reflect.apply(original, this, []);
    return Array.isArray(result) ? result : [];
  };
  Object.defineProperty(proto, "getTargetRanges", {
    value: wrapped,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

const compatInputEvents = new WeakMap<Function, typeof KsInputEvent>();

export function createCompatInputEvent(
  baseCtor: typeof KsInputEvent = KsInputEvent,
): typeof KsInputEvent {
  const cached = compatInputEvents.get(baseCtor);
  if (cached !== undefined) return cached;
  const compat = new Proxy(baseCtor, {
    construct(target, args, newTarget) {
      const prepared = prepareInputEventInit(args[1], args.length);
      const event: object = Reflect.construct(target, [args[0], prepared.init], newTarget);
      inputEventDataTransfer.set(event, prepared.dataTransfer);
      if (prepared.frozenRanges !== null) {
        inputEventFrozenRanges.set(event, prepared.frozenRanges);
      }
      return event;
    },
  });
  Object.defineProperty(baseCtor.prototype, "constructor", {
    value: compat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  patchInputEventPrototype(compat);
  compatInputEvents.set(baseCtor, compat);
  return compat;
}

export function freezeInputEventTargetRanges(
  event: object,
  ranges: readonly StaticRangeLike[],
): void {
  inputEventFrozenRanges.set(event, [...ranges]);
}

// ---------------------------------------------------------------------------
// Pointer capture (Pointer Events Level 3 §10)

export interface PointerCaptureEventTarget {
  dispatchEvent(event: Idl.Event): boolean;
}

export interface PointerCaptureElement {
  readonly nodeType: number;
  readonly isConnected?: boolean;
  readonly ownerDocument?: PointerCaptureEventTarget | null;
  contains?(other: unknown): boolean;
  dispatchEvent(event: Idl.Event): boolean;
}

export interface ActivePointerState {
  readonly pointerId: number;
  readonly pointerType: string;
  buttons: number;
  readonly isPrimary: boolean;
}

export type PointerCaptureEventFactory = (
  type: CaptureEventType,
  pointer: ActivePointerState,
) => Idl.Event;

export interface PointerCaptureManager {
  beginPointer(state: ActivePointerState): void;
  updatePointerButtons(pointerId: number, buttons: number): void;
  isActivePointer(pointerId: number): boolean;
  setPointerCapture(element: PointerCaptureElement, pointerId: unknown): void;
  releasePointerCapture(element: PointerCaptureElement, pointerId: unknown): void;
  hasPointerCapture(element: PointerCaptureElement, pointerId: unknown): boolean;
  getActiveCaptureTarget(pointerId: number): PointerCaptureElement | null;
  getPendingCaptureTarget(pointerId: number): PointerCaptureElement | null;
  processPendingPointerCapture(pointerId: number, createEvent?: PointerCaptureEventFactory): void;
  implicitRelease(pointerId: number, createEvent?: PointerCaptureEventFactory): void;
  onNodeDisconnected(node: unknown, createEvent?: PointerCaptureEventFactory): void;
  reset(): void;
}

function defaultCaptureEvent(type: CaptureEventType, pointer: ActivePointerState): Idl.Event {
  return new KsPointerEvent(type, {
    pointerId: pointer.pointerId,
    pointerType: pointer.pointerType,
    isPrimary: pointer.isPrimary,
    buttons: pointer.buttons,
    bubbles: true,
    cancelable: false,
    composed: true,
  });
}

function dispatchCaptureEvent(
  target: PointerCaptureEventTarget,
  type: CaptureEventType,
  pointer: ActivePointerState,
  createEvent: PointerCaptureEventFactory | undefined,
): void {
  const event =
    createEvent === undefined ? defaultCaptureEvent(type, pointer) : createEvent(type, pointer);
  target.dispatchEvent(event);
}

function targetDisconnected(node: unknown, target: PointerCaptureElement): boolean {
  if (target === node) return true;
  if (target.isConnected === false) return true;
  const contains: unknown =
    node !== null && typeof node === "object" ? Reflect.get(node, "contains") : undefined;
  return typeof contains === "function" && Reflect.apply(contains, node, [target]) === true;
}

class PointerCaptureManagerState implements PointerCaptureManager {
  readonly #activePointers = new Map<number, ActivePointerState>();
  readonly #pendingCapture = new Map<number, PointerCaptureElement>();
  readonly #activeCapture = new Map<number, PointerCaptureElement>();

  beginPointer(state: ActivePointerState): void {
    const pointerId = toLong(state.pointerId);
    if (!this.#activePointers.has(pointerId) && this.#activePointers.size >= MAX_ACTIVE_POINTERS) {
      const oldest = this.#activePointers.keys().next();
      if (oldest.done !== true) {
        this.#activePointers.delete(oldest.value);
        this.#pendingCapture.delete(oldest.value);
        this.#activeCapture.delete(oldest.value);
      }
    }
    this.#activePointers.set(pointerId, { ...state, pointerId });
  }

  updatePointerButtons(pointerId: number, buttons: number): void {
    const active = this.#activePointers.get(pointerId);
    if (active !== undefined) active.buttons = toLong(buttons);
  }

  isActivePointer(pointerId: number): boolean {
    return this.#activePointers.has(toLong(pointerId));
  }

  setPointerCapture(element: PointerCaptureElement, pointerId: unknown): void {
    const id = toLong(pointerId);
    const active = this.#activePointers.get(id);
    if (active === undefined) {
      throw new DOMException("No active pointer with the given id is found.", "NotFoundError");
    }
    if (element.isConnected === false) {
      throw new DOMException("The element is not connected to a document.", "InvalidStateError");
    }
    if (active.buttons === 0) return;
    this.#pendingCapture.set(id, element);
  }

  releasePointerCapture(element: PointerCaptureElement, pointerId: unknown): void {
    const id = toLong(pointerId);
    if (!this.#activePointers.has(id)) {
      throw new DOMException("No active pointer with the given id is found.", "NotFoundError");
    }
    if (this.#pendingCapture.get(id) === element) this.#pendingCapture.delete(id);
  }

  hasPointerCapture(element: PointerCaptureElement, pointerId: unknown): boolean {
    return this.#pendingCapture.get(toLong(pointerId)) === element;
  }

  getActiveCaptureTarget(pointerId: number): PointerCaptureElement | null {
    return this.#activeCapture.get(pointerId) ?? null;
  }

  getPendingCaptureTarget(pointerId: number): PointerCaptureElement | null {
    return this.#pendingCapture.get(pointerId) ?? null;
  }

  processPendingPointerCapture(pointerId: number, createEvent?: PointerCaptureEventFactory): void {
    this.#processPending(pointerId, createEvent);
  }

  implicitRelease(pointerId: number, createEvent?: PointerCaptureEventFactory): void {
    this.#pendingCapture.delete(pointerId);
    this.#processPending(pointerId, createEvent);
    this.#activePointers.delete(pointerId);
  }

  onNodeDisconnected(node: unknown, createEvent?: PointerCaptureEventFactory): void {
    for (const pointerId of this.#activePointers.keys()) {
      const pending = this.#pendingCapture.get(pointerId);
      if (pending !== undefined && targetDisconnected(node, pending)) {
        this.#pendingCapture.delete(pointerId);
      }
      const active = this.#activeCapture.get(pointerId);
      if (active !== undefined && targetDisconnected(node, active)) {
        this.#activeCapture.delete(pointerId);
        const documentTarget = active.ownerDocument ?? null;
        if (documentTarget !== null) {
          dispatchCaptureEvent(
            documentTarget,
            "lostpointercapture",
            this.#stateOf(pointerId),
            createEvent,
          );
        }
      }
    }
  }

  reset(): void {
    this.#activePointers.clear();
    this.#pendingCapture.clear();
    this.#activeCapture.clear();
  }

  #processPending(pointerId: number, createEvent: PointerCaptureEventFactory | undefined): void {
    const current = this.#activeCapture.get(pointerId) ?? null;
    const pending = this.#pendingCapture.get(pointerId) ?? null;
    if (current === pending) return;
    if (current !== null) {
      // Delete before dispatching so a re-entrant setPointerCapture sees no target.
      this.#activeCapture.delete(pointerId);
      const target = current.isConnected !== false ? current : (current.ownerDocument ?? current);
      dispatchCaptureEvent(target, "lostpointercapture", this.#stateOf(pointerId), createEvent);
    }
    if (pending !== null) {
      this.#activeCapture.set(pointerId, pending);
      dispatchCaptureEvent(pending, "gotpointercapture", this.#stateOf(pointerId), createEvent);
    }
  }

  #stateOf(pointerId: number): ActivePointerState {
    return (
      this.#activePointers.get(pointerId) ?? {
        pointerId,
        pointerType: "",
        buttons: 0,
        isPrimary: false,
      }
    );
  }
}

export function createPointerCaptureManager(): PointerCaptureManager {
  return new PointerCaptureManagerState();
}

function elementReceiver(receiver: unknown): PointerCaptureElement {
  if (receiver === null || (typeof receiver !== "object" && typeof receiver !== "function")) {
    throw new TypeError("Illegal invocation");
  }
  if (Reflect.get(receiver, "nodeType") !== 1) throw new TypeError("Illegal invocation");
  return receiver as PointerCaptureElement;
}

function defineElementMethod(proto: object, name: string, value: Function): void {
  const current = Object.getOwnPropertyDescriptor(proto, name);
  if (current !== undefined && !current.configurable) return;
  Object.defineProperty(proto, name, {
    value,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

export function installPointerCaptureOnElement(
  elementProto: object,
  manager: PointerCaptureManager,
): void {
  defineElementMethod(
    elementProto,
    "setPointerCapture",
    function setPointerCapture(this: unknown, pointerId?: unknown): void {
      manager.setPointerCapture(elementReceiver(this), pointerId);
    },
  );
  defineElementMethod(
    elementProto,
    "releasePointerCapture",
    function releasePointerCapture(this: unknown, pointerId?: unknown): void {
      manager.releasePointerCapture(elementReceiver(this), pointerId);
    },
  );
  defineElementMethod(
    elementProto,
    "hasPointerCapture",
    function hasPointerCapture(this: unknown, pointerId?: unknown): boolean {
      return manager.hasPointerCapture(elementReceiver(this), pointerId);
    },
  );
}

// ---------------------------------------------------------------------------
// Master installer

export interface PointerInputCompatTargets {
  readonly PointerEvent?: typeof KsPointerEvent;
  readonly InputEvent?: typeof KsInputEvent;
  readonly ElementProto?: object;
  readonly isSecureContext?: boolean;
  readonly registerResetHook?: (fn: () => void) => void;
}

export interface PointerInputCompatHandle {
  readonly PointerEvent: typeof KsPointerEvent;
  readonly InputEvent: typeof KsInputEvent;
  readonly captureManager: PointerCaptureManager;
  readonly reset: () => void;
}

export function installPointerInputCompat(
  targets?: PointerInputCompatTargets,
): PointerInputCompatHandle {
  const BasePointerEvent = targets?.PointerEvent ?? KsPointerEvent;
  const BaseInputEvent = targets?.InputEvent ?? KsInputEvent;
  const CompatPointerEvent = createCompatPointerEvent(BasePointerEvent);
  const CompatInputEvent = createCompatInputEvent(BaseInputEvent);
  const isSecureContext = targets?.isSecureContext ?? true;
  applyPointerSecureContextGate(BasePointerEvent.prototype, isSecureContext);
  patchInputEventPrototype(BaseInputEvent);
  const captureManager = createPointerCaptureManager();
  if (targets?.ElementProto !== undefined) {
    installPointerCaptureOnElement(targets.ElementProto, captureManager);
  }
  const reset: () => void = () => {
    captureManager.reset();
  };
  targets?.registerResetHook?.(reset);
  return { PointerEvent: CompatPointerEvent, InputEvent: CompatInputEvent, captureManager, reset };
}

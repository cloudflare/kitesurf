// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pointer Events Level 3 §10 capture state and its dispatch bridge: active
// pointers, pending/active capture, retargeting, and trusted got/lost events.

import type * as Idl from "../idl/types.generated.js";
import { type KsEvent, KsPointerEvent, pointerEventOmittedButtons } from "./event.js";

type CaptureEventType = "gotpointercapture" | "lostpointercapture";

const MAX_POINTERS = 64;
const MAX_CAPTURE_DISPATCH_DEPTH = 8;

const RETARGETABLE_POINTER_TYPES: ReadonlySet<string> = new Set([
  "pointerover",
  "pointerenter",
  "pointermove",
  "pointerrawupdate",
  "pointerup",
  "pointercancel",
  "pointerout",
  "pointerleave",
]);
const ACTIVE_POINTER_EVENT_TYPES: ReadonlySet<string> = new Set([
  ...RETARGETABLE_POINTER_TYPES,
  "pointerdown",
]);
// A hovering mouse or pen is already an active pointer before any button is pressed.
const HOVER_BEGIN_TYPES: ReadonlySet<string> = new Set([
  "pointermove",
  "pointerover",
  "pointerenter",
  "pointerrawupdate",
]);
const CLICK_LIKE_TYPES: ReadonlySet<string> = new Set(["click", "auxclick"]);

// MouseEvent.button -> MouseEvent.buttons bitmask, for CDP input that omits `buttons`.
const BUTTON_BITMASKS = [1, 4, 2, 8, 16] as const;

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

interface PointerRecord {
  pointer: ActivePointerState | null;
  pending: PointerCaptureElement | null;
  active: PointerCaptureElement | null;
  released: PointerCaptureElement | null;
}

const records = new Map<number, PointerRecord>();
let captureDispatchDepth = 0;
let dispatchTrusted: (target: object, event: Idl.Event) => boolean = () => {
  throw new Error("pointer capture dispatcher is not configured");
};

/** Installs the trusted-event dispatcher capture events use. */
export function setPointerCaptureDispatcher(
  dispatch: (target: object, event: Idl.Event) => boolean,
): void {
  dispatchTrusted = dispatch;
}

function toPointerId(value: unknown): number {
  return Number(value) | 0;
}

function recordOf(pointerId: number): PointerRecord | undefined {
  return records.get(toPointerId(pointerId));
}

function recordFor(pointerId: number): PointerRecord {
  const id = toPointerId(pointerId);
  let record = records.get(id);
  if (record === undefined) {
    if (records.size >= MAX_POINTERS) {
      let victim: number | undefined;
      for (const [candidateId, candidate] of records) {
        if (candidate.pointer === null) {
          victim = candidateId;
          break;
        }
      }
      if (victim === undefined) {
        const oldest = records.keys().next();
        if (oldest.done !== true) victim = oldest.value;
      }
      if (victim !== undefined) records.delete(victim);
    }
    record = { pointer: null, pending: null, active: null, released: null };
    records.set(id, record);
  }
  return record;
}

function dropIfEmpty(pointerId: number, record: PointerRecord): void {
  if (
    record.pointer === null &&
    record.pending === null &&
    record.active === null &&
    record.released === null
  ) {
    records.delete(toPointerId(pointerId));
  }
}

function pointerStateOf(pointerId: number): ActivePointerState {
  return (
    recordOf(pointerId)?.pointer ?? {
      pointerId,
      pointerType: "",
      buttons: 0,
      isPrimary: false,
    }
  );
}

function beginPointer(state: ActivePointerState): void {
  const record = recordFor(state.pointerId);
  record.pointer = { ...state, pointerId: toPointerId(state.pointerId) };
}

export function setPointerCapture(element: PointerCaptureElement, pointerId: unknown): void {
  const id = toPointerId(pointerId);
  const record = records.get(id);
  if (record === undefined || record.pointer === null) {
    throw new DOMException("No active pointer with the given id is found.", "NotFoundError");
  }
  if (element.isConnected === false) {
    throw new DOMException("The element is not connected to a document.", "InvalidStateError");
  }
  if (record.pointer.buttons === 0) return;
  record.pending = element;
}

export function releasePointerCapture(element: PointerCaptureElement, pointerId: unknown): void {
  const id = toPointerId(pointerId);
  const record = records.get(id);
  if (record === undefined || record.pointer === null) {
    throw new DOMException("No active pointer with the given id is found.", "NotFoundError");
  }
  if (record.pending === element) record.pending = null;
}

export function hasPointerCapture(element: PointerCaptureElement, pointerId: unknown): boolean {
  return recordOf(toPointerId(pointerId))?.pending === element;
}

export function getEffectivePointerCaptureTarget(pointerId: number): PointerCaptureElement | null {
  const record = recordOf(pointerId);
  return record?.pending ?? record?.active ?? null;
}

function clearReleased(pointerId: number): void {
  const id = toPointerId(pointerId);
  const record = records.get(id);
  if (record === undefined) return;
  record.released = null;
  dropIfEmpty(id, record);
}

function targetDisconnected(node: unknown, target: PointerCaptureElement): boolean {
  if (target === node) return true;
  if (target.isConnected === false) return true;
  const contains: unknown =
    node !== null && typeof node === "object" ? Reflect.get(node, "contains") : undefined;
  return typeof contains === "function" && Reflect.apply(contains, node, [target]) === true;
}

function captureEvent(
  type: CaptureEventType,
  pointer: ActivePointerState,
  source: KsPointerEvent | null,
): KsPointerEvent {
  return new KsPointerEvent(type, {
    bubbles: true,
    cancelable: false,
    composed: true,
    pointerId: pointer.pointerId,
    pointerType: pointer.pointerType,
    isPrimary: pointer.isPrimary,
    buttons: pointer.buttons,
    button: source?.button ?? 0,
    width: source?.width ?? 1,
    height: source?.height ?? 1,
    pressure: source?.pressure ?? 0,
    tangentialPressure: source?.tangentialPressure ?? 0,
    tiltX: source?.tiltX ?? 0,
    tiltY: source?.tiltY ?? 0,
    twist: source?.twist ?? 0,
    clientX: source?.clientX ?? 0,
    clientY: source?.clientY ?? 0,
    screenX: source?.screenX ?? 0,
    screenY: source?.screenY ?? 0,
    ctrlKey: source?.ctrlKey ?? false,
    shiftKey: source?.shiftKey ?? false,
    altKey: source?.altKey ?? false,
    metaKey: source?.metaKey ?? false,
    view: source?.view ?? null,
  });
}

function dispatchCapture(
  target: PointerCaptureEventTarget,
  type: CaptureEventType,
  pointerId: number,
  source: KsPointerEvent | null,
): void {
  // A capture listener can set capture and dispatch another pointer event, re-entering
  // processPending; this bounds capture-event delivery depth.
  if (captureDispatchDepth >= MAX_CAPTURE_DISPATCH_DEPTH) return;
  captureDispatchDepth++;
  try {
    dispatchTrusted(target, captureEvent(type, pointerStateOf(pointerId), source));
  } finally {
    captureDispatchDepth--;
  }
}

function processPending(pointerId: number, source: KsPointerEvent | null): void {
  const record = recordOf(pointerId);
  if (record === undefined) return;
  const current = record.active;
  const pending = record.pending;
  if (current === pending) return;
  if (current !== null) {
    // Delete before dispatching so a re-entrant setPointerCapture sees no target.
    record.active = null;
    const target = current.isConnected !== false ? current : (current.ownerDocument ?? current);
    dispatchCapture(target, "lostpointercapture", pointerId, source);
  }
  if (pending !== null) {
    record.active = pending;
    if (pending.isConnected !== false) {
      dispatchCapture(pending, "gotpointercapture", pointerId, source);
    }
  }
}

function implicitRelease(pointerId: number, source: KsPointerEvent | null): void {
  const record = recordOf(pointerId);
  if (record === undefined || record.pointer === null) return;
  record.pending = null;
  processPending(pointerId, source);
  // §4.1.2: a mouse cursor stays an active pointer while it hovers, with no buttons pressed.
  if (record.pointer.pointerType === "mouse") {
    record.pointer.buttons = 0;
    return;
  }
  record.pointer = null;
  dropIfEmpty(pointerId, record);
}

export function onNodeDisconnected(node: unknown, source: KsPointerEvent | null = null): void {
  for (const [pointerId, record] of records) {
    if (record.pending !== null && targetDisconnected(node, record.pending)) {
      record.pending = null;
    }
    const active = record.active;
    if (active !== null && targetDisconnected(node, active)) {
      record.active = null;
      const documentTarget = active.ownerDocument ?? null;
      if (documentTarget !== null) {
        dispatchCapture(documentTarget, "lostpointercapture", pointerId, source);
      }
    }
    if (record.released !== null && targetDisconnected(node, record.released)) {
      record.released = null;
    }
    dropIfEmpty(pointerId, record);
  }
}

export function resetPointerCapture(): void {
  records.clear();
  captureDispatchDepth = 0;
}

function isCaptureElement(
  target: Idl.EventTarget | null,
): target is PointerCaptureElement & Idl.EventTarget {
  return target !== null && Reflect.get(target, "nodeType") === 1;
}

export function beforePointerDispatch(
  event: KsEvent,
  type: string,
  target: Idl.EventTarget | null,
  trusted: boolean,
): PointerCaptureElement | null {
  if (!trusted || !(event instanceof KsPointerEvent)) return null;
  const clickLike = CLICK_LIKE_TYPES.has(type);
  if (!clickLike && !ACTIVE_POINTER_EVENT_TYPES.has(type)) return null;
  const pointerId = event.pointerId | 0;

  if (clickLike) {
    const capturedAtUp = recordOf(pointerId)?.released ?? null;
    clearReleased(pointerId);
    return capturedAtUp !== null && capturedAtUp.isConnected !== false ? capturedAtUp : null;
  }

  const rawButtons = event.buttons | 0;
  // CDP mousePressed can omit `buttons`; derive the pressed bit from `button`.
  const buttons =
    type === "pointerdown" && rawButtons === 0 && pointerEventOmittedButtons(event)
      ? (BUTTON_BITMASKS[event.button | 0] ?? 1)
      : rawButtons;
  const pointerType = event.pointerType;
  const isPrimary = event.isPrimary;

  if (type === "pointerdown") {
    clearReleased(pointerId);
    beginPointer({ pointerId, pointerType, buttons, isPrimary });
    // §10.2: a direct-manipulation pointer starts with implicit capture on its target.
    if (pointerType === "touch" && isCaptureElement(target) && target.isConnected !== false) {
      setPointerCapture(target, pointerId);
    }
  } else {
    const existing = recordOf(pointerId);
    if ((existing === undefined || existing.pointer === null) && HOVER_BEGIN_TYPES.has(type)) {
      beginPointer({ pointerId, pointerType, buttons, isPrimary });
    } else if (existing?.pointer != null) {
      existing.pointer.buttons = buttons;
    }
  }

  // §10.4: a capture set during pointerdown is processed by the next pointer event.
  if (type !== "pointerdown") processPending(pointerId, event);

  const activeTarget = recordOf(pointerId)?.active ?? null;
  if (activeTarget !== null && RETARGETABLE_POINTER_TYPES.has(type)) {
    if (activeTarget.isConnected === false) {
      onNodeDisconnected(activeTarget, event);
      return null;
    }
    return activeTarget;
  }
  return null;
}

export function afterPointerDispatch(event: KsEvent, type: string, trusted: boolean): void {
  if (!trusted || !(event instanceof KsPointerEvent)) return;
  if (type !== "pointerup" && type !== "pointercancel") return;
  const pointerId = event.pointerId | 0;

  const activeAtUp = type === "pointerup" ? (recordOf(pointerId)?.active ?? null) : null;
  if (activeAtUp !== null && activeAtUp.isConnected !== false) {
    recordFor(pointerId).released = activeAtUp;
  } else {
    clearReleased(pointerId);
  }

  implicitRelease(pointerId, event);
  if (type === "pointercancel") records.delete(pointerId);
}

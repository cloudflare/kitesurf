// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Live Pointer Events Level 3 §10 bridge for dispatch.ts: active-pointer
// lifecycle, pending/active capture processing, retargeting, and trusted
// gotpointercapture / lostpointercapture delivery. The dispatch hook stays a
// narrow seam so dispatchLocked() never reads capture internals.

import type * as Idl from "../idl/types.generated.js";
import { KsPointerEvent } from "./event.js";
import type {
  ActivePointerState,
  PointerCaptureElement,
  PointerCaptureEventFactory,
  PointerCaptureManager,
} from "./pointer-input-compat.js";

type CaptureEventType = "gotpointercapture" | "lostpointercapture";

const MAX_ACTIVE_POINTERS = 64;
const MAX_CAPTURE_DISPATCH_DEPTH = 8;

const CAPTURE_EVENT_TYPES: ReadonlySet<string> = new Set<CaptureEventType>([
  "gotpointercapture",
  "lostpointercapture",
]);
const ACTIVE_POINTER_EVENT_TYPES: ReadonlySet<string> = new Set([
  "pointerover",
  "pointerenter",
  "pointerdown",
  "pointermove",
  "pointerrawupdate",
  "pointerup",
  "pointercancel",
  "pointerout",
  "pointerleave",
]);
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
// A hovering mouse or pen is already an active pointer before any button is pressed.
const HOVER_BEGIN_TYPES: ReadonlySet<string> = new Set([
  "pointermove",
  "pointerover",
  "pointerenter",
  "pointerrawupdate",
]);
const CLICK_LIKE_TYPES: ReadonlySet<string> = new Set(["click", "auxclick"]);

// MouseEvent.button -> MouseEvent.buttons bitmask, for CDP input that omits `buttons`.
const BUTTON_BITMASKS: ReadonlyMap<number, number> = new Map([
  [0, 1],
  [1, 4],
  [2, 2],
  [3, 8],
  [4, 16],
]);

/** Pure helper exported for unit tests: maps MouseEvent.button (0..4) to buttons bitmask. */
export function buttonBitmaskFor(button: number): number {
  const bitmask = BUTTON_BITMASKS.get(button);
  return bitmask === undefined ? 1 : bitmask;
}

/**
 * Narrow dispatch hook contract registered in `dispatch.ts` so `dispatchLocked()`
 * stays decoupled from pointer capture internals.
 */
export interface PointerDispatchHook {
  /**
   * Called in `dispatchLocked` BEFORE the propagation path exists. May return a
   * replacement target Element when capture retargets this event, else `null`.
   */
  beforeDispatch(
    event: object,
    type: string,
    target: Idl.EventTarget | null,
    trusted: boolean,
  ): PointerCaptureElement | null;

  /**
   * Called in `dispatchLocked` AFTER listeners and dispatch flags reset. Runs
   * implicit release on `pointerup` / `pointercancel`.
   */
  afterDispatch(
    event: object,
    type: string,
    target: Idl.EventTarget | null,
    trusted: boolean,
  ): void;
}

export interface LivePointerCaptureOptions {
  /** Dispatches a trusted capture event (`gotpointercapture` / `lostpointercapture`). */
  readonly dispatchTrusted: (target: object, event: Idl.Event) => boolean;
  /** PointerEvent constructor (defaults to KsPointerEvent). */
  readonly PointerEvent?: new (type: string, init?: Idl.PointerEventInit) => Idl.Event;
  /** Optional reset-hook registrar (e.g. registerDocumentResetHook). */
  readonly registerResetHook?: (fn: () => void) => void;
}

export interface LivePointerCaptureController {
  /** Hook registered in `dispatch.ts` via `setPointerDispatchHook`. */
  readonly hook: PointerDispatchHook;
  /**
   * Authoritative `PointerCaptureManager` for `installPointerCaptureOnElement`
   * and `onNodeDisconnected`. Capture events go through `dispatchTrusted`.
   */
  readonly manager: PointerCaptureManager;
  /** Returns the capture target active at the most recent pointerup for `pointerId`, if any. */
  getLastReleasedCaptureTarget(pointerId: number): PointerCaptureElement | null;
  /** Clears live dispatch bridge state and delegates to `manager.reset()`. */
  reset(): void;
}

interface LiveManagerOptions {
  readonly dispatchTrusted: (target: object, event: Idl.Event) => boolean;
  readonly PointerEvent: new (type: string, init?: Idl.PointerEventInit) => Idl.Event;
  readonly releasedCaptureTargets: Map<number, PointerCaptureElement>;
}

function pointerIdOf(event: object): number | null {
  const raw: unknown = Reflect.get(event, "pointerId");
  return typeof raw === "number" && Number.isFinite(raw) ? raw | 0 : null;
}

function readNumber(source: object, key: string, fallback: number): number {
  const raw: unknown = Reflect.get(source, key);
  return typeof raw === "number" && Number.isFinite(raw) ? raw : fallback;
}

function readString(source: object, key: string): string {
  const raw: unknown = Reflect.get(source, key);
  return typeof raw === "string" ? raw : "";
}

function readFlag(source: object, key: string): boolean {
  return Reflect.get(source, key) === true;
}

function readWindow(source: object): Idl.Window | null {
  const raw: unknown = Reflect.get(source, "view");
  if (raw === null || typeof raw !== "object") return null;
  return raw as Idl.Window;
}

function isCaptureElement(
  target: Idl.EventTarget | null,
): target is PointerCaptureElement & Idl.EventTarget {
  return target !== null && Reflect.get(target, "nodeType") === 1;
}

// A removal hook can report the captured node itself, an ancestor of it, or a node
// that already left the tree before the hook ran.
function isRemovedTarget(node: unknown, target: PointerCaptureElement): boolean {
  if (target === node) return true;
  if (target.isConnected === false) return true;
  const contains: unknown =
    node !== null && typeof node === "object" ? Reflect.get(node, "contains") : undefined;
  return typeof contains === "function" && Reflect.apply(contains, node, [target]) === true;
}

function captureEventInit(source: object, pointer: ActivePointerState): Idl.PointerEventInit {
  return {
    bubbles: true,
    cancelable: false,
    composed: true,
    pointerId: pointer.pointerId,
    pointerType: pointer.pointerType,
    isPrimary: pointer.isPrimary,
    buttons: pointer.buttons,
    button: readNumber(source, "button", 0) | 0,
    width: readNumber(source, "width", 1),
    height: readNumber(source, "height", 1),
    pressure: readNumber(source, "pressure", 0),
    tangentialPressure: readNumber(source, "tangentialPressure", 0),
    tiltX: readNumber(source, "tiltX", 0) | 0,
    tiltY: readNumber(source, "tiltY", 0) | 0,
    twist: readNumber(source, "twist", 0) | 0,
    clientX: readNumber(source, "clientX", 0),
    clientY: readNumber(source, "clientY", 0),
    screenX: readNumber(source, "screenX", 0),
    screenY: readNumber(source, "screenY", 0),
    ctrlKey: readFlag(source, "ctrlKey"),
    shiftKey: readFlag(source, "shiftKey"),
    altKey: readFlag(source, "altKey"),
    metaKey: readFlag(source, "metaKey"),
    view: readWindow(source),
  };
}

class LivePointerCaptureManager implements PointerCaptureManager {
  readonly #dispatchTrusted: (target: object, event: Idl.Event) => boolean;
  readonly #PointerEvent: new (type: string, init?: Idl.PointerEventInit) => Idl.Event;
  readonly #releasedCaptureTargets: Map<number, PointerCaptureElement>;
  readonly #activePointers = new Map<number, ActivePointerState>();
  readonly #pendingCapture = new Map<number, PointerCaptureElement>();
  readonly #activeCapture = new Map<number, PointerCaptureElement>();

  constructor(options: LiveManagerOptions) {
    this.#dispatchTrusted = options.dispatchTrusted;
    this.#PointerEvent = options.PointerEvent;
    this.#releasedCaptureTargets = options.releasedCaptureTargets;
  }

  beginPointer(state: ActivePointerState): void {
    const pointerId = state.pointerId | 0;
    if (!this.#activePointers.has(pointerId) && this.#activePointers.size >= MAX_ACTIVE_POINTERS) {
      const oldest = this.#activePointers.keys().next();
      if (oldest.done !== true) {
        this.#activePointers.delete(oldest.value);
        this.#pendingCapture.delete(oldest.value);
        this.#activeCapture.delete(oldest.value);
        this.#releasedCaptureTargets.delete(oldest.value);
      }
    }
    this.#activePointers.set(pointerId, { ...state, pointerId });
  }

  updatePointerButtons(pointerId: number, buttons: number): void {
    const active = this.#activePointers.get(pointerId | 0);
    if (active !== undefined) active.buttons = buttons | 0;
  }

  isActivePointer(pointerId: number): boolean {
    return this.#activePointers.has(pointerId | 0);
  }

  setPointerCapture(element: PointerCaptureElement, pointerId: unknown): void {
    const id = Number(pointerId) | 0;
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
    const id = Number(pointerId) | 0;
    if (!this.#activePointers.has(id)) {
      throw new DOMException("No active pointer with the given id is found.", "NotFoundError");
    }
    if (this.#pendingCapture.get(id) === element) this.#pendingCapture.delete(id);
  }

  hasPointerCapture(element: PointerCaptureElement, pointerId: unknown): boolean {
    return this.#pendingCapture.get(Number(pointerId) | 0) === element;
  }

  getActiveCaptureTarget(pointerId: number): PointerCaptureElement | null {
    return this.#activeCapture.get(pointerId | 0) ?? null;
  }

  getPendingCaptureTarget(pointerId: number): PointerCaptureElement | null {
    return this.#pendingCapture.get(pointerId | 0) ?? null;
  }

  processPendingPointerCapture(pointerId: number, createEvent?: PointerCaptureEventFactory): void {
    this.#processPending(pointerId | 0, createEvent);
  }

  implicitRelease(pointerId: number, createEvent?: PointerCaptureEventFactory): void {
    const id = pointerId | 0;
    this.#pendingCapture.delete(id);
    this.#processPending(id, createEvent);
    const active = this.#activePointers.get(id);
    // §4.1.2: a mouse cursor stays an active pointer while it hovers, with no buttons pressed.
    if (active !== undefined && active.pointerType === "mouse") {
      active.buttons = 0;
      return;
    }
    this.#activePointers.delete(id);
  }

  onNodeDisconnected(node: unknown, createEvent?: PointerCaptureEventFactory): void {
    for (const pointerId of this.#pointerIds()) {
      const pending = this.#pendingCapture.get(pointerId);
      if (pending !== undefined && isRemovedTarget(node, pending)) {
        this.#pendingCapture.delete(pointerId);
      }
      const active = this.#activeCapture.get(pointerId);
      if (active !== undefined && isRemovedTarget(node, active)) {
        this.#activeCapture.delete(pointerId);
        const documentTarget = active.ownerDocument ?? null;
        if (documentTarget !== null) {
          this.#dispatchCapture(documentTarget, "lostpointercapture", pointerId, createEvent);
        }
      }
      const released = this.#releasedCaptureTargets.get(pointerId);
      if (released !== undefined && isRemovedTarget(node, released)) {
        this.#releasedCaptureTargets.delete(pointerId);
      }
    }
  }

  reset(): void {
    this.#activePointers.clear();
    this.#pendingCapture.clear();
    this.#activeCapture.clear();
    this.#releasedCaptureTargets.clear();
  }

  // A cancelled pointer never stays active, unlike a mouse pointer that only left its button.
  forgetPointer(pointerId: number): void {
    const id = pointerId | 0;
    this.#activePointers.delete(id);
    this.#pendingCapture.delete(id);
    this.#activeCapture.delete(id);
  }

  #pointerIds(): number[] {
    const ids = new Set<number>();
    for (const id of this.#activePointers.keys()) ids.add(id);
    for (const id of this.#pendingCapture.keys()) ids.add(id);
    for (const id of this.#activeCapture.keys()) ids.add(id);
    for (const id of this.#releasedCaptureTargets.keys()) ids.add(id);
    return [...ids];
  }

  #processPending(pointerId: number, createEvent: PointerCaptureEventFactory | undefined): void {
    const current = this.#activeCapture.get(pointerId) ?? null;
    const pending = this.#pendingCapture.get(pointerId) ?? null;
    if (current === pending) return;
    if (current !== null) {
      // Delete before dispatching so a re-entrant setPointerCapture sees no target.
      this.#activeCapture.delete(pointerId);
      const target: object =
        current.isConnected !== false ? current : (current.ownerDocument ?? current);
      this.#dispatchCapture(target, "lostpointercapture", pointerId, createEvent);
    }
    if (pending !== null) {
      this.#activeCapture.set(pointerId, pending);
      if (pending.isConnected !== false) {
        this.#dispatchCapture(pending, "gotpointercapture", pointerId, createEvent);
      }
    }
  }

  #dispatchCapture(
    target: object,
    type: CaptureEventType,
    pointerId: number,
    createEvent: PointerCaptureEventFactory | undefined,
  ): void {
    const pointer = this.#stateOf(pointerId);
    const event =
      createEvent === undefined
        ? this.#defaultCaptureEvent(type, pointer)
        : createEvent(type, pointer);
    this.#dispatchTrusted(target, event);
  }

  #defaultCaptureEvent(type: CaptureEventType, pointer: ActivePointerState): Idl.Event {
    return new this.#PointerEvent(type, {
      pointerId: pointer.pointerId,
      pointerType: pointer.pointerType,
      isPrimary: pointer.isPrimary,
      buttons: pointer.buttons,
      bubbles: true,
      cancelable: false,
      composed: true,
    });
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

export function createLivePointerCaptureController(
  options: LivePointerCaptureOptions,
): LivePointerCaptureController {
  const PointerEventCtor = options.PointerEvent ?? KsPointerEvent;
  const lastReleasedCaptureTarget = new Map<number, PointerCaptureElement>();
  let captureDispatchDepth = 0;

  const dispatchTrusted = (target: object, event: Idl.Event): boolean => {
    if (captureDispatchDepth >= MAX_CAPTURE_DISPATCH_DEPTH) return false;
    captureDispatchDepth += 1;
    try {
      return options.dispatchTrusted(target, event);
    } finally {
      captureDispatchDepth -= 1;
    }
  };

  const manager = new LivePointerCaptureManager({
    dispatchTrusted,
    PointerEvent: PointerEventCtor,
    releasedCaptureTargets: lastReleasedCaptureTarget,
  });

  const captureEventFactory =
    (source: object): PointerCaptureEventFactory =>
    (type, pointer) =>
      new PointerEventCtor(type, captureEventInit(source, pointer));

  const rememberReleasedCaptureTarget = (
    pointerId: number,
    target: PointerCaptureElement,
  ): void => {
    if (
      !lastReleasedCaptureTarget.has(pointerId) &&
      lastReleasedCaptureTarget.size >= MAX_ACTIVE_POINTERS
    ) {
      const oldest = lastReleasedCaptureTarget.keys().next();
      if (oldest.done !== true) lastReleasedCaptureTarget.delete(oldest.value);
    }
    lastReleasedCaptureTarget.set(pointerId, target);
  };

  const runCaptureProcessing = (pointerId: number, factory: PointerCaptureEventFactory): void => {
    if (captureDispatchDepth >= MAX_CAPTURE_DISPATCH_DEPTH) return;
    captureDispatchDepth += 1;
    try {
      manager.processPendingPointerCapture(pointerId, factory);
    } finally {
      captureDispatchDepth -= 1;
    }
  };

  const reset = (): void => {
    captureDispatchDepth = 0;
    lastReleasedCaptureTarget.clear();
    manager.reset();
  };

  const hook: PointerDispatchHook = {
    beforeDispatch(
      event: object,
      type: string,
      target: Idl.EventTarget | null,
      trusted: boolean,
    ): PointerCaptureElement | null {
      if (!trusted) return null;
      const clickLike = CLICK_LIKE_TYPES.has(type);
      if (!clickLike && !ACTIVE_POINTER_EVENT_TYPES.has(type)) return null;
      // Capture events are themselves trusted pointer events; never process or retarget them.
      if (CAPTURE_EVENT_TYPES.has(type)) return null;
      const pointerId = pointerIdOf(event);
      if (pointerId === null) return null;

      if (clickLike) {
        const capturedAtUp = lastReleasedCaptureTarget.get(pointerId);
        lastReleasedCaptureTarget.delete(pointerId);
        return capturedAtUp !== undefined && capturedAtUp.isConnected !== false
          ? capturedAtUp
          : null;
      }

      const pointerType = readString(event, "pointerType");
      const isPrimary = readFlag(event, "isPrimary");
      const rawButtons = readNumber(event, "buttons", 0) | 0;
      const rawButton = readNumber(event, "button", -1) | 0;
      // CDP mousePressed can omit `buttons`; derive the pressed bit from `button`.
      const buttons =
        type === "pointerdown" && rawButtons === 0 ? buttonBitmaskFor(rawButton) : rawButtons;

      if (type === "pointerdown") {
        lastReleasedCaptureTarget.delete(pointerId);
        manager.beginPointer({ pointerId, pointerType, buttons, isPrimary });
        // §10.2: a direct-manipulation pointer starts with implicit capture on its target.
        if (pointerType === "touch" && isCaptureElement(target) && target.isConnected !== false) {
          manager.setPointerCapture(target, pointerId);
        }
      } else if (!manager.isActivePointer(pointerId) && HOVER_BEGIN_TYPES.has(type)) {
        manager.beginPointer({ pointerId, pointerType, buttons, isPrimary });
      } else if (manager.isActivePointer(pointerId)) {
        manager.updatePointerButtons(pointerId, buttons);
      }

      // §10.4: a capture set during pointerdown is processed by the next pointer event.
      if (type !== "pointerdown") runCaptureProcessing(pointerId, captureEventFactory(event));

      const activeTarget = manager.getActiveCaptureTarget(pointerId);
      if (activeTarget !== null && RETARGETABLE_POINTER_TYPES.has(type)) {
        if (activeTarget.isConnected === false) {
          manager.onNodeDisconnected(activeTarget, captureEventFactory(event));
          return null;
        }
        return activeTarget;
      }
      return null;
    },

    afterDispatch(
      event: object,
      type: string,
      _target: Idl.EventTarget | null,
      trusted: boolean,
    ): void {
      if (!trusted) return;
      if (type !== "pointerup" && type !== "pointercancel") return;
      const pointerId = pointerIdOf(event);
      if (pointerId === null) return;

      const activeAtUp = type === "pointerup" ? manager.getActiveCaptureTarget(pointerId) : null;
      if (activeAtUp !== null && activeAtUp.isConnected !== false) {
        rememberReleasedCaptureTarget(pointerId, activeAtUp);
      } else {
        lastReleasedCaptureTarget.delete(pointerId);
      }

      manager.implicitRelease(pointerId, captureEventFactory(event));
      if (type === "pointercancel") manager.forgetPointer(pointerId);
    },
  };

  options.registerResetHook?.(reset);

  return {
    hook,
    manager,
    getLastReleasedCaptureTarget(pointerId: number): PointerCaptureElement | null {
      return lastReleasedCaptureTarget.get(pointerId | 0) ?? null;
    },
    reset,
  };
}

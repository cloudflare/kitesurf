// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { KsEvent, KsMouseEvent, KsPointerEvent } from "../src/events/event.js";
import {
  buttonBitmaskFor,
  createLivePointerCaptureController,
  type LivePointerCaptureController,
  type PointerDispatchHook,
} from "../src/events/pointer-capture-live.js";
import {
  installPointerCaptureOnElement,
  type PointerCaptureElement,
  type PointerCaptureEventTarget,
} from "../src/events/pointer-input-compat.js";
import { __ks_setEventTrusted } from "../src/trust.js";

type Listener = (event: Idl.Event) => void;

function toListener(callback: Idl.EventListener): Listener {
  return typeof callback === "function" ? callback : (event) => callback.handleEvent(event);
}

function read(event: Idl.Event, key: string): unknown {
  return Reflect.get(event, key);
}

function captureFailure(run: () => void): unknown {
  try {
    run();
  } catch (error) {
    return error;
  }
  return null;
}

function errorName(error: unknown): string | null {
  if (error === null || typeof error !== "object") return null;
  const name: unknown = Reflect.get(error, "name");
  return typeof name === "string" ? name : null;
}

function requireEvent(event: Idl.Event | null): Idl.Event {
  if (event === null) throw new Error("expected a dispatched event");
  return event;
}

// Trusted dispatch mirrors dispatch.ts: mark the shim event trusted, then deliver it.
function dispatchTrustedTo(target: object, event: Idl.Event): boolean {
  const dispatchEvent: unknown = Reflect.get(target, "dispatchEvent");
  if (typeof dispatchEvent !== "function") throw new TypeError("target cannot dispatch");
  __ks_setEventTrusted(event, true);
  return Reflect.apply(dispatchEvent, target, [event]) === true;
}

interface LogEntry {
  readonly target: string;
  readonly event: Idl.Event;
}

class EventLog {
  readonly entries: LogEntry[] = [];

  record(target: string, event: Idl.Event): void {
    this.entries.push({ target, event });
  }

  sequence(): string[] {
    return this.entries.map((entry) => `${entry.event.type}@${entry.target}`);
  }

  last(type: string): Idl.Event | null {
    for (let index = this.entries.length - 1; index >= 0; index -= 1) {
      const entry = this.entries[index];
      if (entry !== undefined && entry.event.type === type) return entry.event;
    }
    return null;
  }
}

class FakeDocument implements PointerCaptureEventTarget {
  readonly #log: EventLog;

  constructor(log: EventLog) {
    this.#log = log;
  }

  dispatchEvent(event: Idl.Event): boolean {
    this.#log.record("document", event);
    return true;
  }
}

class FakeElement implements PointerCaptureElement, Idl.EventTarget {
  readonly nodeType = 1;
  readonly name: string;
  readonly ownerDocument: FakeDocument;
  readonly parent: FakeElement | null;
  isConnected = true;
  readonly #log: EventLog;
  readonly #listeners = new Map<string, Listener[]>();

  // installPointerCaptureOnElement installs these on the prototype, as it does for Element.
  declare setPointerCapture: (pointerId: unknown) => void;
  declare releasePointerCapture: (pointerId: unknown) => void;
  declare hasPointerCapture: (pointerId: unknown) => boolean;

  constructor(
    log: EventLog,
    name: string,
    ownerDocument: FakeDocument,
    parent: FakeElement | null,
  ) {
    this.#log = log;
    this.name = name;
    this.ownerDocument = ownerDocument;
    this.parent = parent;
  }

  contains(other: unknown): boolean {
    let current: unknown = other;
    while (current instanceof FakeElement) {
      if (current === this) return true;
      current = current.parent;
    }
    return false;
  }

  addEventListener(type: string, callback: Idl.EventListener | null): void {
    if (callback === null) return;
    const listeners = this.#listeners.get(type) ?? [];
    listeners.push(toListener(callback));
    this.#listeners.set(type, listeners);
  }

  removeEventListener(type: string, callback: Idl.EventListener | null): void {
    if (callback === null) return;
    const listeners = this.#listeners.get(type);
    if (listeners === undefined) return;
    const listener = toListener(callback);
    this.#listeners.set(
      type,
      listeners.filter((entry) => entry !== listener),
    );
  }

  dispatchEvent(event: Idl.Event): boolean {
    this.#log.record(this.name, event);
    const listeners = this.#listeners.get(event.type);
    if (listeners !== undefined) {
      for (const listener of [...listeners]) listener(event);
    }
    return true;
  }
}

// Mirrors the dispatchLocked wiring in §3.2: beforeDispatch may retarget, then the
// event is delivered once, then afterDispatch runs implicit release.
class PointerHarness {
  readonly log = new EventLog();
  readonly document = new FakeDocument(this.log);
  readonly controller: LivePointerCaptureController;
  readonly hook: PointerDispatchHook;

  constructor() {
    this.controller = createLivePointerCaptureController({
      dispatchTrusted: dispatchTrustedTo,
      PointerEvent: KsPointerEvent,
    });
    this.hook = this.controller.hook;
    installPointerCaptureOnElement(FakeElement.prototype, this.controller.manager);
  }

  element(name: string, parent: FakeElement | null = null): FakeElement {
    return new FakeElement(this.log, name, this.document, parent);
  }

  dispatch(target: FakeElement, event: Idl.Event, trusted = true): FakeElement {
    __ks_setEventTrusted(event, trusted);
    const type = event.type;
    const retargeted = this.hook.beforeDispatch(event, type, target, trusted);
    const effective = retargeted instanceof FakeElement ? retargeted : target;
    effective.dispatchEvent(event);
    if (trusted) this.hook.afterDispatch(event, type, effective, trusted);
    return effective;
  }
}

function mousePointer(
  type: string,
  pointerId: number,
  init?: Idl.PointerEventInit,
): KsPointerEvent {
  return new KsPointerEvent(type, {
    pointerId,
    pointerType: "mouse",
    isPrimary: true,
    ...init,
  });
}

function touchPointer(
  type: string,
  pointerId: number,
  init?: Idl.PointerEventInit,
): KsPointerEvent {
  return new KsPointerEvent(type, {
    pointerId,
    pointerType: "touch",
    isPrimary: true,
    buttons: 1,
    ...init,
  });
}

function mouseDown(pointerId: number, init?: Idl.PointerEventInit): KsPointerEvent {
  return mousePointer("pointerdown", pointerId, { buttons: 1, button: 0, ...init });
}

function mouseUp(pointerId: number, init?: Idl.PointerEventInit): KsPointerEvent {
  return mousePointer("pointerup", pointerId, { buttons: 0, button: 0, ...init });
}

describe("buttonBitmaskFor", () => {
  it("maps MouseEvent.button to the pressed-buttons bitmask", () => {
    expect([0, 1, 2, 3, 4].map((button) => buttonBitmaskFor(button))).toEqual([1, 4, 2, 8, 16]);
  });

  it("falls back to the primary button for an unknown index", () => {
    expect(buttonBitmaskFor(7)).toBe(1);
    expect(buttonBitmaskFor(-1)).toBe(1);
  });
});

describe("Batch 3 Run 1 regression: trusted pointerdown", () => {
  it("activates the pointer so capture works when CDP omits buttons", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    const states: boolean[] = [];
    child.addEventListener("pointerdown", (event) => {
      const pointerId = read(event, "pointerId");
      states.push(child.hasPointerCapture(pointerId));
      child.setPointerCapture(pointerId);
      states.push(child.hasPointerCapture(pointerId));
      child.releasePointerCapture(pointerId);
      states.push(child.hasPointerCapture(pointerId));
    });

    harness.dispatch(child, mouseDown(1, { buttons: 0, button: 0, clientX: 3, clientY: 4 }));

    expect(states).toEqual([false, true, false]);
    expect(harness.controller.manager.isActivePointer(1)).toBe(true);
    // set and release inside pointerdown never leaves a pending capture to process.
    expect(harness.log.sequence()).toEqual(["pointerdown@child1"]);
  });

  it("throws NotFoundError before the pointer is active", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    expect(errorName(captureFailure(() => child.setPointerCapture(1)))).toBe("NotFoundError");
    expect(errorName(captureFailure(() => child.releasePointerCapture(1)))).toBe("NotFoundError");
  });
});

describe("pointerevent_click_during_capture sequences", () => {
  it("captures on the pointerdown target and releases before click", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));

    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mouseUp(1));
    harness.dispatch(child, mousePointer("click", 1, { buttons: 0 }));

    expect(harness.log.sequence()).toEqual([
      "pointerdown@child1",
      "gotpointercapture@child1",
      "pointerup@child1",
      "lostpointercapture@child1",
      "click@child1",
    ]);
  });

  it("retargets pointermove, pointerup and the following click to a new capture target", () => {
    const harness = new PointerHarness();
    const child1 = harness.element("child1");
    const child2 = harness.element("child2");
    child1.addEventListener("pointerdown", () => child2.setPointerCapture(1));

    harness.dispatch(child1, mouseDown(1));
    harness.dispatch(child1, mousePointer("pointermove", 1, { buttons: 1 }));
    harness.dispatch(child1, mouseUp(1));
    harness.dispatch(child1, mousePointer("click", 1, { buttons: 0 }));

    expect(harness.log.sequence()).toEqual([
      "pointerdown@child1",
      "gotpointercapture@child2",
      "pointermove@child2",
      "pointerup@child2",
      "lostpointercapture@child2",
      "click@child2",
    ]);
  });

  it("keeps the hit-tested targets when no capture is set", () => {
    const harness = new PointerHarness();
    const child1 = harness.element("child1");
    const child2 = harness.element("child2");

    harness.dispatch(child1, mouseDown(1));
    harness.dispatch(child2, mouseUp(1));
    harness.dispatch(child1, mousePointer("click", 1, { buttons: 0 }));

    expect(harness.log.sequence()).toEqual([
      "pointerdown@child1",
      "pointerup@child2",
      "click@child1",
    ]);
  });

  it("retargets auxclick the same way as click", () => {
    const harness = new PointerHarness();
    const child1 = harness.element("child1");
    const child2 = harness.element("child2");
    child1.addEventListener("pointerdown", () => child2.setPointerCapture(1));

    harness.dispatch(child1, mouseDown(1));
    harness.dispatch(child1, mouseUp(1));
    harness.dispatch(child1, mousePointer("auxclick", 1, { buttons: 0 }));

    expect(harness.log.sequence()).toEqual([
      "pointerdown@child1",
      "gotpointercapture@child2",
      "pointerup@child2",
      "lostpointercapture@child2",
      "auxclick@child2",
    ]);
  });
});

describe("pointerevent_sequence_at_implicit_release_on_click timing", () => {
  it("releases capture before pointerout and pointerleave", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));

    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mouseUp(1));
    harness.dispatch(child, mousePointer("pointerout", 1, { buttons: 0 }));
    harness.dispatch(child, mousePointer("pointerleave", 1, { buttons: 0 }));

    expect(harness.log.sequence()).toEqual([
      "pointerdown@child1",
      "gotpointercapture@child1",
      "pointerup@child1",
      "lostpointercapture@child1",
      "pointerout@child1",
      "pointerleave@child1",
    ]);
  });

  it("dispatches trusted, bubbling, non-cancelable capture events with pointer fields", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));

    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mouseUp(1, { clientX: 7, clientY: 8 }));

    const got = requireEvent(harness.log.last("gotpointercapture"));
    const lost = requireEvent(harness.log.last("lostpointercapture"));
    for (const event of [got, lost]) {
      expect(event.isTrusted).toBe(true);
      expect(event.bubbles).toBe(true);
      expect(event.cancelable).toBe(false);
      expect(event.composed).toBe(true);
      expect(read(event, "pointerId")).toBe(1);
      expect(read(event, "pointerType")).toBe("mouse");
      expect(read(event, "clientX")).toBe(7);
      expect(read(event, "clientY")).toBe(8);
    }
  });
});

describe("touch implicit pointer capture", () => {
  it("sets pending capture before pointerdown listeners run", () => {
    const harness = new PointerHarness();
    const target = harness.element("touch-target");
    const pendingDuringListener: boolean[] = [];
    target.addEventListener("pointerdown", () => {
      pendingDuringListener.push(target.hasPointerCapture(7));
    });

    harness.dispatch(target, touchPointer("pointerdown", 7));

    expect(pendingDuringListener).toEqual([true]);
    expect(harness.controller.manager.getPendingCaptureTarget(7)).toBe(target);

    harness.dispatch(target, touchPointer("pointermove", 7));
    expect(harness.log.sequence()).toEqual([
      "pointerdown@touch-target",
      "gotpointercapture@touch-target",
      "pointermove@touch-target",
    ]);
  });

  it("lets a pointerdown listener cancel the implicit capture", () => {
    const harness = new PointerHarness();
    const target = harness.element("touch-target");
    target.addEventListener("pointerdown", () => target.releasePointerCapture(7));

    harness.dispatch(target, touchPointer("pointerdown", 7));
    harness.dispatch(target, touchPointer("pointermove", 7));

    expect(harness.controller.manager.getPendingCaptureTarget(7)).toBeNull();
    expect(harness.log.sequence()).toEqual([
      "pointerdown@touch-target",
      "pointermove@touch-target",
    ]);
  });

  it("removes the touch pointer from the active set on pointerup", () => {
    const harness = new PointerHarness();
    const target = harness.element("touch-target");

    harness.dispatch(target, touchPointer("pointerdown", 7));
    harness.dispatch(target, touchPointer("pointerup", 7, { buttons: 0 }));

    expect(harness.controller.manager.isActivePointer(7)).toBe(false);
    expect(errorName(captureFailure(() => target.setPointerCapture(7)))).toBe("NotFoundError");
  });
});

describe("mouse active pointer retention", () => {
  it("keeps the hovering mouse active with no buttons pressed after pointerup", () => {
    const harness = new PointerHarness();
    const element = harness.element("child1");

    harness.dispatch(element, mouseDown(1));
    harness.dispatch(element, mouseUp(1));

    expect(harness.controller.manager.isActivePointer(1)).toBe(true);
    expect(() => element.setPointerCapture(1)).not.toThrow();
    expect(element.hasPointerCapture(1)).toBe(false);
    expect(() => element.releasePointerCapture(1)).not.toThrow();
  });
});

describe("node disconnection during active capture", () => {
  it("fires lostpointercapture on the owner document", () => {
    const harness = new PointerHarness();
    const parent = harness.element("parent");
    const child = harness.element("child", parent);
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));

    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mousePointer("pointermove", 1, { buttons: 1 }));
    expect(harness.controller.manager.getActiveCaptureTarget(1)).toBe(child);

    child.isConnected = false;
    harness.controller.manager.onNodeDisconnected(parent);

    expect(harness.log.sequence().at(-1)).toBe("lostpointercapture@document");
    expect(harness.controller.manager.getActiveCaptureTarget(1)).toBeNull();
  });

  it("clears the released capture target used by the following click", () => {
    const harness = new PointerHarness();
    const child = harness.element("child1");
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));

    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mouseUp(1));
    expect(harness.controller.getLastReleasedCaptureTarget(1)).toBe(child);

    harness.controller.manager.onNodeDisconnected(child);

    expect(harness.controller.getLastReleasedCaptureTarget(1)).toBeNull();
  });
});

describe("re-entrancy and bounds", () => {
  it("bounds capture dispatch depth when a capture handler re-enters dispatch", () => {
    const harness = new PointerHarness();
    const first = harness.element("first");
    const second = harness.element("second");
    let gotCount = 0;
    const onGotPointerCapture = (): void => {
      gotCount += 1;
      const next = gotCount % 2 === 0 ? first : second;
      next.setPointerCapture(1);
      harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    };
    first.addEventListener("gotpointercapture", onGotPointerCapture);
    second.addEventListener("gotpointercapture", onGotPointerCapture);

    harness.dispatch(first, mouseDown(1));
    second.setPointerCapture(1);
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));

    expect(gotCount).toBeGreaterThan(0);
    expect(gotCount).toBeLessThanOrEqual(8);
  });

  it("moves capture from a lostpointercapture handler without recursing", () => {
    const harness = new PointerHarness();
    const first = harness.element("first");
    const second = harness.element("second");
    const third = harness.element("third");
    first.addEventListener("pointerdown", () => first.setPointerCapture(1));
    first.addEventListener("lostpointercapture", () => third.setPointerCapture(1));

    harness.dispatch(first, mouseDown(1));
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    second.setPointerCapture(1);
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));

    expect(harness.controller.manager.getActiveCaptureTarget(1)).toBe(third);
    const got = harness.log.sequence().filter((entry) => entry.startsWith("gotpointercapture"));
    expect(got).toEqual([
      "gotpointercapture@first",
      "gotpointercapture@second",
      "gotpointercapture@third",
    ]);
  });

  it("evicts the oldest pointer at MAX_ACTIVE_POINTERS", () => {
    const harness = new PointerHarness();
    const element = harness.element("child1");
    for (let pointerId = 0; pointerId < 100; pointerId += 1) {
      harness.dispatch(element, mouseDown(pointerId));
    }

    const manager = harness.controller.manager;
    expect(manager.isActivePointer(35)).toBe(false);
    expect(manager.isActivePointer(36)).toBe(true);
    expect(manager.isActivePointer(99)).toBe(true);
  });
});

describe("negative controls: synthetic and non-pointer events", () => {
  it("does not activate a pointer for an untrusted pointerdown", () => {
    const harness = new PointerHarness();
    const element = harness.element("child1");
    let trustedDuringListener: boolean | null = null;
    element.addEventListener("pointerdown", (event) => {
      trustedDuringListener = event.isTrusted;
    });

    harness.dispatch(element, mouseDown(77), false);

    expect(trustedDuringListener).toBe(false);
    expect(harness.controller.manager.isActivePointer(77)).toBe(false);
    expect(errorName(captureFailure(() => element.setPointerCapture(77)))).toBe("NotFoundError");
  });

  it("does not retarget or release capture for an untrusted pointerup", () => {
    const harness = new PointerHarness();
    const child1 = harness.element("child1");
    const child2 = harness.element("child2");
    child1.addEventListener("pointerdown", () => child2.setPointerCapture(1));
    harness.dispatch(child1, mouseDown(1));
    harness.dispatch(child1, mousePointer("pointermove", 1, { buttons: 1 }));
    expect(harness.controller.manager.getActiveCaptureTarget(1)).toBe(child2);

    harness.dispatch(child1, mouseUp(1), false);

    expect(harness.log.sequence().at(-1)).toBe("pointerup@child1");
    expect(harness.log.last("lostpointercapture")).toBeNull();
    expect(harness.controller.manager.getActiveCaptureTarget(1)).toBe(child2);
  });

  it("returns null and changes no state for trusted non-pointer events", () => {
    const harness = new PointerHarness();
    const element = harness.element("child1");

    expect(
      harness.hook.beforeDispatch(new KsEvent("keydown"), "keydown", element, true),
    ).toBeNull();
    expect(harness.hook.beforeDispatch(new KsEvent("input"), "input", element, true)).toBeNull();
    expect(
      harness.hook.beforeDispatch(
        new KsMouseEvent("mousedown", { button: 0 }),
        "mousedown",
        element,
        true,
      ),
    ).toBeNull();
    expect(harness.controller.manager.isActivePointer(0)).toBe(false);
    expect(harness.log.entries).toHaveLength(0);
  });

  it("never processes or retargets gotpointercapture and lostpointercapture", () => {
    const harness = new PointerHarness();
    const element = harness.element("child1");
    const capture = new KsPointerEvent("gotpointercapture", { pointerId: 1, bubbles: true });

    expect(harness.hook.beforeDispatch(capture, "gotpointercapture", element, true)).toBeNull();
    harness.hook.afterDispatch(capture, "gotpointercapture", element, true);
    expect(harness.log.entries).toHaveLength(0);
    expect(harness.controller.manager.isActivePointer(1)).toBe(false);
  });

  it("clears active pointers, capture and released targets on reset", () => {
    const harness = new PointerHarness();
    const first = harness.element("first");
    const second = harness.element("second");
    first.addEventListener("pointerdown", () => first.setPointerCapture(1));
    harness.dispatch(first, mouseDown(1));
    harness.dispatch(first, mouseUp(1));
    second.addEventListener("pointerdown", () => second.setPointerCapture(2));
    harness.dispatch(second, mouseDown(2));
    harness.dispatch(second, mousePointer("pointermove", 2, { buttons: 1 }));

    harness.controller.reset();

    const manager = harness.controller.manager;
    expect(manager.isActivePointer(1)).toBe(false);
    expect(manager.isActivePointer(2)).toBe(false);
    expect(manager.getActiveCaptureTarget(2)).toBeNull();
    expect(manager.getPendingCaptureTarget(2)).toBeNull();
    expect(harness.controller.getLastReleasedCaptureTarget(1)).toBeNull();
  });

  it("registers a reset hook that clears the same state", () => {
    const hooks: Array<() => void> = [];
    const controller = createLivePointerCaptureController({
      dispatchTrusted: dispatchTrustedTo,
      PointerEvent: KsPointerEvent,
      registerResetHook: (fn) => {
        hooks.push(fn);
      },
    });
    expect(hooks).toHaveLength(1);

    hooks[0]?.();
    expect(controller.manager.isActivePointer(1)).toBe(false);
  });
});

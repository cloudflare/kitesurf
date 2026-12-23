// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { KsMouseEvent, KsPointerEvent } from "../src/events/event.js";
import {
  afterPointerDispatch,
  beforePointerDispatch,
  hasPointerCapture,
  onNodeDisconnected,
  releasePointerCapture,
  resetPointerCapture,
  setPointerCapture,
  setPointerCaptureDispatcher,
} from "../src/events/pointer-capture-live.js";
import { __ks_setEventTrusted } from "../src/trust.js";

setPointerCaptureDispatcher((target, event) => {
  __ks_setEventTrusted(event, true);
  const dispatchEvent: unknown = Reflect.get(target, "dispatchEvent");
  if (typeof dispatchEvent !== "function") throw new TypeError("target cannot dispatch");
  return Reflect.apply(dispatchEvent, target, [event]) === true;
});

type Listener = (event: Idl.Event) => void;

function toListener(callback: Idl.EventListener): Listener {
  return typeof callback === "function" ? callback : (event) => callback.handleEvent(event);
}

function errorName(run: () => void): string | null {
  try {
    run();
  } catch (error) {
    if (error !== null && typeof error === "object") {
      const name: unknown = Reflect.get(error, "name");
      return typeof name === "string" ? name : null;
    }
    return null;
  }
  return null;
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

class FakeDocument {
  readonly #log: EventLog;
  constructor(log: EventLog) {
    this.#log = log;
  }
  dispatchEvent(event: Idl.Event): boolean {
    this.#log.record("document", event);
    return true;
  }
}

class FakeElement implements Idl.EventTarget {
  readonly nodeType = 1;
  readonly name: string;
  readonly ownerDocument: FakeDocument;
  readonly parent: FakeElement | null;
  isConnected = true;
  readonly #log: EventLog;
  readonly #listeners = new Map<string, Listener[]>();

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
    for (const listener of [...(this.#listeners.get(event.type) ?? [])]) listener(event);
    return true;
  }
  setPointerCapture(pointerId: unknown): void {
    setPointerCapture(this, pointerId);
  }
  releasePointerCapture(pointerId: unknown): void {
    releasePointerCapture(this, pointerId);
  }
  hasPointerCapture(pointerId: unknown): boolean {
    return hasPointerCapture(this, pointerId);
  }
}

class Harness {
  readonly log = new EventLog();
  readonly document = new FakeDocument(this.log);

  element(name: string, parent: FakeElement | null = null): FakeElement {
    return new FakeElement(this.log, name, this.document, parent);
  }
  dispatch(target: FakeElement, event: KsPointerEvent | KsMouseEvent, trusted = true): FakeElement {
    if (trusted) __ks_setEventTrusted(event, true);
    const type = event.type;
    const retargeted = beforePointerDispatch(event, type, target, trusted);
    const effective = retargeted instanceof FakeElement ? retargeted : target;
    effective.dispatchEvent(event);
    if (trusted) afterPointerDispatch(event, type, trusted);
    return effective;
  }
}

function pointer(
  type: string,
  pointerId: number,
  pointerType: string,
  init?: Idl.PointerEventInit,
): KsPointerEvent {
  return new KsPointerEvent(type, { pointerId, pointerType, isPrimary: true, ...init });
}

function mousePointer(
  type: string,
  pointerId: number,
  init?: Idl.PointerEventInit,
): KsPointerEvent {
  return pointer(type, pointerId, "mouse", init);
}

function mouseDown(pointerId: number, init?: Idl.PointerEventInit): KsPointerEvent {
  return mousePointer("pointerdown", pointerId, { buttons: 1, button: 0, ...init });
}

function mouseUp(pointerId: number, init?: Idl.PointerEventInit): KsPointerEvent {
  return mousePointer("pointerup", pointerId, { buttons: 0, button: 0, ...init });
}

function touchPointer(
  type: string,
  pointerId: number,
  init?: Idl.PointerEventInit,
): KsPointerEvent {
  return pointer(type, pointerId, "touch", { buttons: 1, ...init });
}

beforeEach(() => {
  resetPointerCapture();
});

describe("pointer capture state", () => {
  it("validates pointer id, connection and pressed buttons", () => {
    const harness = new Harness();
    const element = harness.element("a");
    expect(errorName(() => element.setPointerCapture(9))).toBe("NotFoundError");
    expect(errorName(() => element.releasePointerCapture(9))).toBe("NotFoundError");
    expect(element.hasPointerCapture(9)).toBe(false);

    harness.dispatch(element, mouseDown(2));
    element.isConnected = false;
    expect(errorName(() => element.setPointerCapture(2))).toBe("InvalidStateError");

    element.isConnected = true;
    harness.dispatch(element, mouseDown(4, { buttons: 0 }));
    expect(() => element.setPointerCapture(4)).not.toThrow();
    expect(element.hasPointerCapture(4)).toBe(false);
  });

  it("moves capture, fires got/lost in order, and is re-entrancy safe", () => {
    const harness = new Harness();
    const first = harness.element("first");
    const second = harness.element("second");
    harness.dispatch(first, mouseDown(7));
    first.setPointerCapture(7);
    harness.dispatch(first, mousePointer("pointermove", 7, { buttons: 1 }));
    expect(first.hasPointerCapture(7)).toBe(true);
    expect(harness.log.sequence()).toEqual([
      "pointerdown@first",
      "gotpointercapture@first",
      "pointermove@first",
    ]);
    const got = harness.log.last("gotpointercapture");
    expect(got?.bubbles).toBe(true);
    expect(got?.cancelable).toBe(false);
    expect(got?.composed).toBe(true);

    first.addEventListener("lostpointercapture", () => second.setPointerCapture(7));
    second.setPointerCapture(7);
    harness.dispatch(second, mousePointer("pointermove", 7, { buttons: 1 }));
    expect(first.hasPointerCapture(7)).toBe(false);
    expect(second.hasPointerCapture(7)).toBe(true);
    expect(harness.log.sequence()).toContain("lostpointercapture@first");
    expect(harness.log.sequence()).toContain("gotpointercapture@second");
  });

  it("clears capture on node disconnection and reset", () => {
    const harness = new Harness();
    const parent = harness.element("parent");
    const child = harness.element("child", parent);
    harness.dispatch(child, mouseDown(1));
    child.setPointerCapture(1);
    harness.dispatch(child, mousePointer("pointermove", 1, { buttons: 1 }));

    child.isConnected = false;
    onNodeDisconnected(child);
    expect(harness.log.sequence()).toContain("lostpointercapture@document");
    expect(child.hasPointerCapture(1)).toBe(false);

    const grandchild = harness.element("grandchild", parent);
    harness.dispatch(grandchild, mouseDown(9));
    grandchild.setPointerCapture(9);
    harness.dispatch(grandchild, mousePointer("pointermove", 9, { buttons: 1 }));
    onNodeDisconnected(parent);
    expect(grandchild.hasPointerCapture(9)).toBe(false);

    resetPointerCapture();
    expect(errorName(() => grandchild.setPointerCapture(9))).toBe("NotFoundError");
  });
});

describe("pointer dispatch bridge", () => {
  it("captures on pointerdown, retargets pointermove/up and releases before click", () => {
    const harness = new Harness();
    const first = harness.element("first");
    const second = harness.element("second");
    harness.dispatch(first, mouseDown(1));
    first.setPointerCapture(1);
    expect(harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }))).toBe(first);

    second.setPointerCapture(1);
    expect(harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }))).toBe(second);
    expect(harness.dispatch(first, mouseUp(1))).toBe(second);
    expect(harness.dispatch(first, new KsPointerEvent("click", { pointerId: 1 }))).toBe(second);
    expect(harness.dispatch(first, new KsPointerEvent("auxclick", { pointerId: 1 }))).toBe(first);
  });

  it("derives buttons from button when omitted and bounds active pointers", () => {
    const harness = new Harness();
    const element = harness.element("a");
    harness.dispatch(element, mousePointer("pointerdown", 3, { button: 0 }));
    element.setPointerCapture(3);
    expect(element.hasPointerCapture(3)).toBe(true);

    for (let id = 0; id < 100; id += 1) {
      harness.dispatch(element, mouseDown(id));
    }
    expect(errorName(() => element.setPointerCapture(35))).toBe("NotFoundError");
    expect(() => element.setPointerCapture(99)).not.toThrow();
  });

  it("copies pointer fields and stays trusted on capture events", () => {
    const harness = new Harness();
    const child = harness.element("child");
    child.addEventListener("pointerdown", () => child.setPointerCapture(1));
    harness.dispatch(child, mouseDown(1));
    harness.dispatch(child, mouseUp(1, { clientX: 7, clientY: 8 }));
    for (const type of ["gotpointercapture", "lostpointercapture"]) {
      const event = harness.log.last(type);
      if (event === null) throw new Error(`missing ${type}`);
      expect(event.isTrusted).toBe(true);
      expect(event.bubbles).toBe(true);
      expect(event.cancelable).toBe(false);
      expect(event.composed).toBe(true);
      expect(Reflect.get(event, "pointerId")).toBe(1);
      expect(Reflect.get(event, "pointerType")).toBe("mouse");
      expect(Reflect.get(event, "clientX")).toBe(7);
      expect(Reflect.get(event, "clientY")).toBe(8);
    }
  });

  it("releases implicit capture before pointerout and pointerleave", () => {
    const harness = new Harness();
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

  it("applies touch implicit capture and removes the touch pointer on pointerup", () => {
    const harness = new Harness();
    const target = harness.element("touch-target");
    const pendingDuringListener: boolean[] = [];
    target.addEventListener("pointerdown", () => {
      pendingDuringListener.push(target.hasPointerCapture(7));
    });
    harness.dispatch(target, touchPointer("pointerdown", 7));
    expect(pendingDuringListener).toEqual([true]);
    harness.dispatch(target, touchPointer("pointermove", 7));
    expect(harness.log.sequence()).toEqual([
      "pointerdown@touch-target",
      "gotpointercapture@touch-target",
      "pointermove@touch-target",
    ]);
    harness.dispatch(target, touchPointer("pointerup", 7, { buttons: 0 }));
    expect(errorName(() => target.setPointerCapture(7))).toBe("NotFoundError");
  });

  it("lets a pointerdown listener cancel touch implicit capture and keeps a hovering mouse active", () => {
    const harness = new Harness();
    const target = harness.element("touch-target");
    target.addEventListener("pointerdown", () => target.releasePointerCapture(7));
    harness.dispatch(target, touchPointer("pointerdown", 7));
    harness.dispatch(target, touchPointer("pointermove", 7));
    expect(harness.log.sequence()).toEqual([
      "pointerdown@touch-target",
      "pointermove@touch-target",
    ]);

    const mouse = harness.element("mouse-target");
    harness.dispatch(mouse, mouseDown(1));
    harness.dispatch(mouse, mouseUp(1));
    expect(() => mouse.setPointerCapture(1)).not.toThrow();
  });

  it("ignores untrusted and non-pointer events", () => {
    const harness = new Harness();
    const element = harness.element("a");
    harness.dispatch(element, mouseDown(1), false);
    expect(errorName(() => element.setPointerCapture(1))).toBe("NotFoundError");

    harness.dispatch(element, mouseDown(2));
    element.setPointerCapture(2);
    harness.dispatch(element, mousePointer("pointermove", 2, { buttons: 1 }));
    harness.dispatch(element, mouseUp(2), false);
    expect(element.hasPointerCapture(2)).toBe(true);
    expect(
      beforePointerDispatch(
        new KsMouseEvent("mousedown", { button: 0 }),
        "mousedown",
        element,
        true,
      ),
    ).toBeNull();
    expect(
      beforePointerDispatch(
        new KsPointerEvent("gotpointercapture", { pointerId: 2 }),
        "gotpointercapture",
        element,
        true,
      ),
    ).toBeNull();
  });

  it("bounds capture dispatch depth when a capture handler re-enters", () => {
    const harness = new Harness();
    const first = harness.element("first");
    const second = harness.element("second");
    let gotCount = 0;
    const onGot = (): void => {
      gotCount += 1;
      (gotCount % 2 === 0 ? first : second).setPointerCapture(1);
      harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    };
    first.addEventListener("gotpointercapture", onGot);
    second.addEventListener("gotpointercapture", onGot);
    harness.dispatch(first, mouseDown(1));
    second.setPointerCapture(1);
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    expect(gotCount).toBeGreaterThan(0);
    expect(gotCount).toBeLessThanOrEqual(8);
  });

  it("moves capture from a lostpointercapture handler without recursing", () => {
    const harness = new Harness();
    const first = harness.element("first");
    const second = harness.element("second");
    const third = harness.element("third");
    first.addEventListener("lostpointercapture", () => third.setPointerCapture(1));
    harness.dispatch(first, mouseDown(1));
    first.setPointerCapture(1);
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    second.setPointerCapture(1);
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    harness.dispatch(first, mousePointer("pointermove", 1, { buttons: 1 }));
    expect(harness.log.sequence()).toContain("gotpointercapture@third");
  });
});

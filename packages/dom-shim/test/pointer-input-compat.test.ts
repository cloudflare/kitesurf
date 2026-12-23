// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { Element } from "../src/element/element.js";
import { KsDataTransfer } from "../src/file-input.js";
import {
  KsEvent,
  KsInputEvent,
  KsMouseEvent,
  KsPointerEvent,
  KsUIEvent,
} from "../src/events/event.js";
import {
  applyPointerSecureContextGate,
  createCompatInputEvent,
  createCompatPointerEvent,
  createPointerCaptureManager,
  freezeInputEventTargetRanges,
  installPointerCaptureOnElement,
  installPointerInputCompat,
  normalizePointerEventInit,
  sphericalToTilt,
  tiltToSpherical,
  type ActivePointerState,
  type PointerCaptureEventTarget,
  type PointerCaptureElement,
  type PointerCaptureManager,
  type StaticRangeLike,
} from "../src/events/pointer-input-compat.js";

const CompatPointerEvent = createCompatPointerEvent();
const CompatInputEvent = createCompatInputEvent();

interface TiltCase {
  readonly tiltX: number;
  readonly tiltY: number;
  readonly azimuthAngle: number;
  readonly altitudeAngle: number;
}

interface SphericalCase {
  readonly azimuthAngle: number;
  readonly altitudeAngle: number;
  readonly tiltX: number;
  readonly tiltY: number;
}

// Every (tiltX, tiltY) -> (azimuthAngle, altitudeAngle) case from the WPT test.
const TILT_CASES: readonly TiltCase[] = [
  { tiltX: 0, tiltY: 0, azimuthAngle: 0, altitudeAngle: Math.PI / 2 },
  { tiltX: 0, tiltY: 90, azimuthAngle: Math.PI / 2, altitudeAngle: 0 },
  { tiltX: 0, tiltY: -90, azimuthAngle: (3 * Math.PI) / 2, altitudeAngle: 0 },
  { tiltX: 90, tiltY: 0, azimuthAngle: 0, altitudeAngle: 0 },
  { tiltX: 90, tiltY: 90, azimuthAngle: 0, altitudeAngle: 0 },
  { tiltX: 90, tiltY: -90, azimuthAngle: 0, altitudeAngle: 0 },
  { tiltX: -90, tiltY: 0, azimuthAngle: Math.PI, altitudeAngle: 0 },
  { tiltX: -90, tiltY: 90, azimuthAngle: 0, altitudeAngle: 0 },
  { tiltX: -90, tiltY: -90, azimuthAngle: 0, altitudeAngle: 0 },
  { tiltX: 0, tiltY: 45, azimuthAngle: Math.PI / 2, altitudeAngle: Math.PI / 4 },
  { tiltX: 0, tiltY: -45, azimuthAngle: (3 * Math.PI) / 2, altitudeAngle: Math.PI / 4 },
  { tiltX: 45, tiltY: 0, azimuthAngle: 0, altitudeAngle: Math.PI / 4 },
  { tiltX: -45, tiltY: 0, azimuthAngle: Math.PI, altitudeAngle: Math.PI / 4 },
];

// Every (azimuthAngle, altitudeAngle) -> (tiltX, tiltY) case from the WPT test.
const SPHERICAL_CASES: readonly SphericalCase[] = [
  { azimuthAngle: 0, altitudeAngle: 0, tiltX: 90, tiltY: 0 },
  { azimuthAngle: 0, altitudeAngle: Math.PI / 4, tiltX: 45, tiltY: 0 },
  { azimuthAngle: 0, altitudeAngle: Math.PI / 2, tiltX: 0, tiltY: 0 },
  { azimuthAngle: Math.PI / 2, altitudeAngle: 0, tiltX: 0, tiltY: 90 },
  { azimuthAngle: Math.PI / 2, altitudeAngle: Math.PI / 4, tiltX: 0, tiltY: 45 },
  { azimuthAngle: Math.PI, altitudeAngle: 0, tiltX: -90, tiltY: 0 },
  { azimuthAngle: Math.PI, altitudeAngle: Math.PI / 4, tiltX: -45, tiltY: 0 },
  { azimuthAngle: (3 * Math.PI) / 2, altitudeAngle: 0, tiltX: 0, tiltY: -90 },
  { azimuthAngle: (3 * Math.PI) / 2, altitudeAngle: Math.PI / 4, tiltX: 0, tiltY: -45 },
];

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

function dataTransferOf(event: object): unknown {
  return Reflect.get(event, "dataTransfer");
}

function rangeOffset(value: unknown): unknown {
  return value !== null && typeof value === "object"
    ? Reflect.get(value, "startOffset")
    : undefined;
}

function protoMethod(proto: object, name: string): Function {
  const value: unknown = Reflect.get(proto, name);
  if (typeof value !== "function") throw new Error(`missing prototype method ${name}`);
  return value;
}

function newInputEvent(init: unknown): KsInputEvent {
  return new CompatInputEvent("input", init as Idl.InputEventInit);
}

class FakeEventTarget implements PointerCaptureEventTarget {
  readonly dispatched: Idl.Event[] = [];
  onDispatch: ((event: Idl.Event) => void) | null = null;

  dispatchEvent(event: Idl.Event): boolean {
    this.dispatched.push(event);
    this.onDispatch?.(event);
    return true;
  }

  types(): string[] {
    return this.dispatched.map((event) => event.type);
  }
}

class FakeElement extends FakeEventTarget implements PointerCaptureElement {
  readonly nodeType = 1;
  isConnected = true;
  ownerDocument: PointerCaptureEventTarget | null;
  readonly parent: FakeElement | null;

  constructor(ownerDocument: PointerCaptureEventTarget | null, parent: FakeElement | null = null) {
    super();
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
}

function beginPrimary(manager: PointerCaptureManager, pointerId: number, buttons: number): void {
  const state: ActivePointerState = {
    pointerId,
    pointerType: "mouse",
    buttons,
    isPrimary: true,
  };
  manager.beginPointer(state);
}

describe("tilt <-> spherical angle conversion", () => {
  for (const testCase of TILT_CASES) {
    it(`converts tiltX=${testCase.tiltX}, tiltY=${testCase.tiltY}`, () => {
      const spherical = tiltToSpherical(testCase.tiltX, testCase.tiltY);
      expect(spherical.azimuthAngle).toBe(testCase.azimuthAngle);
      expect(spherical.altitudeAngle).toBe(testCase.altitudeAngle);

      const event = new CompatPointerEvent("pointerdown", {
        tiltX: testCase.tiltX,
        tiltY: testCase.tiltY,
      });
      expect(event.azimuthAngle).toBe(testCase.azimuthAngle);
      expect(event.altitudeAngle).toBe(testCase.altitudeAngle);
    });
  }

  it("defaults an empty init to azimuth 0 and altitude PI/2", () => {
    const event = new CompatPointerEvent("pointerdown", {});
    expect(event.azimuthAngle).toBe(0);
    expect(event.altitudeAngle).toBe(Math.PI / 2);
  });

  for (const testCase of SPHERICAL_CASES) {
    it(`converts azimuth=${testCase.azimuthAngle}, altitude=${testCase.altitudeAngle}`, () => {
      const tilt = sphericalToTilt(testCase.altitudeAngle, testCase.azimuthAngle);
      expect(tilt.tiltX).toBe(testCase.tiltX);
      expect(tilt.tiltY).toBe(testCase.tiltY);

      const event = new CompatPointerEvent("pointerdown", {
        azimuthAngle: testCase.azimuthAngle,
        altitudeAngle: testCase.altitudeAngle,
      });
      expect(event.tiltX).toBe(testCase.tiltX);
      expect(event.tiltY).toBe(testCase.tiltY);
    });
  }

  it("fills the omitted set with defaults for a single-member tilt init", () => {
    const tiltXOnly = new CompatPointerEvent("pointerdown", { tiltX: 45 });
    expect(tiltXOnly.tiltX).toBe(45);
    expect(tiltXOnly.tiltY).toBe(0);
    expect(tiltXOnly.azimuthAngle).toBe(0);
    expect(tiltXOnly.altitudeAngle).toBe(Math.PI / 4);

    const tiltYOnly = new CompatPointerEvent("pointerdown", { tiltY: 45 });
    expect(tiltYOnly.tiltX).toBe(0);
    expect(tiltYOnly.tiltY).toBe(45);
    expect(tiltYOnly.azimuthAngle).toBe(Math.PI / 2);
    expect(tiltYOnly.altitudeAngle).toBe(Math.PI / 4);
  });

  it("fills the omitted set with defaults for a single-member spherical init", () => {
    const azimuthOnly = new CompatPointerEvent("pointerdown", { azimuthAngle: Math.PI / 4 });
    expect(azimuthOnly.azimuthAngle).toBe(Math.PI / 4);
    expect(azimuthOnly.altitudeAngle).toBe(Math.PI / 2);
    expect(azimuthOnly.tiltX).toBe(0);
    expect(azimuthOnly.tiltY).toBe(0);

    const altitudeOnly = new CompatPointerEvent("pointerdown", { altitudeAngle: Math.PI / 4 });
    expect(altitudeOnly.azimuthAngle).toBe(0);
    expect(altitudeOnly.altitudeAngle).toBe(Math.PI / 4);
    expect(altitudeOnly.tiltX).toBe(45);
    expect(altitudeOnly.tiltY).toBe(0);
  });

  it("does not convert when both sets are present, defaulting omitted members", () => {
    const tiltXAzimuth = new CompatPointerEvent("pointerdown", {
      tiltX: 45,
      azimuthAngle: Math.PI / 4,
    });
    expect(tiltXAzimuth.tiltX).toBe(45);
    expect(tiltXAzimuth.tiltY).toBe(0);
    expect(tiltXAzimuth.azimuthAngle).toBe(Math.PI / 4);
    expect(tiltXAzimuth.altitudeAngle).toBe(Math.PI / 2);

    const tiltYAzimuth = new CompatPointerEvent("pointerdown", {
      tiltY: 45,
      azimuthAngle: Math.PI / 4,
    });
    expect(tiltYAzimuth.tiltX).toBe(0);
    expect(tiltYAzimuth.tiltY).toBe(45);
    expect(tiltYAzimuth.azimuthAngle).toBe(Math.PI / 4);
    expect(tiltYAzimuth.altitudeAngle).toBe(Math.PI / 2);

    const tiltXAltitude = new CompatPointerEvent("pointerdown", {
      tiltX: 45,
      altitudeAngle: Math.PI / 4,
    });
    expect(tiltXAltitude.tiltX).toBe(45);
    expect(tiltXAltitude.tiltY).toBe(0);
    expect(tiltXAltitude.azimuthAngle).toBe(0);
    expect(tiltXAltitude.altitudeAngle).toBe(Math.PI / 4);

    const tiltYAltitude = new CompatPointerEvent("pointerdown", {
      tiltY: 45,
      altitudeAngle: Math.PI / 4,
    });
    expect(tiltYAltitude.tiltX).toBe(0);
    expect(tiltYAltitude.tiltY).toBe(45);
    expect(tiltYAltitude.azimuthAngle).toBe(0);
    expect(tiltYAltitude.altitudeAngle).toBe(Math.PI / 4);
  });
});

describe("PointerEvent WebIDL init coercion", () => {
  it("coerces numeric strings and other members", () => {
    const normalized = normalizePointerEventInit({
      pointerId: "42",
      width: "2.5",
      height: "3.5",
      pressure: "0.25",
      tangentialPressure: "0.5",
      twist: "7",
      pointerType: 5,
      isPrimary: 1,
      persistentDeviceId: "9",
    });
    expect(normalized.pointerId).toBe(42);
    expect(normalized.width).toBe(2.5);
    expect(normalized.height).toBe(3.5);
    expect(normalized.pressure).toBe(0.25);
    expect(normalized.tangentialPressure).toBe(0.5);
    expect(normalized.twist).toBe(7);
    expect(normalized.pointerType).toBe("5");
    expect(normalized.isPrimary).toBe(true);
    expect(normalized.persistentDeviceId).toBe(9);
  });

  it("rejects non-finite angles with a TypeError", () => {
    expect(() => normalizePointerEventInit({ altitudeAngle: Number.NaN })).toThrow(TypeError);
    expect(() => normalizePointerEventInit({ azimuthAngle: Number.POSITIVE_INFINITY })).toThrow(
      TypeError,
    );
  });

  it("defaults only absent numeric members", () => {
    const empty = normalizePointerEventInit({});
    expect(empty.width).toBe(1);
    expect(empty.height).toBe(1);
    expect(empty.pressure).toBe(0);
    expect(normalizePointerEventInit({ width: null }).width).toBe(0);
  });

  it("rejects a primitive init dictionary", () => {
    expect(() => normalizePointerEventInit(5)).toThrow(TypeError);
    expect(() => normalizePointerEventInit("pointerdown")).toThrow(TypeError);
  });
});

describe("PointerEvent compat wrapper", () => {
  it("preserves the event inheritance chain and interface shape", () => {
    const event = new CompatPointerEvent("pointerdown");
    expect(event).toBeInstanceOf(KsPointerEvent);
    expect(event).toBeInstanceOf(KsMouseEvent);
    expect(event).toBeInstanceOf(KsUIEvent);
    expect(event).toBeInstanceOf(KsEvent);
    expect(CompatPointerEvent.name).toBe("PointerEvent");
    expect(CompatPointerEvent.length).toBe(1);
    expect(event.type).toBe("pointerdown");
    expect(Object.getPrototypeOf(CompatPointerEvent)).toBe(KsMouseEvent);
    expect(Object.getPrototypeOf(CompatPointerEvent.prototype)).toBe(KsMouseEvent.prototype);
    expect(CompatPointerEvent.prototype.constructor).toBe(CompatPointerEvent);
  });

  it("returns a fresh copy from getPredictedEvents", () => {
    const predicted = new KsPointerEvent("pointermove");
    const event = new CompatPointerEvent("pointerdown", { predictedEvents: [predicted] });
    const first = event.getPredictedEvents();
    first.push(new KsPointerEvent("pointermove"));
    expect(event.getPredictedEvents()).toHaveLength(1);
    expect(event.getPredictedEvents()[0]).toBe(predicted);
  });
});

describe("PointerEvent SecureContext gate", () => {
  afterEach(() => {
    applyPointerSecureContextGate(KsPointerEvent.prototype, true);
  });

  it("keeps getCoalescedEvents callable in a secure context", () => {
    const handle = installPointerInputCompat({ isSecureContext: true });
    const coalesced = new KsPointerEvent("pointermove");
    const event = new handle.PointerEvent("pointerdown", { coalescedEvents: [coalesced] });
    expect(event.getCoalescedEvents()).toHaveLength(1);
    const descriptor = Object.getOwnPropertyDescriptor(
      handle.PointerEvent.prototype,
      "getCoalescedEvents",
    );
    expect(descriptor?.value.length).toBe(0);
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.configurable).toBe(true);
  });

  it("hides getCoalescedEvents in a non-secure context", () => {
    const handle = installPointerInputCompat({ isSecureContext: false });
    const event = new handle.PointerEvent("pointerdown");
    expect("getCoalescedEvents" in event).toBe(false);
  });
});

describe("InputEvent dataTransfer", () => {
  it("preserves the InputEvent interface chain", () => {
    const event = newInputEvent({});
    expect(event).toBeInstanceOf(KsInputEvent);
    expect(event).toBeInstanceOf(KsUIEvent);
    expect(event).toBeInstanceOf(KsEvent);
    expect(CompatInputEvent.name).toBe("InputEvent");
    expect(CompatInputEvent.length).toBe(1);
    expect(Object.getPrototypeOf(CompatInputEvent)).toBe(KsUIEvent);
    expect(Object.getPrototypeOf(CompatInputEvent.prototype)).toBe(KsUIEvent.prototype);
    expect(CompatInputEvent.prototype.constructor).toBe(CompatInputEvent);
  });

  it("defaults to null", () => {
    const event = newInputEvent({});
    expect(dataTransferOf(event)).toBeNull();
  });

  it("preserves a passed DataTransfer", () => {
    const transfer = new KsDataTransfer();
    const event = newInputEvent({ dataTransfer: transfer });
    expect(dataTransferOf(event)).toBe(transfer);
  });

  it("rejects a primitive dataTransfer", () => {
    expect(() => newInputEvent({ dataTransfer: "bad" })).toThrow(TypeError);
    expect(() => newInputEvent({ dataTransfer: 7 })).toThrow(TypeError);
  });

  it("defines a readonly getter that brand-checks its receiver", () => {
    const descriptor = Object.getOwnPropertyDescriptor(CompatInputEvent.prototype, "dataTransfer");
    expect(descriptor?.set).toBeUndefined();
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.configurable).toBe(true);
    expect(descriptor?.get?.name).toBe("get dataTransfer");
    expect(descriptor?.get?.length).toBe(0);
    expect(() => descriptor?.get?.call({})).toThrow(TypeError);
  });
});

describe("InputEvent target ranges", () => {
  it("accepts an iterable and copies it", () => {
    const container = {};
    const range = {
      startContainer: container,
      startOffset: 1,
      endContainer: container,
      endOffset: 2,
    };
    const event = newInputEvent({ targetRanges: new Set([range]) });
    const ranges = event.getTargetRanges();
    expect(ranges).toHaveLength(1);
    expect(rangeOffset(ranges[0])).toBe(1);
  });

  it("rejects a non-iterable or malformed range", () => {
    expect(() => newInputEvent({ targetRanges: 5 })).toThrow(TypeError);
    expect(() => newInputEvent({ targetRanges: [{}] })).toThrow(TypeError);
  });

  it("pins the frozen ranges across later mutations", () => {
    const container = {};
    const snapshot: StaticRangeLike = {
      startContainer: container,
      startOffset: 1,
      endContainer: container,
      endOffset: 2,
      collapsed: false,
    };
    const event = newInputEvent({});
    freezeInputEventTargetRanges(event, [snapshot]);
    const original = [snapshot];
    original.push({ ...snapshot, startOffset: 5, endOffset: 6 });
    expect(original).toHaveLength(2);
    const ranges = event.getTargetRanges();
    expect(ranges).toHaveLength(1);
    expect(rangeOffset(ranges[0])).toBe(1);
  });

  it("brand-checks getTargetRanges", () => {
    const descriptor = Object.getOwnPropertyDescriptor(
      CompatInputEvent.prototype,
      "getTargetRanges",
    );
    expect(descriptor?.value.length).toBe(0);
    expect(descriptor?.value.name).toBe("getTargetRanges");
    expect(() => Reflect.apply(descriptor?.value, {}, [])).toThrow(TypeError);
  });
});

describe("pointer capture manager", () => {
  it("throws NotFoundError for an inactive pointer id", () => {
    const manager = createPointerCaptureManager();
    const element = new FakeElement(new FakeEventTarget());
    expect(errorName(captureFailure(() => manager.setPointerCapture(element, 9)))).toBe(
      "NotFoundError",
    );
    expect(errorName(captureFailure(() => manager.releasePointerCapture(element, 9)))).toBe(
      "NotFoundError",
    );
    expect(manager.hasPointerCapture(element, 9)).toBe(false);
  });

  it("throws InvalidStateError for a disconnected element", () => {
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 2, 1);
    const element = new FakeElement(new FakeEventTarget());
    element.isConnected = false;
    expect(errorName(captureFailure(() => manager.setPointerCapture(element, 2)))).toBe(
      "InvalidStateError",
    );
  });

  it("silently ignores setPointerCapture while no button is pressed", () => {
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 4, 0);
    const element = new FakeElement(new FakeEventTarget());
    expect(() => manager.setPointerCapture(element, 4)).not.toThrow();
    expect(manager.hasPointerCapture(element, 4)).toBe(false);
  });

  it("moves capture and dispatches got/lost events in order", () => {
    const document = new FakeEventTarget();
    const first = new FakeElement(document);
    const second = new FakeElement(document);
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 7, 1);

    manager.setPointerCapture(first, 7);
    expect(manager.hasPointerCapture(first, 7)).toBe(true);
    manager.processPendingPointerCapture(7);
    expect(first.types()).toEqual(["gotpointercapture"]);
    const got = first.dispatched[0];
    expect(got?.bubbles).toBe(true);
    expect(got?.cancelable).toBe(false);
    expect(got?.composed).toBe(true);
    expect(manager.getActiveCaptureTarget(7)).toBe(first);

    manager.processPendingPointerCapture(7);
    expect(first.types()).toEqual(["gotpointercapture"]);

    manager.setPointerCapture(second, 7);
    manager.processPendingPointerCapture(7);
    expect(first.types()).toEqual(["gotpointercapture", "lostpointercapture"]);
    expect(second.types()).toEqual(["gotpointercapture"]);
    expect(manager.getActiveCaptureTarget(7)).toBe(second);

    manager.implicitRelease(7);
    expect(second.types()).toEqual(["gotpointercapture", "lostpointercapture"]);
    expect(manager.isActivePointer(7)).toBe(false);
    expect(manager.getActiveCaptureTarget(7)).toBeNull();
  });

  it("fires lostpointercapture on the owner document when the node disconnects", () => {
    const document = new FakeEventTarget();
    const element = new FakeElement(document);
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 1, 1);
    manager.setPointerCapture(element, 1);
    manager.processPendingPointerCapture(1);

    element.isConnected = false;
    manager.onNodeDisconnected(element);

    expect(document.types()).toEqual(["lostpointercapture"]);
    expect(manager.hasPointerCapture(element, 1)).toBe(false);
    expect(manager.getActiveCaptureTarget(1)).toBeNull();
  });

  it("clears capture held by a descendant of the removed node", () => {
    const document = new FakeEventTarget();
    const parent = new FakeElement(document);
    const child = new FakeElement(document, parent);
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 8, 1);
    manager.setPointerCapture(child, 8);
    manager.processPendingPointerCapture(8);

    manager.onNodeDisconnected(parent);

    expect(document.types()).toEqual(["lostpointercapture"]);
    expect(manager.getActiveCaptureTarget(8)).toBeNull();
  });

  it("is re-entrancy safe when a listener calls setPointerCapture", () => {
    const document = new FakeEventTarget();
    const first = new FakeElement(document);
    const second = new FakeElement(document);
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 3, 1);
    manager.setPointerCapture(first, 3);
    manager.processPendingPointerCapture(3);
    first.onDispatch = (event) => {
      if (event.type === "lostpointercapture") manager.setPointerCapture(second, 3);
    };

    manager.setPointerCapture(second, 3);
    expect(() => manager.processPendingPointerCapture(3)).not.toThrow();
    expect(first.types()).toEqual(["gotpointercapture", "lostpointercapture"]);
    expect(second.types()).toEqual(["gotpointercapture"]);
    expect(manager.getActiveCaptureTarget(3)).toBe(second);
  });

  it("clears every map on reset", () => {
    const document = new FakeEventTarget();
    const element = new FakeElement(document);
    const manager = createPointerCaptureManager();
    beginPrimary(manager, 5, 1);
    manager.setPointerCapture(element, 5);
    manager.processPendingPointerCapture(5);

    manager.reset();

    expect(manager.isActivePointer(5)).toBe(false);
    expect(manager.hasPointerCapture(element, 5)).toBe(false);
    expect(manager.getActiveCaptureTarget(5)).toBeNull();
    expect(manager.getPendingCaptureTarget(5)).toBeNull();
  });
});

describe("Element pointer capture methods", () => {
  it("installs brand-checked methods with the right descriptors", () => {
    class CaptureElementProto {}
    const manager = createPointerCaptureManager();
    installPointerCaptureOnElement(CaptureElementProto.prototype, manager);
    const proto = CaptureElementProto.prototype;

    for (const name of ["setPointerCapture", "releasePointerCapture", "hasPointerCapture"]) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.writable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(protoMethod(proto, name).length).toBe(1);
    }

    expect(
      errorName(
        captureFailure(() => Reflect.apply(protoMethod(proto, "setPointerCapture"), {}, [1])),
      ),
    ).toBe("TypeError");
    expect(
      errorName(
        captureFailure(() => Reflect.apply(protoMethod(proto, "hasPointerCapture"), {}, [1])),
      ),
    ).toBe("TypeError");
  });

  it("routes calls to the shared manager", () => {
    class CaptureElementProto {}
    const manager = createPointerCaptureManager();
    installPointerCaptureOnElement(CaptureElementProto.prototype, manager);
    const proto = CaptureElementProto.prototype;
    const element = new FakeElement(new FakeEventTarget());
    beginPrimary(manager, 6, 1);

    Reflect.apply(protoMethod(proto, "setPointerCapture"), element, [6]);
    expect(manager.hasPointerCapture(element, 6)).toBe(true);
    expect(Reflect.apply(protoMethod(proto, "hasPointerCapture"), element, [6])).toBe(true);
    Reflect.apply(protoMethod(proto, "releasePointerCapture"), element, [6]);
    expect(manager.hasPointerCapture(element, 6)).toBe(false);
  });

  it("throws Illegal invocation on Element.prototype with a plain object receiver", () => {
    const manager = createPointerCaptureManager();
    installPointerCaptureOnElement(Element.prototype, manager);
    const setPointerCapture = protoMethod(Element.prototype, "setPointerCapture");
    expect(errorName(captureFailure(() => Reflect.apply(setPointerCapture, {}, [1])))).toBe(
      "TypeError",
    );
  });
});

describe("installPointerInputCompat", () => {
  it("returns a wired handle and registers the reset hook", () => {
    const hooks: Array<() => void> = [];
    const handle = installPointerInputCompat({
      ElementProto: {},
      isSecureContext: true,
      registerResetHook: (fn) => {
        hooks.push(fn);
      },
    });
    expect(handle.PointerEvent).toBeTypeOf("function");
    expect(handle.InputEvent).toBeTypeOf("function");
    expect(handle.captureManager.isActivePointer(1)).toBe(false);
    expect(hooks).toHaveLength(1);

    beginPrimary(handle.captureManager, 1, 1);
    expect(handle.captureManager.isActivePointer(1)).toBe(true);
    hooks[0]();
    expect(handle.captureManager.isActivePointer(1)).toBe(false);
  });
});

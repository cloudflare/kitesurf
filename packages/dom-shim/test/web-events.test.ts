// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { KsDataTransfer } from "../src/file-input.js";
import { FormData, KsFormDataEvent } from "../src/form-data.js";
import {
  KsCommandEvent,
  KsDeviceMotionEvent,
  KsDeviceOrientationEvent,
  KsEvent,
  KsInputEvent,
  KsMouseEvent,
  KsPageRevealEvent,
  KsPageSwapEvent,
  KsPointerEvent,
  KsProgressEvent,
  KsToggleEvent,
  KsUIEvent,
  setEventTarget,
  setPointerEventSecureContext,
} from "../src/events/event.js";

type InterfaceCtor = Function & { readonly prototype: object };

function initOf<T extends object>(members: Record<string, unknown>): T {
  const init: object = {};
  for (const [key, value] of Object.entries(members)) Reflect.set(init, key, value);
  return init as T;
}

function getterOf(ctor: InterfaceCtor, attribute: string): Function {
  const descriptor = Object.getOwnPropertyDescriptor(ctor.prototype, attribute);
  if (!descriptor || typeof descriptor.get !== "function") {
    throw new Error(`${ctor.name}.prototype.${attribute} is not an accessor getter`);
  }
  return descriptor.get;
}

function elementStub(): Idl.Element {
  return initOf<Idl.Element>({ nodeType: 1 });
}

function rectElement(left: number, top: number): Idl.Element {
  return initOf<Idl.Element>({
    nodeType: 1,
    getBoundingClientRect: () => ({ left, top, right: left, bottom: top, width: 0, height: 0 }),
  });
}

const INTERFACE_CASES = [
  {
    name: "ToggleEvent",
    ctor: KsToggleEvent,
    length: 1,
    attributes: ["oldState", "newState", "source"],
    create: () => new KsToggleEvent("toggle"),
  },
  {
    name: "CommandEvent",
    ctor: KsCommandEvent,
    length: 1,
    attributes: ["source", "command"],
    create: () => new KsCommandEvent("command"),
  },
  {
    name: "FormDataEvent",
    ctor: KsFormDataEvent,
    length: 2,
    attributes: ["formData"],
    create: () => new KsFormDataEvent("formdata", { formData: new FormData() }),
  },
  {
    name: "PageSwapEvent",
    ctor: KsPageSwapEvent,
    length: 1,
    attributes: ["activation", "viewTransition"],
    create: () => new KsPageSwapEvent("pageswap"),
  },
  {
    name: "PageRevealEvent",
    ctor: KsPageRevealEvent,
    length: 1,
    attributes: ["viewTransition"],
    create: () => new KsPageRevealEvent("pagereveal"),
  },
  {
    name: "ProgressEvent",
    ctor: KsProgressEvent,
    length: 1,
    attributes: ["lengthComputable", "loaded", "total"],
    create: () => new KsProgressEvent("progress"),
  },
] as const;

describe("event interface shapes", () => {
  it("pins names, lengths, branding, descriptors, receivers and construction", () => {
    for (const testCase of INTERFACE_CASES) {
      expect(testCase.ctor.name, testCase.name).toBe(testCase.name);
      expect(testCase.ctor.length, testCase.name).toBe(testCase.length);
      expect(Object.getPrototypeOf(testCase.ctor), testCase.name).toBe(KsEvent);
      expect(Object.getPrototypeOf(testCase.ctor.prototype), testCase.name).toBe(KsEvent.prototype);
      expect(Object.prototype.toString.call(testCase.create()), testCase.name).toBe(
        `[object ${testCase.name}]`,
      );
      expect(Object.prototype.toString.call(testCase.ctor.prototype), testCase.name).toBe(
        `[object ${testCase.name}]`,
      );
      for (const attribute of testCase.attributes) {
        const descriptor = Object.getOwnPropertyDescriptor(testCase.ctor.prototype, attribute);
        expect(descriptor?.enumerable, attribute).toBe(true);
        expect(descriptor?.configurable, attribute).toBe(true);
        expect(typeof descriptor?.get, attribute).toBe("function");
        expect(descriptor?.set, attribute).toBeUndefined();
        const get = getterOf(testCase.ctor, attribute);
        expect(() => Reflect.apply(get, {}, []), attribute).toThrow(TypeError);
        expect(() => Reflect.apply(get, new KsEvent("type"), []), attribute).toThrow(TypeError);
      }
      expect(() => Reflect.apply(testCase.ctor, undefined, ["type"])).toThrow(TypeError);
      expect(() => Reflect.construct(testCase.ctor, ["type", 42])).toThrow(TypeError);
    }
  });
});

describe("modern event constructors", () => {
  it("ToggleEvent and CommandEvent defaults, init members and source validation", () => {
    const toggle = new KsToggleEvent("toggle");
    expect([toggle.oldState, toggle.newState, toggle.source]).toEqual(["", "", null]);
    const source = elementStub();
    const filled = new KsToggleEvent("toggle", {
      oldState: "open",
      newState: "closed",
      source,
      bubbles: true,
      cancelable: true,
      composed: true,
    });
    expect([filled.oldState, filled.newState, filled.source]).toEqual(["open", "closed", source]);
    expect([filled.bubbles, filled.cancelable, filled.composed]).toEqual([true, true, true]);
    const command = new KsCommandEvent("command");
    expect([command.command, command.source]).toEqual(["", null]);
    const withCommand = new KsCommandEvent("command", { command: "--show-modal", source });
    expect([withCommand.command, withCommand.source]).toEqual(["--show-modal", source]);
    expect(() => new KsToggleEvent("toggle", initOf<Idl.ToggleEventInit>({ source: {} }))).toThrow(
      TypeError,
    );
    expect(
      () => new KsToggleEvent("toggle", initOf<Idl.ToggleEventInit>({ source: "open" })),
    ).toThrow(TypeError);
    expect(
      () => new KsCommandEvent("command", initOf<Idl.CommandEventInit>({ source: {} })),
    ).toThrow(TypeError);
  });

  it("PageSwapEvent and PageRevealEvent defaults and object member validation", () => {
    const swap = new KsPageSwapEvent("pageswap");
    expect([swap.activation, swap.viewTransition]).toEqual([null, null]);
    const activation: Idl.NavigationActivation = {};
    const viewTransition = { types: [] };
    expect(new KsPageSwapEvent("pageswap", { activation, viewTransition }).activation).toBe(
      activation,
    );
    expect(new KsPageRevealEvent("pagereveal").viewTransition).toBeNull();
    expect(new KsPageRevealEvent("pagereveal", { viewTransition }).viewTransition).toBe(
      viewTransition,
    );
    expect(
      () => new KsPageSwapEvent("pageswap", initOf<Idl.PageSwapEventInit>({ activation: 1 })),
    ).toThrow(TypeError);
    expect(
      () =>
        new KsPageSwapEvent("pageswap", initOf<Idl.PageSwapEventInit>({ viewTransition: "fade" })),
    ).toThrow(TypeError);
    expect(
      () =>
        new KsPageRevealEvent("pagereveal", initOf<Idl.PageRevealEventInit>({ viewTransition: 1 })),
    ).toThrow(TypeError);
  });

  it("FormDataEvent requires the formData member and a FormData value", () => {
    expect(() => Reflect.construct(KsFormDataEvent, ["formdata"])).toThrow(
      /2 arguments required, but only 1 present\./,
    );
    expect(() => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({}))).toThrow(
      TypeError,
    );
    expect(
      () => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({ formData: null })),
    ).toThrow(TypeError);
    expect(
      () => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({ formData: {} })),
    ).toThrow(TypeError);
    const formData = new FormData();
    formData.set("name", "kitesurf");
    const event = new KsFormDataEvent("formdata", { formData });
    expect(event.formData).toBe(formData);
    expect(event.formData.get("name")).toBe("kitesurf");
  });

  it("ProgressEvent coerces doubles and rejects non-finite values", () => {
    const empty = new KsProgressEvent("progress");
    expect([empty.lengthComputable, empty.loaded, empty.total]).toEqual([false, 0, 0]);
    const event = new KsProgressEvent("progress", {
      lengthComputable: true,
      loaded: 12,
      total: 40,
    });
    expect([event.lengthComputable, event.loaded, event.total]).toEqual([true, 12, 40]);
    expect(() => new KsProgressEvent("progress", { loaded: Number.NaN })).toThrow(TypeError);
    expect(() => new KsProgressEvent("progress", { total: Number.POSITIVE_INFINITY })).toThrow(
      TypeError,
    );
    expect(() => new KsProgressEvent("progress", { loaded: Number.NEGATIVE_INFINITY })).toThrow(
      TypeError,
    );
    expect(new KsProgressEvent("progress", { loaded: -0 }).loaded).toBe(0);
    const init: Idl.ToggleEventInit = { oldState: "closed", newState: "open" };
    const toggle = new KsToggleEvent("toggle", init);
    init.oldState = "mutated";
    expect(toggle.oldState).toBe("closed");
  });
});

const TILT_CASES = [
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
const SPHERICAL_CASES = [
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

describe("PointerEvent constructor", () => {
  it("has the pinned shape", () => {
    expect(KsPointerEvent.name).toBe("PointerEvent");
    expect(KsPointerEvent.length).toBe(1);
    expect(Object.getPrototypeOf(KsPointerEvent)).toBe(KsMouseEvent);
    expect(KsPointerEvent.prototype.constructor).toBe(KsPointerEvent);
    const event = new KsPointerEvent("pointerdown");
    expect(event).toBeInstanceOf(KsMouseEvent);
    expect(event).toBeInstanceOf(KsUIEvent);
    expect(event).toBeInstanceOf(KsEvent);
  });

  it("converts tilt and spherical angles", () => {
    for (const testCase of TILT_CASES) {
      const event = new KsPointerEvent("pointerdown", {
        tiltX: testCase.tiltX,
        tiltY: testCase.tiltY,
      });
      // The conversion goes through tan/atan, so the last digit of the result can differ
      // from the exact angle.
      expect(event.azimuthAngle, `tilt ${testCase.tiltX},${testCase.tiltY}`).toBeCloseTo(
        testCase.azimuthAngle,
        12,
      );
      expect(event.altitudeAngle, `tilt ${testCase.tiltX},${testCase.tiltY}`).toBeCloseTo(
        testCase.altitudeAngle,
        12,
      );
    }
    for (const testCase of SPHERICAL_CASES) {
      const event = new KsPointerEvent("pointerdown", {
        azimuthAngle: testCase.azimuthAngle,
        altitudeAngle: testCase.altitudeAngle,
      });
      expect(event.tiltX, `spherical ${testCase.azimuthAngle},${testCase.altitudeAngle}`).toBe(
        testCase.tiltX,
      );
      expect(event.tiltY, `spherical ${testCase.azimuthAngle},${testCase.altitudeAngle}`).toBe(
        testCase.tiltY,
      );
    }
  });

  it("defaults missing members and preserves mixed inits", () => {
    const empty = new KsPointerEvent("pointerdown", {});
    expect(empty.azimuthAngle).toBe(0);
    expect(empty.altitudeAngle).toBe(Math.PI / 2);
    expect(empty.pointerId).toBe(0);
    expect([empty.width, empty.height, empty.pressure]).toEqual([1, 1, 0]);
    expect([empty.pointerType, empty.isPrimary]).toEqual(["", false]);
    const tiltXOnly = new KsPointerEvent("pointerdown", { tiltX: 45 });
    expect([tiltXOnly.tiltY, tiltXOnly.azimuthAngle]).toEqual([0, 0]);
    expect(tiltXOnly.altitudeAngle).toBeCloseTo(Math.PI / 4, 12);
    const azimuthOnly = new KsPointerEvent("pointerdown", { azimuthAngle: Math.PI / 4 });
    expect([azimuthOnly.altitudeAngle, azimuthOnly.tiltX]).toEqual([Math.PI / 2, 0]);
    const mixed = new KsPointerEvent("pointerdown", {
      tiltX: 45,
      azimuthAngle: Math.PI / 4,
      altitudeAngle: Math.PI / 4,
    });
    expect([mixed.tiltX, mixed.tiltY, mixed.azimuthAngle, mixed.altitudeAngle]).toEqual([
      45,
      0,
      Math.PI / 4,
      Math.PI / 4,
    ]);
  });

  it("coerces init members and rejects invalid values", () => {
    const event = new KsPointerEvent(
      "pointerdown",
      initOf<Idl.PointerEventInit>({
        pointerId: "42",
        width: "2.5",
        height: "3.5",
        pressure: "0.25",
        tangentialPressure: "0.5",
        twist: "7",
        pointerType: 5,
        isPrimary: 1,
        persistentDeviceId: "9",
      }),
    );
    expect([
      event.pointerId,
      event.width,
      event.height,
      event.pressure,
      event.tangentialPressure,
      event.twist,
      event.pointerType,
      event.isPrimary,
      event.persistentDeviceId,
    ]).toEqual([42, 2.5, 3.5, 0.25, 0.5, 7, "5", true, 9]);
    expect(
      new KsPointerEvent("pointerdown", initOf<Idl.PointerEventInit>({ width: null })).width,
    ).toBe(0);
    expect(() => new KsPointerEvent("pointerdown", { altitudeAngle: Number.NaN })).toThrow(
      TypeError,
    );
    expect(
      () => new KsPointerEvent("pointerdown", { azimuthAngle: Number.POSITIVE_INFINITY }),
    ).toThrow(TypeError);
    expect(
      () => new KsPointerEvent("pointerdown", initOf<Idl.PointerEventInit>({ width: NaN })),
    ).toThrow(TypeError);
    expect(() => Reflect.construct(KsPointerEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(KsPointerEvent, ["pointerdown", 5])).toThrow(TypeError);
    const predicted = new KsPointerEvent("pointermove");
    const withSubs = new KsPointerEvent("pointerdown", { predictedEvents: [predicted] });
    const first = withSubs.getPredictedEvents();
    first.push(new KsPointerEvent("pointermove"));
    expect(withSubs.getPredictedEvents()).toHaveLength(1);
    expect(withSubs.getPredictedEvents()[0]).toBe(predicted);
  });
});

describe("PointerEvent SecureContext gate", () => {
  afterEach(() => {
    setPointerEventSecureContext(true);
  });

  it("deletes getCoalescedEvents when insecure and restores it when secure", () => {
    const coalesced = new KsPointerEvent("pointermove");
    const event = new KsPointerEvent("pointerdown", { coalescedEvents: [coalesced] });
    expect(event.getCoalescedEvents()).toHaveLength(1);
    setPointerEventSecureContext(false);
    expect("getCoalescedEvents" in event).toBe(false);
    setPointerEventSecureContext(true);
    expect(event.getCoalescedEvents()).toHaveLength(1);
  });
});

describe("InputEvent constructor", () => {
  function inputEvent(init?: unknown): KsInputEvent {
    return new KsInputEvent("input", init as Idl.InputEventInit);
  }

  it("has the pinned shape, dataTransfer getter and targetRanges validation", () => {
    const empty = inputEvent({});
    expect(KsInputEvent.name).toBe("InputEvent");
    expect(KsInputEvent.length).toBe(1);
    expect(Object.getPrototypeOf(KsInputEvent)).toBe(KsUIEvent);
    expect(KsInputEvent.prototype.constructor).toBe(KsInputEvent);
    expect(empty).toBeInstanceOf(KsUIEvent);
    expect(Reflect.get(empty, "dataTransfer")).toBeNull();
    const transfer = new KsDataTransfer();
    expect(Reflect.get(inputEvent({ dataTransfer: transfer }), "dataTransfer")).toBe(transfer);
    expect(() => inputEvent({ dataTransfer: "bad" })).toThrow(TypeError);
    expect(() => inputEvent({ dataTransfer: 7 })).toThrow(TypeError);
    const dataTransfer = Object.getOwnPropertyDescriptor(KsInputEvent.prototype, "dataTransfer");
    expect(dataTransfer?.set).toBeUndefined();
    expect(dataTransfer?.enumerable).toBe(true);
    expect(dataTransfer?.configurable).toBe(true);
    expect(dataTransfer?.get?.name).toBe("get dataTransfer");
    expect(dataTransfer?.get?.length).toBe(0);
    expect(() => dataTransfer?.get?.call({})).toThrow(TypeError);

    const container = {};
    const range = {
      startContainer: container,
      startOffset: 1,
      endContainer: container,
      endOffset: 2,
    };
    const source = [range];
    const event = inputEvent({ targetRanges: new Set(source) });
    source.push({ ...range, startOffset: 5 });
    const ranges = event.getTargetRanges();
    expect(ranges).toHaveLength(1);
    expect(ranges[0]).toMatchObject({ startOffset: 1 });
    expect(() => inputEvent({ targetRanges: 5 })).toThrow(TypeError);
    expect(() => inputEvent({ targetRanges: [{}] })).toThrow(TypeError);
    const targetRanges = Object.getOwnPropertyDescriptor(KsInputEvent.prototype, "getTargetRanges");
    expect(targetRanges?.value.length).toBe(0);
    expect(targetRanges?.value.name).toBe("getTargetRanges");
    expect(() => Reflect.apply(targetRanges?.value, {}, [])).toThrow(TypeError);
    expect(() => Reflect.construct(KsInputEvent, [])).toThrow(TypeError);
    expect(() => Reflect.construct(KsInputEvent, ["input", 5])).toThrow(TypeError);
  });
});

describe("MouseEvent offsets and device permissions", () => {
  it("adds offset accessors and computes coordinates", () => {
    for (const name of ["offsetX", "offsetY", "layerX", "layerY"]) {
      const descriptor = Object.getOwnPropertyDescriptor(KsMouseEvent.prototype, name);
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
      expect(typeof descriptor?.get, name).toBe("function");
      expect(descriptor?.set, name).toBeUndefined();
      const get = getterOf(KsMouseEvent, name);
      expect(() => Reflect.apply(get, {}, []), name).toThrow(TypeError);
      expect(() => Reflect.apply(get, new KsEvent("click"), []), name).toThrow(TypeError);
    }
    const before = new KsMouseEvent("click", { clientX: 12, clientY: 34, pageX: 50, pageY: 70 });
    expect([
      Reflect.get(before, "offsetX"),
      Reflect.get(before, "offsetY"),
      Reflect.get(before, "layerX"),
      Reflect.get(before, "layerY"),
    ]).toEqual([50, 70, 50, 70]);
    const dispatched = new KsMouseEvent("click", {
      clientX: 120,
      clientY: 240,
      pageX: 220,
      pageY: 440,
    });
    setEventTarget(dispatched, rectElement(20, 40));
    expect([
      Reflect.get(dispatched, "offsetX"),
      Reflect.get(dispatched, "offsetY"),
      Reflect.get(dispatched, "layerX"),
      Reflect.get(dispatched, "layerY"),
    ]).toEqual([100, 200, 220, 440]);
    const fallback = new KsMouseEvent("click", {
      clientX: 15,
      clientY: 25,
      pageX: 115,
      pageY: 125,
    });
    setEventTarget(fallback, elementStub());
    expect([Reflect.get(fallback, "offsetX"), Reflect.get(fallback, "offsetY")]).toEqual([15, 25]);
    const event = new KsMouseEvent("click", { clientX: 5, clientY: 6, button: 2 });
    expect([event.clientX, event.pageX, event.button]).toEqual([5, 5, 2]);
    expect(event.getModifierState("Shift")).toBe(false);
  });

  it("adds requestPermission to both device interfaces", async () => {
    for (const ctor of [KsDeviceMotionEvent, KsDeviceOrientationEvent]) {
      const descriptor = Object.getOwnPropertyDescriptor(ctor, "requestPermission");
      expect(descriptor?.writable, ctor.name).toBe(true);
      expect(descriptor?.enumerable, ctor.name).toBe(true);
      expect(descriptor?.configurable, ctor.name).toBe(true);
      const requestPermission = descriptor?.value;
      expect(typeof requestPermission, ctor.name).toBe("function");
      if (typeof requestPermission !== "function") throw new Error("missing requestPermission");
      expect(requestPermission.name).toBe("requestPermission");
      expect(requestPermission.length).toBe(0);
      await expect(requestPermission.call(ctor)).resolves.toBe("granted");
    }
  });
});

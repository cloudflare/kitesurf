// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { FormData } from "../src/form-data.js";
import {
  KsDeviceMotionEvent,
  KsDeviceOrientationEvent,
  KsEvent,
  KsMouseEvent,
  setEventTarget,
} from "../src/events/event.js";
import {
  KsCommandEvent,
  KsFormDataEvent,
  KsPageRevealEvent,
  KsPageSwapEvent,
  KsProgressEvent,
  KsToggleEvent,
  installModernEventIdlGaps,
  type ModernEventGlobalsTarget,
} from "../src/events/web-events.js";

type InterfaceCtor = Function & { readonly prototype: object };

interface InterfaceCase {
  readonly name: string;
  readonly ctor: InterfaceCtor;
  readonly length: number;
  readonly attributes: readonly string[];
  readonly create: () => object;
}

const INTERFACE_CASES: readonly InterfaceCase[] = [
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
];

const MOUSE_OFFSETS = ["offsetX", "offsetY", "layerX", "layerY"] as const;

beforeAll(() => {
  installModernEventIdlGaps();
});

function getterOf(ctor: InterfaceCtor, attribute: string): Function {
  const descriptor = Object.getOwnPropertyDescriptor(ctor.prototype, attribute);
  if (!descriptor || typeof descriptor.get !== "function") {
    throw new Error(`${ctor.name}.prototype.${attribute} is not an accessor getter`);
  }
  return descriptor.get;
}

// The constructors duck-check Element conversions through nodeType, so a stand-in
// object is enough here and keeps the DOM tree out of these tests.
function elementStub(): Idl.Element {
  return initOf<Idl.Element>({ nodeType: 1 });
}

function rectElement(left: number, top: number): Idl.Element {
  return initOf<Idl.Element>({
    nodeType: 1,
    getBoundingClientRect: () => ({ left, top, right: left, bottom: top, width: 0, height: 0 }),
  });
}

// Builds an init dictionary holding a value the generated types reject but that
// WebIDL conversion must still handle.
function initOf<T extends object>(members: Record<string, unknown>): T {
  const init: object = {};
  for (const [key, value] of Object.entries(members)) Reflect.set(init, key, value);
  return init as T;
}

for (const testCase of INTERFACE_CASES) {
  describe(testCase.name, () => {
    it("has the pinned interface shape", () => {
      expect(testCase.ctor.name).toBe(testCase.name);
      expect(testCase.ctor.length).toBe(testCase.length);
      expect(Object.getPrototypeOf(testCase.ctor)).toBe(KsEvent);
      expect(Object.getPrototypeOf(testCase.ctor.prototype)).toBe(KsEvent.prototype);
    });

    it("brands instances and its prototype with the interface name", () => {
      expect(Object.prototype.toString.call(testCase.create())).toBe(`[object ${testCase.name}]`);
      expect(Object.prototype.toString.call(testCase.ctor.prototype)).toBe(
        `[object ${testCase.name}]`,
      );
    });

    it("exposes every attribute as a readonly own accessor", () => {
      for (const attribute of testCase.attributes) {
        const descriptor = Object.getOwnPropertyDescriptor(testCase.ctor.prototype, attribute);
        expect(descriptor?.enumerable, attribute).toBe(true);
        expect(descriptor?.configurable, attribute).toBe(true);
        expect(typeof descriptor?.get, attribute).toBe("function");
        expect(descriptor?.set, attribute).toBeUndefined();
      }
    });

    it("rejects a foreign receiver in every attribute getter", () => {
      for (const attribute of testCase.attributes) {
        const get = getterOf(testCase.ctor, attribute);
        expect(() => Reflect.apply(get, {}, []), attribute).toThrow(TypeError);
        expect(() => Reflect.apply(get, new KsEvent("type"), []), attribute).toThrow(TypeError);
      }
    });

    it("requires new", () => {
      expect(() => Reflect.apply(testCase.ctor, undefined, ["type"])).toThrow(TypeError);
    });

    it("rejects a primitive init dictionary", () => {
      expect(() => Reflect.construct(testCase.ctor, ["type", 42])).toThrow(TypeError);
    });
  });
}

describe("ToggleEvent", () => {
  it("defaults to empty state strings and a null source", () => {
    const event = new KsToggleEvent("toggle");
    expect(event.oldState).toBe("");
    expect(event.newState).toBe("");
    expect(event.source).toBeNull();
  });

  it("reads init members and inherits Event flags", () => {
    const source = elementStub();
    const event = new KsToggleEvent("toggle", {
      oldState: "open",
      newState: "closed",
      source,
      bubbles: true,
      cancelable: true,
      composed: true,
    });
    expect(event.oldState).toBe("open");
    expect(event.newState).toBe("closed");
    expect(event.source).toBe(source);
    expect(event.bubbles).toBe(true);
    expect(event.cancelable).toBe(true);
    expect(event.composed).toBe(true);
  });

  it("rejects a non-Element source", () => {
    expect(() => new KsToggleEvent("toggle", initOf<Idl.ToggleEventInit>({ source: {} }))).toThrow(
      TypeError,
    );
    expect(
      () => new KsToggleEvent("toggle", initOf<Idl.ToggleEventInit>({ source: "open" })),
    ).toThrow(TypeError);
  });
});

describe("CommandEvent", () => {
  it("defaults to an empty command and a null source", () => {
    const event = new KsCommandEvent("command");
    expect(event.command).toBe("");
    expect(event.source).toBeNull();
  });

  it("reads init members", () => {
    const source = elementStub();
    const event = new KsCommandEvent("command", { command: "--show-modal", source });
    expect(event.command).toBe("--show-modal");
    expect(event.source).toBe(source);
  });

  it("rejects a non-Element source", () => {
    expect(
      () => new KsCommandEvent("command", initOf<Idl.CommandEventInit>({ source: {} })),
    ).toThrow(TypeError);
  });
});

describe("FormDataEvent", () => {
  it("requires two arguments", () => {
    expect(() => Reflect.construct(KsFormDataEvent, ["formdata"])).toThrow(TypeError);
    expect(() => Reflect.construct(KsFormDataEvent, ["formdata"])).toThrow(
      /2 arguments required, but only 1 present\./,
    );
  });

  it("requires the formData member", () => {
    expect(() => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({}))).toThrow(
      TypeError,
    );
    expect(
      () => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({ formData: null })),
    ).toThrow(TypeError);
  });

  it("rejects a value that is not a FormData", () => {
    expect(
      () => new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({ formData: {} })),
    ).toThrow(TypeError);
    expect(
      () =>
        new KsFormDataEvent("formdata", initOf<Idl.FormDataEventInit>({ formData: "formdata" })),
    ).toThrow(TypeError);
  });

  it("stores a real FormData instance", () => {
    const formData = new FormData();
    formData.set("name", "kitesurf");
    const event = new KsFormDataEvent("formdata", { formData });
    expect(event.formData).toBe(formData);
    expect(event.formData.get("name")).toBe("kitesurf");
  });
});

describe("PageSwapEvent", () => {
  it("defaults activation and viewTransition to null", () => {
    const event = new KsPageSwapEvent("pageswap");
    expect(event.activation).toBeNull();
    expect(event.viewTransition).toBeNull();
  });

  it("accepts object members", () => {
    const activation: Idl.NavigationActivation = {};
    const viewTransition = { types: [] };
    const event = new KsPageSwapEvent("pageswap", { activation, viewTransition });
    expect(event.activation).toBe(activation);
    expect(event.viewTransition).toBe(viewTransition);
  });

  it("rejects primitive members", () => {
    expect(
      () => new KsPageSwapEvent("pageswap", initOf<Idl.PageSwapEventInit>({ activation: 1 })),
    ).toThrow(TypeError);
    expect(
      () =>
        new KsPageSwapEvent("pageswap", initOf<Idl.PageSwapEventInit>({ viewTransition: "fade" })),
    ).toThrow(TypeError);
  });
});

describe("PageRevealEvent", () => {
  it("defaults viewTransition to null", () => {
    expect(new KsPageRevealEvent("pagereveal").viewTransition).toBeNull();
  });

  it("accepts an object view transition", () => {
    const viewTransition = { types: [] };
    const event = new KsPageRevealEvent("pagereveal", { viewTransition });
    expect(event.viewTransition).toBe(viewTransition);
  });

  it("rejects a primitive view transition", () => {
    expect(
      () =>
        new KsPageRevealEvent("pagereveal", initOf<Idl.PageRevealEventInit>({ viewTransition: 1 })),
    ).toThrow(TypeError);
  });
});

describe("ProgressEvent", () => {
  it("defaults to zeroed numbers", () => {
    const event = new KsProgressEvent("progress");
    expect(event.lengthComputable).toBe(false);
    expect(event.loaded).toBe(0);
    expect(event.total).toBe(0);
  });

  it("reads init members", () => {
    const event = new KsProgressEvent("progress", {
      lengthComputable: true,
      loaded: 12,
      total: 40,
    });
    expect(event.lengthComputable).toBe(true);
    expect(event.loaded).toBe(12);
    expect(event.total).toBe(40);
  });

  it("rejects non-finite numbers", () => {
    expect(() => new KsProgressEvent("progress", { loaded: Number.NaN })).toThrow(TypeError);
    expect(() => new KsProgressEvent("progress", { total: Number.POSITIVE_INFINITY })).toThrow(
      TypeError,
    );
    expect(() => new KsProgressEvent("progress", { loaded: Number.NEGATIVE_INFINITY })).toThrow(
      TypeError,
    );
  });

  it("normalizes negative zero", () => {
    expect(new KsProgressEvent("progress", { loaded: -0 }).loaded).toBe(0);
  });
});

describe("MouseEvent offsets", () => {
  it("adds own accessors without replacing the existing members", () => {
    for (const name of MOUSE_OFFSETS) {
      const descriptor = Object.getOwnPropertyDescriptor(KsMouseEvent.prototype, name);
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
      expect(typeof descriptor?.get, name).toBe("function");
      expect(descriptor?.set, name).toBeUndefined();
    }
    for (const name of ["clientX", "clientY", "pageX", "pageY"]) {
      const descriptor = Object.getOwnPropertyDescriptor(KsMouseEvent.prototype, name);
      expect(typeof descriptor?.get, name).toBe("function");
      expect(descriptor?.set, name).toBeUndefined();
    }
  });

  it("reports page coordinates before dispatch", () => {
    const event = new KsMouseEvent("click", { clientX: 12, clientY: 34, pageX: 50, pageY: 70 });
    expect(Reflect.get(event, "offsetX")).toBe(50);
    expect(Reflect.get(event, "offsetY")).toBe(70);
    expect(Reflect.get(event, "layerX")).toBe(50);
    expect(Reflect.get(event, "layerY")).toBe(70);
  });

  it("subtracts the target's border box once dispatched", () => {
    const event = new KsMouseEvent("click", { clientX: 120, clientY: 240, pageX: 220, pageY: 440 });
    setEventTarget(event, rectElement(20, 40));
    expect(Reflect.get(event, "offsetX")).toBe(100);
    expect(Reflect.get(event, "offsetY")).toBe(200);
    expect(Reflect.get(event, "layerX")).toBe(220);
    expect(Reflect.get(event, "layerY")).toBe(440);
  });

  it("falls back to the client coordinate when the target has no rect", () => {
    const event = new KsMouseEvent("click", { clientX: 15, clientY: 25, pageX: 115, pageY: 125 });
    setEventTarget(event, elementStub());
    expect(Reflect.get(event, "offsetX")).toBe(15);
    expect(Reflect.get(event, "offsetY")).toBe(25);
    expect(Reflect.get(event, "layerX")).toBe(115);
  });

  it("rejects a foreign receiver", () => {
    for (const name of MOUSE_OFFSETS) {
      const get = getterOf(KsMouseEvent, name);
      expect(() => Reflect.apply(get, {}, []), name).toThrow(TypeError);
      expect(() => Reflect.apply(get, new KsEvent("click"), []), name).toThrow(TypeError);
    }
  });
});

describe("device event permissions", () => {
  it("adds a static requestPermission to both device interfaces", async () => {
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
      const result: unknown = requestPermission.call(ctor);
      expect(result).toBeInstanceOf(Promise);
      await expect(result).resolves.toBe("granted");
    }
  });
});

describe("installation", () => {
  it("reinstalls idempotently", () => {
    const first = installModernEventIdlGaps();
    const second = installModernEventIdlGaps();
    for (const [name, ctor] of Object.entries(first)) {
      expect(Reflect.get(second, name), name).toBe(ctor);
    }
  });

  it("keeps the existing MouseEvent members working", () => {
    const event = new KsMouseEvent("click", { clientX: 5, clientY: 6, button: 2 });
    expect(event.clientX).toBe(5);
    expect(event.clientY).toBe(6);
    expect(event.pageX).toBe(5);
    expect(event.pageY).toBe(6);
    expect(event.button).toBe(2);
    expect(event.getModifierState("Shift")).toBe(false);
    const descriptor = Object.getOwnPropertyDescriptor(KsMouseEvent.prototype, "getModifierState");
    expect(typeof descriptor?.value).toBe("function");
  });

  it("publishes the six constructors on a supplied globals target", () => {
    const target: ModernEventGlobalsTarget = { Event: KsEvent };
    const published: ReadonlyArray<[string, unknown]> = Object.entries(
      installModernEventIdlGaps(target),
    );
    expect(published).toHaveLength(INTERFACE_CASES.length);
    for (const [name, ctor] of published) {
      const descriptor = Object.getOwnPropertyDescriptor(target, name);
      expect(descriptor?.value, name).toBe(ctor);
      expect(descriptor?.writable, name).toBe(true);
      expect(descriptor?.enumerable, name).toBe(false);
      expect(descriptor?.configurable, name).toBe(true);
    }
  });

  it("copies init members at construction", () => {
    const init: Idl.ToggleEventInit = { oldState: "closed", newState: "open" };
    const event = new KsToggleEvent("toggle", init);
    init.oldState = "mutated";
    init.newState = "mutated";
    expect(event.oldState).toBe("closed");
    expect(event.newState).toBe("open");
  });
});

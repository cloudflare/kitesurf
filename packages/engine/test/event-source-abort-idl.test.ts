// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// EventSource, AbortController, AbortSignal and SharedWorker expose the WebIDL shape the IDL
// ledger grades. Reparenting AbortSignal.prototype onto the shim EventTarget must keep workerd's
// own abort delivery, so these tests abort real controllers after the patch.
// The page-script modules load through vi.importActual: engine's tsconfig must not check them.

import { beforeAll, describe, expect, it, vi } from "vitest";

let KsEventTarget: any;
let KsEvent: any;
let installEventSource: () => void;
let installLazyAbortController: (target: object) => void;
let patchAbortSignalInterface: (target: object, eventTarget: any) => void;
let installSharedWorkerInterface: (target: object, eventTarget: any) => void;

beforeAll(async () => {
  // The shared state module is the object the installers read their globals from.
  await vi.importActual("../../page-script/src/state.ts");
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const abortIdl = (await vi.importActual("../../page-script/src/abort-idl.ts")) as any;
  const eventSource = (await vi.importActual("../../page-script/src/event-source.ts")) as any;
  KsEventTarget = shimNodes.KsEventTarget;
  KsEvent = shimEvents.KsEvent;
  // installGlobals swaps in the shim's EventTarget before page JS runs; the harness does the same.
  Object.defineProperty(globalThis, "EventTarget", {
    value: KsEventTarget,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  installLazyAbortController = abortIdl.installLazyAbortController;
  patchAbortSignalInterface = abortIdl.patchAbortSignalInterface;
  installSharedWorkerInterface = abortIdl.installSharedWorkerInterface;
  installEventSource = eventSource.installEventSource;
  // globals.ts installs the shim EventTarget, then these patches, then EventSource.
  installLazyAbortController(globalThis);
  patchAbortSignalInterface(globalThis, KsEventTarget);
  installSharedWorkerInterface(globalThis, KsEventTarget);
  installEventSource();
});

function pageGlobal(name: string): any {
  return Reflect.get(globalThis, name);
}

function descriptorOf(holder: object, key: PropertyKey): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(holder, key);
  if (descriptor === undefined) throw new Error(`missing ${String(key)}`);
  return descriptor;
}

function methodOf(holder: object, key: PropertyKey): Function {
  const value = descriptorOf(holder, key).value;
  if (typeof value !== "function") throw new Error(`${String(key)} is not a method`);
  return value;
}

function accessorOf(holder: object, key: PropertyKey, kind: "get" | "set"): Function {
  const descriptor = descriptorOf(holder, key);
  const accessor = kind === "get" ? descriptor.get : descriptor.set;
  if (typeof accessor !== "function") throw new Error(`${String(key)} has no ${kind} accessor`);
  return accessor;
}

describe("EventSource WebIDL", () => {
  it("defines frozen constants on the interface object and its prototype", () => {
    const EventSourceCtor = pageGlobal("EventSource");
    const constants: Array<[string, number]> = [
      ["CONNECTING", 0],
      ["OPEN", 1],
      ["CLOSED", 2],
    ];
    for (const holder of [EventSourceCtor, EventSourceCtor.prototype]) {
      for (const [name, value] of constants) {
        expect(descriptorOf(holder, name)).toEqual({
          value,
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
    }
  });

  it("has the interface metadata", () => {
    const EventSourceCtor = pageGlobal("EventSource");
    expect(EventSourceCtor.name).toBe("EventSource");
    expect(EventSourceCtor.length).toBe(1);
    expect(Object.prototype.toString.call(EventSourceCtor.prototype)).toBe("[object EventSource]");
    expect(Object.getPrototypeOf(EventSourceCtor)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(EventSourceCtor.prototype)).toBe(KsEventTarget.prototype);
  });

  it("keeps the IDL attributes enumerable prototype members", () => {
    const proto = pageGlobal("EventSource").prototype;
    for (const name of [
      "url",
      "withCredentials",
      "readyState",
      "onopen",
      "onmessage",
      "onerror",
      "close",
    ]) {
      expect(descriptorOf(proto, name).enumerable).toBe(true);
    }
  });

  it("requires a URL and rejects writes to its constants", () => {
    const EventSourceCtor = pageGlobal("EventSource");
    expect(() => new EventSourceCtor()).toThrow(TypeError);
    expect(() => {
      EventSourceCtor.OPEN = 99;
    }).toThrow(TypeError);
    expect(EventSourceCtor.OPEN).toBe(1);
    expect(() => {
      delete EventSourceCtor.OPEN;
    }).toThrow(TypeError);
    expect(EventSourceCtor.OPEN).toBe(1);
  });
});

describe("AbortController WebIDL", () => {
  it("has the interface metadata", () => {
    const Controller = pageGlobal("AbortController");
    expect(Controller.name).toBe("AbortController");
    expect(Controller.length).toBe(0);
    expect(Object.prototype.toString.call(Controller.prototype)).toBe("[object AbortController]");
    expect(Object.getPrototypeOf(Controller)).toBe(Function.prototype);
    expect(Object.getPrototypeOf(Controller.prototype)).toBe(Object.prototype);
  });

  it("exposes signal and abort as enumerable own members", () => {
    const proto = pageGlobal("AbortController").prototype;
    const signal = descriptorOf(proto, "signal");
    expect(signal).toMatchObject({ enumerable: true, configurable: true, set: undefined });
    expect(typeof signal.get).toBe("function");
    const abort = descriptorOf(proto, "abort");
    expect(abort).toMatchObject({ enumerable: true, writable: true, configurable: true });
    expect(methodOf(proto, "abort").length).toBe(0);
  });

  it("rejects a foreign receiver", () => {
    const proto = pageGlobal("AbortController").prototype;
    const signalGetter = accessorOf(proto, "signal", "get");
    const abort = methodOf(proto, "abort");
    for (const receiver of [proto, {}]) {
      expect(() => Reflect.apply(signalGetter, receiver, [])).toThrow(TypeError);
      expect(() => Reflect.apply(abort, receiver, [])).toThrow(TypeError);
    }
  });

  it("aborts with AbortError by default", () => {
    const controller = new AbortController();
    controller.abort();
    expect(controller.signal.aborted).toBe(true);
    expect(controller.signal.reason.name).toBe("AbortError");
  });

  it("preserves falsy reasons", () => {
    const nullReason = new AbortController();
    nullReason.abort(null);
    expect(nullReason.signal.reason).toBeNull();
    const custom = new AbortController();
    custom.abort("custom");
    expect(custom.signal.reason).toBe("custom");
  });

  it("installs once", () => {
    const installed = pageGlobal("AbortController");
    installLazyAbortController(globalThis);
    expect(pageGlobal("AbortController")).toBe(installed);
    expect(new AbortController().signal.aborted).toBe(false);
  });
});

describe("AbortSignal WebIDL", () => {
  it("inherits from the realm EventTarget", () => {
    const Signal = pageGlobal("AbortSignal");
    expect(Object.getPrototypeOf(Signal)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(Signal.prototype)).toBe(KsEventTarget.prototype);
    // The bridged methods stay on the shared EventTarget prototype, never on AbortSignal.
    expect(Object.prototype.hasOwnProperty.call(Signal.prototype, "addEventListener")).toBe(false);
    expect(Object.prototype.hasOwnProperty.call(Signal.prototype, "dispatchEvent")).toBe(false);
  });

  it("grades the static operations", () => {
    const Signal = pageGlobal("AbortSignal");
    expect(descriptorOf(Signal, "any")).toMatchObject({
      enumerable: true,
      writable: true,
      configurable: true,
    });
    expect(Signal.any.length).toBe(1);
    expect(Signal.timeout.length).toBe(1);
    expect(descriptorOf(Signal, "timeout").enumerable).toBe(true);
    expect(Signal.abort.length).toBe(0);
    expect(descriptorOf(Signal, "abort").enumerable).toBe(true);
  });

  it("rejects AbortSignal.any with no arguments", () => {
    expect(() => pageGlobal("AbortSignal").any()).toThrow(TypeError);
  });

  it("delivers abort to a listener after the reparent", () => {
    const controller = new AbortController();
    expect(controller.signal instanceof KsEventTarget).toBe(true);
    expect(controller.signal instanceof pageGlobal("AbortSignal")).toBe(true);
    let fired = 0;
    controller.signal.addEventListener("abort", () => {
      fired += 1;
    });
    controller.abort();
    expect(fired).toBe(1);
  });

  it("delivers an AbortSignal.any abort", () => {
    const controller = new AbortController();
    const combined = pageGlobal("AbortSignal").any([controller.signal]);
    let fired = 0;
    combined.addEventListener("abort", () => {
      fired += 1;
    });
    controller.abort();
    expect([fired, combined.aborted]).toEqual([1, true]);
  });

  it("delivers an AbortSignal.timeout abort", async () => {
    const signal = pageGlobal("AbortSignal").timeout(5);
    expect(signal instanceof KsEventTarget).toBe(true);
    await new Promise<void>((resolve) => {
      signal.addEventListener("abort", () => resolve());
    });
    expect(signal.aborted).toBe(true);
  });

  it("keeps shim targets dispatching shim events", () => {
    const target = new KsEventTarget();
    let seen = 0;
    target.addEventListener("ping", () => {
      seen += 1;
    });
    target.dispatchEvent(new KsEvent("ping"));
    expect(seen).toBe(1);
  });
});

describe("SharedWorker WebIDL", () => {
  it("has the interface metadata", () => {
    const SharedWorkerCtor = pageGlobal("SharedWorker");
    expect(SharedWorkerCtor.name).toBe("SharedWorker");
    expect(SharedWorkerCtor.length).toBe(1);
    expect(Object.getPrototypeOf(SharedWorkerCtor)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(SharedWorkerCtor.prototype)).toBe(KsEventTarget.prototype);
    expect(Object.prototype.toString.call(SharedWorkerCtor.prototype)).toBe(
      "[object SharedWorker]",
    );
  });

  it("exposes port and onerror as enumerable own accessors", () => {
    const proto = pageGlobal("SharedWorker").prototype;
    const port = descriptorOf(proto, "port");
    expect(port).toMatchObject({ enumerable: true, configurable: true, set: undefined });
    expect(typeof port.get).toBe("function");
    const onerror = descriptorOf(proto, "onerror");
    expect(onerror).toMatchObject({ enumerable: true, configurable: true });
    expect(typeof onerror.get).toBe("function");
    expect(typeof onerror.set).toBe("function");
  });

  it("rejects a foreign receiver", () => {
    const proto = pageGlobal("SharedWorker").prototype;
    const port = accessorOf(proto, "port", "get");
    const onerror = accessorOf(proto, "onerror", "get");
    const setOnerror = accessorOf(proto, "onerror", "set");
    for (const receiver of [proto, {}]) {
      expect(() => Reflect.apply(port, receiver, [])).toThrow(TypeError);
      expect(() => Reflect.apply(onerror, receiver, [])).toThrow(TypeError);
      expect(() => Reflect.apply(setOnerror, receiver, [null])).toThrow(TypeError);
    }
  });

  it("throws a SecurityError when constructed", () => {
    const SharedWorkerCtor = pageGlobal("SharedWorker");
    expect(() => new SharedWorkerCtor()).toThrow(TypeError);
    let thrown: any = null;
    try {
      new SharedWorkerCtor("/worker.js");
    } catch (error) {
      thrown = error;
    }
    expect(thrown?.name).toBe("SecurityError");
    expect(thrown instanceof pageGlobal("DOMException")).toBe(true);
  });
});

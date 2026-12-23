// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DOCUMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import type * as Idl from "../src/idl/types.generated.js";
import { resetRegistries } from "../src/registries.js";
import {
  addListener,
  dispatchOnKey,
  reportException,
  setActivationResolver,
  setRealmActiveChecker,
  tagCallbackRealm,
  tagTargetRealm,
  type ActivationHooks,
  type ActivationResolver,
} from "../src/events/dispatch.js";
import {
  KsEvent,
  KsFocusEvent,
  KsPointerEvent,
  KsWheelEvent,
  setEventTimeStamp,
  syncPointerSubEventTargets,
} from "../src/events/event.js";

const DOC_ID = 0;
const HOST_ID = 1;
const ROOT_ID = 2;
const CHILD_ID = 3;

// A node the dispatch path can retarget through: identity, parent link, and shadow attachment.
interface StubNode extends Idl.EventTarget {
  readonly _id: number;
  readonly nodeType: number;
  readonly localName: string;
  readonly namespaceURI: string | null;
}

interface FakeNodeSpec {
  readonly nodeType: number;
  readonly localName: string;
  readonly parent: number;
  readonly shadowHost?: number;
}

const holder = vi.hoisted(() => ({
  dom: null as object | null,
  nodes: new Map<number, object>(),
  documentId: -1,
}));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    get DOCUMENT_ID() {
      return holder.documentId;
    },
    nodeFor: (nodeId: number) => holder.nodes.get(nodeId) ?? null,
    elementFor: (nodeId: number) => holder.nodes.get(nodeId) ?? null,
  };
});

// The stub nodes stand in for the wrapper cache a live document would fill.
vi.mock("../src/registries.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/registries.js")>();
  return {
    ...actual,
    liveWrapper: (nodeId: number) => holder.nodes.get(nodeId),
  };
});

class FakeDom {
  readonly specs = new Map<number, FakeNodeSpec>();

  assignedSlotOf(): number {
    return -1;
  }
  parentId(nodeId: number): number {
    return this.specs.get(nodeId)?.parent ?? -1;
  }
  shadowHostId(nodeId: number): number {
    return this.specs.get(nodeId)?.shadowHost ?? -1;
  }
  containingShadowRootId(nodeId: number): number {
    let cur = nodeId;
    for (let hops = 0; hops < 1024; hops++) {
      const parent = this.parentId(cur);
      if (parent < 0) return -1;
      if (this.shadowHostId(parent) >= 0) return parent;
      cur = parent;
    }
    return -1;
  }
}

function stubNode(spec: FakeNodeSpec, id: number): StubNode {
  return {
    _id: id,
    nodeType: spec.nodeType,
    localName: spec.localName,
    namespaceURI: spec.nodeType === ELEMENT_NODE ? "http://www.w3.org/1999/xhtml" : null,
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() {
      return true;
    },
  };
}

const fakeDom = new FakeDom();

function buildTree(): void {
  fakeDom.specs.clear();
  holder.nodes.clear();
  const specs: Array<[number, FakeNodeSpec]> = [
    [DOC_ID, { nodeType: DOCUMENT_NODE, localName: "", parent: -1 }],
    [HOST_ID, { nodeType: ELEMENT_NODE, localName: "div", parent: DOC_ID }],
    [ROOT_ID, { nodeType: 11, localName: "", parent: HOST_ID, shadowHost: HOST_ID }],
    [CHILD_ID, { nodeType: ELEMENT_NODE, localName: "span", parent: ROOT_ID }],
  ];
  for (const [id, spec] of specs) {
    fakeDom.specs.set(id, spec);
    holder.nodes.set(id, stubNode(spec, id));
  }
}

function nodeOf(id: number): StubNode {
  const node = holder.nodes.get(id);
  if (!node) throw new Error(`no stub node ${id}`);
  return node as StubNode;
}

function recorder(): { readonly calls: unknown[][]; readonly fn: (...args: unknown[]) => void } {
  const calls: unknown[][] = [];
  return {
    calls,
    fn(...args: unknown[]) {
      calls.push(args);
    },
  };
}

function frameRealm(): {
  readonly realm: Record<string, unknown>;
  readonly onerror: ReturnType<typeof recorder>;
  readonly FrameTypeError: new (message?: string) => TypeError;
} {
  const onerror = recorder();
  const FrameTypeError = class extends TypeError {};
  const realm: Record<string, unknown> = { TypeError: FrameTypeError, onerror: onerror.fn };
  return { realm, onerror, FrameTypeError };
}

beforeEach(() => {
  resetRegistries();
  buildTree();
  holder.dom = fakeDom;
  holder.documentId = DOC_ID;
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.stubGlobal("onerror", undefined);
});

afterEach(() => {
  setActivationResolver(null);
  setRealmActiveChecker(null);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("object EventListener invocation", () => {
  it("throws and reports a TypeError for a plain object without handleEvent", () => {
    const main = recorder();
    vi.stubGlobal("onerror", main.fn);
    const target = {};
    addListener(target, "no-handle-event", {}, false);

    dispatchOnKey(target, new KsEvent("no-handle-event"));

    expect(main.calls).toHaveLength(1);
    const thrown = main.calls[0][4];
    expect(thrown).toBeInstanceOf(TypeError);
    expect((thrown as TypeError).message).toBe(
      "Failed to invoke EventListener: handleEvent is not a function",
    );
  });

  it("throws the tagged realm's TypeError when handleEvent is missing", () => {
    const frame = frameRealm();
    const listener = {};
    tagCallbackRealm(listener, frame.realm);
    const target = {};
    addListener(target, "frame-no-handle-event", listener, false);

    dispatchOnKey(target, new KsEvent("frame-no-handle-event"));

    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBeInstanceOf(frame.FrameTypeError);
  });

  it("throws the tagged realm's TypeError when handleEvent is not callable", () => {
    const frame = frameRealm();
    const listener = { handleEvent: {} };
    tagCallbackRealm(listener, frame.realm);
    const target = {};
    addListener(target, "frame-handle-event-object", listener, false);

    dispatchOnKey(target, new KsEvent("frame-handle-event-object"));

    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBeInstanceOf(frame.FrameTypeError);
  });

  it("throws the tagged realm's TypeError for a revoked Proxy handleEvent", () => {
    const frame = frameRealm();
    const revoked = Proxy.revocable(() => {}, {});
    revoked.revoke();
    const listener = { handleEvent: revoked.proxy };
    tagCallbackRealm(listener, frame.realm);
    const target = {};
    addListener(target, "frame-revoked-handle-event", listener, false);

    dispatchOnKey(target, new KsEvent("frame-revoked-handle-event"));

    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBeInstanceOf(frame.FrameTypeError);
  });

  it("throws the tagged realm's TypeError for a revoked callable Proxy listener", () => {
    const frame = frameRealm();
    const revoked = Proxy.revocable(() => {}, {});
    revoked.revoke();
    tagCallbackRealm(revoked.proxy, frame.realm);
    const target = {};
    addListener(target, "frame-revoked-callable", revoked.proxy, false);

    dispatchOnKey(target, new KsEvent("frame-revoked-callable"));

    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBeInstanceOf(frame.FrameTypeError);
  });

  it("throws the tagged realm's TypeError for a revoked non-callable Proxy listener", () => {
    const frame = frameRealm();
    const revoked = Proxy.revocable({}, {});
    revoked.revoke();
    tagCallbackRealm(revoked.proxy, frame.realm);
    const target = {};
    addListener(target, "frame-revoked-object", revoked.proxy, false);

    dispatchOnKey(target, new KsEvent("frame-revoked-object"));

    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBeInstanceOf(frame.FrameTypeError);
  });

  it("invokes a valid object listener with itself as this and the event as argument", () => {
    const seen: Array<{ thisArg: unknown; event: unknown }> = [];
    const listener = {
      handleEvent(event: unknown) {
        seen.push({ thisArg: this, event });
      },
    };
    const target = {};
    addListener(target, "object-handle-event", listener, false);
    const event = new KsEvent("object-handle-event");

    dispatchOnKey(target, event);

    expect(seen).toHaveLength(1);
    expect(seen[0].thisArg).toBe(listener);
    expect(seen[0].event).toBe(event);
  });

  it("reports a same-realm throw to the main window without converting it", () => {
    const main = recorder();
    vi.stubGlobal("onerror", main.fn);
    const thrown = new Error("boom");
    const target = {};
    addListener(
      target,
      "same-realm-throw",
      () => {
        throw thrown;
      },
      false,
    );

    dispatchOnKey(target, new KsEvent("same-realm-throw"));

    expect(main.calls).toHaveLength(1);
    expect(main.calls[0][4]).toBe(thrown);
  });
});

describe("per-global error reporting", () => {
  it("reports a handler's throw to the handler's own realm", () => {
    const frame = frameRealm();
    const thrown = new ReferenceError("nope");
    let outerCalled = false;
    const winA = {
      onerror() {
        outerCalled = true;
        throw thrown;
      },
    };
    tagCallbackRealm(winA.onerror, frame.realm);

    reportException(new Error("outer"), winA);

    expect(outerCalled).toBe(true);
    expect(frame.onerror.calls).toHaveLength(1);
    expect(frame.onerror.calls[0][4]).toBe(thrown);
    expect(frame.realm.event).toBeUndefined();
  });

  it("dispatches the error event to a cross-realm error listener", () => {
    const thrown = new Error("boom");
    const seen: unknown[] = [];
    const win = {
      dispatchEvent() {
        return true;
      },
    };
    addListener(win, "error", (event: unknown) => seen.push(event), false);

    reportException(thrown, win);

    expect(seen).toHaveLength(1);
    const event = seen[0] as KsEvent & { error?: unknown };
    expect(event.type).toBe("error");
    expect(event.error).toBe(thrown);
  });

  it("suppresses a report that re-enters the same global", () => {
    const calls: unknown[][] = [];
    const win = {
      onerror(...args: unknown[]) {
        calls.push(args);
        reportException(new Error("inner"), win);
        return true;
      },
    };

    reportException(new Error("outer"), win);

    expect(calls).toHaveLength(1);
  });
});

describe("relatedTarget early return", () => {
  it("skips dispatch and clears the event when relatedTarget retargets to the target", () => {
    const listener = recorder();
    addListener(HOST_ID, "heya-early-return", listener.fn, false);
    const event = new KsFocusEvent("heya-early-return", {
      relatedTarget: nodeOf(CHILD_ID),
      cancelable: true,
    });
    event.preventDefault();

    const result = dispatchOnKey(HOST_ID, event);

    expect(listener.calls).toHaveLength(0);
    expect(result).toBe(false);
    expect(event.target).toBeNull();
    expect(event.relatedTarget).toBeNull();
    expect(() => event.initEvent("reinitialized")).not.toThrow();
    expect(event.type).toBe("reinitialized");
  });

  it("dispatches when relatedTarget is the target itself", () => {
    const listener = recorder();
    addListener(HOST_ID, "heya-self-related", listener.fn, false);
    const event = new KsFocusEvent("heya-self-related", {
      relatedTarget: nodeOf(HOST_ID),
      cancelable: true,
    });

    const result = dispatchOnKey(HOST_ID, event);

    expect(listener.calls).toHaveLength(1);
    expect(result).toBe(true);
    expect(event.target).toBe(nodeOf(HOST_ID));
  });
});

describe("non-fully-active realms", () => {
  const detached = { frameElement: { isConnected: false } };

  it("skips a listener whose realm is detached", () => {
    const listener = recorder();
    tagCallbackRealm(listener.fn, detached);
    const target = {};
    addListener(target, "detached-listener", listener.fn, false);

    dispatchOnKey(target, new KsEvent("detached-listener"));

    expect(listener.calls).toHaveLength(0);
  });

  it("skips every listener when the target's realm is detached", () => {
    const listener = recorder();
    const target = { dispatchEvent: () => true };
    tagTargetRealm(target, detached);
    addListener(target, "detached-target", listener.fn, false);

    dispatchOnKey(target, new KsEvent("detached-target"));

    expect(listener.calls).toHaveLength(0);
  });

  it("runs a listener whose realm and target realm are both connected", () => {
    const fakeWin = {};
    const connected = { frameElement: { isConnected: true }, document: { defaultView: fakeWin } };
    const listener = recorder();
    tagCallbackRealm(listener.fn, connected);
    const target = { dispatchEvent: () => true };
    tagTargetRealm(target, connected);
    addListener(target, "connected-realms", listener.fn, false);

    dispatchOnKey(target, new KsEvent("connected-realms"));

    expect(listener.calls).toHaveLength(1);
  });

  it("lets a realm active checker override the default", () => {
    const listener = recorder();
    const fakeWin = {};
    const target = { dispatchEvent: () => true };
    const checked: object[] = [];
    setRealmActiveChecker((win) => {
      checked.push(win);
      return false;
    });
    tagCallbackRealm(listener.fn, fakeWin);
    tagTargetRealm(target, fakeWin);
    addListener(target, "checker-suppressed", listener.fn, false);

    dispatchOnKey(target, new KsEvent("checker-suppressed"));

    expect(checked).toEqual([fakeWin]);
    expect(listener.calls).toHaveLength(0);
  });
});

describe("single activation target", () => {
  function clickEvent(): KsPointerEvent {
    return new KsPointerEvent("click", { bubbles: true, cancelable: true, composed: true });
  }

  it("runs only the innermost target's activation hooks", () => {
    const order: string[] = [];
    const inner: ActivationHooks = {
      legacyPreActivation: () => order.push("inner-pre"),
      activationBehavior: () => order.push("inner-behavior"),
    };
    const outer: ActivationHooks = {
      legacyPreActivation: () => order.push("outer-pre"),
      activationBehavior: () => order.push("outer-behavior"),
    };
    const resolver: ActivationResolver = (target) => {
      if (target === nodeOf(CHILD_ID)) return inner;
      if (target === nodeOf(HOST_ID)) return outer;
      return null;
    };
    setActivationResolver(resolver);

    dispatchOnKey(CHILD_ID, clickEvent());

    expect(order).toEqual(["inner-pre", "inner-behavior"]);
  });

  it("runs the canceled behavior instead when a listener prevents the click", () => {
    const order: string[] = [];
    const hooks: ActivationHooks = {
      activationBehavior: () => order.push("behavior"),
      legacyCanceledActivation: () => order.push("canceled"),
    };
    setActivationResolver((target) => (target === nodeOf(CHILD_ID) ? hooks : null));
    addListener(CHILD_ID, "click", (event: Idl.Event) => event.preventDefault(), false);

    dispatchOnKey(CHILD_ID, clickEvent());

    expect(order).toEqual(["canceled"]);
  });

  it("clears the path and currentTarget before activation behavior", () => {
    let pathLength = -1;
    let currentTarget: unknown = "unset";
    setActivationResolver(() => ({
      activationBehavior(event) {
        pathLength = event.composedPath().length;
        currentTarget = event.currentTarget;
      },
    }));

    dispatchOnKey(CHILD_ID, clickEvent());

    expect(pathLength).toBe(0);
    expect(currentTarget).toBeNull();
  });

  it("does not query the resolver when none is registered", () => {
    const listener = recorder();
    addListener(HOST_ID, "click", listener.fn, false);

    dispatchOnKey(HOST_ID, clickEvent());

    expect(listener.calls).toHaveLength(1);
  });
});

describe("pointer sub-events and timeStamp", () => {
  it("retargets coalesced and predicted events with their parent", () => {
    const coalesced = [new KsPointerEvent("pointermove"), new KsPointerEvent("pointermove")];
    const predicted = [new KsPointerEvent("pointermove")];
    const parent = new KsPointerEvent("pointermove", {
      bubbles: true,
      composed: true,
      coalescedEvents: coalesced,
      predictedEvents: predicted,
    });
    const seen: unknown[] = [];
    addListener(
      HOST_ID,
      "pointermove",
      (event: KsEvent) => {
        const pointer = event as KsPointerEvent;
        seen.push(pointer.getCoalescedEvents()[0].target);
        seen.push(pointer.getPredictedEvents()[0].target);
      },
      true,
    );

    dispatchOnKey(CHILD_ID, parent);

    expect(seen).toEqual([nodeOf(HOST_ID), nodeOf(HOST_ID)]);
    for (const subEvent of [...coalesced, ...predicted]) {
      expect(subEvent.target).toBe(nodeOf(HOST_ID));
    }
  });

  it("leaves events without pointer sub-events untouched", () => {
    const event = new KsEvent("plain");
    expect(() => syncPointerSubEventTargets(event, null)).not.toThrow();
  });

  it("retargets a WheelEvent's relatedTarget across a shadow boundary", () => {
    const seen: unknown[] = [];
    addListener(
      DOC_ID,
      "wheel",
      (event: KsEvent) => seen.push(Reflect.get(event, "relatedTarget")),
      false,
    );
    const event = new KsWheelEvent("wheel", {
      bubbles: true,
      cancelable: true,
      relatedTarget: nodeOf(CHILD_ID),
    });

    dispatchOnKey(DOC_ID, event);

    expect(seen).toEqual([nodeOf(HOST_ID)]);
    expect(event.relatedTarget).toBe(nodeOf(HOST_ID));
  });

  it("stamps a realm-relative timeStamp that the prototype getter reads", () => {
    const event = new KsEvent("time-stamped");
    setEventTimeStamp(event, 42.5);
    const getter = Object.getOwnPropertyDescriptor(KsEvent.prototype, "timeStamp")?.get;
    expect(getter).toBeTypeOf("function");
    expect(getter?.call(event)).toBe(42.5);
  });
});

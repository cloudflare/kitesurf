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
  tagCallbackRealm,
} from "../src/events/dispatch.js";
import { KsEvent, KsFocusEvent, KsPointerEvent, KsWheelEvent } from "../src/events/event.js";

const DOC_ID = 0;
const HOST_ID = 1;
const ROOT_ID = 2;
const CHILD_ID = 3;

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

  it("throws the tagged realm's TypeError for every failing listener shape", () => {
    const revokedCallable = Proxy.revocable(() => {}, {});
    revokedCallable.revoke();
    const revokedObject = Proxy.revocable({}, {});
    revokedObject.revoke();
    const revokedHandle = Proxy.revocable(() => {}, {});
    revokedHandle.revoke();
    const listeners: Array<[string, object]> = [
      ["missing handleEvent", {}],
      ["non-callable handleEvent", { handleEvent: {} }],
      ["revoked handleEvent", { handleEvent: revokedHandle.proxy }],
      ["revoked callable listener", revokedCallable.proxy],
      ["revoked object listener", revokedObject.proxy],
    ];
    for (const [name, listener] of listeners) {
      const frame = frameRealm();
      tagCallbackRealm(listener, frame.realm);
      const target = {};
      addListener(target, "frame-listener-error", listener, false);
      dispatchOnKey(target, new KsEvent("frame-listener-error"));
      expect(frame.onerror.calls, name).toHaveLength(1);
      expect(frame.onerror.calls[0][4], name).toBeInstanceOf(frame.FrameTypeError);
    }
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
});

describe("event type conversion", () => {
  it("converts a non-string listener type and rejects a symbol", () => {
    const listener = recorder();
    addListener(HOST_ID, 1, listener.fn, false);
    dispatchOnKey(HOST_ID, new KsEvent("1"));
    expect(listener.calls).toHaveLength(1);
    expect(() => addListener(HOST_ID, Symbol("x"), listener.fn, false)).toThrow(TypeError);
  });

  it("rejects a symbol event type", () => {
    expect(() => Reflect.construct(KsEvent, [Symbol("x")])).toThrow(TypeError);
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

describe("non-fully-active callback realms", () => {
  const detached = { frameElement: { isConnected: false } };

  it("skips a listener whose realm is detached and runs a connected one", () => {
    const detachedListener = recorder();
    tagCallbackRealm(detachedListener.fn, detached);
    const target = {};
    addListener(target, "detached-listener", detachedListener.fn, false);
    dispatchOnKey(target, new KsEvent("detached-listener"));
    expect(detachedListener.calls).toHaveLength(0);

    const connected = { frameElement: { isConnected: true }, document: { defaultView: {} } };
    const connectedListener = recorder();
    tagCallbackRealm(connectedListener.fn, connected);
    const connectedTarget = {};
    addListener(connectedTarget, "connected-realm", connectedListener.fn, false);
    dispatchOnKey(connectedTarget, new KsEvent("connected-realm"));
    expect(connectedListener.calls).toHaveLength(1);
  });
});

describe("pointer sub-events and relatedTarget retargeting", () => {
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
});

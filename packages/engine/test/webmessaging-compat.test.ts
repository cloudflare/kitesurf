// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebMessaging and structuredClone compatibility coverage. The page-script and dom-shim modules
// load through vi.importActual: engine's tsconfig must not type-check them.

import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

interface BlobMimeAccess {
  get(blob: object): string | undefined;
  set(blob: object, mimeType: string): void;
}

interface CompatEnv {
  global: Record<PropertyKey, unknown>;
  window?: Record<PropertyKey, unknown> | null;
  getOrigin?: () => string;
  queueTask?: (task: () => void) => void;
  blobMime?: BlobMimeAccess;
}

interface CompatModule {
  installWebMessagingCompat(env: CompatEnv): void;
}

interface PointLike {
  x: number;
  y: number;
  z: number;
  w: number;
}

interface RectLike {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface QuadLike {
  p1: PointLike;
  p2: PointLike;
  p3: PointLike;
  p4: PointLike;
}

interface MatrixLike {
  is2D: boolean;
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
  m11: number;
  m12: number;
  m13: number;
  m14: number;
  m21: number;
  m22: number;
  m23: number;
  m24: number;
  m31: number;
  m32: number;
  m33: number;
  m34: number;
  m41: number;
  m42: number;
  m43: number;
  m44: number;
}

interface PointCtor extends Function {
  new (x?: number, y?: number, z?: number, w?: number): PointLike;
  readonly prototype: PointLike;
}

interface RectCtor extends Function {
  new (x?: number, y?: number, width?: number, height?: number): RectLike;
  readonly prototype: RectLike;
}

interface QuadCtor extends Function {
  new (p1?: unknown, p2?: unknown, p3?: unknown, p4?: unknown): QuadLike;
  readonly prototype: QuadLike;
}

interface MatrixCtor extends Function {
  new (init?: unknown): MatrixLike;
  readonly prototype: MatrixLike;
}

interface GeometryModule {
  DOMPoint: PointCtor;
  DOMPointReadOnly: PointCtor;
  DOMQuad: QuadCtor;
  DOMMatrix: MatrixCtor;
  DOMMatrixReadOnly: MatrixCtor;
  finalizeGeometryInterfaces(): void;
}

interface RectModule {
  DOMRect: RectCtor;
  DOMRectReadOnly: RectCtor;
}

interface WebIdlModule {
  finalizeInterface(ctor: unknown, meta: unknown): void;
  idlInterfaceMeta(name: string, extra?: Record<string, unknown>): unknown;
}

interface EventModule {
  KsMessageEvent: MessageEventCtor;
}

interface MessageEventCtor extends Function {
  new (type?: string, init?: Record<string, unknown>): Record<string, unknown>;
  readonly prototype: Record<string, unknown>;
  readonly length: number;
  readonly name: string;
}

interface PortLike {
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
  onclose: ((event: Event) => void) | null;
  postMessage(message?: unknown, transferOrOptions?: unknown): void;
  start(): void;
  close(): void;
}

interface PortCtor extends Function {
  new (...args: unknown[]): PortLike;
  readonly prototype: PortLike;
}

interface ChannelLike {
  readonly port1: PortLike;
  readonly port2: PortLike;
}

interface ChannelCtor extends Function {
  new (): ChannelLike;
}

interface MessageChannelModule {
  installMessageChannel(
    scope: Record<PropertyKey, unknown>,
    pageMessageEventCtor: () => unknown,
    queueTask?: (task: () => void) => void,
    canDispatch?: () => boolean,
    isBridged?: (value: unknown) => boolean,
    eventTargetCtor?: typeof EventTarget,
  ): void;
}

interface DOMExceptionCtor extends Function {
  new (message?: string, name?: string): Error;
  readonly prototype: Error;
}

interface TrustModule {
  __ks_setEventTrusted(event: object, trusted: boolean): void;
}

interface StateModule {
  state: {
    dispatchTrustedEvent: (
      target: { dispatchEvent(event: unknown): boolean },
      event: unknown,
    ) => boolean;
  };
}

interface RealmHandle {
  readonly realm: Record<PropertyKey, unknown>;
  readonly win: Record<PropertyKey, unknown>;
  readonly delivered: unknown[];
  readonly blobMime: WeakMap<object, string>;
  readonly MessagePort: PortCtor;
  readonly MessageChannel: ChannelCtor;
  readonly DOMException: DOMExceptionCtor;
  readonly sc: (value: unknown, options?: unknown) => unknown;
}

let compat: CompatModule;
let geometry: GeometryModule;
let rects: RectModule;
let events: EventModule;
let messageChannel: MessageChannelModule;
let trust: TrustModule;
let stateModule: StateModule;
let handle: RealmHandle;
let originalDispatch: StateModule["state"]["dispatchTrustedEvent"];

function createPageDOMException(): DOMExceptionCtor {
  const brand = new WeakMap<object, { message: string; name: string }>();
  class PageDOMException extends Error {
    constructor(message: unknown = "", name: unknown = "Error") {
      super(String(message));
      Reflect.deleteProperty(this, "message");
      brand.set(this, { message: String(message), name: String(name) });
    }
    override get message(): string {
      return brand.get(this)?.message ?? "";
    }
    override get name(): string {
      return brand.get(this)?.name ?? "Error";
    }
    get code(): number {
      return this.name === "NotFoundError" ? 8 : 0;
    }
    get [Symbol.toStringTag](): string {
      return "DOMException";
    }
  }
  return PageDOMException;
}

function createRealm(): RealmHandle {
  const blobMime = new WeakMap<object, string>();
  const delivered: unknown[] = [];
  const realm: Record<PropertyKey, unknown> = {
    EventTarget,
    Event,
    DOMException: createPageDOMException(),
    ArrayBuffer,
    Blob,
    File,
    URL,
    WeakRef,
    FinalizationRegistry,
    MessageEvent: events.KsMessageEvent,
    structuredClone: (value: unknown, options?: unknown) =>
      Reflect.apply(structuredClone, undefined, [value, options]),
    setTimeout: (task: () => void, delay?: number) => setTimeout(task, delay),
    DOMPoint: geometry.DOMPoint,
    DOMPointReadOnly: geometry.DOMPointReadOnly,
    DOMQuad: geometry.DOMQuad,
    DOMMatrix: geometry.DOMMatrix,
    DOMMatrixReadOnly: geometry.DOMMatrixReadOnly,
    DOMRect: rects.DOMRect,
    DOMRectReadOnly: rects.DOMRectReadOnly,
  };
  messageChannel.installMessageChannel(
    realm,
    () => events.KsMessageEvent,
    undefined,
    undefined,
    undefined,
    EventTarget,
  );
  const win: Record<PropertyKey, unknown> = {
    postMessage: () => {},
    dispatchEvent: (event: unknown): boolean => {
      delivered.push(event);
      return true;
    },
  };
  realm.window = win;
  return {
    realm,
    win,
    delivered,
    blobMime,
    MessagePort: realm.MessagePort as PortCtor,
    MessageChannel: realm.MessageChannel as ChannelCtor,
    DOMException: realm.DOMException as DOMExceptionCtor,
    sc: (value: unknown, options?: unknown): unknown => {
      const clone = realm.structuredClone;
      return typeof clone === "function"
        ? Reflect.apply(clone, undefined, [value, options])
        : undefined;
    },
  };
}

function install(target: RealmHandle, overrides: Partial<CompatEnv> = {}): void {
  compat.installWebMessagingCompat({
    global: target.realm,
    window: target.win,
    getOrigin: () => "https://page.test",
    queueTask: (task: () => void) => task(),
    blobMime: {
      get: (blob: object) => target.blobMime.get(blob),
      set: (blob: object, mimeType: string) => {
        target.blobMime.set(blob, mimeType);
      },
    },
    ...overrides,
  });
}

const field = (target: unknown, key: string): unknown => Reflect.get(target as object, key);

const thrown = (run: () => unknown): unknown => {
  try {
    run();
    return null;
  } catch (error) {
    return error;
  }
};

const errorName = (run: () => unknown): unknown => {
  const error = thrown(run);
  return error === null ? null : field(error, "name");
};

const flush = async (turns = 3): Promise<void> => {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => {
      setTimeout(resolve, 0);
    });
  }
};

beforeAll(async () => {
  compat = (await vi.importActual("../../page-script/src/webmessaging-compat.ts")) as CompatModule;
  geometry = (await vi.importActual("../../dom-shim/src/geometry.ts")) as GeometryModule;
  rects = (await vi.importActual("../../dom-shim/src/element/rect.ts")) as RectModule;
  const webidl = (await vi.importActual("../../dom-shim/src/webidl.ts")) as WebIdlModule;
  events = (await vi.importActual("../../dom-shim/src/events/event.ts")) as EventModule;
  messageChannel = (await vi.importActual(
    "../../page-script/src/message-channel.ts",
  )) as MessageChannelModule;
  trust = (await vi.importActual("../../dom-shim/src/trust.js")) as TrustModule;
  stateModule = (await vi.importActual("../../page-script/src/state.ts")) as StateModule;

  geometry.finalizeGeometryInterfaces();
  webidl.finalizeInterface(
    rects.DOMRectReadOnly,
    webidl.idlInterfaceMeta("DOMRectReadOnly", { brandOps: true, brandAttrs: true }),
  );
  webidl.finalizeInterface(
    rects.DOMRect,
    webidl.idlInterfaceMeta("DOMRect", { brandOps: true, brandAttrs: true }),
  );

  originalDispatch = stateModule.state.dispatchTrustedEvent;
  stateModule.state.dispatchTrustedEvent = (target, event) => {
    trust.__ks_setEventTrusted(event as object, true);
    return target.dispatchEvent(event);
  };

  handle = createRealm();
  install(handle);
});

afterAll(() => {
  stateModule.state.dispatchTrustedEvent = originalDispatch;
});

describe("MessageEvent compatibility", () => {
  it("validates construction and initMessageEvent arguments", () => {
    const MessageEventCtor = handle.realm.MessageEvent as MessageEventCtor;
    expect(() => new MessageEventCtor()).toThrow(TypeError);

    const event = new MessageEventCtor("message");
    const initMessageEvent = field(MessageEventCtor.prototype, "initMessageEvent");
    expect(() => Reflect.apply(initMessageEvent as Function, event, [])).toThrow(TypeError);

    const flagged = new MessageEventCtor("message", { bubbles: true, cancelable: true });
    expect(field(flagged, "bubbles")).toBe(true);
    expect(field(flagged, "cancelable")).toBe(true);
  });

  it("freezes ports, accepts iterables, rejects non-ports and keeps identity", () => {
    const MessageEventCtor = handle.realm.MessageEvent as MessageEventCtor;
    const channel = new handle.MessageChannel();
    const event = new MessageEventCtor("message", { ports: new Set([channel.port1]) });
    const ports = field(event, "ports");
    expect(Object.isFrozen(ports)).toBe(true);
    expect(field(ports, "length")).toBe(1);
    expect(field(event, "ports")).toBe(ports);
    expect(() => new MessageEventCtor("message", { ports: [{}] })).toThrow(TypeError);
    expect(() => new MessageEventCtor("message", { ports: 5 })).toThrow(TypeError);
  });

  it("exposes userActivation with a null default", () => {
    const MessageEventCtor = handle.realm.MessageEvent as MessageEventCtor;
    const activation = { isActive: true, hasBeenActive: true };
    expect(field(new MessageEventCtor("message"), "userActivation")).toBeNull();
    expect(
      field(new MessageEventCtor("message", { userActivation: activation }), "userActivation"),
    ).toBe(activation);
  });

  it("updates fields and freezes ports through initMessageEvent", () => {
    const MessageEventCtor = handle.realm.MessageEvent as MessageEventCtor;
    const channel = new handle.MessageChannel();
    const event = new MessageEventCtor("message");
    const initMessageEvent = field(MessageEventCtor.prototype, "initMessageEvent");
    Reflect.apply(initMessageEvent as Function, event, [
      "message",
      false,
      false,
      "data",
      "https://a.test",
      "id1",
      null,
      [channel.port1],
    ]);
    expect(field(event, "type")).toBe("message");
    expect(field(event, "data")).toBe("data");
    expect(field(event, "origin")).toBe("https://a.test");
    expect(field(event, "lastEventId")).toBe("id1");
    expect(field(event, "source")).toBeNull();
    const ports = field(event, "ports");
    expect(Object.isFrozen(ports)).toBe(true);
    expect(field(ports, "0")).toBe(channel.port1);
  });

  it("rejects invalid sources and accepts a window", () => {
    const MessageEventCtor = handle.realm.MessageEvent as MessageEventCtor;
    expect(() => new MessageEventCtor("message", { source: 5 })).toThrow(TypeError);
    expect(() => new MessageEventCtor("message", { source: {} })).toThrow(TypeError);
    expect(field(new MessageEventCtor("message", { source: handle.win }), "source")).toBe(
      handle.win,
    );
  });
});

describe("structuredClone geometry", () => {
  it("clones points, rects and quads with their exact class and values", () => {
    const point = new geometry.DOMPoint(1.5, -0, Infinity, NaN);
    Reflect.set(point, "foo", "bar");
    const pointClone = handle.sc(point) as PointLike;
    expect(pointClone).toBeInstanceOf(geometry.DOMPoint);
    expect(Object.prototype.toString.call(pointClone)).toBe("[object DOMPoint]");
    expect(pointClone.x).toBe(1.5);
    expect(Object.is(pointClone.y, -0)).toBe(true);
    expect(pointClone.z).toBe(Infinity);
    expect(Number.isNaN(pointClone.w)).toBe(true);
    expect(field(pointClone, "foo")).toBeUndefined();

    const readOnly = new geometry.DOMPointReadOnly(1, 2, 3, 4);
    const readOnlyClone = handle.sc(readOnly) as PointLike;
    expect(readOnlyClone).toBeInstanceOf(geometry.DOMPointReadOnly);
    expect(Object.prototype.toString.call(readOnlyClone)).toBe("[object DOMPointReadOnly]");

    const rect = new rects.DOMRect(1, 2, 3, 4);
    Reflect.set(rect, "bar", 1);
    const rectClone = handle.sc(rect) as RectLike;
    expect(rectClone).toBeInstanceOf(rects.DOMRect);
    expect(Object.prototype.toString.call(rectClone)).toBe("[object DOMRect]");
    expect([rectClone.x, rectClone.y, rectClone.width, rectClone.height]).toEqual([1, 2, 3, 4]);
    expect(field(rectClone, "bar")).toBeUndefined();

    const rectReadOnly = new rects.DOMRectReadOnly(5, 6, 7, 8);
    const rectReadOnlyClone = handle.sc(rectReadOnly) as RectLike;
    expect(rectReadOnlyClone).toBeInstanceOf(rects.DOMRectReadOnly);
    expect(Object.prototype.toString.call(rectReadOnlyClone)).toBe("[object DOMRectReadOnly]");

    const quad = new geometry.DOMQuad(
      { x: 1, y: 2 },
      { x: 3, y: 4 },
      { x: 5, y: 6 },
      { x: 7, y: 8 },
    );
    const quadClone = handle.sc(quad) as QuadLike;
    expect(quadClone).toBeInstanceOf(geometry.DOMQuad);
    expect(Object.prototype.toString.call(quadClone)).toBe("[object DOMQuad]");
    expect([quadClone.p1.x, quadClone.p2.x, quadClone.p3.x, quadClone.p4.x]).toEqual([1, 3, 5, 7]);
    expect([quadClone.p1.y, quadClone.p4.y]).toEqual([2, 8]);
  });

  it("reads internal slots instead of own throwing getters", () => {
    const point = new geometry.DOMPoint(9, 8, 7, 6);
    Object.defineProperty(point, "x", {
      get() {
        throw new Error("own getter must not run");
      },
      configurable: true,
    });
    const clone = handle.sc(point) as PointLike;
    expect(clone.x).toBe(9);

    const matrix = new geometry.DOMMatrix();
    Object.defineProperty(matrix, "m11", {
      get() {
        throw new Error("own getter must not run");
      },
      configurable: true,
    });
    expect((handle.sc(matrix) as MatrixLike).m11).toBe(1);

    const quad = new geometry.DOMQuad(
      { x: 1, y: 1 },
      { x: 2, y: 2 },
      { x: 3, y: 3 },
      { x: 4, y: 4 },
    );
    Object.defineProperty(quad, "p1", {
      get() {
        throw new Error("own getter must not run");
      },
      configurable: true,
    });
    expect((handle.sc(quad) as QuadLike).p1.x).toBe(1);
  });

  it("keeps 2D matrices 2D and 3D matrices complete", () => {
    const matrix = new geometry.DOMMatrix();
    matrix.m13 = -0;
    expect(matrix.is2D).toBe(true);
    const matrixClone = handle.sc(matrix) as MatrixLike;
    expect(matrixClone).toBeInstanceOf(geometry.DOMMatrix);
    expect(Object.prototype.toString.call(matrixClone)).toBe("[object DOMMatrix]");
    expect(matrixClone.is2D).toBe(true);
    expect(Object.is(matrixClone.m13, +0)).toBe(true);
    expect(Object.is(matrixClone.m31, +0)).toBe(true);

    const threeD = new geometry.DOMMatrix();
    threeD.m13 = 5;
    expect(threeD.is2D).toBe(false);
    const threeDClone = handle.sc(threeD) as MatrixLike;
    expect(threeDClone.is2D).toBe(false);
    expect(threeDClone.m13).toBe(5);
    expect(threeDClone.m44).toBe(1);

    const readOnly = new geometry.DOMMatrixReadOnly([1, 2, 3, 4, 5, 6]);
    const readOnlyClone = handle.sc(readOnly) as MatrixLike;
    expect(readOnlyClone).toBeInstanceOf(geometry.DOMMatrixReadOnly);
    expect(readOnlyClone.is2D).toBe(true);
    expect([readOnlyClone.a, readOnlyClone.f]).toEqual([1, 6]);
  });

  it("preserves shared references and cycles", () => {
    const point = new geometry.DOMPoint(1, 2, 3, 4);
    const shared = handle.sc([point, point]) as PointLike[];
    expect(shared[0]).toBe(shared[1]);
    expect(shared[0]).toBeInstanceOf(geometry.DOMPoint);

    const cyclic: Record<string, unknown> = { point };
    cyclic.self = cyclic;
    const clone = handle.sc(cyclic) as Record<string, unknown>;
    expect(clone.self).toBe(clone);
    expect(clone.point).toBeInstanceOf(geometry.DOMPoint);
  });
});

describe("structuredClone DOMException, File and Blob", () => {
  it("clones the JS DOMException wrapper with its brand, name and code", () => {
    const exception = new handle.DOMException("boom", "NotFoundError");
    const clone = handle.sc(exception) as Error;
    expect(clone).toBeInstanceOf(handle.DOMException);
    expect(clone).toBeInstanceOf(Error);
    expect(clone.name).toBe("NotFoundError");
    expect(clone.message).toBe("boom");
    expect(field(clone, "code")).toBe(8);
  });

  it("clones a File with its bytes, name, type and lastModified", async () => {
    const file = new File(["hello"], "greet.txt", { type: "text/plain", lastModified: 12345 });
    const clone = handle.sc(file) as File;
    expect(clone).toBeInstanceOf(File);
    expect(clone.name).toBe("greet.txt");
    expect(clone.size).toBe(5);
    expect(clone.type).toBe("text/plain");
    expect(clone.lastModified).toBe(12345);
    expect(await clone.text()).toBe("hello");
  });

  it("keeps a custom Blob MIME type", () => {
    const blob = new Blob(["data"], { type: "text/plain" });
    handle.blobMime.set(blob, "application/x-kitesurf");
    const clone = handle.sc(blob) as Blob;
    expect(clone).toBeInstanceOf(Blob);
    expect(handle.blobMime.get(clone)).toBe("application/x-kitesurf");
    expect(clone.size).toBe(4);
  });
});

describe("structuredClone MessagePort transfer", () => {
  it("transfers a port and substitutes it inside the message", () => {
    const channel = new handle.MessageChannel();
    const clone = handle.sc({ port: channel.port1 }, { transfer: [channel.port1] }) as {
      port: PortLike;
    };
    expect(clone.port).toBeInstanceOf(handle.MessagePort);
    expect(clone.port).not.toBe(channel.port1);
    expect(field(channel.port1, "_detached")).toBe(true);
    expect(errorName(() => handle.sc(0, { transfer: [channel.port1] }))).toBe("DataCloneError");
  });

  it("detaches a port even when the value is a primitive", () => {
    const channel = new handle.MessageChannel();
    expect(handle.sc(0, { transfer: [channel.port1] })).toBe(0);
    expect(field(channel.port1, "_detached")).toBe(true);
  });
});

describe("window.postMessage", () => {
  it("delivers a trusted message with origin, source and frozen ports", () => {
    const win = handle.win;
    handle.delivered.length = 0;
    Reflect.apply(field(win, "postMessage") as Function, win, ["hello", "*"]);
    expect(handle.delivered).toHaveLength(1);
    const event = handle.delivered[0];
    expect(field(event, "type")).toBe("message");
    expect(field(event, "data")).toBe("hello");
    expect(field(event, "origin")).toBe("https://page.test");
    expect(field(event, "source")).toBe(win);
    expect(field(event, "isTrusted")).toBe(true);
    expect(Object.isFrozen(field(event, "ports"))).toBe(true);
  });

  it("supports both overloads and rejects an invalid target origin", () => {
    const win = handle.win;
    handle.delivered.length = 0;
    Reflect.apply(field(win, "postMessage") as Function, win, ["one", { targetOrigin: "*" }]);
    Reflect.apply(field(win, "postMessage") as Function, win, ["two", "*", []]);
    expect(handle.delivered).toHaveLength(2);
    expect(field(handle.delivered[0], "data")).toBe("one");
    expect(field(handle.delivered[1], "data")).toBe("two");
    expect(
      errorName(() => Reflect.apply(field(win, "postMessage") as Function, win, ["x", "nope"])),
    ).toBe("SyntaxError");
  });

  it("drops a cross-origin message after detaching its transferables", () => {
    const win = handle.win;
    handle.delivered.length = 0;
    const buffer = new ArrayBuffer(8);
    Reflect.apply(field(win, "postMessage") as Function, win, [
      buffer,
      "https://other.test",
      [buffer],
    ]);
    expect(buffer.byteLength).toBe(0);
    expect(handle.delivered).toHaveLength(0);
  });

  it("validates transferables before reading message getters", () => {
    const win = handle.win;
    let reads = 0;
    const message = {
      get value() {
        reads++;
        return 1;
      },
    };
    const buffer = new ArrayBuffer(8);
    expect(
      errorName(() =>
        Reflect.apply(field(win, "postMessage") as Function, win, [message, "*", [buffer, buffer]]),
      ),
    ).toBe("DataCloneError");
    expect(reads).toBe(0);
    expect(
      errorName(() =>
        Reflect.apply(field(win, "postMessage") as Function, win, [message, "*", [{}]]),
      ),
    ).toBe("DataCloneError");
    expect(reads).toBe(0);
  });

  it("runs message getters before a detached-transferable error", () => {
    const win = handle.win;
    const detached = new ArrayBuffer(8);
    detached.transfer();
    const message = {
      get value(): number {
        throw new Error("getter ran");
      },
    };
    const error = thrown(() =>
      Reflect.apply(field(win, "postMessage") as Function, win, [message, "*", [detached]]),
    );
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe("getter ran");
  });

  it("rejects a transferable detached by a message getter", () => {
    const win = handle.win;
    const buffer = new ArrayBuffer(8);
    const message = {
      get value() {
        buffer.transfer();
        return 1;
      },
    };
    expect(
      errorName(() =>
        Reflect.apply(field(win, "postMessage") as Function, win, [message, "*", [buffer]]),
      ),
    ).toBe("DataCloneError");
  });
});

describe("MessagePort closed-port transfer", () => {
  it("detaches transferred ports from a closed port", () => {
    const channel = new handle.MessageChannel();
    const other = new handle.MessageChannel();
    channel.port1.close();
    channel.port1.postMessage(0, [other.port1]);
    expect(field(other.port1, "_detached")).toBe(true);
    expect(errorName(() => handle.sc(0, { transfer: [other.port1] }))).toBe("DataCloneError");
  });

  it("accepts the options overload and detaches buffers alongside ports", () => {
    const channel = new handle.MessageChannel();
    const other = new handle.MessageChannel();
    channel.port1.close();
    channel.port1.postMessage(0, { transfer: [other.port1] });
    expect(field(other.port1, "_detached")).toBe(true);

    const third = new handle.MessageChannel();
    const buffer = new ArrayBuffer(8);
    channel.port1.postMessage(0, [buffer, third.port1]);
    expect(buffer.byteLength).toBe(0);
    expect(field(third.port1, "_detached")).toBe(true);
  });

  it("keeps open-port messaging and onclose behavior", async () => {
    const channel = new handle.MessageChannel();
    const received: unknown[] = [];
    let closed = 0;
    channel.port2.onmessage = (event) => {
      received.push(field(event, "data"));
    };
    channel.port2.onclose = () => {
      closed++;
    };
    channel.port1.postMessage("open");
    await flush();
    expect(received).toEqual(["open"]);
    channel.port1.close();
    await flush();
    expect(closed).toBe(1);
  });
});

describe("negative controls", () => {
  it("clones ordinary values exactly like native structuredClone", () => {
    const plain = {
      a: 1,
      b: [1, "two", null],
      c: new Map([["k", { d: 2 }]]),
      e: new Date(0),
      f: /x/gi,
      g: new Uint8Array([1, 2]),
      h: new ArrayBuffer(4),
    };
    expect(handle.sc(plain)).toEqual(structuredClone(plain));
    expect(handle.sc("text")).toBe("text");
    expect(handle.sc(null)).toBeNull();
  });

  it("still rejects uncloneable values", () => {
    expect(errorName(() => handle.sc(() => {}))).toBe("DataCloneError");
    expect(errorName(() => handle.sc(Symbol("x")))).toBe("DataCloneError");
  });

  it("is idempotent per target global", () => {
    const installed = handle.realm.MessageEvent;
    install(handle);
    expect(handle.realm.MessageEvent).toBe(installed);
  });
});

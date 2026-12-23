// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebMessaging and structuredClone compatibility coverage.

import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

interface CompatEnv {
  global: Record<PropertyKey, unknown>;
  window?: Record<PropertyKey, unknown> | null;
  getOrigin: () => string;
  queueTask: (task: () => void) => void;
}

interface CompatModule {
  installWebMessagingCompat(env: CompatEnv): void;
}

interface MimeModule {
  getBlobMimeType(blob: object): string | undefined;
  setBlobMimeType(blob: object, mimeType: string): void;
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
  f: number;
  m11: number;
  m13: number;
  m31: number;
  m44: number;
}

interface Ctor<T> extends Function {
  new (...args: unknown[]): T;
  readonly prototype: T;
}

interface GeometryModule {
  DOMPoint: Ctor<PointLike>;
  DOMPointReadOnly: Ctor<PointLike>;
  DOMQuad: Ctor<QuadLike>;
  DOMMatrix: Ctor<MatrixLike>;
  DOMMatrixReadOnly: Ctor<MatrixLike>;
  finalizeGeometryInterfaces(): void;
}

interface RectModule {
  DOMRect: Ctor<RectLike>;
  DOMRectReadOnly: Ctor<RectLike>;
}

interface WebIdlModule {
  finalizeInterface(ctor: unknown, meta: unknown): void;
  idlInterfaceMeta(name: string, extra?: Record<string, unknown>): unknown;
}

interface EventModule {
  KsMessageEvent: Ctor<Record<string, unknown>> & { length: number; name: string };
}

interface PortLike {
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
  onclose: ((event: Event) => void) | null;
  postMessage(message?: unknown, transferOrOptions?: unknown): void;
  start(): void;
  close(): void;
}

interface ChannelLike {
  readonly port1: PortLike;
  readonly port2: PortLike;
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

interface StateModule {
  state: {
    dispatchTrustedEvent: (
      target: { dispatchEvent(event: unknown): boolean },
      event: unknown,
    ) => boolean;
  };
}

interface TrustModule {
  __ks_setEventTrusted(event: object, trusted: boolean): void;
}

interface RealmHandle {
  readonly realm: Record<PropertyKey, unknown>;
  readonly win: Record<PropertyKey, unknown>;
  readonly delivered: unknown[];
  readonly MessagePort: Ctor<PortLike>;
  readonly MessageChannel: Ctor<ChannelLike>;
  readonly DOMException: Ctor<Error>;
  readonly sc: (value: unknown, options?: unknown) => unknown;
}

let compat: CompatModule;
let geometry: GeometryModule;
let rects: RectModule;
let events: EventModule;
interface CloneCompatModule {
  installStructuredCloneCompat(
    target: object,
    hooks?: { isDomNode?(value: object): boolean },
  ): void;
}

let messageChannel: MessageChannelModule;
let cloneCompat: CloneCompatModule;
let mime: MimeModule;
let trust: TrustModule;
let stateModule: StateModule;
let handle: RealmHandle;
let originalDispatch: StateModule["state"]["dispatchTrustedEvent"];

function createPageDOMException(): Ctor<Error> {
  class PageDOMException extends Error {
    constructor(message: unknown = "", name: unknown = "Error") {
      super(String(message));
      this.name = String(name);
    }
    get code(): number {
      return this.name === "NotFoundError" ? 8 : 0;
    }
  }
  return PageDOMException;
}

function createRealm(): RealmHandle {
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
    MessagePort: realm.MessagePort as Ctor<PortLike>,
    MessageChannel: realm.MessageChannel as Ctor<ChannelLike>,
    DOMException: realm.DOMException as Ctor<Error>,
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
  cloneCompat = (await vi.importActual(
    "../../page-script/src/structured-clone-compat.ts",
  )) as CloneCompatModule;
  mime = (await vi.importActual("../../page-script/src/mime-type.ts")) as MimeModule;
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
  it("validates construction, initMessageEvent, ports and userActivation", () => {
    const MessageEventCtor = handle.realm.MessageEvent as EventModule["KsMessageEvent"];
    expect(() => new MessageEventCtor()).toThrow(TypeError);
    const event = new MessageEventCtor("message", {
      bubbles: true,
      cancelable: true,
      userActivation: { isActive: true },
    });
    expect(field(event, "bubbles")).toBe(true);
    expect(field(event, "cancelable")).toBe(true);
    expect(field(event, "userActivation")).toEqual({ isActive: true });
    expect(field(new MessageEventCtor("message"), "userActivation")).toBeNull();
    const initMessageEvent = field(MessageEventCtor.prototype, "initMessageEvent");
    expect(() => Reflect.apply(initMessageEvent as Function, event, [])).toThrow(TypeError);
    const channel = new handle.MessageChannel();
    const portsEvent = new MessageEventCtor("message", { ports: new Set([channel.port1]) });
    const ports = field(portsEvent, "ports");
    expect(Object.isFrozen(ports)).toBe(true);
    expect(field(ports, "length")).toBe(1);
    expect(field(portsEvent, "ports")).toBe(ports);
    expect(() => new MessageEventCtor("message", { ports: [{}] })).toThrow(TypeError);
    expect(() => new MessageEventCtor("message", { ports: 5 })).toThrow(TypeError);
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
    expect(field(event, "data")).toBe("data");
    expect(field(event, "origin")).toBe("https://a.test");
    expect(field(event, "lastEventId")).toBe("id1");
    expect(field(event, "source")).toBeNull();
    expect(field(field(event, "ports"), "0")).toBe(channel.port1);
  });

  it("rejects invalid sources and accepts a window", () => {
    const MessageEventCtor = handle.realm.MessageEvent as EventModule["KsMessageEvent"];
    expect(() => new MessageEventCtor("message", { source: 5 })).toThrow(TypeError);
    expect(() => new MessageEventCtor("message", { source: {} })).toThrow(TypeError);
    expect(field(new MessageEventCtor("message", { source: handle.win }), "source")).toBe(
      handle.win,
    );
  });
});

describe("structuredClone special types", () => {
  it("requires a value argument", () => {
    const clone = handle.realm.structuredClone as (...args: unknown[]) => unknown;
    expect(errorName(() => Reflect.apply(clone, undefined, []))).toBe("TypeError");
    expect(clone(undefined)).toBeUndefined();
  });

  it("clones geometry with exact classes, values, slots and shared references", () => {
    const point = new geometry.DOMPoint(1.5, -0, Infinity, NaN);
    Reflect.set(point, "foo", "bar");
    Object.defineProperty(point, "x", {
      get() {
        throw new Error("own getter must not run");
      },
      configurable: true,
    });
    const pointClone = handle.sc(point) as PointLike;
    expect(pointClone).toBeInstanceOf(geometry.DOMPoint);
    expect(pointClone.x).toBe(1.5);
    expect(Object.is(pointClone.y, -0)).toBe(true);
    expect(pointClone.z).toBe(Infinity);
    expect(Number.isNaN(pointClone.w)).toBe(true);
    expect(field(pointClone, "foo")).toBeUndefined();
    const readOnlyClone = handle.sc(new geometry.DOMPointReadOnly(1, 2, 3, 4)) as PointLike;
    expect(readOnlyClone).toBeInstanceOf(geometry.DOMPointReadOnly);

    const rectClone = handle.sc(new rects.DOMRect(1, 2, 3, 4)) as RectLike;
    expect(rectClone).toBeInstanceOf(rects.DOMRect);
    expect([rectClone.x, rectClone.y, rectClone.width, rectClone.height]).toEqual([1, 2, 3, 4]);
    const quadClone = handle.sc(
      new geometry.DOMQuad({ x: 1, y: 2 }, { x: 3, y: 4 }, { x: 5, y: 6 }, { x: 7, y: 8 }),
    ) as QuadLike;
    expect(quadClone).toBeInstanceOf(geometry.DOMQuad);
    expect([quadClone.p1.x, quadClone.p2.x, quadClone.p3.x, quadClone.p4.x]).toEqual([1, 3, 5, 7]);
    const matrix = new geometry.DOMMatrix();
    matrix.m13 = -0;
    const matrixClone = handle.sc(matrix) as MatrixLike;
    expect(matrixClone).toBeInstanceOf(geometry.DOMMatrix);
    expect(matrixClone.is2D).toBe(true);
    expect(Object.is(matrixClone.m13, +0)).toBe(true);
    const threeD = new geometry.DOMMatrix();
    threeD.m13 = 5;
    expect((handle.sc(threeD) as MatrixLike).is2D).toBe(false);
    const readOnlyMatrix = handle.sc(
      new geometry.DOMMatrixReadOnly([1, 2, 3, 4, 5, 6]),
    ) as MatrixLike;
    expect(readOnlyMatrix).toBeInstanceOf(geometry.DOMMatrixReadOnly);
    expect([readOnlyMatrix.a, readOnlyMatrix.f]).toEqual([1, 6]);

    const shared = handle.sc([point, point]) as PointLike[];
    expect(shared[0]).toBe(shared[1]);
    const cyclic: Record<string, unknown> = { point };
    cyclic.self = cyclic;
    const cycleClone = handle.sc(cyclic) as Record<string, unknown>;
    expect(cycleClone.self).toBe(cycleClone);
    expect(cycleClone.point).toBeInstanceOf(geometry.DOMPoint);
  });

  it("walks class instances and rejects a DOM node inside one", () => {
    class RectHolder {
      rect = new rects.DOMRect(1, 2, 3, 4);
    }
    const holderClone = handle.sc(new RectHolder()) as { rect: RectLike };
    expect(holderClone.rect).toBeInstanceOf(rects.DOMRect);
    expect(holderClone.rect.width).toBe(3);

    class FakeNode {
      nodeType = 1;
    }
    class NodeHolder {
      node = new FakeNode();
    }
    cloneCompat.installStructuredCloneCompat(handle.realm, {
      isDomNode: (value) => value instanceof FakeNode,
    });
    expect(errorName(() => handle.sc(new NodeHolder()))).toBe("DataCloneError");
  });

  it("clones DOMException, File and custom Blob MIME", async () => {
    const exception = new handle.DOMException("boom", "NotFoundError");
    const exceptionClone = handle.sc(exception) as Error;
    expect(exceptionClone).toBeInstanceOf(handle.DOMException);
    expect(exceptionClone.name).toBe("NotFoundError");
    expect(exceptionClone.message).toBe("boom");
    expect(field(exceptionClone, "code")).toBe(8);

    const file = new File(["hello"], "greet.txt", { type: "text/plain", lastModified: 12345 });
    const fileClone = handle.sc(file) as File;
    expect(fileClone).toBeInstanceOf(File);
    expect(fileClone.name).toBe("greet.txt");
    expect(fileClone.size).toBe(5);
    expect(fileClone.type).toBe("text/plain");
    expect(fileClone.lastModified).toBe(12345);
    expect(await fileClone.text()).toBe("hello");

    const blob = new Blob(["data"], { type: "text/plain" });
    mime.setBlobMimeType(blob, "application/x-kitesurf");
    const blobClone = handle.sc(blob) as Blob;
    expect(blobClone).toBeInstanceOf(Blob);
    expect(mime.getBlobMimeType(blobClone)).toBe("application/x-kitesurf");
    expect(blobClone.size).toBe(4);
  });

  it("transfers MessagePorts and rejects detached or duplicate transferables", () => {
    const channel = new handle.MessageChannel();
    const clone = handle.sc({ port: channel.port1 }, { transfer: [channel.port1] }) as {
      port: PortLike;
    };
    expect(clone.port).toBeInstanceOf(handle.MessagePort);
    expect(clone.port).not.toBe(channel.port1);
    expect(field(channel.port1, "_detached")).toBe(true);
    expect(errorName(() => handle.sc(0, { transfer: [channel.port1] }))).toBe("DataCloneError");
    const other = new handle.MessageChannel();
    expect(handle.sc(0, { transfer: [other.port1] })).toBe(0);
    expect(field(other.port1, "_detached")).toBe(true);

    const detachedByGetter = new handle.MessageChannel();
    const buffer = new ArrayBuffer(8);
    const message = {
      get value() {
        detachedByGetter.port1.close();
        return 1;
      },
    };
    expect(
      errorName(() => handle.sc(message, { transfer: [detachedByGetter.port1, buffer] })),
    ).toBe("DataCloneError");
    expect(buffer.byteLength).toBe(8);
  });
});

describe("window.postMessage", () => {
  it("delivers a trusted message with exact origin, source and frozen ports", () => {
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

  it("supports both overloads and checks targetOrigin", () => {
    const win = handle.win;
    handle.delivered.length = 0;
    Reflect.apply(field(win, "postMessage") as Function, win, ["one", { targetOrigin: "*" }]);
    Reflect.apply(field(win, "postMessage") as Function, win, ["two", "*", []]);
    Reflect.apply(field(win, "postMessage") as Function, win, ["three", "https://page.test"]);
    Reflect.apply(field(win, "postMessage") as Function, win, ["dropped", "https://other.test"]);
    expect(handle.delivered).toHaveLength(3);
    expect(field(handle.delivered[0], "data")).toBe("one");
    expect(field(handle.delivered[1], "data")).toBe("two");
    expect(field(handle.delivered[2], "data")).toBe("three");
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

  it("validates transferables before message getters and runs getters before detached errors", () => {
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

    const detached = new ArrayBuffer(8);
    detached.transfer();
    const throwing = {
      get value(): number {
        throw new Error("getter ran");
      },
    };
    const error = thrown(() =>
      Reflect.apply(field(win, "postMessage") as Function, win, [throwing, "*", [detached]]),
    );
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe("getter ran");

    const byGetter = new ArrayBuffer(8);
    const detaching = {
      get value() {
        byGetter.transfer();
        return 1;
      },
    };
    expect(
      errorName(() =>
        Reflect.apply(field(win, "postMessage") as Function, win, [detaching, "*", [byGetter]]),
      ),
    ).toBe("DataCloneError");
  });
});

describe("MessagePort closed-port transfer", () => {
  it("detaches transferred ports and buffers from a closed port and keeps open ports working", async () => {
    const channel = new handle.MessageChannel();
    const other = new handle.MessageChannel();
    channel.port1.close();
    channel.port1.postMessage(0, [other.port1]);
    expect(field(other.port1, "_detached")).toBe(true);
    const third = new handle.MessageChannel();
    const buffer = new ArrayBuffer(8);
    channel.port1.postMessage(0, { transfer: [buffer, third.port1] });
    expect(buffer.byteLength).toBe(0);
    expect(field(third.port1, "_detached")).toBe(true);

    const open = new handle.MessageChannel();
    const received: unknown[] = [];
    let closed = 0;
    open.port2.onmessage = (event) => {
      received.push(field(event, "data"));
    };
    open.port2.onclose = () => {
      closed++;
    };
    open.port1.postMessage("open");
    await flush();
    expect(received).toEqual(["open"]);
    open.port1.close();
    await flush();
    expect(closed).toBe(1);
  });
});

describe("negative controls", () => {
  it("rejects uncloneables and installs idempotently", () => {
    expect(handle.sc("text")).toBe("text");
    expect(handle.sc(null)).toBeNull();
    expect(errorName(() => handle.sc(() => {}))).toBe("DataCloneError");
    expect(errorName(() => handle.sc(Symbol("x")))).toBe("DataCloneError");
    const installed = handle.realm.MessageEvent;
    install(handle);
    expect(handle.realm.MessageEvent).toBe(installed);
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL conformance, brand checks and behavior for MessageChannel, MessagePort and
// BroadcastChannel. The page-script module loads through vi.importActual: engine's tsconfig
// must not type-check it.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface MessagePortLike extends EventTarget {
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
  onclose: ((event: Event) => void) | null;
  postMessage(message?: unknown, transferOrOptions?: unknown): void;
  start(): void;
  close(): void;
}

interface MessagePortConstructorLike {
  new (...args: unknown[]): MessagePortLike;
  prototype: MessagePortLike;
  name: string;
  length: number;
}

interface MessageChannelLike {
  readonly port1: MessagePortLike;
  readonly port2: MessagePortLike;
}

interface MessageChannelConstructorLike {
  new (): MessageChannelLike;
  prototype: MessageChannelLike;
  name: string;
  length: number;
}

interface BroadcastChannelLike extends EventTarget {
  readonly name: string;
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
  postMessage(message?: unknown): void;
  close(): void;
}

interface BroadcastChannelConstructorLike {
  new (name?: string): BroadcastChannelLike;
  prototype: BroadcastChannelLike;
  name: string;
  length: number;
}

interface BroadcastChannelOptionsLike {
  EventTarget: typeof EventTarget;
  getOrigin: () => { origin: string; opaqueOriginId: string };
  getMessageEventCtor: () => unknown;
  getDOMExceptionCtor?: () => typeof DOMException;
  structuredClone?: (value: unknown) => unknown;
  queueTask?: (task: () => void) => void;
}

interface MessageChannelModule {
  installMessageChannel(
    ksGlobal: Record<string, unknown>,
    pageMessageEventCtor: () => unknown,
    queueTask?: (task: () => void) => void,
    canDispatch?: () => boolean,
    isBridged?: (value: unknown) => boolean,
    eventTargetCtor?: typeof EventTarget,
  ): void;
  createBroadcastChannelClass(
    options: BroadcastChannelOptionsLike,
  ): BroadcastChannelConstructorLike;
  installBroadcastChannel(
    targetGlobal: Record<string, unknown>,
    options: BroadcastChannelOptionsLike,
  ): BroadcastChannelConstructorLike;
}

let pageModule: MessageChannelModule;

beforeAll(async () => {
  pageModule = (await vi.importActual(
    "../../page-script/src/message-channel.ts",
  )) as MessageChannelModule;
});

const createScope = (): Record<string, unknown> => ({
  EventTarget,
  Event,
  MessageEvent,
  DOMException,
  ArrayBuffer,
  Blob,
  URL,
  WeakRef,
  FinalizationRegistry,
  // The page realm calls this as a method of its global; a plain scope object must bind it and
  // forward the transfer list.
  structuredClone: (value: unknown, options?: { transfer: ArrayBuffer[] }) =>
    structuredClone(value, options),
});

const install = (): {
  MessageChannel: MessageChannelConstructorLike;
  MessagePort: MessagePortConstructorLike;
} => {
  const scope = createScope();
  pageModule.installMessageChannel(
    scope,
    () => MessageEvent,
    undefined,
    undefined,
    undefined,
    EventTarget,
  );
  return {
    MessageChannel: scope.MessageChannel as MessageChannelConstructorLike,
    MessagePort: scope.MessagePort as MessagePortConstructorLike,
  };
};

const broadcastOptions = (
  origin?: () => { origin: string; opaqueOriginId: string },
): BroadcastChannelOptionsLike => ({
  EventTarget,
  getOrigin: origin ?? (() => ({ origin: "https://page.test", opaqueOriginId: "" })),
  getMessageEventCtor: () => MessageEvent,
  queueTask: (task) => {
    setTimeout(task, 0);
  },
});

const createBroadcastChannel = (
  origin?: () => { origin: string; opaqueOriginId: string },
): BroadcastChannelConstructorLike =>
  pageModule.createBroadcastChannelClass(broadcastOptions(origin));

// Delivery is queued through setTimeout(0); three turns cover the queued task plus any timer
// clamp the host adds.
const flush = async (turns = 3): Promise<void> => {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => {
      setTimeout(resolve, 0);
    });
  }
};

const messageData = (event: Event): unknown => Reflect.get(event, "data");

const messagePorts = (event: Event): unknown[] => {
  const ports: unknown = Reflect.get(event, "ports");
  return Array.isArray(ports) ? ports : [];
};

describe("MessageChannel WebIDL", () => {
  it("publishes the interface identity and readonly port accessors", () => {
    const { MessageChannel, MessagePort } = install();

    expect(MessageChannel.name).toBe("MessageChannel");
    expect(MessageChannel.length).toBe(0);
    expect(Object.getPrototypeOf(MessageChannel)).toBe(Function.prototype);
    expect(Object.getPrototypeOf(MessageChannel.prototype)).toBe(Object.prototype);
    expect(Object.prototype.toString.call(MessageChannel.prototype)).toBe(
      "[object MessageChannel]",
    );

    for (const key of ["port1", "port2"] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(MessageChannel.prototype, key);
      expect(descriptor).toBeDefined();
      expect(typeof descriptor?.get).toBe("function");
      expect(descriptor?.set).toBeUndefined();
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
    }

    const channel = new MessageChannel();
    expect(Object.hasOwn(channel, "port1")).toBe(false);
    expect(Object.hasOwn(channel, "port2")).toBe(false);
    expect(channel.port1).toBeInstanceOf(MessagePort);
    expect(channel.port2).toBeInstanceOf(MessagePort);
    expect(channel.port1).not.toBe(channel.port2);
  });

  it("installs MessageChannel and MessagePort as non-enumerable globals", () => {
    const scope = createScope();
    pageModule.installMessageChannel(scope, () => MessageEvent);
    for (const key of ["MessageChannel", "MessagePort"] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(scope, key);
      expect(descriptor?.enumerable).toBe(false);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.writable).toBe(true);
    }
  });

  it("publishes MessagePort as an EventTarget with enumerable members", () => {
    const { MessagePort } = install();

    expect(MessagePort.name).toBe("MessagePort");
    expect(MessagePort.length).toBe(0);
    expect(Object.getPrototypeOf(MessagePort)).toBe(EventTarget);
    expect(Object.getPrototypeOf(MessagePort.prototype)).toBe(EventTarget.prototype);
    expect(Object.prototype.toString.call(MessagePort.prototype)).toBe("[object MessagePort]");

    for (const key of ["onmessage", "onmessageerror", "onclose"] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(MessagePort.prototype, key);
      expect(typeof descriptor?.get).toBe("function");
      expect(typeof descriptor?.set).toBe("function");
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
    }

    for (const [key, arity] of [
      ["postMessage", 1],
      ["start", 0],
      ["close", 0],
    ] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(MessagePort.prototype, key);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.writable).toBe(true);
      expect(descriptor?.value?.length).toBe(arity);
    }
  });
});

describe("BroadcastChannel WebIDL", () => {
  it("publishes the interface identity and enumerable members", () => {
    const BroadcastChannel = createBroadcastChannel();

    expect(BroadcastChannel.name).toBe("BroadcastChannel");
    expect(BroadcastChannel.length).toBe(1);
    expect(Object.getPrototypeOf(BroadcastChannel)).toBe(EventTarget);
    expect(Object.getPrototypeOf(BroadcastChannel.prototype)).toBe(EventTarget.prototype);
    expect(Object.prototype.toString.call(BroadcastChannel.prototype)).toBe(
      "[object BroadcastChannel]",
    );

    const nameDescriptor = Reflect.getOwnPropertyDescriptor(BroadcastChannel.prototype, "name");
    expect(typeof nameDescriptor?.get).toBe("function");
    expect(nameDescriptor?.set).toBeUndefined();
    expect(nameDescriptor?.enumerable).toBe(true);
    expect(nameDescriptor?.configurable).toBe(true);

    for (const key of ["onmessage", "onmessageerror"] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(BroadcastChannel.prototype, key);
      expect(typeof descriptor?.get).toBe("function");
      expect(typeof descriptor?.set).toBe("function");
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
    }

    for (const [key, arity] of [
      ["postMessage", 1],
      ["close", 0],
    ] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(BroadcastChannel.prototype, key);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.writable).toBe(true);
      expect(descriptor?.value?.length).toBe(arity);
    }

    const channel = new BroadcastChannel("room");
    expect(channel.name).toBe("room");
    expect(Object.hasOwn(channel, "name")).toBe(false);
  });

  it("installs the class on a target global as a non-enumerable property", () => {
    const scope = createScope();
    const BroadcastChannel = pageModule.installBroadcastChannel(scope, broadcastOptions());
    expect(scope.BroadcastChannel).toBe(BroadcastChannel);
    expect(Reflect.getOwnPropertyDescriptor(scope, "BroadcastChannel")?.enumerable).toBe(false);
    expect(new BroadcastChannel("room").name).toBe("room");
  });
});

describe("brand checks and negative controls", () => {
  it("rejects illegal MessagePort construction and receivers", () => {
    const { MessageChannel, MessagePort } = install();

    expect(() => new MessagePort()).toThrow(TypeError);
    expect(() => Reflect.get(MessageChannel.prototype, "port1")).toThrow(TypeError);
    expect(() => Reflect.get(MessageChannel.prototype, "port2")).toThrow(TypeError);
    expect(() => Reflect.get(MessagePort.prototype, "onmessage")).toThrow(TypeError);
    expect(() => Reflect.get(MessagePort.prototype, "onmessageerror")).toThrow(TypeError);
    expect(() => Reflect.get(MessagePort.prototype, "onclose")).toThrow(TypeError);
    expect(() => MessagePort.prototype.postMessage.call({}, "x")).toThrow(TypeError);
    expect(() => MessagePort.prototype.start.call({})).toThrow(TypeError);
    expect(() => MessagePort.prototype.close.call({})).toThrow(TypeError);
  });

  it("rejects illegal BroadcastChannel construction and receivers", () => {
    const BroadcastChannel = createBroadcastChannel();

    expect(() => new BroadcastChannel()).toThrow(TypeError);
    expect(() => Reflect.get(BroadcastChannel.prototype, "name")).toThrow(TypeError);
    expect(() => Reflect.get(BroadcastChannel.prototype, "onmessage")).toThrow(TypeError);
    expect(() => BroadcastChannel.prototype.close.call({})).toThrow(TypeError);
    expect(() => BroadcastChannel.prototype.postMessage.call({}, "x")).toThrow(TypeError);

    const channel = new BroadcastChannel("room");
    expect(() => channel.postMessage()).toThrow(TypeError);
  });

  it("throws InvalidStateError after close and DataCloneError on an uncloneable value", () => {
    const BroadcastChannel = createBroadcastChannel();
    const channel = new BroadcastChannel("room");

    let cloneError: unknown = null;
    try {
      channel.postMessage(() => {});
    } catch (error) {
      cloneError = error;
    }
    expect(cloneError).toBeInstanceOf(DOMException);
    expect((cloneError as DOMException).name).toBe("DataCloneError");

    channel.close();
    channel.close();
    let stateError: unknown = null;
    try {
      channel.postMessage("late");
    } catch (error) {
      stateError = error;
    }
    expect(stateError).toBeInstanceOf(DOMException);
    expect((stateError as DOMException).name).toBe("InvalidStateError");
  });
});

describe("MessageChannel behavior", () => {
  it("round-trips messages, transfers a port and transfers an ArrayBuffer", async () => {
    const { MessageChannel } = install();
    const channel = new MessageChannel();
    const other = new MessageChannel();
    const received: Array<{ data: unknown; ports: unknown[] }> = [];
    channel.port2.onmessage = (event) => {
      received.push({ data: messageData(event), ports: messagePorts(event) });
    };

    channel.port1.postMessage({ hello: "world" });
    await flush();
    expect(received[0]?.data).toEqual({ hello: "world" });

    channel.port1.postMessage("transfer", [other.port1]);
    await flush();
    expect(received[1]?.data).toBe("transfer");
    const handedPort = received[1]?.ports[0] as MessagePortLike | undefined;
    expect(handedPort).toBeDefined();

    const replies: unknown[] = [];
    other.port2.onmessage = (event) => {
      replies.push(messageData(event));
    };
    handedPort?.postMessage("back");
    await flush();
    expect(replies).toEqual(["back"]);

    const buffer = new ArrayBuffer(8);
    channel.port1.postMessage(buffer, [buffer]);
    await flush();
    expect(buffer.byteLength).toBe(0);
    expect((received[2]?.data as ArrayBuffer).byteLength).toBe(8);
  });

  it("supports subclassing and suppresses delivery from a disconnected owner iframe", async () => {
    const { MessageChannel, MessagePort } = install();
    class FrameMessageChannel extends MessageChannel {
      constructor() {
        super();
        const owner = { isConnected: false };
        Object.defineProperty(Reflect.get(this, "port1"), "__ksOwnerIframe", {
          value: owner,
          configurable: true,
        });
        Object.defineProperty(Reflect.get(this, "port2"), "__ksOwnerIframe", {
          value: owner,
          configurable: true,
        });
      }
    }

    const frame = new FrameMessageChannel();
    expect(frame.port1).toBeInstanceOf(MessagePort);
    let delivered = 0;
    frame.port2.onmessage = () => {
      delivered++;
    };
    frame.port1.postMessage("dropped");
    await flush();
    expect(delivered).toBe(0);
  });

  it("keeps the worker-script two-argument installation working", async () => {
    const scope = createScope();
    pageModule.installMessageChannel(scope, () => MessageEvent);
    const MessageChannel = scope.MessageChannel as MessageChannelConstructorLike;
    const channel = new MessageChannel();
    const received: unknown[] = [];
    channel.port2.onmessage = (event) => {
      received.push(messageData(event));
    };
    channel.port1.postMessage("worker");
    await flush();
    expect(received).toEqual(["worker"]);
  });
});

describe("BroadcastChannel behavior", () => {
  it("delivers to a same-origin same-name peer, never to itself or another name", async () => {
    const BroadcastChannel = createBroadcastChannel();
    const sender = new BroadcastChannel("room");
    const peer = new BroadcastChannel("room");
    const otherName = new BroadcastChannel("other");
    const received: unknown[] = [];
    let selfDelivered = 0;
    let otherNameDelivered = 0;
    sender.onmessage = () => {
      selfDelivered++;
    };
    peer.onmessage = (event) => {
      received.push(messageData(event));
    };
    otherName.onmessage = () => {
      otherNameDelivered++;
    };

    sender.postMessage({ n: 1 });
    await flush();
    expect(received).toEqual([{ n: 1 }]);
    expect(selfDelivered).toBe(0);
    expect(otherNameDelivered).toBe(0);
  });

  it("does not cross origins, including distinct opaque origins", async () => {
    let origin = "https://page.test";
    const BroadcastChannel = createBroadcastChannel(() => ({ origin, opaqueOriginId: "" }));
    const sender = new BroadcastChannel("room");
    const received: unknown[] = [];
    sender.onmessage = (event) => {
      received.push(messageData(event));
    };

    origin = "https://other.test";
    const crossOrigin = new BroadcastChannel("room");
    crossOrigin.onmessage = () => {
      received.push("cross-origin");
    };
    sender.postMessage("one");
    await flush();
    expect(received).toEqual([]);

    let opaqueId = "document-one";
    const OpaqueChannel = createBroadcastChannel(() => ({ origin: "", opaqueOriginId: opaqueId }));
    const firstDocument = new OpaqueChannel("room");
    opaqueId = "document-two";
    const secondDocument = new OpaqueChannel("room");
    const opaqueReceived: unknown[] = [];
    firstDocument.onmessage = (event) => {
      opaqueReceived.push(messageData(event));
    };
    secondDocument.postMessage("two");
    await flush();
    expect(opaqueReceived).toEqual([]);

    // The same opaque document still shares a bucket.
    const sameDocument = new OpaqueChannel("room");
    sameDocument.onmessage = (event) => {
      opaqueReceived.push(messageData(event));
    };
    secondDocument.postMessage("three");
    await flush();
    expect(opaqueReceived).toEqual(["three"]);
  });

  it("supports subclassing and suppresses delivery through a disconnected owner iframe", async () => {
    const BroadcastChannel = createBroadcastChannel();
    class FrameBroadcastChannel extends BroadcastChannel {}
    const connected = new FrameBroadcastChannel("room");
    const disconnected = new FrameBroadcastChannel("room");
    Object.defineProperty(disconnected, "__ksOwnerIframe", {
      value: { isConnected: false },
      configurable: true,
    });

    const connectedReceived: unknown[] = [];
    let disconnectedReceived = 0;
    connected.onmessage = (event) => {
      connectedReceived.push(messageData(event));
    };
    disconnected.onmessage = () => {
      disconnectedReceived++;
    };

    connected.postMessage("from-connected");
    await flush();
    expect(connectedReceived).toEqual([]);
    expect(disconnectedReceived).toBe(0);

    disconnected.postMessage("from-disconnected");
    await flush();
    expect(connectedReceived).toEqual([]);
    expect(disconnectedReceived).toBe(0);
  });

  it("preserves undefined message data across MessagePort delivery", async () => {
    const { MessageChannel } = install();
    const channel = new MessageChannel();
    const received: unknown[] = [];
    channel.port2.onmessage = (event) => {
      received.push(messageData(event));
    };
    channel.port1.postMessage(undefined);
    channel.port1.postMessage(null);
    await flush();
    expect(received).toHaveLength(2);
    expect(received[0]).toBeUndefined();
    expect(received[1]).toBeNull();
  });
});

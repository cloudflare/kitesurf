// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL conformance, brand checks and behavior for MessageChannel and MessagePort.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface PortLike extends EventTarget {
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

interface ConstructorLike<T> extends Function {
  new (...args: unknown[]): T;
  prototype: T;
  name: string;
  length: number;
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
  structuredClone: (value: unknown, options?: { transfer: ArrayBuffer[] }) =>
    structuredClone(value, options),
});

const install = (): {
  MessageChannel: ConstructorLike<ChannelLike>;
  MessagePort: ConstructorLike<PortLike>;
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
    MessageChannel: scope.MessageChannel as ConstructorLike<ChannelLike>,
    MessagePort: scope.MessagePort as ConstructorLike<PortLike>,
  };
};

const flush = async (turns = 3): Promise<void> => {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => {
      setTimeout(resolve, 0);
    });
  }
};

const field = (target: unknown, key: string): unknown => Reflect.get(target as object, key);

function expectAccessor(holder: object, key: string, readWrite: boolean): void {
  const descriptor = Reflect.getOwnPropertyDescriptor(holder, key);
  expect(typeof descriptor?.get).toBe("function");
  if (readWrite) expect(typeof descriptor?.set).toBe("function");
  else expect(descriptor?.set).toBeUndefined();
  expect(descriptor?.enumerable).toBe(true);
  expect(descriptor?.configurable).toBe(true);
}

describe("MessageChannel WebIDL and behavior", () => {
  it("publishes interface identity, enumerable members and brand checks", () => {
    const { MessageChannel, MessagePort } = install();
    expect(MessageChannel.name).toBe("MessageChannel");
    expect(MessageChannel.length).toBe(0);
    expect(Object.getPrototypeOf(MessageChannel)).toBe(Function.prototype);
    expect(Object.prototype.toString.call(MessageChannel.prototype)).toBe(
      "[object MessageChannel]",
    );
    expectAccessor(MessageChannel.prototype, "port1", false);
    expectAccessor(MessageChannel.prototype, "port2", false);
    const channel = new MessageChannel();
    expect(Object.hasOwn(channel, "port1")).toBe(false);
    expect(channel.port1).toBeInstanceOf(MessagePort);
    expect(channel.port2).toBeInstanceOf(MessagePort);
    expect(MessagePort.name).toBe("MessagePort");
    expect(MessagePort.length).toBe(0);
    expect(Object.getPrototypeOf(MessagePort)).toBe(EventTarget);
    expect(Object.prototype.toString.call(MessagePort.prototype)).toBe("[object MessagePort]");
    for (const key of ["onmessage", "onmessageerror", "onclose"] as const) {
      expectAccessor(MessagePort.prototype, key, true);
    }
    for (const [key, arity] of [
      ["postMessage", 1],
      ["start", 0],
      ["close", 0],
    ] as const) {
      const descriptor = Reflect.getOwnPropertyDescriptor(MessagePort.prototype, key);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.value?.length).toBe(arity);
    }
    expect(() => new MessagePort()).toThrow(TypeError);
    expect(() => Reflect.get(MessageChannel.prototype, "port1")).toThrow(TypeError);
    expect(() => Reflect.get(MessagePort.prototype, "onmessage")).toThrow(TypeError);
    expect(() => MessagePort.prototype.postMessage.call({}, "x")).toThrow(TypeError);
  });

  it("installs non-enumerable globals and round-trips messages, ports and buffers", async () => {
    const scope = createScope();
    pageModule.installMessageChannel(scope, () => MessageEvent);
    for (const key of ["MessageChannel", "MessagePort"] as const) {
      expect(Reflect.getOwnPropertyDescriptor(scope, key)?.enumerable).toBe(false);
    }
    const MessageChannel = scope.MessageChannel as ConstructorLike<ChannelLike>;
    const channel = new MessageChannel();
    const other = new MessageChannel();
    const received: Array<{ data: unknown; ports: unknown[] }> = [];
    channel.port2.onmessage = (event) => {
      const ports = field(event, "ports");
      received.push({
        data: field(event, "data"),
        ports: Array.isArray(ports) ? ports : [],
      });
    };
    channel.port1.postMessage({ hello: "world" });
    channel.port1.postMessage("transfer", [other.port1]);
    const buffer = new ArrayBuffer(8);
    channel.port1.postMessage(buffer, [buffer]);
    channel.port1.postMessage(undefined);
    await flush();
    expect(received[0]?.data).toEqual({ hello: "world" });
    expect(received[1]?.data).toBe("transfer");
    expect(buffer.byteLength).toBe(0);
    expect((received[2]?.data as ArrayBuffer).byteLength).toBe(8);
    expect(received[3]?.data).toBeUndefined();
    const handedPort = received[1]?.ports[0] as PortLike | undefined;
    expect(handedPort).toBeDefined();
    const replies: unknown[] = [];
    other.port2.onmessage = (event) => {
      replies.push(field(event, "data"));
    };
    handedPort?.postMessage("back");
    await flush();
    expect(replies).toEqual(["back"]);
  });

  it("suppresses delivery from a disconnected owner iframe and closes peers", async () => {
    const { MessageChannel } = install();
    class FrameMessageChannel extends MessageChannel {
      constructor() {
        super();
        const owner = { isConnected: false };
        for (const port of [Reflect.get(this, "port1"), Reflect.get(this, "port2")]) {
          Object.defineProperty(port, "__ksOwnerIframe", { value: owner, configurable: true });
        }
      }
    }
    const frame = new FrameMessageChannel();
    let delivered = 0;
    frame.port2.onmessage = () => {
      delivered++;
    };
    frame.port1.postMessage("dropped");
    await flush();
    expect(delivered).toBe(0);
    const open = new MessageChannel();
    let closed = 0;
    open.port2.onclose = () => {
      closed++;
    };
    open.port1.close();
    await flush();
    expect(closed).toBe(1);
  });
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Track 12: WebSocket facade WebIDL, constructor, close, send, and handshake compliance.
// The page-script modules load through vi.importActual: engine's tsconfig must not type-check them.

import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const SOCKET_URL = "ws://example.test/socket";

interface FetchCall {
  url: string;
  init: RequestInit;
}

let installWebSocketFacade: () => void;
let WebSocketCtor: any;
let CloseEventCtor: any;
let EventCtor: any;

type FetchPlan = (call: FetchCall) => Response | Promise<Response>;
let fetchPlan: FetchPlan = () => new Promise<Response>(() => {});

function resetFetch(): void {
  fetchPlan = () => new Promise<Response>(() => {});
}

function recordFetch(): FetchCall[] {
  const calls: FetchCall[] = [];
  fetchPlan = (call) => {
    calls.push(call);
    return new Promise<Response>(() => {});
  };
  return calls;
}

function firstCall(calls: FetchCall[]): FetchCall {
  const call = calls[0];
  if (!call) throw new Error("expected a fetch call");
  return call;
}

function headerOf(call: FetchCall, name = "Sec-WebSocket-Protocol"): string | null {
  const headers = call.init.headers as Record<string, string> | undefined;
  return headers?.[name] ?? null;
}

function makePair(): { server: WebSocket; client: WebSocket } {
  const pair = new WebSocketPair();
  return { server: pair[0], client: pair[1] };
}

function upgradeResponse(client: WebSocket, headers: Record<string, string> = {}): Response {
  return new Response(null, { status: 101, webSocket: client, headers });
}

function nextEvent(target: any, type: string): Promise<any> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no ${type} event`)), 2000);
    const listener = (event: unknown): void => {
      clearTimeout(timer);
      target.removeEventListener(type, listener);
      resolve(event);
    };
    target.addEventListener(type, listener);
  });
}

function collectMessages(target: any, count: number): Promise<any[]> {
  return new Promise((resolve, reject) => {
    const seen: any[] = [];
    const timer = setTimeout(() => reject(new Error("missing messages")), 2000);
    const listener = (event: unknown): void => {
      seen.push(event);
      if (seen.length < count) return;
      clearTimeout(timer);
      target.removeEventListener("message", listener);
      resolve(seen);
    };
    target.addEventListener("message", listener);
  });
}

function only<T>(items: T[]): T {
  const first = items[0];
  if (first === undefined) throw new Error("expected one item");
  return first;
}

function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function newWebSocketPending(url = SOCKET_URL): any {
  resetFetch();
  return new WebSocketCtor(url);
}

async function openSocket(protocols?: unknown): Promise<{ ws: any; server: WebSocket }> {
  const { server, client } = makePair();
  fetchPlan = () => upgradeResponse(client);
  const ws =
    protocols === undefined
      ? new WebSocketCtor(SOCKET_URL)
      : new WebSocketCtor(SOCKET_URL, protocols);
  await nextEvent(ws, "open");
  server.accept();
  return { ws, server };
}

function descriptor(holder: object, name: string): PropertyDescriptor {
  const desc = Object.getOwnPropertyDescriptor(holder, name);
  if (!desc) throw new Error(`missing property ${name}`);
  return desc;
}

function thrown(run: () => unknown): unknown {
  try {
    run();
  } catch (error) {
    return error;
  }
  throw new Error("expected a throw");
}

function expectDomException(run: () => unknown, name: string): void {
  const error = thrown(run);
  expect(error).toBeInstanceOf(DOMException);
  expect((error as DOMException).name).toBe(name);
}

function setDocumentBase(baseURI: string): void {
  (globalThis as any).document = { baseURI };
}

beforeAll(async () => {
  const stateModule = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const websocketModule = (await vi.importActual("../../page-script/src/websocket.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;

  // Engine-created events use the shim classes, and the shim EventTarget only dispatches those.
  stateModule.ksEventCtors.Event = shimEvents.KsEvent;
  stateModule.ksEventCtors.MessageEvent = shimEvents.KsMessageEvent;
  EventCtor = shimEvents.KsEvent;
  // installGlobals swaps in the shim's EventTarget before page JS runs.
  Object.defineProperty(globalThis, "EventTarget", {
    value: shimNodes.KsEventTarget,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  globalThis.fetch = ((input: any, init?: any) => {
    const call: FetchCall = { url: String(input), init: (init ?? {}) as RequestInit };
    return Promise.resolve(fetchPlan(call));
  }) as typeof fetch;

  installWebSocketFacade = websocketModule.installWebSocketFacade;
  installWebSocketFacade();
  WebSocketCtor = (globalThis as any).WebSocket;
  CloseEventCtor = (globalThis as any).CloseEvent;
});

afterEach(() => {
  resetFetch();
  delete (globalThis as any).document;
});

describe("WebIDL interface shape", () => {
  it("exposes the exact constructor identity", () => {
    expect(WebSocketCtor.name).toBe("WebSocket");
    expect(WebSocketCtor.length).toBe(1);
    expect(Object.getPrototypeOf(WebSocketCtor)).toBe((globalThis as any).EventTarget);
    expect(Object.getPrototypeOf(WebSocketCtor.prototype)).toBe(
      (globalThis as any).EventTarget.prototype,
    );
    expect(Object.prototype.toString.call(WebSocketCtor.prototype)).toBe("[object WebSocket]");
  });

  it("defines the ready state constants on the interface and prototype", () => {
    const constants: Record<string, number> = { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 };
    for (const [name, value] of Object.entries(constants)) {
      for (const holder of [WebSocketCtor, WebSocketCtor.prototype]) {
        expect(descriptor(holder, name)).toEqual({
          value,
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
    }
  });

  it("exposes own enumerable accessors for every attribute", () => {
    for (const name of ["url", "readyState", "bufferedAmount", "extensions", "protocol"]) {
      const desc = descriptor(WebSocketCtor.prototype, name);
      expect(typeof desc.get).toBe("function");
      expect(desc.set).toBeUndefined();
      expect(desc.enumerable).toBe(true);
      expect(desc.configurable).toBe(true);
    }
    for (const name of ["binaryType", "onopen", "onerror", "onclose", "onmessage"]) {
      const desc = descriptor(WebSocketCtor.prototype, name);
      expect(typeof desc.get).toBe("function");
      expect(typeof desc.set).toBe("function");
      expect(desc.enumerable).toBe(true);
      expect(desc.configurable).toBe(true);
    }
  });

  it("keeps methods enumerable and EventTarget members inherited", () => {
    const close = descriptor(WebSocketCtor.prototype, "close");
    expect(typeof close.value).toBe("function");
    expect(close.value.length).toBe(0);
    expect(close.enumerable).toBe(true);
    const send = descriptor(WebSocketCtor.prototype, "send");
    expect(typeof send.value).toBe("function");
    expect(send.value.length).toBe(1);
    expect(send.enumerable).toBe(true);
    for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"]) {
      expect(Object.getOwnPropertyDescriptor(WebSocketCtor.prototype, name)).toBeUndefined();
      expect(typeof descriptor((globalThis as any).EventTarget.prototype, name).value).toBe(
        "function",
      );
    }
  });

  it("stores instance state outside the object", () => {
    const ws = newWebSocketPending();
    expect(Object.getOwnPropertyNames(ws)).toEqual([]);
    expect(Object.keys(ws)).toEqual([]);
  });

  it("installs a real CloseEvent interface", () => {
    expect(CloseEventCtor.name).toBe("CloseEvent");
    expect(CloseEventCtor.length).toBe(1);
    expect(Object.getPrototypeOf(CloseEventCtor)).toBe(EventCtor);
    expect(Object.getPrototypeOf(CloseEventCtor.prototype)).toBe(EventCtor.prototype);
    expect(Object.prototype.toString.call(CloseEventCtor.prototype)).toBe("[object CloseEvent]");
    for (const name of ["wasClean", "code", "reason"]) {
      const desc = descriptor(CloseEventCtor.prototype, name);
      expect(typeof desc.get).toBe("function");
      expect(desc.set).toBeUndefined();
      expect(desc.enumerable).toBe(true);
      expect(desc.configurable).toBe(true);
    }
    const plain = new CloseEventCtor("close");
    expect(plain.wasClean).toBe(false);
    expect(plain.code).toBe(0);
    expect(plain.reason).toBe("");
    const full = new CloseEventCtor("close", { wasClean: true, code: 1000, reason: "bye" });
    expect(full.wasClean).toBe(true);
    expect(full.code).toBe(1000);
    expect(full.reason).toBe("bye");
    expect(Object.prototype.toString.call(full)).toBe("[object CloseEvent]");
  });

  it("requires a CloseEvent type argument", () => {
    expect(() => new CloseEventCtor()).toThrow(TypeError);
  });

  it("keeps CloseEvent attributes immutable", () => {
    const event = new CloseEventCtor("close", { wasClean: false });
    try {
      event.wasClean = true;
    } catch {}
    expect(event.wasClean).toBe(false);
    const desc = descriptor(CloseEventCtor.prototype, "wasClean");
    try {
      expect(delete CloseEventCtor.prototype.wasClean).toBe(true);
      expect(CloseEventCtor.prototype.wasClean).toBeUndefined();
    } finally {
      Object.defineProperty(CloseEventCtor.prototype, "wasClean", desc);
    }
  });
});

describe("constructor validation", () => {
  it("requires a url", () => {
    expect(() => new WebSocketCtor()).toThrow(TypeError);
  });

  it("resolves a relative url and rewrites the scheme", () => {
    setDocumentBase("https://example.test/dir/page.html");
    expect(newWebSocketPending("socket").url).toBe("wss://example.test/dir/socket");
    setDocumentBase("http://example.test/dir/page.html");
    expect(newWebSocketPending("/socket").url).toBe("ws://example.test/socket");
  });

  it.each([
    "http://[",
    "ftp://example.test/socket",
    "javascript:alert(1)",
    "ws://example.test/socket#frag",
    "ws://example.test/socket#",
  ])("rejects %s with a SyntaxError", (url) => {
    expectDomException(() => new WebSocketCtor(url), "SyntaxError");
  });

  it("sends the requested subprotocols in order", () => {
    const calls = recordFetch();
    new WebSocketCtor(SOCKET_URL, "chat");
    new WebSocketCtor(SOCKET_URL, ["chat", "superchat"]);
    expect(headerOf(firstCall(calls))).toBe("chat");
    expect(headerOf(calls[1] ?? firstCall(calls))).toBe("chat, superchat");
  });

  it.each(["", "\u0001", "\u007f", "a b", "a,b"])("rejects subprotocol %j", (protocol) => {
    expectDomException(() => new WebSocketCtor(SOCKET_URL, protocol), "SyntaxError");
  });

  it("rejects duplicated subprotocols", () => {
    expectDomException(() => new WebSocketCtor(SOCKET_URL, ["chat", "chat"]), "SyntaxError");
  });
});

describe("close validation", () => {
  it.each([0, 999, 1001, 1005, 1006, 2999, 5000])("rejects close code %i", async (code) => {
    const { ws } = await openSocket();
    expectDomException(() => ws.close(code), "InvalidAccessError");
    ws.close(1000);
  });

  it("validates the code even after the socket is closing", async () => {
    const { ws } = await openSocket();
    ws.close(1000);
    expect(ws.readyState).toBe(2);
    expectDomException(() => ws.close(1005), "InvalidAccessError");
  });

  it.each([1000, 3000, 4999])("accepts close code %i", async (code) => {
    const { ws } = await openSocket();
    expect(() => ws.close(code)).not.toThrow();
    expect(ws.readyState).toBe(2);
  });

  it("bounds the reason by UTF-8 bytes", async () => {
    const first = await openSocket();
    expect(() => first.ws.close(1000, "a".repeat(123))).not.toThrow();
    const second = await openSocket();
    expectDomException(() => second.ws.close(1000, "a".repeat(124)), "SyntaxError");
    const third = await openSocket();
    expect(() => third.ws.close(1000, "\u20ac".repeat(41))).not.toThrow();
    const fourth = await openSocket();
    expectDomException(() => fourth.ws.close(1000, "\u20ac".repeat(42)), "SyntaxError");
  });

  it("closes a CONNECTING socket abnormally and aborts the upgrade", async () => {
    let aborted = false;
    fetchPlan = (call) =>
      new Promise<Response>((_resolve, reject) => {
        const signal = call.init.signal;
        if (!signal) return;
        signal.addEventListener("abort", () => {
          aborted = true;
          reject(new DOMException("aborted", "AbortError"));
        });
      });
    const ws = new WebSocketCtor(SOCKET_URL);
    const closed = nextEvent(ws, "close");
    ws.close(1000, "bye");
    expect(ws.readyState).toBe(2);
    const event = await closed;
    expect(aborted).toBe(true);
    expect(event).toBeInstanceOf(CloseEventCtor);
    expect(event.wasClean).toBe(false);
    expect(event.code).toBe(1006);
    expect(ws.readyState).toBe(3);
  });
});

describe("send validation and bufferedAmount", () => {
  it("requires data", async () => {
    const { ws } = await openSocket();
    expect(() => ws.send()).toThrow(TypeError);
  });

  it("rejects send while CONNECTING", () => {
    const ws = newWebSocketPending();
    expectDomException(() => ws.send("hi"), "InvalidStateError");
  });

  it("counts UTF-8 and binary payload bytes and drains them", async () => {
    const { ws } = await openSocket();
    expect(ws.bufferedAmount).toBe(0);
    ws.send("\u00a5\u00a5\u00a5\u00a5\u00a5\u00a5");
    expect(ws.bufferedAmount).toBe(12);
    ws.send(new ArrayBuffer(10));
    expect(ws.bufferedAmount).toBe(22);
    ws.send(new Uint8Array([1, 2, 3]));
    expect(ws.bufferedAmount).toBe(25);
    ws.send(new Blob(["abcd"]));
    expect(ws.bufferedAmount).toBe(29);
    await settle();
    expect(ws.bufferedAmount).toBe(0);
  });

  it("keeps counting bytes sent after close", async () => {
    const { ws } = await openSocket();
    ws.close(1000);
    ws.send("hi");
    expect(ws.bufferedAmount).toBe(2);
  });
});

describe("binaryType and message delivery", () => {
  it("defaults to blob and ignores invalid binary types", async () => {
    const { ws } = await openSocket();
    expect(ws.binaryType).toBe("blob");
    ws.binaryType = "arraybuffer";
    expect(ws.binaryType).toBe("arraybuffer");
    ws.binaryType = "invalid";
    expect(ws.binaryType).toBe("arraybuffer");
  });

  it("delivers text with the serialized origin", async () => {
    const { ws, server } = await openSocket();
    const received = collectMessages(ws, 1);
    server.send("hello");
    const message = only(await received);
    expect(message.data).toBe("hello");
    expect(message.origin).toBe("ws://example.test");
  });

  it("delivers binary as ArrayBuffer or Blob per binaryType", async () => {
    const { ws, server } = await openSocket();
    ws.binaryType = "arraybuffer";
    const asBuffer = collectMessages(ws, 1);
    server.send(new Uint8Array([1, 2, 3]).buffer);
    const bufferMessage = only(await asBuffer);
    expect(bufferMessage.data).toBeInstanceOf(ArrayBuffer);
    expect(Array.from(new Uint8Array(bufferMessage.data as ArrayBuffer))).toEqual([1, 2, 3]);

    ws.binaryType = "blob";
    const asBlob = collectMessages(ws, 1);
    server.send(new Uint8Array([4, 5]).buffer);
    const blobMessage = only(await asBlob);
    expect(blobMessage.data).toBeInstanceOf(Blob);
    const bytes = new Uint8Array(await (blobMessage.data as Blob).arrayBuffer());
    expect(Array.from(bytes)).toEqual([4, 5]);
  });
});

describe("handshake subprotocols and brand checks", () => {
  it("records the negotiated subprotocol and extensions", async () => {
    const { client } = makePair();
    fetchPlan = () =>
      upgradeResponse(client, {
        "sec-websocket-protocol": "chat",
        "sec-websocket-extensions": "permessage-deflate",
      });
    const ws = new WebSocketCtor(SOCKET_URL, ["chat", "superchat"]);
    await nextEvent(ws, "open");
    expect(ws.protocol).toBe("chat");
    expect(ws.extensions).toBe("permessage-deflate");
  });

  it("fails when the server omits the requested subprotocol", async () => {
    const { client } = makePair();
    fetchPlan = () => upgradeResponse(client);
    const ws = new WebSocketCtor(SOCKET_URL, "foobar");
    const errors: unknown[] = [];
    ws.addEventListener("error", (event: unknown) => errors.push(event));
    const event = await nextEvent(ws, "close");
    expect(errors).toHaveLength(1);
    expect(event.wasClean).toBe(false);
    expect(event.code).toBe(1006);
  });

  it("fails when the server selects an unrequested subprotocol", async () => {
    const { client } = makePair();
    fetchPlan = () => upgradeResponse(client, { "sec-websocket-protocol": "surprise" });
    const ws = new WebSocketCtor(SOCKET_URL);
    const event = await nextEvent(ws, "close");
    expect(event.wasClean).toBe(false);
    expect(event.code).toBe(1006);
  });

  it("brand-checks every prototype member", () => {
    const proto = WebSocketCtor.prototype;
    expect(() => proto.url).toThrow(TypeError);
    expect(() => proto.readyState).toThrow(TypeError);
    expect(() => proto.bufferedAmount).toThrow(TypeError);
    expect(() => proto.extensions).toThrow(TypeError);
    expect(() => proto.protocol).toThrow(TypeError);
    expect(() => {
      proto.binaryType = "blob";
    }).toThrow(TypeError);
    expect(() => {
      proto.onopen = null;
    }).toThrow(TypeError);
    expect(() => proto.send("x")).toThrow(TypeError);
    expect(() => proto.close()).toThrow(TypeError);
    expect(() => WebSocketCtor.prototype.send.call({}, "x")).toThrow(TypeError);
  });

  it("fires handlers and listeners in registration order", async () => {
    const { client } = makePair();
    let deliver: ((response: Response) => void) | undefined;
    fetchPlan = () =>
      new Promise<Response>((resolve) => {
        deliver = resolve;
      });
    const ws = new WebSocketCtor(SOCKET_URL);
    const order: string[] = [];
    ws.onopen = () => order.push("handler");
    ws.addEventListener("open", () => order.push("listener"));
    ws.addEventListener("open", () => order.push("once"), { once: true });
    ws.addEventListener("open", { handleEvent: () => order.push("object") });
    const opened = nextEvent(ws, "open");
    deliver?.(upgradeResponse(client));
    await opened;
    expect(order).toEqual(["handler", "listener", "once", "object"]);
    ws.dispatchEvent(new EventCtor("open"));
    expect(order.filter((entry) => entry === "once")).toHaveLength(1);
  });
});

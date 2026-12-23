// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebSocket constructor, close, send and handshake compliance beyond ws-sri-compat.

import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const SOCKET_URL = "ws://example.test/socket";

interface FetchCall {
  url: string;
  init: RequestInit;
}

interface WsLike {
  readonly url: string;
  readyState: number;
  binaryType: string;
  bufferedAmount: number;
  extensions: string;
  protocol: string;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: Event) => void) | null;
  onerror: ((event: Event) => void) | null;
  onclose: ((event: Event) => void) | null;
  send(data?: unknown): void;
  close(code?: unknown, reason?: unknown): void;
  addEventListener(type: string, listener: (event: Event) => void): void;
  removeEventListener(type: string, listener: (event: Event) => void): void;
}

interface WsConstructor extends Function {
  new (url?: unknown, protocols?: unknown): WsLike;
  readonly prototype: WsLike;
  readonly name: string;
}

interface MessageEventLike extends Event {
  data: unknown;
  origin: string;
}

interface WsModule {
  installWebSocketFacade(): void;
}

interface StateModule {
  ksEventCtors: { Event?: unknown; MessageEvent?: unknown };
}

let installWebSocketFacade: () => void;
let WebSocketCtor: WsConstructor;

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

function nextEvent(target: WsLike, type: string): Promise<Event> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no ${type} event`)), 2000);
    const listener = (event: Event): void => {
      clearTimeout(timer);
      target.removeEventListener(type, listener);
      resolve(event);
    };
    target.addEventListener(type, listener);
  });
}

function collectMessages(target: WsLike, count: number): Promise<MessageEventLike[]> {
  return new Promise((resolve, reject) => {
    const seen: MessageEventLike[] = [];
    const timer = setTimeout(() => reject(new Error("missing messages")), 2000);
    const listener = (event: Event): void => {
      seen.push(event as MessageEventLike);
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

function newWebSocketPending(url = SOCKET_URL): WsLike {
  resetFetch();
  return new WebSocketCtor(url);
}

async function openSocket(protocols?: unknown): Promise<{ ws: WsLike; server: WebSocket }> {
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
  Object.defineProperty(globalThis, "document", {
    value: { baseURI },
    configurable: true,
    writable: true,
  });
}

beforeAll(async () => {
  const stateModule = (await vi.importActual("../../page-script/src/state.ts")) as StateModule;
  const websocketModule = (await vi.importActual("../../page-script/src/websocket.ts")) as WsModule;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as {
    KsEvent: unknown;
    KsMessageEvent: unknown;
  };
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as {
    KsEventTarget: typeof EventTarget;
  };
  stateModule.ksEventCtors.Event = shimEvents.KsEvent;
  stateModule.ksEventCtors.MessageEvent = shimEvents.KsMessageEvent;
  Object.defineProperty(globalThis, "EventTarget", {
    value: shimNodes.KsEventTarget,
    writable: true,
    configurable: true,
  });
  globalThis.fetch = ((input: unknown, init?: RequestInit) => {
    const call: FetchCall = { url: String(input), init: (init ?? {}) as RequestInit };
    return Promise.resolve(fetchPlan(call));
  }) as typeof fetch;
  installWebSocketFacade = websocketModule.installWebSocketFacade;
  installWebSocketFacade();
  const installed: unknown = Reflect.get(globalThis, "WebSocket");
  if (typeof installed !== "function") throw new Error("WebSocket facade was not installed");
  WebSocketCtor = installed as WsConstructor;
});

afterEach(() => {
  resetFetch();
  Reflect.deleteProperty(globalThis, "document");
});

describe("constructor validation", () => {
  it("requires a url and resolves relative urls with scheme rewrites", () => {
    expect(() => new WebSocketCtor()).toThrow(TypeError);
    setDocumentBase("https://example.test/dir/page.html");
    expect(newWebSocketPending("socket").url).toBe("wss://example.test/dir/socket");
    setDocumentBase("http://example.test/dir/page.html");
    expect(newWebSocketPending("/socket").url).toBe("ws://example.test/socket");
  });

  it("rejects invalid urls with SyntaxError", () => {
    for (const url of [
      "http://[",
      "ftp://example.test/socket",
      "javascript:alert(1)",
      "ws://example.test/socket#frag",
      "ws://example.test/socket#",
    ]) {
      expectDomException(() => new WebSocketCtor(url), "SyntaxError");
    }
  });

  it("sends requested subprotocols and rejects invalid or duplicated ones", () => {
    const calls = recordFetch();
    new WebSocketCtor(SOCKET_URL, "chat");
    new WebSocketCtor(SOCKET_URL, ["chat", "superchat"]);
    expect(headerOf(calls[0] ?? { url: "", init: {} })).toBe("chat");
    expect(headerOf(calls[1] ?? { url: "", init: {} })).toBe("chat, superchat");
    for (const protocol of ["", "\u0001", "\u007f", "a b", "a,b"]) {
      expectDomException(() => new WebSocketCtor(SOCKET_URL, protocol), "SyntaxError");
    }
    expectDomException(() => new WebSocketCtor(SOCKET_URL, ["chat", "chat"]), "SyntaxError");
  });
});

describe("close validation", () => {
  it("validates close codes before the ready state short-circuit", async () => {
    const { ws } = await openSocket();
    for (const code of [0, 999, 1001, 1005, 1006, 2999, 5000]) {
      expectDomException(() => ws.close(code), "InvalidAccessError");
    }
    ws.close(1000);
    expect(ws.readyState).toBe(2);
    expectDomException(() => ws.close(1005), "InvalidAccessError");
    for (const code of [1000, 3000, 4999]) {
      const open = await openSocket();
      expect(() => open.ws.close(code)).not.toThrow();
      expect(open.ws.readyState).toBe(2);
    }
  });

  it("bounds the reason by UTF-8 bytes", async () => {
    for (const [reason, ok] of [
      ["a".repeat(123), true],
      ["a".repeat(124), false],
      ["\u20ac".repeat(41), true],
      ["\u20ac".repeat(42), false],
    ] as const) {
      const { ws } = await openSocket();
      if (ok) expect(() => ws.close(1000, reason)).not.toThrow();
      else expectDomException(() => ws.close(1000, reason), "SyntaxError");
    }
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
    expect((event as { wasClean?: boolean }).wasClean).toBe(false);
    expect((event as { code?: number }).code).toBe(1006);
    expect(ws.readyState).toBe(3);
  });
});

describe("send validation and bufferedAmount", () => {
  it("requires data and rejects send while CONNECTING", async () => {
    const { ws } = await openSocket();
    expect(() => ws.send()).toThrow(TypeError);
    const pending = newWebSocketPending();
    expectDomException(() => pending.send("hi"), "InvalidStateError");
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
    ws.close(1000);
    ws.send("hi");
    expect(ws.bufferedAmount).toBe(2);
  });
});

describe("binaryType and message delivery", () => {
  it("defaults to blob, ignores invalid binary types and delivers text with origin", async () => {
    const { ws, server } = await openSocket();
    expect(ws.binaryType).toBe("blob");
    ws.binaryType = "arraybuffer";
    expect(ws.binaryType).toBe("arraybuffer");
    ws.binaryType = "invalid";
    expect(ws.binaryType).toBe("arraybuffer");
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
    expect(Array.from(new Uint8Array(await (blobMessage.data as Blob).arrayBuffer()))).toEqual([
      4, 5,
    ]);
  });
});

describe("handshake subprotocols", () => {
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

  it("fails when the handshake subprotocol is omitted or unrequested", async () => {
    const omitted = makePair();
    fetchPlan = () => upgradeResponse(omitted.client);
    const ws = new WebSocketCtor(SOCKET_URL, "foobar");
    const errors: unknown[] = [];
    ws.addEventListener("error", (event: Event) => errors.push(event));
    const event = await nextEvent(ws, "close");
    expect(errors).toHaveLength(1);
    expect((event as { wasClean?: boolean }).wasClean).toBe(false);
    expect((event as { code?: number }).code).toBe(1006);

    const unrequested = makePair();
    fetchPlan = () => upgradeResponse(unrequested.client, { "sec-websocket-protocol": "surprise" });
    const other = new WebSocketCtor(SOCKET_URL);
    const close = await nextEvent(other, "close");
    expect((close as { wasClean?: boolean }).wasClean).toBe(false);
    expect((close as { code?: number }).code).toBe(1006);
  });
});

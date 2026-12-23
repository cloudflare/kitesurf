// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebSocket blocked-port and hardening compliance. The page-script modules load through
// vi.importActual: engine's tsconfig must not type-check them.

import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const SOCKET_URL = "ws://example.test/socket";

interface FetchCall {
  url: string;
  init: RequestInit;
}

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

let installWebSocketFacade: () => void;
let WebSocketCtor: any;
let isBlockedWebSocketPort: (url: URL) => boolean;
let WEBSOCKET_BAD_PORTS: ReadonlySet<number>;

// The enumerated Fetch §2.9 table (83 entries).
const EXPECTED_BAD_PORTS = [
  0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
  103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
  512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
  995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
  6669, 6679, 6697, 10080,
];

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

beforeAll(async () => {
  const stateModule = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const websocketModule = (await vi.importActual("../../page-script/src/websocket.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;

  // Engine-created events use the shim classes, and the shim EventTarget only dispatches those.
  stateModule.ksEventCtors.Event = shimEvents.KsEvent;
  stateModule.ksEventCtors.MessageEvent = shimEvents.KsMessageEvent;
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
  isBlockedWebSocketPort = websocketModule.isBlockedWebSocketPort;
  WEBSOCKET_BAD_PORTS = websocketModule.WEBSOCKET_BAD_PORTS;
  installWebSocketFacade();
  WebSocketCtor = (globalThis as any).WebSocket;
});

afterEach(() => {
  resetFetch();
});

function only<T>(items: readonly T[]): T {
  expect(items).toHaveLength(1);
  return items[0]!;
}

describe("WebSocket blocked ports", () => {
  it("matches the Fetch §2.9 bad-port table", () => {
    expect(WEBSOCKET_BAD_PORTS.size).toBe(EXPECTED_BAD_PORTS.length);
    expect(Array.from(WEBSOCKET_BAD_PORTS).sort((a, b) => a - b)).toEqual(EXPECTED_BAD_PORTS);
    for (const port of [0, 1, 22, 25, 87, 587, 6000, 6667, 10080]) {
      expect(WEBSOCKET_BAD_PORTS.has(port)).toBe(true);
    }
    for (const port of [80, 443, 8080, 30303]) {
      expect(WEBSOCKET_BAD_PORTS.has(port)).toBe(false);
    }
  });

  it("derives the effective port from the URL", () => {
    expect(isBlockedWebSocketPort(new URL("ws://example.test/"))).toBe(false);
    expect(isBlockedWebSocketPort(new URL("wss://example.test/"))).toBe(false);
    expect(isBlockedWebSocketPort(new URL("ws://example.test:80/"))).toBe(false);
    expect(isBlockedWebSocketPort(new URL("wss://example.test:443/"))).toBe(false);
    expect(isBlockedWebSocketPort(new URL("ws://example.test:87/"))).toBe(true);
    expect(isBlockedWebSocketPort(new URL("wss://example.test:10080/"))).toBe(true);
  });

  it("fails every blocked port asynchronously without calling fetch", async () => {
    for (const port of Array.from(WEBSOCKET_BAD_PORTS)) {
      const calls = recordFetch();
      const ws = new WebSocketCtor(`ws://example.test:${port}/socket`);
      // The constructor must not throw, and the socket must start CONNECTING with its URL.
      expect(ws.readyState).toBe(0);
      expect(ws.url).toBe(`ws://example.test:${port}/socket`);
      let opened = false;
      const errors: unknown[] = [];
      ws.onopen = () => {
        opened = true;
      };
      ws.onerror = (event: unknown) => errors.push(event);
      const event = await nextEvent(ws, "close");
      expect(calls).toHaveLength(0);
      expect(opened).toBe(false);
      expect(errors).toHaveLength(1);
      expect(event.code).toBe(1006);
      expect(event.reason).toBe("");
      expect(event.wasClean).toBe(false);
      expect(ws.readyState).toBe(3);
    }
  });

  it("fails a blocked wss port asynchronously", async () => {
    const calls = recordFetch();
    const ws = new WebSocketCtor("wss://example.test:10080/socket");
    expect(ws.readyState).toBe(0);
    const event = await nextEvent(ws, "close");
    expect(calls).toHaveLength(0);
    expect(event.code).toBe(1006);
    expect(ws.readyState).toBe(3);
  });

  it("suppresses the error when closed before the blocked-port timer fires", async () => {
    const calls = recordFetch();
    const ws = new WebSocketCtor("ws://example.test:6000/socket");
    const errors: unknown[] = [];
    ws.addEventListener("error", (event: unknown) => errors.push(event));
    const closed = nextEvent(ws, "close");
    ws.close();
    expect(ws.readyState).toBe(2);
    const event = await closed;
    expect(calls).toHaveLength(0);
    expect(errors).toHaveLength(0);
    expect(event.code).toBe(1006);
    expect(event.reason).toBe("");
    expect(event.wasClean).toBe(false);
    expect(ws.readyState).toBe(3);
  });

  it.each([80, 443, 8080, 30303])("connects on allowed port %i", async (port) => {
    const { server, client } = makePair();
    const calls: FetchCall[] = [];
    fetchPlan = (call) => {
      calls.push(call);
      return upgradeResponse(client);
    };
    const ws = new WebSocketCtor(`ws://example.test:${port}/socket`);
    await nextEvent(ws, "open");
    expect(calls).toHaveLength(1);
    expect(ws.readyState).toBe(1);
    server.accept();
    ws.close(1000);
  });
});

describe("WebSocket WebIDL hardening", () => {
  it("throws TypeError for Symbol coercions", async () => {
    expect(() => new WebSocketCtor(Symbol("url"))).toThrow(TypeError);
    expect(() => new WebSocketCtor(SOCKET_URL, Symbol("protocol"))).toThrow(TypeError);
    expect(() => new WebSocketCtor(SOCKET_URL, [Symbol("protocol")])).toThrow(TypeError);
    const { ws } = await openSocket();
    expect(() => ws.send(Symbol("data"))).toThrow(TypeError);
    expect(() => {
      ws.binaryType = Symbol("type");
    }).toThrow(TypeError);
    ws.close(1000);
  });

  it("retains non-callable objects on event handler attributes", async () => {
    const { server, client } = makePair();
    fetchPlan = () => upgradeResponse(client);
    const ws = new WebSocketCtor(SOCKET_URL);
    const handlerObject = {};
    ws.onopen = handlerObject;
    // [LegacyTreatNonObjectAsNull]: the object is retained, not nulled.
    expect(ws.onopen).toBe(handlerObject);
    await nextEvent(ws, "open");
    expect(ws.onopen).toBe(handlerObject);
    ws.onopen = 42;
    expect(ws.onopen).toBe(null);
    ws.onopen = handlerObject;
    ws.onopen = null;
    expect(ws.onopen).toBe(null);
    server.accept();
    ws.close(1000);
  });

  it("sanitizes a lone surrogate in the close reason", async () => {
    const { ws, server } = await openSocket();
    const serverClosed = nextEvent(server, "close");
    expect(() => ws.close(1000, "\uD800")).not.toThrow();
    const event = await serverClosed;
    expect(event.code).toBe(1000);
    expect(event.reason).toBe("\uFFFD");
  });

  it("bounds the reason by the sanitized UTF-8 byte length", async () => {
    const first = await openSocket();
    // 41 lone surrogates become 41 U+FFFD code points, exactly 123 UTF-8 bytes.
    expect(() => first.ws.close(1000, "\uD800".repeat(41))).not.toThrow();
    const second = await openSocket();
    expectDomException(() => second.ws.close(1000, "\uD800".repeat(42)), "SyntaxError");
  });

  it("counts a lone surrogate as three buffered bytes and sends U+FFFD", async () => {
    const { ws, server } = await openSocket();
    const received = collectMessages(server, 1);
    ws.send("\uD83D");
    expect(ws.bufferedAmount).toBe(3);
    const message = only(await received);
    expect(message.data).toBe("\uFFFD");
  });

  it("delivers a Blob with an empty type", async () => {
    const { ws, server } = await openSocket();
    ws.binaryType = "blob";
    const received = collectMessages(ws, 1);
    server.send(new Uint8Array([1, 2]).buffer);
    const message = only(await received);
    expect(message.data).toBeInstanceOf(Blob);
    expect((message.data as Blob).type).toBe("");
  });

  it("rejects a comma-separated negotiated subprotocol", async () => {
    const { client } = makePair();
    fetchPlan = () => upgradeResponse(client, { "sec-websocket-protocol": "chat, superchat" });
    const ws = new WebSocketCtor(SOCKET_URL, ["chat", "superchat"]);
    const errors: unknown[] = [];
    ws.addEventListener("error", (event: unknown) => errors.push(event));
    const event = await nextEvent(ws, "close");
    expect(errors).toHaveLength(1);
    expect(event.code).toBe(1006);
    expect(event.wasClean).toBe(false);
    expect(ws.protocol).toBe("");
  });

  it("trims HTTP whitespace around the negotiated subprotocol", async () => {
    const { client } = makePair();
    fetchPlan = () => upgradeResponse(client, { "sec-websocket-protocol": "  chat\t" });
    const ws = new WebSocketCtor(SOCKET_URL, "chat");
    await nextEvent(ws, "open");
    expect(ws.protocol).toBe("chat");
    ws.close(1000);
  });
});

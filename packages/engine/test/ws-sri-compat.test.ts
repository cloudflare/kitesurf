// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebSocket blocked-port and hardening compliance. The page-script modules load through
// vi.importActual: engine's tsconfig must not type-check them.

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../../page-script/src/wasm-glue.js", () =>
  import("./page-script-compat-setup.ts").then((mod) => mod.wasmGlueMock()),
);
vi.mock("../../page-script/src/startup-probe.ts", () =>
  import("./page-script-compat-setup.ts").then((mod) => mod.startupProbeMock()),
);

const SOCKET_URL = "ws://example.test/socket";

type FetchCall = { url: string; init: RequestInit };

type FetchPlan = (call: FetchCall) => Response | Promise<Response>;
let fetchPlan: FetchPlan = () => new Promise<Response>(() => {});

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
type ScriptDescriptor = { src: string; kind: "classic"; integrity: string };
type ScriptResult = { ok: boolean; error?: string };
let scripts: {
  planScripts(input: ScriptDescriptor[]): {
    sourceCache: Map<ScriptDescriptor, Promise<ScriptResult>>;
  };
};
let policy: { setNavigationScriptPolicy(input: Record<string, unknown>): void };
let trusted: { captureTrustedFetch(): void };
let state: { pageUrl: string; documentUrl: string; document: unknown; dom: unknown };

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

function expectDomException(run: () => unknown, name: string): void {
  const error = (() => {
    try {
      run();
    } catch (caught) {
      return caught;
    }
  })();
  expect(error).toBeInstanceOf(DOMException);
  expect((error as DOMException).name).toBe(name);
}

beforeAll(async () => {
  const stateModule = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const websocketModule = (await vi.importActual("../../page-script/src/websocket.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;
  scripts = await vi.importActual("../../page-script/src/scripts.ts");
  policy = await vi.importActual("../../page-script/src/script-policy.ts");
  trusted = await vi.importActual("../../page-script/src/trusted-fetch.ts");
  state = stateModule.state;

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
  installWebSocketFacade();
  WebSocketCtor = (globalThis as any).WebSocket;
  trusted.captureTrustedFetch();
});

beforeEach(() => {
  state.pageUrl = "https://page.test/index.html";
  state.documentUrl = "https://page.test/index.html";
  state.document = null;
  state.dom = null;
  policy.setNavigationScriptPolicy({ cspHeaders: [], cspReportOnlyHeaders: [], metaCsp: [] });
});

afterEach(() => {
  fetchPlan = () => new Promise<Response>(() => {});
});

async function sha256(source: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(source));
  let binary = "";
  for (const byte of new Uint8Array(digest)) binary += String.fromCharCode(byte);
  return "sha256-" + btoa(binary);
}

describe("external script SRI", () => {
  it("matches the observed token and option results", async () => {
    const source = "globalThis.__ksRan = 1;";
    const correct = await sha256(source);
    const wrong = "sha256-" + "A".repeat(43);
    const cases: ReadonlyArray<readonly [string, boolean]> = [
      [correct, true],
      ["sha256-bad!", true],
      [`sha512-bad! ${correct}`, true],
      [`${correct}?\u00e9`, true],
      [wrong, false],
      [`sha512-bad! ${wrong}`, false],
      [`${wrong}?`, false],
      [`${wrong}?\u00e9`, false],
    ];
    const headers = { "content-type": "text/javascript", "x-kitesurf-cors": "clean" };
    for (const [integrity, ok] of cases) {
      fetchPlan = () => new Response(source, { status: 200, headers });
      const script: ScriptDescriptor = { src: "/a.js", kind: "classic", integrity };
      const result = await scripts.planScripts([script]).sourceCache.get(script);
      expect(result?.ok, integrity).toBe(ok);
      if (!ok) expect(result?.error, integrity).toMatch(/integrity/);
    }
  });
});

describe("WebSocket blocked ports", () => {
  it("fails every blocked port asynchronously without calling fetch", async () => {
    for (const url of [
      ...EXPECTED_BAD_PORTS.map((port) => `ws://example.test:${port}/socket`),
      "wss://example.test:10080/socket",
    ]) {
      const calls = recordFetch();
      const ws = new WebSocketCtor(url);
      // The constructor must not throw, and the socket must start CONNECTING with its URL.
      expect(ws.readyState).toBe(0);
      expect(ws.url).toBe(url);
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
});

describe("WebSocket WebIDL hardening", () => {
  it("throws TypeError for Symbol coercions and retains non-callable handler objects", async () => {
    const pair = makePair();
    fetchPlan = () => upgradeResponse(pair.client);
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
    expect(() => new WebSocketCtor(Symbol("url"))).toThrow(TypeError);
    expect(() => new WebSocketCtor(SOCKET_URL, Symbol("protocol"))).toThrow(TypeError);
    expect(() => new WebSocketCtor(SOCKET_URL, [Symbol("protocol")])).toThrow(TypeError);
    expect(() => ws.send(Symbol("data"))).toThrow(TypeError);
    expect(() => {
      ws.binaryType = Symbol("type");
    }).toThrow(TypeError);
    pair.server.accept();
    ws.close(1000);
  });

  it("sanitizes lone surrogates in the close reason and bounds its UTF-8 length", async () => {
    const first = await openSocket();
    const serverClosed = nextEvent(first.server, "close");
    expect(() => first.ws.close(1000, "\uD800")).not.toThrow();
    const event = await serverClosed;
    expect(event.code).toBe(1000);
    expect(event.reason).toBe("\uFFFD");
    const second = await openSocket();
    // 41 lone surrogates become 41 U+FFFD code points, exactly 123 UTF-8 bytes.
    expect(() => second.ws.close(1000, "\uD800".repeat(41))).not.toThrow();
    const third = await openSocket();
    expectDomException(() => third.ws.close(1000, "\uD800".repeat(42)), "SyntaxError");
  });

  it("counts a lone surrogate as three buffered bytes and delivers a Blob with an empty type", async () => {
    const { ws, server } = await openSocket();
    const text = nextEvent(server, "message");
    ws.send("\uD83D");
    expect(ws.bufferedAmount).toBe(3);
    expect((await text).data).toBe("\uFFFD");
    ws.binaryType = "blob";
    const binary = nextEvent(ws, "message");
    server.send(new Uint8Array([1, 2]).buffer);
    const message = await binary;
    expect(message.data).toBeInstanceOf(Blob);
    expect((message.data as Blob).type).toBe("");
  });

  it("rejects comma-separated negotiated subprotocols and trims HTTP whitespace", async () => {
    const bad = makePair();
    fetchPlan = () => upgradeResponse(bad.client, { "sec-websocket-protocol": "chat, superchat" });
    const failed = new WebSocketCtor(SOCKET_URL, ["chat", "superchat"]);
    const errors: unknown[] = [];
    failed.addEventListener("error", (event: unknown) => errors.push(event));
    const closed = await nextEvent(failed, "close");
    expect(errors).toHaveLength(1);
    expect(closed.code).toBe(1006);
    expect(closed.wasClean).toBe(false);
    expect(failed.protocol).toBe("");

    const good = makePair();
    fetchPlan = () => upgradeResponse(good.client, { "sec-websocket-protocol": "  chat\t" });
    const ws = new WebSocketCtor(SOCKET_URL, "chat");
    await nextEvent(ws, "open");
    expect(ws.protocol).toBe("chat");
    ws.close(1000);
  });
});

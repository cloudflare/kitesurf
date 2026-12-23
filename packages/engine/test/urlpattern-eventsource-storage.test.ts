// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// URLPattern's tentative compareComponent/generate, EventSource's argument stringification and
// CORS close, WebStorage quota accounting, and the TextDecoder/TextDecoderStream conformance
// shims. The page-script and dom-shim modules load through vi.importActual: engine's tsconfig
// must not type-check them.

import { beforeAll, describe, expect, it, vi } from "vitest";
import type { LocalStorageOp } from "@kitesurf/jsrpc-types/page-script";

interface UrlPatternInstance {
  readonly protocol: string;
  readonly pathname: string;
  test(input?: unknown, baseURL?: string): boolean;
  exec(
    input?: unknown,
    baseURL?: string,
  ): {
    pathname: { input: string; groups: Record<string, string | undefined> };
  } | null;
  generate(component: string, groups?: unknown): string;
}

interface UrlPatternConstructorLike {
  new (input?: unknown, baseURL?: string): UrlPatternInstance;
  compareComponent(component: string, left: unknown, right: unknown): number;
  readonly length: number;
}

interface UrlPatternModule {
  installUrlPatternShim(targetGlobal: object): void;
}

interface EventSourceInstance {
  readonly url: string;
  readonly readyState: number;
  readonly withCredentials: boolean;
  onerror: ((event: unknown) => void) | null;
  onmessage: ((event: unknown) => void) | null;
  addEventListener(type: string, listener: (event: unknown) => void, options?: unknown): void;
  close(): void;
}

interface EventSourceConstructorLike {
  new (url?: unknown, init?: unknown): EventSourceInstance;
  readonly CONNECTING: number;
  readonly OPEN: number;
  readonly CLOSED: number;
}

interface EventSourceModule {
  installEventSource(): void;
}

interface PageScriptStateModule {
  state: { pageUrl: string; documentOrigin: string };
}

interface StorageAreaLike {
  get(key: string): string | null;
  set(key: string, value: string): void;
  remove(key: string): void;
  clear(): void;
  keys(): string[];
}

interface StorageLike {
  readonly length: number;
  key(index: number): string | null;
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
  clear(): void;
}

interface StorageConstructorLike {
  new (): StorageLike;
  readonly prototype: StorageLike;
  readonly length: number;
}

interface WebStorageModule {
  memoryArea(): StorageAreaLike;
  sharedArea(
    seed: ReadonlyArray<readonly [string, string]>,
    send?: (ops: LocalStorageOp[], seq: number) => void,
  ): StorageAreaLike;
  storageObject(area: StorageAreaLike): StorageLike;
  StorageInterface: StorageConstructorLike;
}

interface TextDecoderLike {
  readonly encoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  decode(input?: unknown, options?: { stream?: boolean }): string;
}

interface TextDecoderConstructorLike {
  new (label?: unknown, options?: unknown): TextDecoderLike;
  readonly prototype: TextDecoderLike;
  readonly length: number;
}

interface TextDecoderStreamLike {
  readonly encoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  readonly readable: ReadableStream<string>;
  readonly writable: WritableStream<Uint8Array>;
}

interface TextDecoderStreamConstructorLike {
  new (label?: unknown, options?: unknown): TextDecoderStreamLike;
  readonly length: number;
}

interface TextEncodingModule {
  installTextEncodingShims(targetGlobal: object): void;
}

const QUOTA_UNITS = 5 * 1024 * 1024;

// Captured before the shims replace them: the negative controls compare against the native
// decoder, and the reconnect tests must not go through the spy installed below.
const realSetTimeout = globalThis.setTimeout;

// The native decoder, captured before the shim replaces the global: the negative controls
// compare against it.
let NativeTextDecoder: TextDecoderConstructorLike;

let UrlPattern: UrlPatternConstructorLike;
let EventSource: EventSourceConstructorLike;
let StorageInterface: StorageConstructorLike;
let storageObject: WebStorageModule["storageObject"];
let sharedArea: WebStorageModule["sharedArea"];
let TextDecoder: TextDecoderConstructorLike;
let TextDecoderStream: TextDecoderStreamConstructorLike;
let pageState: PageScriptStateModule["state"];

const scheduledDelays: number[] = [];
let fetchHandler: ((url: string, init: RequestInit | undefined) => Promise<Response>) | null = null;
const fetchCalls: Array<{ url: string; lastEventId: string | null }> = [];

beforeAll(async () => {
  // EventSource captures setTimeout at module load, so the spy has to exist first.
  const mockedSetTimeout = ((
    handler: Parameters<typeof realSetTimeout>[0],
    timeout?: number,
    ...args: unknown[]
  ) => {
    scheduledDelays.push(Number(timeout ?? 0));
    return realSetTimeout(handler, timeout, ...args);
  }) as typeof setTimeout;
  vi.spyOn(globalThis, "setTimeout").mockImplementation(mockedSetTimeout);

  const urlPattern = (await vi.importActual(
    "../../page-script/src/urlpattern-shim.ts",
  )) as UrlPatternModule;
  const eventSource = (await vi.importActual(
    "../../page-script/src/event-source.ts",
  )) as EventSourceModule;
  const webStorage = (await vi.importActual(
    "../../page-script/src/web-storage.ts",
  )) as WebStorageModule;
  const textEncoding = (await vi.importActual(
    "../../dom-shim/src/text-encoding.ts",
  )) as TextEncodingModule;
  const pageScriptState = (await vi.importActual(
    "../../page-script/src/state.ts",
  )) as PageScriptStateModule;

  pageState = pageScriptState.state;
  pageState.pageUrl = "https://page.test/index.html";
  pageState.documentOrigin = "https://page.test";
  // EventSource resolves a relative URL against the document, and the test realm has none.
  Reflect.set(globalThis, "document", { baseURI: "https://page.test/index.html" });
  Reflect.set(globalThis, "fetch", (input: unknown, init?: RequestInit): Promise<Response> => {
    const url = typeof input === "string" ? input : String(input);
    fetchCalls.push({ url, lastEventId: headerOf(init, "Last-Event-ID") });
    if (fetchHandler === null) return Promise.reject(new TypeError("no handler"));
    return fetchHandler(url, init);
  });

  NativeTextDecoder = Reflect.get(globalThis, "TextDecoder") as TextDecoderConstructorLike;
  textEncoding.installTextEncodingShims(globalThis);
  urlPattern.installUrlPatternShim(globalThis);
  eventSource.installEventSource();

  UrlPattern = Reflect.get(globalThis, "URLPattern") as UrlPatternConstructorLike;
  EventSource = Reflect.get(globalThis, "EventSource") as EventSourceConstructorLike;
  TextDecoder = Reflect.get(globalThis, "TextDecoder") as TextDecoderConstructorLike;
  TextDecoderStream = Reflect.get(
    globalThis,
    "TextDecoderStream",
  ) as TextDecoderStreamConstructorLike;
  StorageInterface = webStorage.StorageInterface;
  storageObject = webStorage.storageObject;
  sharedArea = webStorage.sharedArea;
});

function headerOf(init: RequestInit | undefined, name: string): string | null {
  const headers = init?.headers;
  if (headers === undefined || headers === null || Array.isArray(headers)) return null;
  if (headers instanceof Headers) return headers.get(name);
  const record = headers as Record<string, string>;
  return record[name] ?? null;
}

function bytes(...values: number[]): Uint8Array {
  return Uint8Array.from(values);
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => realSetTimeout(resolve, ms));
}

async function waitFor(predicate: () => boolean, timeoutMs = 2000): Promise<void> {
  const started = Date.now();
  while (!predicate()) {
    if (Date.now() - started > timeoutMs) throw new Error("timed out");
    await delay(1);
  }
}

function sse(body: string): Response {
  return new Response(body, { headers: { "content-type": "text/event-stream" } });
}

function deferredResponse(): { promise: Promise<Response>; resolve(response: Response): void } {
  let settle: (response: Response) => void = () => {};
  const promise = new Promise<Response>((resolve) => {
    settle = resolve;
  });
  return { promise, resolve: (response: Response) => settle(response) };
}

async function readStream(stream: TextDecoderStreamLike, chunks: Uint8Array[]): Promise<string> {
  const writer = stream.writable.getWriter();
  const reader = stream.readable.getReader();
  const collected = (async (): Promise<string> => {
    let text = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return text;
      text += value;
    }
  })();
  for (const chunk of chunks) await writer.write(chunk);
  await writer.close();
  return collected;
}

interface CompareCase {
  component: string;
  left: unknown;
  right: unknown;
  expected: number;
}

// tests/wpt/urlpattern/resources/urlpattern-compare-test-data.json.
const COMPARE_CASES: readonly CompareCase[] = [
  {
    component: "pathname",
    left: { pathname: "/foo/a" },
    right: { pathname: "/foo/b" },
    expected: -1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/b" },
    right: { pathname: "/foo/bar" },
    expected: -1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/bar" },
    right: { pathname: "/foo/:bar" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/" },
    right: { pathname: "/foo/:bar" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/:bar" },
    right: { pathname: "/foo/*" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/{bar}" },
    right: { pathname: "/foo/(bar)" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/{bar}" },
    right: { pathname: "/foo/{bar}+" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/{bar}+" },
    right: { pathname: "/foo/{bar}?" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/{bar}?" },
    right: { pathname: "/foo/{bar}*" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/(123)" },
    right: { pathname: "/foo/(12)" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/:b" },
    right: { pathname: "/foo/:a" },
    expected: 0,
  },
  { component: "pathname", left: { pathname: "*/foo" }, right: { pathname: "*" }, expected: 1 },
  { component: "port", left: { port: "9" }, right: { port: "100" }, expected: 1 },
  {
    component: "pathname",
    left: { pathname: "foo/:bar?/baz" },
    right: { pathname: "foo/{:bar}?/baz" },
    expected: -1,
  },
  {
    component: "pathname",
    left: { pathname: "foo/:bar?/baz" },
    right: { pathname: "foo{/:bar}?/baz" },
    expected: 0,
  },
  {
    component: "pathname",
    left: { pathname: "foo/:bar?/baz" },
    right: { pathname: "fo{o/:bar}?/baz" },
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "foo/:bar?/baz" },
    right: { pathname: "foo{/:bar/}?baz" },
    expected: -1,
  },
  {
    component: "pathname",
    left: "https://a.example.com/b?a",
    right: "https://b.example.com/a?b",
    expected: 1,
  },
  {
    component: "pathname",
    left: { pathname: "/foo/{bar}/baz" },
    right: { pathname: "/foo/bar/baz" },
    expected: 0,
  },
  { component: "protocol", left: { protocol: "a" }, right: { protocol: "b" }, expected: -1 },
  { component: "username", left: { username: "a" }, right: { username: "b" }, expected: -1 },
  { component: "password", left: { password: "a" }, right: { password: "b" }, expected: -1 },
  { component: "hostname", left: { hostname: "a" }, right: { hostname: "b" }, expected: -1 },
  { component: "search", left: { search: "a" }, right: { search: "b" }, expected: -1 },
  { component: "hash", left: { hash: "a" }, right: { hash: "b" }, expected: -1 },
];

describe("URLPattern.compareComponent", () => {
  it.each(COMPARE_CASES)("orders %j", ({ component, left, right, expected }: CompareCase) => {
    const first = new UrlPattern(left);
    const second = new UrlPattern(right);
    expect(UrlPattern.compareComponent(component, first, second)).toBe(expected);
    expect(UrlPattern.compareComponent(component, second, first)).toBe(
      expected === 0 ? 0 : -expected,
    );
    expect(UrlPattern.compareComponent(component, first, first)).toBe(0);
    expect(UrlPattern.compareComponent(component, second, second)).toBe(0);
  });

  it("never returns negative zero and rejects bad arguments", () => {
    const first = new UrlPattern({ pathname: "/foo/:a" });
    const second = new UrlPattern({ pathname: "/foo/:b" });
    expect(Object.is(UrlPattern.compareComponent("pathname", first, second), 0)).toBe(true);
    expect(() => UrlPattern.compareComponent("invalid", first, second)).toThrow(TypeError);
    expect(() => UrlPattern.compareComponent("pathname", first, {})).toThrow(TypeError);
    expect(() =>
      Reflect.apply(UrlPattern.compareComponent, undefined, ["pathname", first]),
    ).toThrow(TypeError);
  });

  it("keeps the native interface shape and fast paths", () => {
    const pattern = new UrlPattern({ pathname: "/users/:id" });
    expect(UrlPattern.length).toBe(0);
    expect(Object.prototype.toString.call(pattern)).toBe("[object URLPattern]");
    expect(pattern.pathname).toBe("/users/:id");
    expect(pattern.test("https://example.com/users/42")).toBe(true);
    expect(pattern.test("https://example.com/users")).toBe(false);
    const result = pattern.exec("https://example.com/users/42");
    expect(result?.pathname.input).toBe("/users/42");
    expect(result?.pathname.groups.id).toBe("42");
  });
});

interface GenerateCase {
  pattern: unknown;
  component: string;
  groups: Record<string, string>;
  expected: string;
}

// tests/wpt/urlpattern/resources/urlpattern-generate-test-data.json.
const GENERATE_CASES: readonly GenerateCase[] = [
  { pattern: { pathname: "/foo" }, component: "pathname", groups: {}, expected: "/foo" },
  {
    pattern: { pathname: "/:foo" },
    component: "pathname",
    groups: { foo: "bar" },
    expected: "/bar",
  },
  {
    pattern: { pathname: "/:foo" },
    component: "pathname",
    groups: { foo: "🍅" },
    expected: "/%F0%9F%8D%85",
  },
  {
    pattern: { hostname: "{:foo}.example.com" },
    component: "hostname",
    groups: { foo: "🍅" },
    expected: "xn--fi8h.example.com",
  },
  {
    pattern: { pathname: "/foo/:bar" },
    component: "pathname",
    groups: { bar: "baz" },
    expected: "/foo/baz",
  },
  {
    pattern: { pathname: "/foo:bar" },
    component: "pathname",
    groups: { bar: "baz" },
    expected: "/foobaz",
  },
  {
    pattern: { pathname: "/:foo/:bar" },
    component: "pathname",
    groups: { foo: "baz", bar: "qux" },
    expected: "/baz/qux",
  },
  {
    pattern: "https://example.com/:foo",
    component: "pathname",
    groups: { foo: " " },
    expected: "/%20",
  },
  {
    pattern: "original-scheme://example.com/:foo",
    component: "pathname",
    groups: { foo: " " },
    expected: "/ ",
  },
];

const GENERATE_THROWS: ReadonlyArray<{
  pattern: unknown;
  component: string;
  groups?: Record<string, string>;
}> = [
  { pattern: { pathname: "/foo" }, component: "invalid" },
  { pattern: { pathname: "/:foo" }, component: "pathname" },
  { pattern: { pathname: "/:foo" }, component: "pathname", groups: { foo: "bar/baz" } },
  { pattern: { pathname: "*" }, component: "pathname" },
  { pattern: { pathname: "/{foo}+" }, component: "pathname" },
  { pattern: { pathname: "/{foo}?" }, component: "pathname" },
  { pattern: { pathname: "/{foo}*" }, component: "pathname" },
  { pattern: { pathname: "/(regexp)" }, component: "pathname" },
  { pattern: { pathname: "/([^\\/]+?)" }, component: "pathname" },
  { pattern: { port: "([^\\:]+?)" }, component: "port" },
];

describe("URLPattern.prototype.generate", () => {
  it.each(GENERATE_CASES)(
    "generates %j",
    ({ pattern, component, groups, expected }: GenerateCase) => {
      expect(new UrlPattern(pattern).generate(component, groups)).toBe(expected);
    },
  );

  it.each(GENERATE_THROWS)(
    "throws for %j",
    ({
      pattern,
      component,
      groups,
    }: {
      pattern: unknown;
      component: string;
      groups?: Record<string, string>;
    }) => {
      expect(() => new UrlPattern(pattern).generate(component, groups)).toThrow(TypeError);
    },
  );

  it("rejects a non-object groups argument", () => {
    const pattern = new UrlPattern({ pathname: "/:foo" });
    expect(() => pattern.generate("pathname", "bar")).toThrow(TypeError);
  });
});

describe("EventSource constructor", () => {
  it.each([
    [1, "/1"],
    [null, "/null"],
    [undefined, "/undefined"],
    [{ toString: () => "resources/message.py" }, "/resources/message.py"],
  ])("stringifies %j", (input: unknown, suffix: string) => {
    fetchHandler = () => new Promise<Response>(() => {});
    const source = new EventSource(input);
    try {
      expect(source.url.endsWith(suffix)).toBe(true);
    } finally {
      source.close();
    }
  });

  it("rejects a non-object init", () => {
    fetchHandler = () => new Promise<Response>(() => {});
    expect(() => new EventSource("/sse", 5)).toThrow(TypeError);
    expect(() => new EventSource()).toThrow(TypeError);
  });
});

describe("EventSource connection failure", () => {
  it("closes instead of reconnecting when a cross-origin fetch fails CORS", async () => {
    scheduledDelays.length = 0;
    fetchCalls.length = 0;
    fetchHandler = () => Promise.reject(new TypeError("Failed to fetch"));
    let errors = 0;
    const states: number[] = [];
    const failed = new Promise<number>((resolve) => {
      const source = new EventSource("https://other.test/sse");
      source.addEventListener("error", () => {
        errors += 1;
        states.push(source.readyState);
        resolve(source.readyState);
      });
    });
    expect(await failed).toBe(EventSource.CLOSED);
    await delay(30);
    expect(states).toEqual([EventSource.CLOSED]);
    expect(errors).toBe(1);
    expect(fetchCalls).toHaveLength(1);
    expect(scheduledDelays).toEqual([]);
  });

  it("reconnects after a stream drops, resending the last event ID", async () => {
    scheduledDelays.length = 0;
    fetchCalls.length = 0;
    const second = deferredResponse();
    fetchHandler = async () => {
      if (fetchCalls.length === 1) return sse("retry: 0\nid: 7\ndata: hi\n\n");
      return second.promise;
    };
    const source = new EventSource("https://page.test/sse");
    const connecting = new Promise<number>((resolve) => {
      source.addEventListener("error", () => resolve(source.readyState));
    });
    expect(await connecting).toBe(EventSource.CONNECTING);
    await waitFor(() => fetchCalls.length === 2);
    expect(fetchCalls.map((call) => call.lastEventId)).toEqual([null, "7"]);
    expect(source.readyState).toBe(EventSource.CONNECTING);
    source.close();
    second.resolve(sse("data: later\n\n"));
    await delay(1);
  });
});

describe("Storage", () => {
  it("tracks the quota in one pass and frees it on shrink, remove and clear", () => {
    const storage = storageObject(sharedArea([], () => {}));
    storage.setItem("k", "x".repeat(QUOTA_UNITS - 1));
    expect(storage.getItem("k")).toHaveLength(QUOTA_UNITS - 1);
    expect(storage.length).toBe(1);

    let error: unknown;
    try {
      storage.setItem("kk", "");
    } catch (caught) {
      error = caught;
    }
    expect(error).toBeInstanceOf(DOMException);
    expect((error as DOMException).name).toBe("QuotaExceededError");

    storage.setItem("k", "y");
    storage.setItem("kk", "");
    expect(storage.length).toBe(2);
    storage.removeItem("kk");
    expect(storage.length).toBe(1);
    storage.clear();
    expect(storage.length).toBe(0);
    // The area accepts the full quota again after clear().
    storage.setItem("k", "x".repeat(QUOTA_UNITS - 1));
    expect(storage.getItem("k")).toHaveLength(QUOTA_UNITS - 1);
  });

  it("keeps the WebIDL shape and named-property visibility", () => {
    expect(StorageInterface.length).toBe(0);
    expect(StorageInterface.prototype.key.length).toBe(1);
    expect(StorageInterface.prototype.getItem.length).toBe(1);
    expect(StorageInterface.prototype.setItem.length).toBe(2);
    expect(StorageInterface.prototype.removeItem.length).toBe(1);
    expect(StorageInterface.prototype.clear.length).toBe(0);
    expect(() => new StorageInterface()).toThrow(TypeError);

    const storage = storageObject(sharedArea([], () => {}));
    expect(Object.prototype.toString.call(storage)).toBe("[object Storage]");
    // A stored key never shadows the interface's own methods, as Storage has no
    // [LegacyOverrideBuiltIns].
    storage.setItem("getItem", "stored");
    expect(storage.getItem("getItem")).toBe("stored");
    expect(storage.getItem).toBe(StorageInterface.prototype.getItem);
    storage.setItem("alpha", "v");
    expect(Object.keys(storage)).toContain("alpha");
    const alpha: unknown = Reflect.get(storage, "alpha");
    expect(alpha).toBe("v");
  });
});

describe("TextDecoder", () => {
  it("defaults an undefined fatal and ignoreBOM to false", () => {
    const decoder = new TextDecoder("utf-8", { fatal: undefined, ignoreBOM: undefined });
    expect([decoder.fatal, decoder.ignoreBOM, decoder.encoding]).toEqual([false, false, "utf-8"]);
    expect(new TextDecoder("UTF-8").encoding).toBe("utf-8");
    expect(new TextDecoder("ascii").encoding).toBe("windows-1252");
  });

  it("rejects replacement encoding labels with RangeError per Encoding §7.2", () => {
    for (const label of ["iso-2022-kr", "hz-gb-2312", "replacement"]) {
      expect(() => new TextDecoder(label)).toThrow(RangeError);
    }
  });

  it("decodes x-user-defined for every byte in loose and fatal modes", () => {
    const loose = new TextDecoder("x-user-defined");
    const fatal = new TextDecoder("x-user-defined", { fatal: true });
    for (let byte = 0; byte < 256; byte++) {
      const expected = String.fromCharCode(byte < 0x80 ? byte : 0xf780 + byte - 0x80);
      expect(loose.decode(bytes(byte))).toBe(expected);
      expect(fatal.decode(bytes(byte))).toBe(expected);
    }
    // A large buffer decodes in bounded slices.
    const large = new Uint8Array(20000).fill(0x80);
    const decoded = loose.decode(large);
    expect(decoded).toHaveLength(large.length);
    expect(decoded.charCodeAt(0)).toBe(0xf780);
    expect(decoded.charCodeAt(large.length - 1)).toBe(0xf780);
  });

  it.each([
    { encoding: "utf-8", invalid: [0xff], bom: [0xef, 0xbb, 0xbf], a: [0x41] },
    { encoding: "utf-16le", invalid: [0x00, 0xdc], bom: [0xff, 0xfe], a: [0x41, 0x00] },
    { encoding: "utf-16be", invalid: [0xdc, 0x00], bom: [0xfe, 0xff], a: [0x00, 0x41] },
  ])(
    "resets streaming and BOM state after a fatal error: $encoding",
    ({
      encoding,
      invalid,
      bom,
      a,
    }: {
      encoding: string;
      invalid: number[];
      bom: number[];
      a: number[];
    }) => {
      const decoder = new TextDecoder(encoding, { fatal: true });
      expect(() => decoder.decode(bytes(...invalid, ...a), { stream: true })).toThrow(TypeError);
      expect(decoder.decode(bytes(...a))).toBe("A");

      const bomAware = new TextDecoder(encoding, { fatal: true });
      expect(bomAware.decode(bytes(...bom), { stream: true })).toBe("");
      expect(() => bomAware.decode(bytes(...invalid), { stream: true })).toThrow(TypeError);
      expect(bomAware.decode(bytes(...bom, ...a))).toBe("A");
    },
  );

  it("keeps only one byte order mark and preserves a second one", () => {
    const decoder = new TextDecoder();
    expect(decoder.decode(bytes(0xef), { stream: true })).toBe("");
    expect(decoder.decode(bytes(0xbb), { stream: true })).toBe("");
    expect(decoder.decode(bytes(0xbf, 0xef, 0xbb, 0xbf, 0x41), { stream: true })).toBe("\uFEFFA");
    expect(decoder.decode()).toBe("");
  });

  it("emits one replacement character for a truncated UTF-16 unit", () => {
    const little = new TextDecoder("utf-16le");
    expect(little.decode(bytes(0, 0, 0))).toBe("\0\uFFFD");
    expect(little.decode(bytes(0, 0xd8, 0))).toBe("\uFFFD");
    const big = new TextDecoder("utf-16be");
    expect(big.decode(bytes(0, 0, 0))).toBe("\0\uFFFD");
    expect(big.decode(bytes(0xd8, 0, 0))).toBe("\uFFFD");
  });

  it("reports iso-8859-8-i while decoding like iso-8859-8", () => {
    const visual = new TextDecoder("iso-8859-8");
    for (const label of ["iso-8859-8-i", "csiso88598i", "logical"]) {
      const logical = new TextDecoder(label);
      expect(logical.encoding).toBe("iso-8859-8-i");
      for (let byte = 0; byte < 256; byte++) {
        expect(logical.decode(bytes(byte))).toBe(visual.decode(bytes(byte)));
      }
    }
  });

  it("rejects non-ASCII labels without Unicode lowercasing", () => {
    expect(() => new TextDecoder("\u212Aoi8-r")).toThrow(RangeError);
    expect(() => new TextDecoder("\u00a0utf-8")).toThrow(RangeError);
    expect(() => new TextDecoder("")).toThrow(RangeError);
  });

  it("matches the native decoder on valid streaming input", () => {
    const shim = new TextDecoder("utf-8");
    const native = new NativeTextDecoder("utf-8");
    const chunks = [bytes(0x68, 0xc3), bytes(0xa9, 0xf0, 0x9f), bytes(0x8d, 0x85, 0x21)];
    for (const chunk of chunks) {
      expect(shim.decode(chunk, { stream: true })).toBe(native.decode(chunk, { stream: true }));
    }
    expect(shim.decode()).toBe(native.decode());
    const sample = bytes(0x61, 0x62, 0x63);
    expect(shim.decode(sample)).toBe(native.decode(sample));
  });

  it("has the WebIDL interface shape", () => {
    expect(TextDecoder.length).toBe(0);
    expect(TextDecoder.prototype.decode.length).toBe(0);
    const decoder = new TextDecoder();
    expect(Object.prototype.toString.call(decoder)).toBe("[object TextDecoder]");
    expect(() => Reflect.apply(decoder.decode, {}, [])).toThrow(TypeError);
    const descriptor = Object.getOwnPropertyDescriptor(TextDecoder.prototype, "encoding");
    expect(descriptor?.enumerable).toBe(true);
  });
});

describe("TextDecoderStream", () => {
  it("defaults an undefined fatal and ignoreBOM to false", () => {
    const stream = new TextDecoderStream("utf-8", { fatal: undefined, ignoreBOM: undefined });
    expect([stream.fatal, stream.ignoreBOM, stream.encoding]).toEqual([false, false, "utf-8"]);
    expect(TextDecoderStream.length).toBe(0);
    expect(Object.prototype.toString.call(stream)).toBe("[object TextDecoderStream]");
  });

  it("propagates a throwing dictionary getter", () => {
    const failure = new Error("fatal getter");
    expect(
      () =>
        new TextDecoderStream("utf-8", {
          get fatal(): boolean {
            throw failure;
          },
        }),
    ).toThrow(failure);
    expect(
      () =>
        new TextDecoderStream("utf-8", {
          get ignoreBOM(): boolean {
            throw failure;
          },
        }),
    ).toThrow(failure);
    expect(() => new TextDecoderStream("", {})).toThrow(RangeError);
  });

  it("decodes across chunk boundaries and strips a split BOM", async () => {
    const text = await readStream(new TextDecoderStream("utf-8"), [
      bytes(0xef, 0xbb),
      bytes(0xbf, 0x41, 0xe2, 0x82),
      bytes(0xac),
    ]);
    expect(text).toBe("A\u20AC");
  });

  it("rejects replacement encoding labels in TextDecoderStream with RangeError", () => {
    expect(() => new TextDecoderStream("replacement")).toThrow(RangeError);
  });
});

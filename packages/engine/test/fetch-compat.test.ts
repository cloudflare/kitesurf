// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page fetch shim: forbidden/CORS-safelisted headers, methods and redirects, request body
// lifecycle, keepalive quota, body decoding and formData parsing, subresource integrity, bad
// ports, response statics and data: URLs.
// page-script modules load through vi.importActual: engine's tsconfig must not type-check them.

import type { SessionOutbound, SessionOutboundRequest } from "@kitesurf/jsrpc-types/page-script";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

// Workers' RequestInit omits the page-facing members the shim reads, and its Response type predates
// textStream. The shim installs all of them, so the test widens the ambient types to match.
declare global {
  interface RequestInit<Cf = CfProperties> {
    mode?: string;
    keepalive?: boolean;
    duplex?: "half";
    integrity?: string;
  }
}

interface FetchTimingSample {
  name: string;
  startTime: number;
  duration: number;
  initiatorType: string;
  responseStatus: number;
  contentType: string;
  encodedBodySize: number;
  decodedBodySize: number;
  transferSize: number;
}

const {
  installFetchShim,
  resetKeepaliveInflightBytes,
  setFetchTimingHook,
  FETCH_BAD_PORTS,
  isFetchBadPort,
  parseMultipartFormData,
} = (await vi.importActual("../../page-script/src/fetch-shim.ts")) as {
  installFetchShim: () => void;
  resetKeepaliveInflightBytes: () => void;
  setFetchTimingHook: (hook: ((sample: FetchTimingSample) => void) | null) => void;
  FETCH_BAD_PORTS: ReadonlySet<number>;
  isFetchBadPort: (url: URL) => boolean;
  parseMultipartFormData: (bytes: Uint8Array, contentType: string) => FormData;
};
const { cancelSessionResponseBodies, clearSessionOutbound, setSessionOutbound } =
  (await vi.importActual("../../page-script/src/session-outbound.ts")) as {
    cancelSessionResponseBodies: () => void;
    clearSessionOutbound: (stub: SessionOutbound) => void;
    setSessionOutbound: (stub: SessionOutbound) => void;
  };
const { state } = (await vi.importActual("../../page-script/src/state.ts")) as {
  state: { pageUrl: string; documentOrigin: string };
};

const PAGE_URL = "https://origin.test/page.html";
const ORIGIN = "https://origin.test";
const HOP_URL = "https://origin.test/hop";
const TARGET_URL = "https://origin.test/target";
const CROSS_ORIGIN_URL = "https://other.test/asset";

const originalFetch = globalThis.fetch;
const originalPageUrl = state.pageUrl;
const originalDocumentOrigin = state.documentOrigin;

beforeAll(() => {
  state.pageUrl = PAGE_URL;
  state.documentOrigin = ORIGIN;
  installFetchShim();
});

afterAll(() => {
  globalThis.fetch = originalFetch;
  state.pageUrl = originalPageUrl;
  state.documentOrigin = originalDocumentOrigin;
});

let installed: SessionOutbound | null = null;

function setOutbound(stub: SessionOutbound): void {
  installed = stub;
  setSessionOutbound(stub);
}

function recordOutbound(
  handler: (request: SessionOutboundRequest) => Response | Promise<Response>,
): SessionOutboundRequest[] {
  const calls: SessionOutboundRequest[] = [];
  setOutbound(async (request) => {
    calls.push(request);
    return handler(request);
  });
  return calls;
}

function stubOk(): void {
  setOutbound(async () => new Response("ok", { status: 200 }));
}

afterEach(() => {
  cancelSessionResponseBodies();
  if (installed) clearSessionOutbound(installed);
  installed = null;
  resetKeepaliveInflightBytes();
  setFetchTimingHook(null);
  Reflect.deleteProperty(Object.prototype, "then");
});

function chunkedResponse(chunks: Uint8Array[]): Response {
  return new Response(
    new ReadableStream<Uint8Array>({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(chunk);
        controller.close();
      },
    }),
  );
}

function textStreamOf(source: object): ReadableStream<string> {
  const method: unknown = Reflect.get(source, "textStream");
  if (typeof method !== "function") throw new Error("textStream is not installed");
  return Reflect.apply(method, source, []) as ReadableStream<string>;
}

async function readTextStream(stream: ReadableStream<string>): Promise<string> {
  const reader = stream.getReader();
  let text = "";
  for (;;) {
    const step = await reader.read();
    if (step.done) return text;
    text += step.value;
  }
}

function requestHeaderNames(request: SessionOutboundRequest): string[] {
  return request.headers.map(([name]) => name.toLowerCase());
}

function requestHeaderMap(request: SessionOutboundRequest): Map<string, string> {
  const headers = new Map<string, string>();
  for (const [name, value] of request.headers) headers.set(name.toLowerCase(), value);
  return headers;
}

async function digestBase64(
  algorithm: "SHA-256" | "SHA-384" | "SHA-512",
  text: string,
): Promise<string> {
  const digest = await crypto.subtle.digest(algorithm, new TextEncoder().encode(text));
  let binary = "";
  for (const byte of new Uint8Array(digest)) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function multipartResponse(body: string, boundary = "b"): Response {
  return new Response(body, {
    headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
  });
}

function parseMultipart(body: string, boundary = "b"): FormData {
  return parseMultipartFormData(
    new TextEncoder().encode(body),
    `multipart/form-data; boundary=${boundary}`,
  );
}

describe("fetch forbidden and CORS-safelisted headers", () => {
  it("enforces forbidden, no-cors safelist and combined header caps", () => {
    const dictionary = new Request("https://example.com/", {
      headers: {
        "Available-Dictionary": "abc",
        "Dictionary-ID": "dictionary",
        "X-Available-Dictionary": "keep",
        "Accept-Language": "en-US",
      },
    });
    expect(dictionary.headers.get("available-dictionary")).toBeNull();
    expect(dictionary.headers.get("dictionary-id")).toBeNull();
    expect(dictionary.headers.get("x-available-dictionary")).toBe("keep");
    expect(dictionary.headers.get("accept-language")).toBe("en-US");

    const request = (headers: Record<string, string>) =>
      new Request("https://example.com/", { mode: "no-cors", headers });
    expect(request({ "Accept-Language": "en;q=1!" }).headers.get("accept-language")).toBeNull();
    expect(request({ "Accept-Language": "en-US, en;q=0.9" }).headers.get("accept-language")).toBe(
      "en-US, en;q=0.9",
    );
    expect(
      request({ "Content-Type": 'text/plain; charset="utf-8"' }).headers.get("content-type"),
    ).toBeNull();
    expect(
      request({ "Content-Type": "text/plain; charset=utf-8" }).headers.get("content-type"),
    ).toBe("text/plain; charset=utf-8");

    const capped = new Request("https://example.test/", {
      mode: "no-cors",
      headers: { accept: "a".repeat(128), "accept-language": "b".repeat(129), "x-extra": "no" },
    });
    expect(capped.headers.get("accept")).toBe("a".repeat(128));
    expect(capped.headers.get("accept-language")).toBeNull();
    expect(capped.headers.get("x-extra")).toBeNull();

    const combined = new Request("https://example.test/", {
      mode: "no-cors",
      headers: [
        ["accept", "a".repeat(128)],
        ["accept-language", "b".repeat(128)],
        ["content-language", "c".repeat(128)],
        ["content-type", "text/plain"],
      ],
    });
    for (const [name = "", value = ""] of [
      ["accept", "a".repeat(128)],
      ["accept-language", "b".repeat(128)],
      ["content-language", "c".repeat(128)],
      ["content-type", "text/plain"],
    ]) {
      expect(combined.headers.get(name)).toBe(value);
    }

    // Appending onto a header already at the 128-byte Fetch §2.2.2 safelist limit is rejected.
    const appended = new Request("https://example.com/", {
      mode: "no-cors",
      headers: { accept: "a".repeat(128), "content-type": "text/plain;" + "a".repeat(117) },
    });
    appended.headers.append("accept", "b");
    expect(appended.headers.get("accept")?.length).toBe(128);

    const cors = new Request("https://example.com/", {
      mode: "cors",
      headers: { accept: "a".repeat(128) },
    });
    cors.headers.append("accept", "b".repeat(600));
    expect(cors.headers.get("accept")?.length).toBe(128 + 2 + 600);
  });

  it("still strips page-supplied x-kitesurf-* carriers", async () => {
    const calls = recordOutbound(() => new Response("ok"));
    await fetch(`${ORIGIN}/carriers`, {
      headers: {
        "x-kitesurf-page-origin": "https://evil.test",
        "x-kitesurf-referrer": "https://evil.test/",
        "x-keep": "1",
      },
    });
    const request = calls[0];
    if (!request) throw new Error("expected an outbound request");
    const headers = requestHeaderMap(request);
    expect(headers.get("x-kitesurf-page-origin")).toBe(ORIGIN);
    expect(headers.get("x-kitesurf-referrer")).toBeUndefined();
    expect(headers.get("x-keep")).toBe("1");
  });
});

describe("fetch method preservation and redirects", () => {
  it("normalizes only the standard methods", () => {
    expect(new Request("https://example.com/", { method: "get" }).method).toBe("GET");
    expect(new Request("https://example.com/", { method: "patcH" }).method).toBe("patcH");
    expect(new Request("https://example.com/", { method: "TESTING" }).method).toBe("TESTING");
  });

  it.each([
    [303, "POST", "GET", null, true],
    [302, "POST", "GET", null, true],
    [303, "TESTING", "GET", null, true],
    [307, "POST", "POST", "payload", false],
  ] as const)(
    "redirect %i from %s produces %s",
    async (status, method, expectedMethod, expectedBody, stripsContentHeaders) => {
      const calls = recordOutbound((request) =>
        request.url === HOP_URL
          ? new Response(null, { status, headers: { location: TARGET_URL } })
          : new Response("ok", { status: 200 }),
      );
      await fetch(HOP_URL, {
        method,
        body: "payload",
        headers: {
          "content-type": "text/plain",
          "content-language": "en",
          "content-location": "/x",
          "content-encoding": "identity",
        },
      });
      const second = calls[1];
      if (!second) throw new Error("expected a redirected hop");
      expect(second.method).toBe(expectedMethod);
      if (expectedBody === null) expect(second.body).toBeNull();
      else expect(new TextDecoder().decode(second.body as ArrayBuffer)).toBe(expectedBody);
      const names = requestHeaderNames(second);
      if (stripsContentHeaders) {
        for (const name of [
          "content-encoding",
          "content-language",
          "content-length",
          "content-location",
          "content-type",
        ]) {
          expect(names).not.toContain(name);
        }
      } else {
        expect(requestHeaderMap(second).get("content-type")).toBe("text/plain");
      }
    },
  );

  it("rejects empty Location, passes 302 and returns opaque manual redirects", async () => {
    for (const status of [301, 302, 303, 307, 308]) {
      setOutbound(async () => new Response(null, { status, headers: { location: "" } }));
      await expect(fetch(HOP_URL)).rejects.toBeInstanceOf(TypeError);
      await expect(fetch(HOP_URL, { redirect: "error" })).rejects.toBeInstanceOf(TypeError);
      const manual = await fetch(HOP_URL, { redirect: "manual" });
      expect(manual.type).toBe("opaqueredirect");
      expect(manual.status).toBe(0);
    }

    setOutbound(async () => new Response("body", { status: 302 }));
    const response = await fetch(HOP_URL);
    expect(response.status).toBe(302);
    expect(await response.text()).toBe("body");
  });
});

describe("fetch request disturbed lifecycle", () => {
  it("disturbs the source request when constructing from it and rejects fetching it", async () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request);
    expect(request.bodyUsed).toBe(true);
    expect(() => new Request(request)).toThrow(TypeError);
    stubOk();
    await expect(fetch(request)).rejects.toBeInstanceOf(TypeError);
  });

  it("allows a replacement body and leaves other requests undisturbed", async () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request);
    expect(new Request(request, { method: "POST", body: "replacement" }).method).toBe("POST");

    const replaced = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(replaced, { method: "POST", body: "replacement" });
    expect(replaced.bodyUsed).toBe(false);

    stubOk();
    const empty = new Request("https://example.com/");
    new Request(empty);
    expect(empty.bodyUsed).toBe(false);
    expect((await fetch(empty)).status).toBe(200);
  });

  it("rejects constructing from a locked body", () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    const body = request.body;
    if (!body) throw new Error("expected a request body");
    const reader = body.getReader();
    expect(() => new Request(request)).toThrow(TypeError);
    reader.releaseLock();
  });
});

describe("fetch keepalive quota", () => {
  it("enforces the 64 KiB keepalive quota and counts concurrent bodies", async () => {
    stubOk();
    expect(
      (
        await fetch("https://example.com/", {
          method: "POST",
          body: "a".repeat(65536),
          keepalive: true,
        })
      ).status,
    ).toBe(200);
    await expect(
      fetch("https://example.com/", {
        method: "POST",
        body: "a".repeat(65537),
        keepalive: true,
      }),
    ).rejects.toBeInstanceOf(TypeError);
    expect(
      (
        await fetch("https://example.com/", {
          method: "POST",
          body: "a".repeat(70000),
        })
      ).status,
    ).toBe(200);

    let release: () => void = () => {};
    const gate = new Promise<void>((settle) => {
      release = settle;
    });
    let callCount = 0;
    setOutbound(async () => {
      callCount += 1;
      if (callCount === 1) await gate;
      return new Response("ok", { status: 200 });
    });
    const first = fetch("https://example.com/", {
      method: "POST",
      body: "a".repeat(40000),
      keepalive: true,
    });
    await expect(
      fetch("https://example.com/", {
        method: "POST",
        body: "a".repeat(40000),
        keepalive: true,
      }),
    ).rejects.toBeInstanceOf(TypeError);
    release();
    await first;
    expect(
      (
        await fetch("https://example.com/", {
          method: "POST",
          body: "a".repeat(40000),
          keepalive: true,
        })
      ).status,
    ).toBe(200);
  });
});

describe("fetch textStream and split byte-order marks", () => {
  it("decodes split, doubled and non-BOM prefixes through text and textStream", async () => {
    const chunks = [new Uint8Array([0xef]), new Uint8Array([0xbb]), new Uint8Array([0xbf, 0x61])];
    expect(await chunkedResponse(chunks).text()).toBe("a");
    const response = chunkedResponse(chunks);
    const stream = textStreamOf(response);
    expect(response.bodyUsed).toBe(true);
    expect(await readTextStream(stream)).toBe("a");

    const doubled = new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x61]);
    expect(await chunkedResponse([doubled]).text()).toBe("\uFEFFa");
    expect(await readTextStream(textStreamOf(chunkedResponse([doubled])))).toBe("\uFEFFa");

    // Spec expected "\uFFFD\uFFFDA", but EF BB is one incomplete 3-byte sequence, so the UTF-8
    // decoder emits a single U+FFFD before the ASCII "A".
    const prefix = new Uint8Array([0xef, 0xbb, 0x41]);
    expect(await chunkedResponse([prefix]).text()).toBe("\uFFFDA");
  });

  it("throws for consumed or locked bodies and returns fresh empty streams", async () => {
    const consumed = new Response("hello");
    void consumed.text();
    expect(() => textStreamOf(consumed)).toThrow(TypeError);
    const locked = new Response("hello");
    const body = locked.body;
    if (!body) throw new Error("expected a response body");
    const reader = body.getReader();
    expect(() => textStreamOf(locked)).toThrow(TypeError);
    reader.releaseLock();
    const request = new Request("https://example.com/", { method: "POST", body: "hello" });
    const requestBody = request.body;
    if (!requestBody) throw new Error("expected a request body");
    const requestReader = requestBody.getReader();
    expect(() => textStreamOf(request)).toThrow(TypeError);
    requestReader.releaseLock();

    const empty = new Response();
    const first = textStreamOf(empty);
    const second = textStreamOf(empty);
    expect(first).not.toBe(second);
    expect(empty.bodyUsed).toBe(false);
    expect(await readTextStream(first)).toBe("");
    expect(await readTextStream(second)).toBe("");
  });
});

describe("fetch response cancellation and formData", () => {
  it("cancels a blob-backed body before read, mid-read and after close", async () => {
    const before = new Response(new Blob(["abc"]));
    const beforeBody = before.body;
    if (!beforeBody) throw new Error("expected a response body");
    await beforeBody.cancel();
    const mid = new Response(new Blob(["abc"]));
    const midBody = mid.body;
    if (!midBody) throw new Error("expected a response body");
    const midReader = midBody.getReader();
    await midReader.read();
    await midReader.cancel();
    const after = new Response(new Blob(["abc"]));
    const afterBody = after.body;
    if (!afterBody) throw new Error("expected a response body");
    const afterReader = afterBody.getReader();
    for (;;) {
      const step = await afterReader.read();
      if (step.done) break;
    }
    afterReader.releaseLock();
    await afterBody.cancel();
  });

  it("parses urlencoded and rejects unsupported formData content types", async () => {
    const formData = await new Response("a=1&b=2", {
      headers: { "content-type": "application/x-www-form-urlencoded; charset=latin1" },
    }).formData();
    expect(formData.get("a")).toBe("1");
    expect(formData.get("b")).toBe("2");
    await expect(
      new Response("raw", { headers: { "content-type": "text/plain" } }).formData(),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("serializes empty FormData and parses multipart values and file types", async () => {
    expect(await new Response(new FormData()).text()).toBe("");
    expect([...(await new Response(new FormData()).formData()).entries()]).toEqual([]);

    const body = '--b\r\nContent-Disposition: form-data; name="field"\r\n\r\n\uFEFFvalue\r\n--b--';
    expect((await multipartResponse(body).formData()).get("field")).toBe("\uFEFFvalue");

    const padded = '--b \t\r\nContent-Disposition: form-data; name="a"\r\n\r\n1\r\n--b-- \t';
    expect(parseMultipart(padded).get("a")).toBe("1");
    expect(parseMultipart("--b--").get("a")).toBeNull();
    expect([...parseMultipart("--b--\r\n").entries()]).toEqual([]);
    const multiline =
      '--b\r\nContent-Disposition: form-data; name="a"\r\n\r\nline1\r\nline2\r\n--b--';
    expect(parseMultipart(multiline).get("a")).toBe("line1\r\nline2");

    const missingType =
      '--b\r\nContent-Disposition: form-data; name="file"; filename="a.txt"\r\n\r\ncontent\r\n--b--';
    const plain = (await multipartResponse(missingType).formData()).get("file");
    if (!(plain instanceof File)) throw new Error("expected a File");
    expect([plain.name, plain.type, await plain.text()]).toEqual([
      "a.txt",
      "text/plain",
      "content",
    ]);
    const explicitType =
      '--b\r\nContent-Disposition: form-data; name="file"; filename="a.txt"\r\nContent-Type: text/plain;charset=utf-8\r\n\r\ncontent\r\n--b--';
    const typed = (await multipartResponse(explicitType).formData()).get("file");
    if (!(typed instanceof File)) throw new Error("expected a File");
    expect(typed.type).toBe("text/plain;charset=utf-8");
  });

  it("rejects invalid multipart shapes and marks bodyUsed on rejections", async () => {
    const invalid = [
      "",
      "--b",
      "--b\r",
      "--b\n",
      "--b\r\n\r\n\r\n--b--",
      '--b\r\nContent-Disposition: form-data; name="a"\r\n\r\nv\n--b--',
      "--b---\r\n",
    ];
    for (const body of invalid) {
      expect(() => parseMultipart(body)).toThrow(TypeError);
      const response = multipartResponse(body);
      await expect(response.formData()).rejects.toBeInstanceOf(TypeError);
      expect(response.bodyUsed).toBe(true);
    }
    const wrongType = new Response("raw", { headers: { "content-type": "text/plain" } });
    await expect(wrongType.formData()).rejects.toBeInstanceOf(TypeError);
    expect(wrongType.bodyUsed).toBe(true);
    const noBoundary = new Response("raw", { headers: { "content-type": "multipart/form-data" } });
    await expect(noBoundary.formData()).rejects.toBeInstanceOf(TypeError);
    expect(noBoundary.bodyUsed).toBe(true);
  });
});

describe("fetch subresource integrity", () => {
  const BODY = "integrity body";
  let sha256 = "";
  let sha384 = "";
  let sha512 = "";

  beforeAll(async () => {
    sha256 = await digestBase64("SHA-256", BODY);
    sha384 = await digestBase64("SHA-384", BODY);
    sha512 = await digestBase64("SHA-512", BODY);
  });

  it("accepts empty, valid, unpadded, base64url and malformed-token integrity", async () => {
    setOutbound(async () => new Response(BODY));
    expect(await (await fetch(`${ORIGIN}/sri-empty`, { integrity: "" })).text()).toBe(BODY);
    const opaque = await fetch(CROSS_ORIGIN_URL, { mode: "no-cors", integrity: "" });
    expect([opaque.type, opaque.status]).toEqual(["opaque", 0]);

    const cases: Array<[string, string]> = [
      ["sha256", `sha256-${sha256}`],
      ["sha384", `sha384-${sha384}`],
      ["sha512", `sha512-${sha512}`],
      ["unpadded", `sha256-${sha256.replace(/=+$/, "")}`],
      ["base64url", `sha512-${sha512.replace(/\+/g, "-").replace(/\//g, "_")}`],
      ["strongest matching beside weaker", `sha256-${"A".repeat(43)} sha384-${sha384}`],
      ["invalid stronger token ignored", `sha512-!!!?x sha256-${sha256}`],
      ["malformed token", "sha256-..."],
      ["malformed token", "sha256-!!!"],
      ["malformed token", "sha256-"],
    ];
    for (const [_label, integrity] of cases) {
      const response = await fetch(`${ORIGIN}/sri-valid`, { integrity });
      expect(await response.text()).toBe(BODY);
    }
  });

  it("rejects invalid, mismatched and opaque integrity", async () => {
    setOutbound(async () => new Response(BODY));
    const cases: Array<[string, string, RequestInit]> = [
      [
        "invalid stronger token hides weaker mismatch",
        `${ORIGIN}/sri-invalid-stronger`,
        { integrity: `sha512-... sha256-${"A".repeat(43)}` },
      ],
      ["mismatched digest", `${ORIGIN}/sri-mismatch`, { integrity: `sha256-${"A".repeat(43)}` }],
      [
        "stronger algorithm mismatch",
        `${ORIGIN}/sri-stronger`,
        { integrity: `sha256-${sha256} sha384-${"A".repeat(64)}` },
      ],
      [
        "non-empty integrity on a no-cors opaque response",
        CROSS_ORIGIN_URL,
        { mode: "no-cors", integrity: `sha256-${sha256}` },
      ],
      ["data URL mismatch", "data:text/plain,hello", { integrity: `sha256-${"A".repeat(43)}` }],
    ];
    for (const [_label, url, init] of cases) {
      await expect(fetch(url, init)).rejects.toBeInstanceOf(TypeError);
    }
  });

  it("verifies a data: URL body", async () => {
    const digest = await digestBase64("SHA-256", "hello");
    const response = await fetch("data:text/plain,hello", { integrity: `sha256-${digest}` });
    expect(await response.text()).toBe("hello");
  });
});

describe("fetch bad ports", () => {
  it("classifies bad ports, exempts ftp's default port and allows safe ports", async () => {
    for (const port of [0, 1, 22, 25, 6667, 10080]) {
      expect(FETCH_BAD_PORTS.has(port)).toBe(true);
      expect(isFetchBadPort(new URL(`http://example.test:${port}/`))).toBe(true);
    }
    expect(isFetchBadPort(new URL("http://example.test:21/"))).toBe(true);
    expect(isFetchBadPort(new URL("ftp://example.test/"))).toBe(false);
    expect(isFetchBadPort(new URL("ftp://example.test:21/"))).toBe(false);
    expect(isFetchBadPort(new URL("https://example.test/"))).toBe(false);
    expect(isFetchBadPort(new URL("http://example.test:8080/"))).toBe(false);
    expect(new Request("http://example.test:22/").url).toBe("http://example.test:22/");
    expect(Reflect.get(new Request("http://example.test:22/", { mode: "no-cors" }), "mode")).toBe(
      "no-cors",
    );
    stubOk();
    expect((await fetch("http://example.test:8080/")).status).toBe(200);
    expect((await fetch("https://example.test/")).status).toBe(200);
  });

  it("rejects blocked-port fetches and redirects before egress", async () => {
    let calls = 0;
    setOutbound(async () => {
      calls += 1;
      return new Response("ok");
    });
    for (const port of [0, 1, 22, 25, 6667, 10080]) {
      await expect(fetch(`http://example.test:${port}/`)).rejects.toBeInstanceOf(TypeError);
      await expect(
        fetch(`http://example.test:${port}/`, { mode: "no-cors" }),
      ).rejects.toBeInstanceOf(TypeError);
    }
    expect(calls).toBe(0);
    setOutbound(
      async () =>
        new Response(null, { status: 302, headers: { location: "http://example.test:22/" } }),
    );
    await expect(fetch(HOP_URL)).rejects.toBeInstanceOf(TypeError);
  });
});

describe("fetch redirect origin and Response.redirect", () => {
  it("sets Origin: null after a cross-origin leg and keeps a direct hop's Origin", async () => {
    const crossLeg = recordOutbound((request) =>
      request.url === CROSS_ORIGIN_URL
        ? new Response(null, { status: 302, headers: { location: TARGET_URL } })
        : new Response("ok"),
    );
    expect(await (await fetch(CROSS_ORIGIN_URL, { mode: "cors" })).text()).toBe("ok");
    const crossHop = crossLeg[1];
    if (!crossHop) throw new Error("expected a redirected hop");
    const crossHeaders = requestHeaderMap(crossHop);
    expect(crossHeaders.get("origin")).toBe("null");
    expect(crossHeaders.get("x-kitesurf-page-origin")).toBe("null");

    const directLeg = recordOutbound((request) =>
      request.url === HOP_URL
        ? new Response(null, { status: 302, headers: { location: CROSS_ORIGIN_URL } })
        : new Response("ok"),
    );
    await fetch(HOP_URL);
    const directHop = directLeg[1];
    if (!directHop) throw new Error("expected a redirected hop");
    expect(requestHeaderMap(directHop).get("origin")).toBe(ORIGIN);
  });

  it("strips the fragment from a manual redirect's opaque URL", async () => {
    setOutbound(
      async () => new Response(null, { status: 302, headers: { location: `${TARGET_URL}#frag` } }),
    );
    // A manual redirect's response URL is the request URL, which keeps no fragment.
    const response = await fetch(`${HOP_URL}#frag`, { redirect: "manual" });
    expect(response.type).toBe("opaqueredirect");
    expect(response.url).toBe(HOP_URL);
  });

  it("builds redirect responses and validates their arguments", () => {
    for (const status of [301, 302, 303, 307, 308]) {
      const response = Response.redirect(`${ORIGIN}/next`, status);
      expect(response.status).toBe(status);
      expect(response.statusText).toBe("");
      expect(() => response.headers.set("x-test", "1")).toThrow(TypeError);
    }
    expect(() => Response.redirect(`${ORIGIN}/next`, 200)).toThrow(RangeError);
    expect(() => Response.redirect(`${ORIGIN}/next`, 404)).toThrow(RangeError);
    expect(() => Response.redirect("http://[", 302)).toThrow(TypeError);
  });
});

describe("fetch body methods", () => {
  it("decodes JSON/text with split BOMs, rejects malformed JSON and poisoned then", async () => {
    const response = chunkedResponse([new Uint8Array([0xef]), new Uint8Array([0xbb, 0xbf, 0x31])]);
    expect(await response.json()).toBe(1);
    expect(response.bodyUsed).toBe(true);
    expect(await new Response('{"a":1}').json()).toEqual({ a: 1 });
    await expect(new Response("not json").json()).rejects.toBeInstanceOf(SyntaxError);

    // A non-callable `then` still makes every object a thenable candidate, which is the shape
    // PromiseResolve trips over; the shim must take its native delegation path.
    Object.defineProperty(Object.prototype, "then", {
      configurable: true,
      writable: true,
      value: undefined,
    });
    expect(await new Response("ok").text()).toBe("ok");
    expect(await new Response('{"a":1}').json()).toEqual({ a: 1 });
  });

  it("returns body bytes and disturbs the body", async () => {
    const response = new Response("abc");
    const bytes = await response.bytes();
    expect(bytes).toBeInstanceOf(Uint8Array);
    expect(new TextDecoder().decode(bytes)).toBe("abc");
    expect(response.bodyUsed).toBe(true);
  });
});

describe("fetch Headers.getSetCookie", () => {
  it("returns Set-Cookie values in order, hides them on responses and brands the method", () => {
    const headers = new Headers();
    headers.append("set-cookie", "a=b");
    headers.append("set-cookie", "c=d");
    headers.append("set-cookie2", "e=f");
    expect(headers.getSetCookie()).toEqual(["a=b", "c=d"]);
    const response = new Response("", { headers: { "set-cookie": "a=b" } });
    expect(response.headers.getSetCookie()).toEqual([]);
    const method = Headers.prototype.getSetCookie;
    expect(() => Reflect.apply(method, {}, [])).toThrow(TypeError);
    expect([method.name, method.length]).toEqual(["getSetCookie", 0]);
  });
});

describe("fetch data: URLs", () => {
  it("decodes data: URLs, base64 variants, HEAD and POST, and rejects invalid base64", async () => {
    const decoded = await fetch("data:text/plain,hello%20world");
    expect(await decoded.text()).toBe("hello world");
    expect(decoded.headers.get("content-type")).toBe("text/plain");
    const defaulted = await fetch("data:,hello");
    expect(defaulted.headers.get("content-type")).toBe("text/plain;charset=US-ASCII");
    expect(await defaulted.text()).toBe("hello");
    const fragment = await fetch("data:text/plain,hi#frag");
    expect([fragment.url, await fragment.text()]).toEqual(["data:text/plain,hi", "hi"]);
    expect(await (await fetch("data:text/plain;base64,aGVsbG8=")).text()).toBe("hello");
    expect(await (await fetch("data:text/plain;base64,aGVsbG8")).text()).toBe("hello");
    expect(await (await fetch("data:text/plain;base64,aGVs bG8=")).text()).toBe("hello");
    await expect(fetch("data:text/plain;base64,!!!!")).rejects.toBeInstanceOf(TypeError);
    const post = await fetch("data:text/plain,hi", { method: "POST" });
    expect([post.status, await post.text()]).toEqual([200, "hi"]);
    const head = await fetch("data:text/plain,hi", { method: "HEAD" });
    expect(await head.text()).toBe("");
  });
});

describe("fetch timing hook", () => {
  it("records status 0 and zero sizes for opaque responses and keeps the requested URL on redirects", async () => {
    const samples: FetchTimingSample[] = [];
    setFetchTimingHook((sample) => samples.push(sample));

    setOutbound(
      async () =>
        new Response("ok", {
          status: 200,
          headers: { "content-type": "text/plain", "content-length": "2" },
        }),
    );
    await fetch(`${ORIGIN}/timed-control`);
    expect(samples[0]).toMatchObject({
      name: `${ORIGIN}/timed-control`,
      initiatorType: "fetch",
      responseStatus: 200,
      contentType: "text/plain",
      encodedBodySize: 2,
    });

    samples.length = 0;
    setOutbound(
      async () =>
        new Response("secret", {
          status: 200,
          headers: { "content-type": "text/plain", "content-length": "6" },
        }),
    );
    await fetch(CROSS_ORIGIN_URL, { mode: "no-cors" });
    expect(samples[0]).toMatchObject({
      name: CROSS_ORIGIN_URL,
      responseStatus: 0,
      contentType: "",
      encodedBodySize: 0,
      decodedBodySize: 0,
      transferSize: 0,
    });

    samples.length = 0;
    setOutbound(async (request) =>
      request.url === HOP_URL
        ? new Response(null, { status: 302, headers: { location: TARGET_URL } })
        : new Response("ok", {
            status: 200,
            headers: { "content-type": "text/plain", "content-length": "2" },
          }),
    );
    await fetch(HOP_URL);
    expect(samples[0]?.name).toBe(HOP_URL);
    expect(samples[0]?.name).not.toBe(TARGET_URL);
  });
});

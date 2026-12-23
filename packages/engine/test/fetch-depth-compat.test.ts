// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
  parseMultipartFormDataBytes,
} = (await vi.importActual("../../page-script/src/fetch-shim.ts")) as {
  installFetchShim: () => void;
  resetKeepaliveInflightBytes: () => void;
  setFetchTimingHook: (hook: ((sample: FetchTimingSample) => void) | null) => void;
  FETCH_BAD_PORTS: ReadonlySet<number>;
  isFetchBadPort: (url: URL) => boolean;
  parseMultipartFormDataBytes: (bytes: Uint8Array, boundary: string) => FormData;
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

afterEach(() => {
  cancelSessionResponseBodies();
  if (installed) clearSessionOutbound(installed);
  installed = null;
  resetKeepaliveInflightBytes();
  setFetchTimingHook(null);
  Reflect.deleteProperty(Object.prototype, "then");
});

function requestHeaderMap(request: SessionOutboundRequest): Map<string, string> {
  const headers = new Map<string, string>();
  for (const [name, value] of request.headers) headers.set(name.toLowerCase(), value);
  return headers;
}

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

function base64Of(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

async function digestBase64(
  algorithm: "SHA-256" | "SHA-384" | "SHA-512",
  text: string,
): Promise<string> {
  const bytes = new TextEncoder().encode(text);
  return base64Of(new Uint8Array(await crypto.subtle.digest(algorithm, bytes)));
}

function multipartResponse(body: string, boundary = "b"): Response {
  return new Response(body, {
    headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
  });
}

function parseMultipart(body: string, boundary = "b"): FormData {
  return parseMultipartFormDataBytes(new TextEncoder().encode(body), boundary);
}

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

  it("accepts an empty integrity on a same-origin and an opaque response", async () => {
    setOutbound(async () => new Response(BODY));
    const sameOrigin = await fetch(`${ORIGIN}/sri-empty`, { integrity: "" });
    expect(await sameOrigin.text()).toBe(BODY);

    setOutbound(async () => new Response(BODY));
    const opaque = await fetch(CROSS_ORIGIN_URL, { mode: "no-cors", integrity: "" });
    expect(opaque.type).toBe("opaque");
    expect(opaque.status).toBe(0);
  });

  it("accepts valid sha256, sha384 and sha512 digests and leaves the body readable", async () => {
    for (const [algorithm, digest] of [
      ["sha256", sha256],
      ["sha384", sha384],
      ["sha512", sha512],
    ] as const) {
      setOutbound(async () => new Response(BODY));
      const response = await fetch(`${ORIGIN}/sri-valid`, { integrity: `${algorithm}-${digest}` });
      expect(await response.text()).toBe(BODY);
    }
  });

  it("accepts unpadded and base64url digests", async () => {
    const unpadded = sha256.replace(/=+$/, "");
    setOutbound(async () => new Response(BODY));
    const padded = await fetch(`${ORIGIN}/sri-unpadded`, { integrity: `sha256-${unpadded}` });
    expect(await padded.text()).toBe(BODY);

    const base64url = sha512.replace(/\+/g, "-").replace(/\//g, "_");
    setOutbound(async () => new Response(BODY));
    const urlSafe = await fetch(`${ORIGIN}/sri-urlsafe`, { integrity: `sha512-${base64url}` });
    expect(await urlSafe.text()).toBe(BODY);
  });

  it("accepts the strongest matching digest beside a weaker one", async () => {
    setOutbound(async () => new Response(BODY));
    const response = await fetch(`${ORIGIN}/sri-mixed`, {
      integrity: `sha256-${"A".repeat(43)} sha384-${sha384}`,
    });
    expect(await response.text()).toBe(BODY);
  });

  it("rejects when an invalid stronger token hides a weaker mismatch", async () => {
    // A malformed sha512 token must be dropped before choosing the strongest algorithm; otherwise
    // the valid-but-mismatched sha256 token would be discarded and the tampered body would pass.
    setOutbound(async () => new Response(BODY));
    await expect(
      fetch(`${ORIGIN}/sri-invalid-stronger`, {
        integrity: `sha512-... sha256-${"A".repeat(43)}`,
      }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("ignores an invalid stronger token and enforces the valid weaker one", async () => {
    setOutbound(async () => new Response(BODY));
    const response = await fetch(`${ORIGIN}/sri-invalid-stronger-valid`, {
      integrity: `sha512-!!!?x sha256-${sha256}`,
    });
    expect(await response.text()).toBe(BODY);
  });

  it("rejects a mismatched digest", async () => {
    setOutbound(async () => new Response(BODY));
    await expect(
      fetch(`${ORIGIN}/sri-mismatch`, { integrity: `sha256-${"A".repeat(43)}` }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("rejects when the stronger algorithm does not match even though the weaker one does", async () => {
    setOutbound(async () => new Response(BODY));
    await expect(
      fetch(`${ORIGIN}/sri-stronger`, {
        integrity: `sha256-${sha256} sha384-${"A".repeat(64)}`,
      }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("rejects non-empty integrity on a no-cors opaque response", async () => {
    setOutbound(async () => new Response(BODY));
    await expect(
      fetch(CROSS_ORIGIN_URL, { mode: "no-cors", integrity: `sha256-${sha256}` }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("verifies a data: URL body", async () => {
    const digest = await digestBase64("SHA-256", "hello");
    const response = await fetch("data:text/plain,hello", { integrity: `sha256-${digest}` });
    expect(await response.text()).toBe("hello");
    await expect(
      fetch("data:text/plain,hello", { integrity: `sha256-${"A".repeat(43)}` }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("ignores a malformed, non-base64 integrity token (W3C SRI §3.3.1)", async () => {
    for (const integrity of ["sha256-...", "sha256-!!!", "sha256-"]) {
      setOutbound(async () => new Response(BODY));
      const response = await fetch(`${ORIGIN}/sri-malformed`, { integrity });
      expect(await response.text()).toBe(BODY);
    }
  });
});

describe("fetch bad ports", () => {
  it("classifies Fetch §2.9 bad ports", () => {
    for (const port of [0, 1, 22, 25, 6667, 10080]) {
      expect(FETCH_BAD_PORTS.has(port)).toBe(true);
      expect(isFetchBadPort(new URL(`http://example.test:${port}/`))).toBe(true);
    }
    expect(isFetchBadPort(new URL("http://example.test:21/"))).toBe(true);
    // An ftp: URL's default port is the only exemption.
    expect(isFetchBadPort(new URL("ftp://example.test/"))).toBe(false);
    expect(isFetchBadPort(new URL("ftp://example.test:21/"))).toBe(false);
    expect(isFetchBadPort(new URL("https://example.test/"))).toBe(false);
    expect(isFetchBadPort(new URL("http://example.test:8080/"))).toBe(false);
  });

  it("rejects a fetch to a blocked port before egress", async () => {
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
  });

  it("rejects a redirect to a blocked port", async () => {
    setOutbound(
      async () =>
        new Response(null, { status: 302, headers: { location: "http://example.test:22/" } }),
    );
    await expect(fetch(HOP_URL)).rejects.toBeInstanceOf(TypeError);
  });

  it("does not block a bad port in the Request constructor", () => {
    expect(new Request("http://example.test:22/").url).toBe("http://example.test:22/");
    expect(Reflect.get(new Request("http://example.test:22/", { mode: "no-cors" }), "mode")).toBe(
      "no-cors",
    );
  });

  it("allows a safe port and the https default port", async () => {
    setOutbound(async () => new Response("ok"));
    expect((await fetch("http://example.test:8080/")).status).toBe(200);
    expect((await fetch("https://example.test/")).status).toBe(200);
  });
});

describe("fetch redirect origin and Response.redirect", () => {
  it("sets Origin: null on the hop after a cross-origin leg", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === CROSS_ORIGIN_URL) {
        return new Response(null, { status: 302, headers: { location: TARGET_URL } });
      }
      return new Response("ok");
    });

    const response = await fetch(CROSS_ORIGIN_URL, { mode: "cors" });
    expect(await response.text()).toBe("ok");

    const hop = calls[1];
    if (!hop) throw new Error("expected a redirected hop");
    const headers = requestHeaderMap(hop);
    expect(headers.get("origin")).toBe("null");
    expect(headers.get("x-kitesurf-page-origin")).toBe("null");
  });

  it("keeps Origin on a cross-origin hop without an opaque leg", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === HOP_URL) {
        return new Response(null, { status: 302, headers: { location: CROSS_ORIGIN_URL } });
      }
      return new Response("ok");
    });

    await fetch(HOP_URL);
    const hop = calls[1];
    if (!hop) throw new Error("expected a redirected hop");
    expect(requestHeaderMap(hop).get("origin")).toBe(ORIGIN);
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

  it("builds redirect responses with an empty statusText and immutable headers", () => {
    for (const status of [301, 302, 303, 307, 308]) {
      const response = Response.redirect(`${ORIGIN}/next`, status);
      expect(response.status).toBe(status);
      expect(response.statusText).toBe("");
      expect(() => response.headers.set("x-test", "1")).toThrow(TypeError);
    }
  });

  it("rejects a non-redirect status with RangeError and an invalid URL with TypeError", () => {
    expect(() => Response.redirect(`${ORIGIN}/next`, 200)).toThrow(RangeError);
    expect(() => Response.redirect(`${ORIGIN}/next`, 404)).toThrow(RangeError);
    expect(() => Response.redirect("http://[", 302)).toThrow(TypeError);
  });
});

describe("fetch body methods", () => {
  it("strips a UTF-8 byte order mark split across chunks in json()", async () => {
    const response = chunkedResponse([new Uint8Array([0xef]), new Uint8Array([0xbb, 0xbf, 0x31])]);
    expect(await response.json()).toBe(1);
    expect(response.bodyUsed).toBe(true);
  });

  it("parses ordinary JSON and rejects malformed JSON", async () => {
    expect(await new Response('{"a":1}').json()).toEqual({ a: 1 });
    await expect(new Response("not json").json()).rejects.toBeInstanceOf(SyntaxError);
  });

  it("resolves text() and json() with Object.prototype.then poisoned", async () => {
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

  it("returns the body bytes from bytes() and disturbs the body", async () => {
    const response = new Response("abc");
    const bytes = await response.bytes();
    expect(bytes).toBeInstanceOf(Uint8Array);
    expect(new TextDecoder().decode(bytes)).toBe("abc");
    expect(response.bodyUsed).toBe(true);
  });

  it("rejects instead of throwing for a foreign bytes() receiver", async () => {
    const bytesMethod = Response.prototype.bytes;
    let pending: Promise<Uint8Array> | null = null;
    expect(() => {
      pending = Reflect.apply(bytesMethod, {}, []);
    }).not.toThrow();
    if (!pending) throw new Error("expected a rejected promise");
    await expect(pending).rejects.toBeInstanceOf(TypeError);
  });

  it("serializes an empty FormData as empty text and round-trips it", async () => {
    const text = await new Response(new FormData()).text();
    expect(text).toBe("");

    const parsed = await new Response(new FormData()).formData();
    expect([...parsed.entries()]).toEqual([]);
  });

  it("preserves a BOM in a multipart field value", async () => {
    const body = '--b\r\nContent-Disposition: form-data; name="field"\r\n\r\n\uFEFFvalue\r\n--b--';
    const formData = await multipartResponse(body).formData();
    expect(formData.get("field")).toBe("\uFEFFvalue");
  });

  it("accepts transport padding and a missing epilogue", async () => {
    const body = '--b \t\r\nContent-Disposition: form-data; name="a"\r\n\r\n1\r\n--b-- \t';
    expect(parseMultipart(body).get("a")).toBe("1");
    expect(parseMultipart("--b--").get("a")).toBeNull();
    expect([...parseMultipart("--b--\r\n").entries()]).toEqual([]);
  });

  it("keeps a CRLF inside a part value that is not a delimiter", async () => {
    const body = '--b\r\nContent-Disposition: form-data; name="a"\r\n\r\nline1\r\nline2\r\n--b--';
    expect(parseMultipart(body).get("a")).toBe("line1\r\nline2");
  });

  it("defaults a file part's type to text/plain and keeps an explicit one", async () => {
    const missingType =
      '--b\r\nContent-Disposition: form-data; name="file"; filename="a.txt"\r\n\r\ncontent\r\n--b--';
    const plain = await multipartResponse(missingType).formData();
    const plainFile = plain.get("file");
    expect(plainFile).toBeInstanceOf(File);
    if (!(plainFile instanceof File)) throw new Error("expected a File");
    expect(plainFile.name).toBe("a.txt");
    expect(plainFile.type).toBe("text/plain");
    expect(await plainFile.text()).toBe("content");

    const explicitType =
      '--b\r\nContent-Disposition: form-data; name="file"; filename="a.txt"\r\nContent-Type: text/plain;charset=utf-8\r\n\r\ncontent\r\n--b--';
    const typed = (await multipartResponse(explicitType).formData()).get("file");
    if (!(typed instanceof File)) throw new Error("expected a File");
    expect(typed.type).toBe("text/plain;charset=utf-8");
  });

  it("rejects the invalid multipart shapes from response-form-data.html", async () => {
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
  });

  it("marks bodyUsed on every formData() rejection", async () => {
    const wrongType = new Response("raw", { headers: { "content-type": "text/plain" } });
    await expect(wrongType.formData()).rejects.toBeInstanceOf(TypeError);
    expect(wrongType.bodyUsed).toBe(true);

    const noBoundary = new Response("raw", { headers: { "content-type": "multipart/form-data" } });
    await expect(noBoundary.formData()).rejects.toBeInstanceOf(TypeError);
    expect(noBoundary.bodyUsed).toBe(true);
  });
});

describe("fetch Headers.getSetCookie", () => {
  it("returns every Set-Cookie value in order and ignores Set-Cookie2", () => {
    const headers = new Headers();
    headers.append("set-cookie", "a=b");
    headers.append("set-cookie", "c=d");
    headers.append("set-cookie2", "e=f");
    expect(headers.getSetCookie()).toEqual(["a=b", "c=d"]);
  });

  it("returns no Set-Cookie values for a response guard", () => {
    const response = new Response("", { headers: { "set-cookie": "a=b" } });
    expect(response.headers.getSetCookie()).toEqual([]);
  });

  it("throws TypeError on a foreign receiver", () => {
    const method = Headers.prototype.getSetCookie;
    expect(() => Reflect.apply(method, {}, [])).toThrow(TypeError);
    expect(Headers.prototype.getSetCookie.name).toBe("getSetCookie");
    expect(Headers.prototype.getSetCookie.length).toBe(0);
  });
});

describe("fetch no-cors initial header caps", () => {
  it("enforces the 128-byte per-header cap and drops non-safelisted names", () => {
    const request = new Request("https://example.test/", {
      mode: "no-cors",
      headers: {
        accept: "a".repeat(128),
        "accept-language": "b".repeat(129),
        "x-extra": "kept-out",
      },
    });
    expect(request.headers.get("accept")).toBe("a".repeat(128));
    expect(request.headers.get("accept-language")).toBeNull();
    expect(request.headers.get("x-extra")).toBeNull();
  });

  it("keeps every safelisted header under the 1024-byte combined cap", () => {
    const request = new Request("https://example.test/", {
      mode: "no-cors",
      headers: [
        ["accept", "a".repeat(128)],
        ["accept-language", "b".repeat(128)],
        ["content-language", "c".repeat(128)],
        ["content-type", "text/plain"],
      ],
    });
    expect(request.headers.get("accept")).toBe("a".repeat(128));
    expect(request.headers.get("accept-language")).toBe("b".repeat(128));
    expect(request.headers.get("content-language")).toBe("c".repeat(128));
    expect(request.headers.get("content-type")).toBe("text/plain");
  });
});

describe("fetch data: URLs", () => {
  it("percent-decodes, defaults the MIME type and strips the fragment", async () => {
    const decoded = await fetch("data:text/plain,hello%20world");
    expect(await decoded.text()).toBe("hello world");
    expect(decoded.headers.get("content-type")).toBe("text/plain");

    const defaulted = await fetch("data:,hello");
    expect(defaulted.headers.get("content-type")).toBe("text/plain;charset=US-ASCII");
    expect(await defaulted.text()).toBe("hello");

    const fragment = await fetch("data:text/plain,hi#frag");
    expect(fragment.url).toBe("data:text/plain,hi");
    expect(await fragment.text()).toBe("hi");
  });

  it("decodes padded, unpadded and whitespace-containing base64", async () => {
    expect(await (await fetch("data:text/plain;base64,aGVsbG8=")).text()).toBe("hello");
    expect(await (await fetch("data:text/plain;base64,aGVsbG8")).text()).toBe("hello");
    expect(await (await fetch("data:text/plain;base64,aGVs bG8=")).text()).toBe("hello");
  });

  it("rejects invalid base64 and handles HEAD and POST on data: URLs", async () => {
    await expect(fetch("data:text/plain;base64,!!!!")).rejects.toBeInstanceOf(TypeError);
    const post = await fetch("data:text/plain,hi", { method: "POST" });
    expect(post.status).toBe(200);
    expect(await post.text()).toBe("hi");

    const head = await fetch("data:text/plain,hi", { method: "HEAD" });
    expect(await head.text()).toBe("");
  });
});

describe("fetch preserved invariants", () => {
  it("still enforces the 64 KiB keepalive quota and releases it", async () => {
    setOutbound(async () => new Response("ok"));
    await expect(
      fetch("https://example.test/", {
        method: "POST",
        body: "a".repeat(65537),
        keepalive: true,
      }),
    ).rejects.toBeInstanceOf(TypeError);

    const allowed = await fetch("https://example.test/", {
      method: "POST",
      body: "a".repeat(65536),
      keepalive: true,
    });
    expect(allowed.status).toBe(200);
  });

  it("still reports a completed network fetch to the timing hook", async () => {
    setOutbound(
      async () =>
        new Response("ok", {
          status: 200,
          headers: { "content-type": "text/plain", "content-length": "2" },
        }),
    );
    const samples: FetchTimingSample[] = [];
    setFetchTimingHook((sample) => samples.push(sample));

    await fetch(`${ORIGIN}/timed`);

    expect(samples).toHaveLength(1);
    expect(samples[0]?.responseStatus).toBe(200);
    expect(samples[0]?.encodedBodySize).toBe(2);
  });

  it("still strips page-supplied x-kitesurf-* carriers", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      return new Response("ok");
    });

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

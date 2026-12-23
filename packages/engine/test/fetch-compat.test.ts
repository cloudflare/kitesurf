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
  }
}

function textStreamOf(source: object): ReadableStream<string> {
  const method: unknown = Reflect.get(source, "textStream");
  if (typeof method !== "function") throw new Error("textStream is not installed");
  return Reflect.apply(method, source, []) as ReadableStream<string>;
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

const { installFetchShim, resetKeepaliveInflightBytes, setFetchTimingHook } =
  (await vi.importActual("../../page-script/src/fetch-shim.ts")) as {
    installFetchShim: () => void;
    resetKeepaliveInflightBytes: () => void;
    setFetchTimingHook: (hook: ((sample: FetchTimingSample) => void) | null) => void;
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
});

function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve: () => void = () => {};
  const promise = new Promise<void>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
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

describe("fetch forbidden and CORS-safelisted headers", () => {
  it("strips compression-dictionary headers and keeps neighbours", () => {
    const request = new Request("https://example.com/", {
      headers: {
        "Available-Dictionary": "abc",
        "Dictionary-ID": "dictionary",
        "X-Available-Dictionary": "keep",
        "Accept-Language": "en-US",
      },
    });

    expect(request.headers.get("available-dictionary")).toBeNull();
    expect(request.headers.get("dictionary-id")).toBeNull();
    expect(request.headers.get("x-available-dictionary")).toBe("keep");
    expect(request.headers.get("accept-language")).toBe("en-US");
  });

  it("applies the no-cors per-header validators", () => {
    const unsafeLanguage = new Request("https://example.com/", {
      mode: "no-cors",
      headers: { "Accept-Language": "en;q=1!" },
    });
    expect(unsafeLanguage.headers.get("accept-language")).toBeNull();

    const safeLanguage = new Request("https://example.com/", {
      mode: "no-cors",
      headers: { "Accept-Language": "en-US, en;q=0.9" },
    });
    expect(safeLanguage.headers.get("accept-language")).toBe("en-US, en;q=0.9");

    const quotedContentType = new Request("https://example.com/", {
      mode: "no-cors",
      headers: { "Content-Type": 'text/plain; charset="utf-8"' },
    });
    expect(quotedContentType.headers.get("content-type")).toBeNull();

    const safeContentType = new Request("https://example.com/", {
      mode: "no-cors",
      headers: { "Content-Type": "text/plain; charset=utf-8" },
    });
    expect(safeContentType.headers.get("content-type")).toBe("text/plain; charset=utf-8");
  });

  it("enforces the 128-byte per-header combined cap under no-cors per Fetch §2.2.2", () => {
    const request = new Request("https://example.com/", {
      mode: "no-cors",
      headers: {
        accept: "a".repeat(128),
        "accept-language": "a".repeat(128),
        "content-language": "a".repeat(128),
        "content-type": "text/plain;" + "a".repeat(117),
      },
    });
    // Appending onto a header already at the 128-byte Fetch §2.2.2 safelist limit is rejected.
    request.headers.append("accept", "b");
    expect(request.headers.get("accept")?.length).toBe(128);
  });

  it("does not cap combined values under a cors guard", () => {
    const request = new Request("https://example.com/", {
      mode: "cors",
      headers: { accept: "a".repeat(128) },
    });
    request.headers.append("accept", "b".repeat(600));

    expect(request.headers.get("accept")?.length).toBe(128 + 2 + 600);
  });
});

describe("fetch method preservation and redirects", () => {
  it("normalizes only the standard methods", () => {
    expect(new Request("https://example.com/", { method: "get" }).method).toBe("GET");
    expect(new Request("https://example.com/", { method: "patcH" }).method).toBe("patcH");
    expect(new Request("https://example.com/", { method: "TESTING" }).method).toBe("TESTING");
  });

  it("downgrades a 303 from POST to GET and strips content headers", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === HOP_URL) {
        return new Response(null, { status: 303, headers: { location: TARGET_URL } });
      }
      return new Response("ok", { status: 200 });
    });

    const response = await fetch(HOP_URL, {
      method: "POST",
      body: "payload",
      headers: {
        "content-type": "text/plain",
        "content-language": "en",
        "content-location": "/x",
        "content-encoding": "identity",
      },
    });
    expect(await response.text()).toBe("ok");

    const second = calls[1];
    if (!second) throw new Error("expected a redirected hop");
    expect(second.method).toBe("GET");
    expect(second.body).toBeNull();
    const names = requestHeaderNames(second);
    for (const name of [
      "content-encoding",
      "content-language",
      "content-length",
      "content-location",
      "content-type",
    ]) {
      expect(names).not.toContain(name);
    }
  });

  it("downgrades a 302 from POST to GET", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === HOP_URL) {
        return new Response(null, { status: 302, headers: { location: TARGET_URL } });
      }
      return new Response("ok", { status: 200 });
    });

    await fetch(HOP_URL, {
      method: "POST",
      body: "payload",
      headers: { "content-type": "text/plain" },
    });

    const second = calls[1];
    if (!second) throw new Error("expected a redirected hop");
    expect(second.method).toBe("GET");
    expect(second.body).toBeNull();
    expect(requestHeaderNames(second)).not.toContain("content-type");
  });

  it("downgrades a 303 from a custom method to GET", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === HOP_URL) {
        return new Response(null, { status: 303, headers: { location: TARGET_URL } });
      }
      return new Response("ok", { status: 200 });
    });

    await fetch(HOP_URL, { method: "TESTING", body: "payload" });

    const second = calls[1];
    if (!second) throw new Error("expected a redirected hop");
    expect(second.method).toBe("GET");
    expect(second.body).toBeNull();
  });

  it("preserves POST, body and content headers across a 307", async () => {
    const calls: SessionOutboundRequest[] = [];
    setOutbound(async (request) => {
      calls.push(request);
      if (request.url === HOP_URL) {
        return new Response(null, { status: 307, headers: { location: TARGET_URL } });
      }
      return new Response("ok", { status: 200 });
    });

    await fetch(HOP_URL, {
      method: "POST",
      body: "payload",
      headers: { "content-type": "text/plain" },
    });

    const second = calls[1];
    if (!second) throw new Error("expected a redirected hop");
    expect(second.method).toBe("POST");
    expect(new TextDecoder().decode(second.body as ArrayBuffer)).toBe("payload");
    expect(
      second.headers.some(
        ([name, value]) => name.toLowerCase() === "content-type" && value === "text/plain",
      ),
    ).toBe(true);
  });

  it("rejects empty Location in follow and error modes and returns an opaque redirect in manual mode", async () => {
    for (const status of [301, 302, 303, 307, 308]) {
      setOutbound(async () => new Response(null, { status, headers: { location: "" } }));

      await expect(fetch(HOP_URL)).rejects.toBeInstanceOf(TypeError);
      await expect(fetch(HOP_URL, { redirect: "error" })).rejects.toBeInstanceOf(TypeError);

      const manual = await fetch(HOP_URL, { redirect: "manual" });
      expect(manual.type).toBe("opaqueredirect");
      expect(manual.status).toBe(0);
    }
  });

  it("returns a 302 without Location to the page", async () => {
    setOutbound(async () => new Response("body", { status: 302 }));

    const response = await fetch(HOP_URL);

    expect(response.status).toBe(302);
    expect(await response.text()).toBe("body");
  });

  it("does not follow a cross-origin opaque redirect body", async () => {
    setOutbound(
      async () =>
        new Response(
          new ReadableStream<Uint8Array>({
            cancel() {},
          }),
          { status: 200 },
        ),
    );

    const response = await fetch(CROSS_ORIGIN_URL, { mode: "no-cors" });
    expect(response.type).toBe("opaque");
    expect(response.status).toBe(0);
  });
});

describe("fetch request disturbed lifecycle", () => {
  it("disturbs the source request when constructing from it", () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request);

    expect(request.bodyUsed).toBe(true);
    expect(() => new Request(request)).toThrow(TypeError);
  });

  it("allows a replacement body on a disturbed request", () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request);

    const replacement = new Request(request, { method: "POST", body: "replacement" });
    expect(replacement.method).toBe("POST");
  });

  it("does not disturb a request whose init supplies a new body", () => {
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request, { method: "POST", body: "replacement" });

    expect(request.bodyUsed).toBe(false);
  });

  it("rejects fetching a disturbed request", async () => {
    setOutbound(async () => new Response("ok", { status: 200 }));
    const request = new Request("https://example.com/", { method: "POST", body: "hi" });
    new Request(request);

    await expect(fetch(request)).rejects.toBeInstanceOf(TypeError);
  });

  it("does not disturb a request without a body", async () => {
    setOutbound(async () => new Response("ok", { status: 200 }));
    const request = new Request("https://example.com/");
    new Request(request);

    expect(request.bodyUsed).toBe(false);
    const response = await fetch(request);
    expect(response.status).toBe(200);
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
  it("accepts 64 KiB and rejects 64 KiB plus one byte", async () => {
    setOutbound(async () => new Response("ok", { status: 200 }));

    const allowed = await fetch("https://example.com/", {
      method: "POST",
      body: "a".repeat(65536),
      keepalive: true,
    });
    expect(allowed.status).toBe(200);

    await expect(
      fetch("https://example.com/", {
        method: "POST",
        body: "a".repeat(65537),
        keepalive: true,
      }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("counts concurrent keepalive bodies against one budget", async () => {
    const gate = deferred();
    let callCount = 0;
    setOutbound(async () => {
      callCount += 1;
      if (callCount === 1) await gate.promise;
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

    gate.resolve();
    await first;

    const after = await fetch("https://example.com/", {
      method: "POST",
      body: "a".repeat(40000),
      keepalive: true,
    });
    expect(after.status).toBe(200);
  });

  it("does not count a non-keepalive body", async () => {
    setOutbound(async () => new Response("ok", { status: 200 }));

    const response = await fetch("https://example.com/", {
      method: "POST",
      body: "a".repeat(70000),
    });
    expect(response.status).toBe(200);
  });
});

describe("fetch textStream and split byte-order marks", () => {
  it("decodes a split UTF-8 BOM through text and textStream", async () => {
    const chunks = [new Uint8Array([0xef]), new Uint8Array([0xbb]), new Uint8Array([0xbf, 0x61])];

    expect(await chunkedResponse(chunks).text()).toBe("a");

    const response = chunkedResponse(chunks);
    const stream = textStreamOf(response);
    expect(response.bodyUsed).toBe(true);
    expect(await readTextStream(stream)).toBe("a");
  });

  it("strips only the first of two BOMs", async () => {
    const bytes = new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x61]);
    expect(await chunkedResponse([bytes]).text()).toBe("\uFEFFa");
    expect(await readTextStream(textStreamOf(chunkedResponse([bytes])))).toBe("\uFEFFa");
  });

  it("keeps a non-BOM prefix as a replacement character", async () => {
    // Spec expected "\uFFFD\uFFFDA", but EF BB is one incomplete 3-byte sequence, so the UTF-8
    // decoder emits a single U+FFFD before the ASCII "A".
    const bytes = new Uint8Array([0xef, 0xbb, 0x41]);
    expect(await chunkedResponse([bytes]).text()).toBe("\uFFFDA");
  });

  it("throws for a consumed or locked body", async () => {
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
  });

  it("returns fresh empty streams for a null body", async () => {
    const response = new Response();
    const first = textStreamOf(response);
    const second = textStreamOf(response);

    expect(first).not.toBe(second);
    expect(response.bodyUsed).toBe(false);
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

  it("parses a urlencoded body with a non-UTF-8 charset", async () => {
    const formData = await new Response("a=1&b=2", {
      headers: { "content-type": "application/x-www-form-urlencoded; charset=latin1" },
    }).formData();

    expect(formData.get("a")).toBe("1");
    expect(formData.get("b")).toBe("2");
  });

  it("rejects formData for an unsupported content type", async () => {
    await expect(
      new Response("raw", { headers: { "content-type": "text/plain" } }).formData(),
    ).rejects.toBeInstanceOf(TypeError);
  });
});

describe("fetch timing hook", () => {
  it("reports a completed network fetch", async () => {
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
    const sample = samples[0];
    if (!sample) throw new Error("expected a timing sample");
    expect(sample.initiatorType).toBe("fetch");
    expect(sample.responseStatus).toBe(200);
    expect(sample.contentType).toBe("text/plain");
    expect(sample.encodedBodySize).toBe(2);
  });
});

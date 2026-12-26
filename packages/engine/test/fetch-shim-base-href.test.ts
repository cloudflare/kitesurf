// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// page-script modules load through vi.importActual: engine's tsconfig must not type-check them.

import type { SessionOutbound } from "@kitesurf/jsrpc-types/page-script";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const { installFetchShim } = (await vi.importActual("../../page-script/src/fetch-shim.ts")) as {
  installFetchShim: () => void;
};
const { cancelSessionResponseBodies, clearSessionOutbound, setSessionOutbound } =
  (await vi.importActual("../../page-script/src/session-outbound.ts")) as {
    cancelSessionResponseBodies: () => void;
    clearSessionOutbound: (stub: SessionOutbound) => void;
    setSessionOutbound: (stub: SessionOutbound) => void;
  };
const { captureTrustedFetch, trustedFetch } = (await vi.importActual(
  "../../page-script/src/trusted-fetch.ts",
)) as {
  captureTrustedFetch: () => void;
  trustedFetch: (
    input: string,
    init?: RequestInit,
    meta?: { resourceType?: string },
  ) => Promise<Response>;
};
const stateModule = (await vi.importActual("../../page-script/src/state.ts")) as {
  getDocumentBaseUrl: () => string;
  state: {
    pageUrl: string;
    documentUrl: string;
    documentOrigin: string;
    document: { baseURI?: string } | null;
  };
};
const { getDocumentBaseUrl, state } = stateModule;

const PAGE_URL = "https://origin.test/app/routes/detail";
const BASE_URL = "https://origin.test/app/";
const CROSS_ORIGIN_BASE = "https://cdn.other.test/assets/";
const WORKER_URL = "https://origin.test/workers/bg.js";

const originalFetch = globalThis.fetch;
const originalPageUrl = state.pageUrl;
const originalDocumentUrl = state.documentUrl;
const originalDocumentOrigin = state.documentOrigin;
const originalDocument = state.document;

beforeAll(() => {
  installFetchShim();
  captureTrustedFetch();
});

beforeEach(() => {
  state.pageUrl = PAGE_URL;
  state.documentUrl = PAGE_URL;
  state.documentOrigin = new URL(PAGE_URL).origin;
  state.document = { baseURI: BASE_URL };
});

afterAll(() => {
  globalThis.fetch = originalFetch;
  state.pageUrl = originalPageUrl;
  state.documentUrl = originalDocumentUrl;
  state.documentOrigin = originalDocumentOrigin;
  state.document = originalDocument;
});

let installed: SessionOutbound | null = null;

afterEach(() => {
  cancelSessionResponseBodies();
  if (installed) clearSessionOutbound(installed);
  installed = null;
});

describe("fetch shim <base href> resolution", () => {
  it("resolves new Request and fetch against document.baseURI", async () => {
    const seenUrls: string[] = [];
    installed = async (request) => {
      seenUrls.push(request.url);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    const request = new Request("api/items");
    expect(request.url).toBe("https://origin.test/app/api/items");

    const response = await fetch("api/items");
    expect(response.status).toBe(200);
    expect(response.type).toBe("basic");
    expect(seenUrls).toEqual(["https://origin.test/app/api/items"]);
  });

  it("rejects new Request when <base href> contains credentials", () => {
    state.document = { baseURI: "https://user:pass@origin.test/app/" };

    expect(() => new Request("api/items")).toThrow(TypeError);
  });

  it("rejects fetch when <base href> contains credentials", async () => {
    state.document = { baseURI: "https://user:pass@origin.test/app/" };
    const seenUrls: string[] = [];
    installed = async (request) => {
      seenUrls.push(request.url);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    await expect(fetch("api/items")).rejects.toThrow(TypeError);
    await expect(fetch("https://user:pass@origin.test/app/api/items")).rejects.toThrow(TypeError);
    expect(seenUrls).toEqual([]);
  });

  it("sends engine requests through trustedFetch with the credentials stripped", async () => {
    state.document = { baseURI: "https://user:pass@origin.test/app/" };
    const seenUrls: string[] = [];
    installed = async (request) => {
      seenUrls.push(request.url);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    const xhrLike = await trustedFetch("https://user:pass@origin.test/app/api/items", undefined, {
      resourceType: "XHR",
    });
    expect(xhrLike.status).toBe(200);
    const workerLike = await trustedFetch("https://user:pass@origin.test/app/worker.js");
    expect(workerLike.status).toBe(200);
    const relative = await trustedFetch("chunk.js", undefined, { resourceType: "Script" });
    expect(relative.status).toBe(200);
    expect(seenUrls).toEqual([
      "https://origin.test/app/api/items",
      "https://origin.test/app/worker.js",
      "https://origin.test/app/chunk.js",
    ]);
    // Page fetch() under the same base still refuses.
    await expect(fetch("api/items")).rejects.toThrow(TypeError);
    expect(seenUrls).toHaveLength(3);
  });

  it("follows a relative redirect for an engine request under a credentialed base", async () => {
    state.document = { baseURI: "https://user:pass@origin.test/app/" };
    const seenUrls: string[] = [];
    installed = async (request) => {
      seenUrls.push(request.url);
      if (seenUrls.length === 1) {
        return new Response(null, { status: 302, headers: { location: "next.json" } });
      }
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    const response = await trustedFetch("first.json", undefined, { resourceType: "XHR" });
    expect(response.status).toBe(200);
    expect(seenUrls).toEqual([
      "https://origin.test/app/first.json",
      "https://origin.test/app/next.json",
    ]);
  });

  it("resolves an explicit relative referrer against document.baseURI", async () => {
    const carriers: Array<string | undefined> = [];
    installed = async (request) => {
      const header = request.headers.find(([k]) => k.toLowerCase() === "x-kitesurf-referrer");
      carriers.push(header?.[1]);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    // Workers' RequestInit omits referrer, but page code passes it and the shim reads it.
    const init = { method: "GET", referrer: "sub/ref" };
    await fetch("api/items", init);
    await fetch(new Request("api/items", init));
    expect(carriers).toEqual([
      "https://origin.test/app/sub/ref",
      "https://origin.test/app/sub/ref",
    ]);
  });

  it("keeps the committed document as the referrer while a navigation is pending", async () => {
    state.pageUrl = "https://other.test/login";
    const carriers: Array<string | undefined> = [];
    installed = async (request) => {
      const header = request.headers.find(([k]) => k.toLowerCase() === "x-kitesurf-referrer");
      carriers.push(header?.[1]);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    const init: RequestInit & { referrerPolicy: string } = {
      method: "GET",
      referrerPolicy: "unsafe-url",
    };
    await fetch("api/items", init);
    expect(carriers).toEqual([PAGE_URL]);
  });

  it("keeps document origin checks when <base href> is cross-origin", async () => {
    state.document = { baseURI: CROSS_ORIGIN_BASE };

    const seen: Array<{ url: string; headers: Map<string, string> }> = [];
    installed = async (request) => {
      seen.push({
        url: request.url,
        headers: new Map(request.headers.map(([k, v]): [string, string] => [k.toLowerCase(), v])),
      });
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    expect(new Request("data.json").url).toBe("https://cdn.other.test/assets/data.json");

    // Workers' RequestInit omits mode, but page code passes it and the shim reads it.
    const sameOriginInit = { method: "GET", mode: "same-origin" };
    await expect(fetch("data.json", sameOriginInit)).rejects.toThrow(TypeError);
    expect(seen).toHaveLength(0);

    const corsResponse = await fetch("data.json");
    expect(corsResponse.type).toBe("cors");
    expect(seen).toHaveLength(1);
    const first = seen[0];
    expect(first?.url).toBe("https://cdn.other.test/assets/data.json");
    expect(first?.headers.get("origin")).toBe("https://origin.test");
    expect(first?.headers.get("x-kitesurf-page-origin")).toBe("https://origin.test");

    const noCorsInit = { method: "GET", mode: "no-cors" };
    const opaqueResponse = await fetch("data.json", noCorsInit);
    expect(opaqueResponse.type).toBe("opaque");
    expect(opaqueResponse.status).toBe(0);
  });

  it("falls back to state.pageUrl in worker realms without a document", async () => {
    state.document = null;
    state.documentUrl = "";
    state.pageUrl = WORKER_URL;

    expect(getDocumentBaseUrl()).toBe(WORKER_URL);
    expect(new Request("chunk.json").url).toBe("https://origin.test/workers/chunk.json");

    const seenUrls: string[] = [];
    installed = async (request) => {
      seenUrls.push(request.url);
      return new Response("ok", { status: 200 });
    };
    setSessionOutbound(installed);

    await fetch("chunk.json");
    expect(seenUrls).toEqual(["https://origin.test/workers/chunk.json"]);
  });
});

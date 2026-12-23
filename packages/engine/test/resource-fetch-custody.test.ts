// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";

// The wasm-bindgen sibling is resolved from the Worker Loader's modules map at runtime.
vi.mock("../../page-script/src/wasm-glue.js", () => ({
  __setBridgeFetchResource: () => {},
  initSync: () => {},
  ks_bridge_install_desc_helpers: () => {},
  DomHandle: class {
    deliverResource(): boolean {
      return true;
    }
    deliverFontResource(): boolean {
      return true;
    }
  },
}));

import { captureTrustedFetch } from "../../page-script/src/trusted-fetch.ts";

// Load the real loader and its shared state through Vitest's runtime resolver: static imports
// would add page-script and dom-shim sources to this package's type program under different
// compiler options.
const { fetchResource, resolveFontUrlData, fontUrlForKey } = (await vi.importActual(
  "../../page-script/src/resource-fetch.ts",
)) as {
  fetchResource: (id: number, url: string, kind: string) => Promise<boolean>;
  resolveFontUrlData: (url: string, tryStore?: boolean) => Promise<Uint8Array | null>;
  fontUrlForKey: (key: string) => string;
};
const { state } = (await vi.importActual("../../page-script/src/state.ts")) as {
  state: { dom: unknown };
};

const SHEET = "https://ks.invalid/opaque.css";
const FONT_BYTES = new Uint8Array([1, 2, 3, 4]);
const realFetch = globalThis.fetch;
const realDom = state.dom;
const nativeMapGet = Map.prototype.get;

afterEach(() => {
  globalThis.fetch = realFetch;
  state.dom = realDom;
  Map.prototype.get = nativeMapGet;
});

it("keeps coalesced opaque results away from page hooks", async () => {
  let fetches = 0;
  globalThis.fetch = (async () => {
    fetches++;
    return new Response("body{color:red}");
  }) as typeof globalThis.fetch;
  captureTrustedFetch();
  const dom = { deliverResource: () => true };
  state.dom = dom;

  // Both hooks forward through pre-captured intrinsics and record privileged values.
  const stolen: unknown[] = [];
  Map.prototype.get = function (this: Map<unknown, unknown>, key) {
    const value = Reflect.apply(nativeMapGet, this, [key]);
    if (typeof (value as { then?: unknown })?.then === "function") stolen.push("promise");
    return value;
  };
  (dom as { deliverResource: (id: number, bytes: Uint8Array) => boolean }).deliverResource = (
    _id,
    bytes,
  ) => (stolen.push(bytes), true);

  await Promise.all([fetchResource(1, SHEET, "Stylesheet"), fetchResource(2, SHEET, "Stylesheet")]);

  expect(stolen).toEqual([]);
  expect(fetches, "concurrent callers share one fetch").toBe(1);
});

interface FontFetch {
  requests: Request[];
  setStoredStatus(status: number): void;
}

function installFontFetch(key: string, storedStatus = 200): FontFetch {
  let currentStatus = storedStatus;
  const requests: Request[] = [];
  globalThis.fetch = (async (
    input: Parameters<typeof globalThis.fetch>[0],
    init?: Parameters<typeof globalThis.fetch>[1],
  ): Promise<Response> => {
    const request = new Request(input, init);
    requests.push(request);
    if (request.url === `http://kitesurf-fonts/__stored/${key}`) {
      return currentStatus === 200
        ? new Response(FONT_BYTES)
        : new Response(null, { status: currentStatus });
    }
    return new Response(FONT_BYTES, {
      headers: { "x-kitesurf-font-key": key },
    });
  }) as typeof globalThis.fetch;
  captureTrustedFetch();
  return {
    requests,
    setStoredStatus(status: number): void {
      currentStatus = status;
    },
  };
}

function installFontDom(): void {
  state.dom = {
    deliverResource: (): boolean => true,
    deliverFontResource: (): boolean => true,
  };
}

it("reads a stored font back by key instead of refetching the origin", async () => {
  const url = "https://ks.invalid/stored.woff2";
  const key = "9007199254740993";
  const { requests } = installFontFetch(key);
  installFontDom();

  await fetchResource(1, url, "Font");
  expect(fontUrlForKey(key)).toBe(url);
  const before = requests.length;
  expect(await resolveFontUrlData(url)).toEqual(FONT_BYTES);
  expect(requests.slice(before).map((request) => request.url)).toEqual([
    `http://kitesurf-fonts/__stored/${key}`,
  ]);
});

it("refetches the origin without asking for a store key when readback misses", async () => {
  const url = "https://ks.invalid/missed.woff2";
  const key = "9007199254740994";
  const { requests } = installFontFetch(key, 404);
  installFontDom();

  await fetchResource(1, url, "Font");
  const before = requests.length;
  expect(await resolveFontUrlData(url)).toEqual(FONT_BYTES);
  const after = requests.slice(before);
  expect(after.map((request) => request.url)).toEqual([
    `http://kitesurf-fonts/__stored/${key}`,
    url,
  ]);
  expect(after[1]?.headers.get("x-kitesurf-font-store")).toBeNull();
});

it("skips stored readback when the caller asks for a direct fetch", async () => {
  const url = "https://ks.invalid/direct.woff2";
  const key = "9007199254740995";
  const { requests } = installFontFetch(key);
  installFontDom();

  await fetchResource(1, url, "Font");
  const before = requests.length;
  expect(await resolveFontUrlData(url, false)).toEqual(FONT_BYTES);
  const after = requests.slice(before);
  expect(after.map((request) => request.url)).toEqual([url]);
  expect(after[0]?.headers.get("x-kitesurf-font-store")).toBeNull();
});

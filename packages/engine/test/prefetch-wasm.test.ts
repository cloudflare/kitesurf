// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { it, expect, vi } from "vitest";

import {
  bakeWasmStringLiterals,
  prefetchWasmModules,
  scanForWasmStringLiterals,
  scanForWasmUrls,
  type WasmBake,
  type WasmStringLiteralFinder,
} from "../src/eval/prefetch-wasm.ts";

const MIB = 1024 * 1024;

function wasmModule(size: number): Uint8Array {
  // Header plus repeated empty custom sections, so the bytes validate.
  const bytes = new Uint8Array(size - ((size - 8) % 3));
  bytes.set([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  for (let i = 8; i < bytes.length; i += 3) bytes[i + 1] = 0x01;
  return bytes;
}

const miss = async () => new Response(null, { status: 404 });
function stubOutbound(routes: Record<string, () => Response>) {
  const fetcher = { fetch: async (req: Request) => routes[req.url]?.() ?? miss() } as Fetcher;
  const base = { external: false, parent: () => fetcher, loaded: () => fetcher };
  return { ...base, session: () => ({ outbound: miss, cancelBodies: () => {} }), final: miss };
}

it("bounds concurrent wasm prefetch memory", async () => {
  const a = wasmModule(30 * MIB),
    b = wasmModule(30 * MIB);
  const slow = new ReadableStream<Uint8Array>({
    async pull(c) {
      await new Promise((r) => setTimeout(r, 0)); // let the sibling read finish first
      c.enqueue(b);
      c.close();
    },
  });
  const bake = await prefetchWasmModules({
    urls: ["https://site.test/a.wasm", "https://site.test/b.wasm", "https://site.test/c.wasm"],
    pageUrl: "https://site.test/page",
    connectionId: "conn",
    cookieKey: "jar",
    sandboxOutbound: stubOutbound({
      "https://site.test/a.wasm": () => new Response(a),
      "https://site.test/b.wasm": () => new Response(slow),
      "https://site.test/c.wasm": () =>
        new Response("x".repeat(8 * 1024), {
          status: 403,
          headers: { "x-kitesurf-blocked": "policy" },
        }),
    }),
  });
  const retained = Object.values(bake.modules).reduce((n, m) => n + m.byteLength, 0);
  expect(retained).toBeLessThanOrEqual(48 * MIB);
  expect((bake.errors["https://site.test/c.wasm"] ?? "").length).toBeLessThanOrEqual(4 * 1024);
});

it("bounds wasm literal url resolution", () => {
  const longBase = "https://site.test/" + "d/".repeat(30_000);
  const repUrl = longBase + "m.wasm";
  const lit = 'WebAssembly.instantiate("m.wasm");';
  const unique = Array.from({ length: 300 }, (_, i) => `WebAssembly.instantiate("m${i}.wasm");`);
  const rows = [
    { name: "repeated", sources: [{ body: lit.repeat(300), baseUrl: longBase }], urls: [repUrl] },
    {
      name: "two bases",
      sources: [
        { body: lit, baseUrl: "https://site.test/x/" },
        { body: lit, baseUrl: "https://site.test/y/" },
      ],
      urls: ["https://site.test/x/m.wasm", "https://site.test/y/m.wasm"],
    },
    { name: "unique", sources: [{ body: unique.join(""), baseUrl: "" }], urls: [] },
  ];
  let resolutions = 0;
  vi.stubGlobal(
    "URL",
    new Proxy(URL, {
      construct: (target, args) => {
        resolutions++;
        return Reflect.construct(target, args);
      },
    }),
  );
  try {
    for (const row of rows) {
      resolutions = 0;
      expect(scanForWasmUrls(row.sources), row.name).toEqual(row.urls);
      expect(resolutions, row.name).toBeLessThanOrEqual(256);
    }
  } finally {
    vi.unstubAllGlobals();
  }
});

const HARNESS = { body: "WebAssembly.compile(bytes);" };

// A header and one custom section whose 5-byte name makes each module distinct.
function customSectionModule(i: number, payload = 0): Uint8Array {
  const name = [...i.toString(16).padStart(5, "0")].map((c) => c.charCodeAt(0));
  const size = 1 + name.length + payload;
  const leb = [];
  for (let v = size; ; v >>= 7) {
    if (v < 0x80) {
      leb.push(v);
      break;
    }
    leb.push((v & 0x7f) | 0x80);
  }
  return Uint8Array.from([
    ...[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00],
    ...leb,
    name.length,
    ...name,
    ...new Uint8Array(payload),
  ]);
}

function emptyBake(): WasmBake {
  return { modules: {}, manifest: {}, errors: {} };
}

interface FinderCall {
  source: string;
  maxLiterals: number;
  maxBytes: number;
}

// Stands in for core's Boa-based finder, which the unit-test pool cannot load.
function recordingFinder(results: Uint8Array[][]): {
  find: WasmStringLiteralFinder;
  calls: FinderCall[];
} {
  const calls: FinderCall[] = [];
  const find: WasmStringLiteralFinder = (source, maxLiterals, maxBytes) => {
    calls.push({ source, maxLiterals, maxBytes });
    return results.shift() ?? [];
  };
  return { find, calls };
}

it("parses only scripts with the escaped magic on a page that names WebAssembly", () => {
  const spellings = [
    String.raw`m("\x00\x61\x73\x6d")`,
    String.raw`m("\x00\x61\x73\x6D")`,
    String.raw`m("\0asm")`,
    String.raw`m("\x00asm")`,
  ];
  const misses = [String.raw`m("\x00\x61\x73\x6e")`, `m("asm")`, String.raw`m("\x00\x61\x73")`];
  const sources = [...spellings, ...misses].map((body) => ({ body }));
  const { find, calls } = recordingFinder([]);
  expect(scanForWasmStringLiterals(sources, find)).toEqual([]);
  expect(calls).toEqual([]);
  scanForWasmStringLiterals([HARNESS, ...sources], find);
  expect(calls.map((c) => c.source)).toEqual(spellings);
});

it("skips scripts over the parse cap and splits the scan budget across scripts", () => {
  const huge = { body: String.raw`m("\0asm")` + " ".repeat(6 * MIB) };
  const first = [customSectionModule(1), customSectionModule(2)];
  const { find, calls } = recordingFinder([first, [], [customSectionModule(3)]]);
  const throws: WasmStringLiteralFinder = (...args) => {
    if (args[0].includes("throws")) throw new Error("trap");
    return find(...args);
  };
  const found = scanForWasmStringLiterals(
    [
      HARNESS,
      huge,
      { body: String.raw`a("\0asm")` },
      { body: String.raw`throws("\0asm")` },
      { body: String.raw`b("\0asm")` },
      { body: String.raw`c("\0asm")` },
    ],
    throws,
  );
  expect(found).toEqual([...first, customSectionModule(3)]);
  const sent = first[0]!.length + first[1]!.length;
  expect(calls.map(({ maxLiterals, maxBytes }) => [maxLiterals, maxBytes])).toEqual([
    [8192, 16 * MIB],
    [8190, 16 * MIB - sent],
    [8190, 16 * MIB - sent],
  ]);
});

it("bakes string literal modules once per digest", async () => {
  const lits = [customSectionModule(7), customSectionModule(7), customSectionModule(8)];
  const bake = await bakeWasmStringLiterals(lits, emptyBake());
  expect(Object.keys(bake.modules)).toHaveLength(2);
  expect(bake.errors).toEqual({});
});

it("bakes only valid string literal modules, within the module-count cap", async () => {
  const invalid = Uint8Array.from([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x01, 0x7f,
  ]);
  const lits = [invalid, ...Array.from({ length: 4100 }, (_, i) => customSectionModule(i))];
  const bake = await bakeWasmStringLiterals(lits, emptyBake());
  expect(Object.keys(bake.modules)).toHaveLength(4096);
  expect(Object.keys(bake.manifest)).toHaveLength(4096);
  expect(bake.errors).toEqual({
    "inline-wasm@string":
      "1× skipped: failed WebAssembly.validate; 4× skipped: wasm bake module-count cap reached",
  });
});

it("bakes string literal modules within their byte budget", async () => {
  const lits = Array.from({ length: 9 }, (_, i) => customSectionModule(i, MIB));
  const bake = await bakeWasmStringLiterals(lits, emptyBake());
  expect(Object.keys(bake.modules)).toHaveLength(7);
  expect(bake.errors).toEqual({
    "inline-wasm@string": "2× skipped: total .wasm bake budget exceeded",
  });
});

it("tests the escaped magic in linear time", () => {
  const near = String.raw`\x00\x61\x73`.repeat(20_000);
  const { find, calls } = recordingFinder([]);
  const started = performance.now();
  scanForWasmStringLiterals([HARNESS, { body: near }], find);
  expect(performance.now() - started).toBeLessThan(100);
  expect(calls).toEqual([]);
});

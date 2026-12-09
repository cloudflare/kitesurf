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

function scan(...bodies: string[]): Uint8Array[] {
  return scanForWasmStringLiterals([HARNESS, ...bodies.map((body) => ({ body }))]);
}

function mod(...tail: number[]): Uint8Array {
  return Uint8Array.from([0x00, 0x61, 0x73, 0x6d, ...tail]);
}

// A double-quoted literal of `bytes`, each written as `\xHH`.
function escaped(bytes: Uint8Array): string {
  return '"' + [...bytes].map((b) => "\\x" + b.toString(16).padStart(2, "0")).join("") + '"';
}

it("finds wasm string literals in every spelling", () => {
  const source = String.raw`
    module("\x00\x61\x73\x6d\x01\x00\x00\x00");
    module('\x00\x61\x73\x6D\x02');
    module("\0asm\u0003");
    module("\u{0}asm\x04");
    function f() { return [{ m: "\x00asm\x05" }]; }
    module("\u0000\u0061\u0073\u006D\x06");
    module("\u{00}\u{61}\u{000073}\u{6d}\x07");
    module("${"\0"}asm\x08");
    module(${"`"}\x00\x61\x73\x6d\x09${"`"});
    module("\0as${"\\\n"}m\x0a");
  `;
  expect(scan(source)).toEqual([
    mod(1, 0, 0, 0),
    mod(2),
    mod(3),
    mod(4),
    mod(5),
    mod(6),
    mod(7),
    mod(8),
    mod(9),
    mod(10),
  ]);
});

it("decodes every JS string escape", () => {
  const continuations = ["\n", "\r\n", "\r", "\u2028", "\u2029"].map((eol) => "\\" + eol);
  const source = String.raw`
    m("\0asm\n\r\t\b\f\v\\\"\'\q\x7F\xff\u00FF\u{FF}");
    m('\0asm${continuations.join("")}');
    m("\0asm'x");
    m("\0asm\08\09\${x}");
  `;
  expect(scan(source)).toEqual([
    mod(10, 13, 9, 8, 12, 11, 0x5c, 0x22, 0x27, 0x71, 0x7f, 0xff, 0xff, 0xff),
    mod(),
    mod(0x27, 0x78),
    mod(0, 0x38, 0, 0x39, 0x24, 0x7b, 0x78, 0x7d),
  ]);
});

it("misses other strings, malformed escapes and template substitutions", () => {
  const source = String.raw`
    const a = "\x00\x61\x73\x6e\x03";
    const b = ${"`"}\x00\x61\x73\x6d${"${x}"}\x01${"`"};
    const b2 = ${"`"}\x00\x61\x73\x6d${"\n"}${"`"};
    const c = "\x00\x61\x73";
    const d = "\x00\x61\x73\x6d\u0100";
    const e = "\x00\x61\x73\x6d\1";
    const f = "\x00\x61\x73\x6d\01";
    const g = "\x00\x61\x73\x6d\xg0";
    const h = "\x00\x61\x73\x6d\u{110000}";
    const i = "\x00\x61\x73\x6d${"\n"}";
    const j = "\x00\x61\x73\x6dĀ";
    const k = "\01asm";
    const l = "asm";
  `;
  expect(scan(source)).toEqual([]);
});

it("finds literals in comments too, for the bake to validate", () => {
  const source = String.raw`
    // "\x00\x61\x73\x6d\x01"
    /* '\x00\x61\x73\x6d\x02' */
  `;
  expect(scan(source)).toEqual([mod(1), mod(2)]);
});

it("finds a literal whose opening quote closes a false start", () => {
  const source = String.raw`/* "\0asm */ var m = "\0asm\x01\0\0\0";`;
  const falseStart = [...new TextEncoder().encode(" */ var m = ")];
  expect(scan(source)).toEqual([mod(...falseStart), mod(1, 0, 0, 0)]);
});

it("finds a literal of another quote type inside a false start", () => {
  const unclosed = [
    String.raw`x = /"\0asm/; y = '\0asm\x01\0\0\0';`,
    String.raw`/* "\0asm */ m('\0asm\x01\0\0\0')`,
  ];
  for (const source of unclosed) expect(scan(source)).toEqual([mod(1, 0, 0, 0)]);
  const encode = (text: string) => [...new TextEncoder().encode(text)];
  const falseStart = mod(...encode(" */ m('"), ...mod(2), ...encode("'); x = "));
  expect(scan(String.raw`/* "\0asm */ m('\0asm\x02'); x = "";`)).toEqual([falseStart, mod(2)]);
});

it("dedupes literals by value across spellings and scripts", () => {
  const source = String.raw`m("\x00\x61\x73\x6d\x01"); m("\0asm\x01"); m('\x00asm\u0001');`;
  expect(scan(source, String.raw`m("\0asm\x01"); m("\0asm\x02");`)).toEqual([mod(1), mod(2)]);
});

it("scans only on a page that names WebAssembly", () => {
  const literal = { body: String.raw`m("\0asm\x01")` };
  expect(scanForWasmStringLiterals([literal])).toEqual([]);
  expect(scanForWasmStringLiterals([HARNESS, literal])).toEqual([mod(1)]);
});

it("stops at the literal cap", () => {
  const modules = Array.from({ length: 8200 }, (_, i) => customSectionModule(i));
  const found = scan(modules.slice(0, 5000).map(escaped).join(";"), modules.map(escaped).join(";"));
  expect(found).toHaveLength(8192);
  expect(found).toEqual(modules.slice(0, 8192));
});

it("skips scripts over the char cap and splits the byte budget across scripts", () => {
  const plain = (fill: string, chars: number) => '"\\0asm' + fill.repeat(chars - 7) + '"';
  const huge = plain("a", 6 * MIB + 1);
  const big = [plain("b", 5.5 * MIB), plain("c", 5.5 * MIB), plain("d", 5.5 * MIB)];
  const found = scan(huge, big[0]!, big[1]!, big[2]!, String.raw`m("\0asm\x01")`);
  expect(found.map((bytes) => [bytes.length, bytes[4]])).toEqual([
    [5.5 * MIB - 3, 0x62],
    [5.5 * MIB - 3, 0x63],
    [5, 1],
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
  const started = performance.now();
  expect(scan(near, '"' + near, "'" + near.replaceAll("\\x73", "\\x73'"))).toEqual([]);
  expect(performance.now() - started).toBeLessThan(100);
});

it("reads a long unterminated literal in linear time", () => {
  const double = String.raw`m("\0asm` + String.raw`\x01'`.repeat(1_000_000);
  const single = String.raw`m('\0asm` + String.raw`\x01"`.repeat(1_000_000);
  const started = performance.now();
  expect(scan(double, double + "\n", single)).toEqual([]);
  expect(performance.now() - started).toBeLessThan(500);
});

// Each escaped quote is followed by the magic, so a search that restarts there reads to the end.
it("does not restart inside an unterminated literal", () => {
  const body = (quote: string) => "m(" + quote + ("\\" + quote + "\\0asm").repeat(800_000);
  const lines = String.raw`m("\0asm\"\0asm` + "\n";
  const started = performance.now();
  expect(scan(body('"'), body("'"), body("`"), lines.repeat(300_000))).toEqual([]);
  expect(performance.now() - started).toBeLessThan(500);
});

it("stops scanning once the byte budget cannot fit a module", () => {
  const plain = (fill: string, chars: number) => '"\\0asm' + fill.repeat(chars - 7) + '"';
  const big = [plain("b", 5.5 * MIB), plain("c", 5.5 * MIB), plain("d", 5 * MIB + 4)];
  const found = scan(...big, String.raw`m("\0asm\x01")`);
  expect(found.map((bytes) => bytes.length)).toEqual([5.5 * MIB - 3, 5.5 * MIB - 3, 5 * MIB + 1]);
});

// Chains like these parse into a tree a million levels deep, which overflowed Boa's wasm stack.
it("finds the literal in a script of deep expression chains", () => {
  const literal = String.raw`m("\0asm\x01");`;
  const chains = ["1+".repeat(1_000_000) + "1", "a.".repeat(1_000_000) + "a"];
  const started = performance.now();
  for (const chain of chains) expect(scan(literal + chain + ";" + literal)).toEqual([mod(1)]);
  expect(performance.now() - started).toBeLessThan(100);
});

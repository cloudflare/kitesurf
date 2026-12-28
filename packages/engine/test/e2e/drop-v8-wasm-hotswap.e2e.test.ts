// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: Kitesurf.hotSwap migrates live host WebAssembly handles and state.
import { env } from "cloudflare:test";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

function uleb(v: number): number[] {
  const out: number[] = [];
  let n = v >>> 0;
  for (;;) {
    let b = n & 0x7f;
    n >>>= 7;
    if (n !== 0) b |= 0x80;
    out.push(b);
    if (n === 0) return out;
  }
}

function sec(id: number, body: number[]): number[] {
  return [id, ...uleb(body.length), ...body];
}

function str(s: string): number[] {
  const b = [...new TextEncoder().encode(s)];
  return [...uleb(b.length), ...b];
}

// Builds a valid Wasm module with:
// - import env.onStart: () -> void (called from section 8 start)
// - import env.sharedMem: memory (1..4 pages)
// - internal unexported funcref table (1 slot) initialized with func 2 (add100) via elem section
// - internal unexported mutable i32 global 0 (init 10)
// - exported func "bump": () -> i32 that increments global 0, writes it to sharedMem[0], and
//   returns call_indirect(0, global0) (= global0 + 100).
function buildTestWasmBase64(): string {
  const typeSec = sec(1, [
    3,
    0x60,
    0,
    0, // type 0: () -> void
    0x60,
    0,
    1,
    0x7f, // type 1: () -> i32
    0x60,
    1,
    0x7f,
    1,
    0x7f, // type 2: (i32) -> i32
  ]);
  const importSec = sec(2, [
    2,
    ...str("env"),
    ...str("onStart"),
    0,
    0,
    ...str("env"),
    ...str("sharedMem"),
    2,
    0x01,
    1,
    4,
  ]);
  // func 0 = imported onStart, func 1 = bump (type 1), func 2 = add100 (type 2)
  const funcSec = sec(3, [2, 1, 2]);
  const tableSec = sec(4, [1, 0x70, 0x00, 1]);
  const globalSec = sec(6, [1, 0x7f, 1, 0x41, 10, 0x0b]);
  const exportSec = sec(7, [1, ...str("bump"), 0, 1]);
  const startSec = sec(8, [0]);
  // elem segment: table 0, offset i32.const 0, 1 func [2]
  const elemSec = sec(9, [1, 0, 0x41, 0, 0x0b, 1, 2]);
  const bumpBody = [
    0,
    0x23,
    0, // global.get 0
    0x41,
    1, // i32.const 1
    0x6a, // i32.add
    0x24,
    0, // global.set 0
    0x41,
    0, // i32.const 0
    0x23,
    0, // global.get 0
    0x36,
    2,
    0, // i32.store (sharedMem[0] = global 0)
    0x23,
    0, // arg0 = global 0
    0x41,
    0, // table slot 0
    0x11,
    2,
    0, // call_indirect type 2 table 0
    0x0b,
  ];
  const add100Body = [0, 0x20, 0, 0x41, 0xe4, 0x00, 0x6a, 0x0b];
  const codeSec = sec(10, [2, ...uleb(bumpBody.length), ...bumpBody, ...uleb(add100Body.length), ...add100Body]);
  const bytes = Uint8Array.from([
    0x00,
    0x61,
    0x73,
    0x6d,
    0x01,
    0x00,
    0x00,
    0x00,
    ...typeSec,
    ...importSec,
    ...funcSec,
    ...tableSec,
    ...globalSec,
    ...exportSec,
    ...startSec,
    ...elemSec,
    ...codeSec,
  ]);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin);
}

test("KITESURF_DROP_V8 Kitesurf.hotSwap migrates live WebAssembly state without re-running start", async ({
  browserFactory,
}) => {
  const wasmB64 = buildTestWasmBase64();
  const html = `<!doctype html><html><head><title>wasm-hotswap</title></head><body><script>
    window.__starts = 0;
    var b64 = ${JSON.stringify(wasmB64)};
    var raw = atob(b64);
    var bytes = new Uint8Array(raw.length);
    for (var i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    window.__mem = new WebAssembly.Memory({ initial: 1, maximum: 4 });
    window.__mem.grow(1);
    new Int32Array(window.__mem.buffer)[16384] = 777;
    window.__glob = new WebAssembly.Global({ value: "i32", mutable: true }, 5);
    window.__glob.value = 42;
    window.__mod = new WebAssembly.Module(bytes);
    window.__inst = new WebAssembly.Instance(window.__mod, {
      env: {
        onStart: function() { window.__starts++; },
        sharedMem: window.__mem,
      },
    });
    window.__first = window.__inst.exports.bump();
    window.__second = window.__inst.exports.bump();
  </script></body></html>`;

  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, html);
    const before = await page.evaluate(() => ({
      starts: (window as unknown as { __starts: number }).__starts,
      first: (window as unknown as { __first: number }).__first,
      second: (window as unknown as { __second: number }).__second,
      mem0: new Int32Array((window as unknown as { __mem: WebAssembly.Memory }).__mem.buffer)[0],
      memPage1: new Int32Array((window as unknown as { __mem: WebAssembly.Memory }).__mem.buffer)[
        16384
      ],
      memBytes: (window as unknown as { __mem: WebAssembly.Memory }).__mem.buffer.byteLength,
      globVal: (window as unknown as { __glob: WebAssembly.Global }).__glob.value,
      exportKeys: Object.keys(
        (window as unknown as { __inst: WebAssembly.Instance }).__inst.exports,
      ),
      modExports: WebAssembly.Module.exports(
        (window as unknown as { __mod: WebAssembly.Module }).__mod,
      ).map((e) => e.name),
    }));
    expect(before).toEqual({
      starts: 1,
      first: 111,
      second: 112,
      mem0: 12,
      memPage1: 777,
      memBytes: 131072,
      globVal: 42,
      exportKeys: ["bump"],
      modExports: ["bump"],
    });

    const swap = (await cdp.send("Kitesurf.hotSwap" as never, {
      includeJs: false,
      force: true,
    } as never)) as {
      swapped: boolean;
      reason?: string;
      wasmHandles?: number;
      copiedWasmBytes?: number;
    };
    expect(swap.swapped, swap.reason).toBe(true);
    expect(swap.wasmHandles).toBeGreaterThan(0);

    const after = await page.evaluate(() => {
      const w = window as unknown as {
        __starts: number;
        __mem: WebAssembly.Memory;
        __glob: WebAssembly.Global;
        __mod: WebAssembly.Module;
        __inst: WebAssembly.Instance;
      };
      const startsBeforeNew = w.__starts;
      const third = (w.__inst.exports.bump as () => number)();
      const mem0 = new Int32Array(w.__mem.buffer)[0];
      const memPage1 = new Int32Array(w.__mem.buffer)[16384];
      const memBytes = w.__mem.buffer.byteLength;
      const globVal = w.__glob.value;
      // Instantiating the restored module again must still execute its start function.
      new WebAssembly.Instance(w.__mod, {
        env: {
          onStart: () => {
            w.__starts++;
          },
          sharedMem: w.__mem,
        },
      });
      return {
        startsBeforeNew,
        startsAfterNew: w.__starts,
        third,
        mem0,
        memPage1,
        memBytes,
        globVal,
        exportKeys: Object.keys(w.__inst.exports),
      };
    });
    expect(after).toEqual({
      startsBeforeNew: 1,
      startsAfterNew: 2,
      third: 113,
      mem0: 13,
      memPage1: 777,
      memBytes: 131072,
      globVal: 42,
      exportKeys: ["bump"],
    });
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

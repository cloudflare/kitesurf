// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  WASM_SNAP_EXPORT_PREFIX,
  instrumentWasmForSnapshot,
  stripWasmStartSection,
} from "../src/eval/wasm-snapshot-patch.ts";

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

function makeModule(sections: number[][]): Uint8Array {
  return Uint8Array.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, ...sections.flat()]);
}

function listExports(bytes: Uint8Array): Array<{ name: string; kind: number; idx: number }> {
  let pos = 8;
  const readUleb = () => {
    let v = 0;
    let s = 0;
    for (;;) {
      const b = bytes[pos++]!;
      v |= (b & 0x7f) << s;
      if ((b & 0x80) === 0) return v >>> 0;
      s += 7;
    }
  };
  const out: Array<{ name: string; kind: number; idx: number }> = [];
  while (pos < bytes.byteLength) {
    const id = bytes[pos++]!;
    const len = readUleb();
    const end = pos + len;
    if (id === 7) {
      const n = readUleb();
      for (let i = 0; i < n; i++) {
        const nl = readUleb();
        const name = new TextDecoder().decode(bytes.subarray(pos, pos + nl));
        pos += nl;
        const kind = bytes[pos++]!;
        const idx = readUleb();
        out.push({ name, kind, idx });
      }
    }
    pos = end;
  }
  return out;
}

describe("wasm-snapshot-patch", () => {
  it("exports unexported mutable globals, memories, and tables as valid Wasm", () => {
    const typeSec = sec(1, [1, 0x60, 0, 1, 0x7f]);
    const funcSec = sec(3, [1, 0]);
    const tableSec = sec(4, [1, 0x70, 0x00, 1]);
    const memSec = sec(5, [1, 0x00, 1]);
    const globalSec = sec(6, [
      2,
      0x7f,
      1,
      0x41,
      10,
      0x0b,
      0x7f,
      0,
      0x41,
      42,
      0x0b,
    ]);
    const exportSec = sec(7, [1, ...str("bump"), 0, 0]);
    const body = [
      0,
      0x23,
      0,
      0x41,
      1,
      0x6a,
      0x24,
      0,
      0x41,
      0,
      0x23,
      0,
      0x36,
      2,
      0,
      0x23,
      0,
      0x0b,
    ];
    const codeSec = sec(10, [1, ...uleb(body.length), ...body]);
    const raw = makeModule([typeSec, funcSec, tableSec, memSec, globalSec, exportSec, codeSec]);

    expect(WebAssembly.validate(raw)).toBe(true);
    const patched = instrumentWasmForSnapshot(raw);
    expect(patched.unsupportedReason).toBeNull();
    expect(patched.hasStart).toBe(false);
    expect(patched.hasUnexportedState).toBe(false);
    expect(WebAssembly.validate(patched.bytes)).toBe(true);

    const exports = listExports(patched.bytes);
    expect(exports).toEqual([
      { name: "bump", kind: 0, idx: 0 },
      { name: `${WASM_SNAP_EXPORT_PREFIX}m_0`, kind: 2, idx: 0 },
      { name: `${WASM_SNAP_EXPORT_PREFIX}t_0`, kind: 1, idx: 0 },
      { name: `${WASM_SNAP_EXPORT_PREFIX}g_0`, kind: 3, idx: 0 },
    ]);
    // Re-inspecting the patched bytes confirms no unexported mutable state remains.
    const recheck = instrumentWasmForSnapshot(patched.bytes, false);
    expect(recheck.hasUnexportedState).toBe(false);
  });

  it("detects and strips section 8 (start) while keeping valid Wasm", () => {
    const typeSec = sec(1, [1, 0x60, 0, 0]);
    const importSec = sec(2, [1, ...str("env"), ...str("onStart"), 0, 0]);
    const startSec = sec(8, [0]);
    const raw = makeModule([typeSec, importSec, startSec]);

    expect(WebAssembly.validate(raw)).toBe(true);
    const patched = instrumentWasmForSnapshot(raw);
    expect(patched.hasStart).toBe(true);
    expect(patched.unsupportedReason).toBeNull();

    const noStart = stripWasmStartSection(patched.bytes);
    expect(WebAssembly.validate(noStart)).toBe(true);
    expect(instrumentWasmForSnapshot(noStart, false).hasStart).toBe(false);
  });

  it("flags shared memory and non-js mutable v128 globals as unsupported", () => {
    const sharedMem = makeModule([sec(5, [1, 0x03, 1, 2])]);
    expect(instrumentWasmForSnapshot(sharedMem).unsupportedReason).toBe("shared memory");

    const v128Global = makeModule([
      sec(6, [1, 0x7b, 1, 0xfd, 12, ...new Array<number>(16).fill(0), 0x0b]),
    ]);
    expect(instrumentWasmForSnapshot(v128Global).unsupportedReason).toBe("non-js mutable global");
  });

  it("passes invalid bytes through unchanged without throwing", () => {
    const bad = Uint8Array.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x7f]);
    const res = instrumentWasmForSnapshot(bad);
    expect(res.bytes).toBe(bad);
    expect(res.unsupportedReason).toBe("parse error");
  });
});

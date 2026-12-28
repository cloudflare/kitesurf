// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses and patches page Wasm modules so live hot-swap can snapshot internal state.

export const WASM_SNAP_EXPORT_PREFIX = "__ks_snap_";

export interface WasmSnapshotPatchResult {
  bytes: Uint8Array;
  hasStart: boolean;
  hasUnexportedState: boolean;
  unsupportedReason: string | null;
}

// Wasm valtypes that JS WebAssembly.Global.prototype.value can read and write.
const JS_READABLE_GLOBAL_TYPES = new Set([0x7f, 0x7e, 0x7d, 0x7c, 0x70, 0x6f]);

class WasmReader {
  readonly buf: Uint8Array;
  pos: number;
  constructor(buf: Uint8Array, pos = 0) {
    this.buf = buf;
    this.pos = pos;
  }
  u8(): number {
    if (this.pos >= this.buf.length) throw new Error("unexpected eof");
    return this.buf[this.pos++]!;
  }
  uleb(): number {
    let val = 0;
    let shift = 0;
    for (;;) {
      const b = this.u8();
      val |= (b & 0x7f) << shift;
      if ((b & 0x80) === 0) return val >>> 0;
      shift += 7;
      if (shift > 35) throw new Error("uleb32 overflow");
    }
  }
  skipLeb(): void {
    let count = 0;
    while ((this.u8() & 0x80) !== 0) {
      count++;
      if (count > 10) throw new Error("leb overflow");
    }
  }
  str(): string {
    const len = this.uleb();
    if (this.pos + len > this.buf.length) throw new Error("string eof");
    const out = new TextDecoder().decode(this.buf.subarray(this.pos, this.pos + len));
    this.pos += len;
    return out;
  }
  readValType(): number {
    const t = this.u8();
    if (t === 0x63 || t === 0x64) {
      this.skipLeb();
      return -1;
    }
    return t;
  }
  skipLimits(): { shared: boolean } {
    const flags = this.u8();
    this.skipLeb();
    if (flags & 1) this.skipLeb();
    return { shared: (flags & 2) !== 0 };
  }
  skipInitExpr(): boolean {
    for (;;) {
      const op = this.u8();
      if (op === 0x0b) return true;
      if (op === 0x41 || op === 0x42 || op === 0x23 || op === 0xd2) {
        this.skipLeb();
      } else if (op === 0x43) {
        this.pos += 4;
      } else if (op === 0x44) {
        this.pos += 8;
      } else if (op === 0xd0) {
        this.skipLeb();
      } else if (
        op === 0x6a ||
        op === 0x6b ||
        op === 0x6c ||
        op === 0x7c ||
        op === 0x7d ||
        op === 0x7e
      ) {
        // Extended-const arithmetic (i32/i64 add/sub/mul) takes no immediates.
      } else if (op === 0xfd) {
        const simdOp = this.uleb();
        if (simdOp === 12) this.pos += 16;
        else return false;
      } else {
        return false;
      }
      if (this.pos > this.buf.length) throw new Error("init expr eof");
    }
  }
}

function pushUleb(out: number[], value: number): void {
  let v = value >>> 0;
  for (;;) {
    let b = v & 0x7f;
    v >>>= 7;
    if (v !== 0) b |= 0x80;
    out.push(b);
    if (v === 0) return;
  }
}

function encodeSection(id: number, payload: Uint8Array): Uint8Array {
  const head = [id];
  pushUleb(head, payload.byteLength);
  const out = new Uint8Array(head.length + payload.byteLength);
  out.set(head, 0);
  out.set(payload, head.length);
  return out;
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const c of chunks) total += c.byteLength;
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.byteLength;
  }
  return out;
}

function isWasmHeader(bytes: Uint8Array): boolean {
  return (
    bytes.byteLength >= 8 &&
    bytes[0] === 0x00 &&
    bytes[1] === 0x61 &&
    bytes[2] === 0x73 &&
    bytes[3] === 0x6d &&
    bytes[4] === 0x01 &&
    bytes[5] === 0x00 &&
    bytes[6] === 0x00 &&
    bytes[7] === 0x00
  );
}

interface ParsedSection {
  id: number;
  payload: Uint8Array;
}

interface SyntheticExport {
  name: string;
  kind: number;
  idx: number;
}

// Appends hidden __ks_snap_* exports for unexported defined memories, tables, and mutable globals
// so live hot-swap can capture and restore internal Wasm state without altering visible exports.
export function instrumentWasmForSnapshot(
  bytes: Uint8Array,
  addExports = true,
): WasmSnapshotPatchResult {
  if (!isWasmHeader(bytes)) {
    return { bytes, hasStart: false, hasUnexportedState: false, unsupportedReason: "not wasm" };
  }
  try {
    const r = new WasmReader(bytes, 8);
    const sections: ParsedSection[] = [];
    let importedTables = 0;
    let importedMemories = 0;
    let importedGlobals = 0;
    const definedTables: number[] = [];
    const definedMemories: number[] = [];
    const definedMutableGlobals: number[] = [];
    const exportedTables = new Set<number>();
    const exportedMemories = new Set<number>();
    const exportedGlobals = new Set<number>();
    const exportNames = new Set<string>();
    let hasStart = false;
    let unsupportedReason: string | null = null;

    while (r.pos < bytes.byteLength) {
      const id = r.u8();
      const len = r.uleb();
      if (r.pos + len > bytes.byteLength) throw new Error("section eof");
      const payload = bytes.subarray(r.pos, r.pos + len);
      sections.push({ id, payload });
      r.pos += len;

      if (id === 2) {
        const sr = new WasmReader(payload);
        const n = sr.uleb();
        for (let i = 0; i < n; i++) {
          sr.str();
          sr.str();
          const kind = sr.u8();
          if (kind === 0) {
            sr.uleb();
          } else if (kind === 1) {
            sr.readValType();
            sr.skipLimits();
            importedTables++;
          } else if (kind === 2) {
            if (sr.skipLimits().shared) unsupportedReason ??= "shared memory";
            importedMemories++;
          } else if (kind === 3) {
            sr.readValType();
            sr.u8();
            importedGlobals++;
          } else if (kind === 4) {
            sr.u8();
            sr.uleb();
          } else {
            unsupportedReason ??= `unknown import kind ${kind}`;
          }
        }
      } else if (id === 4) {
        const sr = new WasmReader(payload);
        const n = sr.uleb();
        for (let i = 0; i < n; i++) {
          const t = sr.readValType();
          if (t === 0x40) {
            unsupportedReason ??= "table init expr";
            break;
          }
          if (t !== 0x70 && t !== 0x6f) unsupportedReason ??= "non-js table type";
          sr.skipLimits();
          definedTables.push(importedTables + i);
        }
      } else if (id === 5) {
        const sr = new WasmReader(payload);
        const n = sr.uleb();
        for (let i = 0; i < n; i++) {
          if (sr.skipLimits().shared) unsupportedReason ??= "shared memory";
          definedMemories.push(importedMemories + i);
        }
      } else if (id === 6) {
        const sr = new WasmReader(payload);
        const n = sr.uleb();
        for (let i = 0; i < n; i++) {
          const valType = sr.readValType();
          const mutable = sr.u8();
          if (!sr.skipInitExpr()) {
            unsupportedReason ??= "unsupported global init expr";
            break;
          }
          if (mutable === 1) {
            if (!JS_READABLE_GLOBAL_TYPES.has(valType)) {
              unsupportedReason ??= "non-js mutable global";
            } else {
              definedMutableGlobals.push(importedGlobals + i);
            }
          }
        }
      } else if (id === 7) {
        const sr = new WasmReader(payload);
        const n = sr.uleb();
        for (let i = 0; i < n; i++) {
          const name = sr.str();
          const kind = sr.u8();
          const idx = sr.uleb();
          exportNames.add(name);
          if (kind === 1) exportedTables.add(idx);
          else if (kind === 2) exportedMemories.add(idx);
          else if (kind === 3) exportedGlobals.add(idx);
        }
      } else if (id === 8) {
        hasStart = true;
      }
    }

    const extra: SyntheticExport[] = [];
    const addUnique = (prefix: string, kind: number, idx: number) => {
      let name = `${WASM_SNAP_EXPORT_PREFIX}${prefix}_${idx}`;
      while (exportNames.has(name)) name += "_";
      exportNames.add(name);
      extra.push({ name, kind, idx });
    };
    for (const idx of definedMemories) {
      if (!exportedMemories.has(idx)) addUnique("m", 2, idx);
    }
    for (const idx of definedTables) {
      if (!exportedTables.has(idx)) addUnique("t", 1, idx);
    }
    for (const idx of definedMutableGlobals) {
      if (!exportedGlobals.has(idx)) addUnique("g", 3, idx);
    }

    const hasUnexportedState = extra.length > 0;
    if (!addExports || unsupportedReason !== null || extra.length === 0) {
      return { bytes, hasStart, hasUnexportedState, unsupportedReason };
    }

    const enc = new TextEncoder();
    const encodeExtra = (): Uint8Array => {
      const tail: number[] = [];
      for (const ex of extra) {
        const nb = enc.encode(ex.name);
        pushUleb(tail, nb.byteLength);
        for (let i = 0; i < nb.byteLength; i++) tail.push(nb[i]!);
        tail.push(ex.kind);
        pushUleb(tail, ex.idx);
      }
      return Uint8Array.from(tail);
    };
    const tailBytes = encodeExtra();
    const outChunks: Uint8Array[] = [bytes.subarray(0, 8)];
    let wroteExport = false;
    for (const sec of sections) {
      if (!wroteExport && sec.id > 7) {
        const head: number[] = [];
        pushUleb(head, extra.length);
        outChunks.push(encodeSection(7, concatChunks([Uint8Array.from(head), tailBytes])));
        wroteExport = true;
      }
      if (sec.id === 7) {
        const sr = new WasmReader(sec.payload);
        const origCount = sr.uleb();
        const rest = sec.payload.subarray(sr.pos);
        const head: number[] = [];
        pushUleb(head, origCount + extra.length);
        outChunks.push(encodeSection(7, concatChunks([Uint8Array.from(head), rest, tailBytes])));
        wroteExport = true;
      } else {
        outChunks.push(encodeSection(sec.id, sec.payload));
      }
    }
    if (!wroteExport) {
      const head: number[] = [];
      pushUleb(head, extra.length);
      outChunks.push(encodeSection(7, concatChunks([Uint8Array.from(head), tailBytes])));
    }
    return {
      bytes: concatChunks(outChunks),
      hasStart,
      hasUnexportedState: false,
      unsupportedReason: null,
    };
  } catch {
    return { bytes, hasStart: false, hasUnexportedState: false, unsupportedReason: "parse error" };
  }
}

// Removes section 8 (Start) so hot-swap re-instantiation does not re-run a module's start fn.
export function stripWasmStartSection(bytes: Uint8Array): Uint8Array {
  if (!isWasmHeader(bytes)) return bytes;
  try {
    const r = new WasmReader(bytes, 8);
    const outChunks: Uint8Array[] = [bytes.subarray(0, 8)];
    let stripped = false;
    while (r.pos < bytes.byteLength) {
      const secStart = r.pos;
      const id = r.u8();
      const len = r.uleb();
      if (r.pos + len > bytes.byteLength) return bytes;
      const secEnd = r.pos + len;
      r.pos = secEnd;
      if (id === 8) {
        stripped = true;
        continue;
      }
      outChunks.push(bytes.subarray(secStart, secEnd));
    }
    return stripped ? concatChunks(outChunks) : bytes;
  } catch {
    return bytes;
  }
}

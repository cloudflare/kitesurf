// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Post-link tool for `gale.wasm`: extracts hot `h_*` Wind helper bodies into a compact preamble
// table stored in `GALE_PREAMBLE` via an appended active data segment, and appends cold-callee
// exports without shifting any existing addresses, indices, or types.

import { readFileSync, writeFileSync } from "node:fs";

const PREAMBLE_CAP = 48 * 1024;
const MAX_HELPER_BYTES = 700;
const MAX_SPLICE_BYTES = 700;
const MAX_WRAPPER_BYTES = 96;
const MAX_INNER_BYTES = 1400;

// Allowlist of leaf, cold-call-only, and 1-call-wrapper Wind helpers whose hot path makes zero
// extra cross-module calls when moved into Gale's Wasm preamble / spliced at hot call sites.
const ALLOW_HELPERS = new Set([
  "h_toint32",
  "h_strlen",
  "h_upval",
  "h_closure_ups",
  "h_set_upval",
  "h_no_argument",
  "h_get_super_base",
  "h_set_home_object",
  "h_wrote",
  "h_wrote_upvalue",
  "h_close",
  "h_close_scope",
  "h_cell_written",
  "h_push_slot",
  "h_char_code",
  "h_map_get",
  "h_map_has",
  "h_map_set",
  "h_map_delete",
  "h_set_has",
  "h_set_add",
  "h_set_delete",
  "h_weakmap_get",
  "h_weakmap_has",
  "h_weakmap_set",
  "h_array_iter",
  "h_math_pow",
  "h_fmod",
  "h_bool_to_string",
  "h_obj_to_string",
  "h_push",
  "h_str_slice",
  "h_to_number",
  "h_typeof",
  "h_get_sym_fast",
  "h_push2",
  "h_str_case",
  "h_parse_int",
  "h_parse_float",
  "h_instanceof",
  "h_iter_skip_close",
  "h_str_split_next",
  "h_forin",
  "h_keys_of",
  "h_in",
]);

class Reader {
  constructor(buf, pos = 0) {
    this.buf = buf;
    this.pos = pos;
  }
  u8() {
    return this.buf[this.pos++];
  }
  uleb() {
    let val = 0;
    let shift = 0;
    for (;;) {
      const byte = this.buf[this.pos++];
      val |= (byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) return val >>> 0;
      shift += 7;
    }
  }
  sleb32() {
    let val = 0;
    let shift = 0;
    let byte = 0;
    for (;;) {
      byte = this.buf[this.pos++];
      val |= (byte & 0x7f) << shift;
      shift += 7;
      if ((byte & 0x80) === 0) break;
    }
    if (shift < 32 && (byte & 0x40) !== 0) val |= ~0 << shift;
    return val;
  }
  skipSleb64() {
    while ((this.buf[this.pos++] & 0x80) !== 0) {}
  }
  str() {
    const len = this.uleb();
    const text = this.buf.subarray(this.pos, this.pos + len).toString("utf8");
    this.pos += len;
    return text;
  }
}

function pushUleb(out, value) {
  let v = value >>> 0;
  for (;;) {
    let byte = v & 0x7f;
    v >>>= 7;
    if (v !== 0) byte |= 0x80;
    out.push(byte);
    if (v === 0) return;
  }
}

function pushSleb32(out, value) {
  let v = value | 0;
  for (;;) {
    const byte = v & 0x7f;
    v >>= 7;
    const done = (v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0);
    out.push(done ? byte : byte | 0x80);
    if (done) return;
  }
}

function pushU16(out, v) {
  out.push(v & 0xff, (v >>> 8) & 0xff);
}

function pushU32(out, v) {
  out.push(v & 0xff, (v >>> 8) & 0xff, (v >>> 16) & 0xff, (v >>> 24) & 0xff);
}

function pushStr(out, text) {
  const bytes = Buffer.from(text, "utf8");
  pushUleb(out, bytes.length);
  for (let i = 0; i < bytes.length; i++) out.push(bytes[i]);
}

function wrapSection(id, payload) {
  const head = [id];
  pushUleb(head, payload.length);
  return Buffer.concat([Buffer.from(head), Buffer.from(payload)]);
}

function parseModule(buf) {
  const r = new Reader(buf, 8);
  const sections = [];
  const types = [];
  let importFuncs = 0;
  const funcTypes = [];
  const exportsByName = new Map();
  const exportFuncName = new Map();
  const codeBodies = [];
  let hasSpExport = false;

  while (r.pos < buf.length) {
    const id = r.u8();
    const len = r.uleb();
    const start = r.pos;
    const end = start + len;
    sections.push({ id, payload: buf.subarray(start, end) });

    if (id === 1) {
      const n = r.uleb();
      for (let i = 0; i < n; i++) {
        if (r.u8() !== 0x60) throw new Error("expected functype 0x60");
        const np = r.uleb();
        const ps = [...buf.subarray(r.pos, r.pos + np)];
        r.pos += np;
        const nr = r.uleb();
        const rs = [...buf.subarray(r.pos, r.pos + nr)];
        r.pos += nr;
        types.push({ ps, rs });
      }
    } else if (id === 2) {
      const n = r.uleb();
      for (let i = 0; i < n; i++) {
        r.str();
        r.str();
        const kind = r.u8();
        if (kind === 0) {
          funcTypes.push(r.uleb());
          importFuncs++;
        } else if (kind === 1) {
          r.u8();
          const flags = r.u8();
          r.uleb();
          if (flags & 1) r.uleb();
        } else if (kind === 2) {
          const flags = r.u8();
          r.uleb();
          if (flags & 1) r.uleb();
        } else if (kind === 3) {
          r.pos += 2;
        }
      }
    } else if (id === 3) {
      const n = r.uleb();
      for (let i = 0; i < n; i++) funcTypes.push(r.uleb());
    } else if (id === 7) {
      const n = r.uleb();
      for (let i = 0; i < n; i++) {
        const name = r.str();
        const kind = r.u8();
        const idx = r.uleb();
        if (kind === 0) {
          exportsByName.set(name, idx);
          if (!exportFuncName.has(idx)) exportFuncName.set(idx, name);
        } else if (kind === 3 && name === "__stack_pointer" && idx === 0) {
          hasSpExport = true;
        }
      }
    } else if (id === 10) {
      const n = r.uleb();
      for (let i = 0; i < n; i++) {
        const bl = r.uleb();
        codeBodies.push(buf.subarray(r.pos, r.pos + bl));
        r.pos += bl;
      }
    }
    r.pos = end;
  }

  return { sections, types, importFuncs, funcTypes, exportsByName, exportFuncName, codeBodies, hasSpExport };
}

function readPreambleAddr(mod) {
  const fnIdx = mod.exportsByName.get("__gale_preamble_addr");
  if (fnIdx === undefined) return null;
  const body = mod.codeBodies[fnIdx - mod.importFuncs];
  const r = new Reader(body, 0);
  if (r.uleb() !== 0) throw new Error("__gale_preamble_addr has locals");
  if (r.u8() !== 0x41) throw new Error("__gale_preamble_addr does not start with i32.const");
  const addr = r.sleb32() >>> 0;
  if (r.u8() !== 0x0b || r.pos !== body.length) {
    throw new Error("__gale_preamble_addr unexpected trailing instructions");
  }
  return addr;
}

// Analyzes one Wind function body. Returns null if it uses unsupported opcodes/globals/types.
function analyzeBody(mod, fnIdx) {
  const raw = mod.codeBodies[fnIdx - mod.importFuncs];
  const sig = mod.types[mod.funcTypes[fnIdx]];
  if (!raw || !sig || sig.rs.length > 1) return null;

  const r = new Reader(raw, 0);
  const declCount = r.uleb();
  const localDecls = [];
  let extraLocals = 0;
  for (let i = 0; i < declCount; i++) {
    const count = r.uleb();
    const valtype = r.u8();
    if (![0x7f, 0x7e, 0x7d, 0x7c, 0x7b].includes(valtype)) return null;
    localDecls.push({ count, valtype });
    extraLocals += count;
  }
  const codeStart = r.pos;
  if (raw[raw.length - 1] !== 0x0b) return null;
  const codeEnd = raw.length - 1;
  const outCode = Buffer.from(raw.subarray(codeStart, codeEnd));

  const calls = [];
  const localRefs = [];
  const returns = [];
  const assigned = new Set();
  for (let i = 0; i < sig.ps.length; i++) assigned.add(i);
  const needsZero = new Set();

  let usesSp = false;
  let depth = 0;
  let straightEntry = true;

  while (r.pos < codeEnd) {
    const opPos = r.pos - codeStart;
    const op = r.u8();

    if (op === 0x02 || op === 0x03 || op === 0x04) {
      straightEntry = false;
      const bt = raw[r.pos];
      if (bt === 0x40 || bt === 0x7f || bt === 0x7e || bt === 0x7d || bt === 0x7c || bt === 0x7b) {
        r.pos++;
      } else {
        return null;
      }
      depth++;
    } else if (op === 0x05) {
      straightEntry = false;
    } else if (op === 0x0b) {
      depth--;
      if (depth < 0) return null;
    } else if (op === 0x00) {
      straightEntry = false;
    } else if (op === 0x0c || op === 0x0d) {
      straightEntry = false;
      r.uleb();
    } else if (op === 0x0e) {
      straightEntry = false;
      const n = r.uleb();
      for (let i = 0; i <= n; i++) r.uleb();
    } else if (op === 0x0f) {
      straightEntry = false;
      returns.push({ off: opPos, depth });
    } else if (op === 0x10) {
      const immOff = r.pos - codeStart;
      const target = r.uleb();
      const oldLen = r.pos - codeStart - immOff;
      if (target < mod.importFuncs) return null;
      calls.push({ off: immOff, oldLen, target });
    } else if (op === 0x11 || op === 0x12 || op === 0x13) {
      return null;
    } else if (op === 0x1c) {
      const n = r.uleb();
      r.pos += n;
    } else if (op === 0x20 || op === 0x21 || op === 0x22) {
      const immOff = r.pos - codeStart;
      const idx = r.uleb();
      const oldLen = r.pos - codeStart - immOff;
      localRefs.push({ off: immOff, oldLen, localIdx: idx });
      if (op === 0x20) {
        if (!assigned.has(idx)) needsZero.add(idx);
      } else if (straightEntry && depth === 0) {
        assigned.add(idx);
      }
    } else if (op === 0x23 || op === 0x24) {
      const immOff = r.pos - codeStart;
      const g = r.uleb();
      if (g !== 0 || r.pos - codeStart - immOff !== 1) return null;
      outCode[immOff] = 1;
      usesSp = true;
    } else if (op >= 0x28 && op <= 0x3e) {
      r.uleb();
      r.uleb();
    } else if (op === 0x3f || op === 0x40) {
      r.uleb();
    } else if (op === 0x41) {
      r.sleb32();
    } else if (op === 0x42) {
      r.skipSleb64();
    } else if (op === 0x43) {
      r.pos += 4;
    } else if (op === 0x44) {
      r.pos += 8;
    } else if (op === 0xfc) {
      const sub = r.uleb();
      if (sub <= 7) {
        // trunc_sat: zero immediates.
      } else if (sub === 10) {
        r.uleb();
        r.uleb();
      } else if (sub === 11) {
        r.uleb();
      } else {
        return null;
      }
    } else if (op === 0xfd) {
      const sub = r.uleb();
      if (sub <= 11 || sub === 92 || sub === 93) {
        r.uleb();
        r.uleb();
      } else if (sub === 12 || sub === 13) {
        r.pos += 16;
      } else if (sub >= 21 && sub <= 34) {
        r.pos += 1;
      } else if (sub >= 84 && sub <= 91) {
        r.uleb();
        r.uleb();
        r.pos += 1;
      }
    } else if (
      op === 0x01 ||
      op === 0x1a ||
      op === 0x1b ||
      (op >= 0x45 && op <= 0xc4)
    ) {
      // Zero-immediate standard instructions.
    } else {
      return null;
    }
  }
  if (depth !== 0) return null;

  return {
    fnIdx,
    params: sig.ps,
    results: sig.rs,
    localDecls,
    extraLocals,
    code: outCode,
    calls,
    localRefs,
    returns,
    needsZero: [...needsZero].filter((i) => i >= sig.ps.length).sort((a, b) => a - b),
    usesSp,
  };
}

function encodeEntry(e, entryIndexByFn, coldIndexOf) {
  const out = [];
  const nameBytes = Buffer.from(e.name, "utf8");
  pushU16(out, nameBytes.length);
  for (let i = 0; i < nameBytes.length; i++) out.push(nameBytes[i]);

  const flags = (e.usesSp ? 1 : 0) | (e.inlineable ? 2 : 0);
  out.push(flags);

  out.push(e.params.length);
  for (const t of e.params) out.push(t);
  out.push(e.results.length);
  for (const t of e.results) out.push(t);

  pushU16(out, e.localDecls.length);
  for (const d of e.localDecls) {
    pushU32(out, d.count);
    out.push(d.valtype);
  }

  pushU16(out, e.needsZero.length);
  for (const idx of e.needsZero) pushU16(out, idx);

  pushU16(out, e.calls.length);
  for (const c of e.calls) {
    pushU32(out, c.off);
    out.push(c.oldLen);
    const pIdx = entryIndexByFn.get(c.target);
    if (pIdx !== undefined) {
      out.push(1);
      pushU16(out, pIdx);
    } else {
      out.push(0);
      pushU16(out, coldIndexOf(c.target));
    }
  }

  const refs = e.inlineable ? e.localRefs : [];
  pushU16(out, refs.length);
  for (const lr of refs) {
    pushU32(out, lr.off);
    out.push(lr.oldLen);
    pushU16(out, lr.localIdx);
  }

  const rets = e.inlineable ? e.returns : [];
  pushU16(out, rets.length);
  for (const rt of rets) {
    pushU32(out, rt.off);
    pushU16(out, rt.depth);
  }

  pushU32(out, e.code.length);
  for (let i = 0; i < e.code.length; i++) out.push(e.code[i]);
  return Buffer.from(out);
}

function buildPreamble(mod) {
  const candidates = [];
  for (const [name, fnIdx] of mod.exportsByName) {
    if (!ALLOW_HELPERS.has(name)) continue;
    const analyzed = analyzeBody(mod, fnIdx);
    if (!analyzed || analyzed.code.length > MAX_HELPER_BYTES) continue;
    candidates.push({ ...analyzed, name, inlineable: analyzed.code.length <= MAX_SPLICE_BYTES });
  }
  candidates.sort((a, b) => a.code.length - b.code.length || a.name.localeCompare(b.name));

  // Pull single clean internal callees of tiny wrapper helpers into the preamble too.
  const selected = [];
  const seenFns = new Set();
  const estLimit = PREAMBLE_CAP - 4 * 1024;
  let estBytes = 16;

  for (const c of candidates) {
    if (seenFns.has(c.fnIdx)) continue;
    let inner = null;
    if (c.code.length <= MAX_WRAPPER_BYTES && c.calls.length === 1) {
      const target = c.calls[0].target;
      if (!seenFns.has(target) && !mod.exportFuncName.has(target)) {
        const a = analyzeBody(mod, target);
        if (a && a.code.length <= MAX_INNER_BYTES) {
          inner = { ...a, name: "", inlineable: false };
        }
      }
    }
    const cost =
      c.code.length +
      c.calls.length * 8 +
      (c.inlineable ? c.localRefs.length * 7 + c.returns.length * 6 : 0) +
      64 +
      (inner ? inner.code.length + inner.calls.length * 8 + 64 : 0);
    if (estBytes + cost > estLimit) continue;
    seenFns.add(c.fnIdx);
    selected.push(c);
    if (inner) {
      seenFns.add(inner.fnIdx);
      selected.push(inner);
    }
    estBytes += cost;
  }

  const entryIndexByFn = new Map();
  for (let i = 0; i < selected.length; i++) entryIndexByFn.set(selected[i].fnIdx, i);

  const colds = [];
  const coldIndexByFn = new Map();
  const newExports = [];

  const coldIndexOf = (fnIdx) => {
    const existing = coldIndexByFn.get(fnIdx);
    if (existing !== undefined) return existing;
    const id = colds.length;
    coldIndexByFn.set(fnIdx, id);
    let exportName = mod.exportFuncName.get(fnIdx);
    if (!exportName) {
      exportName = `__gc${newExports.length}`;
      newExports.push({ name: exportName, fnIdx });
    }
    const sig = mod.types[mod.funcTypes[fnIdx]];
    colds.push({ name: exportName, params: sig.ps, results: sig.rs });
    return id;
  };

  const entryChunks = selected.map((e) => encodeEntry(e, entryIndexByFn, coldIndexOf));

  const payload = [];
  pushU32(payload, colds.length);
  for (const c of colds) {
    const nb = Buffer.from(c.name, "utf8");
    pushU16(payload, nb.length);
    for (let i = 0; i < nb.length; i++) payload.push(nb[i]);
    payload.push(c.params.length, ...c.params, c.results.length, ...c.results);
  }
  pushU32(payload, entryChunks.length);
  const body = Buffer.concat([Buffer.from(payload), ...entryChunks]);

  const blob = Buffer.alloc(8 + body.length);
  blob.write("GPL1", 0, 4, "ascii");
  blob.writeUInt32LE(body.length, 4);
  body.copy(blob, 8);
  if (blob.length > PREAMBLE_CAP) {
    throw new Error(`preamble blob ${blob.length} exceeds PREAMBLE_CAP ${PREAMBLE_CAP}`);
  }
  return { blob, selected, colds, newExports };
}

function patchExportSection(payload, newExports) {
  if (newExports.length === 0) return payload;
  const r = new Reader(payload, 0);
  const count = r.uleb();
  const rest = payload.subarray(r.pos);
  const head = [];
  pushUleb(head, count + newExports.length);
  const tail = [];
  for (const ex of newExports) {
    pushStr(tail, ex.name);
    tail.push(0);
    pushUleb(tail, ex.fnIdx);
  }
  return Buffer.concat([Buffer.from(head), rest, Buffer.from(tail)]);
}

function patchDataCountSection(payload) {
  const r = new Reader(payload, 0);
  const count = r.uleb();
  const out = [];
  pushUleb(out, count + 1);
  return Buffer.from(out);
}

function patchDataSection(payload, addr, blob) {
  const r = new Reader(payload, 0);
  const count = r.uleb();
  const rest = payload.subarray(r.pos);
  const head = [];
  pushUleb(head, count + 1);
  const seg = [0x00, 0x41];
  pushSleb32(seg, addr | 0);
  seg.push(0x0b);
  pushUleb(seg, blob.length);
  return Buffer.concat([Buffer.from(head), rest, Buffer.from(seg), blob]);
}

function validateExtracted(selected, colds) {
  // Build a minimal synthetic Wasm module containing every extracted entry to prove valid Wasm.
  const types = [];
  const typeOf = (ps, rs) => {
    const key = `${ps.join(",")}:${rs.join(",")}`;
    let idx = types.findIndex((t) => t.key === key);
    if (idx === -1) {
      idx = types.length;
      types.push({ key, ps, rs });
    }
    return idx;
  };
  const entryIndexByFn = new Map();
  for (let i = 0; i < selected.length; i++) entryIndexByFn.set(selected[i].fnIdx, i);
  const coldByName = new Map();
  for (let i = 0; i < colds.length; i++) coldByName.set(colds[i].name, i);

  const imps = [];
  pushUleb(imps, colds.length + 3);
  pushStr(imps, "env");
  pushStr(imps, "memory");
  imps.push(2, 0, 1);
  pushStr(imps, "env");
  pushStr(imps, "base");
  imps.push(3, 0x7f, 0);
  pushStr(imps, "env");
  pushStr(imps, "__stack_pointer");
  imps.push(3, 0x7f, 1);
  for (const c of colds) {
    pushStr(imps, "env");
    pushStr(imps, c.name);
    imps.push(0);
    pushUleb(imps, typeOf(c.params, c.results));
  }

  const funcSec = [];
  pushUleb(funcSec, selected.length);
  const codeSec = [];
  pushUleb(codeSec, selected.length);

  for (const e of selected) {
    pushUleb(funcSec, typeOf(e.params, e.results));
    const body = [];
    pushUleb(body, e.localDecls.length);
    for (const d of e.localDecls) {
      pushUleb(body, d.count);
      body.push(d.valtype);
    }
    let cur = 0;
    for (const c of e.calls) {
      for (let i = cur; i < c.off; i++) body.push(e.code[i]);
      const pIdx = entryIndexByFn.get(c.target);
      if (pIdx !== undefined) {
        pushUleb(body, colds.length + pIdx);
      } else {
        // Find cold index by scanning colds is O(1) via export name lookup.
        const target = colds.findIndex((x) => x.fnIdx === c.target);
        pushUleb(body, target);
      }
      cur = c.off + c.oldLen;
    }
    for (let i = cur; i < e.code.length; i++) body.push(e.code[i]);
    body.push(0x0b);
    pushUleb(codeSec, body.length);
    for (let i = 0; i < body.length; i++) codeSec.push(body[i]);
  }

  const typeSec = [];
  pushUleb(typeSec, types.length);
  for (const t of types) {
    typeSec.push(0x60);
    pushUleb(typeSec, t.ps.length);
    typeSec.push(...t.ps);
    pushUleb(typeSec, t.rs.length);
    typeSec.push(...t.rs);
  }
  const mod = Buffer.concat([
    Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]),
    wrapSection(1, typeSec),
    wrapSection(2, imps),
    wrapSection(3, funcSec),
    wrapSection(10, codeSec),
  ]);
  new WebAssembly.Module(mod);
}

const args = process.argv.slice(2);
const checkOnly = args[0] === "--check";
const inPath = checkOnly ? args[1] : args[0];
const outPath = checkOnly ? null : args[1];
if (!inPath || (!checkOnly && !outPath)) {
  console.error("usage: preamble.mjs [--check] <in.wasm> [<out.wasm>]");
  process.exit(2);
}

const input = readFileSync(inPath);
const mod = parseModule(input);
const { blob, selected, colds, newExports } = buildPreamble(mod);

// Attach fnIdx to colds for synthetic validation.
const coldFnByName = new Map();
for (const [name, idx] of mod.exportsByName) coldFnByName.set(name, idx);
for (const ex of newExports) coldFnByName.set(ex.name, ex.fnIdx);
for (const c of colds) c.fnIdx = coldFnByName.get(c.name);
validateExtracted(selected, colds);

const inlineCount = selected.filter((e) => e.inlineable).length;
const helperCount = selected.filter((e) => e.name.length > 0).length;
const innerCount = selected.length - helperCount;

if (checkOnly) {
  console.log(
    `[gale-preamble --check] ok: ${helperCount} helpers (${inlineCount} spliceable) + ${innerCount} inner, ${colds.length} cold deps (${newExports.length} new exports), blob=${blob.length} B`,
  );
  process.exit(0);
}

if (!mod.hasSpExport) {
  throw new Error("__stack_pointer global 0 must be exported (-Clink-arg=--export=__stack_pointer)");
}
const addr = readPreambleAddr(mod);
if (addr === null) {
  throw new Error("__gale_preamble_addr export not found");
}

const outParts = [Buffer.from([0, 97, 115, 109, 1, 0, 0, 0])];
let patchedData = false;
for (const sec of mod.sections) {
  let payload = sec.payload;
  if (sec.id === 7) payload = patchExportSection(payload, newExports);
  else if (sec.id === 12) payload = patchDataCountSection(payload);
  else if (sec.id === 11) {
    payload = patchDataSection(payload, addr, blob);
    patchedData = true;
  }
  outParts.push(wrapSection(sec.id, payload));
}
if (!patchedData) {
  throw new Error("input wasm has no Data section");
}
const output = Buffer.concat(outParts);
new WebAssembly.Module(output);
writeFileSync(outPath, output);
console.log(
  `[gale-preamble] embedded ${helperCount} helpers (${inlineCount} spliceable) + ${innerCount} inner, ${colds.length} cold deps (${newExports.length} new exports), blob=${blob.length} B at 0x${addr.toString(16)}`,
);

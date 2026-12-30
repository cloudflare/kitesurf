// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import test, { after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import {
  rewriteArrayGlue,
  rewriteGetStringFromWasm,
  rewritePassStringToWasm,
} from "./wasm-str-glue.mjs";

const GENERATED_GLUE = `let cachedDataViewMemory0 = null;
let cachedFloat32ArrayMemory0 = null;
let cachedFloat64ArrayMemory0 = null;
let cachedInt32ArrayMemory0 = null;
let cachedUint16ArrayMemory0 = null;
let cachedUint32ArrayMemory0 = null;

let cachedUint8ArrayMemory0 = null;
function getUint8ArrayMemory0() {
    if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
        cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
    }
    return cachedUint8ArrayMemory0;
}

function getStringFromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return decodeText(getUint8ArrayMemory0().subarray(ptr, ptr + len));
}

function passStringToWasm0(arg, malloc, realloc) {
    if (realloc === undefined) {
        const buf = cachedTextEncoder.encode(arg);
        const ptr = malloc(buf.length, 1) >>> 0;
        getUint8ArrayMemory0().subarray(ptr, ptr + buf.length).set(buf);
        WASM_VECTOR_LEN = buf.length;
        return ptr;
    }

    let len = arg.length;

    if (len > 64 && len <= 65536) {
        const cap = len * 3;
        const ptr = malloc(cap, 1) >>> 0;
        const ret = cachedTextEncoder.encodeInto(arg, getUint8ArrayMemory0().subarray(ptr, ptr + cap));

        WASM_VECTOR_LEN = ret.written;
        return realloc(ptr, cap, ret.written, 1) >>> 0;
    }

    let ptr = malloc(len, 1) >>> 0;

    const mem = getUint8ArrayMemory0();

    let offset = 0;
    const probe = len < 64 ? len : 64;

    for (; offset < probe; offset++) {
        const code = arg.charCodeAt(offset);
        if (code > 0x7F) break;
        mem[ptr + offset] = code;
    }
    let read = offset;

    if (offset === probe && probe !== len) {
        const ret = cachedTextEncoder.encodeInto(arg, mem.subarray(ptr, ptr + len));
        read = ret.read;
        offset = ret.written;
    }
    if (read !== arg.length) {
        if (read !== 0) {
            arg = arg.slice(read);
        }
        ptr = realloc(ptr, len, len = offset + arg.length * 3, 1) >>> 0;
        const view = getUint8ArrayMemory0().subarray(ptr + offset, ptr + len);
        const ret = cachedTextEncoder.encodeInto(arg, view);

        offset += ret.written;
        ptr = realloc(ptr, len, offset, 1) >>> 0;
    }

    WASM_VECTOR_LEN = offset;
    return ptr;
}
function getArrayU8FromWasm0(ptr, len) { ptr = ptr >>> 0; return getUint8ArrayMemory0().subarray(ptr / 1, ptr / 1 + len); }
function getArrayU16FromWasm0(ptr, len) { ptr = ptr >>> 0; return getUint16ArrayMemory0().subarray(ptr / 2, ptr / 2 + len); }
function getUint16ArrayMemory0() {
    if (cachedUint16ArrayMemory0 === null || cachedUint16ArrayMemory0.byteLength === 0) {
        cachedUint16ArrayMemory0 = new Uint16Array(wasm.memory.buffer);
    }
    return cachedUint16ArrayMemory0;
}
function stringFromUtf16(units) { return units.length > 32 ? new TextDecoder('utf-16le').decode(units) : String.fromCharCode.apply(null, units); }
function stringFromLatin1(bytes) { return bytes.length > 32 ? stringFromUtf16(new Uint16Array(bytes)) : String.fromCharCode.apply(null, bytes); }
function getFromExternrefTable0(idx) { return wasm.__wbindgen_externrefs.get(idx); }
function getDataViewMemory0() {
    if (cachedDataViewMemory0 === null || cachedDataViewMemory0.buffer.detached === true || (cachedDataViewMemory0.buffer.detached === undefined && cachedDataViewMemory0.buffer !== wasm.memory.buffer)) {
        cachedDataViewMemory0 = new DataView(wasm.memory.buffer);
    }
    return cachedDataViewMemory0;
}
function passArray8ToWasm0(arg, malloc) { const ptr = malloc(arg.length * 1, 1) >>> 0; getUint8ArrayMemory0().set(arg, ptr / 1); WASM_VECTOR_LEN = arg.length; return ptr; }

let cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true });
cachedTextDecoder.decode();
const MAX_SAFARI_DECODE_BYTES = 2146435072;
let numBytesDecoded = 0;
function decodeText(bytes) {
    numBytesDecoded += bytes.length;
    if (numBytesDecoded >= MAX_SAFARI_DECODE_BYTES) {
        cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true });
        cachedTextDecoder.decode();
        numBytesDecoded = bytes.length;
    }
    return cachedTextDecoder.decode(bytes);
}

const cachedTextEncoder = new TextEncoder();

if (!('encodeInto' in cachedTextEncoder)) {
    cachedTextEncoder.encodeInto = function (arg, view) {
        const buf = cachedTextEncoder.encode(arg);
        if (buf.length > view.length) {
            return { read: 0, written: 0 };
        }
        view.set(buf);
        return {
            read: arg.length,
            written: buf.length
        };
    };
}

let WASM_VECTOR_LEN = 0;

let wasmModule, wasmInstance, wasm;
function __wbg_finalize_init(instance, module) {
    wasmInstance = instance;
    wasm = instance.exports;
    wasmModule = module;
    cachedDataViewMemory0 = null;
    cachedFloat32ArrayMemory0 = null;
    cachedFloat64ArrayMemory0 = null;
    cachedInt32ArrayMemory0 = null;
    cachedUint16ArrayMemory0 = null;
    cachedUint32ArrayMemory0 = null;
    cachedUint8ArrayMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;
}
`;

const FIXTURE_EXPORTS = `
export function __ksTestFinalizeInit(exports) {
  __wbg_finalize_init({ exports }, {});
}
export function __ksTestGetString(ptr, len) {
  return getStringFromWasm0(ptr, len);
}
export function __ksTestPassString(arg, malloc, realloc) {
  const ptr = passStringToWasm0(arg, malloc, realloc);
  return { ptr, len: WASM_VECTOR_LEN };
}
export function __ksTestGetArrayU8(ptr, len) { return getArrayU8FromWasm0(ptr, len); }
export function __ksTestLatin1(arg0, arg1) { return stringFromLatin1(getArrayU8FromWasm0(arg0, arg1)); }
export function __ksTestUtf16(arg0, arg1) { return stringFromUtf16(getArrayU16FromWasm0(arg0, arg1)); }
export function __ksTestHandle(idx) { return getFromExternrefTable0(idx); }
export function __ksTestSliceU8(ptr, len) { return getArrayU8FromWasm0(ptr, len).slice(); }
export function __ksTestPassArray8(arg, malloc) { const ptr = passArray8ToWasm0(arg, malloc); return { ptr, len: WASM_VECTOR_LEN }; }
export function __ksTestDataViewSetU32(offset, value) { getDataViewMemory0().setUint32(offset, value, true); }
export function __ksTestDataViewGetU32(offset) { return getDataViewMemory0().getUint32(offset, true); }
`;

const dir = mkdtempSync(join(tmpdir(), "wasm-str-glue-"));
after(() => rmSync(dir, { recursive: true, force: true }));
const fixturePath = join(dir, "fixture.mjs");
writeFileSync(
  fixturePath,
  rewriteArrayGlue(
    rewritePassStringToWasm(rewriteGetStringFromWasm(GENERATED_GLUE + FIXTURE_EXPORTS)),
  ),
);
const glue = await import(pathToFileURL(fixturePath).href);

const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
const encoder = new TextEncoder();

function initModule(memory) {
  glue.__ksTestFinalizeInit({ memory, __wbindgen_start() {} });
}

function writeBytes(memory, ptr, bytes) {
  new Uint8Array(memory.buffer).set(bytes, ptr);
}

function decodeBytes(memory, ptr, bytes) {
  writeBytes(memory, ptr, bytes);
  return glue.__ksTestGetString(ptr, bytes.length);
}

function asciiString(length) {
  return "abcdefghijklmnopqrstuvwxyz".repeat(Math.ceil(length / 26)).slice(0, length);
}

test("getStringFromWasm0 matches TextDecoder across boundaries and encodings", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const ptr = 1024;
  const cases = [""];
  for (const length of [1, 5, 8, 12, 15, 16, 17, 20, 24, 25, 32, 64, 200]) {
    cases.push(asciiString(length));
  }
  cases.push("\u00e9", "caf\u00e9", "\u00e9".repeat(20));
  cases.push("\u4e2d\u6587", "\u4e2d".repeat(20));
  cases.push("\u{1F600}", "hi \u{1F600}!");
  for (const length of [2, 16, 17, 24, 25]) {
    cases.push("a".repeat(length - 1) + "\u00e9");
    cases.push("a".repeat(length - 1) + "\u4e2d");
  }
  for (const text of cases) {
    const bytes = encoder.encode(text);
    assert.equal(decodeBytes(memory, ptr, bytes), decoder.decode(bytes), `length ${bytes.length}`);
  }
  assert.equal(decodeBytes(memory, ptr, [0xef, 0xbb, 0xbf, 0x41]), "\uFEFFA");
  assert.equal(decodeBytes(memory, ptr, [0x41, 0xff, 0x42]), "A\uFFFDB");
  assert.equal(glue.__ksTestGetString(0xffffffff, 0), "");
});

test("getStringFromWasm0 refreshes its view after memory growth", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  assert.equal(decodeBytes(memory, 1024, encoder.encode("hello")), "hello");
  memory.grow(1);
  assert.equal(decodeBytes(memory, 2048, encoder.encode("world")), "world");
});

test("getStringFromWasm0 decodes a high unsigned pointer after sign coercion", () => {
  const memory = new WebAssembly.Memory({ initial: 32769 });
  initModule(memory);
  const ptr = 0x80000000 + 1024;
  const bytes = encoder.encode("high pointer");
  writeBytes(memory, ptr, bytes);
  assert.equal(glue.__ksTestGetString(ptr | 0, bytes.length), "high pointer");
});

test("getStringFromWasm0 uses captured String.fromCharCode and Reflect.apply", (t) => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const originalFromCharCode = String.fromCharCode;
  const originalApply = Reflect.apply;
  t.after(() => {
    String.fromCharCode = originalFromCharCode;
    Reflect.apply = originalApply;
  });
  String.fromCharCode = () => {
    throw new Error("tampered fromCharCode");
  };
  Reflect.apply = () => {
    throw new Error("tampered apply");
  };
  assert.equal(decodeBytes(memory, 1024, encoder.encode("hello")), "hello");
  const twenty = "01234567890123456789";
  assert.equal(decodeBytes(memory, 2048, encoder.encode(twenty)), twenty);
});

function makeAllocator(memory) {
  let top = 1024;
  const freeBySize = new Map();
  const blockSizes = new Map();
  const counts = { malloc: 0, realloc: 0 };

  function growFor(end) {
    const extra = end - memory.buffer.byteLength;
    if (extra > 0) memory.grow(Math.ceil(extra / 65536));
  }

  function alloc(size, align) {
    const alignment = align || 1;
    const list = freeBySize.get(size);
    if (list && list.length > 0) {
      const ptr = list.pop();
      blockSizes.set(ptr, size);
      return ptr;
    }
    const ptr = Math.ceil(top / alignment) * alignment;
    top = ptr + size;
    growFor(top);
    blockSizes.set(ptr, size);
    return ptr;
  }

  function free(ptr) {
    const size = blockSizes.get(ptr);
    if (size === undefined) return;
    blockSizes.delete(ptr);
    const list = freeBySize.get(size);
    if (list) list.push(ptr);
    else freeBySize.set(size, [ptr]);
  }

  return {
    counts,
    reset() {
      top = 1024;
      freeBySize.clear();
      blockSizes.clear();
      counts.malloc = 0;
      counts.realloc = 0;
    },
    malloc(size, align) {
      counts.malloc++;
      return alloc(size, align);
    },
    realloc(ptr, oldSize, newSize, align) {
      counts.realloc++;
      if (ptr === 0) return alloc(newSize, align);
      if (newSize === oldSize) return ptr;
      const newPtr = alloc(newSize, align);
      const bytes = new Uint8Array(memory.buffer);
      const copyLength = Math.min(oldSize, newSize);
      bytes.copyWithin(newPtr, ptr, ptr + copyLength);
      free(ptr);
      return newPtr;
    },
    free,
  };
}

function encodeWithAllocator(memory, alloc, text) {
  alloc.reset();
  const result = glue.__ksTestPassString(text, alloc.malloc, alloc.realloc);
  const actual = new Uint8Array(memory.buffer, result.ptr, result.len);
  assert.deepEqual(actual, encoder.encode(text), `encoding length ${text.length}`);
  alloc.free(result.ptr);
  return { result, counts: { ...alloc.counts } };
}

test("passStringToWasm0 returns the dangling empty pointer without allocating", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  for (const useRealloc of [true, false]) {
    alloc.reset();
    const result = glue.__ksTestPassString(
      "",
      alloc.malloc,
      useRealloc ? alloc.realloc : undefined,
    );
    assert.equal(result.ptr, 1);
    assert.equal(result.len, 0);
    assert.equal(alloc.counts.malloc, 0);
    assert.equal(alloc.counts.realloc, 0);
  }
});

test("passStringToWasm0 encodes ASCII boundaries without realloc up to 256", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  for (const length of [1, 5, 16, 19, 20, 21, 24, 64, 65, 200, 255, 256, 257, 65536, 65537]) {
    const { result, counts } = encodeWithAllocator(memory, alloc, asciiString(length));
    assert.equal(result.len, length);
    if (length <= 256) {
      assert.equal(counts.malloc, 1, `malloc length ${length}`);
      assert.equal(counts.realloc, 0, `realloc length ${length}`);
    }
  }
});

test("passStringToWasm0 encodes Latin-1, two-byte, and emoji strings", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  const cases = [];
  for (const length of [1, 5, 20, 21, 64, 200, 257]) {
    cases.push("\u00e9".repeat(length));
    cases.push("\u4e2d".repeat(length));
  }
  cases.push("\u{1F600}", "a".repeat(19) + "\u{1F600}", "a".repeat(255) + "\u{1F600}");
  for (const text of cases) encodeWithAllocator(memory, alloc, text);
});

test("passStringToWasm0 encodes lone surrogates and trailing non-ASCII", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  const cases = [
    "\uD800",
    "a".repeat(19) + "\uD800",
    "a".repeat(20) + "\uD800",
    "a".repeat(63) + "\uD800",
    "a".repeat(255) + "\uD800",
  ];
  for (const length of [2, 20, 21, 64, 200, 256]) {
    cases.push("a".repeat(length - 1) + "\u00e9");
    cases.push("a".repeat(length - 1) + "\u4e2d");
  }
  for (const text of cases) encodeWithAllocator(memory, alloc, text);
});

test("passStringToWasm0 refreshes its cached encode view after memory growth", () => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  const first = encodeWithAllocator(memory, alloc, "a".repeat(32));
  const second = encodeWithAllocator(memory, alloc, "a".repeat(32));
  assert.equal(second.result.ptr, first.result.ptr);
  memory.grow(1);
  const third = encodeWithAllocator(memory, alloc, "b".repeat(32));
  assert.equal(third.result.ptr, first.result.ptr);
  const written = new Uint8Array(memory.buffer, third.result.ptr, 32);
  assert.equal(new TextDecoder().decode(written), "b".repeat(32));
});

test("rewritten string glue ignores replaced prototypes after load", (t) => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  const cases = [];
  for (const length of [0, 20, 21, 256, 257, 65537]) {
    cases.push(asciiString(length), "\u4e2d".repeat(length), "\u{1F600}".repeat(length));
  }
  const saved = {
    encodeInto: TextEncoder.prototype.encodeInto,
    decode: TextDecoder.prototype.decode,
    subarray: Uint8Array.prototype.subarray,
    constructor: Uint8Array.prototype.constructor,
    slice: String.prototype.slice,
    charCodeAt: String.prototype.charCodeAt,
  };
  t.after(() => {
    TextEncoder.prototype.encodeInto = saved.encodeInto;
    TextDecoder.prototype.decode = saved.decode;
    Uint8Array.prototype.subarray = saved.subarray;
    Uint8Array.prototype.constructor = saved.constructor;
    String.prototype.slice = saved.slice;
    String.prototype.charCodeAt = saved.charCodeAt;
  });
  const touched = [];
  const results = [];
  const tamper = (name) => () => {
    touched.push(name);
    throw new Error(`tampered ${name}`);
  };
  TextEncoder.prototype.encodeInto = tamper("encodeInto");
  TextDecoder.prototype.decode = tamper("decode");
  Uint8Array.prototype.subarray = tamper("subarray");
  Uint8Array.prototype.constructor = tamper("constructor");
  String.prototype.slice = tamper("slice");
  String.prototype.charCodeAt = tamper("charCodeAt");
  for (const text of cases) {
    alloc.reset();
    const result = glue.__ksTestPassString(text, alloc.malloc, alloc.realloc);
    const actual = new Uint8Array(new Uint8Array(memory.buffer, result.ptr, result.len));
    const decoded = glue.__ksTestGetString(result.ptr, result.len);
    results.push({ text, actual, decoded, len: result.len });
    alloc.free(result.ptr);
  }
  assert.deepEqual(touched, []);
  for (const { text, actual, decoded, len } of results) {
    const expected = encoder.encode(text);
    assert.equal(len, expected.length, `encoded length ${text.length}`);
    assert.deepEqual(actual, expected, `bytes ${text.length}`);
    assert.equal(decoded, text, `decoded ${text.length}`);
  }
});

/** Uses `module` while the getters and methods that could see wasm memory are replaced, and returns
 *  the names of those that did. */
function namesThatSawMemory(module) {
  const memory = new WebAssembly.Memory({ initial: 2 });
  const table = new WebAssembly.Table({ initial: 2, element: "externref" });
  const { buffer } = memory;
  table.set(1, "handle");
  new Uint8Array(buffer).set(encoder.encode("a".repeat(40)), 64);
  new Uint16Array(buffer).fill(0x4e2d, 128, 168);
  module.__ksTestFinalizeInit({ memory, __wbindgen_externrefs: table, __wbindgen_start() {} });
  const typedArray = Object.getPrototypeOf(Uint8Array.prototype);
  const targets = [
    [typedArray, "byteLength"],
    [typedArray, "length"],
    [typedArray, "subarray"],
    [DataView.prototype, "buffer"],
    [DataView.prototype, "getUint32"],
    [ArrayBuffer.prototype, "detached"],
    [WebAssembly.Memory.prototype, "buffer"],
    [WebAssembly.Table.prototype, "get"],
    [TextDecoder.prototype, "decode"],
  ];
  const saved = targets.map(([proto, key]) => Object.getOwnPropertyDescriptor(proto, key));
  const arrayBuffer = Object.getOwnPropertyDescriptor(typedArray, "buffer").get;
  const reachesMemory = (value) => {
    if (value === memory || value === table || value === buffer || value instanceof DataView)
      return true;
    return ArrayBuffer.isView(value) && Reflect.apply(arrayBuffer, value, []) === buffer;
  };
  const seen = new Set();
  const spy = (key, original) =>
    function (...args) {
      if (reachesMemory(this) || args.some(reachesMemory)) seen.add(key);
      return Reflect.apply(original, this, args);
    };
  const results = [];
  targets.forEach(([proto, key], i) => {
    const desc = { ...saved[i] };
    if (desc.get) desc.get = spy(key, desc.get);
    else desc.value = spy(key, desc.value);
    Object.defineProperty(proto, key, desc);
  });
  try {
    for (let round = 0; round < 2; round++) {
      results.push(
        module.__ksTestGetString(64, 40),
        module.__ksTestLatin1(64, 8),
        module.__ksTestLatin1(64, 40),
      );
      results.push(
        module.__ksTestUtf16(256, 8),
        module.__ksTestUtf16(256, 40),
        module.__ksTestHandle(1),
      );
      module.__ksTestDataViewSetU32(1024, 7);
      results.push(module.__ksTestDataViewGetU32(1024));
    }
  } finally {
    targets.forEach(([proto, key], i) => Object.defineProperty(proto, key, saved[i]));
  }
  const round = [
    "a".repeat(40),
    "a".repeat(8),
    "a".repeat(40),
    "\u4e2d".repeat(8),
    "\u4e2d".repeat(40),
    "handle",
    7,
  ];
  assert.deepEqual(results, [...round, ...round]);
  return [...seen].sort();
}

test("no replaced getter or method sees wasm memory or the handle table", async () => {
  assert.deepEqual(namesThatSawMemory(glue), []);
  const rawPath = join(dir, "raw.mjs");
  writeFileSync(rawPath, GENERATED_GLUE + FIXTURE_EXPORTS);
  const raw = await import(pathToFileURL(rawPath).href);
  assert.deepEqual(namesThatSawMemory(raw), [
    "buffer",
    "byteLength",
    "decode",
    "detached",
    "get",
    "getUint32",
    "length",
    "subarray",
  ]);
});

test("rewrites are idempotent and reject malformed glue", () => {
  const once = rewriteArrayGlue(rewritePassStringToWasm(rewriteGetStringFromWasm(GENERATED_GLUE)));
  assert.equal(rewriteGetStringFromWasm(once), once);
  assert.equal(rewritePassStringToWasm(once), once);
  assert.equal(rewriteArrayGlue(once), once);
  assert.throws(() => rewriteGetStringFromWasm("function other() {}"), /getStringFromWasm0/);
  assert.throws(() => rewritePassStringToWasm("function other() {}"), /passStringToWasm0/);
  const bad = GENERATED_GLUE.replace(
    "getUint8ArrayMemory0().set(arg, ptr / 1)",
    "getUint8ArrayMemory0().set(arg, 0)",
  );
  assert.throws(() => rewriteArrayGlue(bad), /passArray/);
});
test("rewritten array glue ignores replaced prototypes after load", (t) => {
  const memory = new WebAssembly.Memory({ initial: 2 });
  initModule(memory);
  const alloc = makeAllocator(memory);
  const targets = [
    Uint8Array.prototype,
    Uint8Array.prototype,
    Uint8Array.prototype,
    Uint8Array.prototype,
    DataView.prototype,
    DataView.prototype,
  ];
  const keys = ["set", "subarray", "slice", "constructor", "setUint32", "getUint32"];
  const saved = keys.map((key, i) => targets[i][key]);
  t.after(() =>
    keys.forEach((key, i) => {
      targets[i][key] = saved[i];
    }),
  );
  const touched = [];
  const tamper = (name) => () => {
    touched.push(name);
    throw new Error(`tampered ${name}`);
  };
  keys.forEach((key, i) => {
    targets[i][key] = tamper(key);
  });
  const view = glue.__ksTestGetArrayU8(64, 4);
  assert.equal(view.buffer, memory.buffer);
  assert.equal(view.byteOffset, 64);
  const passed = glue.__ksTestPassArray8([1, 2, 3, 4], alloc.malloc);
  assert.deepEqual([...new Uint8Array(memory.buffer, passed.ptr, passed.len)], [1, 2, 3, 4]);
  const copy = glue.__ksTestSliceU8(passed.ptr, 4);
  new Uint8Array(memory.buffer)[passed.ptr] = 99;
  assert.notEqual(copy[0], 99);
  assert.notEqual(copy.buffer, memory.buffer);
  glue.__ksTestDataViewSetU32(128, 0x12345678);
  assert.equal(glue.__ksTestDataViewGetU32(128), 0x12345678);
  assert.deepEqual(touched, []);
});

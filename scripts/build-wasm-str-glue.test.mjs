// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import test, { after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { rewriteGetStringFromWasm } from "./wasm-str-glue.mjs";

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
`;

const dir = mkdtempSync(join(tmpdir(), "wasm-str-glue-"));
after(() => rmSync(dir, { recursive: true, force: true }));
const fixturePath = join(dir, "fixture.mjs");
writeFileSync(fixturePath, rewriteGetStringFromWasm(GENERATED_GLUE) + FIXTURE_EXPORTS);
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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export const GET_STRING_FAST_MARKER = "// GET-STRING-FAST-MARKER-v1";

const GET_STRING_TARGET =
  "function getStringFromWasm0(ptr, len) {\n" +
  "    ptr = ptr >>> 0;\n" +
  "    return decodeText(getUint8ArrayMemory0().subarray(ptr, ptr + len));\n" +
  "}";

const GET_STRING_PREAMBLE =
  "// GET-STRING-FAST-MARKER-v1 — see scripts/wasm-str-glue.mjs\n" +
  "const __ksFromCharCode = String.fromCharCode;\n" +
  "const __ksStrReflectApply = Reflect.apply;\n" +
  "const __ksGetUint8Array = Uint8Array;\n" +
  "const __ksGetTextDecoder = TextDecoder;\n" +
  "const __ksGetTextDecode = TextDecoder.prototype.decode;\n" +
  "const __ksGetDefineProp = Object.defineProperty;\n" +
  "function __ksGetMakeDecoder() {\n" +
  "    const dec = new __ksGetTextDecoder('utf-8', { ignoreBOM: true });\n" +
  "    __ksGetDefineProp(dec, 'decode', { value: __ksGetTextDecode });\n" +
  "    return dec;\n" +
  "}\n" +
  "const __ksAsciiBufs = Array.from({ length: 25 }, (_, n) => new Array(n).fill(0));\n";

const GET_STRING_REPLACEMENT = `function getStringFromWasm0(ptr, len) {
    if (len === 0) return "";
    ptr = ptr >>> 0;
    const mem = getUint8ArrayMemory0();
    if (len <= 24 && mem[ptr] < 0x80) {
        if (len <= 16) {
            let b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb, bc, bd, be, bf;
            switch (len) {
                case 1: return __ksFromCharCode(mem[ptr]);
                case 2: b0 = mem[ptr]; b1 = mem[ptr + 1]; if (b1 < 0x80) return __ksFromCharCode(b0, b1); break;
                case 3: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; if ((b1 | b2) < 0x80) return __ksFromCharCode(b0, b1, b2); break;
                case 4: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; if ((b1 | b2 | b3) < 0x80) return __ksFromCharCode(b0, b1, b2, b3); break;
                case 5: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; if ((b1 | b2 | b3 | b4) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4); break;
                case 6: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; if ((b1 | b2 | b3 | b4 | b5) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5); break;
                case 7: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; if ((b1 | b2 | b3 | b4 | b5 | b6) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6); break;
                case 8: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7); break;
                case 9: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8); break;
                case 10: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9); break;
                case 11: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba); break;
                case 12: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; bb = mem[ptr + 11]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba | bb) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb); break;
                case 13: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; bb = mem[ptr + 11]; bc = mem[ptr + 12]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba | bb | bc) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb, bc); break;
                case 14: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; bb = mem[ptr + 11]; bc = mem[ptr + 12]; bd = mem[ptr + 13]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba | bb | bc | bd) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb, bc, bd); break;
                case 15: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; bb = mem[ptr + 11]; bc = mem[ptr + 12]; bd = mem[ptr + 13]; be = mem[ptr + 14]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba | bb | bc | bd | be) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb, bc, bd, be); break;
                case 16: b0 = mem[ptr]; b1 = mem[ptr + 1]; b2 = mem[ptr + 2]; b3 = mem[ptr + 3]; b4 = mem[ptr + 4]; b5 = mem[ptr + 5]; b6 = mem[ptr + 6]; b7 = mem[ptr + 7]; b8 = mem[ptr + 8]; b9 = mem[ptr + 9]; ba = mem[ptr + 10]; bb = mem[ptr + 11]; bc = mem[ptr + 12]; bd = mem[ptr + 13]; be = mem[ptr + 14]; bf = mem[ptr + 15]; if ((b1 | b2 | b3 | b4 | b5 | b6 | b7 | b8 | b9 | ba | bb | bc | bd | be | bf) < 0x80) return __ksFromCharCode(b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, ba, bb, bc, bd, be, bf); break;
            }
        } else {
            const arr = __ksAsciiBufs[len];
            let i = 0;
            for (; i < len; i++) {
                const b = mem[ptr + i];
                if (b >= 0x80) break;
                arr[i] = b;
            }
            if (i === len) return __ksStrReflectApply(__ksFromCharCode, null, arr);
        }
    }
    return decodeText(new __ksGetUint8Array(wasm.memory.buffer, ptr, len));
}`;

const DECODER_CREATE = "new TextDecoder('utf-8', { ignoreBOM: true })";

/** @param {string} source @returns {string} */
export function rewriteGetStringFromWasm(source) {
  if (source.includes(GET_STRING_FAST_MARKER)) return source;
  const at = source.indexOf(GET_STRING_TARGET);
  if (at < 0 || source.indexOf(GET_STRING_TARGET, at + GET_STRING_TARGET.length) >= 0) {
    throw new Error("expected exactly one generated getStringFromWasm0 function");
  }
  if (!source.includes(DECODER_CREATE)) {
    throw new Error("expected generated TextDecoder creation sites");
  }
  const replaced = (
    source.slice(0, at) +
    GET_STRING_REPLACEMENT +
    source.slice(at + GET_STRING_TARGET.length)
  )
    .split(DECODER_CREATE)
    .join("__ksGetMakeDecoder()");
  return GET_STRING_PREAMBLE + replaced;
}

export const PASS_STRING_FAST_MARKER = "// PASS-STRING-FAST-MARKER-v1";

const PASS_STRING_TARGET = `function passStringToWasm0(arg, malloc, realloc) {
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
}`;

const FINALIZE_INIT_RESET = "    cachedUint8ArrayMemory0 = null;\n";

const PASS_STRING_PREAMBLE =
  "// PASS-STRING-FAST-MARKER-v1 — see scripts/wasm-str-glue.mjs\n" +
  "const __ksPassUint8Array = Uint8Array;\n" +
  "const __ksPassReflectApply = Reflect.apply;\n" +
  "const __ksPassStringSlice = String.prototype.slice;\n" +
  "const __ksPassStringCharCodeAt = Function.prototype.call.bind(String.prototype.charCodeAt);\n" +
  "const __ksPassUint8ArraySet = Uint8Array.prototype.set;\n" +
  "const __ksPassLengthGetter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), 'length').get;\n" +
  "const __ksPassTextEncoder = TextEncoder;\n" +
  "const __ksPassTextEncode = TextEncoder.prototype.encode;\n" +
  "const __ksPassTextEncodeInto = TextEncoder.prototype.encodeInto;\n" +
  "const __ksPassDefineProp = Object.defineProperty;\n" +
  "function __ksPassMakeEncoder() {\n" +
  "    const enc = new __ksPassTextEncoder();\n" +
  "    __ksPassDefineProp(enc, 'encode', { value: __ksPassTextEncode });\n" +
  "    if (typeof __ksPassTextEncodeInto === 'function') {\n" +
  "        __ksPassDefineProp(enc, 'encodeInto', { value: __ksPassTextEncodeInto });\n" +
  "    }\n" +
  "    return enc;\n" +
  "}\n" +
  "let __ksEncBuf = null;\n" +
  "let __ksEncPtr = -1;\n" +
  "let __ksEncCap = -1;\n" +
  "let __ksEncView = null;\n" +
  "function __ksGetEncodeView(ptr, cap) {\n" +
  "    const buf = wasm.memory.buffer;\n" +
  "    if (__ksEncBuf === buf && __ksEncPtr === ptr && __ksEncCap === cap) {\n" +
  "        return __ksEncView;\n" +
  "    }\n" +
  "    __ksEncBuf = buf;\n" +
  "    __ksEncPtr = ptr;\n" +
  "    __ksEncCap = cap;\n" +
  "    __ksEncView = new __ksPassUint8Array(buf, ptr, cap);\n" +
  "    return __ksEncView;\n" +
  "}\n";

const PASS_STRING_REPLACEMENT = `function passStringToWasm0(arg, malloc, realloc) {
    let len = arg.length;
    if (len === 0) {
        WASM_VECTOR_LEN = 0;
        return 1;
    }
    if (realloc === undefined) {
        const buf = cachedTextEncoder.encode(arg);
        const bufLen = __ksPassReflectApply(__ksPassLengthGetter, buf, []);
        const ptr = malloc(bufLen, 1) >>> 0;
        const view = new __ksPassUint8Array(wasm.memory.buffer, ptr, bufLen);
        __ksPassReflectApply(__ksPassUint8ArraySet, view, [buf]);
        WASM_VECTOR_LEN = bufLen;
        return ptr;
    }
    // Longer strings start at one byte per unit: a spare 2 * len splits the heap around them.
    if (len > 20 && len <= 4096 && (len > 256 || __ksPassStringCharCodeAt(arg, 0) > 0x7F)) {
        const cap = len * 3;
        const ptr = malloc(cap, 1) >>> 0;
        const ret = cachedTextEncoder.encodeInto(arg, __ksGetEncodeView(ptr, cap));
        WASM_VECTOR_LEN = ret.written;
        return realloc(ptr, cap, ret.written, 1) >>> 0;
    }

    let ptr = malloc(len, 1) >>> 0;
    let offset = 0;
    let read = 0;
    if (len <= 20) {
        const mem = getUint8ArrayMemory0();
        for (; offset < len; offset++) {
            const code = __ksPassStringCharCodeAt(arg, offset);
            if (code < 0 || code > 0x7F) break;
            mem[ptr + offset] = code;
        }
        read = offset;
    } else if (len <= 256) {
        const ret = cachedTextEncoder.encodeInto(arg, __ksGetEncodeView(ptr, len));
        read = ret.read;
        offset = ret.written;
    } else {
        const mem = getUint8ArrayMemory0();
        for (; offset < 64; offset++) {
            const code = __ksPassStringCharCodeAt(arg, offset);
            if (code < 0 || code > 0x7F) break;
            mem[ptr + offset] = code;
        }
        read = offset;
        if (offset === 64) {
            const ret = cachedTextEncoder.encodeInto(arg, new __ksPassUint8Array(wasm.memory.buffer, ptr, len));
            read = ret.read;
            offset = ret.written;
        }
    }
    if (read !== arg.length) {
        if (read !== 0) {
            arg = __ksPassReflectApply(__ksPassStringSlice, arg, [read]);
        }
        ptr = realloc(ptr, len, len = offset + arg.length * 3, 1) >>> 0;
        const view = new __ksPassUint8Array(wasm.memory.buffer, ptr + offset, len - offset);
        const ret = cachedTextEncoder.encodeInto(arg, view);
        offset += ret.written;
        ptr = realloc(ptr, len, offset, 1) >>> 0;
    }

    WASM_VECTOR_LEN = offset;
    return ptr;
}`;

const ENCODER_CREATE = "const cachedTextEncoder = new TextEncoder();";
const ENCODER_FALLBACK_SET = "        view.set(buf);";

/** @param {string} source @returns {string} */
export function rewritePassStringToWasm(source) {
  if (source.includes(PASS_STRING_FAST_MARKER)) return source;
  const at = source.indexOf(PASS_STRING_TARGET);
  if (at < 0 || source.indexOf(PASS_STRING_TARGET, at + PASS_STRING_TARGET.length) >= 0) {
    throw new Error("expected exactly one generated passStringToWasm0 function");
  }
  const resetAt = source.indexOf(FINALIZE_INIT_RESET);
  if (
    resetAt < 0 ||
    source.indexOf(FINALIZE_INIT_RESET, resetAt + FINALIZE_INIT_RESET.length) >= 0
  ) {
    throw new Error("expected exactly one cachedUint8ArrayMemory0 reset in finalize init");
  }
  if (source.indexOf(ENCODER_CREATE) < 0) {
    throw new Error("expected generated cachedTextEncoder creation");
  }
  if (source.indexOf(ENCODER_FALLBACK_SET) < 0) {
    throw new Error("expected generated encodeInto fallback view.set");
  }
  const resetReplacement =
    FINALIZE_INIT_RESET + "    __ksEncBuf = null;\n    __ksEncView = null;\n";
  const replaced = source
    .slice(0, at)
    .concat(PASS_STRING_REPLACEMENT, source.slice(at + PASS_STRING_TARGET.length))
    .replace(FINALIZE_INIT_RESET, resetReplacement)
    .replace(ENCODER_CREATE, "const cachedTextEncoder = __ksPassMakeEncoder();")
    .replace(
      ENCODER_FALLBACK_SET,
      "        __ksPassReflectApply(__ksPassUint8ArraySet, view, [buf]);",
    );
  return PASS_STRING_PREAMBLE + replaced;
}

export const ARRAY_GLUE_MARKER = "// ARRAY-GLUE-MARKER-v1";

const ARRAY_GLUE_PREAMBLE = `// ARRAY-GLUE-MARKER-v1 — see scripts/wasm-str-glue.mjs
const __ksArrApply = Reflect.apply, __ksArrDef = Object.defineProperty, __ksArrSet = Uint8Array.prototype.set;
const __ksArrU8 = Uint8Array, __ksArrU16 = Uint16Array, __ksArrU32 = Uint32Array, __ksArrI32 = Int32Array, __ksArrF32 = Float32Array, __ksArrF64 = Float64Array;
const __ksArrDV = DataView;
const __ksArrCrypto = globalThis.crypto, __ksArrRandom = __ksArrCrypto ? __ksArrCrypto.getRandomValues : null;
// A getter or method that a page replaced on a prototype would get wasm memory as its receiver, so
// the objects that reach wasm memory or the handle table carry the native ones as their own.
const __ksArrDescs = (proto, names) => names.filter((n) => n !== 'constructor' && Object.hasOwn(proto, n))
    .map((n) => [n, Object.setPrototypeOf(Object.getOwnPropertyDescriptor(proto, n), null)]);
const __ksArrAll = (proto) => __ksArrDescs(proto, Object.getOwnPropertyNames(proto));
const __ksArrDvDescs = __ksArrAll(DataView.prototype), __ksArrMemDescs = __ksArrAll(WebAssembly.Memory.prototype);
const __ksArrTableDescs = __ksArrAll(WebAssembly.Table.prototype), __ksArrBufDescs = __ksArrDescs(ArrayBuffer.prototype, ['detached']);
const __ksArrViewDescs = __ksArrDescs(Object.getPrototypeOf(Uint8Array.prototype), ['byteLength']);
function __ksArrPin(obj, descs) {
    for (let i = 0; i < descs.length; i++) __ksArrDef(obj, descs[i][0], descs[i][1]);
    return obj;
}
function __ksArrPinExports(exports) {
    __ksArrPin(exports.memory, __ksArrMemDescs);
    if (exports.__wbindgen_externrefs) __ksArrPin(exports.__wbindgen_externrefs, __ksArrTableDescs);
}
function __ksArrMakeDataView(buf) {
    return __ksArrPin(new __ksArrDV(__ksArrPin(buf, __ksArrBufDescs)), __ksArrDvDescs);
}
function __ksArrCopy(ctor, view) { return new ctor(view); }
`;

const ARRAY_SUFFIXES = ["U8", "U16", "U32", "I32", "F32", "F64"];
/** @param {string} source @returns {string} */
export function rewriteArrayGlue(source) {
  if (source.includes(ARRAY_GLUE_MARKER)) return source;
  let out = source;
  const getterRe =
    /function getArray(U8|U16|U32|I32|F32|F64)FromWasm0\(ptr, len\) \{\s*ptr = ptr >>> 0;\s*return get(?:Uint8|Uint16|Uint32|Int32|Float32|Float64)ArrayMemory0\(\)\.subarray\(ptr \/ \d+, ptr \/ \d+ \+ len\);\s*\}/g;
  const getterCounts = {};
  out = out.replace(getterRe, (_, type) => {
    getterCounts[type] = (getterCounts[type] ?? 0) + 1;
    return `function getArray${type}FromWasm0(ptr, len) {\n    ptr = ptr >>> 0;\n    return new __ksArr${type}(wasm.memory.buffer, ptr, len);\n}`;
  });
  for (const type of ARRAY_SUFFIXES) {
    if (source.includes(`function getArray${type}FromWasm0(`) && getterCounts[type] !== 1) {
      throw new Error(`expected generated getArray${type}FromWasm0 to be rewritten`);
    }
  }
  const sliceRe = /getArray(U8|U16|U32|I32|F32|F64)FromWasm0\(([^()]*)\)\.slice\(\)/g;
  out = out.replace(
    sliceRe,
    (_, type, args) => `__ksArrCopy(__ksArr${type}, getArray${type}FromWasm0(${args}))`,
  );
  if (/getArray(?:U8|U16|U32|I32|F32|F64)FromWasm0\([^()]*\)\.slice\(\)/.test(out)) {
    throw new Error("expected generated getArray*FromWasm0 slice copies to be rewritten");
  }
  const setRe =
    /(get(?:Uint8|Uint16|Uint32|Int32|Float32|Float64)ArrayMemory0\(\))\.set\(arg, (ptr \/ \d+)\);/g;
  out = out.replace(
    setRe,
    (_, mem, offset) => `__ksArrApply(__ksArrSet, ${mem}, [arg, ${offset}]);`,
  );
  for (const match of out.match(
    /function passArray(?!JsValue)\w+ToWasm0\(arg, malloc\) \{[\s\S]*?\}/g,
  ) ?? []) {
    if (!match.includes("Apply(") || match.includes(".set("))
      throw new Error("expected generated passArray*ToWasm0 memory writes to be rewritten");
  }
  if (source.includes("function getDataViewMemory0()")) {
    const dvRe = /cachedDataViewMemory0 = new DataView\(wasm\.memory\.buffer\);/g;
    if ((out.match(dvRe) ?? []).length !== 1)
      throw new Error("expected generated cached DataView creation to be rewritten");
    out = out.replace(dvRe, "cachedDataViewMemory0 = __ksArrMakeDataView(wasm.memory.buffer);");
  }
  const cacheRe =
    /(cached(Uint8|Uint16|Uint32|Int32|Float32|Float64)ArrayMemory0 = )new \w+\(wasm\.memory\.buffer\);/g;
  out = out.replace(cacheRe, (_, target, type) => {
    const ctor = `__ksArr${type.replace(/^(\w)\D*/, "$1")}`;
    return `${target}__ksArrPin(new ${ctor}(wasm.memory.buffer), __ksArrViewDescs);`;
  });
  if (/ArrayMemory0 = new /.test(out))
    throw new Error("expected generated cached memory views to be rewritten");
  if (source.includes("function __wbg_finalize_init(")) {
    const exportsLine = "    wasm = instance.exports;\n";
    if (out.split(exportsLine).length !== 2)
      throw new Error("expected generated __wbg_finalize_init to be rewritten");
    out = out.replace(exportsLine, `${exportsLine}    __ksArrPinExports(wasm);\n`);
  }
  // Only Safari needs the count of decoded bytes, and reading it asks the view for its length.
  if (source.includes("function decodeText(bytes)")) {
    const decodeRe =
      /(function decodeText\(bytes\) \{\n)    numBytesDecoded \+= bytes\.length;\n    if \([^\n]*\{\n(?:        [^\n]*\n)+    \}\n/;
    if (!decodeRe.test(out)) throw new Error("expected generated decodeText to be rewritten");
    out = out.replace(decodeRe, "$1");
  }
  const imports = [
    [
      /stringFromLatin1\(getArrayU8FromWasm0\(arg0, arg1\)\)/g,
      "stringFromUtf16(__ksArrCopy(__ksArrU16, getArrayU8FromWasm0(arg0, arg1)))",
      "stringFromUtf16(__ksArrCopy(__ksArrU16, getArrayU8FromWasm0(arg0, arg1)))",
    ],
    [
      /stringFromUtf16\(getArrayU16FromWasm0\(arg0, arg1\)\)/g,
      "stringFromUtf16(__ksArrCopy(__ksArrU16, getArrayU16FromWasm0(arg0, arg1)))",
      "stringFromUtf16(__ksArrCopy(__ksArrU16, getArrayU16FromWasm0(arg0, arg1)))",
    ],
    // The page's `crypto` is a proxy, which the native method refuses as its receiver.
    [
      /arg0\.getRandomValues\(arg1\);/g,
      "__ksArrApply(__ksArrRandom, __ksArrCrypto, [arg1]);",
      "__ksArrApply(__ksArrRandom, __ksArrCrypto, [arg1]);",
    ],
    [
      /(__wbg_prototypesetcall_[0-9a-f]+: function\(arg0, arg1, arg2\) \{\n\s*)Uint8Array\.prototype\.set\.call\(getArrayU8FromWasm0\(arg0, arg1\), arg2\);/g,
      "$1__ksArrApply(__ksArrSet, getArrayU8FromWasm0(arg0, arg1), [arg2]);",
      "__ksArrApply(__ksArrSet, getArrayU8FromWasm0(arg0, arg1), [arg2]);",
    ],
    [
      /(__wbg_new_from_slice_[0-9a-f]+: function\(arg0, arg1\) \{\n\s*const ret = )new Uint8Array\(getArrayU8FromWasm0\(arg0, arg1\)\);/g,
      "$1new __ksArrU8(getArrayU8FromWasm0(arg0, arg1));",
      "new __ksArrU8(getArrayU8FromWasm0(arg0, arg1));",
    ],
    [
      /(__wbg_getRandomValues_[0-9a-f]+: function\(arg0, arg1\) \{\n\s*)globalThis\.crypto\.getRandomValues\(getArrayU8FromWasm0\(arg0, arg1\)\);/g,
      "$1__ksArrApply(__ksArrRandom, __ksArrCrypto, [getArrayU8FromWasm0(arg0, arg1)]);",
      "__ksArrApply(__ksArrRandom, __ksArrCrypto, [getArrayU8FromWasm0(arg0, arg1)]);",
    ],
  ];
  for (const [re, to, needle] of imports) {
    const hits = source.match(re) ?? [];
    out = out.replace(re, to);
    if (hits.length > 0 && !out.includes(needle))
      throw new Error("expected generated wasm memory view import to be rewritten");
  }
  if (/stringFrom(?:Latin1|Utf16)\(getArray/.test(out))
    throw new Error("expected generated string imports to copy their units");
  return ARRAY_GLUE_PREAMBLE + out;
}

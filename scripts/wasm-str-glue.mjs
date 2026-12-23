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
    return decodeText(mem.subarray(ptr, ptr + len));
}`;

/** @param {string} source @returns {string} */
export function rewriteGetStringFromWasm(source) {
  if (source.includes(GET_STRING_FAST_MARKER)) return source;
  const at = source.indexOf(GET_STRING_TARGET);
  if (at < 0 || source.indexOf(GET_STRING_TARGET, at + GET_STRING_TARGET.length) >= 0) {
    throw new Error("expected exactly one generated getStringFromWasm0 function");
  }
  return (
    GET_STRING_PREAMBLE +
    source.slice(0, at) +
    GET_STRING_REPLACEMENT +
    source.slice(at + GET_STRING_TARGET.length)
  );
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
        const ptr = malloc(buf.length, 1) >>> 0;
        getUint8ArrayMemory0().subarray(ptr, ptr + buf.length).set(buf);
        WASM_VECTOR_LEN = buf.length;
        return ptr;
    }

    if (len > 20 && len <= 65536 && (len > 256 || arg.charCodeAt(0) > 0x7F)) {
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
            const code = arg.charCodeAt(offset);
            if (code > 0x7F) break;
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
            const code = arg.charCodeAt(offset);
            if (code > 0x7F) break;
            mem[ptr + offset] = code;
        }
        read = offset;
        if (offset === 64) {
            const ret = cachedTextEncoder.encodeInto(arg, mem.subarray(ptr, ptr + len));
            read = ret.read;
            offset = ret.written;
        }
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
  const resetReplacement =
    FINALIZE_INIT_RESET + "    __ksEncBuf = null;\n    __ksEncView = null;\n";
  const replaced = source
    .slice(0, at)
    .concat(PASS_STRING_REPLACEMENT, source.slice(at + PASS_STRING_TARGET.length))
    .replace(FINALIZE_INIT_RESET, resetReplacement);
  return PASS_STRING_PREAMBLE + replaced;
}

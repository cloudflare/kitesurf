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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Other built-in methods that many libraries call.

setup(
  'const text = "The quick brown fox jumps over the lazy dog"; const when = new Date(2024, 2, 15, 13, 45); const enc = new Uint8Array(64); const err = new Error("x");',
);

op("lastIndexOf", "r = text.lastIndexOf('o');");
op("search", "r = text.search(/fox/);");
op("codePointAt", "r = text.codePointAt(i & 31);");
op("fromCodePoint", "r = String.fromCodePoint(128512);");
op("normalize", "r = text.normalize('NFC');");
op("concat method", "r = text.concat('a', 'b');");
op("getTime", "r = when.getTime();");
op("date hours", "r = when.getHours() * 60 + when.getMinutes();");
op("date day", "r = when.getDay();");
op("date valueOf", "r = +when;");
op("Math.ceil", "r = Math.ceil(i / 3);");
op("Math.pow", "r = Math.pow(i & 7, 2);");
op("Math.sin cos", "r = Math.sin(i) + Math.cos(i);");
op("Number.isFinite", "r = Number.isFinite(i) && isFinite(1.5);");
op("set clear", "s.add(i); s.clear();", "const s = new Set()");
op("weakset", "w.add(text2); r = w.has(text2);", "const w = new WeakSet(), text2 = {}");
op("Float32Array", "r = new Float32Array(16);");
op("Float64Array from", "r = new Float64Array([1, 2, 3, 4]);");
op(
  "DataView",
  "v.setUint32(0, i); r = v.getUint16(2);",
  "const v = new DataView(new ArrayBuffer(16))",
);
op("typed fill", "r = enc.fill(i & 255);");
op("new TypeError", "r = new TypeError('bad value');");
op("error stack", "r = new Error('x').stack.length;");
op("valueOf", "r = user.valueOf();", "const user = {}");
op(
  "sort by number key",
  "r = rows.slice().sort((a, b) => b.n - a.n);",
  "const rows = Array.from({ length: 200 }, (_, k) => ({ n: (k * 73) % 200 }))",
);
op(
  "large map filter",
  "r = big.map((x) => x + 1).filter((x) => x & 1).length;",
  "const big = Array.from({ length: 1000 }, (_, k) => k)",
);

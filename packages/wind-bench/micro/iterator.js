// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Every common kind of iterator with every common way to read it, 12 items each.

setup(
  'const list = Array.from({ length: 12 }, (_, i) => "v" + i); const text = "hello worlds"; const pairs = list.map((v, i) => [v, i]); const map = new Map(pairs); const set = new Set(list); const numbers = new Set([1, 5, 3, 9]); const object = Object.fromEntries(pairs); const bytes = new Uint8Array(12); function* gen() { for (let i = 0; i < 12; i++) yield i; } function* outer() { yield* list; } const range = { [Symbol.iterator]() { let k = 0; return { next() { return k < 12 ? { value: k++, done: false } : { value: undefined, done: true }; } }; } };',
);

op("for of array", "let s = 0; for (const x of list) s++; r = s;");
op("spread array", "r = [...list];");
op("from array", "r = Array.from(list);");
op("for of array keys", "let s = 0; for (const x of list.keys()) s++; r = s;");
op("spread array keys", "r = [...list.keys()];");
op("from array keys", "r = Array.from(list.keys());");
op("for of array values", "let s = 0; for (const x of list.values()) s++; r = s;");
op("spread array values", "r = [...list.values()];");
op("from array values", "r = Array.from(list.values());");
op("for of array entries", "let s = 0; for (const x of list.entries()) s++; r = s;");
op("spread array entries", "r = [...list.entries()];");
op("from array entries", "r = Array.from(list.entries());");
op("for of string", "let s = 0; for (const x of text) s++; r = s;");
op("spread string", "r = [...text];");
op("from string", "r = Array.from(text);");
op("for of map", "let s = 0; for (const x of map) s++; r = s;");
op("spread map", "r = [...map];");
op("from map", "r = Array.from(map);");
op("for of map keys", "let s = 0; for (const x of map.keys()) s++; r = s;");
op("spread map keys", "r = [...map.keys()];");
op("from map keys", "r = Array.from(map.keys());");
op("for of map values", "let s = 0; for (const x of map.values()) s++; r = s;");
op("spread map values", "r = [...map.values()];");
op("from map values", "r = Array.from(map.values());");
op("for of map entries", "let s = 0; for (const x of map.entries()) s++; r = s;");
op("spread map entries", "r = [...map.entries()];");
op("from map entries", "r = Array.from(map.entries());");
op("for of set", "let s = 0; for (const x of set) s++; r = s;");
op("spread set", "r = [...set];");
op("from set", "r = Array.from(set);");
op("for of set values", "let s = 0; for (const x of set.values()) s++; r = s;");
op("spread set values", "r = [...set.values()];");
op("from set values", "r = Array.from(set.values());");
op("for of typed array", "let s = 0; for (const x of bytes) s++; r = s;");
op("spread typed array", "r = [...bytes];");
op("from typed array", "r = Array.from(bytes);");
op("for of generator", "let s = 0; for (const x of gen()) s++; r = s;");
op("spread generator", "r = [...gen()];");
op("from generator", "r = Array.from(gen());");
op("for of own iterator", "let s = 0; for (const x of range) s++; r = s;");
op("spread own iterator", "r = [...range];");
op("from own iterator", "r = Array.from(range);");
op("for of pairs of map", "let s = 0; for (const [k, v] of map) s += v; r = s;");
op(
  "for of Object.entries",
  "let s = 0; for (const [k, v] of Object.entries(object)) s += v; r = s;",
);
op("from with function", "r = Array.from(set, (x) => x);");
op("new Map of pairs", "r = new Map(pairs);");
op("new Set of array", "r = new Set(list);");
op("new Map of map", "r = new Map(map);");
op("destructure map entry", "const [first] = map; r = first;");
op("destructure set", "const [a, b] = set; r = b;");
op("Object.fromEntries of map", "r = Object.fromEntries(map);");
op("call with spread set", "r = Math.max(...numbers);");
op(
  "next by hand",
  "const it = list[Symbol.iterator](); let step; while (!(step = it.next()).done) r = step.value;",
);
op("generator delegate", "r = [...outer()];");
op(
  "for of arguments",
  "r = f(1, 2, 3, 4);",
  "function f() { let s = 0; for (const x of arguments) s += x; return s; }",
);
op("sorted map", "r = [...map].sort((a, b) => b[1] - a[1]);");
op("map filter of map", "r = new Map([...map].filter(([k, v]) => v & 1));");

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Map, Set, WeakMap and typed arrays.

setup(`
  const names = Array.from({ length: 64 }, (_, i) => "key" + i);
  const map = new Map(names.map((n, i) => [n, i]));
  const set = new Set(names);
  const objects = names.map((n) => ({ n }));
  const weak = new WeakMap(objects.map((o) => [o, 1]));
  const bytes = new Uint8Array(256);`);

op("map get string", `r = map.get(names[i & 63]);`);
op("map set existing", `map.set(names[i & 63], i);`);
op("map has missing", `r = map.has('nothing');`);
op("map build 16", `const m = new Map(); for (let k = 0; k < 16; k++) m.set(names[k], k); r = m;`);
op("map number keys", `r = m.get(i & 63);`, `const m = new Map(names.map((n, k) => [k, n]))`);
op(
  "map object keys",
  `r = m.get(objects[i & 63]);`,
  `const m = new Map(objects.map((o) => [o, 1]))`,
);
op("map forEach", `let s = 0; map.forEach((v) => { s += v; }); r = s;`);
op("map to array", `r = Array.from(map.values());`);
op("map add delete", `map.set('extra', i); r = map.delete('extra');`);
op("set has", `r = set.has(names[i & 63]);`);
op("set add delete", `set.add('extra'); r = set.delete('extra');`);
op("set build 16", `const s = new Set(); for (let k = 0; k < 16; k++) s.add(names[k]); r = s;`);
op("weakmap get", `r = weak.get(objects[i & 63]);`);
op("weakmap set", `weak.set(objects[i & 63], i);`);
op("symbol key", `r = o[key];`, `const key = Symbol('k'); const o = { [key]: 1 }`);
op("typed read write", `bytes[i & 255] = i; r = bytes[(i + 1) & 255];`);
op("typed create 64", `r = new Uint8Array(64);`);
op("typed set", `r = new Uint8Array(256); r.set(bytes);`);
op("typed subarray", `r = bytes.subarray(8, 64);`);
op("object as map", `r = o[names[i & 63]];`, `const o = Object.fromEntries(map)`);

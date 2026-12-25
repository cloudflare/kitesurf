// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Destructuring, iterators and generators.

setup(`
  const pairs = [["a", 1], ["b", 2], ["c", 3], ["d", 4]];
  const list = [1, 2, 3, 4, 5, 6, 7, 8];
  const map = new Map(pairs);
  const set = new Set(list);`);

op("for of array", `let s = 0; for (const x of list) s += x; r = s;`);
op("for of pairs", `let s = 0; for (const [k, v] of pairs) s += v; r = s;`);
op("for of entries", `let s = 0; for (const [k, v] of list.entries()) s += k * v; r = s;`);
op("for of map", `let s = 0; for (const [k, v] of map) s += v; r = s;`);
op("for of set", `let s = 0; for (const v of set) s += v; r = s;`);
op("array destructure", `const [a, b] = pairs[i & 3]; r = b;`);
op("array rest", `const [head, ...tail] = list; r = tail;`);
op("swap", `[a, b] = [b, a]; r = a;`, `let a = 1, b = 2`);
op(
  "generator 8",
  `let s = 0; for (const x of g()) s += x; r = s;`,
  `function* g() { for (let k = 0; k < 8; k++) yield k; }`,
);
op(
  "custom iterator",
  `r = [...o];`,
  `const o = { [Symbol.iterator]() { let k = 0; return { next: () => ({ value: k, done: k++ >= 4 }) }; } }`,
);
op("break early", `for (const x of list) if (x === 2) { r = x; break; }`);

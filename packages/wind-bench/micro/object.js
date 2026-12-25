// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Records: reading, copying, listing and testing properties.

setup(`
  const user = { id: 1, name: "Ann", email: "ann@example.com", age: 41, admin: false, tags: ["a", "b"] };
  const defaults = { color: "red", size: 10, visible: true };
  const deep = { a: { b: { c: { d: 5 } } } };
  const keys = ["id", "name", "email", "age", "missing"];
  const shapes = [{ x: 1 }, { y: 0, x: 2 }, { z: 0, y: 0, x: 3 }, { w: 0, x: 4 }];`);

op("literal", `r = { id: i, name: 'n', done: false };`);
op("empty then add", `const o = {}; o.a = i; o.b = 2; o.c = 3; r = o;`);
op("read", `r = user.age;`);
op("read deep", `r = deep.a.b.c.d;`);
op("read four shapes", `r = shapes[i & 3].x;`);
op("write", `target.age = i;`, `const target = { age: 0 }`);
op("computed read", `r = user[keys[i % 5]];`);
op("computed write", `const o = {}; for (const k of keys) o[k] = i; r = o;`);
op("optional chain", `r = deep?.a?.x?.c ?? 'none';`);
op("destructure", `const { id, name, email } = user; r = id + name.length + email.length;`);
op("destructure default", `const { id, role = 'guest', ...rest } = user; r = rest;`);
op("spread", `r = { ...user };`);
op("spread override", `r = { ...user, age: i };`);
op("assign", `r = Object.assign({}, defaults, user);`);
op("keys", `r = Object.keys(user);`);
op("values", `r = Object.values(user);`);
op("entries", `r = Object.entries(user);`);
op("entries loop", `let s = 0; for (const [k, v] of Object.entries(user)) s += k.length; r = s;`);
op("for in", `let s = 0; for (const k in user) s += k.length; r = s;`);
op("fromEntries", `r = Object.fromEntries(pairs);`, `const pairs = Object.entries(user)`);
op("in", `r = 'email' in user;`);
op("hasOwnProperty", `r = user.hasOwnProperty('email');`);
op(
  "hasOwn call",
  `r = has.call(user, keys[i % 5]);`,
  `const has = Object.prototype.hasOwnProperty`,
);
op("Object.hasOwn", `r = Object.hasOwn(user, 'missing');`);
op("delete", `const o = { a: 1, b: 2, c: 3 }; delete o.b; r = o;`);
op("freeze", `r = Object.freeze({ a: i, b: 2 });`);
op("defineProperty", `r = Object.defineProperty({}, 'x', { value: i, enumerable: true });`);
op(
  "define getter",
  `r = Object.defineProperty({}, 'x', { get: get, enumerable: true });`,
  `const get = () => 1`,
);
op(
  "getter setter",
  `o.value = i; r = o.value;`,
  `const o = { n: 0, get value() { return this.n; }, set value(v) { this.n = v; } }`,
);
op("typeof", `r = typeof keys[i % 5] === 'string' && typeof user === 'object';`);
op("truthy chain", `r = user && user.tags && user.tags.length > 0;`);
op("toString tag", `r = Object.prototype.toString.call(user);`);
op(
  "dictionary count",
  `const w = keys[i % 5]; counts[w] = (counts[w] || 0) + 1;`,
  `const counts = {}`,
);

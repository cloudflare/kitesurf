// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Walking the keys of objects as compiled code and older libraries do it.

setup(
  'const user = { id: 1, name: "Ann", email: "a@b.c", age: 4 }; const names = ["id", "name", "nope", "age"]; const wide = {}; for (let k = 0; k < 12; k++) wide["key" + k] = k; const child = Object.create(user); child.own = 1; class Model { constructor() { this.a = 1; this.b = 2; this.c = 3; } get() {} } const model = new Model(); const table = {}; for (let k = 0; k < 100; k++) table["row" + k] = k; const byId = {}; for (let k = 0; k < 12; k++) byId[k * 7] = k; const list = [1, 2, 3, 4, 5, 6]; const empty = {}; const many = Array.from({ length: 16 }, (_, k) => { const o = {}; for (let n = 0; n <= k % 6; n++) o["p" + k + "_" + n] = n; return o; });',
);

op("for in 4 keys", "let s = 0; for (const k in user) s++; r = s;");
op("for in 12 keys", "let s = 0; for (const k in wide) s++; r = s;");
op("for in and read", "let s = 0; for (const k in wide) s += wide[k]; r = s;");
op(
  "for in with own check",
  "let s = 0; for (const k in wide) if (Object.prototype.hasOwnProperty.call(wide, k)) s += wide[k]; r = s;",
);
op(
  "for in with method check",
  "let s = 0; for (const k in wide) if (wide.hasOwnProperty(k)) s++; r = s;",
);
op("for in and copy", "const o = {}; for (const k in user) o[k] = user[k]; r = o;");
op("for in inherited", "let s = 0; for (const k in child) s++; r = s;");
op("for in class object", "let s = 0; for (const k in model) s++; r = s;");
op("for in table 100", "let s = 0; for (const k in table) s += table[k]; r = s;");
op("for in number keys", "let s = 0; for (const k in byId) s += byId[k]; r = s;");
op("for in array", "let s = 0; for (const k in list) s += list[k]; r = s;");
op("for in empty", "let s = 0; for (const k in empty) s++; r = s;");
op(
  "is empty object",
  "r = isEmpty(user);",
  "function isEmpty(o) { for (const k in o) return false; return true; }",
);
op("for in nothing", "for (const k in undefined) r = k;");
op("for in and delete", "const o = { a: 1, b: 2, c: 3 }; for (const k in o) delete o[k]; r = o;");
op("for in 16 shapes", "let s = 0; for (const k in many[i & 15]) s++; r = s;");
op("own check", "r = Object.prototype.hasOwnProperty.call(user, 'name');");
op(
  "own check cached",
  "r = has.call(user, 'name');",
  "const has = Object.prototype.hasOwnProperty",
);
op("own check changing key", "r = user.hasOwnProperty(names[i & 3]);");
op("Object.hasOwn", "r = Object.hasOwn(user, names[i & 3]);");
op("in changing key", "r = names[i & 3] in user;");
op(
  "Object.keys and read",
  "let s = 0; const ks = Object.keys(wide); for (let k = 0; k < ks.length; k++) s += wide[ks[k]]; r = s;",
);
op("Object.keys forEach", "let s = 0; Object.keys(wide).forEach((k) => { s += wide[k]; }); r = s;");

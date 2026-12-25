// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Setting up objects, prototypes and property descriptors, as libraries do when they load.

setup(
  'const base = { kind() { return 1; } }; const user = { id: 1, name: "Ann", tags: [] }; class A { m() {} } class B extends A {} const b = new B(); const sym = Symbol("s");',
);

op("create null", "r = Object.create(null);");
op("create null fill", "const o = Object.create(null); o.a = i; o.b = 2; r = o;");
op("create from", "r = Object.create(base);");
op(
  "create descriptors",
  "r = Object.create(base, { x: { value: i, writable: true, enumerable: true, configurable: true } });",
);
op("getPrototypeOf", "r = Object.getPrototypeOf(b);");
op("setPrototypeOf", "r = Object.setPrototypeOf({ x: i }, base);");
op(
  "defineProperties",
  "r = Object.defineProperties({}, { a: { value: i }, b: { get() { return 1; } } });",
);
op("getOwnPropertyDescriptor", "r = Object.getOwnPropertyDescriptor(user, 'name');");
op("getOwnPropertyNames", "r = Object.getOwnPropertyNames(A.prototype);");
op("getOwnPropertySymbols", "r = Object.getOwnPropertySymbols(user);");
op("getOwnPropertyDescriptors", "r = Object.getOwnPropertyDescriptors(user);");
op("inherited method", "r = b.m();");
op("isPrototypeOf", "r = A.prototype.isPrototypeOf(b);");
op("Reflect.ownKeys", "r = Reflect.ownKeys(user);");
op("Reflect.construct", "r = Reflect.construct(A, []);");
op("symbol for", "r = Symbol.for('app.key');");
op("constructor name", "r = b.constructor.name;");
op(
  "plain object check",
  "const p = Object.getPrototypeOf(user); r = p === null || p === Object.prototype;",
);

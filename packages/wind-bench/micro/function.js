// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Calls, closures and classes.

setup(`
  const add = (a, b) => a + b;
  function three(a, b, c) { return a + b + c; }
  class Shape { constructor(x, y) { this.x = x; this.y = y; } area() { return this.x * this.y; } static make(x) { return new Shape(x, 1); } get wide() { return this.x > this.y; } }
  class Box extends Shape { constructor(x, y, z) { super(x, y); this.z = z; } area() { return super.area() * this.z; } }
  class Secret { #n = 0; bump() { return ++this.#n; } }
  function Old(x) { this.x = x; }
  Old.prototype.get = function () { return this.x; };`);

op("call arrow", `r = add(i, 1);`);
op("call function", `r = three(i, 1, 2);`);
op("missing argument", `r = three(i, 1);`);
op("default argument", `r = f(i);`, `const f = (a, b = 2) => a + b`);
op(
  "options argument",
  `r = f({ width: i });`,
  `const f = ({ width = 1, height = 2 } = {}) => width + height`,
);
op("rest argument", `r = f(1, 2, i);`, `const f = (...all) => all.length`);
op("spread call", `r = three(...args);`, `const args = [1, 2, 3]`);
op("apply", `r = three.apply(null, args);`, `const args = [1, 2, 3]`);
op("call this", `r = Old.prototype.get.call(o);`, `const o = { x: 4 }`);
op("bind call", `r = f(i);`, `const f = three.bind(null, 1, 2)`);
op("bind create", `r = three.bind(null, i);`);
op(
  "arguments",
  `r = f(1, 2, 3);`,
  `function f() { let s = 0; for (let k = 0; k < arguments.length; k++) s += arguments[k]; return s; }`,
);
op("closure create", `r = () => i;`);
op("closure counter", `r = next();`, `const next = (() => { let n = 0; return () => ++n; })()`);
op("iife", `r = (function (x) { return x + 1; })(i);`);
op("recursion fib 10", `r = fib(10);`, `const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2))`);
op("class new", `r = new Shape(i, 2);`);
op("class method", `r = s.area();`, `const s = new Shape(3, 4)`);
op("class getter", `r = s.wide;`, `const s = new Shape(3, 4)`);
op("class static", `r = Shape.make(i);`);
op("subclass new", `r = new Box(i, 2, 3);`);
op("super method", `r = b.area();`, `const b = new Box(1, 2, 3)`);
op("private field", `r = s.bump();`, `const s = new Secret()`);
op("prototype new", `r = new Old(i);`);
op("prototype method", `r = o.get();`, `const o = new Old(5)`);
op("instanceof", `r = b instanceof Shape;`, `const b = new Box(1, 2, 3)`);
op("class define", `class A { constructor() { this.a = 1; } one() {} two() {} } r = A;`);
op("try catch no throw", `try { r = add(i, 1); } catch (e) { r = e; }`);
op("throw catch", `try { throw new Error('bad'); } catch (e) { r = e.message; }`);
op(
  "switch string",
  `switch (kinds[i & 3]) { case 'add': r = 1; break; case 'remove': r = 2; break; case 'update': r = 3; break; default: r = 0; }`,
  `const kinds = ['add', 'remove', 'update', 'other']`,
);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Classes as components, models and custom elements use them.

setup(
  'class Model { static count = 0; name = "m"; items = []; constructor(id) { this.id = id; } get size() { return this.items.length; } set label(v) { this.name = v; } add(x) { this.items.push(x); return this; } toString() { return this.name + this.id; } static make(id) { return new this(id); } } class View extends Model { visible = true; constructor(id) { super(id); this.child = null; } add(x) { super.add(x); return this; } render() { return this.visible ? this.toString() : ""; } } class Priv { #a = 1; #b = 2; get sum() { return this.#a + this.#b; } set a(v) { this.#a = v; } #hidden() { return this.#a; } call() { return this.#hidden(); } static is(o) { return #a in o; } } class Bound { constructor() { this.n = 0; this.click = this.click.bind(this); } click() { return this.n; } } class Arrow { n = 0; click = () => this.n; } class Err extends Error { constructor(m) { super(m); this.name = "Err"; } } class List extends Array {} const m = new Model(1), v = new View(2), p = new Priv();',
);

op("new with fields", "r = new Model(i);");
op("new subclass with fields", "r = new View(i);");
op("new without constructor", "r = new E();", "class E extends Model {}");
op("new plain", "r = new P(i, 2);", "class P { constructor(x, y) { this.x = x; this.y = y; } }");
op("new private fields", "r = new Priv();");
op("new bound method", "r = new Bound();");
op("new arrow field", "r = new Arrow();");
op("new custom error", "r = new Err('x');");
op("new list subclass", "r = new List();");
op("method", "r = m.toString();");
op("inherited method", "r = v.render();");
op("chained method", "o.items.length = 0; r = o.add(1).add(2);", "const o = new Model(1)");
op("super method", "o.items.length = 0; r = o.add(i);", "const o = new View(1)");
op("getter", "r = m.size;");
op("setter", "m.label = 'x';");
op("static method", "r = Model.make(i);");
op("static field", "Model.count++;");
op("private getter", "r = p.sum;");
op("private setter", "p.a = i;");
op("private method", "r = p.call();");
op("private in", "r = Priv.is(p);");
op("bound call", "r = click();", "const { click } = new Bound()");
op("define plain", "r = class { constructor(a) { this.a = a; } get() { return this.a; } };");
op("define with fields", "r = class { a = 1; b = []; static c = 2; };");
op("define subclass", "r = class extends Model { render() { return super.toString(); } };");
op("define 8 methods", "r = class { a() {} b() {} c() {} d() {} e() {} f() {} g() {} h() {} };");
op(
  "define accessors",
  "r = class { get a() { return 1; } set a(v) {} static get tag() { return 'x'; } };",
);
op("define private", "r = class { #a = 1; get a() { return this.#a; } };");
op(
  "mixin",
  "r = mix(Model);",
  "const mix = (Base) => class extends Base { extra() { return 1; } }",
);
op("instanceof subclass", "r = v instanceof Model;");
op(
  "new.target check",
  "r = new T();",
  "class T { constructor() { if (new.target === undefined) throw 1; } }",
);

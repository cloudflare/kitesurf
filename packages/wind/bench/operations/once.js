// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const run = (0, eval);
  const next = () => (globalThis.made = (globalThis.made || 0) + 1);
  const pad = () => "/*" + next() + "*/";
  const small = "(function () { var a = 1; function f(x) { return x + a; } return f(2); })()";
  const config =
    "({ name: 'app', version: '1.2.3', routes: [{ path: '/', view: 'home' }, { path: '/about', view: 'about', exact: true }], flags: { a: true, b: false, c: null }, sizes: [1, 2, 3, 4, 5] })";
  const lib =
    "(function () { 'use strict'; var cache = {}; function noop() {} " +
    Array.from(
      { length: 30 },
      (_, k) =>
        "function helper" +
        k +
        "(a, b) { if (!a) { return b; } var out = []; for (var i = 0; i < a.length; i++) { if (a[i] !== b && typeof a[i] === 'string') { out.push(a[i].trim() + " +
        k +
        "); } else { out.push(noop); } } cache['k" +
        k +
        "'] = out; return out.length > 2 ? out.slice(1) : out; }",
    ).join(" ") +
    " return { helper0: helper0, helper7: helper7 }; })()";
  const classes =
    "(function () { class Base { constructor(o) { this.o = o; this.init(); } init() {} render() { return this.o.a; } } class View extends Base { init() { this.n = this.o.b; } render() { return super.render() + this.n; } get size() { return this.n; } static of(o) { return new View(o); } } return View.of({ a: 1, b: 2 }).render(); })()";
  return {
    once__small_function: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = run(small + pad(i));
        }
        return r;
      };
    })(),
    once__config_object: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = run(config + pad(i));
        }
        return r;
      };
    })(),
    once__library_30_unused: (() => {
      let r;
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          r = run(lib + pad(i));
        }
        return r;
      };
    })(),
    once__library_2_used: (() => {
      let r;
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          const l = run(lib + pad(i));
          r = l.helper0(["a", "b"], 1).length + l.helper7(["c"], 2).length;
        }
        return r;
      };
    })(),
    once__classes: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = run(classes + pad(i));
        }
        return r;
      };
    })(),
    once__new_Function: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = new Function("a", "b", "return a + b + " + next())(1, 2);
        }
        return r;
      };
    })(),
    once__arrow_chain: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = run(
            "[1, 2, 3].map((x) => x * " +
              next() +
              ").filter((x) => x > 1).reduce((a, b) => a + b, 0)",
          );
        }
        return r;
      };
    })(),
    once__template_and_destructure: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = run("(({ a, b: [c] = [1] }) => `${a}-${c}-" + next() + "`)({ a: 1 })");
        }
        return r;
      };
    })(),
  };
})();

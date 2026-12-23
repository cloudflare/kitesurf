// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for writing and loading stored scripts.

use super::*;
use crate::vm::Vm;

const HASH: SourceHash = [7; 32];

/// One script for each part of the language that the loader could get wrong. All of them end in
/// a string that depends on the functions in them.
const SCRIPTS: &[(&str, &str)] = &[
    (
        "toString",
        "function  f ( a,b ) { return a /* é */ }\n var o = { m ( ) { }, get  g() { return 1 }, \
         async  *h() {}, ['x' + 1] : x=>x };\n class  A  { constructor ( ) { } s () { } }\n \
         [f, o.m, Object.getOwnPropertyDescriptor(o, 'g').get, o.h, o.x1, A, A.prototype.s, \
         class B extends A { }, function(){}].join('\\n')",
    ),
    (
        "name and length",
        "function f(a, b = 1, c) {} var g = (x, y) => {}, o = { m(a) {}, set s(v) {}, 1: () => 1 };\
         class C { static k(a, b, c) {} #p() {} static n(o) { return o.#p.name } }\
         [f.name, f.length, g.name, g.length, o.m.name, o.m.length, o[1].name, C.name, C.length, \
         C.k.name, C.k.length, C.n(new C), (function(){}).name, (class {}).name, \
         Object.getOwnPropertyDescriptor(o, 's').set.name, Object.getOwnPropertyNames(f)].join()",
    ),
    (
        "direct eval and with",
        "var out = []; function f(a) { let b = 2; { const c = 3; eval('var d = a + b + c'); } \
         return d + eval('(function(){ return a * b + d })()') } out.push(f(1));\
         function g(o) { with (o) { return (function() { return p + eval('p') })() } }\
         out.push(g({ p: 5 })); function h() { 'use strict'; eval('var z = 1'); \
         return typeof z } out.push(h()); function n() { return eval('new.target') === n } \
         out.push(new n() instanceof n, (() => eval('typeof this'))()); out.join()",
    ),
    (
        "class fields and private names",
        "var log = []; class A { #x = log.push('x'); y = this.#x + 1; static #n = 0; \
         static z = A.#n++; ['c' + 'd'] = () => this.y; #m() { return this.#x } \
         get #g() { return this.#m() * 10 } set #g(v) { this.#x = v } \
         t() { this.#g = 7; return this.#g } static has(o) { return #x in o } \
         static { log.push('static ' + A.#n) } } \
         class B extends A { #x = 'own'; r() { return this.#x + super.t() } } \
         class D extends A { w = 1 } class E extends D {} \
         var b = new B; [b.y, b.cd(), b.r(), A.has(b), A.has({}), new E().w, new E(1).y, log].join()",
    ),
    (
        "constructors",
        "class P { constructor(...a) { this.a = a; this.t = new.target.name } } \
         class Q extends P {} class R extends Q { f = this.a.length } class S extends R { \
         constructor(x) { super(x, x); this.s = super.constructor === R } } \
         class T extends P { constructor() { } } \
         var bad = []; for (var F of [T, () => 1, { m() {} }.m]) try { new F } \
         catch (e) { bad.push(e.name) } try { P() } catch (e) { bad.push(e.name) } \
         function U(a) { this.u = a } U.prototype.v = 3; \
         [new Q(1, 2).a, new Q().t, new R(1, 2, 3).f, new S(4).a, new S(4).s, new U(9).u, \
         new U().v, Reflect.construct(P, [1], S) instanceof S, bad].join()",
    ),
    (
        "getters and setters",
        "var o = { _v: 1, get v() { return this._v }, set v(x) { this._v = x * 2 } }; o.v = 4; \
         class C { static get [`a${1}`]() { return super.toString === Function.prototype.toString } \
         } [o.v, C.a1, Object.keys(o)].join()",
    ),
    (
        "template objects",
        "function tag(s) { return s } function one() { return tag`a${1}\\u0041\\x` } \
         function two() { return tag`a${1}\\u0041\\x` } \
         [one() === one(), one() === two(), one().raw, one()[1] === undefined, \
         Object.isFrozen(one()), `x${1}y${one()[0]}`].join()",
    ),
    (
        "generators",
        "var log = []; function* g(a = log.push('a'), { b } = { b: 2 }, ...c) { \
         log.push('body'); try { var x = yield a; yield* [x, b, ...c]; } finally { log.push('f') } \
         } var i = g(undefined, undefined, 8); log.push('made'); \
         var r = [i.next().value, i.next('x').value, i.next().value, i.next().value, \
         i.return(5).value]; class K { *[Symbol.iterator]() { yield* arguments; yield this.k } \
         k = 1 } function* bad(a = null.x) {} try { bad() } catch (e) { log.push(e.name) } \
         [r, [...new K], log, g.prototype.__proto__ === (function*(){}).prototype.__proto__].join()",
    ),
    (
        "async functions",
        "var log = []; async function f(a, b = a + 1) { log.push('start'); \
         const c = await b; log.push('after ' + c); return [...arguments].length } \
         async function* ag(n = 2) { while (n--) yield n } \
         var o = { async m() { for await (const v of ag()) log.push(v); return this === o }, \
         a: async x => { throw x } }; f(1).then(v => log.push('len ' + v)); \
         o.m().then(v => log.push(v)); o.a('no').catch(e => log.push(e)); \
         (async ({ q }) => q)().catch(e => log.push(e.name)); \
         ({ toString() { return log.join() } })",
    ),
    (
        "default parameters",
        "var x = 'outer'; function f(a = x, b = () => a, c = b() + '!') { var x = 'in'; \
         a = 'changed'; return [a, b(), c, x].join('-') } \
         function g(a, a2 = arguments.length, [b, ...c] = 'xyz', { d: { e = 5 } = {} } = {}) { \
         return [a, a2, b, c, e].join('-') } [f(), f(1), g(), g(1, undefined, [7, 8])].join()",
    ),
    (
        "arguments",
        "function m(a, b) { arguments[0] = 9; b = 8; return [a, arguments[1], arguments.length] } \
         function s(a) { 'use strict'; arguments[0] = 9; return [a, arguments.length] } \
         function c() { return (() => arguments[1])() } function n() { return arguments.callee === n }\
         function many() { return [].slice.call(arguments, 2).join('') } \
         [m(1, 2, 3), m(1), s(1, 2), c(3, 4), n(), many(1, 2, 3, 4, 5), \
         many.apply(null, [...'abcdef'])].join()",
    ),
    (
        "labelled and block functions",
        "var out = [typeof b, typeof c]; l: function lab() { return 'lab' } { out.push(b()); \
         function b() { return 'b' } } if (true) function c() { return 'c' } \
         switch (1) { case 0: function d() { return 'd' } default: out.push(d()) } \
         a: for (var i = 0; i < 3; i++) for (;;) { if (i == 1) break a; continue a } \
         (function() { 'use strict'; { function inner() {} } out.push(typeof inner) })(); \
         out.push(lab(), b(), c(), i); out.join()",
    ),
    (
        "constants",
        "function f() { return [1.5, -0, 1e300, 123456789012345678901234567890n, -5n, 'é', \
         '\\u{1F600}', '\\uD800', 'long enough to be a string of its own', 0x7fffffff, \
         4294967296, NaN, null, true] } function g() { return 1 / f()[1] } \
         function h(x) { return x + 1.25 - 'q' + (x + 'tail') + (3000000000 * x) } \
         [f().map(v => typeof v + String(v)), f()[7].charCodeAt(0), g(), h(2), /a+(?<n>b)/gi.exec('xAAb')]\
         .join()",
    ),
    (
        "switch tables",
        "var long = 'x'.repeat(70); function f(v) { switch (v) { case 'a': return 1; case '': return 2; \
         case 'Identifier': return 3; case 'é': return 4; case '\\u03b1\\u03b2': return 5; \
         case 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx': return 6; \
         case 0: return 7; case 1.5: return 8; case -7: return 9; case 4294967296: return 10; \
         case null: return 11; case true: return 12; case 'Identifie': return 13 } return 'none' } \
         ['a', '', 'Ident' + 'ifier', 'é', '\\u03b1' + '\\u03b2', long, -0, 1.5, -7, 2 ** 32, null, \
         true, 'xIdentifiex'.slice(1, -1), 'b', 2, NaN, undefined, long + 'x', '0'].map(f).join()",
    ),
    (
        "private members of classes that run twice",
        "function make(n) { return class { #a = n; #b() { return this.#a * 2 } get #c() { return this.#b() } \
         sum(o) { return this.#a + o.#a + this.#c } static has(o) { return #a in o } set(v) { this.#a = v } } } \
         var A = make(1), B = make(2), out = []; for (var i = 0; i < 3; i++) { var a = new A, b = new B; \
         a.set(i); out.push(a.sum(a), b.sum(b), A.has(a), A.has(b), B.has(b)); \
         try { a.sum(b) } catch (e) { out.push(e.name) } } out.join()",
    ),
    (
        "names from where a function is defined",
        "var f = () => 1, o = { a: function() {}, b: class {}, ['c' + 1]: () => 2 }; let { d = () => 3 } = {}; \
         class C { e = () => 4; static f = function() {} } var g; g = function() {}; \
         [f.name, o.a.name, o.b.name, o.c1.name, d.name, new C().e.name, C.f.name, g.name, \
         (() => 5).name, f.hasOwnProperty('name')].join()",
    ),
    (
        "try, finally and closures",
        "var log = []; function f(n) { for (let i = 0; i < 3; i++) { try { if (i == n) throw i; \
         log.push(() => i) } catch ({ message = 'm' }) { log.push(() => message); continue } \
         finally { log.push(() => 'f' + i) } } return (() => { try { return 'r' } finally { n++ } })() \
         + n } var r = f(1); [r, log.map(g => g())].join()",
    ),
    (
        "globals and hoisting",
        "var before = typeof later + typeof v; function later() { return ++count } var v = 1, count = 0; \
         let lex = later(); const { a, b: [c] } = { a: 1, b: [2] }; undeclared = 3; \
         [before, lex, a, c, undeclared, globalThis.count, typeof missing, 'lex' in globalThis, \
         delete undeclared, (() => { try { tdz; let tdz } catch (e) { return e.name } })()].join()",
    ),
    (
        "nesting",
        "function a() { return function b() { return () => { function c() { return class { \
         static d() { return { e: () => [a.name, b.name, c.name].join('') } } } } return c } } } \
         a()()()().d().e() + a()()().toString().length",
    ),
];

fn source(text: &str) -> Source<'_> {
    Source { text, hash: HASH }
}

/// A stub in a file would run a function of another script.
#[test]
fn the_writer_notices_deferred_functions() {
    let text = "function f() { return 1 }";
    let mut vm = Vm::new();
    let run = |vm: &mut Vm| {
        crate::vm::lazy::compile_script_chunk(vm, text).expect("compile");
        super::write::has_deferred(vm)
    };
    assert!(!run(&mut vm));
    vm.enable_lazy_compilation_forced();
    assert!(run(&mut vm));
}

#[test]
fn equal_scripts_give_equal_bytes() {
    for (area, text) in SCRIPTS {
        let write = || write(&source(text), WriteOptions::default()).expect(area);
        assert_eq!(write(), write(), "{area}");
    }
}

#[test]
fn a_script_that_does_not_compile_has_no_file() {
    for text in ["function f( {", "let a; let a", "return 1"] {
        let error = write(&source(text), WriteOptions::default()).expect_err("syntax");
        assert_eq!(error.kind, crate::ErrorKind::SyntaxError);
    }
}

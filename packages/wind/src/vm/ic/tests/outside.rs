// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An object has room for eight properties in its cell. The ones after those take another path
//! at every site, whether it adds them, overwrites them or reads them.

use super::assert_fast;

const FILL: &str = "const first = (o) => { o.a = 1; o.b = 2; o.c = 3; o.d = 4; o.e = 5; o.f = 6; \
         o.g = 7; o.h = 8; o.i = 9 }, last = (o) => { o.j = 10; o.k = 11; o.l = 12 }; \
     const fill = (o) => { first(o); last(o); return o }, keys = (o) => Object.keys(o).join(''); \
     const sum = (o) => Object.values(o).reduce((a, b) => a + b, 0); \
     for (let i = 0; i < 4; i++) fill({});";

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!("(() => {{ {FILL} {body} }})()");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, *expected, "{body}");
    }
}

#[test]
fn large_objects_are_filled_on_the_fast_path() {
    assert_fast(
        "function Big(v) { this.a = v; this.b = v; this.c = v; this.d = v; this.e = v; this.f = v; \
             this.g = v; this.h = v; this.i = v; this.j = v; this.k = v; this.l = v }",
        "const big = new Big(i); big.k = big.j + big.l",
    );
    assert_fast(
        "var last;",
        "last = { a: i, b: i, c: i, d: i, e: i, f: i, g: i, h: i, i: i, j: i, k: i }; last.k",
    );
    assert_fast(
        "var last;",
        "last = []; last.tag = i; last.mark = i; last.tag",
    );
}

#[test]
fn additions_outside_the_cell_respect_the_prototypes() {
    check(&[
        (
            "const seen = [], o = fill(Object.create({ set j(v) { seen.push(v) } })); \
             return seen + keys(o)",
            "10abcdefghikl",
        ),
        (
            "return keys(fill(Object.create(Object.freeze({ k: 0 }))))",
            "abcdefghijl",
        ),
        (
            "const seen = [], proto = {}; for (let i = 0; i < 3; i++) fill(Object.create(proto)); \
             Object.defineProperty(proto, 'l', { set(v) { seen.push(v) } }); \
             return keys(fill(Object.create(proto))) + seen",
            "abcdefghijk12",
        ),
        (
            "let sets = 0; const o = Object.create(new Proxy({}, { set() { sets++; return true } })); \
             fill(o); return sets + keys(o)",
            "12",
        ),
        (
            "const proto = {}, child = Object.create(proto), read = (o) => o.l; \
             read(child); read(child); fill(proto); return read(child) + keys(child)",
            "12",
        ),
        ("return keys(fill(Object.create(null)))", "abcdefghijkl"),
    ]);
}

#[test]
fn additions_outside_the_cell_respect_the_object() {
    check(&[
        (
            "const o = {}; first(o); Object.preventExtensions(o); last(o); return keys(o)",
            "abcdefghi",
        ),
        (
            "const o = {}; first(o); Object.freeze(o); first(o); last(o); return keys(o) + sum(o)",
            "abcdefghi45",
        ),
        (
            "let sets = 0; const target = {}, set = (t, k, v) => { sets++; t[k] = v; return true }; \
             fill(new Proxy(target, { set })); return sets + keys(target)",
            "12abcdefghijkl",
        ),
        (
            "const o = fill({}); delete o.l; last(o); return keys(o) + sum(o)",
            "abcdefghijkl78",
        ),
        (
            "const o = {}; first(o); delete o.c; last(o); return keys(o) + sum(o)",
            "abdefghijkl75",
        ),
        (
            "const list = [0, 0]; fill(list); list.push(0); return keys(list) + list.length + sum(list)",
            "012abcdefghijkl378",
        ),
        (
            "const f = function named() {}; fill(f); return keys(f) + sum(f) + f.name + f.length",
            "abcdefghijkl78named0",
        ),
        (
            "return keys(fill(new Uint8Array(2))) + keys(fill(new Map())) + keys(fill(/x/))",
            "01abcdefghijklabcdefghijklabcdefghijkl",
        ),
    ]);
}

#[test]
fn fields_outside_the_cell_are_defined_on_whatever_a_constructor_returns() {
    let class = "class Same { constructor(o) { return o } } class Big extends Same { a = 1; b = 2; \
         c = 3; d = 4; e = 5; f = 6; g = 7; h = 8; i = 9; j = 10; k = 11; l = 12 } \
         for (let i = 0; i < 4; i++) new Big({});";
    for (body, expected) in [
        (
            "let calls = 0; const o = new Big({ __proto__: { set j(v) { calls++ } } }); return calls + keys(o)",
            "0abcdefghijkl",
        ),
        (
            "let defined = 0; const target = {}; new Big(new Proxy(target, { \
                 defineProperty(t, k, d) { defined++; return Reflect.defineProperty(t, k, d) } })); \
             return defined + keys(target)",
            "12abcdefghijkl",
        ),
        (
            "try { new Big(Object.preventExtensions({})) } catch (e) { return e.name }",
            "TypeError",
        ),
        ("return keys(new Big(new Uint8Array(1)))", "0abcdefghijkl"),
        ("return sum(new Big([]))", "78"),
    ] {
        check(&[(&format!("{class} {body}"), expected)]);
    }
}

#[test]
fn one_site_finds_properties_inside_and_outside_the_cell() {
    let source = "const copies = [() => fill({}), () => ({ ...fill({}) }), () => Object.assign({}, fill({})), \
            () => JSON.parse(JSON.stringify(fill({}))), () => fill(new (class {})), () => fill([]), \
            () => { const { ...o } = fill({}); return o }]; \
        const small = class { constructor() { this.a = 1 } }; for (let i = 0; i < 20; i++) new small; \
        copies.push(() => fill(new small)); const bad = []; \
        copies.forEach((a, i) => copies.forEach((b, j) => { \
            const read = eval('(o) => [o.a, o.c, o.e, o.h, o.i, o.l].join()'); \
            const write = eval('(o, v) => { o.a = v; o.c = v; o.e = v; o.h = v; o.i = v; o.l = v }'); \
            const x = a(), y = b(), got = [read(x), read(y), read(x)]; \
            for (const v of [0, 1, 2]) { write(x, v); write(y, v + 1); got.push(read(x), read(y)) } \
            const expected = '1,3,5,8,9,12;1,3,5,8,9,12;1,3,5,8,9,12;' + [0, 1, 1, 2, 2, 3] \
                .map((v) => Array(6).fill(v).join()).join(';'); \
            if (got.join(';') !== expected) bad.push([i, j, got.join(';')].join()) })); \
        return bad.join('|')";
    check(&[(source, "")]);
}

const MANY: &str = "var objects = []; for (let i = 0; i < 12; i++) { const o = {}; \
     for (let j = 0; j < i; j++) o['k' + i + '_' + j] = j; o.own = 0; objects.push(o) }";

#[test]
fn a_site_with_more_shapes_than_its_table_still_writes_fast() {
    assert_fast(
        MANY,
        "for (let j = 0; j < objects.length; j++) objects[j].own += i",
    );
}

#[test]
fn a_site_with_more_shapes_than_its_table_respects_every_object() {
    let source = format!(
        "(() => {{ 'use strict'; {MANY} const set = (o, v) => {{ o.own = v }}, read = (o) => o.own; \
         for (let r = 0; r < 3; r++) for (const o of objects) set(o, r); let seen; \
         const attempt = (o) => {{ try {{ set(o, 9); return read(o) }} catch (e) {{ return e.name }} }}; \
         const out = [attempt({{}}), attempt(Object.freeze({{ own: 1 }})), \
             attempt(Object.defineProperty({{}}, 'own', {{ value: 2 }})), \
             attempt({{ get own() {{ return 3 }}, set own(v) {{ seen = v }} }}), seen, \
             attempt(Object.create({{ set own(v) {{ seen = v + 1 }} }})), seen, \
             attempt(Object.assign([], {{ own: 1 }})), attempt(objects[4]), objects[4].own]; \
         const child = Object.create(objects[11]); read(child); read(child); set(objects[11], 7); \
         return out.join() + '|' + read(child) }})()"
    );
    assert_eq!(
        crate::eval_fresh(&source).expect("writes"),
        "9,TypeError,TypeError,3,9,,10,9,9,9|7"
    );
}

const LIST: &str = "function List() { this.n = 1 } var list = new List(), proto = List.prototype; \
     proto.a = proto.b = proto.c = proto.d = proto.e = proto.f = proto.g = proto.h = proto.i = \
     proto.j = proto.k = proto.l = function () { return this.n };";

#[test]
fn methods_outside_the_cell_of_a_prototype_stay_fast() {
    assert_fast(LIST, "list.a(); list.e(); list.i(); list.l()");
}

#[test]
fn methods_outside_the_cell_of_a_prototype_can_change() {
    let source = format!(
        "(() => {{ {LIST} const call = (o) => o.l(); call(list); call(list); const out = [call(list)]; \
         proto.l = () => 2; out.push(call(list), call(list)); \
         Object.defineProperty(proto, 'l', {{ get: () => () => 3, configurable: true }}); \
         out.push(call(list), call(list)); delete proto.l; Object.prototype.l = () => 4; \
         out.push(call(list), call(list)); delete Object.prototype.l; list.l = () => 5; \
         out.push(call(list)); const other = new List(); \
         try {{ call(other) }} catch (e) {{ out.push(e.name) }} return out.join() }})()"
    );
    assert_eq!(
        crate::eval_fresh(&source).expect("methods"),
        "1,2,2,3,3,4,4,5,TypeError"
    );
}

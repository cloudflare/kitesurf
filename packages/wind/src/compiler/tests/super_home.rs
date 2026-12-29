// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_error(source: &str) -> ErrorKind {
    crate::eval_fresh(source).expect_err(source).kind
}

#[test]
fn super_resolves_through_home_object_not_receiver() {
    let source = "class A { get who() { return 'A:' + typeof this; } m() { return 'A.m'; } } \
        class B extends A { who() { return super.who; } call() { return super['m'](); } } \
        class C extends B { m() { return 'C.m'; } } \
        var borrowed = { call: C.prototype.call }; \
        [B.prototype.who.call(3), borrowed.call(), new C().call(), B.prototype.call()].join()";
    assert_eq!(eval(source), "A:number,A.m,A.m,A.m");
    let source = "class A { static s() { return 'A.s'; } } \
        class B extends A { static s() { return 'B>' + super.s(); } } \
        var s = B.s; s()";
    assert_eq!(eval(source), "B>A.s");
    let source = "var proto = { x: 'p' }; \
        var o = { __proto__: proto, m() { return super.x; }, get g() { return super.x; } }; \
        var m = o.m, g = Object.getOwnPropertyDescriptor(o, 'g').get; \
        Object.setPrototypeOf(proto, { x: 'q' }); \
        [m(), ({ m }).m(), g.call(null), Object.setPrototypeOf(o, { x: 'r' }) && o.m()].join()";
    assert_eq!(eval(source), "p,p,p,r");
}

#[test]
fn super_home_reaches_arrows_fields_static_blocks_and_eval() {
    let source = "class A { static s = 'As'; get g() { return 'Ag'; } } \
        class B extends A { \
            f = () => super.g; \
            h = super.g; \
            static sf = () => super.s; \
            static { this.blk = super.s; } \
            #p() { return super.g; } \
            static #q() { return super.s; } \
            m() { return [(() => super.g)(), eval('super.g'), eval('(() => super[\"g\"])()'), \
                this.#p(), B.#q()]; } \
        } \
        var b = new B(); [b.f(), b.h, B.sf(), B.blk, ...b.m()].join()";
    assert_eq!(eval(source), "Ag,Ag,As,As,Ag,Ag,Ag,Ag,As");
    assert_eq!(
        eval_error("function f() { return eval('super.x'); } f()"),
        ErrorKind::SyntaxError
    );
    assert_eq!(
        eval_error("var o = { m() { return () => function () { eval('super.x'); }; } }; o.m()()()"),
        ErrorKind::SyntaxError
    );
}

#[test]
fn direct_eval_in_returned_arrows_uses_the_lexical_receiver() {
    let source = r#"
        class A { get value() { return this.n + 1; } }
        class B extends A {
            make() { return () => eval("super.value"); }
            nested() { return () => () => eval("this.n"); }
        }
        var x = { n: 41 }, other = { n: 0 };
        var read = B.prototype.make.call(x), nested = B.prototype.nested.call(x);
        [read.call(other), nested.call(other).call(other)].join()
    "#;
    assert_eq!(eval(source), "42,41");
}

#[test]
fn direct_eval_in_arrow_defaults_preserves_this() {
    let source = r#"
        function make() {
            return (v = eval("this.x")) => [v, this.x, eval("this.x")].join();
        }
        var f = make.call({ x: 7 });
        f.call({ x: 3 })
    "#;
    assert_eq!(eval(source), "7,7,7");
}

#[test]
fn super_assignment_fixes_base_before_rhs_and_converts_key_after() {
    let source = "var log = []; \
        var one = { set p(v) { log.push('one:' + v + ':' + (this === other)); } }; \
        var two = { set p(v) { log.push('two'); } }; \
        var obj = { __proto__: one, m(k) { return super[k] = (Object.setPrototypeOf(obj, two), \
            log.push('rhs'), 1); } }; \
        var other = { m: obj.m }; \
        var key = { toString() { log.push('key'); return 'p'; } }; \
        var r = other.m(key); \
        r + ':' + log.join()";
    assert_eq!(eval(source), "1:rhs,key,one:1:true");
    let source = "var log = [], key = { toString() { log.push('key'); return 'p'; } }; \
        var n = { __proto__: null, put(k) { super[k] = log.push('rhs'); }, \
            read(k) { return super[k]; } }; \
        var errors = []; \
        try { n.put(key); } catch (e) { errors.push(e.constructor.name); } \
        try { n.read(key); } catch (e) { errors.push(e.constructor.name); } \
        errors.join() + ':' + log.join()";
    assert_eq!(eval(source), "TypeError,TypeError:rhs");
}

#[test]
fn super_destructuring_and_loop_targets_set_through_home_object() {
    let source = "var log = []; \
        var base = { set x(v) { log.push(v + ':' + (this === other)); } }; \
        var obj = { __proto__: base, m(k) { [super.x] = [1]; ({ a: super[k] } = { a: 2 }); \
            for (super.x of [3]); for (super[k] in { 4: 0 }); } }; \
        var other = { set x(v) { log.push('own'); }, m: obj.m }; \
        other.m('x'); log.join()";
    assert_eq!(eval(source), "1:true,2:true,3:true,4:true");
    let source = "var log = []; \
        var key = { toString() { log.push('key'); return 'p'; } }; \
        var it = { [Symbol.iterator]() { return { \
            next() { log.push('next'); return { done: false, value: 7 }; }, \
            return() { log.push('close'); return {}; } }; } }; \
        var o = { __proto__: { set p(v) { log.push('set:' + v); } }, \
            m() { [super[(log.push('lhs'), key)]] = it; } }; \
        o.m(); log.join()";
    assert_eq!(eval(source), "lhs,next,key,set:7,close");
}

#[test]
fn super_reads_calls_and_writes_do_not_consult_global_reflect() {
    let source = r#"
        var calls = 0;
        Reflect.get = function () { calls++; return 100; };
        Reflect.set = function () { calls++; return true; };
        var p = { get x() { return this.v; }, set x(n) { this.v = n; },
                  run(n) { return this.v + n; } };
        var o = { __proto__: p, m(k) {
            var a = super[k]++;
            super.x += 2;
            super[k] ||= 42;
            var b = super[k];
            super.x = 9;
            return [a, b, super["run"](3), calls].join();
        }};
        var other = { v: 3, m: o.m };
        other.m("x")
    "#;
    assert_eq!(eval(source), "3,6,12,0");
}

#[test]
fn super_element_preserves_proxy_receiver_symbol_and_strict_failure() {
    let source = r#"
        var s = Symbol(), log = [];
        var key = { [Symbol.toPrimitive](hint) { log.push(hint); return s; } };
        var p = new Proxy({}, {
            get(t, k, r) { log.push(k === s, r === other); return 2; },
            set(t, k, v, r) { log.push(k === s, v, r === other); return false; }
        });
        var o = { m() { "use strict"; super[key] += 3; } };
        Object.setPrototypeOf(o, p);
        var other = { m: o.m };
        try { other.m(); } catch (e) { log.push(e.name); }
        log.join()
    "#;
    assert_eq!(eval(source), "string,true,true,true,5,true,TypeError");
}

#[test]
fn super_home_object_survives_collection() {
    let source = "function make() { \
            return { __proto__: { v: 'kept' }, m() { return super.v; } }.m; \
        } \
        var f = make(), junk = []; \
        for (var i = 0; i < 2000; i++) junk.push({ i: i, s: 'x' + i }); \
        f()";
    assert_eq!(eval(source), "kept");
}

#[test]
fn object_method_home_object_elision_and_retention() {
    use super::compile_source;
    use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_op};
    use crate::value::ChunkId;

    let count_set_home = |source: &str| -> usize {
        let (chunks, _, _) = compile_source(source).expect("compile");
        let mut count = 0;
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
            let code = &chunks
                .get(ChunkId::new(raw))
                .expect("chunk")
                .as_resident()
                .expect("resident")
                .code;
            let mut pc = 0;
            while let Some(&word) = code.get(pc) {
                pc += crate::compiler::instruction_words(word);
                if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::SetHomeObject as u8 {
                    count += 1;
                }
            }
        }
        count
    };

    for (source, expected) in [
        ("({ a() { return 1; }, b() { return 2; } })", 0),
        (
            "({ a() { function inner() { return eval('1'); } return inner(); } })",
            0,
        ),
        ("({ a() { return super.x; } })", 1),
        ("({ a(v = super.x) { return v; } })", 1),
        ("({ a() { return () => () => super.x; } })", 1),
        ("({ a() { return eval('super.x'); } })", 1),
        ("({ a() { return () => eval('super.x'); } })", 1),
    ] {
        assert_eq!(count_set_home(source), expected, "{source}");
    }

    let runtime = r#"
        var p = { x: "from_proto" };
        var obj = {
            __proto__: p,
            a() { return 1; },
            b() { return super.x; },
            c(v = super.x) { return v; },
            d() { return (() => () => super.x)()(); },
            e() { return eval("super.x"); },
            f() { return (() => eval("super.x"))(); },
            g() {
                function inner() { return eval("super.x"); }
                try { return inner(); } catch (err) { return err.name; }
            }
        };
        [obj.a(), obj.b(), obj.c(), obj.d(), obj.e(), obj.f(), obj.g()].join("|")
    "#;
    assert_eq!(
        eval(runtime),
        "1|from_proto|from_proto|from_proto|from_proto|from_proto|SyntaxError"
    );
}

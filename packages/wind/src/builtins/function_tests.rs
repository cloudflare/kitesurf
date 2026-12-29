// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::compiler::bytecode::ChunkFlags;
use crate::error::ErrorKind;
use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn expect_syntax_error(source: &str) {
    match eval_fresh(source) {
        Err(error) => assert_eq!(error.kind, ErrorKind::SyntaxError, "{source}"),
        Ok(value) => panic!("expected SyntaxError for {source}, got {value}"),
    }
}

#[test]
fn function_constructor_creates_callable_closures() {
    assert_eq!(eval("new Function('a', 'b', 'return a + b')(3, 4)"), "7");
    assert_eq!(eval("Function('a,b', 'return a+b')(3, 4)"), "7");
    assert_eq!(eval("Function('return 42')()"), "42");
    assert_eq!(eval("Function('a', 'return a')(5)"), "5");
    assert_eq!(eval("Function('return arguments.length')(1, 2, 3)"), "3");
    assert_eq!(eval("new Function()() === undefined"), "true");
    assert_eq!(eval("Function('return this')() === globalThis"), "true");
    assert_eq!(
        eval(r#"Function('"use strict"; return this')() === undefined"#),
        "true"
    );
}

#[test]
fn function_constructor_keeps_lone_surrogates_in_its_source() {
    assert_eq!(
        eval(r#"var s = new Function("return '\uD800'")(); [s.length, s.charCodeAt(0)].join('|')"#),
        "1|55296"
    );
    assert_eq!(
        eval(
            r#"var s = new Function("return '😀'")(); [s.length, s.charCodeAt(0), s.charCodeAt(1)].join('|')"#
        ),
        "2|55357|56832"
    );
    assert_eq!(
        eval(r#"new Function("return '\\uD800'")().charCodeAt(0)"#),
        "55296"
    );
}

#[test]
fn function_constructor_rejects_invalid_sources() {
    expect_syntax_error("Function('a)', '')");
    expect_syntax_error("Function('return 1 } {')");
    expect_syntax_error("Function('a', 'return 1 } {')");
    expect_syntax_error("Function(') {}; 1; (function (')");
    assert_eq!(
        eval(
            "var caught = false; try { new Function('a)', ''); } catch (e) { caught = e instanceof SyntaxError; } caught"
        ),
        "true"
    );
    assert_eq!(eval("Function('a', 'return a')(5)"), "5");
}

#[test]
fn function_length_counts_parameters_before_the_first_default_or_rest() {
    assert_eq!(eval("function f(a,b,c) {} f.length"), "3");
    assert_eq!(
        eval(
            "function f({x = 1}, y, z = 3, t) { return t; }
             const desc = Object.getOwnPropertyDescriptor(f, 'length');
             [f.length, desc.value, desc.writable, desc.enumerable, desc.configurable,
              f({}, 1, 2, 4), f.bind(null, {}).length, ((x, ...xs) => xs).length,
              Function('a,b = 1,c', '').length, ({ m(a = 1) {} }).m.length].join(',')"
        ),
        "2,2,false,false,true,4,1,1,1,0"
    );
}

#[test]
#[rustfmt::skip]
fn lazy_function_metadata_is_never_observably_missing() {
    let mut failures = Vec::new();
    for (source, expected) in [
        ("Reflect.ownKeys(function f(a) {}).join()", "length,name,prototype"),
        ("var f = a => a; Reflect.ownKeys(f).join()", "length,name"),
        ("var f = a => a; f.x = 1; Object.getOwnPropertyNames(f).join()", "length,name,x"),
        ("var f; f = (a, b = 1) => a; [f.name, f.length, (() => 0).name === ''].join()", "f,1,true"),
        ("function f(a) {} Object.setPrototypeOf(f, null); ['length' in f, 'name' in f].join()", "true,true"),
        ("function f(a) {} f.length = 9; f.name = 'g'; [f.length, f.name].join()", "1,f"),
        ("'use strict'; function f(a) {} var r = 'none'; try { f.length = 9; } catch (e) { r = e.name; } r", "TypeError"),
        ("function f(a) {} delete f.length; delete f.name; [Object.hasOwn(f, 'length'), Object.hasOwn(f, 'name'), f.name].join('|')", "false|false|"),
        ("function f(a) {} Object.freeze(f); [f.length, f.name, Object.isFrozen(f)].join()", "1,f,true"),
        ("class C { constructor(a, b = 1) {} static m(a, b) {} #p(a) {} static q() { return new C().#p.length; } } [C.length, C.m.length, C.q()].join()", "1,2,1"),
        ("class C { static name() {} } typeof C.name", "function"),
        ("function g(f) { return f.length; } var a = (x) => x, b = (x, y) => x; delete a.name; delete a.length; [g(a), g(a), g(b), g(a)].join()", "0,0,2,0"),
        ("function* g(a, b, ...c) {} async function h(a, b = 1) {} [g.length, h.length, g.name, h.name].join()", "2,1,g,h"),
    ] {
        let actual = eval_fresh(source).map_err(|error| error.to_string());
        if actual.as_deref() != Ok(expected) {
            failures.push(format!("{source}: {actual:?}, expected {expected}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn function_length_respects_deletion_and_redefinition() {
    let source = "
        function f(a, b, ...args) {}
        const before = Reflect.get(f, 'length');
        delete f.length;
        const missing = Reflect.getOwnPropertyDescriptor(f, 'length') === undefined;
        const inherited = f.length;
        const own = Object.hasOwn(f, 'length');
        const bound = f.bind(null).length;
        Object.defineProperty(f, 'length', {value: 7});
        [before, missing, inherited, own, bound, f.length].join(',')";
    assert_eq!(eval(source), "2,true,0,false,0,7");
}

#[test]
fn bind_shortcut_late_meta_ic_and_bailouts() {
    assert_eq!(
        eval(
            r#"(() => {
                function target(a, b, c) {
                    return [this === globalThis ? 'g' : String(this), a, b, c,
                        arguments.length].map(String).join();
                }
                const strict = function (a, b, c) {
                    'use strict';
                    return [String(this), a, b, c, arguments.length].map(String).join();
                };
                const b0 = strict.bind();
                const bNull = strict.bind(null, 1);
                const bObj = strict.bind({ toString() { return 'obj' } }, 1, 2);
                const bPrim = strict.bind('s', 1, 2, 3);
                const bSloppyNull = target.bind(null, 10);
                const bSloppyUndef = target.bind(undefined, 10, 20);

                function lateA(a, b) { return a + b }
                const bLate1 = lateA.bind(null, 1);
                Object.defineProperty(lateA, 'length', { value: 99 });
                Object.defineProperty(lateA, 'name', { value: 'changed' });

                function lateB(a, b, c) {}
                const bLate2 = lateB.bind(null, 1, 2);
                const lenBefore = bLate2.length;
                delete lateB.length;
                delete lateB.name;

                function readLen(x) { return x.length }
                function plain3(a, b, c) {}
                let sum = 0;
                for (let i = 0; i < 6; i++) sum += readLen(plain3.bind(null, i));
                const mat = plain3.bind(null, 1);
                Object.defineProperty(mat, 'length', { value: 7 });
                const mixed = [
                    readLen(plain3.bind(null, 1)),
                    readLen(plain3),
                    readLen(mat),
                    readLen(new Int32Array(5)),
                    readLen([1, 2, 3, 4]),
                    readLen({ length: 11 }),
                    String(readLen({})),
                ].join(',');

                const customProto = Object.create(Function.prototype);
                function withProto(a) {}
                Object.setPrototypeOf(withProto, customProto);
                const bProto = withProto.bind(null);

                function withOwn(a) {}
                withOwn.extra = 1;
                const bOwn = withOwn.bind(null, 1);

                function prevented(a, b) {}
                Object.preventExtensions(prevented);
                const bPrev = prevented.bind(null, 1);

                const bChained = strict.bind('x', 1).bind('y', 2);
                const bGen = (function* g(a, b) { yield a + b }).bind(null, 3);
                const bAsync = (async function af(a, b) { return a + b }).bind(null, 4);
                const bArrow = ((a, b) => a + b).bind(null, 5);
                const bDyn = new Function('a', 'b', 'return a + b').bind(null, 6);
                class Base { constructor(a, b) { this.s = a + b } }
                class Sub extends Base {}
                const BBase = Base.bind(null, 7);
                const BSub = Sub.bind(null, 8);
                const inst = new BBase(2);
                const bProxy = new Proxy(strict, {}).bind('p', 1);
                const bNative = Math.max.bind(null, 10);

                let nonCallErr = 'none';
                try { Function.prototype.bind.call(1) } catch (e) { nonCallErr = e.name }
                const origBind = Function.prototype.bind;
                Function.prototype.bind = () => 'replaced';
                const replaced = strict.bind(null);
                Function.prototype.bind = origBind;

                return [
                    b0(9),
                    bNull(2),
                    bObj(3),
                    bPrim(4),
                    bSloppyNull(20),
                    bSloppyUndef(30),
                    bLate1.length + ':' + bLate1.name,
                    lenBefore + ':' + bLate2.length + ':' + bLate2.name,
                    sum,
                    mixed,
                    Object.getPrototypeOf(bProto) === customProto,
                    bOwn.length + ':' + bOwn.name,
                    bPrev.length + ':' + bPrev.name + ':' + Object.isExtensible(bPrev),
                    bChained.length + ':' + bChained.name + ':' + bChained(3),
                    bGen.length + ':' + bGen.name + ':' + bGen(4).next().value,
                    bAsync.length + ':' + bAsync.name,
                    bArrow.length + ':' + bArrow.name + ':' + bArrow(2),
                    bDyn.length + ':' + bDyn.name + ':' + bDyn(3),
                    inst.s + ':' + (inst instanceof Base) + ':' + (inst instanceof BBase),
                    Object.getPrototypeOf(BSub) === Base,
                    bProxy(2),
                    bNative(3, 15),
                    nonCallErr,
                    replaced,
                ].join('|');
            })()"#
        ),
        "undefined,9,undefined,undefined,1|null,1,2,undefined,2|obj,1,2,3,3\
        |s,1,2,3,4|g,10,20,undefined,2|g,10,20,30,3|1:bound lateA\
        |1:1:bound lateB|12|2,3,7,5,4,11,undefined|true|0:bound withOwn\
        |1:bound prevented:true|1:bound bound strict:x,1,2,3,3|1:bound g:7\
        |1:bound af|1:bound :7|1:bound anonymous:9|9:true:true|true\
        |p,1,2,undefined,2|15|TypeError|replaced"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("function f(a, b) { return a + b }")
        .expect("setup");
    let before_call = crate::counters::total(crate::counters::Event::BuiltinCall);
    let before_miss = crate::counters::total(crate::counters::Event::ReadMiss);
    assert_eq!(
        engine
            .eval_script("let s = 0; for (let i = 0; i < 40; i++) s += f.bind(null, i).length; s")
            .expect("bind loop"),
        "40"
    );
    assert_eq!(
        crate::counters::total(crate::counters::Event::BuiltinCall) - before_call,
        0
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::counters::total(crate::counters::Event::ReadMiss) - before_miss <= 2);
    }

    let mut lazy = crate::Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        lazy.eval_script(
            "function add(a, b) { return a + b } const f = add.bind(null, 4); \
             [f.length, f.name, f(5)].join()"
        )
        .expect("lazy bind"),
        "1,bound add,9"
    );

    let mut evicted = crate::Engine::new().expect("evicted");
    evicted
        .eval_script("function add(a, b) { return a + b }")
        .expect("setup");
    evicted.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        evicted
            .eval_script("const b = add.bind(null, 3); [b.length, b.name, b(4)].join()")
            .expect("evicted bind"),
        "1,bound add,7"
    );
}

#[test]
fn function_constructor_sets_length_and_name() {
    assert_eq!(
        eval("var f = new Function('a', 'b', 'return a'); [f.length, f.name].join(',')"),
        "2,anonymous"
    );
    assert_eq!(
        eval("var f = Function(); Object.getOwnPropertyDescriptor(f, 'length').configurable"),
        "true"
    );
}

#[test]
fn function_prototype_is_callable_with_restricted_accessors() {
    assert_eq!(eval("Function.prototype()"), "undefined");
    assert_eq!(
        eval("Object.prototype.toString.call(Function.prototype)"),
        "[object Function]"
    );
    assert_eq!(eval("var f = function () {}; f.caller"), "null");
    assert_eq!(
        eval(
            "var r = 'none'; try { (function () { 'use strict'; return Function.prototype.caller; })(); } catch (e) { r = e.name; } r"
        ),
        "TypeError"
    );
    assert_eq!(
        eval(
            "var d = Object.getOwnPropertyDescriptor(Function.prototype, 'caller'); d.get === d.set && !d.enumerable && d.configurable"
        ),
        "true"
    );
}

#[test]
fn sloppy_function_caller_and_arguments_match_v8() {
    assert_eq!(
        eval("function g(){ return g.caller } function h(){ return g() } h() === h"),
        "true"
    );
    assert_eq!(
        eval("function g(){ return g.caller } g.caller === null"),
        "true"
    );
    assert_eq!(
        eval(
            "function g(){ return g.caller }
             (function s(){ 'use strict'; return g() })() === null"
        ),
        "true"
    );
    assert_eq!(
        eval(
            "function g(){ return g.caller }
             function h2(){ return eval('g()') }
             h2() === h2"
        ),
        "true"
    );
    assert_eq!(
        eval(
            "function a(x){ return [a.arguments.length, a.arguments[0], a.arguments[1], a.arguments.callee === a].join() } a(1,2,3)"
        ),
        "3,1,,true"
    );
    assert_eq!(eval("function a(){} a.arguments === null"), "true");
    assert_eq!(
        eval("function r(n){ return n ? r(n-1) : r.arguments[0] } r(2)"),
        "0"
    );
    let restricted = eval(
        "function t(f){ try { f.caller; return 'no' } catch(e) { return e.name } }
         function u(f){ try { f.arguments; return 'no' } catch(e) { return e.name } }
         var fs = [()=>{}, ({m(){}}).m, function*(){}, async function(){}, class{}, function(){'use strict'}];
         fs.map(t).concat(fs.map(u)).join()",
    );
    assert_eq!(
        restricted,
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
         TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
    );
    assert_eq!(
        eval(
            "function w(){} w.caller = 1; w.arguments = 2; [w.caller === null, w.arguments === null].join()"
        ),
        "true,true"
    );
}

#[test]
fn bind_sets_length_name_and_prototype() {
    assert_eq!(
        eval(
            "var f = Object.defineProperty(function (a, b) {}, 'name', { value: 'f' }); var b = f.bind(null, 1); [b.length, b.name].join(',')"
        ),
        "1,bound f"
    );
    assert_eq!(
        eval("function f() {}; Object.getPrototypeOf(f.bind(null)) === Object.getPrototypeOf(f)"),
        "true"
    );
}

#[test]
fn call_and_apply_coerce_sloppy_this() {
    assert_eq!(
        eval(
            "var s = 'soap'; var r = (function () { this.touched = true; return this; }).call(s); typeof s.touched + ',' + r.touched"
        ),
        "undefined,true"
    );
    assert_eq!(
        eval(
            "var r = (function () { this.__ks_apply_feat = 1; }).apply(null); this.__ks_apply_feat"
        ),
        "1"
    );
    assert_eq!(
        eval(
            "var global = this; function f() { return this === global; } (function () { 'use strict'; return f.bind()(); })()"
        ),
        "true"
    );
}

#[test]
fn bound_function_delegates_has_instance() {
    assert_eq!(
        eval("function C() {}; var c = new C(); C.bind(null)[Symbol.hasInstance](c)"),
        "true"
    );
    assert_eq!(
        eval(
            "function C() {}; Object.defineProperty(C, Symbol.hasInstance, { value: function() { return 7 } }); C.bind(null)[Symbol.hasInstance]({})"
        ),
        "true"
    );
    assert_eq!(
        eval(
            "function C() {}; Object.defineProperty(C, Symbol.hasInstance, { value: function() { return 0 } }); C.bind(null)[Symbol.hasInstance]({})"
        ),
        "false"
    );
}

#[test]
fn bound_function_constructs_target_and_forwards_new_target() {
    assert_eq!(
        eval(
            "function C(x) { this.x = x; } var B = C.bind(null, 4); var c = new B(); (c.x + ',' + (c instanceof C))"
        ),
        "4,true"
    );
    assert_eq!(
        eval("Object.prototype.toString.call(new (Date.bind(null))(1957, 4, 27))"),
        "[object Date]"
    );
    assert_eq!(
        eval(
            "var seen; function A() { seen = new.target; } var B = A.bind(); var C = B.bind(); new C(); seen === A"
        ),
        "true"
    );
}

#[test]
fn bound_chains_keep_argument_order_and_innermost_this() {
    assert_eq!(
        eval(
            "function f(...a) { return a.join('|'); } \
             let b = f.bind(null, 'inner'); b = b.bind(null, 'middle'); \
             b = b.bind(null, 'outer'); b('call')"
        ),
        "inner|middle|outer|call"
    );
    assert_eq!(
        eval(
            "function C(...a) { this.a = a.join('|'); } \
             let b = C.bind(null, 'inner'); b = b.bind(null, 'middle'); \
             b = b.bind(null, 'outer'); new b('call').a"
        ),
        "inner|middle|outer|call"
    );
    assert_eq!(
        eval(
            "function f() { 'use strict'; return typeof this + ':' + (this && this.tag); } \
             const inner = f.bind({ tag: 'inner' }); const middle = inner.bind(null); \
             const outer = middle.bind({ tag: 'outer' }); outer()"
        ),
        "object:inner"
    );
}

#[test]
fn bound_chains_forward_new_target_and_reflect_construct() {
    assert_eq!(
        eval(
            "function C() { this.t = new.target; } const B1 = C.bind(null); \
             const B2 = B1.bind(null); const B3 = B2.bind(null); const x = new B3(); \
             [x.t === C, x.t === B3, Object.getPrototypeOf(x) === C.prototype, \
              x instanceof C, x instanceof B3].join('|')"
        ),
        "true|false|true|true|true"
    );
    assert_eq!(
        eval(
            "function C() { this.t = new.target; } function Other() {} \
             const B1 = C.bind(null); const B2 = B1.bind(null); const B3 = B2.bind(null); \
             const x = Reflect.construct(B3, [], Other); \
             [x.t === Other, Object.getPrototypeOf(x) === Other.prototype, \
              x instanceof Other, x instanceof C].join('|')"
        ),
        "true|true|true|false"
    );
    assert_eq!(
        eval(
            "function C() { this.t = new.target; } \
             const B1 = C.bind(null); const B2 = B1.bind(null); const B3 = B2.bind(null); \
             const x = Reflect.construct(B3, []); \
             [x.t === C, Object.getPrototypeOf(x) === C.prototype].join('|')"
        ),
        "true|true"
    );
}

#[test]
fn bound_new_target_compares_the_called_chain_not_target_shape() {
    assert_eq!(
        eval(
            "function C() { this.t = new.target; } const f1 = C.bind(null), f2 = C.bind(null); \
             const x = Reflect.construct(f1, [], f2); [x.t === f2, x.t === C].join('|')"
        ),
        "true|false"
    );
    assert_eq!(
        eval(
            "function C() { this.t = new.target; } const f1 = C.bind(null); \
             const f2 = f1.bind(null); const f3 = f2.bind(null); \
             const un = C.bind(null); class K {} \
             const r = [f3, f2, f1, un, K].map(nt => Reflect.construct(f3, [], nt)); \
             [r[0].t === C, r[1].t === C, r[2].t === C, r[3].t === un, r[4].t === K].join('|')"
        ),
        "true|true|true|true|true"
    );
}

#[test]
#[cfg(not(feature = "gc_zeal"))]
fn bound_chain_of_100000_links_resolves_new_target() {
    let source = "function C() { this.t = new.target; } \
        let f = C, first; \
        for (let i = 0; i < 100000; i++) { f = f.bind(null); if (i === 0) first = f; } \
        const a = Reflect.construct(f, [], f); \
        const b = Reflect.construct(f, [], first); \
        [a.t === C, b.t === C].join('|')";
    assert_eq!(
        crate::eval_fresh(source).expect("bound chain should finish"),
        "true|true"
    );
}

#[test]
fn bound_chains_call_async_functions_and_construct_classes() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var out = 'waiting'; async function f(a) { return a + 1; } \
             var b = f.bind(null, 1).bind(null).bind(null); \
             b().then(v => { out = v; }); 0",
        )
        .expect("bound async setup");
    assert_eq!(engine.eval_script("out").expect("bound async result"), "2");
    assert_eq!(
        eval(
            "let f = async function () {}; const b = f.bind(null).bind(null).bind(null); \
             try { new b(); 'none' } catch (e) { e.name }"
        ),
        "TypeError"
    );
    assert_eq!(
        eval(
            "class C { constructor(a, b) { this.sum = a + b; } } \
             const B1 = C.bind(null, 2); const B2 = B1.bind(null); const B3 = B2.bind(null); \
             const x = new B3(3); \
             [x.sum, x instanceof C, x instanceof B3, \
              Object.getPrototypeOf(x) === C.prototype].join('|')"
        ),
        "5|true|true|true"
    );
}

#[test]
fn bound_chains_delegate_instanceof_and_guard_the_stack() {
    assert_eq!(
        eval(
            "function C() {} const B1 = C.bind(null); const B2 = B1.bind(null); \
             const B3 = B2.bind(null); const x = new C(); const y = {}; \
             [x instanceof C, x instanceof B1, x instanceof B2, x instanceof B3, \
              y instanceof B3].join('|')"
        ),
        "true|true|true|true|false"
    );
    #[cfg(not(feature = "gc_zeal"))]
    assert_eq!(
        crate::eval_fresh(
            "function C() {} let f = C; \
             for (let i = 0; i < 100000; i++) f = f.bind(null); \
             const x = new C(); \
             try { String(x instanceof f) } catch (e) { e.name + ':' + e.message }"
        )
        .expect("instanceof chain should finish"),
        "true"
    );
}

#[test]
#[cfg(not(feature = "gc_zeal"))]
fn bound_chains_of_100000_levels_call_and_construct() {
    let source = "let f = function () { return 1; }; \
        for (let i = 0; i < 100000; i++) f = f.bind(null); \
        const out = []; \
        try { out.push('call:' + String(f())); } catch (e) { \
          out.push('call:' + e.name + ':' + e.message); } \
        try { out.push('new:' + typeof new f()); } catch (e) { \
          out.push('new:' + e.name + ':' + e.message); } \
        out.push('array:' + Array.from.call(f, [1]).length); \
        out.join('|')";
    let result = crate::eval_fresh(source).expect("chain check should finish");
    assert_eq!(result, "call:1|new:object|array:1");
}

#[test]
fn throw_type_error_is_frozen_builtin() {
    let rows: &[(&str, &str)] = &[
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return Object.isFrozen(T)})()",
            "true",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return Object.isExtensible(T)})()",
            "false",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var l=Object.getOwnPropertyDescriptor(T,'length');return [l.value,l.writable,l.enumerable,l.configurable].join('|')})()",
            "0|false|false|false",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var n=Object.getOwnPropertyDescriptor(T,'name');return [String(n.value),n.writable,n.enumerable,n.configurable].join('|')})()",
            "|false|false|false",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var p=Object.getOwnPropertyNames(T);return p.indexOf('length')+','+p.indexOf('name')})()",
            "0,1",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var d1=Object.getOwnPropertyDescriptor(Function.prototype,'caller'),d2=Object.getOwnPropertyDescriptor(Function.prototype,'arguments');return [T===d1.get,T===d1.set,T===d2.get,T===d2.set].join('|')})()",
            "true|true|true|true",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var r=[];try{T()}catch(e){r.push(e instanceof TypeError)}return r.join('|')})()",
            "true",
        ),
        (
            "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return [String(T.name),T.length,String(T.prototype),typeof T,Object.getPrototypeOf(T)===Function.prototype].join('|')})()",
            "|0|undefined|function|true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn repeated_bind_reuses_trampoline_and_chunk() {
    let mut one = crate::Engine::new().expect("engine");
    one.eval_script("function f(x) { return x } var b = f.bind({t: 1}, 2);")
        .expect("bind");
    let mut many = crate::Engine::new().expect("engine");
    many.eval_script("function f(x) { return x } for (var i = 0; i < 1000; i++) f.bind(null, i);")
        .expect("many binds");
    assert_eq!(many.realm().vm.chunks.len(), one.realm().vm.chunks.len());
    assert_eq!(many.realm().vm.natives.len(), one.realm().vm.natives.len());
    assert_eq!(
        many.realm().vm.native_objects.len(),
        one.realm().vm.native_objects.len()
    );
    assert_eq!(
        eval("function f(a,b){return [this.t,a,b].join(',')} var bf=f.bind({t:1},2); bf(3)"),
        "1,2,3"
    );
    assert_eq!(
        eval("function f(a){} var bf=f.bind(null,1); [bf.length,bf.name].join(',')"),
        "0,bound f"
    );
}

#[test]
fn function_constructor_checks_parameters_and_body_separately() {
    expect_syntax_error("Function('/*', '*/){')");
    expect_syntax_error("Function('){', '}')");
    expect_syntax_error("Function('a){ return 1 }, function(', 'x')");
    expect_syntax_error("Function('...a', '\"use strict\"')");
    expect_syntax_error("Function('super()')");
    assert_eq!(eval("Function('a //', 'return a')(4)"), "4");
    assert_eq!(eval("Function('a = (1)', 'return a')()"), "1");
}

#[test]
fn functions_made_from_text_have_no_binding_for_their_name() {
    assert_eq!(eval("Function('return typeof anonymous')()"), "undefined");
    assert_eq!(eval("typeof Function('return this').call(5)"), "object");
    assert_eq!(
        eval("typeof Function('\"use strict\"; return this').call(5)"),
        "number"
    );
}

#[test]
fn generator_constructors_inherit_from_function() {
    assert_eq!(
        eval(
            "[function* () {}, async function* () {}]
                 .map((f) => Object.getPrototypeOf(f.constructor) === Function).join()"
        ),
        "true,true"
    );
}

#[test]
fn a_new_target_revoked_while_its_prototype_is_read_throws() {
    for constructor in ["Array", "Map", "Function", "function () {}", "Object"] {
        let source = format!(
            "const {{ proxy, revoke }} = Proxy.revocable(function () {{}}, {{
                 get(target, key) {{ if (key === 'prototype') revoke(); }} }});
             try {{ Reflect.construct({constructor}, [], proxy); 'none' }} catch (e) {{ e.name }}"
        );
        assert_eq!(eval(&source), "TypeError", "{constructor}");
    }
}

#[test]
fn bound_functions_describe_their_target() {
    for (source, expected) in [
        (
            "function f(a, b) {} const b = f.bind(null, 1); \
             [b.name, b.length, Object.getOwnPropertyNames(b), f.name, f.length, \
             f.prototype.constructor === f].join()",
            "bound f,1,length,name,f,2,true",
        ),
        (
            "const d = Object.getOwnPropertyDescriptors((function f() {}).bind()); \
             JSON.stringify([d.length, d.name])",
            "[{\"value\":0,\"writable\":false,\"enumerable\":false,\"configurable\":true},\
              {\"value\":\"bound \
              f\",\"writable\":false,\"enumerable\":false,\"configurable\":true}]",
        ),
        (
            "(() => {}).bind().name + '|' + ((a, b) => {}).bind(1, 2, 3, 4).length",
            "bound |0",
        ),
        (
            "(function f(a, b, c) {}).bind(0, 1).bind(0, 1).name",
            "bound bound f",
        ),
        (
            "({ '\u{e9}\u{4f60}'() {} })['\u{e9}\u{4f60}'].bind().name",
            "bound \u{e9}\u{4f60}",
        ),
        (
            "Math.max.bind(null, 1).name + Math.max.bind(null, 1).length",
            "bound max1",
        ),
        (
            "const p = new Proxy(function p(a) {}, {}); p.bind(null).name + p.bind(null).length",
            "bound p1",
        ),
        (
            "class C { static name() {} static length = 2.7 } const b = C.bind(); [b.name, \
                 b.length].join()",
            "bound ,2",
        ),
        (
            "function f(a) {} delete f.name; delete f.length; [f.bind().name, \
                 f.bind().length].join()",
            "bound ,0",
        ),
        (
            "function f(a) {} f.extra = 1; const reads = []; \
             Object.defineProperty(f, 'name', { get() { reads.push('name'); return 'got' } }); \
             [f.bind().name, f.bind().length, reads.length].join()",
            "bound got,1,2",
        ),
        (
            "[Infinity, -Infinity, NaN, '3', -2].map((value) => Object.defineProperty( \
                 function () {}, 'length', { value }).bind(null, 1).length).join()",
            "Infinity,0,0,0,0",
        ),
        (
            "class A {} class B extends A {} const alone = Object.setPrototypeOf(function () {}, \
                 null); \
             [B.bind(), Function.prototype.bind.call(alone)] \
                 .map((bound) => [A, null].indexOf(Object.getPrototypeOf(bound))).join()",
            "0,1",
        ),
        (
            "const one = (function () { return arguments.length }).bind(), two = \
                 Math.max.bind(null); \
             one.extra = 1; [one(), one(1, 2), two(3, 9), two(), 'extra' in two].join()",
            "0,2,9,-Infinity,false",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn binding_a_new_function_creates_only_the_bound_one() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var make = () => function f(a) { return a }; make().bind(null)(1); 0")
        .expect("setup");
    let mut objects = |source: &str| {
        let before = engine.realm_mut().vm.heap.alloc_count();
        engine.eval_script(source).expect("script");
        engine.realm_mut().vm.heap.alloc_count() - before
    };
    let base = objects("make(); 0");
    assert_eq!(objects("make().bind(null); 0") - base, 1);
    assert_eq!(objects("make().bind(null, 1); 0") - base, 1);
}

#[test]
fn function_constructor_rejects_param_and_body_boundary_tricks() {
    for source in [
        r#"new Function("a = /*", "*/ 1")"#,
        r#"new Function("a = /*", "*/ 1) { return a;")"#,
        r#"new Function("/*", "*/ ) {")"#,
        r#"new Function("a) { /*", "*/")"#,
        r#"new Function("a) /*", "*/ { return a;")"#,
        r#"new Function("a) {", "}")"#,
        r#"new Function("a) {", "return 1; } function f(")"#,
        r#"new Function("a = 1) { return 1; }) //", "")"#,
        r#"new Function("a) //", "")"#,
        r#"new Function("a = `", "`) { return a;")"#,
        r#"new Function("a = '\\", "') { return a;")"#,
        r#"new Function("a = function(", "}) { return a;")"#,
        r#"new Function("a", "return 1 }) (function () {")"#,
        r#"new Function("a", "return 1 }), (function () {")"#,
        r#"new Function("a", "return 1 } //")"#,
        r#"new Function("a", "return 1 } /*")"#,
        r#"new Function("a = 1", "'use strict';")"#,
        r#"new Function("a, a", "'use strict';")"#,
        r#"new Function("a", "let a;")"#,
        r#"new Function("({ a = 1 })")"#,
        r#"new Function("return super.x")"#,
    ] {
        expect_syntax_error(source);
    }
}

#[test]
fn function_constructor_accepts_comments_defaults_and_utf8_params() {
    assert_eq!(eval(r#"new Function("a // c", "return a // c")(7)"#), "7");
    assert_eq!(eval(r#"new Function("a = 1 /*", "*/", "return a")()"#), "1");
    assert_eq!(
        eval(r#"new Function("a = () => { return 1; }", "return a()")()"#),
        "1"
    );
    assert_eq!(eval(r#"new Function("é = 2", "return é")()"#), "2");
    assert_eq!(eval(r#"new Function("a,", "return a")(3)"#), "3");
    assert_eq!(
        eval(r#"new Function("return typeof anonymous")()"#),
        "undefined"
    );
    assert_eq!(
        eval(
            r#"var log = []; try { new Function({ toString() { log.push('p'); return 'a)'; } }, { toString() { log.push('b'); throw new TypeError('stop'); } }); } catch (e) { log.push(e.name); } log.join()"#
        ),
        "p,b,TypeError"
    );
}

#[test]
fn function_constructor_to_string_without_duplicate_source() {
    assert_eq!(
        eval("new Function().toString()"),
        "function anonymous(\n) {\n\n}"
    );
    assert_eq!(
        eval(r#"var f = new Function("a", "return a"); delete f.name; f.toString()"#),
        "function anonymous(a\n) {\nreturn a\n}"
    );
    assert_eq!(
        eval(r#"new Function("return function () { return 1 }")().toString()"#),
        "function () { return 1 }"
    );
    assert_eq!(
        eval(
            r#"var p = new Function("return 1"); function c() { return 2 } Object.setPrototypeOf(c, p); c.toString()"#
        ),
        "function c() { return 2 }"
    );
    assert_eq!(
        eval(r#"new Proxy(new Function("return 1"), {}).toString()"#),
        "function () { [native code] }"
    );
    let pad = "/* pad */ ".repeat(600);
    let body = format!("{pad} return 41");
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(512);
    let script = format!("var f = new Function('a', {body:?}); 0");
    engine.eval_script(&script).expect("new Function");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created > 0, "created {created}");
    assert_eq!(compiled, 0, "compiled before the first call");
    let expected = format!("function anonymous(a\n) {{\n{body}\n}}");
    assert_eq!(
        engine.eval_script("f.toString()").expect("toString"),
        expected
    );
    assert_eq!(engine.eval_script("f(1)").expect("call"), "41");
    let (_, compiled_after, _) = engine.realm().vm.lazy_run_stats();
    assert!(compiled_after > 0, "compiled after the first call");
    assert_eq!(
        engine.eval_script("f.toString()").expect("toString"),
        expected
    );
}

#[test]
fn function_constructor_direct_closure_semantics() {
    assert_eq!(
        eval(
            r#"class F extends Function {} var f = new F("a", "return a + 1"); [f instanceof F, f instanceof Function, Object.getPrototypeOf(f) === F.prototype, f(4), f.name, f.length].join()"#
        ),
        "true,true,true,5,anonymous,1"
    );
    assert_eq!(
        eval(
            r#"function G() {} var f = Reflect.construct(Function, ["a", "return a + 2"], G); [Object.getPrototypeOf(f) === G.prototype, f(3), f.name, f.length].join()"#
        ),
        "true,5,anonymous,1"
    );
    assert_eq!(eval(r#"new Function("a", "return eval('a + 1')")(4)"#), "5");
    assert_eq!(
        eval(r#"new Function("a", "eval('var v = a + 2'); return v")(3)"#),
        "5"
    );
    assert_eq!(
        eval(r#"new Function("return arguments.length + arguments[1]")(10, 20)"#),
        "22"
    );
    assert_eq!(
        eval(r#"Reflect.ownKeys(new Function("a", "return a")).join()"#),
        "length,name,prototype"
    );
    assert_eq!(
        eval(
            r#"var F = new Function("a", "this.a = a"); var o = new F(7); [o.a, o instanceof F].join()"#
        ),
        "7,true"
    );
    assert_eq!(
        eval(
            r#"var b = new Function("a", "b", "return a + b").bind(null, 1); [b.length, b.name, b(2)].join()"#
        ),
        "1,bound anonymous,3"
    );
    assert_eq!(
        eval(
            r#"try { new Function("throw new Error('x')")(); } catch (e) { e.stack.includes("at <anonymous>:") && !e.stack.includes("at anonymous") }"#
        ),
        "true"
    );
}

#[test]
fn function_ctor_single_buffer_handles_params_coercion_surrogates_and_syntax_errors() {
    let source = r#"
      var out = [];
      out.push(new Function("a", "b", "return a + b")(2, 3));
      out.push(new Function("a, b", "c", "return a + b + c")(1, 2, 3));
      out.push(new Function("return 7")());
      out.push(String(new Function()()));
      out.push(new Function({ toString() { return "x"; } }, { toString() { return "return x * 2"; } })(4));
      out.push(new Function("return \"" + String.fromCharCode(0xD800) + "\".charCodeAt(0)")());
      try { new Function("a) { return 1; } (", "return 2"); out.push("no"); }
      catch (e) { out.push(e.name); }
      out.join("|")
    "#;
    assert_eq!(eval(source), "5|6|7|undefined|8|55296|SyntaxError");
}

#[test]
fn bound_chunk_is_verified_and_runs_under_new() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = "function Pair(a, b) { this.x = a; this.y = b; }\
        var B = Pair.bind(null, 10);\
        var p = new B(5);\
        p.x + ',' + p.y";
    assert_eq!(engine.eval_script(source).expect("bound function"), "10,5");
    let mut found = 0;
    for index in 1..=engine.realm().vm.chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        let Some(chunk) = engine.realm().vm.chunks.get(id) else {
            continue;
        };
        let Some(body) = chunk.as_resident() else {
            continue;
        };
        if body.flags.has(ChunkFlags::BOUND) {
            assert!(crate::compiler::verify_chunk(body).is_ok());
            found += 1;
        }
    }
    assert!(found > 0, "expected a verified bound chunk");
}

#[test]
fn inline_bound_closures_call_construct_chain_mutate_and_gc() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        function add(a, b) {
            return this.v + (a.w ?? a) + (b ?? 0);
        }
        function Ctor(a, b) {
            this.a = a;
            this.b = b;
        }
        class Sub extends Ctor {}
        var b0 = add.bind({ v: 10 });
        var b1 = add.bind({ v: 20 }, { w: 5 });
        b0.extra = 77;
        b1.extra = 88;
        b1.other = 99;
        var c0 = add.bind({ v: 1 }).bind({ v: 9 }, 2);
        var c1 = add.bind({ v: 1 }, 10).bind({ v: 9 }, 20);
        var B0 = Ctor.bind(null);
        var B1 = Ctor.bind(null, 4);
        var indirect = Function.prototype.bind.call(add, { v: 3 }, 6);
        var deadSum = 0;
        for (var i = 0; i < 400; i++) {
            deadSum += add.bind({ v: i }, { w: i }).length;
        }
        "ok"
    "#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "ok");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let check = r#"
        [
            b0(3, 4),
            b0.call({ v: 999 }, 3, 4),
            b0.apply({ v: 999 }, [3, 4]),
            Reflect.apply(b0, { v: 999 }, [3, 4]),
            b0.length,
            b0.name,
            b0.extra,
            b1(6),
            b1.call({ v: 999 }, 6),
            b1.apply({ v: 999 }, [6]),
            Reflect.apply(b1, { v: 999 }, [6]),
            b1.length,
            b1.name,
            b1.extra,
            b1.other,
            c0(3),
            c1(),
            new B0(7, 8).a + ":" + new B0(7, 8).b,
            new B1(9).a + ":" + new B1(9).b,
            Reflect.construct(B1, [11]).a + ":" + Reflect.construct(B1, [11]).b,
            Reflect.construct(B1, [12], Sub) instanceof Sub,
            indirect(5),
            deadSum,
        ].join("|")
    "#;
    assert_eq!(
        engine.eval_script(check).expect("check"),
        "17|17|17|17|2|bound add|77|31|31|31|31|1|bound add|88|99|6|31|7:8|4:9|4:11|true|14|400"
    );
}

#[test]
fn inline_bound_shortcut_roots_and_accounting() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        function add(a, b) { return this.x + a.y + b; }
        var b0 = add.bind({ x: 10 });
        var b1 = add.bind({ x: 20 }, { y: 5 });
        b1.extra = { z: 7 };
        var chained = b1.bind({ x: 99 }, 1);
        "ok"
    "#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "ok");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let check = r#"
        [b0({ y: 2 }, 3), b1(4), chained(), b1.extra.z].join("|")
    "#;
    assert_eq!(engine.eval_script(check).expect("check"), "15|29|26|7");
}

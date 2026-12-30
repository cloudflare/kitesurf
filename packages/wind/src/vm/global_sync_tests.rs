// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code reads a global from a copy of the property. Every way to change the property must reach
//! every way to read the global, also in functions that have read it before.

use alloc::format;
use alloc::string::ToString;

use crate::Engine;

/// Each reads the global `x` in another way, or tells why that is not possible.
const READERS: &str = "
    const attempt = (f) => { try { return String(f()) } catch (e) { return e.name } };
    const readers = [() => x, () => globalThis.x, () => typeof x === 'undefined' ? 'ReferenceError' : x,
        () => (0, eval)('x'), () => eval('x'), new Function('return x'), () => globalThis['x' + ''],
        () => [x][0], () => `${x}`, () => { const { x: y } = globalThis; return y }, () => Reflect.get(globalThis, 'x')];
    const plain = new Set([1, 6, 9, 10]);
    const read = () => { const seen = new Set(readers.map((f, at) => { const got = attempt(f);
        return plain.has(at) && got === 'undefined' && !('x' in globalThis) ? 'ReferenceError' : got }));
        return [...seen].join(' or ') };
    const warm = () => { for (let i = 0; i < 3; i++) read() };";

/// Changes `x` from 1 in every way there is. After each one the readers have to agree.
const WRITERS: [(&str, &str); 26] = [
    ("x = 2", "2"),
    ("globalThis.x = 2", "2"),
    ("globalThis['x' + ''] = 2", "2"),
    ("x++; ++globalThis.x", "3"),
    ("Object.assign(globalThis, { x: 2 })", "2"),
    ("Object.assign(globalThis, { get x() { return 2 } })", "2"),
    ("Reflect.set(globalThis, 'x', 2)", "2"),
    ("Reflect.set({}, 'x', 2, globalThis)", "2"),
    ("new Proxy(globalThis, {}).x = 2", "2"),
    ("new Proxy(globalThis, { set: Reflect.set }).x = 2", "2"),
    ("Object.defineProperty(globalThis, 'x', { value: 2 })", "2"),
    (
        "Object.defineProperties(globalThis, { x: { value: 2 } })",
        "2",
    ),
    ("Reflect.defineProperty(globalThis, 'x', { value: 2 })", "2"),
    (
        "Object.defineProperty(globalThis, 'x', { get: () => 2 })",
        "2",
    ),
    ("globalThis.__defineGetter__('x', () => 2)", "2"),
    ("with (globalThis) { x = 2 }", "2"),
    ("({ x: globalThis.x } = { x: 2 })", "2"),
    ("for (globalThis.x of [5, 2]);", "2"),
    (
        "({ __proto__: {}, set() { super.x = 2 } }).set.call(globalThis)",
        "2",
    ),
    (
        "class A extends (function () { return globalThis }) { x = 2 } new A",
        "2",
    ),
    ("(0, eval)('var x = 2')", "2"),
    ("delete globalThis.x", "ReferenceError"),
    ("Reflect.deleteProperty(globalThis, 'x')", "ReferenceError"),
    ("delete new Proxy(globalThis, {}).x", "ReferenceError"),
    ("delete x", "ReferenceError"),
    (
        "Reflect.deleteProperty(globalThis, 'x'); Object.assign(globalThis, { x: 2 })",
        "2",
    ),
];

#[test]
fn every_change_of_a_property_reaches_every_reader() {
    for (writer, expected) in WRITERS {
        let mut engine = Engine::new().expect("engine");
        let setup = format!("globalThis.x = 1; {READERS} warm(); read()");
        assert_eq!(engine.eval_script(&setup).expect("setup"), "1");
        let source = format!("{writer}; read()");
        let once = engine
            .eval_script(&source)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(once, expected, "{writer}");
        let again = engine.eval_script("warm(); read()").expect("again");
        assert_eq!(again, expected, "{writer}, later");
    }
}

#[test]
fn a_refused_change_leaves_every_reader_alone() {
    for change in [
        "Reflect.set(globalThis, 'x', 2)",
        "try { Object.assign(globalThis, { x: 2 }) } catch {}",
        "Reflect.deleteProperty(globalThis, 'x')",
        "try { Object.defineProperty(globalThis, 'x', { value: 2 }) } catch {}",
    ] {
        let mut engine = Engine::new().expect("engine");
        let setup = format!(
            "Object.defineProperty(globalThis, 'x', {{ value: 1 }}); {READERS} warm(); read()"
        );
        assert_eq!(engine.eval_script(&setup).expect("setup"), "1");
        let after = engine.eval_script(&format!("{change}; read()"));
        assert_eq!(after.expect("change"), "1", "{change}");
    }
}

/// A `let` hides the property of the same name. Built-ins that write the property must not reach
/// the variable.
#[test]
fn a_lexical_global_does_not_follow_the_property() {
    let mut engine = Engine::new().expect("engine");
    let mut run = |source: &str| engine.eval_script(source).expect("script");
    run("let y = 1; const get = () => y; get(); get()");
    let source = "Object.assign(globalThis, { y: 2 }); Reflect.set(globalThis, 'y', 3);
        const before = [y, get(), globalThis.y].join(); Reflect.deleteProperty(globalThis, 'y');
        [before, y, get(), globalThis.y].join()";
    assert_eq!(run(source), "1,1,3,1,1,");
}

#[test]
fn methods_of_arrays_can_work_on_the_global_object() {
    let source = "const get = () => [typeof length, globalThis.length].join(); get();
        const seen = []; Array.prototype.push.call(globalThis, 'a', 'b'); seen.push(length, get());
        Array.prototype.pop.call(globalThis); seen.push(length); delete globalThis.length; seen.push(get()); seen.join('|')";
    let result = crate::eval_fresh(source).expect("script");
    assert_eq!(result, "2|number,2|1|undefined,");
}

/// The results are those of V8.
#[test]
fn a_declaration_hides_a_property_of_the_global_object() {
    let mut engine = crate::Engine::new().expect("engine");
    for (script, expected) in [
        (
            "globalThis.X = globalThis.Z = 1; globalThis.F = function () {}; 0",
            "0",
        ),
        ("const X = 2; X", "2"),
        ("X + ',' + globalThis.X", "2,1"),
        (
            "try { X = 3 } catch (e) { e.message }",
            "Assignment to constant variable.",
        ),
        ("globalThis.X = 9; X", "2"),
        ("let F = 5; F + typeof globalThis.F", "5function"),
        ("F = 6; F + typeof globalThis.F", "6function"),
        (
            "delete globalThis.X; X + ',' + ('X' in globalThis)",
            "2,false",
        ),
        ("(0, eval)('var V; function G() {}'); 0", "0"),
        ("const G = 1; let V = 2; G + V", "3"),
    ] {
        let result = engine
            .eval_script(script)
            .unwrap_or_else(|e| panic!("{script}: {e}"));
        assert_eq!(result, expected, "{script}");
    }
    let early = engine.eval_script("Z; let Z = 2").expect_err("early");
    assert_eq!(early.kind, crate::ErrorKind::ReferenceError);
}

#[test]
fn page_ks_bindings_behave_like_ordinary_variables() {
    let cases = [
        (
            "[typeof __ks_string_iter_proto, '__ks_string_iter_proto' in globalThis].join()",
            "undefined,false",
        ),
        (
            "let __ks_probe = 111; [__ks_probe, typeof __ks_probe, \
             '__ks_probe' in globalThis].join()",
            "111,number,false",
        ),
        (
            "const __ks_probe = 222; let err = ''; \
             try { __ks_probe = 1; } catch (e) { err = e.name; } [__ks_probe, err].join()",
            "222,TypeError",
        ),
        (
            "class __ks_probe {} [typeof __ks_probe, \
             new __ks_probe().constructor.name].join()",
            "function,__ks_probe",
        ),
        (
            "var __ks_probe = 5; [__ks_probe, globalThis.__ks_probe, \
             Object.keys(globalThis).includes('__ks_probe')].join()",
            "5,5,true",
        ),
        (
            "function __ks_probe() { return 7; } \
             [__ks_probe(), typeof globalThis.__ks_probe].join()",
            "7,function",
        ),
        (
            "__ks_probe = 8; [__ks_probe, globalThis.__ks_probe, \
             delete globalThis.__ks_probe, typeof __ks_probe].join()",
            "8,8,true,undefined",
        ),
        (
            "globalThis.__ks_probe = 9; [__ks_probe, globalThis.__ks_probe, \
             delete globalThis.__ks_probe, typeof __ks_probe].join()",
            "9,9,true,undefined",
        ),
        (
            "eval('var __ks_probe = 10;'); [__ks_probe, globalThis.__ks_probe, \
             delete __ks_probe, typeof __ks_probe].join()",
            "10,10,true,undefined",
        ),
        (
            "const r = (0, eval)('let __ks_probe = 11; __ks_probe'); \
             (0, eval)('var __ks_probe = 12;'); [r, __ks_probe, globalThis.__ks_probe].join()",
            "11,12,12",
        ),
    ];
    for (source, expected) in cases {
        let got = crate::eval_fresh(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(got, expected, "{source}");
    }
}

#[test]
fn page_ks_bindings_do_not_hijack_engine_lookups() {
    let cases = [
        (
            "let __ks_string_iter_proto = 42; \
             [typeof ''[Symbol.iterator]().next, __ks_string_iter_proto].join()",
            "function,42",
        ),
        (
            "let __ks_async_gen_proto = 42, __ks_generator_func_proto = 42; \
             async function* a() {} function* g() { yield 1; } \
             [typeof a().next, Object.prototype.toString.call(a()), \
              [...g()].join(), Object.prototype.toString.call(g)].join()",
            "function,[object AsyncGenerator],1,[object GeneratorFunction]",
        ),
        (
            "let __ks_iter_impl_map = 42; \
             [Iterator.from([1, 2]).map(x => x * 2).toArray().join(':'), \
              __ks_iter_impl_map].join()",
            "2:4,42",
        ),
        (
            "let __ks_proxy_revoke_factory = 42; \
             [typeof Proxy.revocable({}, {}).revoke, __ks_proxy_revoke_factory].join()",
            "function,42",
        ),
        (
            "globalThis['\\0ks_array_cold_impl'] = () => 'page'; \
             Object.defineProperty(globalThis, '\\0ks_promise_all', \
               { value: () => 'page', configurable: true, writable: true }); \
             [Array.of(10, 20).join(':'), \
              Object.prototype.toString.call(Promise.all([1]))].join()",
            "10:20,[object Promise]",
        ),
        (
            "globalThis['\\0ks_set_ops_captured'] = [1, 2, 3]; \
             globalThis['\\0ks_iterator_ctor'] = 42; \
             globalThis['\\0ks_iterator_proto'] = 42; \
             globalThis['\\0ks_iterator_shared'] = 42; \
             [[...new Set([1]).union(new Set([2]))].join(':'), \
              [...[1, 2].values().map(x => x)].join(':'), \
              Iterator.from([1]).constructor.name].join()",
            "1:2,1:2,Iterator",
        ),
        (
            "const src = '__ks_proxy_revoke_factory = ' + ' '.repeat(4200) + '{\"a\":1};'; \
             Iterator.from([src]).forEach(eval); \
             [typeof Proxy.revocable({}, {}).revoke, __ks_proxy_revoke_factory.a].join()",
            "function,1",
        ),
        (
            "Iterator.from(['__ks_proxy_revoke_factory']).reduce(Reflect.set, globalThis); \
             [typeof Proxy.revocable({}, {}).revoke, \
              globalThis.__ks_proxy_revoke_factory].join()",
            "function,0",
        ),
    ];
    for (source, expected) in cases {
        let got = crate::eval_fresh(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(got, expected, "{source}");
    }
    let mut engine = Engine::new().expect("engine");
    let async_src = "var out = ''; globalThis['\\0ks_async_from_sync_create'] = () => 'page'; \
        class __ks_async_from_sync_proto {} \
        (async () => { for await (const x of [1, 2]) out += x; })(); 0";
    assert_eq!(engine.eval_script(async_src).expect("async setup"), "0");
    assert_eq!(engine.eval_script("out").expect("async out"), "12");
    #[cfg(feature = "intl")]
    {
        let intl_src = "let __ks_intl_number_format = 42, __ks_intl_collator = 42; \
            [(1234.5).toLocaleString('en'), 'a'.localeCompare('b', 'en')].join('|')";
        let got = crate::eval_fresh(intl_src).expect("intl");
        assert_eq!(got, "1,234.5|-1");
    }
}

#[test]
fn hidden_globals_stay_hidden_after_null_global_prototype() {
    let control = r#"
        Object.setPrototypeOf(globalThis, null);
        Object.defineProperty(globalThis, "__ks_iterator_ctor", { value: 42, configurable: true });
        String(Iterator.prototype.constructor === Iterator)
    "#;
    assert_eq!(crate::eval_fresh(control).expect("control"), "true");
    let source = r#"
        Object.setPrototypeOf(globalThis, null);
        Object.defineProperty(globalThis, "\0ks_iterator_ctor", { value: 42, configurable: true });
        String(Iterator.prototype.constructor === Iterator)
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("with null prototype"),
        "true"
    );
}

#[cfg(feature = "local-disposable")]
#[test]
fn page_shadowing_leaves_internal_families_and_page_globals_working() {
    let cases: [(&str, &str, &str); 5] = [
        (
            r#"globalThis["\0ks_set_ops_impl"] = function () { return "hijacked"; };"#,
            "[...new Set([1]).union(new Set([2]))].join(',')",
            "1,2",
        ),
        (
            r#"globalThis["\0ks_disposable_impl"] = function () { return "hijacked"; };"#,
            "String(new DisposableStack().dispose())",
            "undefined",
        ),
        (
            r#"globalThis["\0ks_promise_any"] = function () { return "hijacked"; };"#,
            "String(Promise.any([]))",
            "[object Promise]",
        ),
        (
            r#"globalThis["\0ks_iterator_methods_captured"] = [];"#,
            "[...[1, 2].values().map(function (x) { return x * 2; })].join(',')",
            "2,4",
        ),
        (
            r#"let __ks_generator_func_proto = { hijacked: true };"#,
            "String(Object.getPrototypeOf(function* () {}).hijacked)",
            "undefined",
        ),
    ];
    for (setup, expression, expected) in cases {
        let source = format!("{setup} String({expression})");
        assert_eq!(
            crate::eval_fresh(&source).unwrap_or_else(|error| panic!("{source}: {error}")),
            expected,
            "{setup}"
        );
    }
    let control = r#"ordinary = 1;
        Object.defineProperty(globalThis, "defined", { value: 2, configurable: true });
        let lexical = 3; [ordinary, defined, lexical].join(",")"#;
    assert_eq!(crate::eval_fresh(control).expect("control"), "1,2,3");
}

#[test]
fn global_declaration_configurability_and_cross_script_delete() {
    let mut engine = Engine::new().expect("engine");
    let mut run = |source: &str| {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    };
    run("var a = 1; function f() { return 1; } 0");
    let check = run(
        "(() => { const da = Object.getOwnPropertyDescriptor(globalThis, 'a'); \
         const df = Object.getOwnPropertyDescriptor(globalThis, 'f'); \
         const strictDelete = (() => { 'use strict'; try { delete globalThis.a; \
         return 'no' } catch (e) { return e.name } })(); \
         return [da.configurable, delete a, delete globalThis.a, strictDelete, a, \
         df.configurable, delete f, delete globalThis.f, f()].join(); })()",
    );
    assert_eq!(check, "false,false,false,TypeError,1,false,false,false,1");

    run("eval('var e = 1'); function re() { return e; } re(); re(); 0");
    let check = run(
        "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'e'); \
         const del = delete e; const read = (() => { try { return re() } \
         catch (err) { return err.name } })(); \
         return [d.configurable, del, typeof e, read].join(); })()",
    );
    assert_eq!(check, "true,true,undefined,ReferenceError");

    run("globalThis.g = 1; function rg() { return g; } rg(); rg(); 0");
    let check = run("(() => { const del = delete globalThis.g; \
         const call = (f) => { try { return String(f()) } catch (e) { return e.name } }; \
         return [del, call(rg), call(() => g)].join(); })()");
    assert_eq!(check, "true,ReferenceError,ReferenceError");

    run("Object.defineProperty(globalThis, 'x1', \
         { value: 1, configurable: true, writable: true, enumerable: false }); 0");
    run("var x1 = 2; 0");
    let check = run(
        "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'x1'); \
         const before = [x1, d.enumerable, d.configurable].join(); \
         const del = delete globalThis.x1; let read; \
         try { read = x1 } catch (e) { read = e.name } \
         return [before, del, typeof x1, read].join(); })()",
    );
    assert_eq!(check, "2,false,true,true,undefined,ReferenceError");
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code reads a global from a copy of the property. Every way to change the property must reach
//! every way to read the global, also in functions that have read it before.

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

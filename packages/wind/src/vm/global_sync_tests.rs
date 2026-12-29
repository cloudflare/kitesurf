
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

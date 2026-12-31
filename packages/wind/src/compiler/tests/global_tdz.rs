// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Global lexical TDZ checks ignore declarations in nested blocks.

use alloc::format;
use alloc::string::{String, ToString};

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn global_lexical_tdz_rows() {
    let cases: &[(&str, &str)] = &[
        (
            "let x = 1; try { x = 2 } catch { let x = 3 } String(x)",
            "2",
        ),
        (
            "let x = 1; try { x = 2 } finally { let x = 3 } String(x)",
            "2",
        ),
        ("let x = 1; { let x = 3; } x = 2; String(x)", "2"),
        (
            r#"try { x = 1; let x = 2; "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            "let y = 1; try { y = 2 } catch { let z = 3 } String(y)",
            "2",
        ),
        (
            r#"const c = 1; try { c = 2; "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            "var r; try { x = 1 } catch (e) { r = e.name } const x = 2; r",
            "ReferenceError",
        ),
        (
            "var r; function f() { try { x = 1 } catch (e) { r = e.name } } f(); const x = 2; r",
            "ReferenceError",
        ),
        (
            "var r; function f() { try { [x] = r } catch (e) { r = e.name } } r = [1]; f(); \
             const x = 2; r",
            "ReferenceError",
        ),
        (
            "var r; function f() { try { x = 1 } catch (e) { r = e.name } } \
             const x = 2; f(); r + x",
            "TypeError2",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn a_constant_cannot_be_assigned_by_code_compiled_without_it() {
    // The spread keeps the single pass away from the declarations.
    for prefix in ["", "[...[]]; "] {
        let mut engine = crate::Engine::new().expect("engine");
        let mut eval = |source: &str| {
            let result = engine.eval_script(source);
            result.unwrap_or_else(|error| error.to_string())
        };
        eval(&format!(
            "{prefix} const c = 1; let v = 1; class K {{}} \
             function read() {{ return c + ':' + v; }}"
        ));
        let error = "TypeError: Assignment to constant variable.";
        for write in [
            "c = 2",
            "c += 2",
            "c++",
            "[c] = [2]",
            "for (c of [2]);",
            "new Function('c = 2')()",
            "(0, eval)('c = 2')",
        ] {
            assert_eq!(eval(write), error, "{prefix}{write}");
        }
        let repeated = "var n = 0; function set(i) { try { c = i; } catch { n++; } } \
            for (var i = 0; i < 3; i++) set(i); n";
        assert_eq!(eval(repeated), "3", "{prefix}");
        assert_eq!(eval("v = 2; K = 3; read() + K"), "1:23", "{prefix}");
    }
}

#[test]
fn cross_script_and_eval_global_lexical_tdz() {
    fn script_error(engine: &mut crate::Engine, source: &str) -> crate::ErrorKind {
        engine.eval_script(source).expect_err(source).kind
    }
    fn check_throws(engine: &mut crate::Engine, expressions: &[&str]) {
        for expression in expressions {
            let source = format!("try {{ {expression}; 'no' }} catch (e) {{ e.name }}");
            let got = engine
                .eval_script(&source)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            assert_eq!(got, "ReferenceError", "{expression}");
        }
    }
    fn check_uninitialized(engine: &mut crate::Engine, first: &str, name: &str) {
        assert!(engine.eval_script(first).is_err(), "{first}");
        check_throws(
            engine,
            &[
                name,
                &format!("typeof {name}"),
                &format!("eval('{name}')"),
                &format!("{name} = 2"),
                &format!("{name} += 1"),
                &format!("[{name}] = [2]"),
                &format!("for ({name} of [2]);"),
                &format!("with ({{}}) {{ {name} = 2; }}"),
                &format!("eval('{name} = 2')"),
                &format!("(0, eval)('{name} = 2')"),
            ],
        );
        assert_eq!(
            engine.eval_script(&format!("delete {name}")).expect(name),
            "false"
        );
        check_throws(engine, &[&format!("typeof {name}")]);
    }

    let mut engine = crate::Engine::new().expect("engine");
    let first = "function setX(v) { x = v; } throw new Error('boom'); let x = 1;";
    assert!(engine.eval_script(first).is_err(), "{first}");
    check_throws(
        &mut engine,
        &[
            "x = 2",
            "setX(2)",
            "x += 1",
            "[x] = [2]",
            "for (x of [2]);",
            "with ({}) { x = 2; }",
            "eval('x = 2')",
            "(0, eval)('x = 2')",
            "x",
            "typeof x",
            "eval('x')",
        ],
    );
    assert_eq!(
        engine.eval_script("delete x === false").expect("delete x"),
        "true"
    );
    check_throws(&mut engine, &["typeof x"]);

    let mut engine = crate::Engine::new().expect("engine");
    check_uninitialized(&mut engine, "throw new Error('boom'); const c = 1;", "c");
    let mut engine = crate::Engine::new().expect("engine");
    check_uninitialized(&mut engine, "throw new Error('boom'); class K {}", "K");

    let mut engine = crate::Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script("let okLet = 1; const okConst = 2; class okClass {} 0")
            .expect("declarations"),
        "0"
    );
    let reads = engine
        .eval_script("[okLet, okConst, typeof okClass].join()")
        .expect("reads");
    assert_eq!(reads, "1,2,function");
    let writes = engine
        .eval_script("okLet = 10; okClass = 20; [okLet, okConst, typeof okClass].join()")
        .expect("writes");
    assert_eq!(writes, "10,2,number");
    let looped = engine
        .eval_script(
            "let n = 0; for (let i = 0; i < 5; i++) { okLet += 1; okClass = okClass; n++ } \
             [okLet, n, typeof okClass].join()",
        )
        .expect("looped writes");
    assert_eq!(looped, "15,5,number");
    let constant = engine
        .eval_script("try { okConst = 3 } catch (e) { e.name }")
        .expect("constant write");
    assert_eq!(constant, "TypeError");

    for source in [
        "let a = (a = 1);",
        "let b = (eval('b = 1'), 2);",
        "let c = ((0, eval)('c = 1'), 2);",
        "let [d = (e = 1), e] = [];",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        assert_eq!(
            script_error(&mut engine, source),
            crate::ErrorKind::ReferenceError,
            "{source}"
        );
    }
    assert_eq!(
        crate::eval_fresh("let [p, q = (p = 2)] = [1]; [p, q].join()").expect("default"),
        "2,2"
    );
}

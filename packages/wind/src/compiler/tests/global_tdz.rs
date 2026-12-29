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

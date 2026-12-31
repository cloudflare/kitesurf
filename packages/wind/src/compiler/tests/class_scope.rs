// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Named class bindings in heritage expressions, computed keys, and methods.

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (script, expected) in cases {
        // The single-pass compiler rejects array spread, which selects the AST compiler.
        for prefix in ["", "[...[]]; "] {
            let source = format!("{prefix}{script}");
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(got, *expected, "{script}");
        }
    }
}

#[test]
fn class_name_binding_is_tdz_in_heritage() {
    check(&[
        (
            r#"try { var x = (class x extends x {}); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"var C = 9; try { var D = (class C extends C {}); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
        (
            r#"var C = "outside"; var p; var cls = class C extends (p = function(){ return C; }, Object) {}; p() === cls"#,
            "true",
        ),
        (
            r#"var C = "outside"; var setH; var cls = class C extends (setH = function(){ C = null; }, Object) {}; try { setH(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"var cls = class C { m(){ C = 1 } }; try { new cls().m(); "no" } catch(e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { var B = (class Bar { [Bar](){} }); "no" } catch(e) { e.constructor.name }"#,
            "ReferenceError",
        ),
    ]);
}

#[test]
fn class_name_binding_without_heritage_keeps_inner_binding() {
    check(&[
        (
            r#"var probeBefore = function() { return C; }; var setBefore = function() { C = null; }; class C { probe() { return C; } modify() { C = null; } }; var cls = probeBefore(); setBefore(); [String(probeBefore()), cls.prototype.probe() === cls, (function() { try { cls.prototype.modify(); return "no"; } catch (e) { return e.constructor.name; } })()].join("|")"#,
            "null|true|TypeError",
        ),
        (
            r#"var f = function() { x = 1; }; var out; try { f(); out = "no"; } catch (e) { out = e.constructor.name; } let x = 2; out + "|" + x"#,
            "ReferenceError|2",
        ),
        (
            r#"var g = function() { x = 2; }; let x = 1; g(); String(x)"#,
            "2",
        ),
    ]);
}

#[test]
fn class_name_binding_works_after_creation() {
    check(&[
        (
            r#"var C = class C { m(){ return C; } }; C.prototype.m() === C"#,
            "true",
        ),
        (r#"class D { static x = D; }; D.x === D"#, "true"),
        (
            r#"var C = "outside"; class A { m() { return C; } }; new A().m()"#,
            "outside",
        ),
        (
            r#"class C extends class {} { constructor(){ super(); this.ok = 1 } }; new C().ok"#,
            "1",
        ),
    ]);
}

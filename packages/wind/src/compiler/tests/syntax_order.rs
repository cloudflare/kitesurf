// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line terminators, evaluation order and property flags that only the removed single-pass
//! compiler's tests checked.

use alloc::format;
use alloc::string::String;

use crate::{Engine, ErrorKind};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source:?}: {error}"))
}

#[track_caller]
fn assert_error(source: &str, kind: ErrorKind) {
    let error = crate::eval_fresh(source).expect_err(source);
    assert_eq!(error.kind, kind, "{source:?}");
}

#[test]
fn element_reads_reject_nullish_bases_before_key_conversion() {
    for expr in ["null[k]", "null[k]++", "null[k] += 2"] {
        let source = format!("var k = {{ toString: function () {{ throw 1; }} }}; {expr}");
        assert_error(&source, ErrorKind::TypeError);
    }
}

#[test]
fn object_literal_shorthand_is_not_a_prototype_setter() {
    let source = "var __proto__ = { x: 1 }, o = { __proto__ }; \
        [Object.keys(o).join(), Object.getPrototypeOf(o) === Object.prototype, o.x].join()";
    assert_eq!(eval(source), "__proto__,true,");
}

#[test]
fn object_literal_converts_a_computed_key_before_its_value() {
    let source = "var log = '', k = { toString: function () { log += 'k'; return 'p'; } }; \
        var o = { [k]: (log += 'v', 2) }; log + o.p";
    assert_eq!(eval(source), "kv2");
}

#[test]
fn unary_operand_cannot_precede_exponentiation() {
    for source in [
        "var a = 1, b = 2; -a ** b",
        "var a = 1, b = 2; typeof a ** b",
        "var a = 1, b = 2; !a ** b",
        "var a = 1, b = 2; 2 * -a ** b",
        "var a = 1, b = 2; -a ** b ** 2",
        "var a = 1, b = 2; void a ** b",
        "var a = 1, b = 2; ~a ** b",
        "var a = 1, b = 2; +a ** b",
        "var a = 1, b = 2; if (!a ** b) 1;",
    ] {
        assert_error(source, ErrorKind::SyntaxError);
    }
    for (source, expected) in [
        ("var a = 2, b = 3; (-a) ** b", "-8"),
        ("var a = 2, b = 3; -(a ** b)", "-8"),
        ("var a = 2, b = 3; a ** -b", "0.125"),
        ("2 ** 3 ** 2", "512"),
        ("var a = 2, b = 3; a++ ** b", "8"),
        ("var a = 2, b = 3; --a ** b", "1"),
        ("var a = 2, b = 3; 2 * (-a) ** b", "-16"),
        ("var a = 2, b = 3; a ** -b * 4", "0.5"),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn escapes_accept_any_character_and_every_line_terminator() {
    for (source, expected) in [
        ("var s = \"\\\u{00e9}\"; s", "é"),
        ("var s = \"\\\u{1f600}\"; s", "😀"),
        ("var s = \"\\\u{fffd}\"; s", "\u{fffd}"),
        ("var s = \"a\\\u{2028}b\"; s", "ab"),
        ("var s = \"a\\\u{2029}b\"; s", "ab"),
        ("var s = \"\\\u{2028}\"; s", ""),
        ("var s = \"\\\\\u{00e9}\"; s", "\\é"),
        ("var s = \"a\u{2028}b\"; s", "a\u{2028}b"),
        ("var s = \"\\0\"; s", "\0"),
        ("var r = /a\\é/; r.source", "a\\é"),
    ] {
        assert_eq!(eval(source), expected, "{source:?}");
    }
    for source in [
        "var r = /a\\\n/;",
        "var r = /a\\\r/;",
        "var r = /a\\\u{2028}/;",
        "var r = /a\\\u{2029}/;",
        "var r = /a\u{2028}b/;",
        "var r = /a\u{2029}b/;",
        "var r = /a\\\\\u{2028}/;",
    ] {
        assert_error(source, ErrorKind::SyntaxError);
    }
}

#[test]
fn every_line_terminator_ends_a_comment() {
    for (source, expected) in [
        ("var x = 1; // c\u{2028}x = 2; x", "2"),
        ("var x = 1; // c\u{2029}x = 2; x", "2"),
        ("var a = 1/*\u{2028}*/var b = 2; a + b", "3"),
        ("var a = 1/*\u{2029}*/var b = 2; a + b", "3"),
        ("// caf\u{e9} \u{2026} text\n7", "7"),
        ("var x = 1; <!-- c\u{2028}x = 2; x", "2"),
        ("var x = 1; <!-- c\u{2029}x = 2; x", "2"),
        ("var x = 1;\n--> c\u{2028}x = 2; x", "2"),
        ("var x = 1;\n--> c\u{2029}x = 2; x", "2"),
        ("var y = 3; var x = y <!--y\n; x", "3"),
    ] {
        assert_eq!(eval(source), expected, "{source:?}");
    }
}

#[test]
fn a_rejected_declaration_stops_the_script_before_any_code() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var log = ''; Object.defineProperty(globalThis, 'locked', { value: 1 });")
        .expect("setup");
    let error = engine
        .eval_script("log += 'ran'; let locked = 2;")
        .expect_err("a let cannot replace a fixed global property");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert_eq!(engine.eval_script("log").as_deref(), Ok(""));
}

#[test]
fn class_methods_are_non_enumerable() {
    let source = r#"(() => {
      class A { m() {} static s() {} }
      const m = Object.getOwnPropertyDescriptor(A.prototype, "m");
      const s = Object.getOwnPropertyDescriptor(A, "s");
      const o = Object.getOwnPropertyDescriptor({ m() {} }, "m");
      return [m.enumerable, m.writable, m.configurable, s.enumerable, s.writable, s.configurable, o.enumerable].join();
    })()"#;
    assert_eq!(eval(source), "false,true,true,false,true,true,true");
    let field = r#"(() => {
      class A { static x = 1 }
      const d = Object.getOwnPropertyDescriptor(A, "x");
      return [d.enumerable, d.writable, d.configurable].join();
    })()"#;
    assert_eq!(eval(field), "true,true,true");
}

#[test]
fn invalid_expressions_are_errors() {
    for source in [
        "0 && 0 ?? 1",
        "0 || 0 ?? 1",
        "0 ?? 0 && 1",
        "0 ?? 0 || 1",
        "0 ?? 1 == 1 || 1",
        "var a; a = 0 && 0 ?? 1",
        "0 || 0 && 0 ?? 1",
        "({0})",
        "({this})",
        "({false})",
        "({'a'})",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError, "{source}");
    }
    let valid =
        "[(0 && 0) ?? 1, 0 ?? (0 || 1), null ?? 1 == 1, null ?? null ?? 3, 0 || 2 && 3].join()";
    assert_eq!(eval(valid), "0,0,true,3,3");
}

/// The position is that of the value, not of the loop.
#[test]
fn a_loop_over_a_value_that_is_not_iterable_reports_where_the_value_is() {
    let source = "var v = 5, at; try {\nfor (const x of\n  v) {}\n} catch (e) { at = e.stack; } \
        at.split('\\n')[1].endsWith(':3:3')";
    assert_eq!(eval(source), "true");
}

/// The function forgets the loop or switch around it, and an error leaves before it is restored.
#[test]
fn errors_in_functions_inside_loops_and_switches_are_syntax_errors() {
    for source in [
        "while (0) { (function () { break; }); }",
        "switch (0) { case 0: (function () { break; }); }",
        "do { (() => { continue; }); } while (0)",
    ] {
        assert_error(source, ErrorKind::SyntaxError);
    }
}

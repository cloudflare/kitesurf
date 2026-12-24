// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lexer-focused tests: numerics, strings, templates, regexps, identifiers, SWAR bounds.

use super::super::ast::{ExprId, ExprKind, StmtKind, TemplatePart};
use super::super::*;
use super::{parse_err, parse_ok, parse_program};
use crate::atom::AtomTable;

fn single_expr(source: &str, strict: bool) -> (Program, ExprId, AtomTable) {
    let (program, atoms) = parse_program(source, strict)
        .unwrap_or_else(|err| panic!("parse failed for {source:?}: {err:?}"));
    let stmt = *program.statements().first().expect("statement");
    let expr = match &program.arena.stmt(stmt).kind {
        StmtKind::Expr { expr } => *expr,
        _ => panic!("expected expression statement for {source:?}"),
    };
    (program, expr, atoms)
}

fn number_value(source: &str) -> f64 {
    let (program, expr, _) = single_expr(source, false);
    match program.arena.expr(expr).kind {
        ExprKind::Number(value) => value.to_f64(),
        ref other => panic!("expected number for {source:?}, got {other:?}"),
    }
}

fn string_units(source: &str) -> (Program, crate::parser::StrId) {
    let (program, expr, _) = single_expr(source, false);
    match program.arena.expr(expr).kind {
        ExprKind::String(id) => (program, id),
        ref other => panic!("expected string for {source:?}, got {other:?}"),
    }
}

#[test]
fn numeric_literals_and_values() {
    assert_eq!(number_value("0"), 0.0);
    assert_eq!(number_value("123"), 123.0);
    assert_eq!(number_value("1.5"), 1.5);
    assert_eq!(number_value(".5"), 0.5);
    assert_eq!(number_value("1."), 1.0);
    assert_eq!(number_value("1.e2"), 100.0);
    assert_eq!(number_value("0.5e-1"), 0.05);
    assert_eq!(number_value("0x1f"), 31.0);
    assert_eq!(number_value("0b101"), 5.0);
    assert_eq!(number_value("0o17"), 15.0);
    assert_eq!(number_value("1_000"), 1000.0);
    assert_eq!(number_value("0x1_0"), 16.0);
    assert_eq!(number_value("1_2.3_4e1_0"), 12.34e10);
    assert_eq!(number_value("010"), 8.0);
    assert_eq!(number_value("08"), 8.0);
    assert_eq!(number_value("08.5"), 8.5);
    assert_eq!(number_value("09e1"), 90.0);
    assert_eq!(number_value("019."), 19.0);
    parse_ok("010.toString();");
    assert_eq!(number_value("0"), 0.0);
    assert_eq!(
        number_value("0x1fffffffffffff1"),
        0x1fffffffffffff0u64 as f64
    );
    assert!(number_value("1e400").is_infinite());
    assert_eq!(
        number_value("0xffffffffffffffffffff"),
        1.2089258196146292e24
    );
}

#[test]
fn numeric_literal_errors() {
    for source in [
        "010", "08", "09", "0o9", "0b2", "0x", "0x_1", "1__2", "1_", "0_1", "1e", "1e+", ".e2",
        "1abc", "1.0n", "1e2n", "01n", "00n", "08n", "010.5", "010e1", "0x1__2", "0x1_", "08.5",
    ] {
        let strict = matches!(source, "010" | "08" | "09" | "08.5");
        if strict {
            if parse_program(source, true).is_ok() {
                panic!("expected strict error for {source:?}");
            }
        } else {
            parse_err(source);
        }
    }
    assert_eq!(number_value("010"), 8.0);
    assert_eq!(number_value("0b1010"), 10.0);
}

#[test]
fn bigint_literals() {
    for source in ["0n", "123n", "1_000n", "0xFFn", "0b101n", "0o7n"] {
        parse_ok(source);
        let (program, expr, _) = single_expr(source, false);
        assert!(matches!(program.arena.expr(expr).kind, ExprKind::BigInt(_)));
    }
}

#[test]
fn string_escapes_and_lone_surrogates() {
    let (program, id) = string_units(r#""\u{1F600}\uD800\x41\0\101""#);
    assert_eq!(
        program.arena.strings.units(id),
        &[0xD83D, 0xDE00, 0xD800, 0x41, 0x00, 0x41]
    );
    let (program, id) = string_units(r#""a\uD800b""#);
    assert_eq!(program.arena.strings.units(id), &[0x61, 0xD800, 0x62]);
    let (program, id) = string_units(r#""\uDC00\uD83D""#);
    assert_eq!(program.arena.strings.units(id), &[0xDC00, 0xD83D]);
}

#[test]
fn string_errors_and_strict_octal() {
    for source in [
        r#"'\xZZ'"#,
        r#"'\u{}'"#,
        r#"'\u{110000}'"#,
        "'unterminated",
        "'a\nb'",
    ] {
        parse_err(source);
    }
    parse_ok(r#""\101""#);
    assert!(parse_program(r#""\101""#, true).is_err());
    assert!(parse_program(r#""\8""#, true).is_err());
    parse_ok(r#""\8""#);
}

#[test]
fn string_line_continuations() {
    let (program, id) = string_units("\"a\\\nb\\\r\nc\"");
    assert_eq!(program.arena.strings.units(id), &[0x61, 0x62, 0x63]);
}

#[test]
fn template_literals_raw_and_cooked() {
    let (program, expr, _) = single_expr("`a\\x41\\n${x}b`", false);
    let parts = match &program.arena.expr(expr).kind {
        ExprKind::Template { parts } => *parts,
        _ => panic!("expected template"),
    };
    let items = program.arena.template_parts(parts);
    assert_eq!(items.len(), 3);
    let TemplatePart::Quasi(first) = &items[0] else {
        panic!("expected quasi");
    };
    assert_eq!(
        program.arena.strings.units(first.cooked.expect("cooked")),
        &[0x61, 0x41, 0x0A]
    );
    assert_eq!(
        program.arena.strings.units(first.raw),
        &[
            0x61u16,
            u16::from(b'\\'),
            u16::from(b'x'),
            u16::from(b'4'),
            u16::from(b'1'),
            u16::from(b'\\'),
            u16::from(b'n'),
        ]
    );
    let TemplatePart::Quasi(last) = &items[2] else {
        panic!("expected tail quasi");
    };
    assert_eq!(program.arena.strings.units(last.raw), &[u16::from(b'b')]);
}

#[test]
fn template_crlf_normalization_and_invalid_escape() {
    let (program, expr, _) = single_expr("`a\r\nb`", false);
    let parts = match &program.arena.expr(expr).kind {
        ExprKind::Template { parts } => *parts,
        _ => panic!("expected template"),
    };
    let TemplatePart::Quasi(q) = &program.arena.template_parts(parts)[0] else {
        panic!("expected quasi");
    };
    assert_eq!(
        program.arena.strings.units(q.cooked.expect("cooked")),
        &[0x61, 0x0A, 0x62]
    );
    assert_eq!(program.arena.strings.units(q.raw), &[0x61, 0x0A, 0x62]);
    parse_err("`\\1`");
    parse_err("`\\u{zz}`");
    let (program, expr, _) = single_expr("tag`\\1`", false);
    let parts = match &program.arena.expr(expr).kind {
        ExprKind::TaggedTemplate { parts, .. } => *parts,
        _ => panic!("expected tagged template"),
    };
    let TemplatePart::Quasi(q) = &program.arena.template_parts(parts)[0] else {
        panic!("expected quasi");
    };
    assert!(q.cooked.is_none());
}

#[test]
fn identifiers_unicode_and_escapes() {
    parse_ok(r"var \u0061 = 1;");
    parse_err(r"var \u0069f = 1;");
    parse_ok("var café = 1; var $a_1 = 2; var a\u{200C}b = 3;");
    parse_ok("obj.if; ({if: 1}); ({default: 2});");
    parse_err("var \\u0030abc = 1;");
    parse_ok("var a\u{0062} = 1;");
    parse_ok("var ゛ = 1; var ゜ = 2;");
    parse_ok("var a゛ = 1; var a゜ = 2;");
    parse_ok(r"var \u309B = 1;");
    parse_ok(r"var \u037A = 1;");
    parse_ok(r"var \uFC5E = 1;");
    parse_err(r"var \u00B7 = 1;");
    parse_err("var · = 1;");
    parse_err(r"var a\u200B = 1;");
}

#[test]
fn regexp_literals_and_flags() {
    parse_ok(r"const r = /a/gimsuyd;");
    parse_ok(r"const r = /a/v;");
    parse_ok(r"const r = /=/;");
    parse_ok(r"const r = /[/]\//;");
    for bad in ["/a/uv", "/a/gg", "/a/z", "/a", "/a\n/"] {
        parse_err(bad);
    }
    let (program, expr, _) = single_expr("/ab/gi", false);
    match &program.arena.expr(expr).kind {
        ExprKind::RegExp { pattern, flags } => {
            assert_eq!(
                program.arena.strings.units(*pattern),
                &[u16::from(b'a'), u16::from(b'b')]
            );
            assert_eq!(flags.0, 0x4 | 0x2);
        }
        _ => panic!("expected regexp"),
    }
}

#[test]
fn regexp_vs_division_disambiguation() {
    let (program, expr, _) = single_expr("a / b / c", false);
    match &program.arena.expr(expr).kind {
        ExprKind::Binary { op, left, .. } => {
            assert_eq!(*op, BinaryOp::Div);
            assert!(matches!(
                program.arena.expr(*left).kind,
                ExprKind::Binary { .. }
            ));
        }
        _ => panic!("expected division"),
    }
    let (program, expr, _) = single_expr("(a + b) / /re/.source.length", false);
    match &program.arena.expr(expr).kind {
        ExprKind::Binary { op, .. } => assert_eq!(*op, BinaryOp::Div),
        _ => panic!("expected division with regexp rhs"),
    }
    let (program, expr, _) = single_expr("x = /re/g", false);
    match &program.arena.expr(expr).kind {
        ExprKind::Assign { value, .. } => {
            assert!(matches!(
                program.arena.expr(*value).kind,
                ExprKind::RegExp { .. }
            ));
        }
        _ => panic!("expected assign"),
    }
}

#[test]
fn comments_hashbang_and_html_comments() {
    parse_ok("#!/usr/bin/env node\nvar x = 1;");
    parse_ok("<!-- html open comment\nvar x = 1;");
    parse_ok("var x = 1;\n--> html close comment\nvar y = 2;");
    parse_ok("// line\n/* block\nwith newline */ var x = 1;");
    parse_err("/* unterminated");
    parse_ok("var x = 1; // tail");
    parse_ok("\u{FEFF}var x = 1;");
    parse_ok("var x\u{00A0}=\u{2028}1;");
}

#[test]
fn swar_and_long_scanner_boundaries() {
    for len in [0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127] {
        let text = "a".repeat(len);
        let source = format!("var {text}_ident = \"{text}\";");
        let (program, atoms) = parse_program(&source, false)
            .unwrap_or_else(|err| panic!("ident/string len {len} failed: {err:?}"));
        let stmt = *program.statements().first().expect("stmt");
        let decl = match &program.arena.stmt(stmt).kind {
            StmtKind::VarDecl { decls, .. } => program.arena.declarators(*decls)[0].init,
            _ => panic!("expected var"),
        };
        match &program.arena.expr(decl).kind {
            ExprKind::String(id) => {
                assert_eq!(program.arena.strings.units_len(*id), len);
            }
            _ => panic!("expected string"),
        }
        let _ = atoms;
        let comment = format!("var x = 1; // {text}\nvar y = 2;");
        parse_ok(&comment);
        let template = format!("tag`{text}`;");
        parse_ok(&template);
        let escaped = format!("var s = \"\\n{}\";", "b".repeat(len));
        parse_ok(&escaped);
    }
}

#[test]
fn long_string_with_non_ascii_and_ls_ps() {
    parse_ok("'abcdabcdabcdabcdabcdabcdabcdabcd\u{2028}'");
    parse_err("'abcdabcdabcdabcdabcdabcdabcdabcd\n'");
    parse_ok("'abcdabcdabcdabcdabcdabcdabcdabcdé'");
    let (program, id) = string_units("'abcdefghijklmnopqrstuvwxyz0123456789é'");
    assert_eq!(program.arena.strings.units(id).last().copied(), Some(0xE9));
}

#[test]
fn asi_line_terminators() {
    let (program, _) = parse_program("a\nb\n", false).expect("parse");
    assert_eq!(program.statements().len(), 2);
    let (program, _) = parse_program("return_fn\n1", false).expect("parse");
    assert_eq!(program.statements().len(), 2);
    let (program, _) = parse_program("a\n(b)", false).expect("parse");
    assert_eq!(program.statements().len(), 1);
    let stmt = program.statements()[0];
    assert!(matches!(
        program.arena.stmt(stmt).kind,
        StmtKind::Expr { expr } if matches!(program.arena.expr(expr).kind, ExprKind::Call { .. })
    ));
}

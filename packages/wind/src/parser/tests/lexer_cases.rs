// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lexer-focused tests: numerics, strings, templates, regexps, identifiers, SWAR bounds.

use alloc::format;
use alloc::borrow::ToOwned;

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
        ExprKind::Number(value) => value,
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
        &*program.arena.strings.to_utf16(id),
        &[0xD83D, 0xDE00, 0xD800, 0x41, 0x00, 0x41]
    );
    let (program, id) = string_units(r#""a\uD800b""#);
    assert_eq!(&*program.arena.strings.to_utf16(id), &[0x61, 0xD800, 0x62]);
    let (program, id) = string_units(r#""\uDC00\uD83D""#);
    assert_eq!(&*program.arena.strings.to_utf16(id), &[0xDC00, 0xD83D]);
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
    assert_eq!(&*program.arena.strings.to_utf16(id), &[0x61, 0x62, 0x63]);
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
        &*program
            .arena
            .strings
            .to_utf16(first.cooked.expect("cooked")),
        &[0x61, 0x41, 0x0A]
    );
    assert_eq!(
        &*program.arena.strings.to_utf16(first.raw),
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
    assert_eq!(
        &*program.arena.strings.to_utf16(last.raw),
        &[u16::from(b'b')]
    );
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
        &*program.arena.strings.to_utf16(q.cooked.expect("cooked")),
        &[0x61, 0x0A, 0x62]
    );
    assert_eq!(&*program.arena.strings.to_utf16(q.raw), &[0x61, 0x0A, 0x62]);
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
                &*program.arena.strings.to_utf16(*pattern),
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
    assert_eq!(
        program.arena.strings.to_utf16(id).last().copied(),
        Some(0xE9)
    );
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

fn parse_with_attached_source(source: &str) -> (Program, ExprId) {
    let text = crate::compiler::bytecode::source_text_from_str(source);
    let mut atoms = AtomTable::new();
    let program = crate::parser::parse_script_rules(
        source,
        &mut atoms,
        false,
        crate::parser::EvalRules {
            source_text: Some(std::sync::Arc::clone(&text)),
            ..Default::default()
        },
    )
    .unwrap_or_else(|err| panic!("parse failed for {source:?}: {err:?}"));
    let stmt = *program.statements().first().expect("statement");
    let expr = match &program.arena.stmt(stmt).kind {
        StmtKind::Expr { expr } => *expr,
        _ => panic!("expected expression statement for {source:?}"),
    };
    (program, expr)
}

#[test]
fn string_pool_uses_source_slices_for_unescaped_ascii_and_bytes_for_escaped_ascii() {
    let (mut program, expr) = parse_with_attached_source(r#""hello world""#);
    let string_id = match &program.arena.expr(expr).kind {
        ExprKind::String(id) => *id,
        _ => panic!("expected string"),
    };
    let (_, ascii, utf16) = program.arena.strings.storage_lens();
    assert_eq!((ascii, utf16), (0, 0));
    let strings = &program.arena.strings;
    assert_eq!(strings.to_lossy_string(string_id), "hello world");
    assert!(strings.eq_ascii(string_id, "hello world"));
    assert!(strings.starts_with_ascii(string_id, b"hello"));

    let (template_program, template_expr) = parse_with_attached_source("`shader body 123`");
    let template_id = match &template_program.arena.expr(template_expr).kind {
        ExprKind::Template { parts } => {
            let quasi = match &template_program.arena.template_parts(*parts)[0] {
                TemplatePart::Quasi(quasi) => quasi,
                _ => panic!("expected quasi"),
            };
            assert_eq!(quasi.raw, quasi.cooked.expect("cooked"));
            quasi.raw
        }
        _ => panic!("expected template"),
    };
    let (_, ascii, utf16) = template_program.arena.strings.storage_lens();
    assert_eq!((ascii, utf16), (0, 0));
    let template_strings = &template_program.arena.strings;
    assert_eq!(
        template_strings.to_lossy_string(template_id),
        "shader body 123"
    );
    assert!(template_strings.eq_ascii(template_id, "shader body 123"));
    assert!(template_strings.starts_with_ascii(template_id, b"shader"));

    let (escaped, escaped_expr) = parse_with_attached_source(r#""line1\nline2""#);
    let escaped_id = match &escaped.arena.expr(escaped_expr).kind {
        ExprKind::String(id) => *id,
        _ => panic!("expected escaped string"),
    };
    let (_, ascii, utf16) = escaped.arena.strings.storage_lens();
    assert!(ascii > 0 && utf16 == 0);
    assert_eq!(
        escaped.arena.strings.to_lossy_string(escaped_id),
        "line1\nline2"
    );

    let (wide, wide_expr) = parse_with_attached_source(r#""café\uD800""#);
    let wide_id = match &wide.arena.expr(wide_expr).kind {
        ExprKind::String(id) => *id,
        _ => panic!("expected wide string"),
    };
    let (_, ascii, utf16) = wide.arena.strings.storage_lens();
    assert!(ascii == 0 && utf16 > 0);
    assert!(!wide.arena.strings.is_well_formed(wide_id));

    let ascii_id = program
        .arena
        .strings
        .push_ascii(b"hello world")
        .expect("ascii string");
    let utf16_id = program
        .arena
        .strings
        .push_utf16(&[0x61, 0xE9])
        .expect("utf16 string");
    let same_utf16 = program
        .arena
        .strings
        .push_utf16(&[0x61, 0xE9])
        .expect("utf16 string");
    let strings = &program.arena.strings;
    assert!(strings.eq_str(string_id, ascii_id));
    assert!(strings.eq_str(utf16_id, same_utf16));
    assert!(!strings.eq_str(string_id, utf16_id));
    assert!(!strings.eq_str(ascii_id, utf16_id));

    let before = program.arena.strings.storage_lens();
    let mark = program.arena.mark();
    program
        .arena
        .strings
        .push_ascii(b"more")
        .expect("ascii string");
    program
        .arena
        .strings
        .push_utf16(&[0x61, 0x3B1])
        .expect("utf16 string");
    let after = program.arena.strings.storage_lens();
    assert!(after.0 > before.0 && after.1 > before.1 && after.2 > before.2);
    program.arena.rewind(mark);
    assert_eq!(program.arena.strings.storage_lens(), before);
}

#[test]
fn string_pool_eval_parity_matches_v8_for_source_escaped_template_and_regex() {
    let source = r#"const plain = "hello world";
const esc = "line1\nline2\t\"q\"";
const nonAscii = "café😀";
const tplPlain = `shader body 123`;
const tplEsc = `a\nb`;
const tag = (s, ...v) => [s[0], s.raw[0], v[0], s[1], s.raw[1]].join("|");
const tagged = tag`raw1${42}raw\n2`;
const rx = /abc\d+/g;
[
  plain,
  esc.length,
  nonAscii.length,
  tplPlain,
  tplEsc.length,
  tagged,
  rx.test("xabc9"),
  typeof plain === "string",
].join("::")"#;
    let mut engine = crate::Engine::new().expect("engine");
    let value = engine
        .realm_mut()
        .vm
        .eval_source_named_owned(&mut crate::DefaultHost, source.to_owned(), None)
        .expect("eval");
    let id = value.as_string().expect("string result");
    let result = engine.realm().vm.heap.strings.to_rust_string_lossy(id);
    assert_eq!(
        result,
        "hello world::15::6::shader body 123::3::raw1|raw1|42|raw\n2|raw\\n2::true::true"
    );
}

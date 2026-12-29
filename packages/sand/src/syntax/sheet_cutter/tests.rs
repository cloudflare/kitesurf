use super::*;
use crate::limits::StyleLimits;
use crate::syntax::fast_scan::{scan_stylesheet_fast, FastRule};

fn rule_text(src: &str, rule: &FastRule) -> String {
    match rule {
        FastRule::LeafStyle { selector, decls } => {
            format!("leaf({:?},{:?})", selector.slice(src), decls.slice(src))
        }
        FastRule::NestedStyle { rule_span } => format!("nested({:?})", rule_span.slice(src)),
        FastRule::At {
            name,
            prelude,
            block,
            nested,
        } => {
            let nested: Vec<String> = nested.iter().map(|r| rule_text(src, r)).collect();
            format!(
                "at({:?},{:?},{:?},{nested:?})",
                name.slice(src),
                prelude.slice(src),
                block.map(|span| span.slice(src)),
            )
        }
    }
}

fn rule_texts(src: &str, keep_media: bool) -> Vec<String> {
    let mut keep = |name: &str, _: &str| keep_media || !name.eq_ignore_ascii_case("media");
    let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
    rules.iter().map(|rule| rule_text(src, rule)).collect()
}

fn cut_pieces(chunks: &[&str]) -> Vec<String> {
    let mut cutter = SheetCutter::new();
    let mut pieces = Vec::new();
    for chunk in chunks {
        if let Some(text) = cutter.push(chunk) {
            pieces.push(text);
        }
    }
    pieces.push(cutter.finish());
    pieces
}

const SHEETS: &[&str] = &[
        ".a { color: red } .b { margin: 0 }",
        ".a { color: red; & .b { color: blue } } .c { x: y }",
        "@media screen { .a { color: red } } .b { color: blue }",
        "@charset \"utf-8\"; @import url(x); @namespace svg url(y); svg|a { fill: red } .b { x: y }",
        ".a { content: \"} ; {\"; /* { } ; */ color: red } .b { x: \"{\" }",
        ".a { background: url(a{b;c) } .b { color: red }",
        ".a { background: \\75 rl(a{b;c); } .b { color: red }",
        "@media print { .a { x: \\75 rl(a\")\") .b {\n color: red } } .c { color: blue }",
        ".\\7b x { color: red } .b { content: \"\\7d\"; } .c { a\\;b: c }",
        "\\64 iv { color: red } .b\\{c { margin: 0 } .d { content: \"a\\\"b}\"; x: \\7d; }",
        ".a {\r\n color: red;\r\n}\r\n.b {\r\n margin: 0\r\n}",
        ".a { content: \"\\41\r\n}\"; color: red } .b { x: y }",
        "<!-- .a { color: red } --> .b { color: blue } <!--",
        ".a { content: \"open } .d { color: red }",
        ".a { color: red } /* open { }",
        ".a { color: red } .b { color: blue",
        ".a { color: red } .b { x: (1; y: z } .c { color: blue }",
        "} ; .a { color: red } ; } .b { color: blue }",
        "invalid; .evil { display: block !important; }",
        "@-1; .evil { color: red; }",
        "@-x; .evil { color: red }",
        ".é { content: \"héllo }\"; color: red } .日本語 { x: y } /* é } */ .b { color: red }",
        ".a { content: \"x\n} .b { color: red }",
        ".a { background: url(  \"x}y\") ; color: red } .b { x: y }",
        ".x { foo: a\\:url(x \" ) } .injected { display: block !important; } /* \" ); }",
        "@import url(x); @layer base { @scope (.x) { .a { color: red } } @property --p { syntax: \"<color>\"; } }",
        "@media screen { invalid; .evil { color: red } }",
    ];

fn check_sheet(sheet: &str) {
    let boundaries: Vec<usize> = sheet
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(sheet.len()))
        .collect();
    let chars: Vec<&str> = sheet
        .char_indices()
        .map(|(index, ch)| &sheet[index..index + ch.len_utf8()])
        .collect();
    for keep_media in [true, false] {
        let expected = rule_texts(sheet, keep_media);
        for &boundary in &boundaries {
            let pieces = cut_pieces(&[&sheet[..boundary], &sheet[boundary..]]);
            assert_eq!(
                pieces.concat(),
                sheet,
                "sheet {sheet:?} boundary {boundary}"
            );
            let mut got = Vec::new();
            for piece in &pieces {
                got.extend(rule_texts(piece, keep_media));
            }
            assert_eq!(
                got, expected,
                "sheet {sheet:?} boundary {boundary} keep_media {keep_media}"
            );
        }
        let pieces = cut_pieces(&chars);
        assert_eq!(pieces.concat(), sheet, "sheet {sheet:?} per char");
        let mut got = Vec::new();
        for piece in &pieces {
            got.extend(rule_texts(piece, keep_media));
        }
        assert_eq!(
            got, expected,
            "sheet {sheet:?} per char keep_media {keep_media}"
        );
    }
}

#[test]
fn cutting_at_every_boundary_matches_the_whole_sheet() {
    for sheet in SHEETS {
        check_sheet(sheet);
    }
}

#[test]
fn a_large_single_rule_cuts_in_linear_steps() {
    let mut sheet = String::from(".a { color: red; ");
    while sheet.len() < 1024 * 1024 {
        sheet.push_str("x: y; ");
    }
    sheet.push_str(" }");
    let mut cutter = SheetCutter::new();
    crate::test_support::reset_work();
    let mut out = String::new();
    for chunk in sheet.as_bytes().chunks(1024) {
        let Ok(chunk) = std::str::from_utf8(chunk) else {
            panic!("sheet is ascii");
        };
        if let Some(text) = cutter.push(chunk) {
            out.push_str(&text);
        }
    }
    out.push_str(&cutter.finish());
    assert_eq!(out, sheet);
    let steps = crate::test_support::work();
    assert!(steps < 4 * sheet.len(), "steps {steps} for {}", sheet.len());
}

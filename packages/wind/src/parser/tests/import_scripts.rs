// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `importScripts` extractor tests mirrored from `packages/core/src/js/tests/import_scripts.rs`.

use super::urls;

#[test]
fn lists_literal_arguments_in_source_order() {
    assert_eq!(
        urls(r#"importScripts("a.js", 'b.js'); importScripts(`c.js`);"#),
        ["a.js", "b.js", "c.js"]
    );
    assert_eq!(
        urls(r#"self.importScripts("a.js"); globalThis.importScripts("b.js")"#),
        ["a.js", "b.js"]
    );
    assert_eq!(
        urls(r#"function load() { if (x) importScripts("lazy.js"); }"#),
        ["lazy.js"]
    );
}

#[test]
fn only_calls_named_import_scripts_count() {
    assert_eq!(
        urls(r#"myimportScripts("a.js"); importScripts(); x.importScripts2("b.js")"#),
        Vec::<String>::new()
    );
}

#[test]
fn stops_at_the_first_argument_that_is_not_a_literal() {
    assert_eq!(
        urls(r#"importScripts("a.js", base + "b.js", "c.js")"#),
        ["a.js"]
    );
    assert_eq!(
        urls(r#"importScripts(`${base}a.js`, "b.js")"#),
        Vec::<String>::new()
    );
    assert_eq!(urls(r#"importScripts(...list)"#), Vec::<String>::new());
}

#[test]
fn decodes_escapes_and_skips_comments() {
    assert_eq!(
        urls(
            r#"importScripts(/* lib */ "https:\/\/cdn\/x\u002ejs" // done
    )"#
        ),
        ["https://cdn/x.js"]
    );
    assert_eq!(urls("importScripts(`a\\x2ejs`)"), ["a.js"]);
    assert_eq!(
        urls("importScripts('\\x64.js', '\\u{65}.js', 'a\\\nb.js')"),
        ["d.js", "e.js", "ab.js"]
    );
}

#[test]
fn ignores_calls_in_comments_strings_and_regexes() {
    let source = r#"
        // importScripts("comment.js")
        /* importScripts("block.js") */
        const help = "call importScripts('string.js') first";
        const re = /importScripts("regex.js")/;
        const t = `importScripts("template.js")`;
        importScripts("real.js");
    "#;
    assert_eq!(urls(source), ["real.js"]);
}

#[test]
fn a_script_that_does_not_parse_gives_none() {
    assert_eq!(
        urls(r#"importScripts("a.js"); let let = 1;"#),
        Vec::<String>::new()
    );
}

#[test]
fn deep_nesting_gives_none_instead_of_overflowing() {
    for (open, close) in [("(", ")"), ("[", "]"), ("{", "}"), ("f(", ")"), ("!", "")] {
        let source = format!(
            "importScripts('a.js');{}1{}",
            open.repeat(100_000),
            close.repeat(100_000)
        );
        assert_eq!(urls(&source), Vec::<String>::new(), "{open}");
    }
    let shallow = format!("importScripts('a.js');{}1{}", "(".repeat(3), ")".repeat(3));
    assert_eq!(urls(&shallow), ["a.js"]);
}

#[test]
fn nesting_up_to_the_walk_limit_is_searched() {
    // Each sum adds one level, and the parser accepts long sums. The limits show the levels that
    // the code around the sum adds.
    for (open, close, limit) in [
        ("", "", 1020),
        ("var a = ", "", 1019),
        ("for (var a = ", ";;) {}", 1019),
        ("{", "}", 1018),
        ("switch (0) { case 0: ", "}", 1018),
        ("`${", "}`", 1018),
        ("f(", ")", 1018),
        ("({ a: ", "})", 1017),
        ("({ [", "]: 1 })", 1017),
        ("function f() { ", "}", 1017),
        ("class A { static { ", "} }", 1017),
    ] {
        let nested = |count: usize| {
            let sum = " + 1".repeat(count);
            urls(&format!("{open}importScripts('a.js'){sum}{close}"))
        };
        assert_eq!(nested(limit), ["a.js"], "{open} at the limit");
        assert_eq!(nested(limit + 1), Vec::<String>::new(), "{open} over it");
    }
}

#[test]
fn nested_calls_are_visited_in_source_order() {
    assert_eq!(
        urls(r#"importScripts("a.js", importScripts("b.js"));"#),
        ["a.js", "b.js"]
    );
    assert_eq!(
        urls(r#"function f() { return { m() { importScripts("m.js"); } }; }"#),
        ["m.js"]
    );
}

#[test]
fn only_simple_non_optional_property_access_matches() {
    assert_eq!(
        urls(r#"x?.importScripts("opt.js"); x["importScripts"]("computed.js");"#),
        Vec::<String>::new()
    );
    assert_eq!(
        urls(r#"({ m() { super.importScripts("super.js"); } });"#),
        Vec::<String>::new()
    );
    assert_eq!(
        urls(r#"importScripts(("paren.js"));"#),
        Vec::<String>::new()
    );
}

#[test]
fn template_literal_edge_cases() {
    assert_eq!(urls("importScripts(``)"), [""]);
    assert_eq!(urls("importScripts(`a${b}c`);"), Vec::<String>::new());
    assert_eq!(
        urls("const t = tag`importScripts(\"tagged.js\")`;"),
        Vec::<String>::new()
    );
    assert_eq!(urls("importScripts(`line\\\ncont.js`)"), ["linecont.js"]);
}

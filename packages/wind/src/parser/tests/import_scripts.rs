// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `importScripts` extractor tests mirrored from `packages/core/src/js/tests/import_scripts.rs`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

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
    for (open, close) in [("(", ")"), ("[", "]"), ("{", "}"), ("f(", ")")] {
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
fn nesting_within_the_stack_budget_is_searched() {
    let nested = |open: &str, close: &str, count: usize| {
        let bangs = "!".repeat(count);
        urls(&format!("{open}{bangs}importScripts('a.js'){close}"))
    };
    assert_eq!(nested("(", ")", 100), ["a.js"]);
    assert_eq!(nested("function f() { ", "}", 100), ["a.js"]);
    assert_eq!(nested("", "", 5000), ["a.js"]);
    assert_eq!(
        urls(&format!("importScripts('a.js');{}1", "1 ** ".repeat(5000))),
        ["a.js"]
    );
}

#[test]
fn deep_iterative_spines_are_searched_without_aborting() {
    let sum = format!("importScripts('a.js'){};", " + 1".repeat(1500));
    assert_eq!(urls(&sum), ["a.js"]);
    let ternary = format!("{}importScripts('a.js')", "x ? 1 : ".repeat(1500));
    assert_eq!(urls(&ternary), ["a.js"]);
    let member = format!("importScripts('a.js'){}", ".x".repeat(1500));
    assert_eq!(urls(&member), ["a.js"]);
    let call = format!("importScripts('a.js'){}", "()".repeat(1500));
    assert_eq!(urls(&call), ["a.js"]);
    let labels: String = (0..1500).map(|i| format!("l{i}: ")).collect();
    assert_eq!(urls(&format!("{labels}importScripts('a.js');")), ["a.js"]);
    let ifs = format!(
        "if (0) ;{} importScripts('a.js');",
        " else if (0) ;".repeat(1500)
    );
    assert_eq!(urls(&ifs), ["a.js"]);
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

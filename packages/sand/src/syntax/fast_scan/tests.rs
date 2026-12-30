use super::*;

#[test]
fn a_wrong_closer_in_a_deep_group_closes_nothing() {
    for depth in [63, 64, 65, 200] {
        let css = format!("{}]}}{} x", "(".repeat(depth), ")".repeat(depth));
        let end = skip_balanced(css.as_bytes(), 0, css.len(), b'(');
        assert_eq!(end, css.len() - 2, "depth {depth}");
    }
}

fn scan(src: &str) -> Vec<FastRule> {
    let mut keep = |_: &str, _: &str| true;
    scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep)
}

fn leaf(rule: &FastRule) -> (Span, Span) {
    match *rule {
        FastRule::LeafStyle { selector, decls } => (selector, decls),
        _ => panic!("not a leaf"),
    }
}

fn at(rule: &FastRule) -> (Span, Span, Option<Span>, &[FastRule]) {
    match rule {
        FastRule::At {
            name,
            prelude,
            block,
            nested,
        } => (*name, *prelude, *block, &nested[..]),
        _ => panic!("not an at-rule"),
    }
}

#[test]
fn leaf_rules_are_flat() {
    let src = ".a { color: red; } .b\\{c { margin: 0 }";
    let rules = scan(src);
    let (selector, decls) = leaf(&rules[0]);
    assert_eq!(selector.slice(src), ".a");
    assert_eq!(decls.slice(src), " color: red; ");
    assert_eq!(leaf(&rules[1]).0.slice(src), ".b\\{c");
}

#[test]
fn semicolons_inside_strings_and_groups_stay_in_decls() {
    let src = ".a { color: red; content: \"};\"; grid: [a] 1fr; } .b { x: (;) }";
    let rules = scan(src);
    let (selector, decls) = leaf(&rules[0]);
    assert_eq!(selector.slice(src), ".a");
    assert_eq!(
        decls.slice(src),
        " color: red; content: \"};\"; grid: [a] 1fr; "
    );
    assert_eq!(leaf(&rules[1]).1.slice(src), " x: (;) ");
}

#[test]
fn unterminated_quote_swallows_the_rest_of_the_sheet() {
    let src = ".c { content: \"open } .d { color: red }";
    let rules = scan(src);
    assert_eq!(rules.len(), 1);
    let (selector, decls) = leaf(&rules[0]);
    assert_eq!(selector.slice(src), ".c");
    assert_eq!(decls.slice(src), " content: \"open } .d { color: red }");
}

#[test]
fn false_media_block_is_skipped() {
    let src = "@media screen { .a { color: red } } .b { color: blue }";
    let mut keep = |name: &str, prelude: &str| {
        assert!((name, prelude) == ("media", "screen"));
        false
    };
    let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
    assert_eq!(leaf(&rules[0]).0.slice(src), ".b");
}

#[test]
fn nested_at_rules_recurse_only_rule_lists() {
    let src = "@import url(x); @layer base { @scope (.x) { .a { color: red } } \
                   @property --p { syntax: \"<color>\"; } }";
    let rules = scan(src);
    let (name, prelude, block, nested) = at(&rules[0]);
    assert_eq!((name.slice(src), prelude.slice(src)), ("import", "url(x)"));
    assert!(block.is_none() && nested.is_empty());
    let (name, _, _, layer) = at(&rules[1]);
    assert_eq!(name.slice(src), "layer");
    let (name, _, _, scope) = at(&layer[0]);
    assert_eq!(name.slice(src), "scope");
    assert!(matches!(scope[0], FastRule::LeafStyle { .. }));
    let (name, _, block, nested) = at(&layer[1]);
    assert_eq!(name.slice(src), "property");
    assert!(nested.is_empty());
    assert_eq!(block.map(|s| s.slice(src)), Some(" syntax: \"<color>\"; "));
}

#[test]
fn leading_escapes_strings_and_url_comments_keep_rules() {
    let escaped = scan("\\64 iv { color: red } .b { width: 1px }");
    assert_eq!(
        leaf(&escaped[0])
            .0
            .slice("\\64 iv { color: red } .b { width: 1px }"),
        "\\64 iv"
    );
    assert_eq!(
        leaf(&escaped[1])
            .0
            .slice("\\64 iv { color: red } .b { width: 1px }"),
        ".b"
    );
    let quoted = "\"bad\" div { color: red } div { width: 5px }";
    let rules = scan(quoted);
    assert_eq!(leaf(&rules[0]).0.slice(quoted), "\"bad\" div");
    let broken = ".a { content: \"x\n} .b { color: red }";
    let rules = scan(broken);
    assert_eq!(rules.len(), 2);
    assert_eq!(leaf(&rules[1]).0.slice(broken), ".b");
    let url = ".a { background: url(https://a.com/*b.png); } .b { color: red }";
    let rules = scan(url);
    assert_eq!(rules.len(), 2);
    assert_eq!(leaf(&rules[1]).0.slice(url), ".b");
}

#[test]
fn nesting_falls_back_and_strings_comments_are_ignored() {
    let src = ".a { color: red; & .b { color: blue } } .c { content: \"}\"; \
                   /* { } */ color: red } .d { @media x { color: red } }";
    let rules = scan(src);
    assert!(matches!(&rules[0], FastRule::NestedStyle { rule_span }
            if rule_span.slice(src).starts_with(".a {") && rule_span.slice(src).ends_with("} }")));
    let (selector, decls) = leaf(&rules[1]);
    assert_eq!(selector.slice(src), ".c");
    assert_eq!(decls.slice(src), " content: \"}\"; /* { } */ color: red ");
    assert!(matches!(rules[2], FastRule::NestedStyle { .. }));
}

#[test]
fn hash_url_does_not_escape_false_at_rule() {
    let src = "@media print { .a { x: #url(a\")\") .b {\n color: red } } .c { color: blue }";
    let mut keep = |_: &str, _: &str| false;
    let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
    assert!(rules.is_empty());
}

#[test]
fn escaped_url_ident_matches_tokenizer() {
    let src = "@media print { .a { x: \\75 rl(a\")\") .b {\n color: red } } .c { color: blue }";
    let mut keep = |_: &str, _: &str| false;
    let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
    assert_eq!(rules.len(), 1);
    assert_eq!(leaf(&rules[0]).0.slice(src), ".c");
}

#[test]
fn unquoted_url_and_top_level_rule_stay_exact() {
    let src = "@media print { .a { x: url(a\\)b) } } .c { color: blue }";
    let mut keep = |_: &str, _: &str| false;
    let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
    assert_eq!(rules.len(), 1);
    assert_eq!(leaf(&rules[0]).0.slice(src), ".c");
}

#[test]
fn backslash_newline_is_not_a_valid_escape() {
    let bytes = b"\\\n";
    assert!(!is_valid_escape(bytes, 0, bytes.len()));
    assert_eq!(scan_ident(b"a\\\nb", 0, 4), 1);
    assert_eq!(skip_opaque(b"\\\nb", 0, 3), Some(1));
    let src = ".a { x: \\\n} .b { color: red }";
    let rules = scan(src);
    assert_eq!(rules.len(), 2);
    assert_eq!(leaf(&rules[1]).0.slice(src), ".b");
}

fn stops_of(table: &[u8; 256]) -> Vec<u8> {
    (0..=255u8).filter(|&b| table[b as usize] != 0).collect()
}

fn assert_stops(table: &[u8; 256], expected: &[u8]) {
    let mut want = expected.to_vec();
    want.sort_unstable();
    assert_eq!(stops_of(table), want);
}

#[test]
fn swar_stop_bytes_match_the_class_tables() {
    assert_stops(&SPECIAL, b"{};([\"'/\\");
    assert_stops(&BALANCED, b"()[]{}\"'/\\");
    assert_stops(&STAR_STOPS, b"*");
    assert_stops(&DQUOTE_STOPS, b"\"\\\n\r\x0c");
    assert_stops(&SQUOTE_STOPS, b"'\\\n\r\x0c");
}

#[test]
fn long_plain_runs_stay_exact() {
    let src = ".a { background-color: rgba(1, 2, 3, 0.5); content: \"abcdefghij\"; } \
                   .b { margin: 0 }";
    let rules = scan(src);
    assert_eq!(rules.len(), 2);
    let (selector, decls) = leaf(&rules[0]);
    assert_eq!(selector.slice(src), ".a");
    assert_eq!(
        decls.slice(src),
        " background-color: rgba(1, 2, 3, 0.5); content: \"abcdefghij\"; "
    );
    assert_eq!(leaf(&rules[1]).1.slice(src), " margin: 0 ");
}

#[test]
fn string_hex_escape_newline_terminator_matches_tokenizer() {
    let limits = StyleLimits::default();
    for src in ["\"\\41\nx\"", "\"\\41\r\nx\"", "\"plain\""] {
        let tokens = crate::syntax::tokenize(src, &limits);
        let token_end = tokens[0].span.end as usize;
        let scan_end = skip_opaque(src.as_bytes(), 0, src.len()).unwrap_or(0);
        assert_eq!(scan_end, token_end, "src: {src:?}");
    }
    let src = ".a { content: \"\\41\n}\"; color: red }";
    let rules = scan(src);
    assert!(leaf(&rules[0]).1.slice(src).contains("color: red"));
}

#[test]
fn escaped_non_ident_before_url_does_not_break_string() {
    let src = r#".x { foo: a\:url(x " ) } .injected { display: block !important; } /* " ); }"#;
    let rules = scan(src);
    assert_eq!(rules.len(), 1, "string contents must not emit a rule");
    assert_eq!(leaf(&rules[0]).0.slice(src), ".x");
    assert_eq!(unquoted_url_end(b"a\\:url(", 6, 7), None);
    assert_eq!(unquoted_url_end(b"a\\\\:url(", 7, 8), Some(8));
    assert_eq!(unquoted_url_end(b"url(", 3, 4), Some(4));
}

#[test]
fn semicolon_does_not_split_qualified_rule_preludes() {
    let src = "invalid; .evil { display: block !important; }";
    let rules = scan(src);
    assert_eq!(rules.len(), 1);
    assert_eq!(leaf(&rules[0]).0.slice(src), "invalid; .evil");
    let media = "@media screen { invalid; .evil { color: red } }";
    let rules = scan(media);
    let (_, _, _, nested) = at(&rules[0]);
    assert_eq!(nested.len(), 1);
    assert_eq!(leaf(&nested[0]).0.slice(media), "invalid; .evil");
    let rules = scan("@import url(x); .a { color: red }");
    assert_eq!(rules.len(), 2);
    assert!(at(&rules[0]).2.is_none());
}

#[test]
fn at_number_does_not_split_following_rule() {
    let src = "@-1; .evil { color: red; }";
    let rules = scan(src);
    assert_eq!(rules.len(), 1);
    assert_eq!(leaf(&rules[0]).0.slice(src), "@-1; .evil");
    let sheet = crate::syntax::parser::parse_stylesheet(src, &StyleLimits::default());
    assert_eq!(sheet.rules.len(), 1);
    let dashed = "@-x; .evil { color: red }";
    let rules = scan(dashed);
    assert_eq!(rules.len(), 2);
    assert_eq!(at(&rules[0]).0.slice(dashed), "-x");
}
#[test]
fn scope_bare_declaration_does_not_eat_next_rule() {
    let src = "@scope (.card) { color: red; .child { color: blue; } }";
    let rules = scan(src);
    let (name, _, _, nested) = at(&rules[0]);
    assert_eq!(name.slice(src), "scope");
    assert_eq!(nested.len(), 2);
    assert!(matches!(&nested[0], FastRule::LeafStyle { selector, .. } if selector.is_empty()));
    assert!(
        matches!(&nested[1], FastRule::LeafStyle { selector, .. } if selector.slice(src) == ".child")
    );
}

#[test]
fn unclosed_group_does_not_strip_important() {
    let scan = |src: &[u8]| scan_declaration(src, 0, src.len(), false);
    assert!(!scan(b"--x: (!important").important);
    assert!(scan(b"--x: !important").important);
    assert!(scan(b"color: red!imp\\6frtant").important);
    assert!(!scan(b"color: red!imp\\6frtantx").important);
}

use super::*;
use crate::dom::DefaultMediaEnv;
use crate::selectors::RightmostKeyRef;

fn pending(name: &str, value: &str) -> (Vec<IndexedDecl>, String) {
    let limits = StyleLimits::default();
    let mut out = Vec::new();
    let mut names = Vec::new();
    let mut arena = String::new();
    let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
    expand_raw_decl(name, value, false, &limits, &mut out, &mut sink);
    (out, arena)
}

/// Declaration fields with each value text resolved from its arena.
fn decl_views(
    decls: &[IndexedDecl],
    arena: &str,
) -> Vec<(PropertyId, String, bool, Option<ShorthandId>, CompiledValue)> {
    decls
        .iter()
        .map(|decl| {
            let value = decl.value.get(arena).unwrap_or("").to_owned();
            (
                decl.property,
                value,
                decl.important,
                decl.pending_shorthand,
                decl.compiled,
            )
        })
        .collect()
}

fn rule_rank(index: &RuleIndex, rule: usize) -> u16 {
    index.layer_rank(index.rule_meta[rule].layer)
}

fn index_for(css: &str) -> RuleIndex {
    build_rule_index(
        "",
        &[css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    )
}

fn lazy_decls(index: &RuleIndex, raw: (u16, u32, u32)) -> String {
    let limits = StyleLimits::default();
    let mut scratch = Vec::new();
    let mut out = Vec::new();
    let mut names = Vec::new();
    let mut arena = String::new();
    let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
    index.compile_lazy_decls(raw, &limits, &mut scratch, &mut out, &mut sink);
    let names: Vec<&str> = names
        .iter()
        .map(|span| span.get(&arena).unwrap_or(""))
        .collect();
    format!("{:?} / {names:?}", decl_views(&out, &arena))
}

#[test]
fn flatten_flat_preserves_strings() {
    let mut out = String::new();
    flatten_flat(".card", r#"[href*="a&b"]"#, &mut out);
    assert_eq!(out, r#".card [href*="a&b"]"#);
    flatten_flat(".card", r#"& [href*="a&b"]"#, &mut out);
    assert_eq!(out, r#".card [href*="a&b"]"#);
    flatten_flat(".card", r#".a\&b"#, &mut out);
    assert_eq!(out, r#".card .a\&b"#);
    flatten_flat(".card", "&:hover", &mut out);
    assert_eq!(out, ".card:hover");
}

#[test]
fn lazy_decls_reuse_the_token_buffer() {
    let css = ".a { content: \"a;b\"; width: calc(1px + 2px) } .b { color: rgb(1, 2, 3) }";
    let index = index_for(css);
    let raws: Vec<(u16, u32, u32)> = index
        .rule_meta
        .iter()
        .filter_map(|meta| meta.raw_decl())
        .collect();
    assert_eq!(raws.len(), 2);
    let first = lazy_decls(&index, raws[0]);
    let second = lazy_decls(&index, raws[1]);
    assert!(first.contains("Content") && second.contains("Color"));
    assert_eq!(lazy_decls(&index, raws[0]), first);
    assert_eq!(lazy_decls(&index, raws[1]), second);
}

#[test]
fn fast_declarations_match_parser() {
    let src = "color: red !important; margin: 10px 20px; --x: 1; display: flex ! IMPORTANT ;";
    let limits = StyleLimits::default();
    let (mut fast, mut t, mut slow) = (Vec::new(), Vec::new(), Vec::new());
    let (mut fa, mut fb) = (Vec::new(), Vec::new());
    let (mut ra, mut rb) = (String::new(), String::new());
    let mut tokens = Vec::new();
    let mut a = CustomNameSink::new(&mut fa, 0, &mut ra);
    let mut b = CustomNameSink::new(&mut fb, 0, &mut rb);
    parse_declarations_fast(
        src,
        &limits,
        &mut tokens,
        &mut t,
        &mut fast,
        &mut a,
        Context::default(),
    );
    for decl in crate::syntax::parse_declaration_list(src, &limits) {
        let name = decl.name_span.slice(src);
        let value = decl.value_span.slice(src);
        let important = decl.important;
        expand_raw_decl_into(
            name,
            value,
            important,
            &limits,
            &mut t,
            &mut slow,
            &mut b,
            Context::default(),
        );
    }
    assert_eq!(decl_views(&fast, &ra), decl_views(&slow, &rb));
}

fn declarations_fast(src: &str) -> (Vec<IndexedDecl>, String) {
    let limits = StyleLimits::default();
    let mut tokens = Vec::new();
    let mut tmp = Vec::new();
    let mut out = Vec::new();
    let mut names = Vec::new();
    let mut arena = String::new();
    let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
    parse_declarations_fast(
        src,
        &limits,
        &mut tokens,
        &mut tmp,
        &mut out,
        &mut sink,
        Context::default(),
    );
    (out, arena)
}

#[test]
fn full_parser_fallback_keeps_each_custom_name_once() {
    let limits = StyleLimits::default();
    let (mut tmp, mut out, mut names) = (Vec::new(), Vec::new(), Vec::new());
    let mut arena = String::new();
    let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
    let src = "--a: 1; --b: 2; width: calc(1px + 2px)";
    let mut tokens = Vec::new();
    parse_declarations_fast(
        src,
        &limits,
        &mut tokens,
        &mut tmp,
        &mut out,
        &mut sink,
        Context::default(),
    );
    let ids: Vec<u32> = out.iter().take(2).map(|decl| decl.custom_id).collect();
    assert_eq!(ids, [0, 1]);
    let resolved: Vec<&str> = names
        .iter()
        .map(|span| span.get(&arena).unwrap_or(""))
        .collect();
    assert_eq!(resolved, ["--a", "--b"]);
    assert_eq!(out[0].value.get(&arena), Some("1"));
    assert_eq!(out[1].value.get(&arena), Some("2"));
}

#[test]
fn fast_declarations_roll_back_on_late_fallback_byte() {
    let src = "color: red; filter: blur(2px); display: flex";
    let (decls, arena) = declarations_fast(src);
    let properties: Vec<PropertyId> = decls.iter().map(|decl| decl.property).collect();
    assert_eq!(properties[0], PropertyId::Color);
    assert_eq!(properties[1], PropertyId::Filter);
    assert_eq!(properties[2], PropertyId::Display);
    assert_eq!(decls[0].value.get(&arena), Some(""));
    assert_eq!(decls[1].value.get(&arena), Some("blur(2px)"));
    assert_eq!(decls[2].value.get(&arena), Some(""));
}

#[test]
fn fast_declarations_match_parser_on_damaged_blocks() {
    let limits = StyleLimits::default();
    for src in [
        ";;color:red;;",
        "color red; display: flex",
        "a:b:c; x:;",
        "margin: 1px; ; padding: 2px",
        "color: red !important; display: flex",
        "color: red ! important; --a: 1 !  IMPORTANT ; --b:2",
    ] {
        let (fast, fast_arena) = declarations_fast(src);
        let mut tmp = Vec::new();
        let mut slow = Vec::new();
        let mut names = Vec::new();
        let mut slow_arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 0, &mut slow_arena);
        for decl in crate::syntax::parse_declaration_list(src, &limits) {
            let name = decl.name_span.slice(src);
            let value = decl.value_span.slice(src);
            let important = decl.important;
            expand_raw_decl_into(
                name,
                value,
                important,
                &limits,
                &mut tmp,
                &mut slow,
                &mut sink,
                Context::default(),
            );
        }
        assert_eq!(
            decl_views(&fast, &fast_arena),
            decl_views(&slow, &slow_arena),
            "source: {src:?}"
        );
    }
}

#[test]
fn contains_substitution_matches_window_scan() {
    fn reference(value: &str) -> bool {
        let lower = value.to_ascii_lowercase();
        let named = |name: &str| {
            lower.match_indices(name).any(|(at, _)| {
                let before = lower[..at].chars().next_back();
                !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            })
        };
        named("var(") || named("env(")
    }
    let cases = [
        "",
        "a",
        "var",
        "var(",
        "VAR(--x)",
        "env(safe-area-inset-top)",
        "ENV(x)",
        "calc(1px + var(--w))",
        "((var(x))",
        "((((((((",
        "12345678var(x)",
        "1234567890123456VAR(--y)",
        "1234567890123456789012345678901234567890env(z)",
        "1234567890123456789012345678901234567890envz",
        "color: red; background: url(x.png)",
        "content: \"vär(--x)\"",
        "日本語var(--x)",
        "日本語テキストのみ",
        "-var(--x)",
        "--env(x)",
        "1px -var(--x) var(--y)",
        "calc(1px -var(--x))",
        "varx(1) envx(2) foo(var(--a), env(--b))",
        "((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((",
    ];
    for case in cases {
        assert_eq!(
            contains_substitution(case),
            reference(case),
            "case: {case:?}"
        );
    }
    let mut buf = String::new();
    for len in 0..80 {
        for prefix in ["", "v", "va", "var", "e", "en", "env", "x"] {
            buf.clear();
            buf.push_str(&"z".repeat(len));
            buf.push_str(prefix);
            buf.push('(');
            assert_eq!(contains_substitution(&buf), reference(&buf), "len: {len}");
        }
    }
}

#[test]
fn contains_substitution_handles_escaped_names() {
    assert!(contains_substitution("v\\61 r(--x)"));
    assert!(contains_substitution("a\\74 tr(x)"));
    assert!(!contains_substitution("c\\61 lc(1px)"));
}

#[test]
fn border_normal_expansion_collapses_border_image() {
    let (decls, _) = pending("border", "1px solid red");
    assert_eq!(decls.len(), 12);
    assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
    assert!(decls[0].border_image_reset);
    assert!(decls[1..].iter().all(|decl| !decl.border_image_reset));
    assert!(decls
        .iter()
        .all(|decl| !BORDER_IMAGE_RESETS.contains(&decl.property)));
    let (wide, _) = pending("border", "inherit");
    assert_eq!(wide.len(), 17);
    assert!(wide.iter().all(|decl| !decl.border_image_reset));
}

#[test]
fn pending_substitution_shorthand_expands_to_longhands() {
    let (decls, arena) = pending("border", "var(--b)");
    assert_eq!(decls.len(), 12);
    assert!(decls[0].border_image_reset);
    assert!(decls[1..].iter().all(|decl| !decl.border_image_reset));
    for decl in &decls {
        assert_eq!(decl.value.get(&arena), Some("var(--b)"));
        assert_eq!(decl.pending_shorthand, Some(ShorthandId::Border));
        assert_eq!(decl.custom_id, 0);
    }
    assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
    assert!(decls
        .iter()
        .all(|decl| decl.property != PropertyId::BorderImageSource));
    let (top, _) = pending("border-top", "var(--w) solid var(--c)");
    assert_eq!(top.len(), 3);
    assert!(!top
        .iter()
        .any(|decl| decl.property == PropertyId::BorderImageSource));
    let (env, env_arena) = pending("margin", "ENV(safe-area-inset-top)");
    assert_eq!(env.len(), 4);
    assert_eq!(env[0].pending_shorthand, Some(ShorthandId::Margin));
    assert_eq!(
        env[0].value.get(&env_arena),
        Some("ENV(safe-area-inset-top)")
    );
    let (margin, margin_arena) = pending("margin", "var(--m)");
    assert_eq!(margin.len(), 4);
    assert_eq!(margin_arena.len(), "var(--m)".len());
    for decl in &margin {
        assert_eq!(decl.value, margin[0].value);
        assert_eq!(decl.value.get(&margin_arena), Some("var(--m)"));
        assert_eq!(decl.pending_shorthand, Some(ShorthandId::Margin));
    }
    let (normal, normal_arena) = pending("margin", "1px");
    assert_eq!(normal.len(), 4);
    assert_eq!(normal[0].pending_shorthand, None);
    assert_eq!(normal[0].value.get(&normal_arena), Some(""));
    let (custom, custom_arena) = pending("--x", "var(--y)");
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].property, PropertyId::Custom);
    assert_eq!(custom[0].pending_shorthand, None);
    assert_eq!(custom[0].value.get(&custom_arena), Some("var(--y)"));
}

#[test]
fn custom_decl_ids_index_the_name_table() {
    let limits = StyleLimits::default();
    let (mut names, mut decls, mut tmp) = (Vec::new(), Vec::new(), Vec::new());
    let mut arena = String::new();
    let mut sink = CustomNameSink::new(&mut names, 1, &mut arena);
    expand_raw_decl_into(
        "--a",
        "1",
        false,
        &limits,
        &mut tmp,
        &mut decls,
        &mut sink,
        Context::default(),
    );
    expand_raw_decl_into(
        "--b",
        "2",
        false,
        &limits,
        &mut tmp,
        &mut decls,
        &mut sink,
        Context::default(),
    );
    let resolved: Vec<&str> = names
        .iter()
        .map(|span| span.get(&arena).unwrap_or(""))
        .collect();
    assert_eq!(resolved, ["--a", "--b"]);
    assert_eq!((decls[0].custom_id, decls[1].custom_id), (1, 2));
    assert_eq!(decls[0].value.get(&arena), Some("1"));
    assert_eq!(decls[1].value.get(&arena), Some("2"));
    let mut eager_arena = String::new();
    let eager = [push_text(&mut eager_arena, "--zero").expect("arena has room")];
    let tables = CustomNames {
        eager: &eager,
        lazy: &names,
        eager_arena: &eager_arena,
        lazy_arena: &arena,
    };
    assert_eq!(tables.get(0), Some("--zero"));
    assert_eq!(tables.get(1), Some("--a"));
    assert_eq!(tables.get(2), Some("--b"));
    assert_eq!(tables.get(3), None);
    // A span outside its arena resolves to no name rather than wrong text.
    let stale = CustomNames {
        eager: &eager,
        lazy: &names,
        eager_arena: "",
        lazy_arena: "",
    };
    assert_eq!(stale.get(0), None);
    assert_eq!(stale.get(1), None);
}

#[test]
fn decl_block_content_keyword_detection() {
    let css = "box-sizing: content-box; align-content: center; width: fit-content;";
    assert!(!decl_block_may_have_content(css));
    assert!(decl_block_may_have_content("color: red; content: \"\";"));
    assert!(decl_block_may_have_content("CONTENT : none"));
    assert!(decl_block_may_have_content("content/*c*/: \"hi\""));
    assert!(decl_block_may_have_content("c\\6f ntent: \"hi\""));
    assert!(decl_block_may_have_content("\x0ccontent: \"hi\""));
}

#[test]
fn scope_comments_relative_limits_and_implicit_root() {
    let index = index_for(
        "@scope (.w)/**/to (.b, > .c) { p { color: red } } @scope to (.stop) { p { color: red } }",
    );
    assert_eq!(index.scopes.len(), 2);
    assert!(index.scopes[0].limit.is_some());
    assert!(index.scopes[1].limit.is_some());
}

#[test]
fn scope_missing_limit_still_applies_without_limit() {
    use crate::dom::{DomView, TestDom};
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = dom.create_element("div");
    dom.set_attr(card, "class", "card");
    dom.append_child(root, card);
    let presence = crate::selectors::scan_doc_presence(&dom);
    let css = "@scope (.card) to (.stop) { p { color: red } }";
    let index = build_rule_index_with_presence(
        "",
        &[css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
        Some(&presence),
        false,
        None,
    );
    assert_eq!(index.scopes.len(), 1);
    assert!(index.scopes[0].limit.is_none());
    let invalid = "@scope (.card) to (p >) { p { color: red } }";
    let index = build_rule_index_with_presence(
        "",
        &[invalid],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
        Some(&presence),
        false,
        None,
    );
    assert!(index.scopes.is_empty());
    for prelude in [
        "@scope (.card) to (> .stop) { p { color: red } }",
        "@scope (.card) to (+ .stop) { p { color: red } }",
        "@scope (.card) to (~ .stop) { p { color: red } }",
    ] {
        let index = build_rule_index(
            "",
            &[prelude],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert_eq!(index.scopes.len(), 1);
        assert!(index.scopes[0].limit.is_some());
    }
    let bad = "@scope (.card) to (>) { p { color: red } }";
    let index = build_rule_index(
        "",
        &[bad],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    );
    assert!(index.scopes.is_empty());
}

#[test]
fn scope_matcher_stores_only_prelude_atoms() {
    let measure = |n_layers: usize, n_scopes: usize| -> usize {
        let mut css = String::from("@layer ");
        for i in 0..n_layers {
            if i > 0 {
                css.push(',');
            }
            css.push_str(&format!("l{i}"));
        }
        css.push(';');
        for _ in 0..n_scopes {
            css.push_str("@scope (x) to (x) { x { color: red } }");
        }
        let index = build_rule_index(
            "",
            &[&css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        index
            .scopes
            .iter()
            .map(|scope| {
                let limit = scope
                    .limit_matcher
                    .as_ref()
                    .map_or(0, |matcher| matcher.simple_atom_flags.len());
                scope.root_matcher.simple_atom_flags.len() + limit
            })
            .sum()
    };
    let mem1 = measure(500, 200);
    let mem2 = measure(1000, 400);
    assert_eq!(mem1, 400);
    assert!(mem2 <= mem1 * 3, "entries=({mem1},{mem2})");
}

#[test]
fn scope_matcher_simple_atoms_match_tags_ids_and_classes() {
    use crate::dom::TestDom;
    let index = index_for("@scope (.Root) to (#limit) { p { color: red } }");
    let scope = &index.scopes[0];
    let mut dom = TestDom::new();
    let el = dom.create_element("div");
    dom.set_attr(el, "class", "root");
    dom.set_attr(el, "id", "LIMIT");
    dom.append_child(dom.root(), el);
    let matches = |index: &RuleIndex, dom: &TestDom, node, matcher: &_, quirks| {
        let mut cache = MatchCache::default();
        index.matches_scope_matcher(dom, node, matcher, quirks, &mut cache)
    };
    assert!(!matches(&index, &dom, el, &scope.root_matcher, false));
    assert!(matches(&index, &dom, el, &scope.root_matcher, true));
    let limit = scope.limit_matcher.as_ref().expect("limit matcher");
    assert!(!matches(&index, &dom, el, limit, false));
    assert!(matches(&index, &dom, el, limit, true));
    let tag_index = index_for("@scope (x) { p { color: red } }");
    let mut tag_dom = TestDom::new();
    let x = tag_dom.create_element("X");
    tag_dom.append_child(tag_dom.root(), x);
    let matcher = &tag_index.scopes[0].root_matcher;
    assert!(matches(&tag_index, &tag_dom, x, matcher, false));
}

#[test]
fn nested_at_property_rules_register() {
    let index = index_for(
            "@layer q { @supports (display: grid) { @property --z { syntax: \"<color>\"; inherits: false; initial-value: red } } }",
        );
    assert!(index.properties.iter().any(|reg| reg.name == "--z"));
}

#[test]
fn property_rules_register_once_per_sheet_with_last_wins() {
    use crate::cssom::{PropertySyntax, SyntaxType};
    let css = "@property --a { syntax: \"<color>\"; inherits: false; initial-value: red } \
                   @property --b { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                   @property --a { syntax: \"<length>\"; inherits: true; initial-value: 2px }";
    let index = index_for(css);
    assert_eq!(index.properties.iter().count(), 2);
    let a = index.properties.get("--a").expect("--a registered");
    assert_eq!(a.syntax, PropertySyntax::Simple(SyntaxType::Length));
    assert!(a.inherits);
    assert!(index.properties.get("--b").is_some());
}

#[test]
fn nested_layers_rank_before_parent_and_later_siblings() {
    let css = "@layer a, b; @layer a { @layer s { div { color: red } } } \
                   @layer b { div { color: blue } }";
    let index = index_for(css);
    assert_eq!(index.rules.len(), 2);
    assert!(rule_rank(&index, 0) < rule_rank(&index, 1));
    let nested = index_for("@layer a { @layer s { div { color: red } } div { color: blue } }");
    assert_eq!(nested.rules.len(), 2);
    assert!(rule_rank(&nested, 0) < rule_rank(&nested, 1));
    let sibling = index_for("@layer a { div { color: blue } } @layer b { div { color: red } }");
    assert_eq!(sibling.rules.len(), 2);
    assert!(rule_rank(&sibling, 0) < rule_rank(&sibling, 1));
}

#[test]
fn csr_buckets_answer_element_lookups() {
    let css = "#main { color: red } .box { color: blue } .box { color: green } DIV { width: 1px } * { opacity: 1 } [data-x] { height: 2px }";
    let index = build_rule_index(
        "",
        &[css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    );
    assert_eq!(index.rules_for_id("main").len(), 1);
    assert_eq!(index.rules_for_class("box").len(), 2);
    assert_eq!(index.rules_for_tag("div").len(), 1);
    assert!(index.rules_for_tag("DIV").is_empty());
    assert!(index.rules_for_id("missing").is_empty());
    assert!(index.rules_for_class("missing").is_empty());
    assert!(index.rules_for_tag("missing").is_empty());
    assert_eq!(index.universal_rules().len(), 1);
    assert_eq!(index.normal.by_attr.len(), 1);
    let first = index.rules_for_class("box")[0] as usize;
    let second = index.rules_for_class("box")[1] as usize;
    assert!(first < second);
    assert_eq!(
        index.rules[first].selector.rightmost_key(),
        RightmostKeyRef::Class("box")
    );
}

#[test]
fn bucket_ranges_lookups_verify_case_and_attrs() {
    let css = ".Box { color: red } .box { color: blue } [data-x] { width: 1px }";
    let index = index_for(css);
    assert_eq!(index.rules_for_class("Box").len(), 1);
    assert_eq!(index.rules_for_class("box").len(), 1);
    assert!(index.rules_for_class("BOX").is_empty());
    assert_eq!(index.rules_for_attr("data-x").len(), 1);
    assert!(index.rules_for_attr("DATA-X").is_empty());
    assert!(index.rules_for_attr("missing").is_empty());
    assert_eq!(index.rule_filters.len(), index.rules.len());
}

#[test]
fn rule_filters_flag_trivial_ancestor_container_and_scope() {
    let css = ".a { color: red } .a .b { color: blue } \
                   @container (width > 1px) { .c { color: green } } \
                   @scope (.s) { .d { color: black } }";
    let index = index_for(css);
    let filters = &index.rule_filters;
    assert_eq!(filters.len(), 4);
    assert_ne!(filters[0].flags & RuleFilter::TRIVIAL, 0);
    assert_eq!(filters[0].flags & RuleFilter::ANCESTOR, 0);
    assert_ne!(filters[1].flags & RuleFilter::ANCESTOR, 0);
    assert_ne!(filters[2].flags & RuleFilter::CONTAINER, 0);
    assert_ne!(filters[3].flags & RuleFilter::SCOPED, 0);
}

#[test]
fn build_rule_index_collects_features_and_properties() {
    let css = ".open .panel { color: red } \
                   @property --accent { syntax: \"<color>\"; inherits: false; initial-value: red; }";
    let mut index = build_rule_index(
        "",
        &[css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    );
    let open = index.feature_set().scope_for_class("open");
    assert!(open.descendants);
    assert_eq!(
        index.feature_set().scope_for_class("missing"),
        crate::selectors::InvalidationScope::default()
    );
    let accent = index.properties.get("--accent");
    assert!(accent.is_some());
    assert!(!index.properties.is_empty());
    index.release_invalidation();
    assert!(!index.feature_set().scope_for_class("open").descendants);
}

#[test]
fn class_shared_by_many_rules_does_not_collect_them() {
    let css: String = (0..50)
        .map(|i| format!(".dir.c{i} {{ top: {i}px }} .c{i}.dir::before {{ top: 0 }}"))
        .collect();
    let css = format!(".dir {{ left: 0 }} {css} #x.dir.c1 {{ left: 0 }}");
    let index = build_rule_index(
        "",
        &[&css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    );
    assert_eq!(index.rules_for_class("dir").len(), 1);
    for i in 0..50 {
        assert_eq!(index.rules_for_class(&format!("c{i}")).len(), 1, "c{i}");
    }
    let before = &index.pseudo_buckets[0];
    assert!(before.rules_for_class(&index.atoms, "dir").len() <= 1);
}

#[test]
fn root_and_host_selectors_use_root_bucket() {
    let css = ":root{color:red} :host{color:red} :is(:root,:root){color:red} \
                   .box{color:red} :root .box{color:red}";
    let index = index_for(css);
    assert_eq!(index.normal.root_rules.len(), 3);
    assert!(index.universal_rules().is_empty());
    assert_eq!(index.rules_for_class("box").len(), 2);
}

#[test]
fn structural_ancestor_keys_are_exact() {
    let css = ".anc :nth-child(2) { color: red } #wrap :first-of-type { color: blue }";
    let index = index_for(css);
    assert!(index.has_structural_ancestor_exact);
    assert!(index.is_structural_ancestor_class("anc"));
    assert!(!index.is_structural_ancestor_class("missing"));
    assert!(index.is_structural_ancestor_id("wrap"));
    assert!(index.structural_ancestor_masks.is_empty());
}

#[test]
fn structural_parent_keys_are_direct_child_only() {
    let css = ".space-y-4 > :not([hidden]) ~ :not([hidden]) { color: red } \
                   .anc :nth-child(2) { color: blue }";
    let index = index_for(css);
    assert!(index.has_structural_parent_exact);
    assert!(index.is_structural_parent_class("space-y-4"));
    assert!(!index.is_structural_parent_class("anc"));
    assert!(!index.is_structural_parent_class("missing"));
    assert!(index.has_structural_ancestor_exact);
    assert!(index.is_structural_ancestor_class("anc"));
    assert!(!index.is_structural_ancestor_class("space-y-4"));
}

#[test]
fn non_rightmost_structural_is_tracked() {
    let rightmost = index_for(".anc :nth-child(2) { color: red }");
    assert!(!rightmost.has_non_rightmost_structural);
    let nested = index_for(".anc:nth-child(2) ~ .panel { color: red }");
    assert!(nested.has_non_rightmost_structural);
}

#[test]
fn trivial_nth_child_pseudos_are_not_hard() {
    let css = ".first :nth-child(1){color:red} .taut :nth-child(n+1){color:red} \
                   .even :nth-child(2){color:red}";
    let index = index_for(css);
    assert!(index.has_universal_pos_pseudo);
    assert!(!index.is_structural_ancestor_class("first"));
    assert!(!index.is_structural_ancestor_class("taut"));
    assert!(index.is_structural_ancestor_class("even"));
}

#[test]
fn bucket_ranges_keep_rule_order_and_multi_key_pushes() {
    let css = ".box{color:red} .box{color:blue} .box .box{color:green} \
                   .box.box{color:black} .box{color:white} \
                   :is(.a, .b){width:1px} .b{height:2px}";
    let index = index_for(css);
    assert_eq!(index.rules_for_class("box").to_vec(), [0, 1, 2, 3, 4]);
    assert_eq!(index.rules_for_class("a").to_vec(), [5]);
    assert_eq!(index.rules_for_class("b").to_vec(), [5, 6]);
    assert!(index.rules_for_class("missing").is_empty());
    assert!(index.rules_for_attr("box").is_empty());
}

#[test]
fn attributes_with_many_tests_share_by_value() {
    let mut css = String::from("[data-j]{color:red} ");
    for value in 0..200 {
        css.push_str(&format!("[data-k=\"v{value}\"] {{ color: red }} "));
    }
    let index = index_for(&css);
    assert!(index.attr_key_hashed);
    assert_eq!(index.attr_predicates.len(), MAX_TESTS_PER_ATTR + 1);
    let by_value = |name: &str| index.attr_tests_for_name(name).map(|tests| tests.by_value);
    assert_eq!(by_value("data-k"), Some(true));
    assert_eq!(by_value("DATA-J"), Some(false));
    assert_eq!(by_value("data-x"), None);
    let index = index_for("[data-a=\"1\"]{color:red} [data-b*=\"foo\" i]{color:blue}");
    assert!(index.attr_key_hashed);
    let index = index_for("[data-k=\"v0\"]{color:red} [data-k=\"v1\"]{color:blue}");
    assert!(!index.attr_key_hashed);
    let tests = index.attr_tests_for_name("data-k").expect("two tests");
    assert_eq!(tests.preds.as_slice(), [0, 1]);
}

#[test]
fn presence_filtering_keeps_live_list_branches() {
    use crate::dom::DomView;
    let mut dom = crate::dom::TestDom::new();
    let root = dom.root();
    let element = dom.create_element("div");
    dom.set_attr(element, "class", "live");
    dom.append_child(root, element);
    let presence = crate::selectors::scan_doc_presence(&dom);
    let css = ".live, .dead { color: red } .dead, .other { color: blue } \
                   .live { color: green }";
    let index = build_rule_index_with_presence(
        "",
        &[css],
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
        Some(&presence),
        false,
        None,
    );
    assert_eq!(index.rules.len(), 2);
    assert!(index.doc_presence_filtered);
    assert_eq!(index.rules_for_class("live").len(), 2);
    assert!(index.rules_for_class("dead").is_empty());
}

#[test]
fn layer_overflow_does_not_alias_last_layer() {
    let mut css = String::from("@layer ");
    for i in 0..MAX_LAYER_NODES {
        if i > 0 {
            css.push_str(", ");
        }
        css.push_str(&format!("n{i}"));
    }
    css.push_str("; @layer overflow { .x { color: red } } @layer { .y { color: red } }");
    let index = index_for(&css);
    for class in ["x", "y"] {
        for &rule in index.rules_for_class(class) {
            assert_eq!(index.rule_meta[rule as usize].layer, NO_LAYER);
        }
    }
    let ordered =
        index_for("@layer a, b; @layer a { .a { color: red } } @layer b { .b { color: red } }");
    let a = ordered.rules_for_class("a")[0] as usize;
    let b = ordered.rules_for_class("b")[0] as usize;
    assert!(rule_rank(&ordered, a) < rule_rank(&ordered, b));
}

#[test]
fn container_query_is_interned_once_per_block() {
    let prelude = vec!["(width:1px)"; 200].join(" and ");
    let rules = "a{color:red}".repeat(200);
    let css = format!("@container {prelude} {{ {rules} }}");
    let index = index_for(&css);
    assert_eq!(index.container_queries.len(), 1);
    assert_eq!(index.rules.len(), 200);
    assert!(index
        .rule_meta
        .iter()
        .all(|meta| meta.container_query_id() == Some(0)));
    let css = "@container (width > 1px) { .a { color: red } } \
                   @container (width > 2px) { .b { color: blue } }";
    let index = index_for(css);
    assert_eq!(index.container_queries.len(), 2);
    let a = index.rules_for_class("a")[0] as usize;
    let b = index.rules_for_class("b")[0] as usize;
    assert_eq!(index.rule_meta[a].container_query_id(), Some(0));
    assert_eq!(index.rule_meta[b].container_query_id(), Some(1));
    let lookup = |_: &str| None;
    for (width, expected) in [(1.5, [true, false]), (3.0, [true, true])] {
        let containers = [crate::cssom::container::ContainerMetrics {
            width: Some(width),
            ..Default::default()
        }];
        let matched = [0, 1].map(|i| {
            crate::cssom::container::eval_compiled_container_query(
                &index.container_queries[i],
                &containers,
                &lookup,
            )
        });
        assert_eq!(matched, expected);
    }
}

#[test]
fn many_rules_and_sheets_are_kept() {
    let parents = vec!["a"; 50].join(",");
    let children = "a{color:red}".repeat(30);
    let css = format!("{parents}{{{children}}}");
    let index = index_for(&css);
    assert_eq!(
        index.rules.len(),
        30,
        "a parent list is one shared selector"
    );
    let sheets = [".a{color:red}", ".b{width:1px}", ".c{height:2px}"];
    let index = build_rule_index(
        "",
        &sheets,
        &DefaultMediaEnv::default(),
        &StyleLimits::default(),
    );
    assert_eq!(index.rules.len(), 3);
    assert_eq!(index.rules_for_class("a").len(), 1);
    assert_eq!(index.rules_for_class("b").len(), 1);
    assert_eq!(index.rules_for_class("c").len(), 1);
    let (decls, _) = pending("margin", "1px");
    assert_eq!(decls.len(), 4);
}

#[test]
fn nested_style_depth_is_shared_across_at_rules() {
    let limits = StyleLimits {
        max_nesting_depth: 4,
        ..StyleLimits::default()
    };
    let css = "@layer { @layer { a { & { & { color: red; } } } } }";
    let index = build_rule_index("", &[css], &DefaultMediaEnv::default(), &limits);
    assert!(
        index.rules.is_empty(),
        "indexed {} rule(s) past max_nesting_depth",
        index.rules.len()
    );
    let css = "@layer { a { & { color: red } } }";
    let index = build_rule_index("", &[css], &DefaultMediaEnv::default(), &limits);
    assert_eq!(index.rules.len(), 1);
    assert_eq!(index.rules_for_tag("a").len(), 1);
}

#[test]
fn fast_scanner_reduces_condition_limits_by_at_rule_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let leaf = "@supports (width: calc(calc(1px))) { .a { color: red } }";
    let top = build_rule_index("", &[leaf], &DefaultMediaEnv::default(), &limits);
    assert_eq!(top.rules_for_class("a").len(), 1);
    let nested = format!("{}{leaf}{}", "@layer{".repeat(7), "}".repeat(7));
    let deep = build_rule_index("", &[&nested], &DefaultMediaEnv::default(), &limits);
    assert!(deep.rules_for_class("a").is_empty());
}

#[test]
fn composed_parser_depth_respects_single_limit() {
    let limits = StyleLimits::default();
    let mut css = "@media all { ".repeat(250);
    css.push_str(&"a { ".repeat(250));
    css.push_str(&format!(
        "@supports {}background-image: ",
        "not (".repeat(120)
    ));
    css.push_str(&"light-dark(".repeat(80));
    css.push_str("linear-gradient(");
    css.push_str(&"color-mix(in oklab, ".repeat(30));
    css.push_str(&format!("red {}50%", "calc(".repeat(120)));
    css.push_str(&")".repeat(120));
    css.push_str(&format!("{}, blue)", ", blue)".repeat(30)));
    css.push_str(&", none)".repeat(80));
    css.push_str(&format!("{} {{ color: red; }}", ")".repeat(120)));
    css.push_str(&" }".repeat(500));
    let index = build_rule_index("", &[&css], &DefaultMediaEnv::default(), &limits);
    assert!(
        index.rules.is_empty(),
        "combined nesting > 600 must be rejected; rules={}",
        index.rules.len()
    );
}

#[test]
fn nested_container_preludes_are_all_kept() {
    let prelude = "(min-width:1px)".repeat(256);
    let mut css = String::new();
    for _ in 0..128 {
        css.push_str("@container ");
        css.push_str(&prelude);
        css.push_str(" { ");
    }
    css.push_str("b{color:red}");
    for _ in 0..128 {
        css.push('}');
    }
    let index = index_for(&css);
    assert_eq!(index.container_queries.len(), 128);
    let shallow = format!("@container {prelude} {{ b{{color:red}} }}");
    assert_eq!(index_for(&shallow).container_queries.len(), 1);
}

#[test]
fn large_selector_lists_and_scopes_are_kept() {
    let selector = format!(":is({})", vec!["a"; 4095].join(","));
    let one = format!("{selector}{{color:red}}");
    assert_eq!(index_for(&one).rules.len(), 1);
    let compounds = format!(".a{}", ".b".repeat(4_097));
    assert_eq!(
        index_for(&format!("{compounds}{{color:red}}")).rules.len(),
        1
    );
    let list = vec!["a"; 4_095].join(",");
    let css = format!("@scope (:is({list})) {{ p {{ color: red }} }}");
    let index = index_for(&css);
    assert_eq!(index.scopes.len(), 1);
    assert_eq!(index.rules.len(), 1);
}

#[test]
fn sheet_with_scope_and_nesting_keeps_its_rules() {
    let css = "@scope (div) to (section) { p { color: red } } \
                   div { b { color: blue } } a { border: 0 }";
    let index = index_for(css);
    assert_eq!(index.scopes.len(), 1);
    assert!(index.scopes[0].limit.is_some());
    assert_eq!(index.rules.len(), 3);
}

#[test]
fn quirks_scope_simple_match_keeps_its_result_over_a_long_list() {
    use crate::dom::TestDom;
    let list: Vec<String> = (0..200).map(|i| format!(".c{i}")).collect();
    let index = index_for(&format!(
        "@scope ({}) {{ x {{ color: red }} }}",
        list.join(",")
    ));
    let scope = index.scopes.first().expect("scope");
    let mut dom = TestDom::new();
    let el = dom.create_element("div");
    dom.set_attr(el, "class", "c0");
    dom.append_child(dom.root(), el);
    let mut cache = MatchCache::default();
    assert!(index.matches_scope_matcher(&dom, el, &scope.root_matcher, true, &mut cache));
    dom.set_attr(el, "class", "other");
    assert!(!index.matches_scope_matcher(&dom, el, &scope.root_matcher, true, &mut cache));
}

#[test]
fn plain_scope_simple_lookups_keep_their_results() {
    use crate::dom::TestDom;
    let list: Vec<String> = (0..200).map(|i| format!(".c{i}")).collect();
    let index = index_for(&format!(
        "@scope ({}) {{ x {{ color: red }} }}",
        list.join(",")
    ));
    let scope = index.scopes.first().expect("scope");
    let mut dom = TestDom::new();
    let el = dom.create_element("div");
    dom.set_attr(el, "class", "c0");
    dom.append_child(dom.root(), el);
    let mut cache = MatchCache::default();
    assert!(index.matches_scope_matcher(&dom, el, &scope.root_matcher, false, &mut cache));
    let other = dom.create_element("div");
    dom.set_attr(other, "class", "other");
    dom.append_child(dom.root(), other);
    assert!(!index.matches_scope_matcher(&dom, other, &scope.root_matcher, false, &mut cache));
}

#[test]
fn many_flat_selectors_are_kept() {
    let mut css = String::with_capacity(1 << 20);
    for i in 0..20_000 {
        css.push_str(&format!(".c{i} {{ color: red }}"));
    }
    let index = index_for(&css);
    assert_eq!(index.rules.len(), 20_000);
    let selector = vec!["a"; 20].join(" ");
    let css = format!("{selector} {{ color: red }}").repeat(5_000);
    assert_eq!(index_for(&css).rules.len(), 5_000);
}

#[test]
fn declaration_scanners_drop_a_leading_cdc_marker() {
    let limits = StyleLimits::default();
    let text = "color:red;-->width:1px";
    let slow = crate::syntax::parse_declaration_list(text, &limits);
    assert_eq!(slow.len(), 1);
    assert_eq!(slow[0].name_span.slice(text), "color");
    let (fast, _arena) = declarations_fast(text);
    assert_eq!(fast.len(), 1);
    assert_eq!(fast[0].property, PropertyId::Color);
    assert!(!decl_block_may_have_content(" -->content: \"x\" "));
    let (mixed, _arena) = declarations_fast("color:red; width:1px");
    assert_eq!(mixed.len(), 2);
}

#[test]
fn layer_blocks_reject_lists_and_accept_dotted_names() {
    let dropped = index_for(
        "@layer a, b { p { color: red } } @layer a..b { p { color: red } } \
             @layer 1a { p { color: red } } @layer a b { p { color: red } } \
             @layer a. { p { color: red } }",
    );
    assert!(dropped.rules.is_empty());
    let dotted =
        index_for("@layer a.b { p { color: red } } @layer a { @layer c { p { color: blue } } }");
    let nested =
        index_for("@layer a { @layer b { p { color: red } } @layer c { p { color: blue } } }");
    assert_eq!(dotted.rule_meta.len(), 2);
    let rank = rule_rank;
    for slot in 0..dotted.rule_meta.len() {
        assert_eq!(rank(&dotted, slot), rank(&nested, slot));
    }
    assert!(rank(&dotted, 0) < rank(&dotted, 1));
    let parent_first = index_for(
        "@layer a.b { p { color: red } } @layer c { p { color: red } } \
             @layer a { p { color: red } }",
    );
    assert!(rank(&parent_first, 2) < rank(&parent_first, 1));
    let statement =
        index_for("@layer a, b; @layer b { p { color: red } } @layer a { p { color: red } }");
    assert!(rank(&statement, 1) < rank(&statement, 0));
}

#[test]
fn shared_raw_blocks_are_inherit_scanned_once() {
    let build_work = |n: usize| {
        let selectors = vec!["a"; n].join(",");
        let decls = "color:red;".repeat(n);
        let css = format!("{selectors} {{ /* inherit */ {decls} }}");
        INHERIT_SCAN_DECLS.with(|count| count.set(0));
        let index = build_rule_index(
            "",
            &[css.as_str()],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert!(!index.has_non_inherited_inherit_keyword);
        INHERIT_SCAN_DECLS.with(|count| count.get())
    };
    let (w1, w2) = (build_work(256), build_work(512));
    assert!(
        w2 <= w1 * 2 + 512,
        "inherit scan: n=256 -> {w1}, n=512 -> {w2}"
    );
}

#[test]
fn scope_prelude_respects_dead_selectors_and_consumed_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        max_selector_depth: 8,
        ..StyleLimits::default()
    };
    let mut dom = crate::dom::TestDom::new();
    let root = dom.root();
    let element = dom.create_element("div");
    dom.append_child(root, element);
    let presence = crate::selectors::scan_doc_presence(&dom);
    let dead = vec![".miss:is(b)"; 20].join(",");
    let css = format!("@scope (div,{dead}) {{ p {{ color: red; }} }}");
    let index = build_rule_index_with_presence(
        "",
        &[css.as_str()],
        &DefaultMediaEnv::default(),
        &limits,
        Some(&presence),
        false,
        None,
    );
    assert_eq!(index.scopes.len(), 1);
    let deep = format!("{}.a{}", ":is(".repeat(4), ")".repeat(4));
    let nested = format!(
        "{}@scope ({deep}) {{ p {{ color: red; }} }}{}",
        "@layer{".repeat(7),
        "}".repeat(7)
    );
    let index = build_rule_index("", &[nested.as_str()], &DefaultMediaEnv::default(), &limits);
    assert!(
        index.scopes.is_empty(),
        "@scope ignored consumed nesting depth"
    );
}

#[test]
fn dotted_layer_name_respects_max_nesting_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        ..StyleLimits::default()
    };
    let path = vec!["a"; 64].join(".");
    let css = format!("@layer {path} {{ .x {{ color: red }} }}");
    let index = build_rule_index("", &[css.as_str()], &DefaultMediaEnv::default(), &limits);
    assert!(
        index.rules_for_class("x").is_empty(),
        "64-segment dotted @layer bypassed max_nesting_depth=8"
    );
    let shallow = "@layer a { @layer b.c.d { .x { color: red } } }";
    let index = build_rule_index("", &[shallow], &DefaultMediaEnv::default(), &limits);
    assert_eq!(index.rules_for_class("x").len(), 1);
}

#[test]
fn nested_at_rules_reduce_leaf_selector_depth() {
    let limits = StyleLimits {
        max_nesting_depth: 8,
        max_selector_depth: 8,
        ..StyleLimits::default()
    };
    let selector = format!("{}.a{}", ":is(".repeat(4), ")".repeat(4));
    let css = format!(
        "{}{selector}{{color:red}}{}",
        "@layer{".repeat(7),
        "}".repeat(7)
    );
    let index = build_rule_index("", &[css.as_str()], &DefaultMediaEnv::default(), &limits);
    assert!(
        index.rules_for_class("a").is_empty(),
        "leaf selector ignored consumed @layer depth"
    );
    let shallow = format!("{selector}{{color:red}}");
    let index = build_rule_index(
        "",
        &[shallow.as_str()],
        &DefaultMediaEnv::default(),
        &limits,
    );
    assert_eq!(index.rules_for_class("a").len(), 1);
}

#[test]
fn layer_statements_are_atomic_and_match_escaped_names() {
    let dropped = index_for(
        "@layer a, bad name, b; @layer b { p { color: red } } @layer a { p { color: red } }",
    );
    assert!(
        rule_rank(&dropped, 0) < rule_rank(&dropped, 1),
        "invalid @layer statement declared layers"
    );
    let escaped =
        index_for("@layer \\61, b; @layer b { p { color: red } } @layer a { p { color: red } }");
    assert!(
        rule_rank(&escaped, 0) > rule_rank(&escaped, 1),
        "escaped layer name did not match the plain name"
    );
    let commented = index_for("@layer /*c*/ a { p { color: red } }");
    assert_eq!(commented.rules.len(), 1);
}

fn incremental_case_css(i: usize) -> String {
    let next = (i + 1) % 12;
    let media = if i % 3 == 0 {
        "@media (min-width: 1px)"
    } else {
        "@media (max-width: 0px)"
    };
    let inherit = if i == 5 {
        "; background-color: inherit"
    } else {
        ""
    };
    let content = if i % 3 == 0 {
        format!("attr(data-w{i})")
    } else {
        "\"x\"".to_owned()
    };
    format!(
        "@layer l{j} {{ {media} {{ #id{i}, .c{i}, .shared, .shared.c{i}, [data-a{i}], \
         :is(.c{i}, .c{next}) {{ color: red }} }} }} \
         @layer l{j} {{ div.c{i} {{ margin: 0{inherit} }} .c{i}:has(.h{i}) {{ width: 1px }} \
         @scope (.scope{i}) {{ .in{i} {{ height: 1px }} }} }} \
         @layer l{j} {{ .c{i}::before {{ content: {content} }} * {{ opacity: 0 }} \
         :root {{ color: black }} .c{i} * {{ padding: 0 }} }}",
        j = i % 4
    )
}

fn derived_signature(index: &RuleIndex) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..12 {
        out.push(format!("{:?}", index.rules_for_id(&format!("id{i}"))));
        out.push(format!("{:?}", index.rules_for_class(&format!("c{i}"))));
        out.push(format!("{:?}", index.rules_for_class("shared")));
        out.push(format!("{:?}", index.rules_for_tag("div")));
        out.push(format!("{:?}", index.rules_for_attr(&format!("data-a{i}"))));
        out.push(format!("{:?}", index.rules_for_class(&format!("in{i}"))));
        out.push(format!(
            "{:?}",
            index
                .scope_buckets
                .rules_for_class(&index.atoms, &format!("scope{i}"))
        ));
    }
    out.push(format!("{:?}", index.universal_rules()));
    out.push(format!("{:?}", index.universal_unconditional_rules()));
    out.push(format!("{:?}", index.normal.by_attr));
    out.push(format!("{:?}", index.normal.root_rules));
    out.push(format!("{:?}", index.scope_buckets.universal_rules()));
    for bucket in &index.pseudo_buckets {
        out.push(format!("{:?}", bucket.rules_for_class(&index.atoms, "c0")));
        out.push(format!("{:?}", bucket.universal_rules()));
        out.push(format!("{:?}", bucket.root_rules));
    }
    out.push(format!(
        "{:?}",
        index
            .rule_meta
            .iter()
            .map(|meta| index.layer_rank(meta.layer))
            .collect::<Vec<_>>()
    ));
    out.push(format!(
        "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
        index.has_non_inherited_inherit_keyword,
        index.has_lazy_rules,
        index.author_rule_count,
        index.has_pseudo_rules,
        index.has_attr_decls,
        index.has_scope_rules,
        index.has_has_rules,
        index.has_container_rules,
        index.has_lang_rules,
        index.has_dir_rules,
        index.has_namespace_rules,
        index.has_sibling_cond,
        index.has_unscoped_structural,
        index.track_ancestor_filter,
        index.attr_key_hashed,
        index.atom_flag_mask,
    ));
    out.push(format!("{:?}", index.decl_attr_names));
    out.push(format!("{:?}", index.pseudo_has_content));
    out
}

fn split_cases(cases: &[String], seed: u64) -> Vec<String> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut sheets = Vec::new();
    let mut index = 0usize;
    while index < cases.len() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let take = 1 + ((state >> 33) as usize) % 4;
        let end = (index + take).min(cases.len());
        sheets.push(cases[index..end].join("\n"));
        index = end;
    }
    sheets
}

#[test]
fn incremental_publish_matches_full_build_on_random_splits() {
    let (media, limits) = (DefaultMediaEnv::default(), StyleLimits::default());
    let cases: Vec<String> = (0..12).map(incremental_case_css).collect();
    for seed in 1..=8u64 {
        let sheets = split_cases(&cases, seed);
        let mut reference = RuleIndex::default();
        for css in &sheets {
            reference
                .append_sheet(css, Origin::Author, None, &media, &limits)
                .unwrap();
        }
        reference.publish();
        let expected = derived_signature(&reference);

        let mut incremental = RuleIndex::default();
        let mut slots = Vec::new();
        for (i, css) in sheets.iter().enumerate() {
            let before = incremental.rules.len();
            slots.push(
                incremental
                    .append_sheet(css, Origin::Author, None, &media, &limits)
                    .unwrap(),
            );
            let added = incremental.rules.len() - before;
            CLASSIFIED_RULES.with(|count| count.set(0));
            incremental.publish();
            assert_eq!(
                CLASSIFIED_RULES.with(|count| count.get()),
                added,
                "seed {seed} sheet {i}"
            );
        }
        assert_eq!(derived_signature(&incremental), expected, "seed {seed}");

        let mut chunked = RuleIndex::default();
        let slot = chunked
            .append_sheet(&cases[0], Origin::Author, None, &media, &limits)
            .unwrap();
        chunked.publish();
        for css in &cases[1..] {
            let before = chunked.rules.len();
            assert!(chunked.append_rules(slot, css, &media, &limits));
            let added = chunked.rules.len() - before;
            CLASSIFIED_RULES.with(|count| count.set(0));
            chunked.publish();
            assert_eq!(CLASSIFIED_RULES.with(|count| count.get()), added);
        }
        assert_eq!(derived_signature(&chunked), expected, "seed {seed} chunked");

        let removed = (seed as usize) % sheets.len();
        let mut edited = incremental.clone();
        assert!(edited.remove_sheet(slots[removed]));
        edited.publish();
        let remaining: Vec<&str> = sheets
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != removed)
            .map(|(_, css)| css.as_str())
            .collect();
        let mut fresh = RuleIndex::default();
        for css in remaining {
            fresh
                .append_sheet(css, Origin::Author, None, &media, &limits)
                .unwrap();
        }
        fresh.publish();
        assert_eq!(
            derived_signature(&edited),
            derived_signature(&fresh),
            "seed {seed} removed {removed}"
        );
    }
}

#[test]
fn abandoned_bucket_ranges_stay_bounded_after_repeated_publishes() {
    let (media, limits) = (DefaultMediaEnv::default(), StyleLimits::default());
    let mut index = RuleIndex::default();
    let slot = index
        .append_sheet(
            ".shared { color: red }",
            Origin::Author,
            None,
            &media,
            &limits,
        )
        .unwrap();
    index.publish();
    for round in 0..16 {
        assert!(index.append_rules(slot, ".shared { color: blue }", &media, &limits));
        index.publish();
        let live = index.rules_for_class("shared").len();
        assert_eq!(live, round + 2);
        assert!(
            index.normal.bucket_rules.len() <= live * 2 + 8,
            "round {round}: {} rules for {live} live",
            index.normal.bucket_rules.len()
        );
    }
}

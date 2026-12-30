// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::rc::Rc;

use markup5ever::LocalName;
use style::color::AbsoluteColor;
use style::Atom;
use url::Url;

use super::parse::ParseStream;
use super::stylo_bridge::{reset_restyle_count, restyle_count};
use super::text_buf::TEXT_CHUNK_BYTES;
use super::{
    Damage, Document, InlineStyleCache, NamespaceId, NodeId, ShadowRootMode, Viewport, RULE_SPLITS,
    SHEET_PARSES,
};

const PAGE: &str = "<!doctype html><html><head><style id=s>i {}</style></head>\
    <body><p id=a>a</p><p id=b>b</p><div id=host></div></body></html>";

/// A resolved page whose `<style>` applies to nothing, with that element and its text node.
/// Every test then writes to the text and counts the parses that follow.
fn page() -> (Document, NodeId, NodeId) {
    let mut doc = Document::from_html(PAGE);
    doc.resolve_styles();
    let style = by_id(&doc, "s");
    let text = doc.last_child(style).expect("style text");
    (doc, style, text)
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("element with the id")
}

fn parses(run: impl FnOnce()) -> usize {
    let before = SHEET_PARSES.get();
    run();
    SHEET_PARSES.get() - before
}

fn rgb(red: u8, green: u8, blue: u8) -> AbsoluteColor {
    AbsoluteColor::srgb_legacy(red, green, blue, 1.0)
}

fn color_of(doc: &Document, node: NodeId) -> AbsoluteColor {
    let style = doc.computed_style(node).expect("computed style");
    *style.get_color()
}

fn color(doc: &mut Document, id: &str) -> AbsoluteColor {
    doc.resolve_styles();
    color_of(doc, by_id(doc, id))
}

fn append(doc: &mut Document, text: NodeId, css: &str) {
    assert!(doc.append_text_in_place(text, css));
}

fn set(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
}

fn new_style(doc: &mut Document, css: &str) -> NodeId {
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let text = doc.create_text(css);
    assert!(doc.append_child(style, text));
    style
}

/// A page parsed by the streaming parser, which caches its inline `<style>` sheets. The cache
/// stays reachable from the document, as it is while the parse is open.
fn streamed_page(html: &str) -> (Document, Rc<RefCell<InlineStyleCache>>) {
    let url = Url::parse("https://example.test/").expect("static URL must parse");
    let mut stream = ParseStream::new(url, Viewport::default(), false, false);
    let cache = stream.style_cache();
    stream.feed(html.as_bytes());
    let mut doc = stream.finish();
    doc.set_inline_style_cache(Rc::clone(&cache));
    (doc, cache)
}

const EQUAL_STYLES: &str = "<!doctype html><html><head>\
    <style id=s1>p { color: rgb(1, 1, 1) }</style>\
    <style id=s2>p { color: rgb(1, 1, 1) }</style>\
    </head><body><p id=a>a</p></body></html>";

#[test]
fn a_thousand_appended_rules_are_parsed_once() {
    let (mut doc, _, text) = page();
    let written = parses(|| {
        for i in 0..999 {
            append(&mut doc, text, &format!("\n.r{i} {{ color: red }}"));
        }
        append(&mut doc, text, "\n#a { color: rgb(1, 2, 3) }");
    });
    assert_eq!(written, 0);
    assert_eq!(parses(|| doc.resolve_styles()), 1);
    assert_eq!(color_of(&doc, by_id(&doc, "a")), rgb(1, 2, 3));
    assert_eq!(parses(|| doc.resolve_styles()), 0);
}

#[test]
fn a_sheet_of_the_page_is_split_into_its_rules_only_for_its_first_change() {
    let rules: String = (0..200).map(|i| format!(".r{i}{{color:red}}")).collect();
    let html = format!(
        "<!doctype html><style id=s>{rules}</style><p id=a class=r7>a</p>{}",
        "<p>b</p>".repeat(50)
    );
    for compacts in [false, true] {
        let before = RULE_SPLITS.get();
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        assert_eq!(RULE_SPLITS.get(), before, "a load reads each sheet once");
        if compacts {
            doc.compact_text_buffer();
        }
        let text = doc.last_child(by_id(&doc, "s")).expect("style text");
        reset_restyle_count();
        append(&mut doc, text, "#a{color:rgb(1,2,3)}");
        assert_eq!(color(&mut doc, "a"), rgb(1, 2, 3));
        let restyled = restyle_count();
        assert!(restyled < 5, "{restyled} elements for one new rule");
    }
}

#[test]
fn disabling_one_of_two_equal_styles_keeps_the_other() {
    let (mut doc, _) = streamed_page(EQUAL_STYLES);
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    let first = by_id(&doc, "s1");
    assert!(doc.set_stylesheet_disabled(first, true));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
}

#[test]
fn changing_one_of_two_equal_styles_keeps_the_other() {
    let (mut doc, _) = streamed_page(EQUAL_STYLES);
    let first = by_id(&doc, "s1");
    let text = doc.last_child(first).expect("style text");
    assert!(doc.set_text(text, "p { color: rgb(2, 2, 2) }"));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
}

#[test]
fn a_style_added_after_an_in_place_edit_gets_the_original_rules() {
    let (mut doc, _) = streamed_page(EQUAL_STYLES);
    let first = by_id(&doc, "s1");
    let text = doc.last_child(first).expect("style text");
    assert!(doc.set_text(text, "p { color: rgb(2, 2, 2) }"));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    let third = new_style(&mut doc, "p { color: rgb(1, 1, 1) }");
    let paragraph = by_id(&doc, "a");
    assert!(doc.insert_before(paragraph, third));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
}

#[test]
fn two_different_styles_stay_independent() {
    let html = "<!doctype html><html><head>\
        <style id=s1>p { color: rgb(1, 1, 1) }</style>\
        <style id=s2>p { color: rgb(2, 2, 2) }</style>\
        </head><body><p id=a>a</p></body></html>";
    let (mut doc, _) = streamed_page(html);
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    let first = by_id(&doc, "s1");
    assert!(doc.set_stylesheet_disabled(first, true));
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    let second = by_id(&doc, "s2");
    let second_text = doc.last_child(second).expect("style text");
    assert!(doc.set_text(second_text, "p { color: rgb(4, 4, 4) }"));
    assert_eq!(color(&mut doc, "a"), rgb(4, 4, 4));
    assert!(doc.set_stylesheet_disabled(second, true));
    assert!(doc.set_stylesheet_disabled(first, false));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
}

#[test]
fn a_read_between_two_inserts_sees_the_first() {
    let (mut doc, _, text) = page();
    let count = parses(|| {
        append(&mut doc, text, "p { color: rgb(1, 1, 1) }");
        assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
        append(&mut doc, text, "p { color: rgb(2, 2, 2) }");
        assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    });
    assert_eq!(count, 2);
}

#[test]
fn pending_sheets_cascade_in_tree_order_whichever_changed_first() {
    for reversed in [false, true] {
        let (mut doc, first, text) = page();
        let second = new_style(&mut doc, "i {}");
        let paragraph = by_id(&doc, "a");
        assert!(doc.insert_before(paragraph, second));
        doc.resolve_styles();
        let second_text = doc.last_child(second).expect("style text");
        let mut changes = [
            (text, "p { color: rgb(1, 1, 1) }"),
            (second_text, "p { color: rgb(2, 2, 2) }"),
        ];
        if reversed {
            changes.reverse();
        }
        for (node, css) in changes {
            append(&mut doc, node, css);
        }
        assert_eq!(parses(|| doc.resolve_styles()), 2);
        assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2), "reversed: {reversed}");

        // New elements take their places in the tree too. The later one is inserted first, so the
        // order of the changes is again not the order of the cascade.
        let last = new_style(&mut doc, "p { color: rgb(4, 4, 4) }");
        let middle = new_style(&mut doc, "p { color: rgb(3, 3, 3) }");
        let end = by_id(&doc, "host");
        assert!(doc.insert_before(end, last));
        assert!(doc.insert_before(last, middle));
        assert_eq!(color(&mut doc, "a"), rgb(4, 4, 4));
        doc.detach_node(last);
        assert_eq!(color(&mut doc, "a"), rgb(3, 3, 3));
        assert!(doc.owns_stylesheet(first));
    }
}

#[test]
fn a_fetched_import_goes_behind_the_sheets_that_were_pending() {
    let (mut doc, _, _) = page();
    let style = new_style(&mut doc, "p { color: rgb(1, 1, 1) }");
    let host = by_id(&doc, "host");
    assert!(doc.append_child(host, style));
    doc.add_author_stylesheet("p { color: rgb(2, 2, 2) }");
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
}

#[test]
fn a_pending_style_follows_its_element_between_trees() {
    let (mut doc, style, text) = page();
    let host = by_id(&doc, "host");
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let shadow = shadow.expect("shadow root");
    let inner = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    assert!(doc.append_child(shadow, inner));
    let initial = color(&mut doc, "a");

    let count = parses(|| {
        append(&mut doc, text, "p { color: rgb(1, 1, 1) }");
        assert!(doc.append_child(shadow, style));
        assert_eq!(color(&mut doc, "a"), initial);
    });
    assert_eq!(count, 1);
    assert_eq!(color_of(&doc, inner), rgb(1, 1, 1));

    let count = parses(|| {
        append(&mut doc, text, "p { color: rgb(2, 2, 2) }");
        let before = by_id(&doc, "a");
        assert!(doc.insert_before(before, style));
        assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    });
    assert_eq!(count, 1);
    assert_eq!(color_of(&doc, inner), initial);
}

#[test]
fn a_pending_style_that_leaves_the_page_is_not_parsed() {
    let leave: [fn(&mut Document, NodeId); 2] = [Document::detach_node, Document::remove_node];
    for (index, leave) in leave.into_iter().enumerate() {
        let (mut doc, style, text) = page();
        let initial = color(&mut doc, "a");
        append(&mut doc, text, "p { color: rgb(1, 1, 1) }");
        let count = parses(|| {
            leave(&mut doc, style);
            assert_eq!(color(&mut doc, "a"), initial);
        });
        assert_eq!(count, 0);
        if index == 0 {
            assert!(!doc.owns_stylesheet(style));
            let host = by_id(&doc, "host");
            assert!(doc.append_child(host, style));
            assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
        }
    }
}

#[test]
fn an_ancestor_takes_its_pending_style_along() {
    let (mut doc, _, _) = page();
    let initial = color(&mut doc, "a");
    let host = by_id(&doc, "host");
    let style = new_style(&mut doc, "p { color: rgb(1, 1, 1) }");
    let count = parses(|| {
        assert!(doc.append_child(host, style));
        doc.remove_node(host);
        assert_eq!(color(&mut doc, "a"), initial);
    });
    assert_eq!(count, 0);
}

#[test]
fn media_and_type_changes_join_the_pending_parse() {
    let (mut doc, style, text) = page();
    let initial = color(&mut doc, "a");
    let count = parses(|| {
        append(&mut doc, text, "p { color: rgb(1, 1, 1) }");
        set(&mut doc, style, "media", "print");
        assert_eq!(color(&mut doc, "a"), initial);
    });
    assert_eq!(count, 0);
    let count = parses(|| {
        set(&mut doc, style, "media", "screen");
        append(&mut doc, text, "p { color: rgb(2, 2, 2) }");
        set(&mut doc, style, "media", "all");
        assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    });
    assert_eq!(count, 1);
    let count = parses(|| {
        append(&mut doc, text, "p { color: rgb(3, 3, 3) }");
        set(&mut doc, style, "type", "text/plain");
        assert_eq!(color(&mut doc, "a"), initial);
    });
    assert_eq!(count, 0);
    assert!(doc.remove_attr(style, &LocalName::from("type"), NamespaceId::None));
    assert_eq!(color(&mut doc, "a"), rgb(3, 3, 3));
}

#[test]
fn a_changed_sheet_is_enabled_and_can_be_disabled_while_pending() {
    let (mut doc, style, text) = page();
    let initial = color(&mut doc, "a");
    assert!(doc.set_stylesheet_disabled(style, true));
    append(&mut doc, text, "p { color: rgb(1, 1, 1) }");
    assert_eq!(doc.stylesheet_disabled(style), Some(false));
    assert!(doc.set_stylesheet_disabled(style, true));
    assert_eq!(doc.stylesheet_disabled(style), Some(true));
    assert_eq!(color(&mut doc, "a"), initial);
    append(&mut doc, text, "p { color: rgb(2, 2, 2) }");
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
}

#[test]
fn readers_outside_a_style_resolution_see_a_pending_sheet() {
    let (mut doc, style, text) = page();
    set(&mut doc, style, "type", "text/plain");
    assert!(!doc.owns_stylesheet(style));
    append(
        &mut doc,
        text,
        "@font-face { font-family: F; src: url(f.woff2) }",
    );
    append(&mut doc, text, "#a::before { content: attr(title) }");
    assert!(doc.remove_attr(style, &LocalName::from("type"), NamespaceId::None));
    assert!(doc.owns_stylesheet(style));

    assert_eq!(doc.collect_font_face_rules().len(), 1);

    let _ = doc.take_damage();
    let target = by_id(&doc, "a");
    set(&mut doc, target, "title", "text");
    assert!(doc.damage().contains(Damage::COUNTERS));
}

/// Whether a write to the `<style>` only restyles the elements that its rules match. Everything
/// else asks for new boxes through the epoch, whatever the elements look like.
fn is_local(doc: &mut Document, text: NodeId, css: &str) -> bool {
    let epoch = doc.style_epoch();
    assert!(doc.set_text(text, css));
    doc.resolve_styles();
    doc.style_epoch() == epoch
}

#[test]
fn only_rules_whose_elements_are_known_are_local() {
    let local = [
        "#a { color: red }",
        "#a, .x > p + p::before { color: red; & b { color: red } }",
        "p:has(b) { color: red }",
        "* { color: red }",
        "li::marker { color: red }",
        "@media screen { #a { color: red } }",
        "@supports (color: red) { #a { color: red } }",
        "@layer one { #a { color: red } }",
        "@layer one, two;",
        "@keyframes unused { to { color: red } }",
        "#a { color: red } } #b { color: red }",
        "#a { counter-increment: n }",
        "@media screen { #a { counter-reset: n } }",
    ];
    let page_wide = [
        "@font-face { font-family: f; src: url(f.woff2) }",
        "@counter-style c { system: cyclic; symbols: x }",
        "@property --p { syntax: '<length>'; inherits: false; initial-value: 1px }",
        "@container (min-width: 1px) { #a { color: red } }",
        "@media screen { @container (min-width: 1px) { #a { color: red } } }",
        "p::first-line { color: red }",
        "p::first-letter { color: red }",
        "::selection { color: red }",
    ];
    for (rules, expected) in [(&local[..], true), (&page_wide[..], false)] {
        for rule in rules {
            let (mut doc, _, text) = page();
            let changed = format!("i {{}} {rule}");
            assert_eq!(is_local(&mut doc, text, &changed), expected, "added {rule}");
            assert_eq!(is_local(&mut doc, text, "i {}"), expected, "removed {rule}");
        }
    }
}

#[test]
fn keyframes_that_an_element_names_restyle_the_page() {
    let (mut doc, _, text) = page();
    let animated = "#a { animation: move 9s }";
    assert!(is_local(&mut doc, text, animated));
    assert!(!doc.has_active_animations());
    let keyframes = format!("{animated} @keyframes move {{ to {{ width: 9px }} }}");
    assert!(!is_local(&mut doc, text, &keyframes));
    assert!(doc.has_active_animations());
}

#[test]
fn a_changed_text_keeps_the_order_and_the_context_of_its_rules() {
    let red = "p { color: rgb(1, 1, 1) }";
    let blue = "p { color: rgb(2, 2, 2) }";
    let cases = [
        (format!("{red} {blue}"), rgb(2, 2, 2)),
        (format!("{blue} {red}"), rgb(1, 1, 1)),
        (format!("{red} {blue} {red}"), rgb(1, 1, 1)),
        (format!("{blue} /* {red} */"), rgb(2, 2, 2)),
        (format!("{red} !! {{}} {blue} p {{ color: "), rgb(2, 2, 2)),
        (format!("<!-- {red} --> !! {blue}"), rgb(1, 1, 1)),
        (format!("{blue} @nothing; {red}"), rgb(1, 1, 1)),
        (
            format!("@namespace url(urn:other); {blue} *|p {{ color: rgb(3, 3, 3) }}"),
            rgb(3, 3, 3),
        ),
        (
            format!("{red} @namespace url(urn:other); {blue}"),
            rgb(2, 2, 2),
        ),
    ];
    let (mut doc, _, text) = page();
    for (css, expected) in &cases {
        assert!(doc.set_text(text, css));
        assert_eq!(color(&mut doc, "a"), *expected, "{css}");
    }
}

#[test]
fn at_rules_written_in_pieces_apply() {
    let (mut doc, _, text) = page();
    let count = parses(|| {
        for piece in [
            "@keyframes fade { from { opacity: 0 }",
            " to { opacity: 1 } }",
            "#a { animation: fade 10s }",
            "@counter-style ks { system: cyclic; symbols: x }",
        ] {
            append(&mut doc, text, piece);
        }
        doc.resolve_styles();
    });
    assert_eq!(count, 1);
    assert!(doc.has_active_animations());
    let name = Atom::from("ks");
    assert!(doc.counter_style_tree(&name, doc.root()).is_some());
}

#[test]
fn the_selector_flags_follow_the_rules_of_a_changed_sheet() {
    let (mut doc, _, text) = page();
    for (css, has_relative, has_sibling) in [
        ("i {} b + b {}", false, true),
        ("i {} b + b {} p:has(b) {}", true, true),
        ("i {} p:has(b) {}", true, false),
        ("i {} b { & ~ & {} } p:has(b) {}", true, true),
        ("i {} b { & ~ & {} }", false, true),
        ("i {} @media print { b { &:has(p) {} } }", true, false),
        ("i {} b { width: calc(1px + 1px) }", false, false),
    ] {
        assert!(doc.set_text(text, css));
        doc.resolve_styles();
        let flags = (doc.has_has_selector(), doc.has_sibling_selector());
        assert_eq!(flags, (has_relative, has_sibling), "{css}");
    }
}

#[test]
fn a_rule_and_the_class_it_matches_can_change_in_one_step() {
    for (rule, target) in [
        (".on { color: rgb(1, 1, 1) }", "a"),
        (".on + p { color: rgb(1, 1, 1) }", "b"),
        ("body:has(.on) p { color: rgb(1, 1, 1) }", "b"),
    ] {
        let (mut doc, _, text) = page();
        let initial = color(&mut doc, target);
        let a = by_id(&doc, "a");
        let with_rule = format!("i {{}} {rule}");
        for class_first in [true, false] {
            for (class, css, expected) in [
                ("on", with_rule.as_str(), rgb(1, 1, 1)),
                ("", "i {}", initial),
            ] {
                if class_first {
                    set(&mut doc, a, "class", class);
                }
                assert!(doc.set_text(text, css));
                if !class_first {
                    set(&mut doc, a, "class", class);
                }
                let case = format!("{css} with class '{class}', class first: {class_first}");
                assert_eq!(color(&mut doc, target), expected, "{case}");
            }
        }
    }
}

#[test]
fn an_animation_in_a_shadow_tree_goes_on_after_a_rule_change() {
    let mut doc = Document::from_html(
        "<!doctype html><style id=s>i { color: blue }</style><body><div id=host></div></body>",
    );
    let text = doc.last_child(by_id(&doc, "s")).expect("style text");
    let host = by_id(&doc, "host");
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let shadow = shadow.expect("shadow root");
    let sheet = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let rules = doc.create_text("@keyframes fade { from { opacity: 0 } to { opacity: 1 } }");
    assert!(doc.append_child(sheet, rules));
    assert!(doc.append_child(shadow, sheet));
    let outer = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let inner = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    set(&mut doc, inner, "style", "animation: fade 10s linear");
    assert!(doc.append_child(outer, inner));
    assert!(doc.append_child(shadow, outer));
    let opacity = |doc: &mut Document, now: f64| {
        doc.resolve_styles_at(now);
        let style = doc.computed_style(inner).expect("computed style");
        (style.get_effects().opacity * 10.0).round()
    };
    assert_eq!(opacity(&mut doc, 0.0), 0.0);
    assert_eq!(opacity(&mut doc, 1.0), 1.0);
    append(&mut doc, text, "#host { color: red }");
    for (now, expected) in [(2.0, 2.0), (3.0, 3.0), (4.0, 4.0)] {
        assert_eq!(opacity(&mut doc, now), expected, "at {now} seconds");
    }
}

#[test]
fn a_counter_style_without_symbols_does_not_replace_an_earlier_one() {
    let (mut doc, _, text) = page();
    let whole = "@counter-style c { system: cyclic; symbols: x }";
    append(&mut doc, text, whole);
    append(&mut doc, text, "@counter-style c { system: cyclic }");
    doc.resolve_styles();
    let has_symbols =
        |rule: &style::stylesheets::CounterStyleRule| rule.descriptors().symbols.is_some();
    let rule = doc.counter_style_rule(&Atom::from("c"), doc.root());
    let shown = rule.as_ref().map(has_symbols);
    assert_eq!(shown, Some(true));
}

#[test]
fn appends_to_a_large_style_do_not_copy_it_each_time() {
    let (mut doc, _, text) = page();
    let rule = format!(".r {{ --x: {} }}\n", "x".repeat(500));
    let mut copies = 0;
    for _ in 0..2_000 {
        append(&mut doc, text, &rule);
        let reserved = doc.text_buf.reserved_bytes();
        doc.release_scratch();
        copies += usize::from(doc.text_buf.reserved_bytes() < reserved);
    }
    assert!(copies <= 4, "{copies} copies");
    doc.resolve_styles();
    let len = doc.text(text).expect("style text").len();
    let reserved = doc.text_buf.reserved_bytes();
    assert!(
        reserved <= len + 2 * TEXT_CHUNK_BYTES,
        "{reserved} bytes for {len}"
    );
}

#[test]
fn a_style_element_takes_splices_and_keeps_its_text() {
    let (mut doc, style, text) = page();
    let rules = vec!["#a { color: rgb(1, 1, 1) }".to_owned()];
    assert!(doc.set_linked_rules(style, rules));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    assert!(doc.splice_linked_rule(style, 1, 0, Some("#a { color: rgb(2, 2, 2) }".to_owned())));
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    assert_eq!(doc.text_content(style), "i {}");
    assert_eq!(doc.text(text), Some("i {}"));
}

#[test]
fn style_element_splices_keep_nested_rules_in_media_and_layer() {
    let (mut doc, style, _) = page();
    let rules = vec![
        "@media screen { #a { color: rgb(1, 1, 1) } }".to_owned(),
        "@layer one { #b { color: rgb(2, 2, 2) } }".to_owned(),
    ];
    assert!(doc.set_linked_rules(style, rules));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    assert_eq!(color(&mut doc, "b"), rgb(2, 2, 2));
    assert!(doc.splice_linked_rule(
        style,
        0,
        1,
        Some("@media screen { #a { color: rgb(3, 3, 3) } }".to_owned())
    ));
    assert_eq!(color(&mut doc, "a"), rgb(3, 3, 3));
    assert_eq!(color(&mut doc, "b"), rgb(2, 2, 2));
}

#[test]
fn text_written_to_a_style_drops_or_keeps_its_edits() {
    let (mut doc, style, text) = page();
    assert!(doc.set_linked_rules(style, vec!["#a { color: rgb(1, 1, 1) }".to_owned()]));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    // A new text node with the same text keeps the edited rules.
    let replacement = doc.create_text("i {}");
    assert!(doc.remove_node(text));
    assert!(doc.append_child(style, replacement));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    // Other text replaces them.
    assert!(doc.set_text(replacement, "#a { color: rgb(2, 2, 2) }"));
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
    assert!(!doc.splice_linked_rule(style, 0, 1, None));
}

#[test]
fn a_hundred_rule_splices_parse_the_sheet_once() {
    let (mut doc, style, _) = page();
    assert!(doc.set_linked_rules(style, vec!["#a { color: rgb(0, 0, 0) }".to_owned()]));
    doc.resolve_styles();
    let written = parses(|| {
        for i in 0..100 {
            let rule = format!(".r{i} {{ color: rgb({}, 0, 0) }}", i + 1);
            assert!(doc.splice_linked_rule(style, 0, 0, Some(rule)));
        }
        assert!(doc.splice_linked_rule(
            style,
            101,
            0,
            Some("#a { color: rgb(1, 2, 3) }".to_owned())
        ));
    });
    assert_eq!(written, 0);
    assert_eq!(parses(|| doc.resolve_styles()), 1);
    assert_eq!(color_of(&doc, by_id(&doc, "a")), rgb(1, 2, 3));
    assert_eq!(doc.text_content(style), "i {}");
}

#[test]
fn detaching_a_style_element_drops_its_edited_rules() {
    let (mut doc, _, _) = page();
    let host = by_id(&doc, "host");
    let other = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let after = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    assert!(doc.append_child(host, other));
    assert!(doc.append_child(host, after));
    let style = new_style(&mut doc, "#a { color: rgb(1, 1, 1) }");
    assert!(doc.insert_before(after, style));
    let edit = |doc: &mut Document| {
        assert!(doc.set_linked_rules(style, vec!["#a { color: rgb(9, 9, 9) }".to_owned()]));
        assert_eq!(color(doc, "a"), rgb(9, 9, 9));
    };
    // Chrome drops the edits when the style leaves the tree and comes back in its place.
    edit(&mut doc);
    let generation = doc.style_sheet_generation(style);
    doc.detach_node(style);
    assert!(doc.insert_before(after, style));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    assert!(!doc.splice_linked_rule(style, 0, 1, None));
    assert!(doc.style_sheet_generation(style) > generation);
    // A move under another parent, and one without a remove call, drop them too.
    edit(&mut doc);
    assert!(doc.append_child(other, style));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    assert!(!doc.splice_linked_rule(style, 0, 1, None));
    edit(&mut doc);
    assert!(doc.append_child(host, style));
    assert_eq!(color(&mut doc, "a"), rgb(1, 1, 1));
    assert!(!doc.splice_linked_rule(style, 0, 1, None));
}

const SHADOW_LINK_CSS: &str = "#outside{color:rgb(255,0,0)} span{color:rgb(0,0,255)}";

/// A page with a host whose open shadow root holds a span, and an `#outside` sibling.
fn shadow_page() -> (Document, NodeId) {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><div id=host></div><div id=outside>o</div></body></html>",
    );
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let span = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    assert!(doc.append_child(shadow, span));
    (doc, shadow)
}

fn new_link(doc: &mut Document, parent: NodeId) -> NodeId {
    let link = doc.create_element(LocalName::from("link"), NamespaceId::Html, None);
    assert!(doc.append_child(parent, link));
    link
}

#[test]
fn a_shadow_link_sheet_styles_only_its_shadow_tree() {
    let (mut doc, shadow) = shadow_page();
    let link = new_link(&mut doc, shadow);
    doc.add_linked_stylesheet(link, SHADOW_LINK_CSS, None);
    doc.resolve_styles();
    let span = doc
        .links(shadow)
        .and_then(|links| links.first_child())
        .expect("shadow span");
    assert_eq!(color_of(&doc, by_id(&doc, "outside")), rgb(0, 0, 0));
    assert_eq!(color_of(&doc, span), rgb(0, 0, 255));
}

#[test]
fn a_document_link_sheet_still_styles_the_page() {
    let (mut doc, _) = shadow_page();
    let body = doc
        .query_selector_all(doc.root(), "body")
        .expect("body query")[0];
    let link = new_link(&mut doc, body);
    doc.add_linked_stylesheet(link, SHADOW_LINK_CSS, None);
    doc.resolve_styles();
    assert_eq!(color_of(&doc, by_id(&doc, "outside")), rgb(255, 0, 0));
}

#[test]
fn removing_a_shadow_link_removes_its_rules() {
    let (mut doc, shadow) = shadow_page();
    let link = new_link(&mut doc, shadow);
    doc.add_linked_stylesheet(link, SHADOW_LINK_CSS, None);
    doc.resolve_styles();
    let span = doc
        .links(shadow)
        .and_then(|links| links.first_child())
        .expect("shadow span");
    assert_eq!(color_of(&doc, span), rgb(0, 0, 255));
    assert!(doc.remove_stylesheet_for_node(link));
    doc.resolve_styles();
    assert_eq!(color_of(&doc, span), rgb(0, 0, 0));
}

#[test]
fn text_moved_out_of_a_style_can_be_edited_in_place() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head></head><body><p id=a>a</p>\
        <style id=s>#a { color: red } #b { color: blue }</style></body></html>",
    );
    doc.resolve_styles();
    assert_eq!(color(&mut doc, "a"), rgb(255, 0, 0));
    let style = by_id(&doc, "s");
    let text = doc.last_child(style).expect("style text");
    let paragraph = by_id(&doc, "a");
    assert!(doc.append_child(paragraph, text));
    assert!(doc.set_text(text, "12345678"));
    assert_eq!(color(&mut doc, "a"), rgb(0, 0, 0));
    assert_eq!(doc.text_content(paragraph), "a12345678");
}

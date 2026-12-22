// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;
use style::color::AbsoluteColor;
use style::Atom;

use super::text_buf::TEXT_CHUNK_BYTES;
use super::{Damage, Document, NamespaceId, NodeId, ShadowRootMode, SHEET_PARSES};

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
    assert_eq!(count, 1);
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
    assert!(!doc.stylesheet_disabled(style));
    assert!(doc.set_stylesheet_disabled(style, true));
    assert!(doc.stylesheet_disabled(style));
    assert_eq!(color(&mut doc, "a"), initial);
    append(&mut doc, text, "p { color: rgb(2, 2, 2) }");
    assert_eq!(color(&mut doc, "a"), rgb(2, 2, 2));
}

#[test]
fn readers_outside_a_style_resolution_see_a_pending_sheet() {
    let (mut doc, style, text) = page();
    set(&mut doc, style, "type", "text/plain");
    assert!(!doc.owns_stylesheet(style));
    assert!(!doc.has_author_stylesheets());
    append(
        &mut doc,
        text,
        "@font-face { font-family: F; src: url(f.woff2) }",
    );
    append(&mut doc, text, "#a::before { content: attr(title) }");
    assert!(doc.remove_attr(style, &LocalName::from("type"), NamespaceId::None));
    assert!(doc.owns_stylesheet(style));
    assert!(doc.has_author_stylesheets());

    let _ = doc.take_damage();
    let target = by_id(&doc, "a");
    set(&mut doc, target, "title", "text");
    assert!(doc.damage().contains(Damage::COUNTERS));
    assert_eq!(doc.collect_font_face_rules().len(), 1);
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
    assert!(doc.with_counter_style_rule(&name, |_| ()).is_some());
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

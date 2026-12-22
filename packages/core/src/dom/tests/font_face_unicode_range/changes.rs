// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Faces that a page never uses stay on hold as long as it is open. Only a change that can start
//! one of them may read the page for it, and every change that needs one has to.

use html5ever::local_name;
use wave_dom::{NamespaceId, NodeId};

use super::{document_with_stylesheet, FontDoc};
use crate::wave_doc::FLUSH_VISITS;

const FACES: &[(&str, &str, &str)] = &[
    ("Text", "latin", "unicode-range:U+0-FF"),
    ("Text", "greek", "unicode-range:U+370-3FF"),
    ("Text", "cyrillic", "unicode-range:U+400-4FF"),
    ("Text", "vietnamese", "unicode-range:U+1EA0-1EF9"),
    ("Solo", "solo", "unicode-range:U+370-3FF"),
    ("Marks", "marks", "unicode-range:U+2022"),
    ("Icons", "icons", ""),
    ("Unused", "unused", ""),
];
const RULES: &str = "body{font-family:Text}.icon{font-family:Icons}.solo{font-family:Solo}\
    .gone{display:none}.bold{font-weight:700}a:hover{color:red}.tag::before{content:'\\3A9'}\
    li.mark::marker{font-family:Marks}";
const BODY: &str = "<a id=link>link</a><p id=box>box</p><ul><li id=item>item</li></ul>\
    <div id=hidden class=gone><b class=icon>x</b>\u{416}</div>";

fn page(rows: usize) -> FontDoc {
    let mut css = String::from(RULES);
    for (family, name, range) in FACES {
        css.push_str(&format!(
            "@font-face{{font-family:{family};src:url(/{name});{range}}}"
        ));
    }
    let rows = "<p><b>row</b></p>".repeat(rows);
    let mut doc = document_with_stylesheet(&css, &format!("{BODY}<div>{rows}</div>"));
    doc.resolve(3);
    assert_eq!(names(&mut doc), ["latin"]);
    doc
}

/// The faces that were requested since the last call.
/// Another flush without a change may not request more.
fn names(doc: &mut FontDoc) -> Vec<String> {
    doc.resolve(2);
    let urls = std::mem::take(&mut doc.requested).into_iter();
    let mut names: Vec<_> = urls
        .map(|url| url.replace("https://fonts.test/", ""))
        .collect();
    names.sort();
    names
}

fn find(doc: &FontDoc, id: &str) -> NodeId {
    let found = doc.doc.query_selector(doc.doc.root(), &format!("#{id}"));
    found.expect("valid selector").expect("an element")
}

fn set_class(doc: &mut FontDoc, id: &str, class: &str) {
    let node = find(doc, id);
    let name = local_name!("class");
    assert!(doc.doc.set_attr(node, name, NamespaceId::None, None, class));
}

fn set_text(doc: &mut FontDoc, id: &str, text: &str) {
    let node = find(doc, id);
    let child = doc.doc.links(node).and_then(|links| links.first_child());
    assert!(doc.doc.set_text(child.expect("a text"), text));
}

fn set_html(doc: &mut FontDoc, id: &str, html: &str) {
    let node = find(doc, id);
    assert!(doc.doc.set_inner_html(node, html));
}

fn hover(doc: &mut FontDoc, id: Option<&str>) {
    let node = id.map(|id| find(doc, id));
    assert!(doc.doc.set_hover_node(node));
}

type Change = fn(&mut FontDoc);

#[test]
fn faces_on_hold_do_not_make_a_change_read_the_page() {
    let changes: [Change; 7] = [
        |doc| hover(doc, Some("link")),
        |doc| hover(doc, None),
        |doc| set_class(doc, "box", "bold"),
        |doc| set_class(doc, "box", ""),
        |doc| set_text(doc, "box", "other LETTERS"),
        |doc| set_html(doc, "item", "<i>new</i> text"),
        |doc| set_html(doc, "hidden", "\u{3A9}"),
    ];
    let visits = |rows: usize| {
        let mut doc = page(rows);
        let visits = changes.map(|change| {
            let before = FLUSH_VISITS.get();
            change(&mut doc);
            doc.resolve_style();
            FLUSH_VISITS.get() - before
        });
        assert!(names(&mut doc).is_empty());
        visits
    };
    let small = visits(200);
    assert!(small.iter().all(|&count| count < 100), "{small:?}");
    assert_eq!(small, visits(2_000));
}

#[test]
fn every_change_that_needs_a_face_requests_it() {
    let cases: [(&str, Change, &[&str]); 9] = [
        ("text", |doc| set_text(doc, "box", "\u{3A9}"), &["greek"]),
        ("markup", |doc| set_html(doc, "box", "\u{3A9}"), &["greek"]),
        (
            "an element",
            |doc| set_html(doc, "box", "<i>\u{416}</i>"),
            &["cyrillic"],
        ),
        ("a font", |doc| set_class(doc, "box", "icon"), &["icons"]),
        (
            "a pseudo-element",
            |doc| set_class(doc, "box", "tag"),
            &["greek"],
        ),
        ("a marker", |doc| set_class(doc, "item", "mark"), &["marks"]),
        (
            "a box",
            |doc| set_class(doc, "hidden", ""),
            &["cyrillic", "icons"],
        ),
        (
            "text without a box",
            |doc| set_html(doc, "hidden", "\u{3A9}"),
            &[],
        ),
        (
            "text that is never shown",
            |doc| set_html(doc, "box", "<title style='display:block'>\u{3A9}</title>"),
            &[],
        ),
    ];
    for (name, change, expected) in cases {
        let mut doc = page(1);
        change(&mut doc);
        assert_eq!(names(&mut doc), expected, "{name}");
    }
}

#[test]
fn a_font_and_a_character_that_never_met_request_nothing() {
    let mut doc = page(1);
    set_class(&mut doc, "box", "solo");
    assert!(names(&mut doc).is_empty(), "no letter of the font");
    set_class(&mut doc, "box", "");
    assert!(names(&mut doc).is_empty());
    set_text(&mut doc, "box", "\u{3A9}");
    assert_eq!(names(&mut doc), ["greek"], "the other font is gone");
    set_class(&mut doc, "item", "solo");
    assert_eq!(names(&mut doc), ["solo"], "now it is back");
}

#[test]
fn a_letter_that_was_only_seen_without_a_box_counts_once_it_shows() {
    let mut doc = page(1);
    set_html(&mut doc, "hidden", "\u{3A9}");
    assert!(names(&mut doc).is_empty());
    set_class(&mut doc, "hidden", "");
    assert_eq!(names(&mut doc), ["greek"]);
}

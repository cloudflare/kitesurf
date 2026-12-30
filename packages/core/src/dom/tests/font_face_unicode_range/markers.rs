// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `::marker` asks for its fonts itself. In these pages no element uses the family, and the
//! text of the item needs other subsets than the marker.

use super::{document_with_stylesheet, fetch_requests, FontDoc};
use crate::wave_doc::FONT_DEMANDS;
use html5ever::local_name;
use wave_dom::{NamespaceId, NodeId};

const LIST: &str = "<ul><li id='item'>item Q</li></ul>";
const FACE: &str = "@font-face{font-family:Icons;src:url(/icons.woff2)}";
const FACE_URL: &str = "https://fonts.test/icons.woff2";

/// Faces of one family by the kind of character they hold. None holds the space, which follows
/// most markers and would ask for its face in nearly every case.
const SUBSETS: &[(&str, &str)] = &[
    ("bullet", "U+2022"),
    ("digit", "U+30-39"),
    ("greek", "U+3B1-3C9"),
    ("icon", "U+E000-E0FF"),
    ("lower", "U+61-7A"),
    ("quote", "U+201C-201D"),
    ("square", "U+25AA"),
    ("upper", "U+41-5A"),
];

fn requested_subsets(rules: &str) -> Vec<String> {
    let mut css = String::from("li::marker{font-family:Parts}");
    for (name, range) in SUBSETS {
        css.push_str(&format!(
            "@font-face{{font-family:Parts;src:url(/{name});unicode-range:{range}}}"
        ));
    }
    css.push_str(rules);
    let mut requests = fetch_requests(&css, LIST);
    requests.sort();
    let name = |url: String| url.replace("https://fonts.test/", "");
    requests.into_iter().map(name).collect()
}

fn find(doc: &FontDoc, selector: &str) -> NodeId {
    doc.doc
        .query_selector(doc.doc.root(), selector)
        .expect("selector")
        .expect("element")
}

#[test]
fn a_font_that_only_a_marker_uses_is_requested() {
    for rule in [
        "li::marker{font-family:Icons;content:'\\e001 '}",
        "li::marker{font-family:Icons}",
        "li::marker{font-family:Icons;content:counter(list-item)}",
        "p{display:list-item}p::marker{font-family:Icons}",
    ] {
        let body = format!("{LIST}<p>text</p>");
        let requests = fetch_requests(&format!("{FACE}{rule}"), &body);
        assert_eq!(requests, [FACE_URL], "{rule}");
    }
}

#[test]
fn the_text_of_the_marker_selects_the_subset() {
    for (rules, expected) in [
        ("", &["bullet"][..]),
        ("li{list-style-type:square}", &["square"]),
        ("li{list-style-type:decimal}", &["digit"]),
        // A value outside of the Greek range counts in decimal, and nothing has counted yet
        // when the fonts are requested.
        ("li{list-style-type:lower-greek}", &["digit", "greek"]),
        ("li{list-style-type:'\\e001 '}", &["icon"]),
        (
            "@counter-style own{system:cyclic;symbols:'\\e001' '\\e002'}\
             li{list-style-type:own}",
            &["icon"],
        ),
        (
            "@counter-style own{system:extends decimal;prefix:'\\e001'}\
             li{list-style-type:own}",
            &["digit", "icon"],
        ),
        ("li::marker{content:'\\e001 '}", &["icon"]),
        (
            "li::marker{content:'a' counter(list-item)}",
            &["digit", "lower"],
        ),
        ("li::marker{content:open-quote}", &["quote"]),
    ] {
        assert_eq!(requested_subsets(rules), expected, "{rules}");
    }
}

#[test]
fn a_marker_that_draws_no_text_requests_nothing() {
    for rules in [
        "li{display:block}",
        "ul{display:none}",
        "ul{list-style-type:none}",
        "ul{list-style-image:linear-gradient(red,red)}",
        "li::marker{content:none}",
        "li::marker{content:''}",
    ] {
        let css = format!("{FACE}li::marker{{font-family:Icons}}{rules}");
        assert!(fetch_requests(&css, LIST).is_empty(), "{rules}");
    }
    for selector in ["li.other::marker", "ul::marker"] {
        let css = format!("{FACE}{selector}{{font-family:Icons}}");
        assert!(fetch_requests(&css, LIST).is_empty(), "{selector}");
    }
}

#[test]
fn a_marker_rule_that_matches_later_requests_the_font_then() {
    let css = format!("{FACE}li.on::marker{{font-family:Icons}}");
    let mut doc = document_with_stylesheet(&css, LIST);
    doc.resolve(2);
    assert!(doc.requests().is_empty());
    let item = find(&doc, "#item");
    doc.doc
        .set_attr(item, local_name!("class"), NamespaceId::None, None, "on");
    doc.resolve_style();
    assert_eq!(doc.requests(), [FACE_URL]);
}

#[test]
fn a_stylesheet_that_adds_a_marker_rule_requests_the_font_then() {
    let mut doc = document_with_stylesheet(FACE, LIST);
    doc.resolve(2);
    assert!(doc.requests().is_empty());
    let style = doc
        .doc
        .create_element(local_name!("style"), NamespaceId::Html, None);
    let rule = doc.doc.create_text("li::marker{font-family:Icons}");
    doc.doc.append_child(style, rule);
    let head = find(&doc, "head");
    doc.doc.append_child(head, style);
    doc.resolve_style();
    assert_eq!(doc.requests(), [FACE_URL]);
}

#[test]
fn a_long_list_asks_for_each_marker_font_once() {
    let subset = "@font-face{font-family:Icons;src:url(/icons);unicode-range:U+E000-E0FF}";
    for (rule, expected) in [
        ("li::before{content:'x'}", 0),
        ("li::marker{font-family:Icons}", 1),
        (
            "li::marker{font-family:Icons}li:nth-child(even)::marker{font-weight:700}",
            2,
        ),
    ] {
        let list = format!("<ul>{}</ul>", "<li>item</li>".repeat(300));
        let mut doc = document_with_stylesheet(&format!("{subset}{rule}"), &list);
        doc.resolve(1);
        FONT_DEMANDS.set(0);
        doc.doc.flush_needed_font_faces();
        assert_eq!(FONT_DEMANDS.get(), expected, "{rule}");
        assert!(doc.requests().is_empty(), "no icon to show: {rule}");
    }
}

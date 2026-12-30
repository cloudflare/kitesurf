// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `::first-letter` must look exactly like an element around the same letter, although its
//! text stays part of the text node that the page wrote.

use super::pseudo_boxes::{dom, inked, pixels};
use crate::DomHandle;

fn page(css: &str, body: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0;background:#fff;color:#00f;\
         font:16px/20px monospace}}p{{margin:0}}{css}</style>{body}"
    )
}

fn assert_paints_like_a_child(css: &str, before: &str, letter: &str, after: &str, style: &str) {
    let rule = format!("{css}#a::first-letter{{{style}}}");
    let body = format!("<p id=a>{before}{letter}{after}</p>");
    let pseudo = pixels(&dom(&page(&rule, &body)));
    let child_rule = format!("{css}.letter{{{style}}}");
    let body = format!("<p id=a>{before}<span class=letter>{letter}</span>{after}</p>");
    let element = pixels(&dom(&page(&child_rule, &body)));
    assert!(inked(&element) > 0, "the case draws nothing: {style}");
    assert!(
        pseudo == element,
        "{{{style}}} drew {} pixels as a first letter, {} as a child",
        inked(&pseudo),
        inked(&element)
    );
}

#[test]
fn an_inline_letter_paints_in_its_own_style() {
    for style in [
        "color:red",
        "-webkit-text-fill-color:red",
        "color:red;font-size:32px",
        "color:red;font-weight:700",
        "color:red;font-size:32px;line-height:10px",
        "color:red;vertical-align:super",
        "color:red;text-transform:uppercase",
        "color:red;text-decoration:underline",
        "color:red;opacity:.5",
        "background:red",
        "background:linear-gradient(red,lime);padding:0 6px",
        "margin:0 9px;padding:0 4px;border:2px solid maroon;border-radius:4px",
    ] {
        assert_paints_like_a_child("", "", "h", "ello world", style);
        assert_paints_like_a_child("", "", "\u{201c}H", "ello\u{201d}", style);
        assert_paints_like_a_child("#a{width:60px}", "", "h", "ello wide world", style);
    }
}

#[test]
fn a_letter_kerns_with_the_text_after_it() {
    let css = "#a{font-family:sans-serif}";
    assert_paints_like_a_child(css, "", "A", "VATAR", "color:red");
}

#[test]
fn a_larger_letter_makes_its_line_as_high_as_a_child_does() {
    let height = |rule: &str, body: &str| {
        let live = dom(&page(rule, body));
        let node = live.query_selector("p").unwrap() as u32;
        live.test_bounding_rect(node).3
    };
    let letter = height("p::first-letter{font-size:32px}", "<p>Hello world</p>");
    let child = height("span{font-size:32px}", "<p><span>H</span>ello world</p>");
    assert_eq!((letter, child), (26.0, 26.0));
}

#[test]
fn a_floated_letter_paints_as_a_drop_cap() {
    let body = "ello world, this is a text of several lines";
    for style in [
        "color:red;font-size:48px;line-height:40px",
        "color:red;font-size:48px;line-height:40px;padding:4px 6px 0 0",
        "background:red;margin:4px;padding:2px;border:2px solid maroon",
        "color:red;font-size:40px;line-height:1;text-shadow:2px 2px lime",
        "color:red;font-size:40px;line-height:1;opacity:.5",
    ] {
        for side in ["left", "right"] {
            let style = format!("float:{side};{style}");
            assert_paints_like_a_child("", "", "H", body, &style);
        }
    }
}

#[test]
fn a_letter_inside_an_inline_element_keeps_the_style_around_it() {
    let css = "b{color:red}";
    for style in ["font-size:32px", "text-transform:uppercase"] {
        assert_paints_like_a_child(css, "<b>", "h", "ello</b> world", style);
    }
    let css = "b{background:#ddf}";
    assert_paints_like_a_child(css, "<b>", "h", "ello</b> world", "background:red");
}

#[test]
fn a_letter_ignores_the_text_fill_that_it_overrides() {
    let css = "#a{color:#000;-webkit-text-fill-color:red}";
    let rule = format!("{css}#a::first-letter{{-webkit-text-fill-color:#000}}");
    let drawn = pixels(&dom(&page(&rule, "<p id=a>H</p>")));
    assert_eq!(inked(&drawn), 0);
}

#[test]
fn a_restyled_or_edited_letter_matches_a_fresh_page() {
    let css = ".a::first-letter{color:red}.b::first-letter{color:green}\
               .c::first-letter{float:left;color:red;font-size:40px;line-height:1}";
    let html = |class: &str, text: &str| page(css, &format!("<p id=p class='{class}'>{text}</p>"));
    let live = dom(&html("", "Hello world"));
    let node = live.query_selector("#p").unwrap() as u32;
    let text = live.child_ids(node)[0];
    for class in ["a", "b", "c", "a", ""] {
        live.set_attribute(node, "class", class);
        live.resolve_layout();
        let fresh = pixels(&dom(&html(class, "Hello world")));
        assert!(pixels(&live) == fresh, "class {class:?}");
        assert_eq!(inked(&fresh) == 0, class.is_empty(), "class {class:?}");
    }
    live.set_attribute(node, "class", "c");
    for value in ["\u{201c}Yes\u{201d} or no", " ", "World"] {
        assert!(live.set_node_text(text, value));
        live.resolve_layout();
        let fresh = pixels(&dom(&html("c", value)));
        assert!(pixels(&live) == fresh, "text {value:?}");
    }
}

#[test]
fn a_recolored_letter_repaints_without_layout() {
    let css = "#b::first-letter{color:#00f}#b.on::first-letter{color:red}";
    let live = dom(&page(css, "<p id=b>Hello</p>"));
    live.take_damage_summary();
    let node = live.query_selector("#b").unwrap() as u32;
    live.set_attribute(node, "class", "on");
    live.resolve_layout();
    let summary: serde_json::Value =
        serde_json::from_str(&live.take_damage_summary()).expect("damage summary");
    assert_eq!(summary["layout"], serde_json::json!([]), "{summary}");
    assert!(inked(&pixels(&live)) > 0);
}

#[test]
fn a_letter_requests_its_background_image() {
    let css = "#a::first-letter{background:url(/letter.png)}";
    let live = DomHandle::new(&page(css, "<p id=a>Hello</p>"), "https://test.example/");
    live.resolve_layout();
    assert_eq!(live.pending_images_count(), 1);
}

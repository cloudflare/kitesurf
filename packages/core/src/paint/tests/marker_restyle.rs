// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::pseudo_boxes::{dom, pixels};
use crate::{DomHandle, test_support::query_selector_id};

const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");

fn page(rules: &str, list: &str, item: &str) -> String {
    format!(
        "<!doctype html><style>body,ul{{margin:0;color:#00f;font:16px/20px serif}}\
         ul{{padding:0 0 0 60px}}{rules}</style><ul id=list class='{list}'>\
         <li id=item class='{item}'>item<li>last</ul>"
    )
}

fn set_class(dom: &DomHandle, selector: &str, class: &str) {
    dom.set_attribute(query_selector_id(dom, selector), "class", class);
    dom.resolve_layout();
}

fn item_height(dom: &DomHandle) -> f32 {
    dom.test_bounding_rect(query_selector_id(dom, "#item")).3
}

#[test]
fn an_item_grows_and_shrinks_with_its_marker() {
    let rules = "li.on::marker{font-size:40px}";
    let raised = item_height(&dom(&page(rules, "", "on")));
    assert!(raised > 24.0, "a larger marker raises the line: {raised}");
    let live = dom(&page(rules, "", ""));
    assert_eq!(item_height(&live), 20.0);
    for (class, height) in [("on", raised), ("", 20.0), ("on", raised)] {
        set_class(&live, "#item", class);
        assert_eq!(item_height(&live), height, "class {class:?}");
    }
}

#[test]
fn every_marker_change_matches_a_fresh_page() {
    let steps = [
        "size", "line", "color", "text", "mono", "none", "size", "none", "text", "count", "",
        "clear", "empty", "",
    ];
    for position in ["outside", "inside"] {
        let rules = format!(
            "ul{{list-style:disc {position}}}li{{padding:2px 0 2px 5px}}\
             li.size::marker{{font-size:40px}}li.line::marker{{line-height:50px}}\
             li.color::marker{{color:red}}li.clear::marker{{color:transparent}}\
             li.text::marker{{content:'>> '}}li.none::marker{{content:none}}\
             li.mono::marker{{content:'>> ';font-family:monospace}}li.empty::marker{{content:''}}\
             li.count::marker{{counter-increment:list-item 4;content:counter(list-item) ' '}}"
        );
        let plain = pixels(&dom(&page(&rules, "", "")));
        let live = dom(&page(&rules, "", ""));
        for class in steps {
            set_class(&live, "#item", class);
            let fresh = pixels(&dom(&page(&rules, "", class)));
            assert!(pixels(&live) == fresh, "{position} {class:?}");
            assert_eq!(fresh == plain, class.is_empty(), "{position} {class:?}");
        }
    }
}

#[test]
fn a_recolored_marker_repaints_without_a_layout() {
    for position in ["outside", "inside"] {
        for other in ["", "li::marker{color:lime}"] {
            let rules =
                format!("ul{{list-style:disc {position}}}{other}li.on::marker{{color:red}}");
            let live = dom(&page(&rules, "", ""));
            live.take_damage_summary();
            set_class(&live, "#item", "on");
            let has_layout = live.doc_for_test().borrow().last_resolve_layout_changed;
            assert!(!has_layout, "{rules}");
            let summary: serde_json::Value =
                serde_json::from_str(&live.take_damage_summary()).expect("damage summary");
            let item = serde_json::json!([query_selector_id(&live, "#item")]);
            assert_eq!(summary["layout"], serde_json::json!([]), "{summary}");
            assert_eq!(
                summary["ink"], item,
                "the marker is outside the box: {summary}"
            );
            let fresh = pixels(&dom(&page(&rules, "", "on")));
            assert!(pixels(&live) == fresh, "{rules}");
        }
    }
}

#[test]
fn a_restyled_marker_lays_out_only_its_item_again() {
    let items: String = (0..60).map(|i| format!("<li id=i{i}>item")).collect();
    let live = dom(&format!(
        "<!doctype html><style>body,ul{{margin:0;font:16px/20px serif}}\
         li.size::marker{{font-size:40px}}li.text::marker{{content:'>> '}}\
         li.wide::marker{{content:'>>>> '}}</style><ul>{items}</ul>"
    ));
    live.set_viewport(400, 2000);
    live.resolve_layout();
    for class in ["size", "", "text", "wide", ""] {
        set_class(&live, "#i30", class);
        let hits = live.doc_for_test().borrow().layout.last_cache_hits();
        assert_eq!(hits, 59, "the other items are reused after class {class:?}");
    }
}

#[test]
fn a_class_on_the_list_restyles_the_markers() {
    for rules in [
        "ul.on li::marker{font-size:40px}",
        "ul.on{--size:40px}li::marker{font-size:var(--size,16px)}",
        "ul.on{--text:'>> '}li::marker{content:var(--text,'- ')}",
        "ul.on{--color:red}li::marker{color:var(--color,lime)}",
    ] {
        let live = dom(&page(rules, "", ""));
        for class in ["on", ""] {
            set_class(&live, "#list", class);
            let fresh = pixels(&dom(&page(rules, class, "")));
            assert!(pixels(&live) == fresh, "{rules} with class {class:?}");
        }
    }
}

#[test]
fn a_stylesheet_that_comes_and_goes_restyles_the_markers() {
    let plain = pixels(&dom(&page("", "", "")));
    for rule in [
        "li::marker{font-size:40px}",
        "li::marker{content:none}",
        "li::marker{color:red}",
    ] {
        let live = dom(&page("", "", ""));
        let style = live.create_element("style");
        assert!(live.set_node_text(style, rule));
        assert!(live.append_child_node(query_selector_id(&live, "body"), style));
        live.resolve_layout();
        let fresh = pixels(&dom(&page(rule, "", "")));
        assert!(fresh != plain && pixels(&live) == fresh, "added {rule}");
        assert!(live.remove_node(style));
        live.resolve_layout();
        assert!(pixels(&live) == plain, "removed {rule}");
    }
}

#[test]
fn a_font_that_arrives_lays_the_marker_out_again() {
    for position in ["outside", "inside"] {
        // Later documents of this thread start with every font that an earlier one received, so
        // the last page has its font from the start, and each position needs its own family.
        let rules = format!(
            "@font-face{{font-family:marker-{position};src:url(/marker.ttf)}}\
             ul{{list-style-position:{position}}}\
             li.on::marker{{font-family:marker-{position};content:'iii '}}"
        );
        let live = dom(&page(&rules, "", ""));
        assert_eq!(live.net_provider.pending_request_count(), 0, "{position}");
        set_class(&live, "#item", "on");
        assert_eq!(live.net_provider.pending_request_count(), 1, "{position}");
        let fallback = pixels(&live);
        assert!(live.deliver_resource(1, MONO.to_vec()));
        let arrived = pixels(&live);
        assert!(arrived != fallback, "{position}: the font shows");
        let fresh = pixels(&dom(&page(&rules, "", "on")));
        assert!(arrived == fresh, "{position}");
    }
}

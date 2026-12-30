// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rects of nodes that own no fragment, such as a link around a block. They come from the
//! fragments inside the node, which an incremental edit moves.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const NODES: [&str; 6] = [
    "#link",
    "#custom",
    "#contents",
    "#split",
    "#inline",
    "#across",
];

fn page(first_style: &str) -> String {
    format!(
        "<!DOCTYPE html><style>body {{ margin: 0 }} .card {{ height: 40px; width: 200px }}\
         .columns {{ columns: 2; width: 90px }} #contents {{ display: contents }}</style>\
         <body><p id=first style='{first_style}'>top</p>\
         <a id=link>\n<div class=card>card</div>\n</a>\
         <x-card id=custom><div class=card>card</div></x-card>\
         <div id=contents><div class=card>card</div></div>\
         <section><a id=split>before<div class=card>card</div>after</a></section>\
         <p>text <span id=inline>inline</span></p><div class=columns><p>\
         <span id=across>one two three four five six seven eight nine ten</span></p></div>"
    )
}

fn open(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rects(dom: &DomHandle) -> Vec<String> {
    let rect = |selector: &&str| {
        let node = query_selector_id(dom, selector);
        let offset = dom.offset_metrics_for(node).expect("offset metrics");
        let offset = (offset.top, offset.left, offset.width, offset.height);
        format!("{selector} {:?} {offset:?}", dom.test_bounding_rect(node))
    };
    NODES.iter().map(rect).collect()
}

#[test]
fn boxless_nodes_after_an_edit_match_a_fresh_page() {
    let dom = open(&page("height:10px"));
    let link = query_selector_id(&dom, "#link");
    let before = dom.test_bounding_rect(link);
    assert_eq!((before.2, before.3), (800.0, 40.0));
    let first = query_selector_id(&dom, "#first");
    assert!(dom.set_attribute(first, "style", "height:75px"));
    dom.resolve_layout();
    assert_eq!(dom.test_bounding_rect(link).1, before.1 + 65.0);
    assert_eq!(rects(&dom), rects(&open(&page("height:75px"))));
}

#[test]
fn an_inline_across_columns_is_as_large_as_all_its_pieces() {
    let dom = open(&page(""));
    let across = query_selector_id(&dom, "#across");
    let (_, _, width, height) = dom.test_bounding_rect(across);
    assert!(width > 90.0 / 2.0, "it is in both columns: {width}");
    let offset = dom.offset_metrics_for(across).expect("offset metrics");
    let close = |a: f64, b: f32| (a - f64::from(b)).abs() < 0.01;
    let same = close(offset.width, width) && close(offset.height, height);
    let offset = (offset.width, offset.height);
    assert!(same, "{width}x{height}, offset {offset:?}");
}

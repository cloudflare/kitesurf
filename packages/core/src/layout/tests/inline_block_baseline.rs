// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-block baseline uses its last line box, including a block child's line.
//! See CSS 2.1 §10.8.1.

#![cfg(test)]

use crate::DomHandle;

/// Line baselines of `sel`'s inline formatting context, in its own coordinates.
fn line_baselines(dom: &DomHandle, sel: &str) -> Vec<f32> {
    let id = dom.query_selector(sel).unwrap() as u32;
    let node = dom.resolve_node_id(id).expect("node exists");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .expect("a layout fragment");
    let fragment = tree.get(frag_id).expect("a layout fragment");
    tree.lines_for(fragment)
        .iter()
        .map(|line| line.rect.y + line.baseline)
        .collect()
}

#[test]
fn inline_block_with_block_child_aligns_on_its_last_line() {
    for (shape, html) in [
        (
            "block child",
            r#"<!DOCTYPE html><ul><li id="li"><div style="display:inline-block"><span><div id="lines">line1<br>line2</div></span></div></li></ul>"#,
        ),
        (
            "own lines",
            r#"<!DOCTYPE html><ul><li id="li"><div id="lines" style="display:inline-block">line1<br>line2</div></li></ul>"#,
        ),
    ] {
        let dom = DomHandle::new(html, "https://test.example/");
        dom.resolve_layout();
        // Every box here starts at the li's origin, so the coordinates agree.
        let inner = line_baselines(&dom, "#lines");
        assert_eq!(inner.len(), 2, "{shape}: two lines");
        let outer = line_baselines(&dom, "#li");
        assert_eq!(
            outer.first().copied(),
            inner.last().copied(),
            "{shape}: the li's line must sit on the inline-block's last line"
        );
    }
}

#[test]
fn a_scroll_container_or_table_inside_an_inline_block_sets_its_baseline() {
    const BOX: &str =
        "border:3px solid;padding:4px;margin:5px 0 9px;width:40px;height:40px;overflow:";
    const TABLE: &str = "<table style=\"border-spacing:0\"><tr><td style=\"padding:0\">\
                         <div style=\"width:20px;height:20px\"></div></table>";
    // Content of a 120px high inline-block, and its baseline from its top.
    let cases = [
        (format!("<div style=\"{BOX}hidden\"></div>"), 68.0),
        (format!("<div style=\"{BOX}auto\">text</div>"), 68.0),
        (format!("q<div style=\"{BOX}hidden\"></div>"), 88.0),
        (format!("<div style=\"{BOX}clip\"></div>"), 120.0),
        (format!("<div style=\"{BOX}clip\">text</div>"), 28.0),
        (TABLE.to_owned(), 120.0),
        (format!("q{TABLE}"), 16.0),
    ];
    for (content, expected) in cases {
        let dom = DomHandle::new(
            &format!(
                "<!DOCTYPE html><style>body{{margin:0;font:20px/20px Ahem}}</style>\
                 <div><span id=m style=\"display:inline-block;width:1px;height:0\"></span>\
                 <div id=g style=\"display:inline-block;width:70px;height:120px\">{content}</div></div>"
            ),
            "https://test.example/",
        );
        super::form_control_baseline::deliver_ahem(&dom);
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let rect = |selector| {
            dom.test_get_inline_aware_rect(crate::test_support::query_selector_id(&dom, selector))
        };
        assert_eq!(rect("#m").1 - rect("#g").1, expected, "{content}");
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Default form control sizes do not inherit the parent element's font.

use crate::DomHandle;

#[test]
fn a_meter_does_not_lay_out_its_children() {
    for tag in ["meter", "progress"] {
        let dom = DomHandle::new(
            &format!(
                "<!DOCTYPE html><div><{tag} style='display:block;height:auto'>\
                 <b style='display:block;height:50px'>text</b></{tag}></div>"
            ),
            "https://test.example/",
        );
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        for selector in ["b", "div"] {
            let id = dom.query_selector(selector).expect("valid selector");
            let height = dom.test_get_inline_aware_rect(id as u32).3;
            assert_eq!(height, 0.0, "{selector} around or in a {tag}");
        }
    }
}

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = document(html);
    let ids = dom.query_selector_all(selector).expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

#[test]
fn form_controls_keep_their_own_default_size_inside_a_large_font() {
    let html = concat!(
        "<div style=\"font:30px serif\">",
        "<b><input></b>",
        "<b><input size=10></b>",
        "<b><textarea></textarea></b>",
        "<b><input type=checkbox></b>",
        "<b><input type=range></b>",
        "</div>",
    );
    let sizes: Vec<[f32; 2]> = rects(html, "input,textarea")
        .into_iter()
        .map(|rect| [rect[2], rect[3]])
        .collect();
    let expected = [
        [156.0, 24.0],
        [86.0, 24.0],
        [182.0, 42.0],
        [13.0, 13.0],
        [129.0, 16.0],
    ];
    assert_eq!(sizes.len(), expected.len());
    for (got, want) in sizes.iter().zip(expected.iter()) {
        assert!(
            (got[0] - want[0]).abs() <= 0.1 && (got[1] - want[1]).abs() <= 0.1,
            "got {got:?}, want {want:?}"
        );
    }
}

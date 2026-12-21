// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box edges lie on the 1/64 px units Chrome stores layout in.

use crate::DomHandle;

#[test]
fn flex_items_end_exactly_at_their_container() {
    let items = "<i style='flex:1'></i>".repeat(7);
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><body style='margin:0'><p style='display:flex;width:55px'>{items}"
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("i").expect("valid selector");
    let mut end = 0.0_f32;
    for id in ids.iter() {
        let node = dom.resolve_node_id(*id as u32).expect("live element");
        let doc = dom.doc_for_test();
        let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
        assert_eq!(rect.x, end, "items meet without a gap");
        end = rect.x + rect.width;
        assert_eq!(
            (end * 64.0).fract(),
            0.0,
            "{end} is a whole number of units"
        );
    }
    assert_eq!(end, 55.0);
}

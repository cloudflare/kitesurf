// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky table parts: a cell is constrained by the table, and a sticky row
//! moves its own box together with the cells inside it.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn pin(dom: &DomHandle, selector: &str) -> (f32, f32) {
    let id = query_selector_id(dom, selector);
    let shift = dom.sticky_shift(id);
    (shift[0], shift[1])
}

const STICKY_TD: &str = r#"<!DOCTYPE html><style>
* { margin: 0 }
.scroller { position: relative; width: 100px; height: 150px; overflow-y: auto }
.pre { height: 100px }
.post { height: 250px }
td { padding: 0 }
td > div { width: 50px; height: 50px }
.sticky { position: sticky; top: 25px }
</style><div class="scroller" id="sc"><div class="pre"></div>
<table style="border-collapse:collapse">
<tr><td><div></div></td></tr><tr><td><div></div></td></tr>
<tr><td id="s" class="sticky"><div></div></td></tr><tr><td><div></div></td></tr>
</table><div class="post"></div></div>"#;

#[test]
fn a_sticky_table_cell_is_constrained_by_the_table() {
    let dom = laid_out(STICKY_TD);
    let scroller = query_selector_id(&dom, "#sc");
    assert!(
        dom.write_scroll_offset(scroller, 0.0, 225.0).is_some(),
        "scroll offset writes"
    );
    dom.resolve_layout();
    assert_eq!(pin(&dom, "#s"), (0.0, 50.0));
}

const STICKY_TR: &str = r#"<!DOCTYPE html><style>
* { margin: 0 }
.scroller { position: relative; width: 100px; height: 150px; overflow-y: auto }
.pre { height: 100px }
.post { height: 250px }
td { padding: 0 }
td > div { width: 50px; height: 50px }
.sticky { position: sticky; top: 25px }
</style><div class="scroller" id="sc"><div class="pre"></div>
<table style="border-collapse:collapse"><tbody>
<tr id="s" class="sticky"><td><div></div></td></tr>
<tr><td><div></div></td></tr><tr><td><div></div></td></tr><tr><td><div></div></td></tr>
</tbody></table><div class="post"></div></div>"#;

fn top(dom: &DomHandle, selector: &str) -> f32 {
    let node = query_selector_id(dom, selector);
    let node = dom.resolve_node_id(node).expect("live node");
    let doc = dom.doc_for_test().borrow();
    wave_layout::query::bounding_client_rect(doc.layout.fragments(), node, doc.layout.scroll())
        .expect("box")
        .y
}

#[test]
fn a_sticky_row_moves_once_with_its_cells() {
    for cell in ["<td>", "<td class=\"sticky\">"] {
        let html = STICKY_TR.replacen("<td>", cell, 1);
        let dom = laid_out(&html);
        let scroller = query_selector_id(&dom, "#sc");
        assert!(dom.write_scroll_offset(scroller, 0.0, 250.0).is_some());
        dom.resolve_layout();
        assert_eq!(pin(&dom, "#s"), (0.0, 150.0), "{cell}");
        assert_eq!(top(&dom, "#s"), 0.0, "{cell}");
        assert_eq!(top(&dom, "#s td"), 0.0, "{cell}");
    }
}

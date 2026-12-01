// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sticky table parts: a cell is constrained by the table, and a sticky row
//! shifts its cells because the row itself has no box.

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
    let doc = dom.doc.borrow();
    let pin = doc
        .as_ref()
        .get_node(crate::blitz_node_id(id))
        .expect("node exists")
        .pin_offset();
    (pin.x, pin.y)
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

#[test]
fn a_sticky_row_shifts_its_cells_inside_the_row_group() {
    let dom = laid_out(STICKY_TR);
    let scroller = query_selector_id(&dom, "#sc");
    assert!(
        dom.write_scroll_offset(scroller, 0.0, 250.0).is_some(),
        "scroll offset writes"
    );
    dom.resolve_layout();
    let cell = query_selector_id(&dom, "#s td");
    let doc = dom.doc.borrow();
    let pin = doc
        .as_ref()
        .get_node(crate::blitz_node_id(cell))
        .expect("cell exists")
        .pin_offset();
    assert_eq!(pin.y, 150.0);
}

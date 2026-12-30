// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A layout-containment box reports the same scroll size for every overflow value.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn scroll_size(display: &str, overflow: &str) -> (f64, f64) {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}#t{{contain:layout;display:{display};height:0;width:0;padding:2px;border:3px solid;overflow:{overflow}}}</style>\
         <div id=t><div style=\"height:2000px\"></div></div>"
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let info = dom
        .read_scroll_info(query_selector_id(&dom, "#t"))
        .expect("scroll info");
    (
        info.client_width + info.scroll_width,
        info.client_height + info.scroll_height,
    )
}

#[test]
fn contain_layout_scroll_size_matches_for_every_overflow() {
    for display in [
        "block",
        "flow-root",
        "inline-block",
        "flex",
        "inline-flex",
        "grid",
        "inline-grid",
    ] {
        for overflow in ["visible", "hidden", "auto", "scroll", "clip"] {
            let (width, height) = scroll_size(display, overflow);
            assert_eq!(width, 4.0, "display {display}, overflow {overflow}");
            assert_eq!(height, 2004.0, "display {display}, overflow {overflow}");
        }
    }
}

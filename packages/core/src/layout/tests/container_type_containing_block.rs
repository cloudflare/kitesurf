// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `container-type` box is not a containing block for fixed or absolute boxes.
//! Chrome places both at the top of the viewport; `contain: layout` is the control that does
//! hold them inside the block.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn laid_out(declaration: &str) -> DomHandle {
    let html = format!(
        r#"<!DOCTYPE html><body style="margin:0">
        <div id="b" style="margin:50px;width:200px;height:120px;{declaration}">
          <div id="f" style="position:fixed;top:0;left:0;width:20px;height:20px"></div>
          <div id="a" style="position:absolute;top:0;left:0;width:20px;height:20px"></div>
        </div></body>"#
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn top(dom: &DomHandle, selector: &str) -> f32 {
    dom.test_bounding_rect(query_selector_id(dom, selector)).1
}

#[test]
fn container_type_does_not_hold_fixed_or_absolute_children() {
    let cases = [
        ("container-type: inline-size", false),
        ("container-type: size", false),
        ("", false),
        ("contain: layout", true),
    ];
    for (declaration, held) in cases {
        let dom = laid_out(declaration);
        let block_top = top(&dom, "#b");
        assert_eq!(block_top, 50.0, "{declaration}: block top");
        let want = if held { block_top } else { 0.0 };
        assert_eq!(top(&dom, "#f"), want, "{declaration}: fixed top");
        assert_eq!(top(&dom, "#a"), want, "{declaration}: absolute top");
        let block = f64::from(query_selector_id(&dom, "#b"));
        let fixed_parent = dom
            .offset_metrics_for(query_selector_id(&dom, "#f"))
            .expect("fixed metrics")
            .parent;
        assert_eq!(
            fixed_parent,
            if held { block } else { -1.0 },
            "{declaration}: fixed offsetParent"
        );
    }
}

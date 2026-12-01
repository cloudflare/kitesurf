// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

fn rect_y(dom: &DomHandle, selector: &str) -> f32 {
    let id = dom.query_selector(selector).expect("selector parses");
    assert!(id > 0, "{selector} must exist");
    dom.test_get_inline_aware_rect(id as u32).1
}

#[test]
fn body_overflow_hidden_collapses_margins_when_root_overflow_is_visible() {
    let visible_html = r#"<!DOCTYPE html>
<html><body style="margin:8px">
  <p style="margin:16px 0">lead</p>
  <div id="grid" style="display:grid;width:100px;height:100px"></div>
</body></html>"#;
    let hidden_html = r#"<!DOCTYPE html>
<html><body style="margin:8px;overflow:hidden">
  <p style="margin:16px 0">lead</p>
  <div id="grid" style="display:grid;width:100px;height:100px"></div>
</body></html>"#;

    let visible_dom = DomHandle::new(visible_html, "https://test.example/");
    visible_dom.resolve_layout();
    let hidden_dom = DomHandle::new(hidden_html, "https://test.example/");
    hidden_dom.resolve_layout();

    let y_visible = rect_y(&visible_dom, "#grid");
    let y_hidden = rect_y(&hidden_dom, "#grid");
    assert!(
        (y_hidden - y_visible).abs() < 0.5,
        "body overflow:hidden with root overflow:visible must collapse margins identically (visible={y_visible}, hidden={y_hidden})"
    );
}

#[test]
fn body_overflow_hidden_establishes_bfc_when_root_overflow_is_not_visible() {
    let visible_html = r#"<!DOCTYPE html>
<html style="overflow:hidden"><body style="margin:8px">
  <p style="margin:16px 0">lead</p>
  <div id="grid" style="display:grid;width:100px;height:100px"></div>
</body></html>"#;
    let hidden_html = r#"<!DOCTYPE html>
<html style="overflow:hidden"><body style="margin:8px;overflow:hidden">
  <p style="margin:16px 0">lead</p>
  <div id="grid" style="display:grid;width:100px;height:100px"></div>
</body></html>"#;

    let visible_dom = DomHandle::new(visible_html, "https://test.example/");
    visible_dom.resolve_layout();
    let hidden_dom = DomHandle::new(hidden_html, "https://test.example/");
    hidden_dom.resolve_layout();

    let y_visible = rect_y(&visible_dom, "#grid");
    let y_hidden = rect_y(&hidden_dom, "#grid");
    assert!(
        (y_hidden - y_visible - 8.0).abs() < 0.5,
        "negative control: when html has overflow:hidden, body overflow:hidden must establish a BFC and not collapse body's 8px margin (visible={y_visible}, hidden={y_hidden})"
    );
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizing and alt text for an `<img>` without a picture.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!(
            concat!(
                "<!DOCTYPE html><style>html,body{{margin:0}}",
                "body{{font:16px/20px Ahem}}</style>{}"
            ),
            html
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "{selector} must match");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

fn assert_size(dom: &DomHandle, selector: &str, want: [f32; 2], what: &str) {
    let got = rect(dom, selector);
    assert!(
        (got[2] - want[0]).abs() < 0.1 && (got[3] - want[1]).abs() < 0.1,
        "{selector} {what}: got {}x{}, want {}x{}",
        got[2],
        got[3],
        want[0],
        want[1]
    );
}

#[test]
fn non_empty_alt_or_title_is_non_replaced_inline_text() {
    let dom = laid_out(
        "<img id=inline alt=hello width=50 height=40>\
         <img id=block alt=hello style=\"display:block\">\
         <img id=title title=hello>",
    );
    let inline = rect(&dom, "#inline");
    assert!(
        (inline[3] - 20.0).abs() < 0.1,
        "inline alt height {}, want one 20px line",
        inline[3]
    );
    assert!(
        inline[2] > 0.0 && inline[2] < 800.0,
        "inline alt width {}, want text width",
        inline[2]
    );
    let block = rect(&dom, "#block");
    assert!(
        (block[2] - 800.0).abs() < 0.1 && (block[3] - 20.0).abs() < 0.1,
        "block alt box {block:?}, want 800x20"
    );
    let title = rect(&dom, "#title");
    assert!(
        (title[3] - 20.0).abs() < 0.1 && title[2] > 0.0,
        "title fallback box {title:?}, want one 20px line"
    );
}

#[test]
fn empty_alt_has_no_size() {
    let dom = laid_out(
        "<img id=a alt=\"\"><img id=b alt=\"\" src=\"\">\
         <img id=c alt=\"\" title=hello>",
    );
    for selector in ["#a", "#b", "#c"] {
        assert_size(&dom, selector, [0.0, 0.0], "empty alt");
    }
}

#[test]
fn no_alt_text_uses_both_given_dimensions() {
    let dom = laid_out(
        "<img id=attrs width=50 height=40>\
         <img id=css style=\"width:60px;height:30px\">",
    );
    assert_size(&dom, "#attrs", [50.0, 40.0], "width and height attributes");
    assert_size(&dom, "#css", [60.0, 30.0], "width and height CSS");
}

#[test]
fn no_alt_text_without_dimensions_uses_src_or_zero() {
    let dom = laid_out("<img id=none><img id=empty src=\"\">");
    assert_size(&dom, "#none", [0.0, 0.0], "no src");
    assert_size(&dom, "#empty", [0.0, 0.0], "empty src");
}

#[test]
fn failed_image_with_src_is_16px_and_width_only_keeps_its_height() {
    let dom = laid_out(
        "<img id=broken src=\"/a.png\">\
         <img id=wide src=\"/b.png\" width=40>",
    );
    assert!(dom.deliver_resource_error(1));
    assert!(dom.deliver_resource_error(2));
    dom.resolve_layout();
    assert_size(&dom, "#broken", [16.0, 16.0], "failed src");
    assert_size(&dom, "#wide", [40.0, 16.0], "failed src with width only");
}

#[test]
fn failed_load_after_first_layout_becomes_16px() {
    let dom = laid_out("<img id=i src=\"/x.png\">");
    assert_size(&dom, "#i", [300.0, 150.0], "while loading");
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    assert_size(&dom, "#i", [16.0, 16.0], "after failed load");
}

#[test]
fn setting_alt_later_rebuilds_the_box() {
    let dom = laid_out("<img id=i src=\"/x.png\">");
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    assert_size(&dom, "#i", [16.0, 16.0], "failed image before alt");
    let img = dom.query_selector("#i").expect("img") as u32;
    assert!(dom.set_attribute(img, "alt", "hello"));
    dom.resolve_layout();
    let got = rect(&dom, "#i");
    assert!(
        (got[3] - 20.0).abs() < 0.1 && got[2] > 0.0,
        "alt set later box {got:?}, want one 20px line"
    );
}

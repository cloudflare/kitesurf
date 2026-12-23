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
fn failed_image_with_one_size_is_as_large_as_its_icon() {
    let dom = laid_out(
        "<img id=broken src=\"/a.png\">\
         <img id=wide src=\"/b.png\" width=40>",
    );
    assert!(dom.deliver_resource_error(1));
    assert!(dom.deliver_resource_error(2));
    dom.resolve_layout();
    assert_size(&dom, "#broken", [16.0, 16.0], "failed src");
    assert_size(&dom, "#wide", [16.0, 16.0], "failed src with width only");
}

/// The size of a failed image after `doctype`, with `attrs` on it.
fn failed_size(doctype: &str, attrs: &str) -> [f32; 2] {
    let dom = DomHandle::new(
        &format!(
            "{doctype}<style>body{{margin:0;font:16px/20px sans-serif}}</style>\
             <div>x<img src=\"/a.png\" {attrs}>y</div>"
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    let got = rect(&dom, "img");
    [got[2], got[3]]
}

#[test]
fn failed_image_without_alt_keeps_its_size_when_both_sides_are_given() {
    for (attrs, want) in [
        ("width=10 height=10", [10.0, 10.0]),
        ("width=40 height=30", [40.0, 30.0]),
        ("title=tt width=40 height=30", [40.0, 30.0]),
        (
            "title=tt style='width:40px;height:30px;border:1px solid;padding:3px'",
            [48.0, 38.0],
        ),
        (
            "width=40 height=30 style='max-width:100%;height:auto'",
            [40.0, 30.0],
        ),
        (
            "title=tt style='width:40px;height:30px;max-width:20px'",
            [20.0, 30.0],
        ),
        ("title=tt style='width:50%;height:20px'", [400.0, 20.0]),
    ] {
        assert_eq!(failed_size("<!DOCTYPE html>", attrs), want, "{attrs}");
    }
    for attrs in ["title=tt width=40", "alt=alt width=40 height=30"] {
        let got = failed_size("<!DOCTYPE html>", attrs);
        assert!(got[0] < 40.0 && got[1] == 20.0, "{attrs}: {got:?}");
    }
}

#[test]
fn failed_image_in_quirks_mode_is_a_square_of_its_one_size() {
    for attrs in [
        "width=40",
        "height=40",
        "title=tt width=40",
        "alt=alt height=40",
    ] {
        assert_eq!(failed_size("", attrs), [40.0, 40.0], "{attrs}");
    }
    assert_eq!(failed_size("", "alt=alt width=40 height=30"), [40.0, 30.0]);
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

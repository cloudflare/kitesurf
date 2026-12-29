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
    assert_size(&dom, "#i", [0.0, 0.0], "while loading");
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

#[test]
fn failed_image_in_flex_column_uses_clamped_width_for_ratio_height() {
    let dom = laid_out(concat!(
        "<div id=f0 style='display:flex;flex-direction:column;align-items:flex-start;width:300px'>",
        "<img id=i0 src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div id=f1 style='display:flex;flex-direction:column;align-items:flex-start;width:300px'>",
        "<img id=i1 src='/nope.png' alt='tt' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div id=f2 style='display:flex;flex-direction:column;align-items:flex-start;width:300px'>",
        "<img id=i2 src='/nope.png' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div id=f3 style='display:flex;flex-direction:column;align-items:stretch;width:300px'>",
        "<img id=i3 src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div id=f4 style='display:flex;flex-direction:column;align-items:flex-start;width:50px'>",
        "<img id=i4 src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div style='display:flex;flex-direction:column;align-items:flex-start;width:300px'>",
        "<img id=explicit src='/nope.png' alt='' width=1000 height=200 style='height:80px;max-width:100%'>",
        "<img id=maxh src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%;max-height:40px'>",
        "<img id=minh src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%;min-height:80px'>",
        "</div>",
    ));
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    for sel in ["#f0", "#i0", "#f1", "#i1", "#f2", "#i2", "#f3", "#i3"] {
        assert_size(&dom, sel, [300.0, 60.0], "flex column ratio height");
    }
    assert_size(&dom, "#f4", [50.0, 10.0], "narrow flex column container");
    assert_size(&dom, "#i4", [50.0, 10.0], "narrow flex column item");
    assert_size(&dom, "#explicit", [300.0, 80.0], "explicit height");
    assert_size(&dom, "#maxh", [300.0, 40.0], "max-height clamp");
    assert_size(&dom, "#minh", [300.0, 80.0], "min-height clamp");
}

#[test]
fn failed_image_in_auto_grid_track_uses_attribute_max_content_width() {
    let dom = laid_out(concat!(
        "<div style='display:grid;width:300px'>",
        "<img id=noalt src='/nope.png' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div style='display:grid;width:300px'>",
        "<img id=empty src='/nope.png' alt='' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div style='display:grid;width:300px'>",
        "<img id=alt src='/nope.png' alt='tt' width=1000 height=200 style='height:auto;max-width:100%'>",
        "</div>",
        "<div style='display:grid;grid-template-columns:auto 1fr;width:300px'>",
        "<div id=auto_item style='width:100px;height:20px'></div>",
        "<div id=fr_item style='height:20px'></div>",
        "</div>",
    ));
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    for sel in ["#noalt", "#empty", "#alt"] {
        assert_size(&dom, sel, [1000.0, 200.0], "auto grid track max-content");
    }
    assert_size(&dom, "#auto_item", [100.0, 20.0], "definite auto track");
    assert_size(&dom, "#fr_item", [200.0, 20.0], "1fr track");
}

#[test]
fn unfetched_lazy_image_reserves_attribute_box_and_zero_without_sizes() {
    let dom = laid_out(concat!(
        "<div style='width:300px'>",
        "<img id=d15 src='/a.png' loading=lazy alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=d16 src='/b.png' loading=lazy alt='tt' width=192 height=108>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=d17 src='/c.png' loading=lazy style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=plain src='/d.png' loading=lazy>",
        "</div>",
    ));
    assert_size(&dom, "#d15", [300.0, 168.75], "unfetched lazy ratio");
    assert_size(&dom, "#d16", [192.0, 108.0], "unfetched lazy attrs");
    assert_size(&dom, "#d17", [300.0, 0.0], "unfetched lazy width:100% only");
    assert_size(&dom, "#plain", [0.0, 0.0], "unfetched lazy no sizes");
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    let failed = rect(&dom, "#d15");
    assert!(
        (failed[3] - 20.0).abs() < 0.1 && failed[2] > 0.0 && failed[2] < 300.0,
        "failed lazy image box {failed:?}, want alt text line"
    );
    assert_size(&dom, "#d16", [192.0, 108.0], "still unfetched");
    assert_size(&dom, "#d17", [300.0, 0.0], "still unfetched");
}

#[test]
fn pending_image_without_both_sizes_has_zero_height() {
    let dom = laid_out(concat!(
        "<img id=w src='/slow.png' width=120 alt='some words here'>",
        "<img id=wh src='/slow2.png' width=120 height=60 alt='some words here'>",
        "<svg id=icon></svg>",
        "<canvas id=cv></canvas>",
    ));
    assert_size(&dom, "#w", [120.0, 0.0], "pending width only");
    assert_size(&dom, "#wh", [120.0, 60.0], "pending width and height");
    assert_size(&dom, "#icon", [300.0, 150.0], "inline svg default");
    assert_size(&dom, "#cv", [300.0, 150.0], "canvas default");
    assert!(dom.deliver_resource_error(1));
    dom.resolve_layout();
    let failed = rect(&dom, "#w");
    assert!(
        (failed[3] - 20.0).abs() < 0.1 && failed[2] > 0.0 && failed[2] < 120.0,
        "failed image box {failed:?}, want alt text line"
    );
}

#[test]
fn lazy_viewport_margin_matches_distance_rule() {
    use crate::wave_doc::{rect_within_lazy_viewport, LAZY_IMAGE_MARGIN_PX};
    use wave_layout::geometry::PhysicalRect;

    let rect = |x, y, width, height| PhysicalRect {
        x,
        y,
        width,
        height,
    };
    let (vw, vh) = (800.0, 600.0);
    assert!(rect_within_lazy_viewport(
        rect(0.0, 0.0, 10.0, 10.0),
        vw,
        vh
    ));
    assert!(rect_within_lazy_viewport(
        rect(0.0, vh + LAZY_IMAGE_MARGIN_PX, 0.0, 0.0),
        vw,
        vh
    ));
    assert!(!rect_within_lazy_viewport(
        rect(0.0, vh + LAZY_IMAGE_MARGIN_PX + 1.0, 0.0, 0.0),
        vw,
        vh
    ));
    assert!(rect_within_lazy_viewport(
        rect(0.0, -LAZY_IMAGE_MARGIN_PX - 10.0, 10.0, 10.0),
        vw,
        vh
    ));
    assert!(!rect_within_lazy_viewport(
        rect(0.0, -LAZY_IMAGE_MARGIN_PX - 11.0, 10.0, 10.0),
        vw,
        vh
    ));
    assert!(rect_within_lazy_viewport(
        rect(vw + LAZY_IMAGE_MARGIN_PX, 0.0, 0.0, 0.0),
        vw,
        vh
    ));
    assert!(!rect_within_lazy_viewport(
        rect(vw + LAZY_IMAGE_MARGIN_PX + 1.0, 0.0, 0.0, 0.0),
        vw,
        vh
    ));
    assert!(!rect_within_lazy_viewport(
        rect(0.0, f32::NAN, 0.0, 0.0),
        vw,
        vh
    ));
}

#[test]
fn far_lazy_image_is_deferred_until_near_viewport() {
    let dom = laid_out(concat!(
        "<div style='width:300px'>",
        "<img id=near src='/near.png' loading=lazy alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px;margin-top:9000px'>",
        "<img id=far src='/far.png' loading=lazy alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=far_eager src='/far_eager.png' loading=eager alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=far_nosrc loading=lazy alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
        "<div style='width:300px'>",
        "<img id=far_emptysrc src='' loading=lazy alt='tt' width=192 height=108 style='width:100%;height:auto'>",
        "</div>",
    ));
    {
        let doc = dom.doc_for_test();
        let doc = doc.borrow();
        assert_eq!(
            doc.pending_image_nodes("https://test.example/near.png")
                .len(),
            1
        );
        assert_eq!(
            doc.pending_image_nodes("https://test.example/far_eager.png")
                .len(),
            1
        );
        assert!(doc
            .pending_image_nodes("https://test.example/far.png")
            .is_empty());
    }
    assert_size(&dom, "#far", [300.0, 168.75], "deferred far lazy image");
    for sel in ["#far_nosrc", "#far_emptysrc"] {
        let box_rect = rect(&dom, sel);
        assert!(
            (box_rect[3] - 20.0).abs() < 0.1 && box_rect[2] > 0.0 && box_rect[2] < 300.0,
            "{sel} box {box_rect:?}, want alt text line"
        );
    }

    dom.set_page_scroll(0.0, 8000.0);
    {
        let doc = dom.doc_for_test();
        let doc = doc.borrow();
        assert_eq!(
            doc.pending_image_nodes("https://test.example/far.png")
                .len(),
            1,
            "scrolling within the lazy margin enqueues the deferred image"
        );
    }
}

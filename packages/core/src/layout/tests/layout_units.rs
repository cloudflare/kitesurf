// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box edges lie on 1/64 px units.

use crate::DomHandle;

/// The width and height of `#x`, in 1/64 px.
fn units(css: &str, body: &str) -> (f32, f32) {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><style>body{{margin:0}}{css}</style>{body}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#x").expect("valid selector");
    let rect = dom.test_get_inline_aware_rect(id as u32);
    // The rect is in whole hundredths of a pixel, which is less than one unit off.
    ((rect.2 * 64.0).round(), (rect.3 * 64.0).round())
}

#[test]
fn lengths_are_cut_to_whole_units() {
    for (style, expected) in [
        ("height:6.4px", 409.0),
        ("height:6.399px", 409.0),
        ("min-height:6.4px", 409.0),
        ("height:20px;max-height:6.4px", 409.0),
        ("padding-top:6.4px", 409.0),
        ("height:calc(6.4px + 0px)", 409.0),
        ("height:calc(3.21px + 3.21px)", 410.0),
        ("height:.4em", 409.0),
        ("height:2.13vh", 817.0),
        (
            "box-sizing:border-box;height:9.7px;padding-top:3.2px",
            620.0,
        ),
    ] {
        let body = format!("<div id=x style='{style}'></div>");
        assert_eq!(units("", &body).1, expected, "{style}");
    }
}

#[test]
fn whole_percentages_do_not_lose_a_unit() {
    for (pct, room, expected) in [("29%", 100.0, 1856.0), ("33.33%", 101.0, 2154.0)] {
        let body = format!("<div style='width:{room}px'><p id=x style='width:{pct}'></p></div>");
        assert_eq!(units("", &body).0, expected, "{pct} of {room}");
        let css = format!("section{{display:grid;width:{room}px;grid-template-columns:{pct} 1fr}}");
        let body = "<section><p id=x></p></section>";
        assert_eq!(units(&css, body).0, expected, "a track of {pct} of {room}");
    }
}

#[test]
fn line_heights_in_pixels_are_rounded_and_numbers_are_cut() {
    for (style, expected) in [
        ("line-height:23.2px", 1485.0),
        ("line-height:1.45em", 1485.0),
        ("line-height:145%", 1485.0),
        ("line-height:1.45", 1484.0),
        ("font-size:15px;line-height:1.43", 1372.0),
    ] {
        let body = format!("<div id=x style='font-size:16px;{style}'>x</div>");
        assert_eq!(units("", &body).1, expected, "{style}");
    }
}

#[test]
fn font_sizes_are_not_rounded() {
    for (size, expected) in [
        ("18.72px", 11980.0),
        ("1.17em", 11980.0),
        ("13.337px", 8535.0),
        ("1.37vw", 7014.0),
        (".123456px", 79.0),
        ("20000px", 6_400_000.0),
    ] {
        let body = format!("<div id=x style='font-size:{size};width:10em'></div>");
        assert_eq!(units("", &body).0, expected, "10em at {size}");
    }
}

#[test]
fn a_percentage_in_a_sum_stays_whole() {
    for (width, expected) in [
        ("calc(20% + 5px)", 2240.0),
        ("calc(70% + 5px)", 7040.0),
        ("max(20%, 1px)", 1920.0),
    ] {
        let body = format!("<div style='width:150px'><div id=x style='width:{width}'></div></div>");
        assert_eq!(units("", &body).0, expected, "{width} of 150px");
    }
}

#[test]
fn a_percentage_taken_away_from_a_padding_stays_whole() {
    for (padding, expected) in [
        ("calc(30px - 1%)", 1600.0),
        ("calc(10px + 1%)", 960.0),
        ("calc(3px - 1%)", 0.0),
    ] {
        let body = format!(
            "<div style='width:500px'><div style='float:left;padding:0 0 0 {padding}'>\
             <div id=x style='width:100%;min-width:1px'></div></div></div>"
        );
        let dom = DomHandle::new(
            &format!("<!DOCTYPE html><body style='margin:0'>{body}"),
            "https://test.example/",
        );
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = dom.query_selector_all("#x").expect("valid selector")[0];
        let node = dom.resolve_node_id(id as u32).expect("live element");
        let rect =
            crate::layout::geometry::bounding_rect_for_node(&dom.doc_for_test().borrow(), node);
        assert_eq!(rect.x * 64.0, expected, "{padding} of 500px");
    }
}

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

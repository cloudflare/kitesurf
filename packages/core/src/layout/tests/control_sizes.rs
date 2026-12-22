// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Natural sizes of form controls, optgroup label rows, and object elements.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn laid_out_with_kssans(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    let bytes = std::fs::read(crate::test_assets::engine_dir().join("public/fonts/NotoSans.ttf"))
        .expect("NotoSans.ttf");
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("KsSans", bytes);
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    dom
}

fn laid_out_with_ahem(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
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

#[track_caller]
fn assert_size(dom: &DomHandle, selector: &str, want: (f32, f32)) {
    let got = rect(dom, selector);
    assert!(
        (got[2] - want.0).abs() < 0.05 && (got[3] - want.1).abs() < 0.05,
        "{selector}: got {}x{}, want {}x{}",
        got[2],
        got[3],
        want.0,
        want.1
    );
}

#[test]
fn date_and_time_controls_size_from_the_font_size() {
    let mut html = String::from("<!DOCTYPE html><style>html,body{margin:0}</style>");
    for (label, size) in [("small", "13.3333"), ("large", "20")] {
        for kind in ["date", "time", "week", "month", "datetime-local"] {
            html.push_str(&format!(
                "<div><input id=\"{kind}-{label}\" type=\"{kind}\" \
                 style=\"font-family:KsSans;font-size:{size}px\"></div>"
            ));
        }
        html.push_str(&format!(
            "<div><input id=\"text-{label}\" type=\"text\" \
             style=\"padding:0;font-family:KsSans;font-size:{size}px\"></div>"
        ));
    }
    let dom = laid_out_with_kssans(&html);
    for (kind, small, large) in [
        ("date", 124.33, 179.0),
        ("time", 77.0, 104.0),
        ("week", 146.33, 213.0),
        ("month", 154.33, 225.0),
        ("datetime-local", 184.33, 267.0),
    ] {
        let text_small = rect(&dom, "#text-small");
        let control_small = rect(&dom, &format!("#{kind}-small"));
        assert!(
            (control_small[2] - small).abs() < 0.05,
            "{kind} at 13.3333px: width {}, want {small}",
            control_small[2]
        );
        assert!(
            (control_small[3] - (text_small[3] + 2.0)).abs() < 0.05,
            "{kind} height {}, text height {} + 2",
            control_small[3],
            text_small[3]
        );
        let text_large = rect(&dom, "#text-large");
        let control_large = rect(&dom, &format!("#{kind}-large"));
        assert!(
            (control_large[2] - large).abs() < 0.05,
            "{kind} at 20px: width {}, want {large}",
            control_large[2]
        );
        assert!(
            (control_large[3] - (text_large[3] + 2.0)).abs() < 0.05,
            "{kind} height at 20px {}, text height {} + 2",
            control_large[3],
            text_large[3]
        );
    }
    let controls = laid_out(concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<div><input id=text></div>",
        "<div><input id=number type=number></div>",
        "<div><input id=fixed type=date style=\"width:100px;box-sizing:border-box\"></div>",
    ));
    assert_size(&controls, "#text", (156.0, 24.0));
    assert_size(&controls, "#number", (156.0, 24.0));
    assert_size(&controls, "#fixed", (100.0, 24.0));
}

#[test]
fn file_control_width_scales_with_font_size() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<div><input id=f10 type=file style=\"font-size:10px\"></div>",
        "<div><input id=f13 type=file style=\"font-size:13.3333px\"></div>",
        "<div><input id=f20 type=file style=\"font-size:20px\"></div>",
        "<div><input id=attrs type=file size=10 value=x style=\"font-size:13.3333px\"></div>",
        "<div><input id=text></div>",
    );
    let dom = laid_out(html);
    assert_size(&dom, "#f10", (195.0, 17.0));
    assert_size(&dom, "#f13", (260.0, 21.0));
    assert_eq!(rect(&dom, "#f20")[2], 389.0, "#f20 width");
    assert_size(&dom, "#attrs", (260.0, 21.0));
    assert_size(&dom, "#text", (156.0, 24.0));
}

#[test]
fn color_control_keeps_its_border_box() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<div><input id=color type=color></div>",
        "<div><input id=padded type=color style=\"padding:10px\"></div>",
        "<div><input id=wide type=color style=\"width:100px\"></div>",
        "<div><input id=checkbox type=checkbox></div>",
        "<div><input id=radio type=radio></div>",
        "<div><input id=range type=range></div>",
    );
    let dom = laid_out(html);
    assert_size(&dom, "#color", (50.0, 27.0));
    assert_size(&dom, "#padded", (50.0, 27.0));
    assert_size(&dom, "#wide", (100.0, 27.0));
    assert_size(&dom, "#checkbox", (13.0, 13.0));
    assert_size(&dom, "#radio", (13.0, 13.0));
    assert_size(&dom, "#range", (129.0, 16.0));
}

#[test]
fn form_controls_reset_inherited_text_properties() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<div><select id=s1 multiple style=\"font:13.3333px KsSans\">",
        "<optgroup id=g1 label=2><option id=o1>3</option></optgroup></select></div>",
        "<div style=\"letter-spacing:1px;word-spacing:1px;line-height:20px;",
        "text-indent:1px;text-transform:lowercase;text-align:justify\">",
        "<select id=s2 multiple style=\"font:13.3333px KsSans\">",
        "<optgroup id=g2 label=2><option id=o2>3</option></optgroup></select></div>",
    );
    let dom = laid_out_with_kssans(html);
    for (id, want) in [
        ("#s1", (31.63, 78.0)),
        ("#g1", (29.63, 38.0)),
        ("#o1", (29.63, 19.0)),
        ("#s2", (31.63, 78.0)),
        ("#g2", (29.63, 38.0)),
        ("#o2", (29.63, 19.0)),
    ] {
        assert_size(&dom, id, want);
    }

    let controls = laid_out_with_kssans(concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<div style=\"letter-spacing:5px\"><span id=spaced>hello</span></div>",
        "<div><span id=plain>hello</span></div>",
        "<div style=\"letter-spacing:5px;word-spacing:5px;line-height:5px;",
        "text-indent:5px;text-transform:uppercase;text-align:right\">",
        "<input id=inside></div>",
        "<div><input id=outside></div>",
        "<div style=\"text-align:right\"><button id=btn>ok</button></div>",
    ));
    assert!(
        rect(&controls, "#spaced")[2] > rect(&controls, "#plain")[2],
        "author letter-spacing still applies to text"
    );
    let inside = rect(&controls, "#inside");
    let outside = rect(&controls, "#outside");
    assert!(
        (inside[2] - outside[2]).abs() < 0.05 && (inside[3] - outside[3]).abs() < 0.05,
        "styled input {inside:?} differs from plain input {outside:?}"
    );
    let button = controls.query_selector("#btn").expect("selector") as u32;
    assert_eq!(
        controls
            .computed_style_value(button, "text-align")
            .as_deref(),
        Some("center")
    );
}

#[test]
fn optgroup_always_reserves_a_label_row() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0;font:16px/19.2px Ahem}</style>",
        "<optgroup id=empty></optgroup>",
        "<optgroup id=label label=abc></optgroup>",
        "<optgroup id=withopt><option>ab</option></optgroup>",
        "<div style=\"line-height:5px\"><optgroup id=empty5></optgroup></div>",
        "<div id=div></div>",
    );
    let dom = laid_out_with_ahem(html);
    assert_size(&dom, "#empty", (800.0, 20.19));
    assert_size(&dom, "#label", (800.0, 20.19));
    assert_size(&dom, "#withopt", (800.0, 40.38));
    assert_size(&dom, "#empty5", (800.0, 20.19));
    assert_size(&dom, "#div", (800.0, 0.0));
}

#[test]
fn object_with_fragment_data_is_replaced() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}</style>",
        "<object id=empty></object>",
        "<object id=hash data=\"#\"></object>",
        "<object id=childparent data=\"#\">",
        "<div id=child style=\"width:40px;height:20px\"></div></object>",
        "<object id=datacomma data=\"data:,\"></object>",
        "<object id=typeonly type=\"image/png\"></object>",
        "<object id=other data=\"nope.png\"></object>",
        "<img id=svg src='data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\" ",
        "width=\"60\" height=\"30\" viewBox=\"0 0 60 30\">",
        "<circle cx=\"30\" cy=\"15\" r=\"10\"/></svg>'>",
    );
    let dom = laid_out(html);
    dom.resolve_layout();
    assert_size(&dom, "#empty", (300.0, 150.0));
    assert_size(&dom, "#hash", (300.0, 150.0));
    assert_size(&dom, "#childparent", (300.0, 150.0));
    let child = rect(&dom, "#child");
    assert!(
        child[2].abs() < 0.05 && child[3].abs() < 0.05,
        "replaced object child {child:?}, want 0x0"
    );
    assert_size(&dom, "#datacomma", (300.0, 150.0));
    assert_size(&dom, "#typeonly", (0.0, 0.0));
    let other = rect(&dom, "#other");
    assert!(
        other[2].abs() < 0.05 && other[3] < 150.0,
        "non-data object stays fallback: {other:?}"
    );
    let svg = rect(&dom, "#svg");
    assert!(
        (svg[2] - 60.0).abs() < 0.5 && (svg[3] - 30.0).abs() < 0.5,
        "svg image intrinsic size: {svg:?}"
    );
}

/// Distance from the top of `input` to the baseline of its line.
fn baseline_of(input: &str) -> f32 {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}div{{font:16px/20px KsSans}}\
         input{{font-family:KsSans}}i{{display:inline-block;width:5px;height:0}}</style>\
         <div><i id=mark></i><input id=t {input}></div>"
    );
    let dom = laid_out_with_kssans(&html);
    let mark = rect(&dom, "#mark");
    mark[1] - rect(&dom, "#t")[1]
}

#[test]
fn controls_sit_on_the_baseline_of_their_text() {
    for (input, want) in [
        ("type=submit", 17.0),
        ("type=reset", 17.0),
        ("type=button value=x", 17.0),
        ("type=button", 17.0),
        ("type=submit style='height:60px'", 35.0),
        ("type=submit style='font-size:20px'", 24.0),
        ("type=text", 17.0),
        ("type=file", 15.0),
        ("type=file style='font-size:20px'", 21.0),
        ("type=file style='padding:10px'", 25.0),
        ("type=color", 21.0),
        ("type=color style='height:60px'", 54.0),
        ("type=checkbox", 13.0),
        ("type=checkbox style='margin:10px;height:30px'", 30.0),
        (
            "type=radio style='appearance:none;margin:5px;width:20px;height:20px'",
            25.0,
        ),
        ("type=range", 16.0),
    ] {
        let got = baseline_of(input);
        assert!((got - want).abs() < 0.05, "{input}: {got}, want {want}");
    }
}

#[test]
fn a_changed_appearance_resizes_and_realigns_the_control() {
    const PAGE: &str = "<!DOCTYPE html><style>body{margin:0;font:16px/20px Ahem}\
        .plain{appearance:none}</style><div><select id=s><option>text</select>\
        <input id=c type=checkbox style=\"width:20px;height:20px;margin:5px\">x</div>";
    let dom = laid_out_with_ahem(PAGE);
    let fresh = laid_out_with_ahem(
        &PAGE
            .replace("<select", "<select class=plain")
            .replace("<input", "<input class=plain"),
    );
    let rects = |dom: &DomHandle| {
        ["#s", "#c"]
            .map(|s| dom.test_get_inline_aware_rect(crate::test_support::query_selector_id(dom, s)))
    };
    let before = rects(&dom);
    for selector in ["#s", "#c"] {
        dom.set_attribute(
            crate::test_support::query_selector_id(&dom, selector),
            "class",
            "plain",
        );
    }
    dom.resolve_layout();
    assert_ne!(before, rects(&fresh));
    assert_eq!(rects(&dom), rects(&fresh));
}

/// A closed select is two pixels taller than its text and indents the options of a group.
#[test]
fn a_closed_select_indents_grouped_options() {
    let dom = laid_out_with_kssans(
        "<!DOCTYPE html><style>select{font:13.3333px KsSans}</style>\
         <select id=a><option>XXX</select><select id=b></select>\
         <select id=c><optgroup label=abc><option></select>\
         <select id=d><optgroup label=abcdefghi><option>XXX</select>\
         <select id=e style='font-size:20px'><optgroup><option>XXX</select>\
         <select id=f style='line-height:40px'><option>XXX</select>\
         <select id=g style='appearance:none'><option>XXX</select>",
    );
    let cases = [
        ("#a", (42.0, 22.0)),
        ("#b", (18.0, 22.0)),
        ("#c", (32.0, 22.0)),
        ("#d", (56.0, 22.0)),
        ("#e", (74.0, 31.0)),
        ("#f", (42.0, 22.0)),
        ("#g", (26.0, 20.0)),
    ];
    for (selector, want) in cases {
        assert_size(&dom, selector, want);
    }
}

/// An image button without a picture shows its text between two fixed gaps of 8px and has no
/// padding or border of its own.
#[test]
fn an_image_button_without_a_picture_is_as_large_as_its_text() {
    let dom = laid_out_with_kssans(
        "<!DOCTYPE html><style>input{font:13.3333px KsSans}</style>\
         <input type=image id=a><input type=image id=b alt=a>\
         <input type=image id=c alt=a style='line-height:40px'>\
         <input type=image id=d alt=a style='width:50px;height:40px'>\
         <input type=image id=e alt=a style='padding:10px;border:3px solid'>\
         <input type=image id=f alt=a style='display:inline-grid'>\
         <input type=image id=g alt=''>",
    );
    let cases = [
        ("#a", (60.48, 18.0)),
        ("#b", (23.48, 18.0)),
        ("#c", (23.48, 40.0)),
        ("#d", (50.0, 40.0)),
        ("#e", (49.48, 44.0)),
        ("#f", (23.48, 18.0)),
        ("#g", (0.0, 0.0)),
    ];
    for (selector, want) in cases {
        assert_size(&dom, selector, want);
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Date, time, file and color inputs have their own natural sizes, not the text field's.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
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

#[test]
fn date_file_and_color_input_natural_sizes() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "input{display:inline-block;margin:0;padding:0;border:0;font-family:Ahem}",
        "</style>",
        "<input id=file10 type=file style=\"font-size:10px\">",
        "<input id=file16 type=file style=\"font-size:16px\">",
        "<input id=file20 type=file style=\"font-size:20px\">",
        "<input id=color type=color>",
        "<input id=date16 type=date style=\"font-size:16px\">",
        "<input id=date20 type=date style=\"font-size:20px\">",
        "<input id=datepad type=date style=\"font-size:16px;padding:3px;border:2px solid\">",
    );
    let dom = laid_out(html);
    for (id, want) in [("#file10", 340.0), ("#file16", 544.0), ("#file20", 680.0)] {
        let width = rect(&dom, id)[2];
        assert!(
            (width - want).abs() < 0.1,
            "{id}: width {width}, want {want}"
        );
    }
    let color = rect(&dom, "#color");
    assert!(
        (color[2] - 50.0).abs() < 0.1 && (color[3] - 27.0).abs() < 0.1,
        "color input border box {color:?}"
    );
    // Ten letters of an em each, two more and an em for the button, and the space around them.
    let date_width = |size: f32| 13.0 * size + 10.0;
    for (id, size) in [("#date16", 16.0_f32), ("#date20", 20.0)] {
        let width = rect(&dom, id)[2];
        let want = date_width(size);
        assert!(
            (width - want).abs() < 0.1,
            "{id}: width {width}, want {want}"
        );
    }
    let padded = rect(&dom, "#datepad");
    let want_padded = date_width(16.0) + 6.0 + 4.0;
    assert!(
        (padded[2] - want_padded).abs() < 0.1,
        "padded date width {}, want {want_padded}",
        padded[2]
    );
}

#[test]
fn a_file_input_holds_its_styled_button() {
    let rows = [
        ("", (544.0, 22.0), 16.0),
        ("font-size:40px", (684.0, 46.0), 35.0),
        ("padding:20px;border:0", (544.0, 56.0), 33.0),
        ("margin-top:20px", (544.0, 42.0), 36.0),
        ("line-height:60px", (544.0, 22.0), 16.0),
        ("line-height:60px;border:1px solid", (544.0, 64.0), 37.0),
        ("display:none", (544.0, 16.0), 13.0),
        ("vertical-align:top;padding:20px 6px", (544.0, 60.0), 13.0),
        (
            "vertical-align:bottom;padding:20px 6px",
            (544.0, 60.0),
            57.0,
        ),
        ("height:60px", (544.0, 60.0), 35.0),
        ("font-size:40px;padding:1px 60px", (792.0, 46.0), 35.0),
    ];
    let mut html = String::from(
        "<!DOCTYPE html><style>body{margin:0}div{display:flow-root;font:16px/20px Ahem}\
         i{display:inline-block;width:4px;height:4px}input{font:16px Ahem}\
         input::file-selector-button{font-family:Ahem}</style>",
    );
    for (index, (css, _, _)) in rows.iter().enumerate() {
        html.push_str(&format!(
            "<style>#t{index}::file-selector-button{{{css}}}</style>\
             <div><i id=r{index}></i><input type=file id=t{index}></div>"
        ));
    }
    let dom = laid_out(&html);
    for (index, (css, size, baseline)) in rows.into_iter().enumerate() {
        let input = rect(&dom, &format!("#t{index}"));
        let marker = rect(&dom, &format!("#r{index}"));
        let got = (input[2], input[3], marker[1] + 4.0 - input[1]);
        assert_eq!(got, (size.0, size.1, baseline), "{css}");
    }
}

#[test]
fn a_file_input_follows_a_class_that_styles_only_its_button() {
    let dom = laid_out(
        "<!DOCTYPE html><style>input{display:block;font:16px Ahem}\
         input::file-selector-button{font-family:Ahem}\
         .big::file-selector-button{font-size:40px}</style><input type=file id=a>",
    );
    assert_eq!(rect(&dom, "#a")[2..], [544.0, 22.0]);
    let input = dom.query_selector("#a").expect("query") as u32;
    dom.set_attribute(input, "class", "big");
    dom.resolve_layout();
    assert_eq!(rect(&dom, "#a")[2..], [684.0, 46.0]);
}

#[test]
fn select_without_native_look_is_as_tall_as_its_line() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "select{appearance:none;margin:0;padding:0;border:0;font-family:Ahem}",
        "</style>",
        "<select id=s16 style=\"font-size:16px\"><option>XXX</option></select>",
        "<select id=s30 style=\"font-size:30px\"><option>XXX</option></select>",
        "<select id=slh style=\"font-size:16px;line-height:30px\"><option>XXX</option></select>",
    );
    let dom = laid_out(html);
    for (id, want) in [("#s16", 16.0), ("#s30", 30.0), ("#slh", 30.0)] {
        let height = rect(&dom, id)[3];
        assert!(
            (height - want).abs() < 0.1,
            "{id}: height {height}, want {want}"
        );
    }
}

#[test]
fn button_input_keeps_its_native_line_until_styled() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "input{font-family:Ahem;font-size:16px;margin:0}",
        "</style>",
        "<input id=plain type=submit value=Go style=\"line-height:40px\">",
        "<input id=red type=submit value=Go style=\"line-height:40px;background:red\">",
        "<input id=border type=submit value=Go style=\"line-height:40px;border-color:red\">",
        "<input id=same type=submit value=Go style=\"line-height:40px;background-color:ButtonFace\">",
        "<input id=pad type=submit value=Go style=\"line-height:40px;padding:0\">",
        "<input id=none type=submit value=Go style=\"line-height:40px;appearance:none\">",
    );
    let dom = laid_out(html);
    for (id, want) in [
        ("#plain", 22.0),
        ("#red", 46.0),
        ("#border", 46.0),
        ("#same", 46.0),
        ("#pad", 20.0),
        ("#none", 46.0),
    ] {
        let height = rect(&dom, id)[3];
        assert!(
            (height - want).abs() < 0.1,
            "{id}: height {height}, want {want}"
        );
    }
}

fn baseline_row(dom: &DomHandle, id: &str) -> f32 {
    rect(dom, &format!("#z{id}"))[1] - rect(dom, &format!("#row{id}"))[1]
}

#[test]
fn image_input_and_clipped_inline_block_use_their_text_baseline() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        ".row{display:flow-root;font:16px/1px Ahem}",
        "input,span{font-family:Ahem;line-height:normal}",
        "</style>",
        "<div class=row id=rowimg>",
        "<input id=img type=image style=\"font-size:10px\">",
        "<span id=zimg style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowclip>",
        "<span id=clip style=\"display:inline-block;overflow:clip\">X</span>",
        "<span id=zclip style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowhide>",
        "<span id=hide style=\"display:inline-block;overflow:hidden\">X</span>",
        "<span id=zhide style=\"display:inline-block;width:0;height:0\"></span></div>",
    );
    let dom = laid_out(html);
    assert_eq!(rect(&dom, "#img")[3], 16.0, "image input keeps a 16px line");
    assert!(
        (baseline_row(&dom, "img") - 8.0).abs() < 0.1,
        "image input baseline"
    );
    assert!(
        (baseline_row(&dom, "clip") - 13.0).abs() < 0.1,
        "clipped inline block baseline"
    );
    assert!(
        (baseline_row(&dom, "hide") - 16.0).abs() < 0.1,
        "hidden inline block baseline"
    );
}

#[test]
fn control_baselines_follow_the_line_inside_the_box() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        ".row{display:flow-root;font:16px/1px Ahem}",
        "input,select{font-family:Ahem;margin:0;line-height:normal}",
        "input:not([type=submit]),select{padding:0;border:0}",
        "</style>",
        "<div class=row id=rowsel>",
        "<select id=sel style=\"appearance:none;height:10px;line-height:10px\">",
        "<option>X</option></select>",
        "<span id=zsel style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowselh>",
        "<select id=selh style=\"appearance:none;height:10px\">",
        "<option>X</option></select>",
        "<span id=zselh style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowtxt>",
        "<input id=txt style=\"height:10px\">",
        "<span id=ztxt style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowsub>",
        "<input id=sub type=submit value=Go style=\"height:10px\">",
        "<span id=zsub style=\"display:inline-block;width:0;height:0\"></span></div>",
    );
    let dom = laid_out(html);
    assert!(
        (baseline_row(&dom, "sel") - 9.0).abs() < 0.1,
        "select follows its line height"
    );
    assert!(
        (baseline_row(&dom, "selh") - 11.0).abs() < 0.1,
        "short select keeps the top of its line"
    );
    assert!(
        (baseline_row(&dom, "txt") - 9.0).abs() < 0.1,
        "short text input centres its line"
    );
    assert!(
        (baseline_row(&dom, "sub") - 14.0).abs() < 0.1,
        "short submit button keeps the top of its line"
    );
}

#[test]
fn an_image_button_is_sized_and_aligned_by_its_label() {
    let rows = [
        (
            "<!DOCTYPE html>",
            "",
            "width:90px;height:50px",
            [90.0, 50.0, 50.0],
        ),
        (
            "<!DOCTYPE html>",
            "alt=''",
            "height:60px;width:30px;padding:3px;margin-bottom:7px",
            [36.0, 66.0, 73.0],
        ),
        (
            "",
            "alt=''",
            "height:60px;width:30px;padding:3px",
            [36.0, 66.0, 66.0],
        ),
        ("", "", "height:60px", [60.0, 60.0, 60.0]),
        (
            "",
            "alt=hello",
            "width:90px;height:50px",
            [90.0, 50.0, 50.0],
        ),
        ("", "", "width:90px", [90.0, 90.0, 90.0]),
    ];
    for (doctype, attrs, css, want) in rows {
        let dom = laid_out(&format!(
            "{doctype}<style>body{{margin:0;font:16px/20px Ahem}}input{{margin:0}}</style>\
             <div style='display:flow-root'>\
             <i id=r style='display:inline-block;width:4px;height:4px'></i>\
             <input type=image id=t {attrs} style='{css}'></div>"
        ));
        let (input, marker) = (rect(&dom, "#t"), rect(&dom, "#r"));
        let got = [input[2], input[3], marker[1] + 4.0 - input[1]];
        assert_eq!(got, want, "{doctype} {attrs} {css}");
    }
}

#[test]
fn a_select_line_is_centred_or_starts_at_the_top() {
    for (height, want) in [(10, 14.0), (20, 14.5), (30, 19.5)] {
        let dom = laid_out(&format!(
            "<!DOCTYPE html><style>body{{margin:0}}</style><div style='display:flow-root'>\
             <i id=r style='display:inline-block;width:4px;height:4px'></i>\
             <select id=t style='appearance:none;border:0;padding:0;font:16px/19px Ahem;\
             height:{height}px'><option>X</select></div>"
        ));
        let got = rect(&dom, "#r")[1] + 4.0 - rect(&dom, "#t")[1];
        assert!(
            (got - want).abs() < 0.05,
            "{height}px: got {got}, want {want}"
        );
    }
}

#[test]
fn color_input_baseline_uses_the_swatch_middle_when_small() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        ".row{display:flow-root;font:16px/1px Ahem}",
        "input{font-family:Ahem}",
        "</style>",
        "<div class=row id=rowpad>",
        "<input id=pad type=color style=\"padding:10px\">",
        "<span id=zpad style=\"display:inline-block;width:0;height:0\"></span></div>",
        "<div class=row id=rowdef>",
        "<input id=def type=color>",
        "<span id=zdef style=\"display:inline-block;width:0;height:0\"></span></div>",
    );
    let dom = laid_out(html);
    assert!(
        (baseline_row(&dom, "pad") - 15.5).abs() < 0.1,
        "padded color input baseline"
    );
    assert!(
        (baseline_row(&dom, "def") - 21.0).abs() < 0.1,
        "default color input baseline"
    );
}

#[test]
fn text_fields_with_content_sizing_are_as_big_as_their_text() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}",
        "input,textarea{display:block;margin:0;padding:0;border:0;font:10px/10px Ahem}",
        "input,textarea{field-sizing:content}</style>",
        "<textarea id=short rows=5 cols=3>abcd</textarea>",
        "<textarea id=empty></textarea>",
        "<textarea id=hint placeholder=abcdef></textarea>",
        "<textarea id=lines>ab\nabc\na</textarea>",
        "<div style=\"width:100px\"><textarea id=wraps>one two three four</textarea></div>",
        "<textarea id=least style=\"width:100px;min-height:64px\">ab</textarea>",
        "<input id=input size=4 value=ab>",
        "<textarea id=fixed style=\"field-sizing:fixed;width:50px;height:30px\">ab</textarea>",
    );
    let dom = laid_out(html);
    for (id, want) in [
        ("#short", [40.0, 10.0]),
        ("#empty", [1.0, 10.0]),
        ("#hint", [60.0, 10.0]),
        ("#lines", [30.0, 30.0]),
        ("#wraps", [100.0, 20.0]),
        ("#least", [100.0, 64.0]),
        ("#input", [20.0, 10.0]),
        ("#fixed", [50.0, 30.0]),
    ] {
        let [_, _, width, height] = rect(&dom, id);
        assert!(
            (width - want[0]).abs() < 0.1 && (height - want[1]).abs() < 0.1,
            "{id}: got {width} x {height}, want {want:?}"
        );
    }
}

#[test]
fn a_field_with_content_sizing_grows_with_its_text() {
    let dom = laid_out(concat!(
        "<!DOCTYPE html><style>html,body{margin:0}",
        "textarea{display:block;padding:0;border:0;font:10px/10px Ahem;field-sizing:content}",
        "</style><textarea id=t>ab</textarea><div id=after>x</div>",
    ));
    let id = dom.query_selector("#t").expect("valid selector");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    dom.doc_for_test()
        .borrow_mut()
        .dom
        .set_text_input_value(node, "abcde\nf");
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    let field = rect(&dom, "#t");
    assert_eq!([field[2], field[3]], [50.0, 20.0]);
    assert_eq!(rect(&dom, "#after")[1], 20.0);
}

#[test]
fn a_submit_input_in_a_grid_is_as_wide_as_its_label() {
    let dom = laid_out(concat!(
        "<!DOCTYPE html><style>html,body{margin:0}",
        "div{display:grid;grid-template-columns:auto auto;justify-content:start}",
        "input{margin:0;padding:0;border:0;font:10px/10px Ahem}</style>",
        "<div><input id=a type=submit value=abcdefghij><input id=b type=submit value=ab></div>",
    ));
    assert_eq!(rect(&dom, "#a")[2], 100.0);
    assert_eq!(rect(&dom, "#b")[0], 100.0);
}

#[test]
fn split_inline_keeps_its_generated_content_around_blocks() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0}",
        "body{font:16px/16px Ahem}",
        "#s::before{content:\"B\"}",
        "#s::after{content:\"A\"}",
        ".b{display:flow-root;height:20px}",
        "</style>",
        "<span id=s><div class=b id=block></div></span>",
        "<div id=after style=\"height:10px\"></div>",
    );
    let dom = laid_out(html);
    assert!(
        (rect(&dom, "#block")[1] - 16.0).abs() < 0.1,
        "the block starts below the leading line"
    );
    assert!(
        (rect(&dom, "#after")[1] - 52.0).abs() < 0.1,
        "the next block starts below the trailing line"
    );
}

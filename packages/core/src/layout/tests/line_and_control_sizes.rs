// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes of controls in flex containers, inline buttons, baselines and lines that avoid an orphan.

use super::sizing_rules::assert_page;
use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>*{box-sizing:border-box}\
    body{margin:0;font:16px/20px sans-serif}input,select,button{padding:0;border:0;margin:0}\
    s{display:block;width:60px;height:10px;flex:none}b{display:inline-block;height:9px}\
    .r{display:flex;height:20px}.z{font-size:0;line-height:0}</style>";

fn assert_boxes(html: &str, want: &str) {
    assert_page(&format!("{STYLE}{html}"), want);
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let node = dom.query_selector(selector).expect("selector");
    dom.test_get_inline_aware_rect(node as u32)
}

const SERIF_FONT: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSerif.ttf");

#[test]
fn a_percentage_width_lets_a_text_control_shrink_but_not_a_check_box() {
    assert_boxes(
        "<div class=r style='width:100px'><input id=a style='width:100%'><s id=as></s></div>\
         <div class=r style='width:40px'><input id=b style='width:100%'></div>\
         <div class=r style='width:min-content'><select id=c style='width:100%'></select>\
         <s id=cs></s></div>\
         <div class=r style='width:min-content'><input id=d type=checkbox style='width:100%'>\
         <s id=ds></s></div>",
        "a: 0 0 40 20
         as: 40 0 60 10
         b: 0 20 40 20
         c: 0 40 0 20
         cs: 0 40 60 10
         d: 0 60 13 20
         ds: 13 60 60 10",
    );
}

#[test]
fn a_percentage_width_in_a_grid_compresses_controls_but_not_an_image() {
    let row = |id: &str, item: &str| {
        format!(
            "<div style='display:grid;grid-template-columns:auto auto;width:min-content'>\
             {item}<s id={id}s></s></div>"
        )
    };
    assert_boxes(
        &[
            row(
                "cb",
                "<input id=cb type=checkbox style='width:100%;height:10px'>",
            ),
            row("txt", "<input id=txt style='width:100%;height:10px'>"),
            row(
                "mw",
                "<input id=mw style='width:100%;min-width:50px;height:10px'>",
            ),
            row(
                "calc",
                "<input id=calc style='width:calc(100% + 1px);height:10px'>",
            ),
            row(
                "color",
                "<input id=color type=color style='width:100%;height:10px'>",
            ),
            row("img", "<img id=img style='width:100%;height:10px'>"),
        ]
        .concat(),
        "cb: 0 0 13 10
         cbs: 13 0 60 10
         txt: 0 10 0 10
         txts: 0 10 60 10
         mw: 0 20 50 10
         mws: 50 20 60 10
         calc: 0 30 2 10
         calcs: 1 30 60 10
         color: 0 40 6 10
         colors: 6 40 60 10
         img: 0 50 0 10
         imgs: 0 50 60 10",
    );
}

#[test]
fn negative_margins_of_a_flex_container_make_its_parent_narrower() {
    assert_boxes(
        "<div class=z><span style='display:inline-block' id=a>\
         <div class=r style='margin-left:-26px'><s></s></div></span></div>\
         <div class=z><span style='display:inline-block' id=c>\
         <div class=r style='margin:0 -10px'><s></s></div></span></div>",
        "a: 0 0 34 20
         c: 0 20 40 20",
    );
}

#[test]
fn a_box_wider_only_by_negative_margins_goes_below_a_float() {
    let row = |id: &str, room: u32, margin: u32| {
        format!(
            "<div class=z style='width:${room}px;height:30px'>\
             <s style='float:left;width:15px;height:5px'></s>\
             <div id={id} style='display:flow-root;height:20px;margin-left:-{margin}px'></div></div>"
        )
        .replace('$', "")
    };
    assert_boxes(
        &[
            row("a", 15, 20),
            row("b", 16, 200),
            row("c", 300, 200),
            row("d", 300, 20),
        ]
        .concat(),
        "a: -20 5 35 20
         b: -200 35 216 20
         c: 15 60 285 20
         d: 15 90 285 20",
    );
}

#[test]
fn margins_of_a_table_count_in_the_width_it_can_fill() {
    let table = |id: &str, display: &str, style: &str| {
        let cells = "<b style='width:80px'></b>".repeat(5);
        format!(
            "<div class=z style='width:300px;height:60px'>\
             <div id={id} style='display:{display};{style}'>{cells}</div></div>"
        )
    };
    assert_boxes(
        &[
            table("a", "table", "margin:0 50px"),
            table("b", "table", "margin-left:-26px"),
            table("c", "table", "margin:0 auto 0 30px"),
            table("d", "table", "margin:0 50px;float:left"),
            table("e", "inline-table", "margin:0 50px"),
        ]
        .concat(),
        "a: 50 0 200 27
         b: -26 60 326 18
         c: 30 120 270 18
         d: 50 180 200 27
         e: 50 240 200 27",
    );
}

#[test]
fn an_inline_block_ending_in_a_grid_takes_the_first_baseline_of_the_grid() {
    assert_boxes(
        "<div class=z><span style='display:inline-block'><div style='display:grid'>\
         <p style='margin:0'><b style='width:5px'></b></p>\
         <p style='margin:0'><b style='width:5px'></b></p></div></span>\
         <b id=a style='width:9px'></b></div>",
        "a: 5 0 9 9",
    );
}

#[test]
fn an_inline_button_or_fieldset_is_one_box_on_the_line() {
    assert_boxes(
        "<div class=z style='width:100px'><b style='width:40px'></b>\
         <button id=a style='display:inline;font:inherit'>\
         <b style='width:50px'></b> <b style='width:40px'></b></button></div>\
         <div class=z><fieldset id=f style='display:inline;margin:0;padding:0;border:0'>\
         <b style='width:30px'></b></fieldset></div>",
        "a: 0 9 90 9
         f: 0 18 30 9",
    );
}

#[test]
fn a_calc_size_of_a_plain_size_is_its_keyword() {
    assert_boxes(
        "<div style='display:grid;width:300px'>\
         <p id=a style='margin:0;height:5px;width:calc-size(auto,size)'></p></div>\
         <p id=c style='margin:0;height:5px;width:calc-size(min-content,size)'><s></s></p>",
        "a: 0 0 300 5
         c: 0 5 60 5",
    );
}

#[test]
fn a_child_with_a_margin_does_not_grow_the_rect_of_its_span() {
    let dom = DomHandle::new(
        &format!(
            "{STYLE}<style>a{{padding:1px 3px}}</style><div><span id=a><a>hello</a></span></div>\
             <div><span id=b><a>hello</a><i>k</i></span></div>\
             <div><span id=c><a>hello</a><i style='margin-left:4px'>k</i></span></div>"
        ),
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let [a, b, c] = ["#a", "#b", "#c"].map(|id| {
        let node = dom.query_selector(id).expect("query");
        dom.test_get_inline_aware_rect(node as u32).3
    });
    assert_eq!(
        (a, b),
        (c + 2.0, c + 2.0),
        "the padding of the link counts without a margin"
    );
}

#[test]
fn a_trailing_space_takes_no_advance_with_overflow_wrap() {
    let measure = DomHandle::new(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px sans-serif}\
         span{display:inline-block;white-space:nowrap}</style><span id=w>Word</span>",
        "https://example.com/",
    );
    measure.set_viewport(800, 600);
    measure.resolve_layout();
    let width = rect(&measure, "#w").2;
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0;font:16px/20px sans-serif}}\
         a{{display:block;width:{width}px;overflow-wrap:break-word}}\
         span{{display:inline-block;white-space:pre}}</style>\
         <a id=with>Word </a><a id=without>Word</a>\
         <a id=anywhere style='overflow-wrap:anywhere'>Word </a>\
         <a id=normal style='overflow-wrap:normal'>Word </a>\
         <span id=pre>Word </span><span id=preword>Word</span>"
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let line = rect(&dom, "#without").3;
    for selector in ["#with", "#without", "#anywhere", "#normal"] {
        assert!(
            (rect(&dom, selector).3 - line).abs() < 0.05,
            "{selector} must stay on one line"
        );
    }
    assert!((rect(&dom, "#with").2 - width).abs() < 0.05);
    assert!(
        rect(&dom, "#pre").2 > rect(&dom, "#preword").2 + 0.05,
        "pre keeps the space"
    );
}

#[test]
fn inline_insets_count_when_a_word_must_split() {
    let measure = DomHandle::new(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px sans-serif}\
         span{display:inline-block;white-space:nowrap}</style>\
         <span id=w>ConverterNotFoundError</span>",
        "https://example.com/",
    );
    measure.set_viewport(800, 600);
    measure.resolve_layout();
    let width = rect(&measure, "#w").2 + 4.0;
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0;font:16px/20px sans-serif}}\
         div{{width:{width}px;overflow-wrap:break-word}}</style>\
         <div id=plain>ConverterNotFoundError</div>\
         <div id=small><span style='padding:0 1px'>ConverterNotFoundError</span></div>\
         <div id=pad><span style='padding:0 4px'>ConverterNotFoundError</span></div>\
         <div id=margin><span style='margin:0 4px'>ConverterNotFoundError</span></div>\
         <div id=border><span style='border-left:4px solid;border-right:4px solid'>\
         ConverterNotFoundError</span></div>"
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let one = rect(&dom, "#plain").3;
    assert!(
        (rect(&dom, "#small").3 - one).abs() < 0.05,
        "a small inset still fits"
    );
    for selector in ["#pad", "#margin", "#border"] {
        assert!(
            rect(&dom, selector).3 > one + 0.05,
            "{selector} must split the word"
        );
    }
}

#[test]
fn a_split_word_keeps_its_kerning_on_each_line() {
    let text = "PA".repeat(200);
    let deliver = |dom: &DomHandle| {
        dom.doc_for_test()
            .borrow_mut()
            .deliver_font("plain", SERIF_FONT.to_vec());
        dom.layout_dirty.set(true);
    };
    let measure_html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         span{{display:inline-block;font:16px/20px plain;white-space:nowrap}}</style>\
         <span id=kern>{text}</span>\
         <span id=raw style='word-break:break-all'>{text}</span>"
    );
    let measure = DomHandle::new(&measure_html, "https://example.com/");
    measure.set_viewport(10000, 200);
    deliver(&measure);
    measure.resolve_layout();
    let kern = rect(&measure, "#kern").2;
    let raw = rect(&measure, "#raw").2;
    assert!(
        kern < raw - 0.05,
        "the font must kern the pair: {kern} vs {raw}"
    );
    let width = (kern + raw) / 4.0;
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}\
         div{{display:block;width:{width}px;font:16px/20px plain;margin:0}}</style>\
         <div id=wrapped style='overflow-wrap:break-word'>{text}</div>\
         <div id=raw style='word-break:break-all'>{text}</div>"
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(10000, 600);
    deliver(&dom);
    dom.resolve_layout();
    let wrapped = rect(&dom, "#wrapped").3;
    let raw = rect(&dom, "#raw").3;
    assert!(
        wrapped < raw,
        "a kerned split word takes fewer lines: {wrapped} vs {raw}"
    );
}

/// The box before the last one goes down with it when that leaves less than about 224px more free
/// on its line, and only when the last box is narrower than a third of the line.
#[test]
fn a_short_last_word_gets_company_unless_the_line_before_becomes_too_short() {
    let row = |id: u32, before: f32, last: f32| {
        let lead = (752.0 - 20.0 - before) / 3.0;
        format!(
            "<div class=z style='text-wrap:pretty;width:752px'>{}\
             <b id=b{id} style='width:{before}px'></b> <b id=c{id} style='width:{last}px'></b></div>",
            format!("<b style='width:{lead}px'></b> ").repeat(3),
        )
    };
    let page = [(204.0, 50.0), (205.0, 50.0), (100.0, 250.0), (100.0, 252.0)];
    let page: String = (0..)
        .zip(page)
        .map(|(id, (before, last))| row(id, before, last))
        .collect();
    assert_boxes(
        &page,
        "b0: 0 9 204 9
         c0: 204 9 50 9
         b1: 527 18 205 9
         c1: 0 27 50 9
         b2: 0 45 100 9
         c2: 100 45 250 9
         b3: 632 54 100 9
         c3: 0 63 252 9",
    );
}

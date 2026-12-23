// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline box geometry and `vertical-align`.

use crate::DomHandle;

/// Border boxes of the elements with class `r`, in document order.
fn assert_rects(html: &str, want: &[[f32; 4]]) {
    let css = "body{margin:0;font-size:20px;line-height:30px}b{font-weight:400}\
               i{display:inline-block;width:20px;height:60px}";
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><style>{css}</style><body>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all(".r").expect("valid selector");
    assert_eq!(ids.len(), want.len(), "elements of {html}");
    for (id, want) in ids.iter().zip(want) {
        let node = dom.resolve_node_id(*id as u32).expect("live element");
        let doc = dom.doc_for_test();
        let r = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
        let got = [r.x, r.y, r.width, r.height];
        let close = got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.02);
        assert!(close, "{html}: got {got:?}, want {want:?}");
    }
}

#[test]
fn block_padding_and_border_extend_the_box_but_not_the_line() {
    assert_rects(
        "<div class=r>a <b class=r style='border:3px solid;padding:2px 4px'>c</b></div>",
        &[[0.0, 0.0, 800.0, 30.0], [16.46, -4.0, 23.84, 37.0]],
    );
}

#[test]
fn an_atomic_child_does_not_change_the_height_of_its_inline_parent() {
    assert_rects(
        "a <b class=r style='padding:4px'><i></i></b>",
        &[[16.46, 35.0, 28.0, 35.0]],
    );
}

#[test]
fn superscript_applies_to_nested_inlines_and_grows_the_line() {
    assert_rects(
        "<div class=r>a<sup><b class=r>1</b></sup></div>",
        &[[0.0, 0.0, 800.0, 36.667], [11.26, 3.0, 9.317, 23.0]],
    );
}

#[test]
fn subscript_uses_the_parent_font_size() {
    assert_rects(
        "<div class=r>a<sub class=r>1</sub></div>",
        &[[0.0, 0.0, 800.0, 36.0], [11.26, 9.0, 9.317, 23.0]],
    );
}

#[test]
fn an_inline_box_has_its_own_strut_around_smaller_text() {
    assert_rects(
        "<div class=r>a<span style='font-size:40px;line-height:80px'>\
         <b class=r style='font-size:10px;line-height:10px'>q</b></span></div>",
        &[[0.0, 0.0, 800.0, 80.0], [11.26, 44.0, 6.14, 14.0]],
    );
}

#[test]
fn a_start_edge_wraps_with_the_text_it_opens() {
    assert_rects(
        "<div style='width:50px'>aaa <b class=r style='padding:4px'>bbbb</b></div>",
        &[[0.0, 27.0, 57.12, 35.0]],
    );
}

#[test]
fn a_relative_inline_contains_descendants_in_its_padding_box() {
    assert_rects(
        "a<span style='position:relative;top:7px;left:3px;border:2px solid;padding:3px'>q\
         <u class=r style='position:absolute;left:0;top:0;width:3px;height:3px'></u></span>",
        &[[16.26, 5.0, 3.0, 3.0]],
    );
}

/// Client rects of the elements that match `selector`, in document order.
fn line_rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><style>body{{margin:0;font:10px/10px Ahem}}\
             b{{font-weight:400;border-right:5px solid}}</style>{html}"
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("valid selector");
    dom.test_client_rects(id as u32)
        .into_iter()
        .map(|(x, y, width, height)| [x, y, width, height])
        .collect()
}

#[test]
fn a_space_before_a_line_break_does_not_widen_the_line() {
    let fit = "<div style='width:max-content'>";
    let rects = line_rects(&format!("{fit}XX <br>X</div>"), "div");
    assert_eq!(rects, [[0.0, 0.0, 20.0, 20.0]]);
    let rects = line_rects(&format!("{fit}<span>XX </span><br>X</div>"), "span");
    assert_eq!(rects, [[0.0, 0.0, 20.0, 10.0]]);
}

#[test]
fn an_end_edge_after_a_space_does_not_start_a_line() {
    for (width, text, want) in [
        (56, "<b>XX XX </b>", vec![[0.0, 0.0, 55.0, 10.0]]),
        (
            52,
            "<b>XX XX </b>",
            vec![[0.0, 0.0, 20.0, 10.0], [0.0, 10.0, 25.0, 10.0]],
        ),
        (52, "<b>XX XX </b>X", vec![[0.0, 0.0, 55.0, 10.0]]),
        (
            54,
            "<b>XX XX</b> X",
            vec![[0.0, 0.0, 20.0, 10.0], [0.0, 10.0, 25.0, 10.0]],
        ),
        (56, "<b>XX XX </b>X", vec![[0.0, 0.0, 55.0, 10.0]]),
    ] {
        let html = format!("<div style='width:{width}px'>{text}</div>");
        assert_eq!(line_rects(&html, "b"), want, "{width} {text}");
    }
}

#[test]
fn empty_boxes_at_a_break_stay_on_the_line_before_it() {
    let end = [20.0, 0.0, 0.0, 10.0];
    for (text, want) in [
        ("XX <s></s>", vec![end]),
        ("XX <s></s>X", vec![end]),
        ("XX <u></u><s></s>X", vec![end]),
        ("XX <s><u></u></s>X", vec![end]),
        ("XX <s></s><u>X</u>", vec![end]),
        ("XX <u><s></s>X</u>", vec![end]),
        ("XX <u></u><s>X</s>", vec![[0.0, 10.0, 10.0, 10.0]]),
    ] {
        let html = format!("<div style='width:15px'>{text}</div>");
        assert_eq!(line_rects(&html, "s"), want, "{text}");
    }
}

/// The text of an inside marker is ordinary text: the line can break after it, and its last
/// space hangs there.
#[test]
fn a_line_can_break_after_the_text_of_an_inside_marker() {
    let gap = "<i style='display:inline-block;width:45px;height:5px'></i>";
    let marker = "<style>#n::marker{content:'M '}</style>";
    let item = |text: &str| {
        let html = format!(
            "{marker}<div style='width:60px'>{gap}\
             <li id=n style='display:inline list-item;position:relative'>{text}</li></div>"
        );
        line_rects(&html, "#n")
    };
    let first = [45.0, 0.0, 10.0, 10.0];
    assert_eq!(item("BB"), [first, [0.0, 10.0, 20.0, 10.0]]);
    assert_eq!(item("BB C"), [first, [0.0, 10.0, 40.0, 10.0]]);
    let block = format!(
        "{marker}<div style='width:35px'><li id=n style='list-style-position:inside'>BB</li></div>"
    );
    assert_eq!(line_rects(&block, "#n"), [[0.0, 0.0, 35.0, 20.0]]);
}

/// An empty formula stands on the baseline and gives its line a height; as a block it does not.
#[test]
fn an_empty_formula_makes_a_line() {
    let cases = [
        ("<div id=n><math></math></div>", 10.0),
        ("<div id=n><math display=block></math></div>", 0.0),
        ("<div id=n><span></span></div>", 0.0),
    ];
    for (html, height) in cases {
        assert_eq!(
            line_rects(html, "#n"),
            [[0.0, 0.0, 800.0, height]],
            "{html}"
        );
    }
    let inline = line_rects("<div>a<math id=n></math>b</div>", "#n");
    assert_eq!(inline, [[10.0, 8.0, 0.0, 0.0]]);
}

/// The bounding box of an inline box leaves out the pieces without a width.
#[test]
fn an_empty_first_line_does_not_stretch_the_bounds() {
    let bounds = |html: &str| {
        let dom = DomHandle::new(
            &format!("<!DOCTYPE html><style>body{{margin:0;font:10px/10px Ahem}}</style>{html}"),
            "https://test.example/",
        );
        dom.set_viewport(800, 600);
        super::form_control_baseline::deliver_ahem(&dom);
        dom.resolve_layout();
        let id = dom.query_selector("#n").expect("valid selector");
        let node = dom.resolve_node_id(id as u32).expect("live element");
        let doc = dom.doc_for_test();
        let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
        [rect.x, rect.y, rect.width, rect.height]
    };
    assert_eq!(
        bounds("<div><span id=n><br>x</span></div>"),
        [0.0, 10.0, 10.0, 10.0]
    );
    assert_eq!(
        bounds("<div><span id=n><br></span></div>"),
        [0.0, 0.0, 0.0, 10.0]
    );
}

/// A forced break does not move to a line of its own behind a box that is wider than the line.
#[test]
fn a_forced_break_stays_behind_an_overflowing_box() {
    const BOX: &str =
        "<i style='display:inline-block;width:50px;height:10px;vertical-align:top'></i>";
    let cases = [
        (format!("{BOX}<br>{BOX}<br>"), 20.0),
        (format!("{BOX} <br>{BOX}"), 20.0),
        (format!("{BOX}<span><br></span>X"), 30.0),
        (format!("X {BOX}<br>X"), 30.0),
        (format!("XX{BOX}<br>X"), 30.0),
        ("XXXXX<br>X".to_string(), 20.0),
    ];
    let (contents, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let heights = contents.iter().map(|content: &String| {
        let html = format!("<div id=n style='width:25px'>{content}</div>");
        line_rects(&html, "#n")[0][3]
    });
    assert_eq!(heights.collect::<Vec<_>>(), expected);
}

/// A line may break before a box whatever character comes first. A box out of the flow neither
/// adds a break nor takes one away.
#[test]
fn a_line_breaks_between_text_and_a_box() {
    const BOX: &str =
        "<i style='display:inline-block;width:20px;height:10px;vertical-align:top'></i>";
    const OUT: &str = "<i style='position:absolute'></i>";
    let cases = [
        (format!("XX{BOX}"), 20.0),
        (format!("XX{BOX}X"), 30.0),
        (format!("X&nbsp;{BOX}"), 20.0),
        (format!("X&#x2060;{BOX}"), 20.0),
        (format!("X({BOX}"), 20.0),
        (format!("XX<span>{BOX}</span>"), 20.0),
        (format!("<span>XX</span>{BOX}"), 20.0),
        (format!("<b style='word-break:keep-all'>XX{BOX}</b>"), 20.0),
        (format!("X{OUT}{BOX}"), 20.0),
        (format!("XX{OUT}XX"), 10.0),
        (format!("XX {OUT}XX"), 20.0),
        (format!("XX{OUT} XX"), 20.0),
    ];
    let (contents, expected): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let heights = contents.iter().map(|content: &String| {
        let html = format!("<div id=n style='width:25px'>{content}</div>");
        line_rects(&html, "#n")[0][3]
    });
    assert_eq!(heights.collect::<Vec<_>>(), expected);
}

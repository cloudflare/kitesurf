// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Floats and blocks between the pieces of inline content.

use crate::layout::geometry::bounding_rect_for_node;
use crate::DomHandle;

const STYLE: &str = "body{margin:0;font-size:0;line-height:20px}section{width:200px;margin:0 0 10px;overflow:hidden;position:relative}i{width:50px;height:30px;float:left}b{display:inline-block;width:20px;height:20px;vertical-align:top}.d{width:50px;height:30px}.a{position:absolute;width:10px;height:10px}.r{position:relative}u{text-decoration:none}";

type Rects = Vec<[f32; 4]>;

struct Page {
    dom: DomHandle,
}

impl Page {
    fn new(content: &str) -> Self {
        let html = format!("<!DOCTYPE html><style>{STYLE}</style><section>{content}</section>");
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        Self { dom }
    }

    fn nodes(&self, selector: &str) -> Vec<wave_dom::NodeId> {
        let ids = self
            .dom
            .query_selector_all(selector)
            .expect("valid selector");
        ids.iter()
            .map(|id| self.dom.resolve_node_id(*id as u32).expect("live element"))
            .collect()
    }

    /// The bounds of the matching elements, after the bounds of the section.
    fn bounds(&self, selector: &str) -> Rects {
        let doc = self.dom.doc_for_test();
        let all = self
            .nodes("section")
            .into_iter()
            .chain(self.nodes(selector));
        all.map(|node| {
            let rect = bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
    }
}

fn assert_rects(actual: &Rects, expected: &[[f32; 4]], case: &str) {
    let close = |(a, b): (&[f32; 4], &[f32; 4])| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02);
    let same = actual.len() == expected.len() && actual.iter().zip(expected).all(close);
    assert!(same, "{case}\n  got  {actual:?}\n  want {expected:?}");
}

#[test]
fn floats_sit_beside_the_line_that_reaches_them() {
    let cases: &[(&str, &str, &[[f32; 4]])] = &[
        (
            "a float starts at the top of its line",
            "<b></b><i></i><b></b>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [50.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
                [70.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a right float keeps the line in place",
            "<b></b><i style='float:right'></i><b></b>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 0.0, 20.0, 20.0],
                [150.0, 0.0, 50.0, 30.0],
                [20.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a float that does not fit waits for the next line",
            "<b style='width:160px'></b><i></i><b></b><b></b>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 160.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [160.0, 0.0, 20.0, 20.0],
                [180.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "later floats wait with it",
            "<b style='width:160px'></b><i></i><i style='float:right;width:10px'></i><b></b>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 160.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [190.0, 20.0, 10.0, 30.0],
                [160.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a waiting float follows a tall line",
            "<b style='width:100px;height:40px'></b><i style='width:120px'></i><b></b>",
            &[
                [0.0, 0.0, 200.0, 70.0],
                [0.0, 0.0, 100.0, 40.0],
                [0.0, 40.0, 120.0, 30.0],
                [100.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "floats stack beside one line",
            "<b></b><i></i><i style='width:160px'></i><i style='width:10px'></i><b></b>",
            &[
                [0.0, 0.0, 200.0, 60.0],
                [50.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
                [0.0, 30.0, 160.0, 30.0],
                [160.0, 30.0, 10.0, 30.0],
                [70.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a cleared float leaves its line alone",
            "<b></b><i></i><i style='clear:left'></i><b></b><b></b>",
            &[
                [0.0, 0.0, 200.0, 60.0],
                [50.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
                [0.0, 30.0, 50.0, 30.0],
                [70.0, 0.0, 20.0, 20.0],
                [90.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a float after a line break",
            "<b></b><br><b></b><i></i>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 20.0, 20.0],
                [50.0, 20.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
            ],
        ),
        (
            "a float moves with its inline parent",
            "<b></b><u class=r style='left:7px;top:3px'><b></b><i></i></u>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [50.0, 0.0, 20.0, 20.0],
                [77.0, 3.0, 20.0, 20.0],
                [7.0, 3.0, 50.0, 30.0],
            ],
        ),
        (
            "a leading float pushes a wide box down",
            "<i></i><b style='width:170px'></b><b></b>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 50.0, 30.0],
                [0.0, 30.0, 170.0, 20.0],
                [170.0, 30.0, 20.0, 20.0],
            ],
        ),
        (
            "centred text beside a float",
            "<p style='margin:0;text-align:center'><b></b><i></i></p>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [115.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
            ],
        ),
        (
            "right to left text keeps the float side",
            "<p style='margin:0;direction:rtl'><b></b><i></i><b></b></p>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [180.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
                [160.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "a float adds to the preferred width",
            "<p style='margin:0;width:max-content'><b></b><i></i><b></b></p>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [50.0, 0.0, 20.0, 20.0],
                [0.0, 0.0, 50.0, 30.0],
                [70.0, 0.0, 20.0, 20.0],
            ],
        ),
        (
            "an absolute box does not break a line",
            "<b></b><s class=a></s><b></b><div class=d></div>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 20.0, 20.0],
                [20.0, 0.0, 10.0, 10.0],
                [20.0, 0.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
            ],
        ),
    ];
    for (case, content, expected) in cases {
        assert_rects(&Page::new(content).bounds("b, i, s, .d"), expected, case);
    }
}

/// The box reaches 10px out of its formatting context on both sides, from -10 to 210. Its last line
/// is below the floats, and as wide as the box.
#[test]
fn only_a_float_shortens_the_lines_of_a_box_that_sticks_out() {
    let (left, right) = ("<i></i>", "<i style='float:right'></i>");
    let both = format!("{left}{right}");
    let below = [-10.0, 40.0, 220.0, 20.0];
    for (floats, style, width, x, last_x) in [
        (left, "", 160, 50.0, 50.0),
        (right, "", 160, -10.0, -10.0),
        (both.as_str(), "", 100, 50.0, 50.0),
        (left, "direction:rtl", 160, 50.0, 190.0),
        (right, "direction:rtl", 160, -10.0, 130.0),
    ] {
        let page = Page::new(&format!(
            "{floats}<div style='margin:0 -10px;{style}'><b style='width:{width}px'></b><b></b>\
             <b style='width:220px'></b></div>"
        ));
        let first = [x, 0.0, width as f32, 20.0];
        let second = [last_x, 20.0, 20.0, 20.0];
        let section = [0.0, 0.0, 200.0, 60.0];
        let case = format!("{floats} {style}");
        let wanted = [section, first, second, below];
        assert_rects(&page.bounds("b"), &wanted, &case);
    }
}

#[test]
fn a_line_beside_a_float_as_wide_as_the_context_uses_what_sticks_out() {
    let page = Page::new(
        "<i style='width:200px'></i><div style='margin:0 -10px'><b style='width:5px'></b>\
         <b style='width:220px'></b></div>",
    );
    let section = [0.0, 0.0, 200.0, 50.0];
    let lines = [[200.0, 0.0, 5.0, 20.0], [-10.0, 30.0, 220.0, 20.0]];
    let wanted = [section, lines[0], lines[1]];
    assert_rects(&page.bounds("b"), &wanted, "a wide float");
}

#[test]
fn a_shrink_to_fit_box_is_wide_enough_for_its_floats_and_what_follows() {
    let float = "<b style='float:left;width:16px;height:16px'></b>";
    let right = float.replace("left", "right");
    let text = "<s style='float:none;display:inline-block;width:40px;height:9px'></s>";
    let block = |style: &str| format!("<div style='{style}'>{text}</div>");
    for (html, want) in [
        (format!("{float}{text}"), 56.0),
        (format!("{right}{text}"), 56.0),
        (format!("{float}{right}{text}"), 72.0),
        (format!("{float}{}", block("")), 40.0),
        (format!("{float}{}{text}", block("")), 40.0),
        (format!("{float}{text}{}", block("")), 56.0),
        (format!("{float}{}", block("overflow:hidden")), 56.0),
        (
            format!("{float}{}", block("overflow:hidden;margin-left:10px")),
            56.0,
        ),
        (
            format!("{float}{}", block("overflow:hidden;margin-left:20px")),
            60.0,
        ),
        (
            format!("{float}{}", block("overflow:hidden;clear:left")),
            40.0,
        ),
        (format!("{float}{}", block("padding-left:7px")), 47.0),
        (format!("{float}{}", block("margin-left:10px")), 50.0),
    ] {
        let page = format!("<!DOCTYPE html><i id=i style='display:inline-block'>{html}</i>");
        let dom = crate::DomHandle::new(&page, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = dom.query_selector("#i").expect("valid selector");
        let got = dom.test_get_inline_aware_rect(id as u32).2;
        assert!((got - want).abs() < 0.05, "{html}: got {got}, want {want}");
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline elements that blocks split into pieces.

use crate::layout::geometry::{bounding_rect_for_node, client_rects};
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

    fn client_rects(&self, selector: &str) -> Rects {
        let doc = self.dom.doc_for_test();
        let nodes = self.nodes(selector).into_iter();
        nodes
            .flat_map(|node| client_rects(&doc.borrow(), node))
            .map(|rect| [rect.x, rect.y, rect.width, rect.height])
            .collect()
    }

    fn offsets(&self, selector: &str) -> Rects {
        let ids = self
            .dom
            .query_selector_all(selector)
            .expect("valid selector");
        ids.iter()
            .map(|id| {
                let offset = self.dom.offset_metrics_for(*id as u32).expect("box");
                [offset.left, offset.top, offset.width, offset.height].map(|value| value as f32)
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
fn boxes_inside_a_split_inline() {
    let cases: &[(&str, &str, &[[f32; 4]])] = &[
        (
            "only a block",
            "<u><div class=d></div></u>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 0.0, 50.0, 30.0],
            ],
        ),
        (
            "text on both sides",
            "<b></b><u><b></b><div class=d></div><b></b><b></b></u>",
            &[
                [0.0, 0.0, 200.0, 70.0],
                [0.0, 0.0, 20.0, 20.0],
                [20.0, 0.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [0.0, 50.0, 20.0, 20.0],
                [20.0, 50.0, 20.0, 20.0],
            ],
        ),
        (
            "edges need lines",
            "<u style='border:2px solid;margin:0 9px'><div class=d style='margin:7px 0'></div></u>",
            &[
                [0.0, 0.0, 200.0, 84.0],
                [0.0, 27.0, 50.0, 30.0],
            ],
        ),
        (
            "two blocks form one part",
            "<b></b><u> <div class=d></div> <div class=d></div> </u><b></b>",
            &[
                [0.0, 0.0, 200.0, 100.0],
                [0.0, 0.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [0.0, 50.0, 50.0, 30.0],
                [0.0, 80.0, 20.0, 20.0],
            ],
        ),
        (
            "a float parts two blocks",
            "<b></b><u><b></b><div class=d></div><i style='float:right;width:9px;height:9px'></i><div class=d></div><b></b></u>",
            &[
                [0.0, 0.0, 200.0, 100.0],
                [0.0, 0.0, 20.0, 20.0],
                [20.0, 0.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [191.0, 50.0, 9.0, 9.0],
                [0.0, 50.0, 50.0, 30.0],
                [0.0, 80.0, 20.0, 20.0],
            ],
        ),
        (
            "relative offsets add up",
            "<b></b><u class=r style='left:20px;top:5px'><b></b><u class=r style='left:5px'><div class=d></div></u></u>",
            &[
                [0.0, 0.0, 200.0, 50.0],
                [0.0, 0.0, 20.0, 20.0],
                [40.0, 5.0, 20.0, 20.0],
                [25.0, 25.0, 50.0, 30.0],
            ],
        ),
        (
            "percentages use the container",
            "<div style='height:100px'><u class=r style='left:10%;top:50%'><b></b><div class=d></div></u></div>",
            &[
                [0.0, 0.0, 200.0, 100.0],
                [20.0, 50.0, 20.0, 20.0],
                [20.0, 70.0, 50.0, 30.0],
            ],
        ),
        (
            "anchors run from first to last line",
            "<b></b><u class=r><b></b><div class=d><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s><s class=a></s></div><b></b><b></b><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s></u>",
            &[
                [0.0, 0.0, 200.0, 70.0],
                [0.0, 0.0, 20.0, 20.0],
                [20.0, 0.0, 20.0, 20.0],
                [0.0, 20.0, 50.0, 30.0],
                [20.0, 10.0, 10.0, 10.0],
                [30.0, 50.0, 10.0, 10.0],
                [0.0, 20.0, 10.0, 10.0],
                [0.0, 50.0, 20.0, 20.0],
                [20.0, 50.0, 20.0, 20.0],
                [20.0, 10.0, 10.0, 10.0],
                [30.0, 50.0, 10.0, 10.0],
            ],
        ),
        (
            "margins around blocks",
            "<u><div class=d style='margin:7px 0'></div><p style='margin:20px 0'></p></u>",
            &[
                [0.0, 0.0, 200.0, 57.0],
                [0.0, 7.0, 50.0, 30.0],
            ],
        ),
        (
            "margins after a block",
            "<p style='margin:0 0 9px;height:10px'></p><u><div class=d style='margin:7px 0'></div></u>",
            &[
                [0.0, 0.0, 200.0, 56.0],
                [0.0, 19.0, 50.0, 30.0],
            ],
        ),
        (
            "anchors without lines",
            "<u class=r><div class=d style='margin-top:9px'></div><s class=a style='left:0;top:0'></s></u>",
            &[
                [0.0, 0.0, 200.0, 39.0],
                [0.0, 9.0, 50.0, 30.0],
                [0.0, 0.0, 10.0, 10.0],
            ],
        ),
    ];
    for (case, content, expected) in cases {
        assert_rects(&Page::new(content).bounds("b, i, s, .d"), expected, case);
    }
}

#[test]
fn client_rects_of_a_split_inline() {
    let cases: &[(&str, &str, &[[f32; 4]])] = &[
        (
            "only a block",
            "<u><div class=d></div></u>",
            &[
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 30.0, 0.0, 0.0],
            ],
        ),
        (
            "text on both sides",
            "<b></b><u><b></b><div class=d></div><b></b><b></b></u>",
            &[
                [20.0, 10.0, 20.0, 0.0],
                [0.0, 20.0, 200.0, 30.0],
                [0.0, 60.0, 40.0, 0.0],
            ],
        ),
        (
            "edges need lines",
            "<u style='border:2px solid;margin:0 9px'><div class=d style='margin:7px 0'></div></u>",
            &[
                [9.0, 8.0, 2.0, 4.0],
                [0.0, 27.0, 200.0, 30.0],
                [0.0, 72.0, 2.0, 4.0],
            ],
        ),
        (
            "two blocks form one part",
            "<b></b><u> <div class=d></div> <div class=d></div> </u><b></b>",
            &[
                [20.0, 10.0, 0.0, 0.0],
                [0.0, 20.0, 200.0, 60.0],
                [0.0, 90.0, 0.0, 0.0],
            ],
        ),
        (
            "a float parts two blocks",
            "<b></b><u><b></b><div class=d></div><i style='float:right;width:9px;height:9px'></i><div class=d></div><b></b></u>",
            &[
                [20.0, 10.0, 20.0, 0.0],
                [0.0, 20.0, 200.0, 30.0],
                [0.0, 50.0, 0.0, 0.0],
                [0.0, 50.0, 200.0, 30.0],
                [0.0, 90.0, 20.0, 0.0],
            ],
        ),
        (
            "relative offsets add up",
            "<b></b><u class=r style='left:20px;top:5px'><b></b><u class=r style='left:5px'><div class=d></div></u></u>",
            &[
                [40.0, 15.0, 20.0, 0.0],
                [20.0, 25.0, 200.0, 30.0],
                [20.0, 55.0, 0.0, 0.0],
                [65.0, 15.0, 0.0, 0.0],
                [25.0, 25.0, 200.0, 30.0],
                [25.0, 55.0, 0.0, 0.0],
            ],
        ),
        (
            "percentages use the container",
            "<div style='height:100px'><u class=r style='left:10%;top:50%'><b></b><div class=d></div></u></div>",
            &[
                [20.0, 60.0, 20.0, 0.0],
                [20.0, 70.0, 200.0, 30.0],
                [20.0, 100.0, 0.0, 0.0],
            ],
        ),
        (
            "anchors run from first to last line",
            "<b></b><u class=r><b></b><div class=d><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s><s class=a></s></div><b></b><b></b><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s></u>",
            &[
                [20.0, 10.0, 20.0, 0.0],
                [0.0, 20.0, 200.0, 30.0],
                [0.0, 60.0, 40.0, 0.0],
            ],
        ),
        (
            "margins around blocks",
            "<u><div class=d style='margin:7px 0'></div><p style='margin:20px 0'></p></u>",
            &[
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 7.0, 200.0, 30.0],
                [0.0, 57.0, 0.0, 0.0],
            ],
        ),
        (
            "margins after a block",
            "<p style='margin:0 0 9px;height:10px'></p><u><div class=d style='margin:7px 0'></div></u>",
            &[
                [0.0, 19.0, 0.0, 0.0],
                [0.0, 19.0, 200.0, 30.0],
                [0.0, 56.0, 0.0, 0.0],
            ],
        ),
        (
            "anchors without lines",
            "<u class=r><div class=d style='margin-top:9px'></div><s class=a style='left:0;top:0'></s></u>",
            &[
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 9.0, 200.0, 30.0],
                [0.0, 39.0, 0.0, 0.0],
            ],
        ),
    ];
    for (case, content, expected) in cases {
        assert_rects(&Page::new(content).client_rects("u"), expected, case);
    }
}

#[test]
fn offsets_of_a_split_inline() {
    let cases: &[(&str, &str, &[[f32; 4]])] = &[
        (
            "only a block",
            "<u><div class=d></div></u>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 0.0, 50.0, 30.0],
            ],
        ),
        (
            "text on both sides",
            "<b></b><u><b></b><div class=d></div><b></b><b></b></u>",
            &[
                [20.0, 10.0, 200.0, 50.0],
                [0.0, 20.0, 50.0, 30.0],
            ],
        ),
        (
            "edges need lines",
            "<u style='border:2px solid;margin:0 9px'><div class=d style='margin:7px 0'></div></u>",
            &[
                [9.0, 8.0, 200.0, 68.0],
                [0.0, 27.0, 50.0, 30.0],
            ],
        ),
        (
            "two blocks form one part",
            "<b></b><u> <div class=d></div> <div class=d></div> </u><b></b>",
            &[
                [20.0, 10.0, 200.0, 60.0],
                [0.0, 20.0, 50.0, 30.0],
                [0.0, 50.0, 50.0, 30.0],
            ],
        ),
        (
            "a float parts two blocks",
            "<b></b><u><b></b><div class=d></div><i style='float:right;width:9px;height:9px'></i><div class=d></div><b></b></u>",
            &[
                [20.0, 10.0, 200.0, 80.0],
                [0.0, 20.0, 50.0, 30.0],
                [0.0, 50.0, 50.0, 30.0],
            ],
        ),
        (
            "relative offsets add up",
            "<b></b><u class=r style='left:20px;top:5px'><b></b><u class=r style='left:5px'><div class=d></div></u></u>",
            &[
                [40.0, 15.0, 200.0, 40.0],
                [25.0, 0.0, 200.0, 30.0],
                [-40.0, 10.0, 50.0, 30.0],
            ],
        ),
        (
            "percentages use the container",
            "<div style='height:100px'><u class=r style='left:10%;top:50%'><b></b><div class=d></div></u></div>",
            &[
                [20.0, 60.0, 200.0, 40.0],
                [0.0, 10.0, 50.0, 30.0],
            ],
        ),
        (
            "anchors run from first to last line",
            "<b></b><u class=r><b></b><div class=d><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s><s class=a></s></div><b></b><b></b><s class=a style='left:0;top:0'></s><s class=a style='right:0;bottom:0'></s></u>",
            &[
                [20.0, 10.0, 200.0, 50.0],
                [-20.0, 10.0, 50.0, 30.0],
                [0.0, 0.0, 10.0, 10.0],
                [10.0, 40.0, 10.0, 10.0],
                [-20.0, 10.0, 10.0, 10.0],
                [0.0, 0.0, 10.0, 10.0],
                [10.0, 40.0, 10.0, 10.0],
            ],
        ),
        (
            "margins around blocks",
            "<u><div class=d style='margin:7px 0'></div><p style='margin:20px 0'></p></u>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 7.0, 50.0, 30.0],
            ],
        ),
        (
            "margins after a block",
            "<p style='margin:0 0 9px;height:10px'></p><u><div class=d style='margin:7px 0'></div></u>",
            &[
                [0.0, 19.0, 200.0, 30.0],
                [0.0, 19.0, 50.0, 30.0],
            ],
        ),
        (
            "anchors without lines",
            "<u class=r><div class=d style='margin-top:9px'></div><s class=a style='left:0;top:0'></s></u>",
            &[
                [0.0, 0.0, 200.0, 30.0],
                [0.0, 9.0, 50.0, 30.0],
                [0.0, 0.0, 10.0, 10.0],
            ],
        ),
    ];
    for (case, content, expected) in cases {
        assert_rects(&Page::new(content).offsets("u, s, .d"), expected, case);
    }
}

#[test]
fn an_inline_element_without_lines_has_an_empty_box_and_a_forced_break_leaves_a_piece() {
    let floats = Page::new("<u><i></i></u>");
    assert_eq!(floats.bounds("u")[1], [0.0; 4]);
    let broken = Page::new("<u style='font-size:20px'><br><i></i></u>");
    let [x, _, width, height] = broken.bounds("u")[1];
    assert_eq!([x, width], [0.0, 0.0]);
    assert!(height > 20.0, "{height}");
}

/// The static position of a vertical box moves with the horizontal line around it.
#[test]
fn a_float_on_a_line_carries_the_static_position_of_a_vertical_box() {
    let page = Page::new(
        "<b></b><br><i style='writing-mode:vertical-rl'>\
         <s style='position:absolute;width:6px;height:8px'></s></i>",
    );
    assert_eq!(page.bounds("i")[1], [0.0, 20.0, 50.0, 30.0]);
    assert_eq!(page.bounds("s")[1], [44.0, 20.0, 6.0, 8.0]);
}

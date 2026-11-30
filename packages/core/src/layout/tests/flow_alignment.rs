// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `flex-start` and `flex-end` compute to `flow-start` and `flow-end` (stylo-0.24.0/0027), which
//! must lay out as the flex keywords did: main or cross start in flex, start elsewhere.

use crate::DomHandle;

fn x_y(body: &str) -> Vec<(f32, f32)> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{body}</body>"),
        "https://example.com/",
    );
    dom.set_viewport(400, 600);
    dom.resolve_layout();
    ["#a", "#b"]
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("query parses");
            assert!(id > 0, "selector must match: {selector}");
            let (x, y, _, _) = dom.test_get_inline_aware_rect(id as u32);
            (x, y)
        })
        .collect()
}

fn layouts(container: &str, item: &str) -> Vec<Vec<(f32, f32)>> {
    ["flex", "flow"]
        .iter()
        .flat_map(|kind| {
            ["start", "end"].map(|edge| {
                let container = container.replace("EDGE", &format!("{kind}-{edge}"));
                let item = item.replace("EDGE", &format!("{kind}-{edge}"));
                x_y(&format!(
                    "<div style='width:200px;height:100px;{container}'>\
                     <div id=a style='width:20px;height:10px;{item}'></div>\
                     <div id=b style='width:30px;height:16px'></div></div>"
                ))
            })
        })
        .collect()
}

#[test]
fn flow_keywords_lay_out_like_flex_keywords() {
    // [flex-start, flex-end, flow-start, flow-end] for each container.
    let cases = [
        (
            "display:flex;flex-direction:row-reverse;justify-content:EDGE",
            "",
            [[(180.0, 0.0), (150.0, 0.0)], [(30.0, 0.0), (0.0, 0.0)]],
        ),
        (
            "display:flex;flex-wrap:wrap-reverse;align-items:EDGE",
            "",
            [[(0.0, 90.0), (20.0, 84.0)], [(0.0, 0.0), (20.0, 0.0)]],
        ),
        (
            "display:flex;flex-flow:column wrap;align-content:EDGE",
            "",
            [[(0.0, 0.0), (0.0, 10.0)], [(170.0, 0.0), (170.0, 10.0)]],
        ),
        (
            "display:flex;align-items:center",
            "align-self:EDGE",
            [[(0.0, 0.0), (20.0, 42.0)], [(0.0, 90.0), (20.0, 42.0)]],
        ),
        (
            "display:grid;grid-template-columns:100px 100px;justify-items:EDGE;align-content:EDGE",
            "justify-self:EDGE",
            [[(0.0, 0.0), (100.0, 0.0)], [(80.0, 84.0), (170.0, 84.0)]],
        ),
    ];
    for (container, item, [start, end]) in cases {
        let got = layouts(container, item);
        let want = [start, end, start, end]
            .map(|positions| positions.to_vec())
            .to_vec();
        assert_eq!(got, want, "{container} / {item}");
    }
}

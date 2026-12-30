// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

/// Position and size of every box that `selector` matches, in a page without margins.
fn boxes(html: &str, selectors: &[&str]) -> Vec<[f32; 4]> {
    let page = format!("<!DOCTYPE html><body style='margin:0'>{html}");
    let dom = DomHandle::new(&page, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let rect = |selector: &&str| {
        let id = dom.query_selector(selector).expect("valid selector");
        let rect = dom.test_get_inline_aware_rect(id as u32);
        [rect.0, rect.1, rect.2, rect.3]
    };
    selectors.iter().map(rect).collect()
}

/// Every item that spans the same number of columns gives its minimum before any of them gives
/// its largest size. A single item is not affected.
#[test]
fn spanning_items_give_their_minimum_before_their_largest_size() {
    let blocks = |sizes: &[u32]| -> String {
        let block = |width: &u32| {
            format!("<i style='display:inline-block;height:10px;width:{width}px'></i><wbr>")
        };
        sizes.iter().map(block).collect()
    };
    let grid = |first: &[u32], second: &[u32]| {
        format!(
            "<style>#g>div{{grid-column:1/-1}}</style>\
             <div id=g style='display:grid;justify-content:start;width:100px;column-gap:5px;\
             grid-template-columns:max-content fit-content(110px) max-content'>\
             <b id=a></b><b id=b></b><b id=c></b><div>{}</div><div>{}</div></div>",
            blocks(first),
            blocks(second)
        )
    };
    let cases: [(&[u32], [f32; 3]); 2] = [
        (&[30, 30, 10], [46.66, 6.67, 46.67]),
        (&[], [48.33, 3.33, 48.34]),
    ];
    for (second, want) in cases {
        let html = grid(&[20, 20, 20, 20, 20, 10], second);
        let widths = boxes(&html, &["#a", "#b", "#c"]);
        for (got, want) in widths.iter().zip(want) {
            assert!(
                (got[2] - want).abs() < 0.05,
                "{second:?}: {widths:?}, want {want}"
            );
        }
    }
}

/// Items that share an inline baseline keep the wider column they need after the rows are known.
#[test]
fn a_column_stays_as_wide_as_its_baseline_group() {
    let html = |display: &str, justify: &str| {
        format!(
            "<style>#g>div{{writing-mode:vertical-lr;line-height:1}}</style>\
             <div id=g style='display:{display};grid-auto-rows:50px;height:100px;\
             justify-content:start;font-size:10px;justify-items:{justify}'>\
             <div id=a style='grid-area:1/1;width:40px;height:40px'></div>\
             <div id=b style='grid-area:2/1;font-size:20px'>X</div>\
             <div id=c style='grid-area:1/2'>XX X</div></div>"
        )
    };
    let left = |html: &str| {
        let boxes = boxes(html, &["#a", "#c", "#g"]);
        [boxes[0][0], boxes[1][0], boxes[2][2]]
    };
    assert_eq!(left(&html("inline-grid", "baseline")), [10.0, 50.0, 60.0]);
    assert_eq!(left(&html("inline-grid", "start")), [0.0, 40.0, 50.0]);
    assert_eq!(left(&html("grid", "baseline")), [10.0, 50.0, 800.0]);
}

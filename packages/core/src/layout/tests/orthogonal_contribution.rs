// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A child on the other axis adds its border-box block size to the container's inline size.

use crate::DomHandle;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(2);

fn rects(html: &str, selectors: &[&str]) -> Vec<[f64; 4]> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    selectors
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("selector parses");
            assert!(id > 0, "{selector} must exist");
            let node = dom.resolve_node_id(id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height].map(f64::from)
        })
        .collect()
}

fn body(style: &str, content: &str) -> String {
    format!("<!DOCTYPE html><style>html,body{{margin:0;padding:0}}{style}</style>{content}")
}

#[test]
fn horizontal_floats_in_a_vertical_container_stack_by_block_size() {
    let html = body(
        ".b{float:left;width:125px;writing-mode:vertical-lr}.a{float:left;writing-mode:horizontal-tb}",
        "<div class=b id=b>\
           <div class=a id=a1 style='width:62px;height:70px'></div>\
           <div class=a id=a2 style='width:70px;height:80px'></div>\
           <div class=a id=a3 style='width:86px;height:100px'></div>\
           <div class=a id=a4 style='width:102px;height:125px'></div>\
         </div>",
    );
    assert_eq!(
        rects(&html, &["#b", "#a1", "#a2", "#a3", "#a4"]),
        vec![
            [0.0, 0.0, 125.0, 375.0],
            [0.0, 0.0, 62.0, 70.0],
            [0.0, 70.0, 70.0, 80.0],
            [0.0, 150.0, 86.0, 100.0],
            [0.0, 250.0, 102.0, 125.0],
        ]
    );
}

#[test]
fn a_table_cell_sized_by_an_orthogonal_block_child() {
    let html = body(
        "",
        "<div id=tc style='display:table-cell'>\
           <div id=v style='writing-mode:vertical-rl'>\
             <div id=f style='width:200px;height:100px'></div>\
           </div>\
         </div>",
    );
    assert_eq!(
        rects(&html, &["#tc", "#v", "#f"]),
        vec![
            [0.0, 0.0, 200.0, 100.0],
            [0.0, 0.0, 200.0, 100.0],
            [0.0, 0.0, 200.0, 100.0],
        ]
    );
}

#[test]
fn a_table_cell_sized_by_an_orthogonal_inline_block_child() {
    let html = body(
        "body{line-height:0}",
        "<div id=tc style='display:table-cell'>\
           <div id=v style='writing-mode:vertical-rl'>\
             <div id=f style='display:inline-block;width:200px;height:100px'></div>\
           </div>\
         </div>",
    );
    assert_eq!(
        rects(&html, &["#tc", "#v"]),
        vec![[0.0, 0.0, 200.0, 100.0], [0.0, 0.0, 200.0, 100.0]]
    );
}

#[test]
fn a_table_cell_sized_by_a_parallel_block_child() {
    let html = body(
        "",
        "<div id=tc style='display:table-cell'>\
           <div id=v>\
             <div id=f style='width:200px;height:100px'></div>\
           </div>\
         </div>",
    );
    assert_eq!(
        rects(&html, &["#tc", "#v", "#f"]),
        vec![
            [0.0, 0.0, 200.0, 100.0],
            [0.0, 0.0, 200.0, 100.0],
            [0.0, 0.0, 200.0, 100.0],
        ]
    );
}

#[test]
fn vertical_floats_in_a_vertical_container_keep_their_inline_sizes() {
    let html = body(
        ".b{float:left;width:125px;writing-mode:vertical-lr}.a{float:left}",
        "<div class=b id=b>\
           <div class=a id=a1 style='width:62px;height:70px'></div>\
           <div class=a id=a2 style='width:70px;height:80px'></div>\
           <div class=a id=a3 style='width:86px;height:100px'></div>\
           <div class=a id=a4 style='width:102px;height:125px'></div>\
         </div>",
    );
    assert_eq!(rects(&html, &["#b"]), vec![[0.0, 0.0, 125.0, 375.0]]);
}

#[test]
fn nested_orthogonal_blocks_stay_cheap_and_keep_their_size() {
    let depth = 40;
    let open: String = (0..depth)
        .map(|level| {
            let mode = if level % 2 == 0 {
                "vertical-rl"
            } else {
                "horizontal-tb"
            };
            format!("<div style='writing-mode:{mode}'>")
        })
        .collect();
    let html = body(
        "",
        &format!(
            "<div id=root style='float:left'>{open}\
               <div id=leaf style='width:10px;height:10px'></div>\
             {}</div>",
            "</div>".repeat(depth)
        ),
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    let start = Instant::now();
    dom.resolve_layout();
    let elapsed = start.elapsed();
    assert!(elapsed < LIMIT, "{depth} levels took {elapsed:?}");
    let id = dom.query_selector("#root").expect("selector parses");
    assert!(id > 0, "#root must exist");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    assert_eq!(
        [rect.x, rect.y, rect.width, rect.height].map(f64::from),
        [0.0, 0.0, 10.0, 10.0]
    );
}

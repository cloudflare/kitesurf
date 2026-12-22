// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where boxes sit whose own margins collapse through them.

use crate::DomHandle;

/// Block positions of the `.k` boxes, relative to the container.
fn tops(container: &str, content: &str) -> Vec<f32> {
    let page = format!(
        "<!DOCTYPE html><style>body{{margin:0}}#w{{width:50px;{container}}}\
         .b{{height:20px}}</style><div id=w>{content}</div>"
    );
    let dom = DomHandle::new(&page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let top = |id: i32| dom.test_client_rects(id as u32)[0].1;
    let container = top(dom.query_selector_all("#w").expect("query parses")[0]);
    let ids = dom.query_selector_all(".k").expect("query parses");
    ids.iter().map(|&id| top(id) - container).collect()
}

#[test]
fn an_end_margin_moves_only_what_follows_the_box() {
    let before = "<div class=b></div>";
    let after = "<div class='b k'></div>";
    let check = |inner: &str, want: &[f32]| {
        assert_eq!(
            tops("", &format!("{before}{inner}{after}")),
            want,
            "{inner}"
        );
    };
    check(
        "<div class=k style='margin:5px 0 7px'></div>",
        &[25.0, 27.0],
    );
    check(
        "<div class=k style='margin-bottom:-30px'></div>",
        &[20.0, -10.0],
    );
    check(
        "<div class=k style='margin:0 0 9px'></div><div class=k style='margin:6px 0 15px'></div>",
        &[20.0, 29.0, 35.0],
    );
}

#[test]
fn margins_of_empty_children_move_the_box_around_them() {
    let page = |inner: &str| {
        tops(
            "",
            &format!("<div class=b></div>{inner}<div class='b k'></div>"),
        )
    };
    let last =
        "<div class=k style='margin:5px 0 7px'><div class=k style='margin:0 0 10px'></div></div>";
    assert_eq!(page(last), [30.0, 30.0, 30.0]);
    let two = "<div class=k><div class=k style='margin:3px 0 10px'></div>\
               <div class=k style='margin:6px 0 12px'></div></div>";
    assert_eq!(page(two), [32.0, 32.0, 32.0, 32.0]);
    let deep = "<div class=k style='margin-bottom:9px'><div class=k style='margin-top:3px'>\
                <div class=k style='margin-bottom:5px'></div></div></div>";
    assert_eq!(page(deep), [25.0, 25.0, 25.0, 29.0]);
}

#[test]
fn a_formatting_context_keeps_the_first_start_margin() {
    let content = "<div class=k style='margin:5px 0 7px'></div>\
                   <div class=k style='margin:2px 0 11px'></div><div class='b k'></div>";
    assert_eq!(tops("display:flow-root", content), [5.0, 7.0, 11.0]);
    let first = "<div class=k style='margin-bottom:-30px'></div><div class='b k'></div>";
    assert_eq!(tops("columns:1", first), [0.0, -30.0]);
    assert_eq!(tops("", first), [0.0, 0.0]);
}

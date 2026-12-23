// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A box with layout containment has no baseline, for its line and for the containers around it.

use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0;font:10px/10px Ahem}\
    div{display:flow-root}i{display:inline-block;width:4px;height:4px}\
    u{display:block;height:20px;width:10px}.k{display:inline-block}p{margin:0}\
    .c{contain:layout}.x{display:inline-block;width:10px;margin:3px 0 7px;padding:2px;\
    border:1px solid}</style>";

fn laid_out(body: &str) -> DomHandle {
    let dom = DomHandle::new(&format!("{STYLE}{body}"), "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

/// Distance from the top of the box `s` to the bottom of the marker `r`.
fn baseline(dom: &DomHandle) -> f32 {
    let top = |selector: &str| {
        let node = dom.query_selector(selector).expect("query");
        assert!(node > 0, "no element for {selector}");
        dom.test_get_inline_aware_rect(node as u32).1
    };
    top("#r") + 4.0 - top("#s")
}

#[test]
fn layout_containment_hides_baselines() {
    let block = "<p class=c>X<u></u></p>";
    for (row, inside, want) in [
        ("", "<b class='x' id=s>X<u></u></b>".to_owned(), 11.0),
        ("", "<b class='x c' id=s>X<u></u></b>".to_owned(), 43.0),
        (
            "",
            "<b class='x' id=s style='contain:paint'>X<u></u></b>".to_owned(),
            11.0,
        ),
        (
            "",
            "<b class='x c' id=s style='display:inline-flex'>X<u></u></b>".to_owned(),
            33.0,
        ),
        ("", format!("<b class=k id=s>X{block}</b>"), 8.0),
        ("", format!("<b class=k id=s>{block}</b>"), 30.0),
        ("", format!("<b class=k id=s>{block}X<u></u></b>"), 38.0),
        (
            "",
            format!("<b id=s style='display:inline-flex'>{block}</b>"),
            30.0,
        ),
        (
            "",
            format!("<b id=s style='display:inline-grid'>{block}</b>"),
            30.0,
        ),
        (
            "display:flex;align-items:baseline",
            "<b class='x c' id=s>X<u></u></b>".to_owned(),
            36.0,
        ),
        (
            "display:grid;grid-template-columns:20px 40px;align-items:baseline",
            "<b class='x c' id=s>X<u></u></b>".to_owned(),
            36.0,
        ),
    ] {
        let dom = laid_out(&format!("<div style='{row}'><i id=r></i>{inside}</div>"));
        let got = baseline(&dom);
        assert!(
            (got - want).abs() < 0.05,
            "{row} {inside}: got {got}, want {want}"
        );
    }
}

#[test]
fn a_new_containment_moves_the_box_on_its_line() {
    let dom = laid_out("<div><i id=r></i><b class=x id=s>X<u></u></b></div>");
    assert_eq!(baseline(&dom), 11.0);
    let node = dom.query_selector("#s").expect("query") as u32;
    dom.set_attribute(node, "class", "x c");
    dom.resolve_layout();
    assert_eq!(baseline(&dom), 43.0);
    dom.set_attribute(node, "class", "x");
    dom.resolve_layout();
    assert_eq!(baseline(&dom), 11.0);
}

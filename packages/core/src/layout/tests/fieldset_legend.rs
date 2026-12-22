// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rendered `<legend>` sits on the fieldset's top border and shrinks to fit.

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

fn page(body: &str) -> String {
    format!(
        concat!(
            "<!DOCTYPE html><style>",
            "html,body{{margin:0}}",
            "fieldset{{margin:0;border:2px solid;padding:5px;min-width:0}}",
            "legend{{margin:0;font:16px/20px Ahem}}",
            "#l{{margin:0;padding:0;border:0}}",
            "div.c{{height:30px}}",
            "</style>{body}"
        ),
        body = body
    )
}

#[test]
fn rendered_legend_sits_on_the_top_border_and_shrinks() {
    let dom = laid_out(&page(concat!(
        "<fieldset id=f><legend id=l style=\"height:20px;width:50px\">x</legend><div class=c></div></fieldset>",
        "<fieldset id=g style=\"border:2px solid;padding:5px;min-width:0\"><legend id=m style=\"height:20px\">x</legend><div class=c></div></fieldset>",
    )));
    let f = rect(&dom, "#f");
    assert!(
        (f[2] - 800.0).abs() < 0.1 && (f[3] - 62.0).abs() < 0.1,
        "fieldset f {f:?}, want 800x62"
    );
    let l = rect(&dom, "#l");
    assert!(
        (l[0] - 7.0).abs() < 0.1
            && l[1].abs() < 0.1
            && (l[2] - 50.0).abs() < 0.1
            && (l[3] - 20.0).abs() < 0.1,
        "legend l {l:?}, want 7,0 50x20"
    );
    let child = rect(&dom, "#f > div");
    assert!(
        (child[0] - 7.0).abs() < 0.1
            && (child[1] - 25.0).abs() < 0.1
            && (child[2] - 786.0).abs() < 0.1
            && (child[3] - 30.0).abs() < 0.1,
        "fieldset child {child:?}, want 7,25 786x30"
    );
    let m = rect(&dom, "#m");
    assert!(
        (m[2] - 20.0).abs() < 0.1 && (m[3] - 20.0).abs() < 0.1,
        "shrunk legend {m:?}, want 20x20"
    );
}

#[test]
fn legend_align_attribute_moves_the_legend_in_the_content_box() {
    let html = concat!(
        "<!DOCTYPE html><style>html,body{margin:0}",
        "fieldset{margin:0;padding:10px;border:4px solid;width:150px}",
        "legend{padding:0;border:0;width:50px;height:20px}</style>",
        "<fieldset><legend id=l align=left></legend></fieldset>",
        "<fieldset><legend id=c align=center></legend></fieldset>",
        "<fieldset><legend id=r align=right></legend></fieldset>"
    );
    let dom = laid_out(html);
    for (selector, want_x) in [("#l", 14.0), ("#c", 64.0), ("#r", 114.0)] {
        let got = rect(&dom, selector);
        assert!(
            (got[0] - want_x).abs() < 0.1,
            "{selector} x {}, want {want_x}",
            got[0]
        );
    }
}

#[test]
fn legend_offset_follows_the_border_and_its_height() {
    let cases = [
        (0.0, 0.0, 20.0, Some(50.0), 0.0, 20.0),
        (2.0, 5.0, 20.0, Some(62.0), 0.0, 25.0),
        (30.0, 5.0, 20.0, Some(100.0), 5.0, 35.0),
        (40.0, 0.0, 20.0, None, 10.0, 40.0),
        (30.0, 0.0, 10.0, None, 10.0, 30.0),
        (10.0, 0.0, 20.0, None, 0.0, 20.0),
        (30.0, 0.0, 40.0, None, 0.0, 40.0),
    ];
    for (border, padding, legend, height, legend_y, child_y) in cases {
        let html = page(&format!(
            concat!(
                "<fieldset id=f style=\"margin:0;border:{}px solid;padding:{}px;min-width:0\">",
                "<legend id=l style=\"margin:0;padding:0;border:0;height:{}px\">x</legend>",
                "<div id=c class=c></div></fieldset>"
            ),
            border, padding, legend
        ));
        let dom = laid_out(&html);
        let f = rect(&dom, "#f");
        if let Some(want) = height {
            assert!(
                (f[3] - want).abs() < 0.1,
                "border {border} padding {padding} legend {legend}: height {}, want {want}",
                f[3]
            );
        }
        let l = rect(&dom, "#l");
        assert!(
            (l[1] - f[1] - legend_y).abs() < 0.1,
            "border {border} padding {padding} legend {legend}: legend y {}, want {legend_y}",
            l[1] - f[1]
        );
        let c = rect(&dom, "#c");
        assert!(
            (c[1] - f[1] - child_y).abs() < 0.1,
            "border {border} padding {padding} legend {legend}: child y {}, want {child_y}",
            c[1] - f[1]
        );
    }
}

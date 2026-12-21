// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid item contributions, baselines, aspect ratio sizing, and normal alignment
//! of form controls against replaced boxes.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

const IMG_8X16: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAQCAIAAACk6KkqAAAAI0lEQVQY02NkYPjPgACMcBYTAw4wOCVY/jc0InxRzzBU/QEAksADovuGu4QAAAAASUVORK5CYII=";

fn laid_out(body: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><html><head><style>body{{margin:0;font:20px/20px monospace}}</style>\
             </head><body>{body}</body></html>"
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn size(dom: &DomHandle, selector: &str) -> (f32, f32) {
    let (_, _, width, height) = rect(dom, selector);
    (width, height)
}

#[track_caller]
fn assert_close(got: f32, want: f32, what: &str) {
    assert!(
        (got - want).abs() < 0.6,
        "{what}: expected {want}, got {got}"
    );
}

#[test]
fn percentage_preferred_size_is_auto_for_contributions() {
    let dom = laid_out(
        "<style>.g{display:inline-grid;grid-template:100px / minmax(auto,100px)}\
         .s{display:grid}.w{width:200px;height:10px}</style>\
         <div class=g id=g><div class=s id=s style=\"width:100%\"><div class=w></div></div></div>",
    );
    assert_eq!(size(&dom, "#g"), (100.0, 100.0));
    assert_close(size(&dom, "#s").0, 100.0, "subgrid item width");
}

#[test]
fn baseline_items_keep_their_own_heights() {
    let dom = laid_out(
        "<style>.g{display:grid;grid-auto-flow:column;justify-items:start;\
         align-items:baseline;width:400px}\
         .i{border:2px solid;padding:6px 3px 7px 8px;margin:10px 6px 4px 12px}\
         .a{font-size:24px;line-height:24px}.b{font-size:32px;line-height:32px}\
         .c{font-size:48px;line-height:48px}</style>\
         <div class=g id=g><div class=\"i a\" id=a>X</div><div class=\"i b\" id=b>X</div>\
         <div class=\"i c\" id=c>X</div></div>",
    );
    let ha = size(&dom, "#a").1;
    let hb = size(&dom, "#b").1;
    let hc = size(&dom, "#c").1;
    assert_close(size(&dom, "#g").0, 400.0, "grid width");
    assert!(
        ha + 1.0 < hb && hb + 1.0 < hc,
        "baseline items must keep distinct natural heights, got {ha}, {hb}, {hc}"
    );
}

#[test]
fn vertical_item_block_size_uses_border_width() {
    let dom = laid_out(
        "<style>.g{display:grid;grid-auto-flow:column;writing-mode:vertical-lr;\
         justify-items:start;align-items:start}\
         .i{border:2px solid;padding:6px 3px 7px 8px;margin:10px 6px 4px 12px;\
         font-size:24px;line-height:24px}</style>\
         <div class=g id=g><div class=i id=i>X</div></div>",
    );
    let (_, _, iw, ih) = rect(&dom, "#i");
    let (_, _, gw, _) = rect(&dom, "#g");
    assert!(
        iw > 20.0 && (iw - ih).abs() > 1.0,
        "vertical item block size must come from its border width, got {iw}x{ih}"
    );
    assert_close(
        gw,
        iw + 18.0,
        "vertical grid width includes horizontal margins",
    );
}

#[test]
fn vertical_baseline_alignment_moves_items_along_block_axis() {
    let markup = |align: &str| {
        format!(
            "<style>.g{{display:grid;grid-auto-flow:column;writing-mode:vertical-lr;\
             justify-items:start;align-items:{align}}}\
             .i{{border:2px solid;padding:6px 3px 7px 8px;margin:10px 6px 4px 12px}}\
             .a{{font-size:24px;line-height:24px}}.b{{font-size:32px;line-height:32px}}\
             .c{{font-size:48px;line-height:48px}}</style>\
             <div class=g><div class=\"i a\" id=a>X</div><div class=\"i b\" id=b>X</div>\
             <div class=\"i c\" id=c>X</div></div>"
        )
    };
    let baseline = laid_out(&markup("baseline"));
    let xs = [
        rect(&baseline, "#a").0,
        rect(&baseline, "#b").0,
        rect(&baseline, "#c").0,
    ];
    assert!(
        (xs[0] - xs[1]).abs() > 0.6 || (xs[1] - xs[2]).abs() > 0.6,
        "vertical baseline alignment must shift items along the block axis, got {xs:?}"
    );
    let start = laid_out(&markup("start"));
    let sx = rect(&start, "#a").0;
    for selector in ["#b", "#c"] {
        assert_close(
            rect(&start, selector).0,
            sx,
            "start-aligned vertical items share an edge",
        );
    }
}

#[test]
fn orthogonal_item_contributes_its_block_size() {
    let dom = laid_out(
        "<style>.g{display:grid;grid-auto-flow:column;justify-items:start;\
         align-items:start;width:300px;height:100px}\
         .i{border:2px solid;padding:6px 3px 7px 8px;margin:10px 6px 4px 12px;\
         font-size:24px;line-height:24px}.v{writing-mode:vertical-lr}</style>\
         <div class=g id=g><div class=\"i v\" id=i>X</div></div>",
    );
    assert_eq!(size(&dom, "#g"), (300.0, 100.0));
    let (_, _, iw, ih) = rect(&dom, "#i");
    assert!(
        iw > 20.0 && (iw - ih).abs() > 1.0,
        "orthogonal item must contribute its block size, got {iw}x{ih}"
    );
}

#[test]
fn css_aspect_ratio_beats_natural_ratio() {
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><style>body{{margin:0}}\
             .g{{display:grid;width:400px}}img{{block-size:100px}}</style>\
             <div class=g><img id=i src=\"{IMG_8X16}\" style=\"aspect-ratio:2/1\"></div>"
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom.resolve_layout();
    assert_eq!(size(&dom, "#i"), (200.0, 100.0));
}

#[test]
fn clamped_inline_size_feeds_the_aspect_ratio() {
    let dom = laid_out(
        "<style>.g{display:grid;width:300px}</style>\
         <div class=g><div id=a style=\"width:200px;max-width:100px;aspect-ratio:1\"></div></div>",
    );
    assert_eq!(size(&dom, "#a"), (100.0, 100.0));
}

#[test]
fn percentage_block_size_uses_container_block_basis() {
    let dom = laid_out(
        "<style>.t{height:100px}.g{display:inline-grid;height:100%}</style>\
         <div class=t><div class=g id=g><div id=a style=\"height:100%;aspect-ratio:1\"></div></div></div>",
    );
    assert_eq!(size(&dom, "#g"), (100.0, 100.0));
}

#[test]
fn percentage_height_item_skips_baseline_in_auto_row() {
    let dom = laid_out(
        "<div><span style=\"display:inline-block;width:0;height:0\"></span>\
         <span id=g style=\"display:inline-grid;grid-template:auto/50px 50px;align-items:baseline\">\
         <canvas id=c style=\"width:50px;height:100%;background:green\"></canvas>\
         <div id=d style=\"height:200px;background:blue\">x</div></span></div>",
    );
    let (gx, gy, gw, gh) = rect(&dom, "#g");
    let (cx, cy, cw, ch) = rect(&dom, "#c");
    let (dx, dy, dw, dh) = rect(&dom, "#d");
    assert_close(gw, 100.0, "grid width");
    assert_close(gh, 200.0, "grid height");
    assert_close(cx, gx, "canvas x");
    assert_close(cy, gy, "canvas y");
    assert_close(cw, 50.0, "canvas width");
    assert_close(ch, 200.0, "canvas height");
    assert_close(dx, gx + 50.0, "text item x");
    assert_close(dy, gy, "text item y");
    assert_close(dw, 50.0, "text item width");
    assert_close(dh, 200.0, "text item height");
}

#[test]
fn grid_text_item_does_not_repeat_the_grid_margin() {
    let dom = laid_out(
        "<div id=g style=\"display:grid;margin-top:25px;margin-left:7px;height:30px\">\
         <span id=t>baseline</span></div>",
    );
    let (gx, gy, _, _) = rect(&dom, "#g");
    let grid_id = query_selector_id(&dom, "#g");
    let text_id = dom.child_ids(grid_id)[0];
    let (tx, ty, _, _) = dom.test_bounding_rect(text_id);
    assert_close(gx, 7.0, "grid x");
    assert_close(gy, 25.0, "grid y");
    assert_close(tx, gx, "text x");
    assert_close(ty, gy, "text y");
}

#[test]
fn inline_grid_orthogonal_item_fit_content_uses_block_basis() {
    let markup = |extra: &str, height: f32| {
        format!(
            "<style>.g{{display:inline-grid;height:{height}px}}\
             .v{{writing-mode:vertical-lr;line-height:0}}\
             .v span{{display:inline-block;height:100px;width:50px}}</style>\
             <div class=g id=g><div class=v {extra}><span></span><span></span></div></div>"
        )
    };
    let full = laid_out(&markup("", 100.0));
    assert_close(size(&full, "#g").0, 100.0, "grid width at 100px");
    let half = laid_out(&markup("", 50.0));
    assert_close(size(&half, "#g").0, 100.0, "grid width at 50px");
    let definite = laid_out(&markup("style=\"width:30px\"", 100.0));
    assert_close(size(&definite, "#g").0, 30.0, "definite item width");

    let horizontal = laid_out(
        "<style>.g{display:inline-grid;height:100px}\
         .h span{display:inline-block;height:50px;width:50px}</style>\
         <div class=g id=g><div class=h><span></span><span></span></div></div>",
    );
    assert_close(
        size(&horizontal, "#g").0,
        100.0,
        "horizontal item contributes its own width",
    );
}

#[test]
fn form_controls_stretch_under_normal_alignment() {
    let range = laid_out(
        "<style>.g{display:grid;width:300px;grid-auto-rows:80px}</style>\
         <div class=g><input id=r type=range style=\"margin:0\"></div>",
    );
    assert_eq!(size(&range, "#r"), (300.0, 80.0));

    let canvas = laid_out(
        "<style>.g{display:grid;width:300px;grid-auto-rows:80px}</style>\
         <div class=g><canvas id=c width=20 height=20 style=\"margin:0\"></canvas></div>",
    );
    assert_eq!(size(&canvas, "#c"), (20.0, 20.0));
}

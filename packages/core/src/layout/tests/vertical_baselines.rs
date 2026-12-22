// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertical writing-mode baselines align inline blocks on the central baseline.

#![cfg(test)]

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = document(html);
    let ids = dom.query_selector_all(selector).expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

#[track_caller]
fn assert_close(got: f32, want: f32) {
    assert!((got - want).abs() <= 0.1, "expected {want}, got {got}");
}

fn line(div_style: &str, i_extra: &str, b_style: &str, b_text: &str) -> String {
    format!(
        "<div style=\"position:relative;height:200px;width:200px;font:20px/40px monospace;{div_style}\"><i id=i style=\"display:inline-block;width:30px;height:20px;{i_extra}\"></i><b id=b style=\"{b_style}\">{b_text}</b></div>"
    )
}

const B_STYLE: &str = "display:inline-block;width:60px;height:20px";

#[test]
fn vertical_rl_centres_inline_blocks_on_the_central_baseline() {
    let html = line("writing-mode:vertical-rl", "", B_STYLE, "");
    assert_close(rects(&html, "#i")[0][0], 155.0);
    assert_close(rects(&html, "#b")[0][0], 140.0);
}

#[test]
fn vertical_lr_centres_inline_blocks_on_the_central_baseline() {
    let html = line("writing-mode:vertical-lr", "", B_STYLE, "");
    assert_close(rects(&html, "#i")[0][0], 15.0);
    assert_close(rects(&html, "#b")[0][0], 0.0);
}

#[test]
fn vertical_block_start_margins_centre_the_margin_box() {
    let rl = line("writing-mode:vertical-rl", "margin-right:10px", B_STYLE, "");
    assert_close(rects(&rl, "#i")[0][0], 150.0);
    let lr = line("writing-mode:vertical-lr", "margin-left:10px", B_STYLE, "");
    assert_close(rects(&lr, "#i")[0][0], 20.0);
}

#[test]
fn vertical_align_offsets_vertical_inline_blocks() {
    for (mode, value, want) in [
        ("writing-mode:vertical-rl", "top", 170.0),
        ("writing-mode:vertical-rl", "bottom", 140.0),
        ("writing-mode:vertical-rl", "10px", 165.0),
        ("writing-mode:vertical-lr", "top", 30.0),
        ("writing-mode:vertical-lr", "bottom", 0.0),
        ("writing-mode:vertical-lr", "10px", 25.0),
    ] {
        let html = line(mode, &format!("vertical-align:{value}"), B_STYLE, "");
        assert_close(rects(&html, "#i")[0][0], want);
    }
}

#[test]
fn sideways_orientation_uses_the_alphabetic_baseline() {
    let rl = line(
        "writing-mode:vertical-rl;text-orientation:sideways;line-height:0",
        "",
        B_STYLE,
        "",
    );
    assert_close(rects(&rl, "#i")[0][0], 140.0);
    assert_close(rects(&rl, "#b")[0][0], 140.0);
    let lr = line(
        "writing-mode:vertical-lr;text-orientation:sideways;line-height:0",
        "",
        B_STYLE,
        "",
    );
    assert_close(rects(&lr, "#i")[0][0], 0.0);
    assert_close(rects(&lr, "#b")[0][0], 0.0);
}

#[test]
fn sideways_lr_aligns_right_edges() {
    let html = line("writing-mode:sideways-lr", "", B_STYLE, "");
    let i = rects(&html, "#i")[0];
    let b = rects(&html, "#b")[0];
    assert_close(i[0] + 30.0, b[0] + 60.0);
}

#[test]
fn horizontal_tb_aligns_bottoms() {
    let html = line("writing-mode:horizontal-tb", "", B_STYLE, "");
    let i = rects(&html, "#i")[0];
    let b = rects(&html, "#b")[0];
    assert_close(i[1] + 20.0, b[1] + 20.0);
}

#[test]
fn vertical_rl_inline_block_with_text_sets_line_extents() {
    let html = line(
        "writing-mode:vertical-rl",
        "",
        "display:inline-block;width:60px;height:40px",
        "Hg",
    );
    assert_close(rects(&html, "#i")[0][0], 165.0);
    assert_close(rects(&html, "#b")[0][0], 140.0);
}

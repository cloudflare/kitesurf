// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Atomic inline-level boxes and grid/flex items paint their own background and
//! contents as one unit, before the next sibling's background.

#![cfg(test)]

use super::pseudo_boxes::{dom, pixels, WIDTH};

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let index = ((y * WIDTH + x) * 4) as usize;
    [
        pixels[index],
        pixels[index + 1],
        pixels[index + 2],
        pixels[index + 3],
    ]
}

fn red_dominant(pixel: [u8; 4]) -> bool {
    pixel[0] > pixel[1] && pixel[0] > pixel[2]
}

#[test]
fn inline_block_paints_child_over_own_background() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div style=\"display:inline-block;width:100px;height:100px;background:red\">\
        <div style=\"width:100px;height:100px;background:green\"></div></div>";
    let painted = pixels(&dom(html));
    assert_eq!(pixel(&painted, 50, 50), [0, 128, 0, 255]);
}

#[test]
fn inline_grid_paints_child_over_own_background() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div style=\"display:inline-grid;grid:50px 50px/50px 50px;background:blue\">\
        <div style=\"grid-area:2/2;background:green\"></div></div>";
    let painted = pixels(&dom(html));
    assert_eq!(pixel(&painted, 75, 75), [0, 128, 0, 255]);
    assert_eq!(pixel(&painted, 25, 25), [0, 0, 255, 255]);
}

#[test]
fn grid_item_background_covers_earlier_item_inline_box() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div style=\"display:grid;grid:50px/50px\">\
        <div style=\"grid-area:1/1\"><span style=\"display:inline-block;width:40px;\
        height:40px;background:red\"></span></div>\
        <div style=\"grid-area:1/1;background:green\"></div></div>";
    let painted = pixels(&dom(html));
    for y in 0..50 {
        for x in 0..50 {
            let sample = pixel(&painted, x, y);
            assert!(
                !red_dominant(sample),
                "a red inline box shows through the later grid item at ({x}, {y}): {sample:?}"
            );
        }
    }
}

#[test]
fn later_block_background_paints_behind_earlier_inline_box() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div style=\"height:20px\"><span style=\"display:inline-block;width:20px;\
        height:20px;background:red\"></span></div>\
        <div style=\"background:green;height:40px;margin-top:-20px\"></div>";
    let painted = pixels(&dom(html));
    assert_eq!(pixel(&painted, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel(&painted, 100, 10), [0, 128, 0, 255]);
}

#[test]
fn fixed_child_paints_over_its_positioned_ancestor() {
    for ancestor in ["position:relative;left:50px", "position:static"] {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}div{{width:100px;height:100px}}</style>\
             <div style=\"{ancestor};background:red\">\
             <div style=\"position:fixed;background:green\"></div></div>"
        );
        let painted = pixels(&dom(&html));
        assert_eq!(pixel(&painted, 75, 50), [0, 128, 0, 255], "{ancestor}");
    }
}

#[test]
fn positioned_table_paints_column_background() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <table style=\"border-spacing:0;position:absolute;top:0;left:0\">\
        <col style=\"background:yellow\">\
        <tr><td style=\"width:50px;height:50px\"></td></tr></table>";
    let painted = pixels(&dom(html));
    assert_eq!(pixel(&painted, 25, 25), [255, 255, 0, 255]);
}

#[test]
fn same_color_border_corners_have_no_seam() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div style=\"width:70px;height:30px;border:5px solid aqua;\
        border-right-color:red\"></div>";
    let painted = pixels(&dom(html));
    for (x, y) in [(0, 0), (2, 2), (2, 37)] {
        assert_eq!(
            pixel(&painted, x, y),
            [0, 255, 255, 255],
            "same-color border corner at ({x}, {y}) has a seam"
        );
    }
}

#[test]
fn table_row_background_skips_border_spacing_gaps() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <style>table{border-collapse:separate;border-spacing:4px;border:0}\
        tr{background:rgb(0,255,0)}td{padding:0;border:0;width:20px;height:10px}</style>\
        <table><tbody><tr><td></td><td></td></tr><tr><td></td><td></td></tr></tbody></table>";
    let painted = pixels(&dom(html));
    assert_eq!(pixel(&painted, 10, 10), [0, 255, 0, 255]);
    assert_eq!(pixel(&painted, 36, 10), [0, 255, 0, 255]);
    assert_eq!(pixel(&painted, 26, 10), [255, 255, 255, 255]);
    assert_eq!(pixel(&painted, 10, 16), [255, 255, 255, 255]);
}

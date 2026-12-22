// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The caret and the selection of a text field are painted at the letters that they belong to. A
//! hidden paragraph with the same text says where those are.

use super::pseudo_boxes::{dom, pixels, WIDTH};
use crate::layout::client_rects::range_rects;
use crate::test_support::query_selector_id;
use crate::DomHandle;

const TEXT: &str = "Will iii mmm";
const FIELD_TOP: f32 = 10.0;
const REFERENCE_TOP: f32 = 70.0;

struct Bounds {
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
}

fn page(field: &str) -> DomHandle {
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}\
         #field,#ref{{position:absolute;left:10px;margin:0;width:100px;border:0;padding:0;\
         font:20px/24px sans-serif;white-space:pre-wrap}}\
         #field{{top:{FIELD_TOP}px;height:48px;color:transparent;background:white;caret-color:red}}\
         #field::selection{{background:#3367d1;color:transparent}}\
         #ref{{top:{REFERENCE_TOP}px;visibility:hidden}}</style>\
         {field}<p id=ref>{TEXT}</p>"
    );
    dom(&html)
}

fn select(dom: &DomHandle, start: usize, end: usize) {
    let field = query_selector_id(dom, "#field");
    dom.set_focus(field);
    assert!(dom.set_input_selection(field, start as u32, end as u32));
    dom.resolve_layout();
}

/// The place of the letters between two offsets, as x, width and the middle of the line.
/// The line is moved to where the field has it.
fn letters(dom: &DomHandle, start: usize, end: usize) -> Vec<[f32; 3]> {
    let text = dom.child_ids(query_selector_id(dom, "#ref"))[0];
    let node = dom.resolve_node_id(text).expect("text");
    let mut doc = dom.doc_for_test().borrow_mut();
    let rects = range_rects(&mut doc, (node, start), (node, end));
    let middle = |y: f32, height: f32| y + height * 0.5 - REFERENCE_TOP + FIELD_TOP;
    let rects = rects.iter();
    rects
        .map(|rect| [rect.x, rect.width, middle(rect.y, rect.height)])
        .collect()
}

fn painted(pixels: &[u8], rows: std::ops::Range<u32>, is_ink: fn(&[u8]) -> bool) -> Option<Bounds> {
    let mut bounds: Option<Bounds> = None;
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
        if !rows.contains(&y) || !is_ink(pixel) {
            continue;
        }
        let old = bounds.unwrap_or(Bounds {
            left: x,
            right: x,
            top: y,
            bottom: y,
        });
        bounds = Some(Bounds {
            left: old.left.min(x),
            right: old.right.max(x + 1),
            top: old.top.min(y),
            bottom: old.bottom.max(y + 1),
        });
    }
    bounds
}

fn is_red(pixel: &[u8]) -> bool {
    pixel[0] > 200 && pixel[1] < 80 && pixel[2] < 80
}

fn is_highlight(pixel: &[u8]) -> bool {
    pixel[0] < 120 && pixel[2] > 180
}

#[test]
fn the_caret_is_painted_beside_its_letter() {
    let dom = page(&format!("<textarea id=field>{TEXT}</textarea>"));
    let mut lines = Vec::new();
    for offset in 0..=TEXT.len() {
        select(&dom, offset, offset);
        let caret = painted(&pixels(&dom), 0..60, is_red).expect("a caret");
        let [x, _, middle] = letters(&dom, offset, offset)[0];
        assert_eq!(caret.right - caret.left, 1, "caret at {offset}");
        let distance = (caret.left as f32 - x).abs();
        assert!(distance <= 1.0, "caret at {offset}: {distance}px off");
        let rows = caret.top as f32..caret.bottom as f32;
        assert!(rows.contains(&middle), "the line of the caret at {offset}");
        lines.push(caret.top);
    }
    lines.dedup();
    assert_eq!(lines.len(), 2, "the text wraps");
}

#[test]
fn the_selection_covers_its_letters_on_every_line() {
    let dom = page(&format!("<textarea id=field>{TEXT}</textarea>"));
    select(&dom, 2, 11);
    let pixels = pixels(&dom);
    let lines = letters(&dom, 2, 11);
    assert_eq!(lines.len(), 2, "the text wraps");
    for [x, width, middle] in lines {
        let row = middle as u32;
        let ink = painted(&pixels, row..row + 1, is_highlight).expect("a highlight");
        let ends = [ink.left as f32 - x, ink.right as f32 - x - width];
        let is_near = ends.iter().all(|end| end.abs() <= 1.0);
        assert!(is_near, "the ends in row {row} are {ends:?}px off");
    }
}

#[test]
fn a_long_value_is_painted_inside_its_field_only() {
    let field = format!(
        "<input id=field style='color:red;padding:0 20px;width:60px' value='{}'>",
        TEXT.repeat(3)
    );
    let dom = page(&field);
    let start = painted(&pixels(&dom), 0..60, is_red).expect("text");
    let field = query_selector_id(&dom, "#field");
    select(&dom, TEXT.len() * 3, TEXT.len() * 3);
    dom.reveal_caret(field);
    assert!(dom.set_input_text(field, &TEXT.repeat(4)));
    dom.resolve_layout();
    let end = painted(&pixels(&dom), 0..60, is_red).expect("text");
    for ink in [start, end] {
        assert!(ink.left >= 30 && ink.right <= 90, "the padding is empty");
    }
}

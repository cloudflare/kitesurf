// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes at fractional positions paint on whole pixels, as in Chrome 159.

use crate::paint::screenshot::{paint_document_to_image, ImageFormat};
use crate::DomHandle;

/// Red channel changes along one row, as `(x, value)` pairs.
fn row(html: &str, y: usize) -> Vec<(usize, u8)> {
    const WIDTH: u32 = 60;
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><style>div{{position:absolute;background:#000}}</style>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(WIDTH, 60);
    dom.resolve_layout();
    let png = paint_document_to_image(
        &mut dom.doc_for_test().borrow_mut(),
        WIDTH,
        60,
        ImageFormat::Png,
        80,
    )
    .expect("png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png[..]))
        .read_info()
        .expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    reader.next_frame(&mut pixels).expect("png frame");
    let start = y * WIDTH as usize * 4;
    let reds = (0..WIDTH as usize).map(|x| (x, pixels[start + x * 4]));
    let mut changes: Vec<(usize, u8)> = reds.collect();
    changes.dedup_by_key(|(_, red)| *red);
    changes
}

#[test]
fn fractional_boxes_have_sharp_edges() {
    let html = "<div style='left:10.4px;top:10.4px;width:20.3px;height:20.3px'></div>";
    assert_eq!(row(html, 20), [(0, 255), (10, 0), (31, 255)]);
    assert_eq!(row(html, 9), [(0, 255)]);
    assert_eq!(row(html, 10), [(0, 255), (10, 0), (31, 255)]);
}

#[test]
fn fractional_overflow_clips_have_sharp_edges() {
    let html = "<div style='left:10.6px;top:10.6px;width:20px;height:20px;overflow:hidden;\
                background:none'><div style='width:50px;height:50px'></div></div>";
    assert_eq!(row(html, 20), [(0, 255), (11, 0), (31, 255)]);
}

#[test]
fn a_rotated_box_drops_its_fractional_origin() {
    let html = "<div style='left:10.6px;top:10.6px;width:20px;height:20px;\
                transform:rotate(90deg)'></div>";
    assert_eq!(row(html, 20), [(0, 255), (11, 0), (31, 255)]);
}

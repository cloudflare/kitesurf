// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A local picture decodes its own raster images instead of expecting a host resource.

use crate::DomHandle;
use crate::paint::screenshot::{paint_document_to_image, ImageFormat};

const RED_32: &str = concat!(
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAYAAABzenr0AAAAK0lEQVR4",
    "nO3OIQEAAAwEoetfeovxBoGnq1tKQEBAQEBAQEBAQEBAQEBgHXhUDfhqRFDd3gAAAABJRU5ErkJggg=="
);

#[test]
fn a_raster_image_of_a_kilopixel_paints_in_a_local_picture() {
    let html = format!(
        "<!doctype html><body style=margin:0>\
         <div style='width:32px;height:32px;background:url({RED_32})'></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(40, 40);
    dom.resolve_layout();
    let png = paint_document_to_image(
        &mut dom.doc_for_test().borrow_mut(),
        40,
        40,
        ImageFormat::Png,
        80,
    )
    .expect("png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png[..]))
        .read_info()
        .expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    reader.next_frame(&mut pixels).expect("png frame");
    let at = |x: usize, y: usize| {
        let start = (y * 40 + x) * 4;
        [
            pixels[start],
            pixels[start + 1],
            pixels[start + 2],
            pixels[start + 3],
        ]
    };
    assert_eq!(at(16, 16), [255, 0, 0, 255]);
    assert_eq!(at(36, 36), [255, 255, 255, 255]);
}

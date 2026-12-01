// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collapsed-border table geometry.

const WIDTH: u32 = 200;
const HEIGHT: u32 = 200;

fn render(html: &str) -> Vec<u8> {
    let png = crate::paint::screenshot::ks_render_html_to_png(
        html,
        "https://test.example/",
        WIDTH,
        HEIGHT,
    );
    decode(&png)
}

fn decode(png: &[u8]) -> Vec<u8> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    reader.next_frame(&mut pixels).expect("png frame");
    pixels
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> (u8, u8, u8) {
    let index = ((y * WIDTH + x) * 4) as usize;
    (pixels[index], pixels[index + 1], pixels[index + 2])
}

const STYLE: &str = "<style>\
  html, body { margin: 0 }\
  table { border-collapse: collapse }\
  td { border: 10px solid black; line-height: 0; padding: 0 }\
  span { display: inline-block; width: 10px; height: 10px; background: grey }\
</style>";

const CELL: &str = "<td><span></span></td>";

/// An empty row has no cells, so its two collapsed border bands overlap at the
/// same grid line. It must not add a second band or change the table height.
#[test]
fn an_empty_row_does_not_change_the_collapsed_border_band() {
    let reference = format!("<!DOCTYPE html>{STYLE}<table><tr>{CELL}</tr><tr>{CELL}</tr></table>");
    let with_empty =
        format!("<!DOCTYPE html>{STYLE}<table><tr>{CELL}</tr><tr></tr><tr>{CELL}</tr></table>");
    let reference = render(&reference);
    let with_empty = render(&with_empty);
    let mut diffs = 0;
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if pixel(&with_empty, x, y) != pixel(&reference, x, y) {
                diffs += 1;
            }
        }
    }
    assert_eq!(diffs, 0, "the empty row changed the border band");
}

/// In the collapsed model a table has no padding (CSS 2.1 §17.6.2). A table
/// with no cells never becomes a table root, so the generic layout path must
/// drop its padding too.
#[test]
fn collapsed_table_padding_is_ignored() {
    let html = "<!DOCTYPE html><style>\
      html, body { margin: 0 }\
      table { border-collapse: collapse; box-sizing: content-box; width: 100px;\
              height: 100px; padding: 100px; background: green }\
    </style><table></table>";
    let pixels = render(html);
    assert_eq!(pixel(&pixels, 0, 0), (0, 128, 0), "the table starts at 0,0");
    assert_eq!(pixel(&pixels, 99, 99), (0, 128, 0), "the table is 100x100");
    assert_eq!(
        pixel(&pixels, 100, 100),
        (255, 255, 255),
        "padding is not laid out"
    );
}

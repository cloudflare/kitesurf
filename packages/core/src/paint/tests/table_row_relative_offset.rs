// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A table row or row group has no box of its own, so its `position: relative` offset must move
//! the cells that stand in for it, in paint as in geometry
//! (`css/css-position/position-relative-table-tr-left.html` and its row group siblings).

const WIDTH: usize = 150;

fn render(html: &str) -> Vec<u8> {
    let png =
        crate::paint::screenshot::ks_render_html_to_png(html, "https://test.example/", 150, 200);
    let decoder = png::Decoder::new(std::io::Cursor::new(&png[..]));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    reader.next_frame(&mut pixels).expect("png frame");
    pixels
}

fn pixel(pixels: &[u8], x: usize, y: usize) -> (u8, u8, u8) {
    let index = (y * WIDTH + x) * 4;
    (pixels[index], pixels[index + 1], pixels[index + 2])
}

const STYLE: &str = r#"<style>
  html, body { margin: 0 }
  table { border-collapse: collapse }
  td { padding: 0 }
  td > div { height: 50px; width: 50px }
  .group { position: relative; width: 150px; height: 200px }
  .indicator { position: absolute; background: red; height: 50px; width: 50px }
</style>"#;

#[test]
fn a_relative_row_paints_its_cells_at_its_offset() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<table><tbody>
<tr style="position:relative;left:100px;background:green"><td><div></div></td></tr>
<tr><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 100, 0),
        (0, 128, 0),
        "row paints at its offset"
    );
    assert_eq!(
        pixel(&pixels, 0, 0),
        (255, 255, 255),
        "no cell is left behind"
    );
    assert_eq!(
        pixel(&pixels, 0, 50),
        (255, 255, 255),
        "later rows do not move"
    );
}

#[test]
fn a_relative_row_group_paints_its_rows_at_its_offset() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<table><tbody style="position:relative;top:100px">
<tr style="background:green"><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 0, 100),
        (0, 128, 0),
        "row group paints at its offset"
    );
    assert_eq!(
        pixel(&pixels, 0, 0),
        (255, 255, 255),
        "no cell is left behind"
    );
}

// The out-of-flow child of a positioned row is contained by the row, so it paints over the
// earlier positioned box the row's offset lands it on.
#[test]
fn an_absolute_descendant_of_a_relative_row_paints_at_the_rows_offset() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<div class="indicator" style="left:100px"></div>
<table><tbody>
<tr style="position:relative;left:50px"><td>
<div style="position:absolute;left:50px;background:green"></div>
</td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 100, 0),
        (0, 128, 0),
        "the box is positioned against the row, not the outer relative div"
    );
    assert_eq!(
        pixel(&pixels, 0, 0),
        (255, 255, 255),
        "no box is left behind"
    );
}

// A positioned row paints in the positioned phase, in tree order: it covers an earlier
// `position: absolute` sibling that its offset lands it on
// (`css/css-position/position-relative-table-tr-left.html`).
#[test]
fn a_relative_row_paints_above_an_earlier_positioned_sibling() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<div class="indicator" style="left:100px"></div>
<table><tbody>
<tr style="position:relative;left:100px;background:green"><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 100, 0),
        (0, 128, 0),
        "the positioned row paints over the earlier indicator"
    );
}

// The same for a row group: its background paints in the positioned phase, in tree order
// (`css/css-position/position-relative-table-{tbody,thead,tfoot}-top.html`).
#[test]
fn a_relative_row_group_paints_above_an_earlier_positioned_sibling() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<div class="indicator" style="left:0;top:100px"></div>
<table><tbody style="position:relative;top:100px;background:green">
<tr><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 0, 100),
        (0, 128, 0),
        "the positioned row group paints over the earlier indicator"
    );
}

// A positioned row paints its background in the positioned phase, after the
// table subtree has painted its cells. Cell backgrounds still paint over it
// (CSS 2.1 §17.5.1: rows are below cells).
#[test]
fn a_positioned_row_background_paints_below_its_cell_background() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<table><tbody>
<tr style="position:relative;background:green">
<td style="background:red"><div></div></td>
<td><div></div></td>
</tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 25, 25),
        (255, 0, 0),
        "the cell background paints over the positioned row's background"
    );
    assert_eq!(
        pixel(&pixels, 75, 25),
        (0, 128, 0),
        "the positioned row background shows through a cell with no background"
    );
}

// Negative control: an unpositioned row paints in the table's background phase,
// so the same cells already layer correctly without the positioned path.
#[test]
fn a_static_row_background_paints_below_its_cell_background() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<table><tbody>
<tr style="background:green">
<td style="background:red"><div></div></td>
<td><div></div></td>
</tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 25, 25),
        (255, 0, 0),
        "the cell background paints over the static row's background"
    );
    assert_eq!(
        pixel(&pixels, 75, 25),
        (0, 128, 0),
        "the static row background shows through a cell with no background"
    );
}

// Negative control: an unpositioned row keeps the table's background-phase paint, so an
// earlier positioned sibling still covers it.
#[test]
fn a_static_row_paints_below_an_earlier_positioned_sibling() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<div class="indicator" style="left:0;top:0"></div>
<table><tbody>
<tr style="background:green"><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(
        pixel(&pixels, 0, 0),
        (255, 0, 0),
        "the static row stays below the earlier indicator"
    );
}

// A row that is not positioned keeps the cells where the grid puts them.
#[test]
fn a_static_row_does_not_move_its_cells() {
    let page = format!(
        r#"<!DOCTYPE html>{STYLE}
<div class="group"><div>
<table><tbody>
<tr style="left:100px;background:green"><td><div></div></td></tr>
</tbody></table>
</div></div>"#
    );
    let pixels = render(&page);
    assert_eq!(pixel(&pixels, 0, 0), (0, 128, 0), "static row stays put");
    assert_eq!(
        pixel(&pixels, 100, 0),
        (255, 255, 255),
        "static row does not move"
    );
}

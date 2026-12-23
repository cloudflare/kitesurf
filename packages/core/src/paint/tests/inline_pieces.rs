// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Borders, backgrounds, shadows and outlines of an inline box that is cut into pieces.

#![cfg(test)]

use crate::DomHandle;
use wave_layout::fragment::LineItem;
use wave_layout::geometry::PhysicalRect;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 200;
const BASE_STYLE: &str = "body{margin:20px;font:10px/40px monospace;background:#fff}\
span{border:2px solid #00f}i{display:inline-block;width:20px;height:10px}";

struct Image {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
}

impl Image {
    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let index = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ]
    }
}

fn render(html: &str) -> Image {
    let png = crate::paint::screenshot::ks_render_html_to_png(
        html,
        "https://test.example/",
        WIDTH,
        HEIGHT,
    );
    let decoder = png::Decoder::new(std::io::Cursor::new(&png[..]));
    let mut reader = decoder.read_info().expect("png info");
    let mut pixels = vec![0u8; reader.output_buffer_size().expect("pixel buffer size")];
    let info = reader.next_frame(&mut pixels).expect("png frame");
    let stride = info.line_size;
    let width = info.width as usize;
    let height = info.height as usize;
    let mut packed = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let start = row * stride;
        packed.extend_from_slice(&pixels[start..start + width * 4]);
    }
    Image {
        pixels: packed,
        width: width as i32,
        height: height as i32,
    }
}

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom
}

fn piece_rects(dom: &DomHandle, container: &str, span: &str) -> Vec<PhysicalRect> {
    let doc = dom.doc_for_test().borrow();
    let container_node = doc
        .query_selector(doc.root(), container)
        .expect("container selector parses")
        .expect("container exists");
    let origin = doc
        .layout
        .bounding_client_rect(container_node)
        .expect("container has a box");
    let node = doc
        .query_selector(doc.root(), span)
        .expect("span selector parses")
        .expect("span exists");
    let tree = doc.layout.fragments();
    let fragment_id = tree
        .inline_fragment_for_node(node)
        .or_else(|| tree.fragments_for_node(node).first().copied())
        .expect("span has a line fragment");
    let fragment = tree.get(fragment_id).expect("fragment exists");
    let mut rects = Vec::new();
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            if let LineItem::InlineBoxDecoration {
                node_id: Some(id),
                rect,
                margin_offset_x,
                ..
            } = item
            {
                if *id == node {
                    rects.push(PhysicalRect {
                        x: origin.x + rect.x + margin_offset_x,
                        y: origin.y + rect.y,
                        width: rect.width,
                        height: rect.height,
                    });
                }
            }
        }
    }
    rects.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    rects
}

fn pieces_page(span_style: &str, div_style: &str) -> String {
    format!(
        "<!DOCTYPE html><style>{BASE_STYLE}</style><div style=\"{div_style}\">\
         <span id=\"s\" style=\"{span_style}\"><i></i><br><i></i><br><i></i></span></div>"
    )
}

fn is_blue(p: [u8; 4]) -> bool {
    p[2] > 180 && p[0] < 80 && p[1] < 80
}

fn is_red(p: [u8; 4]) -> bool {
    p[0] > 180 && p[1] < 80 && p[2] < 80
}

fn is_green(p: [u8; 4]) -> bool {
    p[1] > 180 && p[0] < 80 && p[2] < 80
}

fn is_yellow(p: [u8; 4]) -> bool {
    p[0] > 180 && p[1] > 180 && p[2] < 80
}

fn mid_y(rect: &PhysicalRect) -> i32 {
    (rect.y + rect.height * 0.5).floor() as i32
}

fn mid_x(rect: &PhysicalRect) -> i32 {
    (rect.x + rect.width * 0.5).floor() as i32
}

fn left_edge(rect: &PhysicalRect) -> i32 {
    (rect.x + 1.0).floor() as i32
}

fn right_edge(rect: &PhysicalRect) -> i32 {
    (rect.x + rect.width - 1.0).floor() as i32
}

#[test]
fn slice_borders_draw_only_the_outer_inline_ends() {
    let html = pieces_page("", "");
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 3, "the span has one piece per line");
    for (index, rect) in rects.iter().enumerate() {
        let y = mid_y(rect);
        let left = is_blue(image.at(left_edge(rect), y));
        let right = is_blue(image.at(right_edge(rect), y));
        assert_eq!(
            left,
            index == 0,
            "slice piece {index} left border state is wrong"
        );
        assert_eq!(
            right,
            index == 2,
            "slice piece {index} right border state is wrong"
        );
        assert!(
            is_blue(image.at(mid_x(rect), (rect.y + 1.0).floor() as i32)),
            "piece {index} top border missing"
        );
        assert!(
            is_blue(image.at(mid_x(rect), (rect.y + rect.height - 2.0).floor() as i32)),
            "piece {index} bottom border missing"
        );
    }
    let clone_html = pieces_page("box-decoration-break:clone", "");
    let clone_image = render(&clone_html);
    let clone_dom = laid_out(&clone_html);
    let clone_rects = piece_rects(&clone_dom, "div", "#s");
    assert_eq!(clone_rects.len(), 3, "clone has one piece per line");
    for (index, rect) in clone_rects.iter().enumerate() {
        let y = mid_y(rect);
        assert!(
            is_blue(clone_image.at(left_edge(rect), y)),
            "clone piece {index} left border missing"
        );
        assert!(
            is_blue(clone_image.at(right_edge(rect), y)),
            "clone piece {index} right border missing"
        );
    }
}

#[test]
fn slice_outer_shadow_is_clipped_at_cut_edges() {
    let html = pieces_page("box-shadow:0 0 0 4px red", "");
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 3, "the span has three pieces");
    let (first, middle, last) = (&rects[0], &rects[1], &rects[2]);
    assert!(
        is_red(image.at((first.x - 2.0) as i32, mid_y(first))),
        "first piece has no shadow to its left"
    );
    assert!(
        !is_red(image.at((middle.x - 2.0) as i32, mid_y(middle))),
        "middle piece has a shadow left of its cut start"
    );
    assert!(
        !is_red(image.at((middle.x + middle.width + 2.0) as i32, mid_y(middle))),
        "middle piece has a shadow right of its cut end"
    );
    assert!(
        is_red(image.at((last.x + last.width + 2.0) as i32, mid_y(last))),
        "last piece has no shadow to its right"
    );
    for (index, rect) in rects.iter().enumerate() {
        let x = mid_x(rect);
        assert!(
            is_red(image.at(x, (rect.y - 2.0) as i32)),
            "piece {index} has no shadow above it"
        );
        assert!(
            is_red(image.at(x, (rect.y + rect.height + 2.0) as i32)),
            "piece {index} has no shadow below it"
        );
    }
}

#[test]
fn slice_outline_surrounds_every_piece() {
    let html = pieces_page("outline:2px solid red", "");
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 3, "the span has three pieces");
    for (index, rect) in rects.iter().enumerate() {
        let y = mid_y(rect);
        assert!(
            is_red(image.at((rect.x - 1.0) as i32, y)),
            "piece {index} has no outline on its left"
        );
        assert!(
            is_red(image.at((rect.x + rect.width + 1.0) as i32, y)),
            "piece {index} has no outline on its right"
        );
    }
}

#[test]
fn slice_background_image_is_positioned_across_pieces() {
    let html = pieces_page(
        "background:linear-gradient(to right,red 0 50%,#0f0 50% 100%)",
        "",
    );
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 3, "the span has three pieces");
    let (first, last) = (&rects[0], &rects[2]);
    let first_pixel = image.at((first.x + 3.0) as i32, mid_y(first));
    assert!(
        is_red(first_pixel),
        "first piece should start red, got {first_pixel:?}"
    );
    let last_pixel = image.at((last.x + last.width - 3.0) as i32, mid_y(last));
    assert!(
        is_green(last_pixel),
        "last piece should end green, got {last_pixel:?}"
    );
    for y in (last.y + 3.0) as i32..(last.y + last.height - 3.0) as i32 {
        for x in (last.x + 3.0) as i32..(last.x + last.width - 3.0) as i32 {
            let pixel = image.at(x, y);
            assert!(
                !is_red(pixel),
                "last piece should have no red at ({x}, {y}), got {pixel:?}"
            );
        }
    }
}

#[test]
fn rtl_slice_puts_the_right_border_on_the_first_piece() {
    let html = pieces_page("", "direction:rtl");
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 3, "the span has three pieces");
    let first = &rects[0];
    let last = &rects[2];
    assert!(
        is_blue(image.at(right_edge(first), mid_y(first))),
        "first rtl piece has no right border"
    );
    assert!(
        !is_blue(image.at(left_edge(first), mid_y(first))),
        "first rtl piece has a left border at its cut end"
    );
    assert!(
        is_blue(image.at(left_edge(last), mid_y(last))),
        "last rtl piece has no left border"
    );
    assert!(
        !is_blue(image.at(right_edge(last), mid_y(last))),
        "last rtl piece has a right border at its cut start"
    );
}

#[test]
fn single_line_span_keeps_both_borders_and_full_shadow() {
    let html = format!(
        "<!DOCTYPE html><style>{BASE_STYLE}</style>\
         <div><span id=\"s\" style=\"box-shadow:0 0 0 4px red\"><i></i></span></div>"
    );
    let image = render(&html);
    let dom = laid_out(&html);
    let rects = piece_rects(&dom, "div", "#s");
    assert_eq!(rects.len(), 1, "a single-line span has one piece");
    let rect = &rects[0];
    let y = mid_y(rect);
    assert!(
        is_blue(image.at(left_edge(rect), y)),
        "single-line span lost its left border"
    );
    assert!(
        is_blue(image.at(right_edge(rect), y)),
        "single-line span lost its right border"
    );
    assert!(
        is_red(image.at((rect.x - 2.0) as i32, y)),
        "single-line span lost the shadow left of it"
    );
    assert!(
        is_red(image.at((rect.x + rect.width + 2.0) as i32, y)),
        "single-line span lost the shadow right of it"
    );
    let x = mid_x(rect);
    assert!(
        is_red(image.at(x, (rect.y - 2.0) as i32)),
        "single-line span lost the shadow above it"
    );
    assert!(
        is_red(image.at(x, (rect.y + rect.height + 2.0) as i32)),
        "single-line span lost the shadow below it"
    );
}

#[test]
fn ellipsis_truncated_span_has_no_right_border_and_reaches_the_clip_edge() {
    let html = "<!DOCTYPE html><style>body{margin:20px;font:10px/40px monospace;background:#fff}\
                span{border:2px solid #00f}i{display:inline-block;width:20px;height:10px}\
                </style><div id=\"d\" style=\"width:50px;overflow:hidden;white-space:nowrap;\
                text-overflow:ellipsis\"><span id=\"s\" style=\"border:4px solid #00f;\
                background:#ff0\">abcdefghijklmnop</span></div>";
    let image = render(html);
    let dom = laid_out(html);
    let doc = dom.doc_for_test().borrow();
    let div_node = doc
        .query_selector(doc.root(), "#d")
        .expect("selector parses")
        .expect("div exists");
    let div = doc
        .layout
        .bounding_client_rect(div_node)
        .expect("div has a box");
    drop(doc);
    let rects = piece_rects(&dom, "#d", "#s");
    assert_eq!(rects.len(), 1, "the truncated span has one piece");
    let span = &rects[0];
    let left = (div.x + 5.0).floor() as i32;
    let right = (div.x + div.width).floor() as i32;
    let top = (span.y + 5.0).floor() as i32;
    let bottom = (span.y + span.height - 5.0).ceil() as i32;
    for y in top..bottom {
        for x in left..right {
            let pixel = image.at(x, y);
            assert!(
                !is_blue(pixel),
                "truncated span painted a right border at ({x}, {y}): {pixel:?}"
            );
        }
    }
    let edge_x = right - 1;
    let yellow = (top..bottom).any(|y| is_yellow(image.at(edge_x, y)));
    assert!(
        yellow,
        "the span background does not reach the div's right edge"
    );
}

/// A block child cuts the inline box like a line break does.
#[test]
fn a_block_child_cuts_the_box() {
    let html = format!(
        "<!DOCTYPE html><style>{BASE_STYLE}</style><div><span style=\"box-shadow:0 0 0 4px red\">\
         <i id=a></i><p style=\"margin:0;width:20px;height:10px\"></p><i id=b></i></span></div>"
    );
    let image = render(&html);
    let dom = laid_out(&html);
    let rect = |selector: &str| {
        let id = dom.query_selector(selector).expect("selector") as u32;
        let (x, y, width, height) = dom.test_get_inline_aware_rect(id);
        (x as i32, (y + height * 0.5) as i32, (x + width) as i32)
    };
    let (left, y, right) = rect("#a");
    assert!(is_blue(image.at(left - 1, y)) && is_red(image.at(left - 4, y)));
    assert!(!is_blue(image.at(right + 1, y)) && !is_red(image.at(right + 4, y)));
    let (left, y, right) = rect("#b");
    assert!(!is_blue(image.at(left - 1, y)) && !is_red(image.at(left - 4, y)));
    assert!(is_blue(image.at(right + 1, y)) && is_red(image.at(right + 4, y)));
}

/// The lengths of vertical pieces add up along the vertical axis.
#[test]
fn a_vertical_background_image_runs_through_the_pieces() {
    let html = pieces_page(
        "background:linear-gradient(to bottom,red 0 50%,#0f0 50% 100%)",
        "writing-mode:vertical-lr",
    );
    let image = render(&html);
    let dom = laid_out(&html);
    let mut rects = piece_rects(&dom, "div", "#s");
    rects.sort_by(|a, b| a.x.total_cmp(&b.x));
    let [first, middle, last] = rects[..] else {
        panic!("the span has three pieces: {rects:?}");
    };
    let at = |rect: PhysicalRect, y: f32| image.at(mid_x(&rect), (rect.y + y) as i32);
    assert!(is_red(at(first, 4.0)) && is_red(at(first, first.height - 2.0)));
    assert!(is_red(at(middle, 1.0)) && is_green(at(middle, middle.height - 2.0)));
    assert!(is_green(at(last, 1.0)) && is_green(at(last, last.height - 4.0)));
}

#[test]
fn a_rounded_border_with_a_missing_side_has_no_gaps() {
    let html = "<!DOCTYPE html><style>body{margin:0;background:#fff}</style>\
         <div style='width:40px;height:40px;border:4px solid #00f;border-right:0;\
         border-radius:12px 0 0 12px'></div>";
    let image = render(html);
    // The ring runs through the diagonal of the corner, 4px deep.
    assert!(is_blue(image.at(5, 5)));
    assert!(is_blue(image.at(4, 7)) && is_blue(image.at(7, 4)));
}

#[test]
fn an_outline_around_square_corners_is_square() {
    let html = "<!DOCTYPE html><style>body{margin:0;background:#fff}</style>\
         <div style='position:absolute;left:20px;top:20px;width:20px;height:20px;\
         outline:6px solid red'></div>";
    assert!(is_red(render(html).at(14, 14)));
}

#[test]
fn an_ellipsis_hides_the_boxes_behind_it_but_never_the_first() {
    let image = render(
        "<!DOCTYPE html><style>body{margin:0;font:10px/20px monospace;background:#fff}\
         div{width:50px;height:20px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
         i{display:inline-block;width:20px;height:20px;background:#00f;vertical-align:top}\
         i+i{background:#f00}</style>\
         <div><i></i><i style=\"width:60px\"><b>x</b></i></div>\
         <div><i style=\"width:60px\"></i><i></i></div>",
    );
    assert!(is_blue(image.at(10, 10)), "the box that fits shows");
    assert!(!is_red(image.at(45, 3)), "the box that does not fit shows");
    assert!(is_blue(image.at(45, 30)), "the first box is always there");
}

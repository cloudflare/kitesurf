// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A fieldset with a rendered legend paints its box below the legend and skips the border
//! under the legend.

use crate::DomHandle;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;

fn page(fieldset_extra: &str, legend_extra: &str, legend: &str, content: &str) -> String {
    format!(
        concat!(
            "<!DOCTYPE html><style>",
            "html,body{{margin:0}}",
            "fieldset{{margin:0;padding:10px;border:4px solid #00f;background:#ff0;width:150px;",
            "{fieldset_extra}}}",
            "legend{{padding:0;width:50px;height:20px;{legend_extra}}}",
            "</style><fieldset>{legend}{content}</fieldset>"
        ),
        fieldset_extra = fieldset_extra,
        legend_extra = legend_extra,
        legend = legend,
        content = content,
    )
}

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom
}

fn pixels(dom: &DomHandle) -> Vec<u8> {
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let image = raster.rasterize(&scene, "rgba", 80, false);
    let start = image.len() - (WIDTH * HEIGHT * 4) as usize;
    image[start..].to_vec()
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let index = ((y * WIDTH + x) * 4) as usize;
    [
        pixels[index],
        pixels[index + 1],
        pixels[index + 2],
        pixels[index + 3],
    ]
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "{selector} must match");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const YELLOW: [u8; 4] = [255, 255, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

#[test]
fn fieldset_box_moves_below_the_legend_and_the_border_skips_it() {
    let dom = laid_out(&page(
        "",
        "",
        "<legend id=l></legend>",
        "<div style=\"height:20px\"></div>",
    ));
    let legend = rect(&dom, "#l");
    assert!(
        (legend[0] - 14.0).abs() < 0.1
            && legend[1].abs() < 0.1
            && (legend[2] - 50.0).abs() < 0.1
            && (legend[3] - 20.0).abs() < 0.1,
        "legend box {legend:?}, want 14,0 50x20"
    );
    let painted = pixels(&dom);
    assert_eq!(pixel(&painted, 5, 2), WHITE, "above the moved fieldset box");
    assert_eq!(pixel(&painted, 5, 9), BLUE, "left border below the legend");
    assert_eq!(
        pixel(&painted, 30, 9),
        YELLOW,
        "background in the legend gap"
    );
    assert_eq!(
        pixel(&painted, 100, 9),
        BLUE,
        "top border outside the legend"
    );
    assert_eq!(
        pixel(&painted, 100, 5),
        WHITE,
        "above the moved fieldset box"
    );
    assert_eq!(pixel(&painted, 100, 14), YELLOW, "padding background");
}

#[test]
fn thick_top_border_gap_covers_the_whole_border_height() {
    let dom = laid_out(&page(
        "border-top-width:30px",
        "",
        "<legend id=l></legend>",
        "<div style=\"height:20px\"></div>",
    ));
    let painted = pixels(&dom);
    assert_eq!(pixel(&painted, 5, 2), BLUE, "top border left of the legend");
    assert_eq!(pixel(&painted, 30, 2), YELLOW, "gap at the top border");
    assert_eq!(
        pixel(&painted, 30, 28),
        YELLOW,
        "gap at the bottom of the border"
    );
    assert_eq!(
        pixel(&painted, 100, 2),
        BLUE,
        "top border right of the legend"
    );
}

#[test]
fn legend_background_paints_in_the_gap() {
    let dom = laid_out(&page(
        "",
        "background:#0f0",
        "<legend id=l></legend>",
        "<div style=\"height:20px\"></div>",
    ));
    let painted = pixels(&dom);
    assert_eq!(pixel(&painted, 30, 2), GREEN, "legend background");
}

#[test]
fn fieldset_without_a_legend_paints_at_the_full_border_box() {
    let dom = laid_out(&page("", "", "", "<div style=\"height:20px\"></div>"));
    let painted = pixels(&dom);
    assert_eq!(
        pixel(&painted, 100, 2),
        BLUE,
        "unchanged fieldset top border"
    );
}

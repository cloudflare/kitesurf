// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `list-style-image` replaces the bullet once it has loaded. Until then, and for good if it
//! fails, the item must look exactly as if only `list-style-type` were set.

use crate::DomHandle;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 60;
const EDGE: u32 = 40;
const GAP: u32 = 7;
const RED_8X8: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4",
    "z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC"
);
const REMOTE: &str = "url(/marker.png)";

fn page(list_style: &str, rule: &str) -> String {
    format!(
        "<!doctype html><style>body,ul{{margin:0}}ul{{padding:0 {EDGE}px;color:#00f;\
         font:16px/24px serif;list-style:{list_style}}}{rule}</style><ul><li>item</ul>"
    )
}

fn dom(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom
}

fn pixels(dom: &DomHandle) -> Vec<u8> {
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    // Glyphs without their font are skipped silently, which would leave out the bullets and
    // the text that these tests compare.
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

fn fresh(list_style: &str, rule: &str) -> Vec<u8> {
    pixels(&dom(&page(list_style, rule)))
}

/// The columns and rows that the red marker image covers, each from its first to past its last
/// pixel. The item's text is blue, so nothing else in these pages is red.
fn image_bounds(pixels: &[u8]) -> Option<([u32; 2], [u32; 2])> {
    let mut bounds: Option<([u32; 2], [u32; 2])> = None;
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        if pixel[0] <= 240 || pixel[1] >= 16 || pixel[2] >= 16 {
            continue;
        }
        let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
        let (columns, rows) = bounds.get_or_insert(([x, x + 1], [y, y + 1]));
        *columns = [columns[0].min(x), columns[1].max(x + 1)];
        *rows = [rows[0].min(y), rows[1].max(y + 1)];
    }
    bounds
}

fn red_png() -> Vec<u8> {
    let url = format!("data:image/png;base64,{RED_8X8}");
    crate::resources::net::decode_data_url(&url).expect("the PNG decodes")
}

fn png_url() -> String {
    format!("url(data:image/png;base64,{RED_8X8})")
}

fn svg_url(size: &str) -> String {
    format!(
        "url(\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' {size}>\
         <rect width='100%' height='100%' fill='red'/></svg>\")"
    )
}

#[test]
fn an_outside_image_ends_before_the_gap_on_either_side() {
    let (columns, rows) = image_bounds(&fresh(&png_url(), "")).expect("image");
    assert_eq!(columns, [EDGE - GAP - 8, EDGE - GAP]);
    assert_eq!(rows[1] - rows[0], 8);
    let rtl = fresh(&png_url(), "ul{direction:rtl}");
    let edge = WIDTH - EDGE + GAP;
    assert_eq!(image_bounds(&rtl), Some(([edge, edge + 8], rows)));
}

#[test]
fn an_inside_image_starts_the_line_and_moves_the_text() {
    let image = fresh(&format!("inside {}", png_url()), "");
    let (columns, rows) = image_bounds(&image).expect("image");
    assert_eq!(columns, [EDGE, EDGE + 8]);
    let (_, outside) = image_bounds(&fresh(&png_url(), "")).expect("image");
    let is_level = rows[1].abs_diff(outside[1]) <= 1;
    assert!(is_level, "both stand on the baseline: {rows:?} {outside:?}");
    let rtl = fresh(&format!("inside {}", png_url()), "ul{direction:rtl}");
    let (columns, _) = image_bounds(&rtl).expect("image");
    assert_eq!(columns, [WIDTH - EDGE - 8, WIDTH - EDGE]);

    let first_text_column = |pixels: &[u8]| {
        let blue = |index: &usize| pixels[index * 4 + 2] > pixels[index * 4].saturating_add(60);
        let columns = (0..(WIDTH * HEIGHT) as usize).filter(blue);
        columns.map(|index| index as u32 % WIDTH).min()
    };
    let bare = first_text_column(&fresh("none", "")).expect("text");
    assert_eq!(first_text_column(&image), Some(bare + 8 + GAP));
}

#[test]
fn every_kind_of_image_is_drawn_after_one_layout() {
    let live = dom(&page(&png_url(), ""));
    assert!(image_bounds(&pixels(&live)).is_some());
    assert_eq!(live.resolve_counts()[0], 1, "a data: URL is there at once");

    let (columns, rows) =
        image_bounds(&fresh(&svg_url("width='12' height='6'"), "")).expect("sized SVG");
    assert_eq!(columns, [EDGE - GAP - 12, EDGE - GAP]);
    assert_eq!(rows[1] - rows[0], 6);

    let unsized_svg = image_bounds(&fresh(&svg_url(""), "")).expect("SVG without a size");
    assert_eq!(unsized_svg.0[1], EDGE - GAP);
    let gradient = image_bounds(&fresh("linear-gradient(red,red)", ""));
    assert_eq!(gradient, Some(unsized_svg), "both get the default size");
}

#[test]
fn a_loading_or_failed_image_leaves_the_list_style_type() {
    for list_style in ["disc", "square inside", "none"] {
        let bullet = fresh(list_style, "");
        let live = dom(&page(&format!("{list_style} {REMOTE}"), ""));
        assert_eq!(live.pending_images_count(), 1);
        assert!(pixels(&live) == bullet, "{list_style} while it loads");
        assert!(live.deliver_resource_error(1));
        live.layout_dirty.set(true);
        assert!(pixels(&live) == bullet, "{list_style} after it failed");
    }
}

#[test]
fn an_arriving_image_replaces_the_marker_beside_a_restyle() {
    for list_style in ["disc", "square inside", "none"] {
        let live = dom(&page(&format!("{list_style} {REMOTE}"), ""));
        let list = live.query_selector("ul").expect("list") as u32;
        live.set_attribute(list, "style", "background:#eef");
        assert!(live.deliver_resource(1, red_png()));
        let loaded = fresh(
            &format!("{list_style} {}", png_url()),
            "ul{background:#eef}",
        );
        assert!(image_bounds(&loaded).is_some(), "{list_style}");
        assert!(pixels(&live) == loaded, "{list_style}");
    }
}

#[test]
fn a_marker_shares_the_image_of_an_img() {
    let img = "<img src='/marker.png' style='display:none'>";
    let live = dom(&format!("{}{img}", page(REMOTE, "")));
    assert_eq!(live.net_provider.pending_request_count(), 1);
    assert!(live.deliver_resource(1, red_png()));
    assert!(image_bounds(&pixels(&live)).is_some());
    assert_eq!(live.net_provider.pending_request_count(), 0);
}

#[test]
fn marker_rules_apply_to_the_image() {
    let content = "li::marker{content:'x '}";
    assert!(fresh(&png_url(), content) == fresh("disc", content));
    let none = "li::marker{content:none}";
    assert!(fresh(&png_url(), none) == fresh("none", ""));
    let hidden = fresh(&png_url(), "li{visibility:hidden}");
    assert_eq!(image_bounds(&hidden), None);
    let gradient = "linear-gradient(currentColor,currentColor)";
    let colored = fresh(gradient, "li::marker{color:red}");
    assert!(image_bounds(&colored).is_some());
}

// Chrome ignores `list-style-image` on `::marker` and paints the item's image; a gradient's
// `currentColor` still takes the marker's colour.
#[test]
fn the_item_names_the_marker_image_and_the_marker_its_color() {
    let on_marker = format!("li::marker{{list-style-image:{}}}", png_url());
    assert_eq!(image_bounds(&fresh("disc", &on_marker)), None);
    let both = format!("li{{list-style-image:{}}}{on_marker}", png_url());
    assert!(image_bounds(&fresh("disc", &both)).is_some());
    let gradient = "linear-gradient(currentColor,currentColor)";
    assert!(image_bounds(&fresh(gradient, "li::marker{color:red}")).is_some());
    assert_eq!(image_bounds(&fresh(gradient, "")), None);
}

#[test]
fn changing_the_property_swaps_the_marker() {
    let live = dom(&page("disc", ""));
    let list = live.query_selector("ul").expect("list") as u32;
    let style = format!("list-style-image:{}", png_url());
    live.set_attribute(list, "style", &style);
    assert!(pixels(&live) == fresh(&png_url(), ""));
    live.set_attribute(list, "style", "");
    assert!(pixels(&live) == fresh("disc", ""));
}

fn marker_svg(style: &str) -> String {
    format!(
        "<!doctype html><style>body,ul{{margin:0}}ul{{padding:0 {EDGE}px;color:#000;\
         font:16px/24px serif;list-style-image:url(\"data:image/svg+xml,\
         <svg xmlns='http://www.w3.org/2000/svg' width='10' height='10' style='{style}'></svg>\")}}\
         </style><ul><li>item</ul>"
    )
}

fn color_bounds(
    pixels: &[u8],
    matches: impl Fn([u8; 4]) -> bool,
) -> Option<([u32; 2], [u32; 2], usize)> {
    let mut bounds: Option<([u32; 2], [u32; 2], usize)> = None;
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        let rgba = [pixel[0], pixel[1], pixel[2], pixel[3]];
        if !matches(rgba) {
            continue;
        }
        let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
        let entry = bounds.get_or_insert(([x, x + 1], [y, y + 1], 0));
        entry.0 = [entry.0[0].min(x), entry.0[1].max(x + 1)];
        entry.1 = [entry.1[0].min(y), entry.1[1].max(y + 1)];
        entry.2 += 1;
    }
    bounds
}

// An SVG marker whose root sets only the `background` shorthand still paints its fill.
#[test]
fn svg_marker_root_background_shorthand_paints() {
    let blue = |pixel: [u8; 4]| pixel[2] > 200 && pixel[0] < 64 && pixel[1] < 64;
    let marker = pixels(&dom(&marker_svg("background: blue")));
    let bounds = color_bounds(&marker, blue).expect("the background shorthand paints blue");
    assert_eq!(bounds.0, [23, 33], "blue columns x=23..32");
    assert_eq!(bounds.1, [8, 18], "blue rows y=8..17");
    assert_eq!(bounds.2, 100, "a 10x10 blue box");

    let green = |pixel: [u8; 4]| pixel[1] > 100 && pixel[0] < 64 && pixel[2] < 64;
    let longhand = pixels(&dom(&marker_svg("background-color: green")));
    let bounds = color_bounds(&longhand, green).expect("the longhand paints green");
    assert_eq!(bounds.0, [23, 33], "green columns x=23..32");
    assert_eq!(bounds.1, [8, 18], "green rows y=8..17");
    assert_eq!(bounds.2, 100, "a 10x10 green box");
}

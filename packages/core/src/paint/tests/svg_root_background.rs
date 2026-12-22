// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The root of an SVG image has no CSS box in the page. Its background belongs to the canvas of
//! the image, so every use of the image paints it over the whole image area, behind the content.

use wave_paint::PaintResourceProvider;

use crate::paint::wave_sink::WaveResourceProvider;
use crate::DomHandle;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 40;
const IMAGE_PIXELS: usize = 40 * 20;
const WHITE: [u8; 3] = [255, 255, 255];
const BLUE: [u8; 3] = [0, 0, 255];
const RED: [u8; 3] = [255, 0, 0];
const RED_SQUARE: &str = "<rect width='10' height='10' fill='red'/>";

fn svg(attributes: &str, content: &str) -> String {
    format!("<svg xmlns='http://www.w3.org/2000/svg' {attributes}>{content}</svg>")
}

fn data_url(svg: &str) -> String {
    let encoded = svg
        .replace('%', "%25")
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace('"', "%22")
        .replace('#', "%23")
        .replace(' ', "%20");
    format!("data:image/svg+xml,{encoded}")
}

fn img(svg: &str) -> String {
    let url = data_url(svg);
    format!("<img src=\"{url}\" style='display:block;width:40px;height:20px'>")
}

/// A 40x20 box with `style`, in which `IMAGE` stands for the image. The rule is in a `<style>`
/// element, so the URL needs no escaping for an attribute.
fn styled(svg: &str, style: &str) -> String {
    let image = format!("url(\"{}\")", data_url(svg));
    let style = style.replace("IMAGE", &image);
    format!("<style>div{{width:40px;height:20px;{style}}}</style><div></div>")
}

fn dom(body: &str) -> DomHandle {
    let html = format!("<!doctype html><style>body{{margin:0}}</style>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom.resolve_layout();
    dom
}

fn pixels(body: &str) -> Vec<[u8; 3]> {
    let scene = dom(body).render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..]
        .chunks_exact(4)
        .map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect()
}

fn at(pixels: &[[u8; 3]], x: u32, y: u32) -> [u8; 3] {
    pixels[(y * WIDTH + x) as usize]
}

fn count(pixels: &[[u8; 3]], color: [u8; 3]) -> usize {
    pixels.iter().filter(|pixel| **pixel == color).count()
}

/// Whether `color` is `full` painted once over white with an alpha of one half. Painted twice,
/// the channels that `full` lacks would be near 64.
fn is_half(color: [u8; 3], full: [u8; 3]) -> bool {
    let expected = full.map(|channel| if channel == 255 { 255 } else { 127 });
    let mut channels = color.iter().zip(expected);
    channels.all(|(channel, expected)| channel.abs_diff(expected) <= 2)
}

#[track_caller]
fn assert_fills_image(body: &str) {
    let pixels = pixels(body);
    assert_eq!(count(&pixels, BLUE), IMAGE_PIXELS, "{body}");
    assert_eq!(at(&pixels, 40, 10), WHITE, "outside of the image: {body}");
    assert_eq!(at(&pixels, 20, 20), WHITE, "outside of the image: {body}");
}

#[test]
fn the_background_fills_an_image_without_a_size() {
    assert_fills_image(&img(&svg("style='background: blue'", "")));
}

#[test]
fn the_background_covers_the_bars_beside_the_viewbox() {
    for size in ["width='40' height='20'", ""] {
        let attributes = format!("{size} viewBox='0 0 10 10' style='background:blue'");
        let pixels = pixels(&img(&svg(&attributes, RED_SQUARE)));
        assert_eq!(at(&pixels, 4, 10), BLUE, "left bar, {size:?}");
        assert_eq!(at(&pixels, 20, 10), RED, "content, {size:?}");
        assert_eq!(at(&pixels, 35, 10), BLUE, "right bar, {size:?}");
    }
}

#[test]
fn the_background_ignores_how_the_viewbox_fits() {
    for fit in ["none", "xMinYMin meet", "xMaxYMax slice"] {
        let attributes =
            format!("viewBox='0 0 10 10' preserveAspectRatio='{fit}' style='background:blue'");
        assert_fills_image(&img(&svg(&attributes, "")));
    }
}

#[test]
fn the_longhand_covers_the_same_area_as_the_shorthand() {
    let attributes = "width='40' height='20' viewBox='0 0 10 10' style='background-color:blue'";
    assert_fills_image(&img(&svg(attributes, "")));
}

#[test]
fn css_backgrounds_draw_it_once_or_as_tiles() {
    let svg = svg("style='background:blue'", "");
    for size in ["40px 20px", "10px 10px", "8px 20px"] {
        let style = format!("background:IMAGE;background-size:{size}");
        assert_fills_image(&styled(&svg, &style));
    }
}

#[test]
fn a_mask_takes_its_alpha() {
    let svg = svg("style='background:rgba(0,0,0,.5)'", "");
    let pixels = pixels(&styled(&svg, "background:red;mask-image:IMAGE"));
    let color = at(&pixels, 20, 10);
    assert!(is_half(color, RED), "{color:?}");
}

#[test]
fn a_list_marker_equals_a_gradient_of_one_color() {
    let list = |image: &str| {
        let style = format!("ul{{margin:0;padding:0 40px}}li{{list-style-image:{image}}}");
        pixels(&format!("<style>{style}</style><ul><li>item</ul>"))
    };
    let url = data_url(&svg("style='background: blue'", ""));
    let marker = list(&format!("url(\"{url}\")"));
    assert!(count(&marker, BLUE) > 0, "the marker drew nothing");
    assert!(marker == list("linear-gradient(blue,blue)"));
}

#[test]
fn an_svg_image_element_draws_it() {
    let attributes = "width='40' height='20' viewBox='0 0 10 10' style='background:blue'";
    let url = data_url(&svg(attributes, RED_SQUARE));
    let image = format!("<image width='40' height='20' href=\"{url}\"/>");
    let inline = format!("<svg width='40' height='20' style='display:block'>{image}</svg>");
    for body in [inline, img(&svg("width='40' height='20'", &image))] {
        let pixels = pixels(&body);
        assert_eq!(at(&pixels, 4, 10), BLUE, "left bar: {body}");
        assert_eq!(at(&pixels, 20, 10), RED, "content: {body}");
        assert_eq!(at(&pixels, 35, 10), BLUE, "right bar: {body}");
    }
}

#[test]
fn an_svg_image_element_without_a_size_of_its_own_is_filled() {
    let url = data_url(&svg("style='background:blue'", RED_SQUARE));
    let image = format!("<image width='40' height='20' href=\"{url}\"/>");
    let pixels = pixels(&img(&svg("width='40' height='20'", &image)));
    for (x, y) in [(5, 5), (35, 5), (5, 15), (35, 15)] {
        assert_eq!(at(&pixels, x, y), BLUE, "at {x},{y}");
    }
}

#[test]
fn an_inline_svg_paints_its_background_once() {
    for property in ["background", "background-color"] {
        let style = format!("display:block;{property}:rgba(0,0,255,.5)");
        let pixels = pixels(&format!(
            "<svg width='40' height='20' viewBox='0 0 10 10' style='{style}'></svg>"
        ));
        for x in [4, 20, 35] {
            let color = at(&pixels, x, 10);
            assert!(is_half(color, BLUE), "{property} at {x}: {color:?}");
        }
    }
}

#[test]
fn a_translucent_background_is_painted_once() {
    let half = "rgba(0,0,255,.5)";
    let important = format!("<style>*{{background-color:{half}!important}}</style>");
    for svg in [
        svg(&format!("style='background:{half}'"), ""),
        svg(&format!("style='background-color:{half}'"), ""),
        svg("", &important),
    ] {
        let color = at(&pixels(&img(&svg)), 20, 10);
        assert!(is_half(color, BLUE), "{svg}: {color:?}");
    }
}

#[test]
fn the_effects_of_the_root_leave_the_background_alone() {
    for effect in ["opacity:.5", "display:none", "visibility:hidden"] {
        let attributes = format!("style='background:blue;{effect}'");
        assert_fills_image(&img(&svg(&attributes, "")));
    }
}

#[test]
fn style_rules_and_the_style_attribute_cascade() {
    let cases = [
        ("", "svg{background:blue}"),
        ("", "*{background:blue}"),
        ("", "#a{background:blue}"),
        ("", ".b{background:blue}"),
        ("", ":root{background:blue}"),
        ("", "svg{background:red}svg{background:blue}"),
        ("", "#a{background:blue}.b{background:red}"),
        ("", "svg{background:blue!important}#a{background:red}"),
        ("", "*{background-color:blue!important}"),
        ("", "circle{background:red}svg{background:blue}"),
        ("", "svg{--c:blue;background:var(--c)}"),
        ("background:blue", "#a{background:red}"),
        ("background:red", "svg{background:blue!important}"),
        ("color:blue;background:currentColor", ""),
        ("background:currentColor", "svg{color:blue}"),
        ("background:color(srgb 0 0 1)", ""),
    ];
    for (style, rules) in cases {
        let attributes = format!("id='a' class='b' style='{style}'");
        let content = format!("<style>{rules}</style>");
        assert_fills_image(&img(&svg(&attributes, &content)));
    }
}

#[test]
fn only_style_elements_that_apply_take_part() {
    let content = "<style>svg{background:blue}</style>\
                   <style media='print'>svg{background:red}</style>\
                   <style type='text/plain'>svg{background:red}</style>";
    assert_fills_image(&img(&svg("", content)));
}

#[test]
fn nothing_else_paints_a_background() {
    let inner = "<svg width='100%' height='100%' style='background:blue'/>";
    let cases = [
        svg("", inner),
        svg("background='blue'", ""),
        svg("background-color='blue'", ""),
        svg("style='background:none'", ""),
        svg("id='background'", "<style>circle{background:blue}</style>"),
    ];
    for svg in cases {
        let pixels = pixels(&img(&svg));
        assert_eq!(count(&pixels, WHITE), pixels.len(), "{svg}");
    }
}

/// The work that one tile of `svg` is charged against the budget for repeated backgrounds, which
/// is what keeps a page from repeating a costly image without limit.
fn tile_work(svg: &str) -> u64 {
    let dom = dom(&styled(svg, "background:IMAGE"));
    let doc = dom.doc_for_test().borrow();
    let url = doc.image_cache.keys().next().expect("the image loaded");
    let provider = WaveResourceProvider { doc: &doc };
    let work = provider.background_image_work(doc.dom.root(), url);
    work.expect("SVG tiles are metered")
}

#[test]
fn the_background_of_a_tile_is_charged_as_one_fill() {
    let plain = tile_work(&svg("", RED_SQUARE));
    let filled = tile_work(&svg("style='background:blue'", RED_SQUARE));
    assert_eq!(filled, plain + 1);
}

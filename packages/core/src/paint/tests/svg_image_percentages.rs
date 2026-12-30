// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The viewport of an SVG image without a viewBox is the image as it is drawn. Percentages in it
//! follow the size of the background, mask or element, and not a size chosen at parse time.

use crate::DomHandle;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
/// Neither is 100 by 100 or 300 by 150, the sizes that parsers of SVG and CSS fall back to. The
/// first is larger than one of them, so a fixed size would leave a part of it empty.
const AREAS: [[u32; 2]; 2] = [[120, 110], [40, 30]];
const WHOLE_AND_QUARTER: &str = "<rect width='100%' height='100%' fill='red'/>\
                                 <rect width='50%' height='50%' fill='blue'/>";

fn data_url(attributes: &str, content: &str) -> String {
    let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' {attributes}>{content}</svg>");
    let encoded = svg
        .replace('%', "%25")
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace(' ', "%20");
    format!("data:image/svg+xml,{encoded}")
}

fn dom(body: &str) -> DomHandle {
    let html = format!("<!doctype html><style>body{{margin:0}}</style>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom
}

fn pixels(dom: &DomHandle) -> Vec<u8> {
    dom.resolve_layout();
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

/// The width and height of the area that `color` covers. Every image here starts at the top left
/// corner of the page, so its right and bottom edges are its size.
fn extent(pixels: &[u8], color: [u8; 3]) -> [u32; 2] {
    let mut extent = [0, 0];
    for (index, pixel) in pixels.chunks_exact(4).enumerate() {
        if pixel[..3] == color {
            let (x, y) = (index as u32 % WIDTH, index as u32 / WIDTH);
            extent = [extent[0].max(x + 1), extent[1].max(y + 1)];
        }
    }
    extent
}

#[track_caller]
fn assert_whole_and_quarter(dom: &DomHandle, size: [u32; 2], what: &str) {
    let pixels = pixels(dom);
    let half = size.map(|side| side / 2);
    assert_eq!(extent(&pixels, RED), size, "100% of {what}");
    assert_eq!(extent(&pixels, BLUE), half, "50% of {what}");
}

fn background(url: &str, [width, height]: [u32; 2]) -> String {
    format!(
        "<style>div{{width:{width}px;height:{height}px;background:url(\"{url}\") no-repeat}}\
         </style><div></div>"
    )
}

#[test]
fn a_background_is_as_large_as_its_percentages_say() {
    for area in AREAS {
        let [width, height] = area;
        let cases = [
            ("", area),
            ("width='20'", [20, height]),
            ("height='20'", [width, 20]),
            ("width='20' height='10'", [20, 10]),
            ("width='100%' height='100%'", area),
            ("width='25%' height='50%'", area),
            ("width='8px' height='50%'", [8, height]),
            ("style='width:100%;height:100%'", area),
        ];
        for (attributes, size) in cases {
            let dom = dom(&background(&data_url(attributes, WHOLE_AND_QUARTER), area));
            assert_whole_and_quarter(&dom, size, &format!("{attributes:?} in {area:?}"));
        }
    }
}

#[test]
fn an_element_stretches_every_kind_of_root_to_its_box() {
    let roots = [
        "",
        "width='20'",
        "height='20'",
        "width='25%' height='50%'",
        "width='20' height='10'",
        "viewBox='0 0 10 10' preserveAspectRatio='none'",
    ];
    for [width, height] in AREAS {
        for root in roots {
            let url = data_url(root, WHOLE_AND_QUARTER);
            let style = format!("display:block;width:{width}px;height:{height}px");
            let dom = dom(&format!("<img src=\"{url}\" style='{style}'>"));
            assert_whole_and_quarter(&dom, [width, height], &format!("{root:?}"));
        }
    }
}

#[test]
fn a_stretched_mask_keeps_its_proportions() {
    let url = data_url("", "<rect width='100%' height='50%'/>");
    for [width, height] in AREAS {
        let style = format!(
            "width:{width}px;height:{height}px;background:blue;\
             mask-image:url(\"{url}\");mask-size:100% 100%;mask-repeat:no-repeat"
        );
        let pixels = pixels(&dom(&format!("<style>div{{{style}}}</style><div></div>")));
        assert_eq!(extent(&pixels, BLUE), [width, height / 2]);
    }
}

#[test]
fn one_image_is_drawn_at_the_size_of_each_use() {
    let url = data_url("", WHOLE_AND_QUARTER);
    let dom = dom(&background(&url, [120, 110]));
    assert_whole_and_quarter(&dom, [120, 110], "the first size");
    let div = dom.query_selector("div").expect("div") as u32;
    dom.set_attribute(div, "style", "width:40px;height:30px");
    assert_whole_and_quarter(&dom, [40, 30], "the second size");
    dom.set_attribute(
        div,
        "style",
        "width:40px;height:30px;background-size:20px 10px",
    );
    assert_whole_and_quarter(&dom, [20, 10], "an explicit size");
    dom.set_attribute(div, "style", "");
    assert_whole_and_quarter(&dom, [120, 110], "the first size again");
}

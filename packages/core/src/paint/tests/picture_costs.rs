// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What pictures cost: a frame converts each path once and only what is in it, and a page keeps no
//! image that nothing names any more.

use std::sync::Arc;

use wave_dom::element::ReplacedData;

use crate::paint::render::RBI_IMAGE_KEEP_RECORDS;
use crate::paint::scene_decode::{decode, StatsVisitor};
use crate::paint::scene_record::TAG_STROKE;
use crate::paint::scene_replay::SceneRasterizer;
use crate::paint::wave_sink::{IMAGE_SEARCHES, SVG_PATHS};
use crate::svg_snapshot::RASTER_DECODES;
use crate::test_support::query_selector_id;
use crate::DomHandle;

const RED: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4",
    "z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC"
);
const DOT: &str = "data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22 \
    width=%228%22 height=%228%22%3E%3Ccircle cx=%224%22 cy=%224%22 r=%222%22/%3E%3C/svg%3E";
const MEGABYTE: usize = 1024 * 1024;

fn unloaded(body: &str) -> DomHandle {
    let html = format!("<!doctype html><style>body{{margin:0}}</style>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom
}

fn page(body: &str) -> DomHandle {
    let dom = unloaded(body);
    draw(&dom);
    dom
}

/// A page whose images stay compressed until a renderer has them, which is how pages run.
/// Decoding them here is for tests of single documents.
fn compressed_page(body: &str) -> DomHandle {
    let dom = unloaded(body);
    dom.doc_for_test().borrow_mut().dims_only_images = true;
    draw(&dom);
    dom
}

fn draw(dom: &DomHandle) -> Vec<u8> {
    dom.render_scene(0, 0, 0, 0, false, false)
}

fn pixels(dom: &DomHandle, top: i32) -> Vec<u8> {
    let scene = dom.render_scene_raw(0, top, 0, 0, false, false);
    SceneRasterizer::new().rasterize(&scene, "rgba", 80, false)
}

fn red_png() -> Vec<u8> {
    let url = format!("data:image/png;base64,{RED}");
    crate::resources::net::decode_data_url(&url).expect("the PNG decodes")
}

fn requests(dom: &DomHandle) -> usize {
    dom.net_provider.pending_request_count()
}

fn paths_in(frame: impl FnOnce()) -> usize {
    let before = SVG_PATHS.get();
    frame();
    SVG_PATHS.get() - before
}

#[test]
fn equal_icons_are_converted_once_in_a_frame() {
    let icon = "<svg width=12 height=12 viewBox='0 0 24 24'><path d='M1 1c9 0 9 9 0 9z'/>\
                <circle cx=16 cy=16 r=5 fill=none stroke=red /></svg> ";
    let dom = page(&icon.repeat(200));
    for _ in 0..2 {
        let mut stats = StatsVisitor::default();
        let converted = paths_in(|| {
            decode(&draw(&dom), &mut stats).expect("the scene decodes");
        });
        assert_eq!(converted, 2);
        assert_eq!(
            stats.count_by_tag[TAG_STROKE as usize], 200,
            "all of them show"
        );
    }
}

fn chart(bars: std::ops::Range<usize>, style: &str) -> String {
    let bar = |index: usize| format!("<path d='M0 {}h50v8l-9 1z' fill=red />", index * 10);
    let bars: String = bars.map(bar).collect();
    format!("<svg width=100 height=9000 style='display:block;{style}'>{bars}</svg>")
}

#[test]
fn a_frame_has_only_its_part_of_a_large_picture() {
    let dom = page(&chart(0..900, ""));
    let near = |got: usize, want: usize| assert!(got.abs_diff(want) < 3, "{got}, not {want}");
    near(paths_in(|| drop(draw(&dom))), 66);
    near(
        paths_in(|| drop(dom.render_scene(0, 4_000, 0, 0, false, false))),
        73,
    );
    let damaged = || drop(dom.render_scene_clip(0, 200, 50, 50, false, false, false));
    near(paths_in(damaged), 18);
    let part = page(&chart(380..480, ""));
    assert!(pixels(&dom, 4_000) == pixels(&part, 4_000));
}

#[test]
fn a_filter_gets_all_of_a_picture() {
    let dom = page(&chart(0..900, "filter:blur(9px)"));
    assert_eq!(paths_in(|| drop(draw(&dom))), 900);
}

#[test]
fn the_tiles_of_a_background_look_for_their_image_once() {
    let dom = page(&format!(
        "<div style=\"width:400px;height:400px;background:url('{DOT}') 0 0/8px 8px\"></div>"
    ));
    let before = IMAGE_SEARCHES.get();
    assert_eq!(paths_in(|| drop(draw(&dom))), 1);
    assert_eq!(IMAGE_SEARCHES.get() - before, 1);
}

#[test]
fn a_raster_in_an_svg_is_left_to_the_renderer() {
    let dom = compressed_page("<svg width=40 height=40><image href=/dot.png width=40 /></svg>");
    let before = RASTER_DECODES.get();
    assert!(dom.deliver_resource(1, red_png()));
    draw(&dom);
    draw(&dom);
    assert_eq!(RASTER_DECODES.get() - before, 0);
    let doc = dom.doc_for_test().borrow();
    let loaded = doc
        .svg_images
        .values()
        .next()
        .and_then(|image| image.bytes.clone());
    let loaded = loaded.expect("the document has the bytes");
    let recorded = dom.rbi_image_cache.borrow();
    let recorded = recorded.values().next().expect("the scene names the image");
    assert_eq!(
        (recorded.width, recorded.height, recorded.format),
        (8, 8, 2)
    );
    assert_eq!(
        recorded.wire_bytes.data().as_ptr(),
        loaded.as_ptr(),
        "one copy"
    );
}

fn images_shown(dom: &DomHandle) -> usize {
    fn count(group: &usvg::Group) -> usize {
        let children = group.children().iter();
        children
            .map(|child| match child {
                usvg::Node::Group(group) => count(group),
                usvg::Node::Image(_) => 1,
                _ => 0,
            })
            .sum()
    }
    let doc = dom.doc_for_test().borrow();
    let roots = doc.query_selector_all(doc.root(), "svg").expect("svg");
    let trees = roots.iter().filter_map(|&root| doc.svgs.tree(root));
    trees.map(|tree| count(tree.root())).sum()
}

#[test]
fn images_in_svgs_stay_for_as_long_as_these_name_them() {
    const COUNT: u32 = 40;
    let icon = |index: u32| format!("<svg width=9 height=9><image href=/{index}.png /></svg>");
    let icons: String = (0..COUNT).map(icon).collect();
    let dom = page(&format!("<div id=from>{icons}</div><p id=to></p>"));
    for request in 1..=COUNT {
        assert!(dom.deliver_resource(request, red_png()));
    }
    draw(&dom);
    assert_eq!(images_shown(&dom), COUNT as usize);
    let (from, to) = (
        query_selector_id(&dom, "#from"),
        query_selector_id(&dom, "#to"),
    );
    assert!(dom.set_attribute(from, "style", "color:red"));
    draw(&dom);
    assert_eq!(
        images_shown(&dom),
        COUNT as usize,
        "their pictures were made again"
    );
    assert!(dom.append_child_node(to, from));
    draw(&dom);
    assert_eq!((images_shown(&dom), requests(&dom)), (COUNT as usize, 0));
    assert!(dom.remove_node(from));
    draw(&dom);
    assert!(dom.doc_for_test().borrow().svg_images.is_empty());
}

fn padded_url(index: usize) -> String {
    let padding = "x".repeat(MEGABYTE / 5);
    format!("data:image/png;n={index};pad={padding};base64,{RED}")
}

#[test]
fn images_that_nothing_names_are_forgotten() {
    let style = format!("width:9px;height:9px;background:url({})", padded_url(0));
    let dom = page(&format!("<div style='{style}'></div><img>"));
    let image = query_selector_id(&dom, "img");
    let show = |index: usize| {
        assert!(dom.set_attribute(image, "src", &padded_url(index)));
        draw(&dom);
        dom.resolve_layout();
        assert_eq!(dom.image_natural_size(image), [8, 8], "{index}");
    };
    (1..200).for_each(show);
    {
        let doc = dom.doc_for_test().borrow();
        let total = doc.image_costs.total;
        assert!(total < 17 * MEGABYTE, "{total} bytes");
        assert!(
            doc.image_cache.contains_key(&*padded_url(0)),
            "a style names it"
        );
        assert!(
            doc.image_cache.contains_key(&*padded_url(198)),
            "it was just used"
        );
        assert!(!doc.image_cache.contains_key(&*padded_url(1)));
    }
    show(1);
}

#[test]
fn elements_with_the_same_url_share_it() {
    let url = padded_url(0);
    let dom = page(&format!("<img src='{url}'>").repeat(20));
    let doc = dom.doc_for_test().borrow();
    let (key, _) = doc.image_cache.get_key_value(&*url).expect("it loaded");
    let images = doc.query_selector_all(doc.root(), "img").expect("img");
    assert_eq!(images.len(), 20);
    for image in images {
        assert!(Arc::ptr_eq(&doc.image_node_urls[&image], key));
        let replaced = doc.element(image).and_then(|element| element.replaced());
        let Some(ReplacedData::Image(state)) = replaced else {
            panic!("the image did not load");
        };
        assert!(Arc::ptr_eq(&state.src, key));
    }
}

#[test]
fn recorded_images_go_after_the_document_forgot_them() {
    const PHOTOS: u32 = 14;
    let dom = compressed_page("<img>");
    let image = query_selector_id(&dom, "img");
    for photo in 1..=PHOTOS {
        assert!(dom.set_attribute(image, "src", &format!("/{photo}.png")));
        let mut bytes = red_png();
        bytes.resize(4 * MEGABYTE, photo as u8);
        assert!(dom.deliver_resource(photo, bytes));
        draw(&dom);
    }
    let kept = dom.rbi_image_cache.borrow().len();
    assert!(
        kept <= RBI_IMAGE_KEEP_RECORDS as usize,
        "{kept} of {PHOTOS}"
    );
    let total = dom.doc_for_test().borrow().image_costs.total;
    assert!(total <= 20 * MEGABYTE + 4096, "{total} bytes");
}

#[test]
fn a_compressed_raster_is_charged_its_decoded_bytes() {
    let rgba = vec![0xffu8; 600 * 600 * 4];
    let png = crate::paint::png_fast::encode_png_rgba(&rgba, 600, 600).expect("the PNG encodes");
    assert!(png.len() < 64 * 1024, "compressed: {}", png.len());
    let dom = unloaded("<div></div>");
    let mut doc = dom.doc_for_test().borrow_mut();
    doc.deliver_image_with_meta("https://test.example/big.png", None, &png, 0, None);
    let total = doc.image_costs.total;
    assert!(total >= 600 * 600 * 4, "{total} bytes");
}

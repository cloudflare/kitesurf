// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An `<img>` and a CSS image often name the same URL, for example after a script preloads a
//! background. Both must paint, from one request, whichever of them asks first.

use std::sync::Arc;

use crate::wave_doc::CoreImageData;
use crate::DomHandle;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 64;
const REMOTE: &str = "https://test.example/shared.png";
const RED_8X8: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4",
    "z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC"
);
const HALF_RED_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'>\
                            <rect width='4' height='8' fill='red'/></svg>";

/// The `<img>` stays hidden, so every red pixel comes from the `div` under test. Hidden images
/// still load, as in browsers, and that is what a preload relies on.
fn page(url: &str, class: &str, before: &str, after: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0}}img{{display:none}}\
         div{{width:40px;height:20px}}.background{{background-image:url(\"{url}\")}}\
         .mask{{background:red;mask-image:url(\"{url}\")}}</style>\
         {before}<div class='{class}'></div>{after}"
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
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

fn red_pixels(dom: &DomHandle) -> usize {
    pixels(dom)
        .chunks_exact(4)
        .filter(|pixel| pixel[0] > 240 && pixel[1] < 16 && pixel[2] < 16)
        .count()
}

fn requests(dom: &DomHandle) -> usize {
    dom.net_provider.pending_request_count()
}

fn red_png() -> Vec<u8> {
    let url = format!("data:image/png;base64,{RED_8X8}");
    crate::resources::net::decode_data_url(&url).expect("the PNG decodes")
}

fn add_img(dom: &DomHandle) -> u32 {
    let body = dom.query_selector("body").expect("body") as u32;
    let img = dom.create_element("img");
    assert!(dom.set_attribute(img, "src", REMOTE));
    assert!(dom.append_child_node(body, img));
    img
}

fn set_class(dom: &DomHandle, class: &str) {
    let target = dom.query_selector("div").expect("div") as u32;
    assert!(dom.set_attribute(target, "class", class));
    dom.resolve_layout();
}

#[test]
fn a_data_url_paints_with_and_without_an_img() {
    let png = format!("data:image/png;base64,{RED_8X8}");
    let svg = format!("data:image/svg+xml,{HALF_RED_SVG}");
    for url in [&png, &svg] {
        let img = format!("<img src=\"{url}\">");
        for class in ["background", "mask"] {
            let alone = dom(&page(url, class, "", ""));
            let expected = pixels(&alone);
            assert!(red_pixels(&alone) > 0, "{class} drew nothing: {url}");
            assert!(expected == pixels(&dom(&page(url, class, &img, ""))));
            assert!(expected == pixels(&dom(&page(url, class, "", &img))));
        }
    }
}

#[test]
fn css_images_use_a_delivered_img() {
    for class in ["background", "mask"] {
        let dom = dom(&page(REMOTE, "", "<img src='/shared.png'>", ""));
        assert!(dom.deliver_resource(1, red_png()));
        set_class(&dom, class);
        assert_eq!(requests(&dom), 0, "{class} fetched the image again");
        assert_eq!(red_pixels(&dom), 800, "{class}");
    }
}

#[test]
fn css_images_wait_for_a_pending_img() {
    for class in ["background", "mask"] {
        let dom = dom(&page(REMOTE, class, "<img src='/shared.png'>", ""));
        assert_eq!((requests(&dom), dom.pending_images_count()), (1, 1));
        assert!(dom.deliver_resource(1, red_png()));
        assert_eq!((requests(&dom), dom.pending_images_count()), (0, 0));
        assert_eq!(red_pixels(&dom), 800, "{class}");
    }
}

#[test]
fn an_img_joins_the_request_of_a_background() {
    let dom = dom(&page(REMOTE, "background", "", ""));
    assert_eq!(requests(&dom), 1);
    let img = add_img(&dom);
    dom.resolve_layout();
    assert_eq!((requests(&dom), dom.pending_images_count()), (1, 1));
    assert_eq!(dom.pending_image_nodes(REMOTE), [img]);
    assert!(dom.deliver_resource(1, red_png()));
    assert_eq!(dom.image_natural_size(img), [8, 8]);
    assert_eq!(red_pixels(&dom), 800);

    let node = dom.resolve_node_id(img).expect("img");
    let doc = dom.doc_for_test().borrow();
    let raster = |image: Option<&CoreImageData>| match image {
        Some(CoreImageData::Raster { rgba, .. }) => rgba.clone(),
        _ => panic!("the image is not a raster"),
    };
    assert!(
        Arc::ptr_eq(
            &raster(doc.images.get(&node)),
            &raster(doc.image_cache.get(REMOTE))
        ),
        "the element and the background each keep a copy of the pixels"
    );
}

#[test]
fn a_detached_preload_serves_a_later_background() {
    let dom = dom(&page(REMOTE, "", "", ""));
    let preload = dom.create_element("img");
    assert!(dom.set_attribute(preload, "src", REMOTE));
    assert!(dom.deliver_resource(1, red_png()));
    set_class(&dom, "background");
    assert_eq!(requests(&dom), 0);
    assert_eq!(red_pixels(&dom), 800);
}

#[test]
fn removing_the_img_keeps_the_background() {
    let html = page(REMOTE, "background", "<img src='/shared.png'>", "");
    for remove_while_pending in [true, false] {
        let dom = dom(&html);
        let img = dom.query_selector("img").expect("img") as u32;
        if remove_while_pending {
            assert!(dom.remove_node(img));
            dom.resolve_layout();
            assert_eq!(requests(&dom), 1, "the background fetched again");
        }
        assert!(dom.deliver_resource(1, red_png()));
        assert_eq!(red_pixels(&dom), 800);
        if !remove_while_pending {
            assert!(dom.remove_node(img));
            assert_eq!(red_pixels(&dom), 800);
        }
        add_img(&dom);
        assert_eq!(requests(&dom), 0, "a cached image was fetched again");
    }
}

#[test]
fn a_failed_img_leaves_the_background_its_own_attempt() {
    let dom = dom(&page(REMOTE, "background", "<img src='/shared.png'>", ""));
    assert!(dom.deliver_resource_error(1));
    assert_eq!(red_pixels(&dom), 0);
    set_class(&dom, "background again");
    assert_eq!((requests(&dom), dom.pending_images_count()), (1, 1));
    assert!(dom.deliver_resource(2, red_png()));
    assert_eq!(red_pixels(&dom), 800);
}

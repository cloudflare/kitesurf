// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which candidate of a `srcset` is loaded, and how its density changes the size of the image.

use crate::DomHandle;

const RED_8X8: &str = concat!(
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4",
    "z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC"
);

fn page(html: &str) -> DomHandle {
    let html = format!("<!DOCTYPE html><style>img{{display:block}}</style>{html}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn img(dom: &DomHandle) -> u32 {
    dom.query_selector("img").expect("query") as u32
}

fn assert_size(dom: &DomHandle, size: f32, natural: u32, label: &str) {
    dom.resolve_layout();
    let (_, _, width, height) = dom.test_get_inline_aware_rect(img(dom));
    assert!(
        (width - size).abs() < 0.02 && (height - size).abs() < 0.02,
        "{label}: {width}x{height}"
    );
    assert_eq!(
        dom.image_natural_size(img(dom)),
        [natural, natural],
        "{label}"
    );
}

#[test]
fn a_candidate_is_as_big_as_its_density_says() {
    let cases = [
        ("2x", "", 4.0, 4),
        ("3x", "", 8.0 / 3.0, 2),
        ("0.5x", "", 16.0, 16),
        ("8w", "sizes=4px", 4.0, 4),
        ("8w", "sizes=33px", 33.0, 33),
        ("8w", "", 800.0, 800),
        ("", "", 8.0, 8),
    ];
    for (descriptor, sizes, size, natural) in cases {
        let html = format!("<img {sizes} srcset='{RED_8X8} {descriptor}'>");
        assert_size(&page(&html), size, natural, &html[..30]);
        let html = format!(
            "<picture><source {sizes} srcset='{RED_8X8} {descriptor}'><img src=/a.png></picture>"
        );
        assert_size(&page(&html), size, natural, "picture");
    }
}

#[test]
fn a_whole_natural_size_stays_whole() {
    let html = format!("<img sizes=5px srcset='{RED_8X8} 8w'>");
    assert_size(&page(&html), 5.0, 5, "8 / 1.6");
}

#[test]
fn a_picture_source_does_not_take_the_sizes_of_the_image() {
    let source = format!("<source srcset='{RED_8X8} 8w'>");
    let html = format!("<picture>{source}<img sizes=4px src=/a.png></picture>");
    assert_size(&page(&html), 800.0, 800, "the width of the page");
}

#[test]
fn a_new_density_for_the_same_image_resizes_it() {
    let dom = page(&format!("<img srcset='{RED_8X8} 2x'>"));
    assert_size(&dom, 4.0, 4, "2x");
    assert!(dom.set_attribute(img(&dom), "srcset", &format!("{RED_8X8} 1x")));
    assert_size(&dom, 8.0, 8, "1x");
}

#[test]
fn the_candidate_next_to_the_screen_density_is_loaded() {
    let cases = [
        ("src=/a.png srcset='/b.png 2x'", "a"),
        ("srcset='/a.png 1x, /b.png 3x'", "a"),
        ("srcset='/a.png 2x, /b.png 3x'", "a"),
        ("srcset='/a.png 0.5x, /b.png 2x'", "b"),
        ("srcset='/a.png 0.9x, /b.png 1.2x'", "b"),
        ("srcset='/a.png 2x, /b.png 2x'", "a"),
        ("sizes=50px srcset='/a.png 40w, /b.png 80w'", "b"),
        ("sizes=100px srcset='/a.png 40w, /b.png 120w'", "b"),
        ("sizes=100px src=/b.png srcset='/a.png 40w'", "a"),
    ];
    for (attributes, name) in cases {
        let dom = page(&format!("<img {attributes}>"));
        let url = format!("https://test.example/{name}.png");
        assert_eq!(dom.pending_image_nodes(&url), [img(&dom)], "{attributes}");
    }
}

#[test]
fn a_denser_candidate_that_needs_no_request_wins() {
    let dom = page(&format!("<img srcset='/a.png 1x, {RED_8X8} 2x'>"));
    assert_eq!(dom.pending_images_count(), 0);
    assert_size(&dom, 4.0, 4, "2x");
}

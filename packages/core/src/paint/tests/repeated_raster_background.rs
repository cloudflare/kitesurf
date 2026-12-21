// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A tiny raster repeated over the canvas needs more tiles than paint draws one at a time,
//! so the layer must still reach the far edges, as a single image fill.

use crate::paint::scene_decode::{decode, StatsVisitor};
use crate::paint::scene_replay::{replay_to_rgba, ResourceStore};
use crate::DomHandle;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;
const GREEN_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mNgaGAAAAEEAIFOCxQJAAAAAElFTkSuQmCC";
const BLUE_YELLOW_2X1: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAAD0lEQVR42mNg",
    "YPj//z8DAAj+Av7sNju+AAAAAElFTkSuQmCC"
);

fn render(style: &str) -> (Vec<u8>, StatsVisitor) {
    let html = format!("<!doctype html><style>{style}</style>");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    for _ in 0..2 {
        dom.pump_resource_messages();
        dom.resolve_layout();
    }
    let scene = dom.render_scene_raw(0, 0, 0, 0, false, false);
    let mut stats = StatsVisitor::default();
    decode(&scene, &mut stats).expect("the scene decodes");
    let store = ResourceStore::default();
    let replayed = replay_to_rgba(&scene, &store).expect("the scene replays");
    let (pixels, width, height, replay) = replayed;
    assert_eq!((width, height), (WIDTH, HEIGHT));
    assert_eq!(replay.missing_images, 0);
    (pixels, stats)
}

fn count(pixels: &[u8], matches: impl Fn(usize, &[u8]) -> bool) -> usize {
    pixels
        .chunks_exact(4)
        .enumerate()
        .filter(|&(index, pixel)| matches(index, pixel))
        .count()
}

#[test]
fn one_pixel_root_background_covers_the_canvas_in_one_fill() {
    let (pixels, stats) = render(&format!(
        ":root {{ display: contents; background-image: url(data:image/png;base64,{GREEN_1X1}); }}"
    ));
    let green = count(&pixels, |_, pixel| pixel == [0u8, 128, 0, 255]);
    assert_eq!(green, (WIDTH * HEIGHT) as usize, "the layer stopped short");
    assert_eq!(stats.image_paints, 1, "the layer was drawn tile by tile");
}

#[test]
fn two_color_tiles_keep_alternating_past_the_row_cap() {
    let (pixels, _) = render(&format!(
        "html {{ background-image: url(data:image/png;base64,{BLUE_YELLOW_2X1}); }}"
    ));
    let near = |pixel: &[u8], rgb: [u8; 3]| {
        let close = |channel: usize| pixel[channel].abs_diff(rgb[channel]) <= 8;
        close(0) && close(1) && close(2)
    };
    let aligned = count(&pixels, |index, pixel| {
        let rgb = if index % 2 == 0 {
            [0, 0, 255]
        } else {
            [255, 255, 0]
        };
        near(pixel, rgb)
    });
    assert_eq!(
        aligned,
        (WIDTH * HEIGHT) as usize,
        "600 one-pixel rows exceed the per-axis tile cap, yet every row must alternate"
    );
}

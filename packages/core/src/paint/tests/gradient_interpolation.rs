// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An authored `<color-interpolation-method>` selects a gradient's ramp space.
//! When it is omitted, CSS falls back to the legacy-sRGB vs Oklab heuristic.
//! https://drafts.csswg.org/css-images/#color-interpolation-method

use crate::paint::scene_decode::{
    decode, DecodedCap, DecodedFillRule, DecodedJoin, DecodedPaint, DecodedPathEl,
    DecodedTransform, SceneVisitor,
};
use crate::DomHandle;
use peniko::color::ColorSpaceTag;

/// Records the interpolation space of every gradient the scene paints.
#[derive(Default)]
struct GradientSpaces {
    spaces: Vec<ColorSpaceTag>,
}

impl SceneVisitor for GradientSpaces {
    fn on_push_layer(&mut self, _: u8, _: u8, _: f32, _: DecodedTransform, _: &[DecodedPathEl]) {}
    fn on_push_clip_layer(&mut self, _: DecodedTransform, _: &[DecodedPathEl]) {}
    fn on_pop_layer(&mut self) {}
    fn on_fill(
        &mut self,
        _: DecodedFillRule,
        _: DecodedTransform,
        _: Option<DecodedTransform>,
        paint: DecodedPaint,
        _: &[DecodedPathEl],
    ) {
        if let DecodedPaint::Gradient(gradient) = paint {
            self.spaces
                .push(gradient.to_peniko_gradient().interpolation_cs);
        }
    }
    fn on_stroke(
        &mut self,
        _: f32,
        _: f32,
        _: DecodedCap,
        _: DecodedJoin,
        _: f32,
        _: &[f32],
        _: DecodedTransform,
        _: Option<DecodedTransform>,
        _: DecodedPaint,
        _: &[DecodedPathEl],
    ) {
    }
    fn on_glyph_run(
        &mut self,
        _: u32,
        _: f32,
        _: &[i16],
        _: DecodedTransform,
        _: DecodedPaint,
        _: &[(u32, f32, f32)],
    ) {
    }
}

fn painted_gradient_spaces(background: &str) -> Vec<ColorSpaceTag> {
    let html = format!(
        r##"<!doctype html><html><head><style>
          html, body {{ margin: 0; }}
          #box {{ width: 100px; height: 100px; background-image: {background}; }}
        </style></head><body><div id="box"></div></body></html>"##
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(100, 100);
    dom.resolve_layout();
    let scene = dom.render_scene(0, 0, 0, 0, false, true);
    let mut spaces = GradientSpaces::default();
    decode(&scene, &mut spaces).expect("scene decodes");
    spaces.spaces
}

#[test]
fn omitted_method_interpolates_a_modern_stop_in_oklab() {
    let spaces = painted_gradient_spaces("linear-gradient(rgb(255 0 0), oklch(0.6 0.2 250))");
    assert_eq!(
        spaces,
        vec![ColorSpaceTag::Oklab],
        "a non-legacy stop must interpolate in Oklab when no method is authored"
    );
}

#[test]
fn authored_srgb_method_is_not_overridden_by_the_stop_heuristic() {
    let spaces =
        painted_gradient_spaces("linear-gradient(in srgb, rgb(255 0 0), oklch(0.6 0.2 250))");
    assert_eq!(
        spaces,
        vec![ColorSpaceTag::Srgb],
        "an authored `in srgb` must win over the Oklab stop heuristic"
    );
}

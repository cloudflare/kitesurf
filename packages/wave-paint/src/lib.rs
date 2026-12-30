// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Direct display-list painting and KSC0/PDF sink interfaces.

pub mod backgrounds_text;
pub mod border_image;
pub mod borders_shadows;
pub mod box_styles;
pub mod effects_replaced;
pub mod fieldset;
mod reference_filter;
pub mod sand_style;
mod selected_text;
pub mod stacking;
pub mod style_extract;
mod text_field;

mod background_layers;
mod border_spec;
mod canvas;
mod display_list;
mod element_lookup;
mod filter_matrices;
mod form_controls;
mod fragment;
mod geometry;
mod gradients;
mod layer_bounds;
mod markers;
mod radii;
mod replaced;
mod sink;
mod stylo;
mod tables;
mod transforms;

pub use display_list::DisplayListBuilder;
pub use sink::{
    BlendModeKind, BoxShadowParams, CanvasResource, ClipShape, FilterOp, GlyphRunStyle,
    GradientSpace, GradientStop, ImageResource, NullSink, PaintGlyph, PaintGlyphRun, PaintPartKind,
    PaintResourceProvider, PaintSink, ReplacedResource, Rgba8, SvgPaintCommand, SvgResource,
};

pub(crate) use form_controls::{control_text_color, draws_native_box};
pub(crate) use geometry::{elliptical_radii_xy, rect, shift_rect};
use form_controls::placeholder_color;
use geometry::hash_str;
use geometry::local_to_abs;
use stylo::style_has_effects;

#[cfg(test)]
mod tests;

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Viewport-clipped backgrounds, line-box text, and form control painting.

mod backgrounds;
mod decorations;
mod form_control;
mod inline_box;
pub(crate) mod line_box;
pub(crate) mod stylo;
mod text_clip;
mod text_run;

pub use backgrounds::{
    linear_gradient_endpoints, paint_backgrounds, BackgroundLayer, MAX_TILES_PER_AXIS,
    MAX_TOTAL_TILES,
};
pub use decorations::{TextDecorationFlags, TextDecorationSpec, TextShadowSpec};
pub use form_control::{paint_form_control, FormControlPaintSpec, PLACEHOLDER_COLOR};
pub use inline_box::{InlineBoxKey, InlinePieceTotals};
pub use line_box::{paint_line_boxes, LinePaintContext, LineScratch};

pub(crate) use decorations::{
    fallback_decorations, is_html_table_element, DecorationList, DecorationRun, DecorationStyle,
};
pub(crate) use form_control::paint_control_box;
pub(crate) use inline_box::{inline_piece_total, inline_shadow_clip, InlinePiece, InlinePieceEdges};
pub(crate) use line_box::{
    line_bounds, paint_line_boxes_with_scratch, text_run_rect, LINE_CULL_SHADOW_REACH,
};
pub(crate) use stylo::{glyph_run_style, inline_element_has_effects};
pub(crate) use text_clip::{TextClipBackground, TextClipBoxes};
pub(crate) use text_run::{draw_glyph_parts, ResolvedTextRunStyle};

#[cfg(test)]
mod tests;

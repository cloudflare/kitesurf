// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for the paint stage; they use crate internals.

mod atomic_paint_order;
mod backdrop_children;
mod background_clip_text;
mod box_shadow_blur_accuracy;
mod box_shadow_corner_shapes;
mod canvas2d_text_and_metrics;
mod canvas2d_wpt_pixels;
mod canvas_draw_sources;
mod clip_path_shapes;
mod column_rules;
mod counter_damage_gate;
mod css_filters;
mod damaged_subtree_skip;
mod fieldset_border;
mod filter_and_svg_sizes;
mod flush_scans;
mod first_letter;
mod font_variant_caps;
mod glyph_cache_panic;
mod gradient_interpolation;
mod ink_rect;
mod inline_block_border;
mod inline_pieces;
mod inline_span_background;
mod marker_images;
mod marker_restyle;
mod negative_z_index_body_bg;
mod page_box_pending_style;
mod paint_damage;
mod paint_damage_layout_cache;
mod pdf_glyph_text;
mod pseudo_boxes;
mod rbi_image_cache;
mod render_scene_resolve_loop;
mod repeated_raster_background;
mod repeated_svg_background_budget;
mod restyle_without_layout;
mod rule_restyle;
mod scene_determinism;
mod pixel_snapping;
mod select_label_paint;
mod shared_image_urls;
mod slotted_text;
mod svg_geometry_properties;
mod svg_image_percentages;
mod svg_mutation_resnapshot;
mod svg_pattern_fallbacks;
mod svg_root_background;
mod svg_sprite_use;
mod svg_view_fragment;
mod svg_zero_viewbox;
mod untouched_controls;

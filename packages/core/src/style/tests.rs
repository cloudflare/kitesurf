// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for the style stage; they use crate internals.

mod anchor_position_computed;
mod animated_iframe;
mod animation_clock;
mod animation_fill_mode;
mod calc_resolution;
mod child_list_restyle;
mod cascade_panic_recovery;
mod color_serialization;
mod computed_style_no_layout;
mod css_parse_edge_cases;
mod disconnected_style;
mod display_none_computed;
mod flat_tree_style;
mod font_family_parse;
mod focus_pseudoclass;
mod form_validity;
mod has_invalidation;
mod inline_style_writes;
mod insertion_invalidation;
mod lazy_css_parse;
mod link_style_sharing;
mod linked_sheet_edits;
mod linked_sheet_media;
mod pending_style_sheets;
mod resolved_transform;
mod restyle_early_exits;
mod sheet_sets;
mod single_value_used;
mod style_only_flush;
mod stylesheet_anchor;
mod stylesheet_removal_invalidation;
mod svg_css_fill;
mod svg_css_opacity;
mod svg_currentcolor;
mod transition_comparison;

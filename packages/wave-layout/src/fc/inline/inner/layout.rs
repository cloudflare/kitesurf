// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline formatting context layout.

use crate::{BoxId, FragmentId};
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate};
use crate::fc::{LayoutCtx, union_rect};
use crate::fc::block::{
    align_content_shift, cell_block_sizing, logical_place, ratio_block_from_inline,
    ratio_border_box, ratio_inline_from_block, reproject_space, root_effective_mode_dir,
};
use crate::fc::inline_block_baseline::inline_block_baseline;
use crate::fragment::{EvictedLine, FragmentInit, FragmentPayload};
use crate::geometry::{Direction, LogicalEdges, LogicalSize, PhysicalRect, PhysicalSize};
use crate::style_extract::{
    BoxStyle, DisplayMode, FloatSide, LengthPctAuto, OverflowMode, PositionKind,
};
use style::values::computed::UnicodeBidi;
use super::{
    Atomic, Edges, FIT_SLACK, Item, lang_is_ja_zh, LineRenderInput, NodeId, oof, PlanInput,
    style_by_id,
};
use super::bidi::{assign_edge_levels, bidi_level_at, computed_unicode_bidi, mark_seen};
use super::line_break::{clamp, lines_end, make_plans, make_room_for_marker, place_line_floats};
use super::shape::atomic_dimensions;
use super::collect::{is_element, keep_inline_pieces, note_plain_spans, stand_in_plans};
use super::controls::{is_image_button, text_input_baseline};
use super::emit::relative_cb_rect;
use super::first_line_layout::{first_line_indent, prepare_first_line};
use super::geometry::{
    block_baseline, edges, extents, logical_rect, phys_extent, phys, recompute_logical,
};
use super::line_metrics::strut_line_height;
use super::prepared::{ContentKey, prepare};
use super::render::{extend_scroll_for_plan, plan_baseline, render_line};
use super::replay::{replay_inline, ReplayInline};
use super::root_sizing::{
    bound_inline_height, establishes_inline_bfc, root_block_size, root_definite_block,
    root_inline_plan, root_margins, transfer_ratio_bounds,
};
use super::ruby::{
    apply_ruby_overhang, ruby_break_after, ruby_column_space, ruby_mark, ruby_overhang, see_tabs,
};
use super::scratch::new_inline_scratch;
use super::super::baseline::BaselineShift;
use super::super::floats::LineFloat;
use super::{ruby_lines, spacing_trim, wrap_style};
use wave_text::bidi_segment::LineBreakConfig;

/// Quirks mode: an auto block size on body or html fills the containing block.
fn quirks_fill_block(
    ctx: &LayoutCtx<'_>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    space: &ConstraintSpace,
    vertical: bool,
    edges: &Edges,
    pb_block: f32,
    definite_block: Option<f32>,
) -> Option<f32> {
    if !space.quirks_mode || space.used_block.is_some() || definite_block.is_some() {
        return None;
    }
    let block_style = if vertical { style.width } else { style.height };
    if !block_style.is_auto_sizing() {
        return None;
    }
    let doc = ctx.doc?;
    let elem_named = |name: &str| {
        node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &**doc.tag_name(el) == name)
    };
    let is_html = elem_named("html");
    let body_fill = elem_named("body")
        && style.float == FloatSide::None
        && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
        && matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative
        );
    if !is_html && !body_fill {
        return None;
    }
    let basis = space.available.block;
    Some(
        (basis - edges.margin_logical.block_start - edges.margin_logical.block_end - pb_block)
            .max(0.0),
    )
}
/// Lay out an inline formatting context into line fragments.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn layout_inline(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    exclusions: &mut ExclusionSpace,
) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(root) = boxes.get(box_id) else {
        return ctx.layout_child(box_id, space, exclusions);
    };
    let node_id = root.node_id;
    let root_plaintext = matches!(
        computed_unicode_bidi(ctx.doc, node_id),
        UnicodeBidi::Plaintext
    );
    let base_style = boxes.style_by_id(root.style_id);
    let content_sized = space.content_sized_box(box_id, base_style);
    let (base_style, space) = content_sized
        .as_deref()
        .map_or((base_style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(box_id, base_style, space);
    let base_style = limited.as_deref().unwrap_or(base_style);
    let (mode, direction) = root_effective_mode_dir(ctx, box_id, base_style);
    let effective_style;
    let style = if mode != base_style.writing_mode || direction != base_style.direction {
        effective_style = {
            let mut s = base_style.clone();
            s.writing_mode = mode;
            s.direction = direction;
            s
        };
        &effective_style
    } else {
        base_style
    };
    let is_root_box = ctx.boxes.root() == Some(box_id)
        || root.parent.is_none()
        || is_element(ctx, node_id, "html");
    let cb_direction = if is_root_box {
        direction
    } else {
        space.direction
    };
    let mut local_space;
    let space = if space.writing_mode != mode || space.direction != direction {
        local_space = reproject_space(space, mode, direction);
        if is_root_box {
            local_space.orthogonal = false;
        }
        &local_space
    } else {
        space
    };
    let vertical = mode.is_vertical();
    let establishes_bfc = establishes_inline_bfc(style);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let available = space
        .fixed_inline
        .unwrap_or(space.available.inline)
        .max(0.0);
    let mut raw_edges = edges(style, basis, mode, direction);
    if let (Some(border), BoxKind::TableCell) = (space.border_override, root.kind) {
        raw_edges.border = phys(border);
        recompute_logical(&mut raw_edges, mode, direction);
    }
    let (pb_inline, pb_block) = extents(raw_edges.logical);
    let inline_value = if vertical { style.height } else { style.width };
    let inline_intrinsic = inline_value.is_intrinsic_size();
    let shrink_inline = space.orthogonal
        || style.float != FloatSide::None
        || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        || crate::fc::block::fits_content(ctx, box_id, space);
    let measured_inline = (inline_intrinsic || (shrink_inline && inline_value.is_auto_sizing()))
        .then(|| ctx.measure_for_width(box_id, space, inline_value));
    let (mut inline, mut margin_a, mut margin_b) = if let Some(used) = space.used_inline {
        let m = style.margin.map(|v| v.resolve(Some(basis)));
        if vertical {
            (used.max(0.0), m[0].unwrap_or(0.0), m[2].unwrap_or(0.0))
        } else {
            (used.max(0.0), m[3].unwrap_or(0.0), m[1].unwrap_or(0.0))
        }
    } else {
        root_inline_plan(
            style,
            available,
            basis,
            pb_inline,
            cb_direction,
            measured_inline,
            shrink_inline,
        )
    };
    let block_basis = if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    };
    let block_sizing = cell_block_sizing(root.kind, style, space);
    let height_limit = |value: LengthPctAuto, auto_content: f32| {
        bound_inline_height(value, block_basis, pb_block, block_sizing).or_else(|| {
            value
                .is_auto_basis_calc()
                .then(|| value.calc_size_auto(auto_content, pb_block, block_sizing, block_basis))
        })
    };
    let (min_h_style, max_h_style) = if vertical {
        (style.min_width(), style.max_width())
    } else {
        (style.min_height(), style.max_height())
    };
    let min_h = height_limit(min_h_style, 0.0).unwrap_or(0.0).max(0.0);
    let max_h = height_limit(max_h_style, f32::INFINITY)
        .unwrap_or(f32::INFINITY)
        .max(min_h);
    // Limits on the height of a table cell do nothing.
    let (min_h, max_h) = if root.kind == BoxKind::TableCell {
        (0.0, f32::INFINITY)
    } else {
        (min_h, max_h)
    };
    let (min_inline_style, max_inline_style) = if vertical {
        (style.min_height(), style.max_height())
    } else {
        (style.min_width(), style.max_width())
    };
    let inline_min =
        bound_inline_height(min_inline_style, Some(basis), pb_inline, style.box_sizing)
            .or_else(|| {
                min_inline_style.is_auto_basis_calc().then(|| {
                    min_inline_style.calc_size_auto(0.0, pb_inline, style.box_sizing, Some(basis))
                })
            })
            .unwrap_or(0.0)
            .max(0.0);
    let inline_max =
        bound_inline_height(max_inline_style, Some(basis), pb_inline, style.box_sizing)
            .or_else(|| {
                max_inline_style.is_auto_basis_calc().then(|| {
                    max_inline_style.calc_size_auto(
                        f32::INFINITY,
                        pb_inline,
                        style.box_sizing,
                        Some(basis),
                    )
                })
            })
            .unwrap_or(f32::INFINITY)
            .max(inline_min);
    let inline_definite = space.used_inline.is_some()
        || inline_intrinsic
        || inline_value
            .resolve(Some(basis))
            .filter(|v| v.is_finite())
            .is_some();
    let grown = space.grown_box == Some(box_id);
    let mut definite_block = (!grown)
        .then(|| root_definite_block(style, space, pb_block, mode, block_sizing))
        .flatten()
        .map(|value| value.max(min_h).min(max_h).max(0.0));
    if style.height.is_auto_basis_calc() {
        definite_block = None;
    }
    let mut ratio_derived_block = None;
    if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
        let border_box = ratio_border_box(style);
        let derives_inline = matches!(
            style.display,
            DisplayMode::Block
                | DisplayMode::ListItem
                | DisplayMode::FlowRoot
                | DisplayMode::TableCell
                | DisplayMode::InlineBlock
        );
        if definite_block.is_some() && !inline_definite && derives_inline {
            let mut derived = ratio_inline_from_block(
                ratio,
                definite_block.unwrap_or(0.0),
                pb_inline,
                pb_block,
                vertical,
                border_box,
            );
            let inline_overflow = if vertical {
                style.overflow_y
            } else {
                style.overflow_x
            };
            let inline_min_style = if vertical {
                style.min_height()
            } else {
                style.min_width()
            };
            if inline_min_style.is_auto_sizing()
                && matches!(inline_overflow, OverflowMode::Visible | OverflowMode::Clip)
            {
                derived = derived.max(ctx.measure_intrinsic(box_id, space).min_content);
            }
            inline = derived.max(inline_min).min(inline_max).max(0.0);
            let (first, second) =
                root_margins(style, available, basis, inline, pb_inline, cb_direction);
            margin_a = first;
            margin_b = second;
        } else if definite_block.is_none()
            && (inline_definite
                || !matches!(
                    style.display,
                    DisplayMode::InlineBlock
                        | DisplayMode::InlineFlex
                        | DisplayMode::InlineGrid
                        | DisplayMode::InlineTable
                ))
        {
            let inline_auto = matches!(
                inline_value,
                LengthPctAuto::Auto
                    | LengthPctAuto::MinContent
                    | LengthPctAuto::MaxContent
                    | LengthPctAuto::FitContent
                    | LengthPctAuto::CalcSize { .. }
            );
            if inline_auto {
                let (min_inline, max_inline) = transfer_ratio_bounds(
                    ratio, min_h, max_h, pb_inline, pb_block, vertical, border_box,
                );
                let clamped = inline
                    .min(max_inline)
                    .max(min_inline)
                    .max(inline_min)
                    .min(inline_max)
                    .max(0.0);
                if clamped != inline {
                    inline = clamped;
                    let (first, second) =
                        root_margins(style, available, basis, inline, pb_inline, cb_direction);
                    margin_a = first;
                    margin_b = second;
                }
            }
            let derived =
                ratio_block_from_inline(ratio, inline, pb_inline, pb_block, vertical, border_box);
            ratio_derived_block = Some(derived);
            definite_block = Some(derived.max(min_h).min(max_h).max(0.0));
        }
    }
    let mut edges = raw_edges;
    if vertical {
        edges.margin.top = margin_a;
        edges.margin.bottom = margin_b;
    } else {
        edges.margin.left = margin_a;
        edges.margin.right = margin_b;
    }
    recompute_logical(&mut edges, mode, direction);
    let border_inline = inline + pb_inline;
    let mut child_space = space.clone();
    child_space.writing_mode = mode;
    child_space.direction = direction;
    child_space.orthogonal = false;
    child_space.set_grown_box(None);
    child_space.ignore_preferred_inline = false;
    child_space.available = LogicalSize {
        inline,
        block: definite_block.unwrap_or(space.available.block),
    };
    child_space.pct_inline = Some(inline);
    child_space.fixed_inline = Some(inline);
    let quirks_block = if space.quirks_mode && !space.pct_block_from_cell {
        space.pct_block.or(space.fixed_block)
    } else {
        None
    };
    // The height of a cell ends at its children, and an anonymous block is not one of them.
    let cell_block = space
        .pct_block
        .filter(|_| space.pct_block_from_cell && root.kind == BoxKind::AnonymousBlock);
    child_space.pct_block = definite_block.or(cell_block).or(quirks_block);
    child_space.fixed_block = child_space.pct_block;
    child_space.pct_block_from_cell = false;
    if !matches!(root.kind, BoxKind::TableCell | BoxKind::AnonymousBlock) {
        child_space.set_replaced_block(None);
    }
    child_space.used_inline = None;
    child_space.used_block = None;
    child_space.definite_block = false;
    if establishes_bfc {
        child_space.bfc_inline_offset = 0.0;
        child_space.bfc_container_inline = inline;
        child_space.set_fragmentainer_offset(0.0);
    }
    let mut local_exclusions = ExclusionSpace::new();
    let exclusions: &mut ExclusionSpace = if establishes_bfc {
        &mut local_exclusions
    } else {
        exclusions
    };
    let strut_quirks = space.quirks_mode
        || ctx
            .doc
            .is_some_and(|d| d.quirks_mode() != style::context::QuirksMode::NoQuirks);
    if !ctx.text_sizes.is_empty() {
        let replay = ReplayInline {
            style,
            space,
            exclusions: &*exclusions,
            mode,
            direction,
            inline,
            pb_inline,
            is_root_box,
            definite_block,
            establishes_bfc,
            edges: &edges,
        };
        if let Some(fragment) = replay_inline(ctx, box_id, node_id, replay) {
            return fragment;
        }
    }
    let mut s = ctx.inline_scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    // An anonymous block is no containing block: percentages look through it.
    let relative_block = if root.kind == BoxKind::AnonymousBlock {
        space.pct_block
    } else {
        definite_block
    };
    let exclusion_block_origin = if establishes_bfc {
        0.0
    } else {
        space.fragmentainer_offset + edges.logical.block_start
    };
    let exclusion_inline_origin = if establishes_bfc {
        0.0
    } else {
        space.bfc_inline_offset + edges.logical.inline_start
    };
    if let Some(source) = ctx.first_line_sources.get(&box_id).cloned() {
        prepare_first_line(
            ctx,
            box_id,
            root.style_id,
            style,
            &child_space,
            &source,
            &mut s,
            inline,
            mode,
            direction,
            root_plaintext,
            relative_block,
            strut_quirks,
            exclusions,
            exclusion_block_origin,
            exclusion_inline_origin,
        );
    } else {
        let key = ContentKey {
            mode,
            quirks: child_space.quirks_mode,
            plaintext: root_plaintext,
            base_rtl: direction == Direction::Rtl,
            central_baseline: s.central_baseline,
            ruby_keeps_space: child_space.ruby_keeps_space,
            ruby_ends_line: child_space.ruby_ends_line,
            basis: inline.max(0.0),
            relative_block,
            available: Some(inline),
        };
        // Text that no height can bring near the screen keeps no lines here, so its record can
        // stand in for shaping it. Anything beside a float needs lines from emit.
        let far = !space.keeps_inline_block(space.abs_block_y, f32::INFINITY);
        let restored = far
            && !strut_quirks
            && exclusions.is_empty()
            && ctx
                .cache
                .line_records
                .restore(box_id, &key, inline, style.white_space, &mut s);
        if !restored {
            prepare(ctx, box_id, &child_space, key, &mut s, far);
        }
    }
    let (mut advance, mut advance_end) = (0.0f32, 0usize);
    let mut has_atomic_or_oof = false;
    for idx in 0..s.items.len() {
        let item = s.items[idx];
        if matches!(
            item,
            Item::Atomic(_) | Item::Oof(..) | Item::OofBlock(..) | Item::Float(_)
        ) {
            has_atomic_or_oof = true;
            continue;
        }
        let (id, owner, base, bidi_offset, (offset_x, offset_y), is_float) = match item {
            Item::Pending(id, owner, base, bidi_offset, offset) => {
                has_atomic_or_oof = true;
                (id, owner, base, bidi_offset, offset, false)
            }
            Item::PendingFloat(id, x, y) => {
                has_atomic_or_oof = true;
                (id, None, BaselineShift::default(), 0, (x, y), true)
            }
            _ => continue,
        };
        advance = see_tabs(&mut s, advance_end..idx, advance);
        advance_end = idx;
        let ruby = ruby_column_space(ctx, &mut s, id, bidi_offset, advance, &child_space);
        let measure_space = ruby.as_deref().unwrap_or(&child_space);
        let mut atom = Atomic {
            span_owner: owner,
            base,
            bidi_offset,
            level: bidi_level_at(&s.para_bidi, bidi_offset),
            ..atomic_dimensions(ctx, id, measure_space, mode, false)
        };
        if let Some(ruby_node) = ctx.boxes.get(id).filter(|node| node.kind == BoxKind::Ruby) {
            let ruby_style = ctx.boxes.style_by_id(ruby_node.style_id);
            atom.break_after = ruby_break_after(
                &s,
                ruby_mark(&s, atom.bidi_offset),
                LineBreakConfig {
                    word_break: ruby_style.word_break,
                    overflow_wrap: ruby_style.overflow_wrap,
                    line_break: ruby_style.line_break,
                    white_space: ruby_style.white_space,
                    ja_zh_locale: lang_is_ja_zh(ctx.doc, ruby_node.node_id),
                },
            );
        }
        let (child_block_auto, kind, overflow_visible, child_vertical, child_mode, child_dir) =
            ctx.boxes.get(id).map_or(
                (true, BoxKind::Block, true, false, mode, direction),
                |node| {
                    let st = ctx.boxes.style_by_id(node.style_id);
                    let vertical = st.writing_mode.is_vertical();
                    let (block_size, basis) = if vertical {
                        (st.width, child_space.pct_inline)
                    } else {
                        (
                            st.height,
                            if child_space.quirks_mode {
                                child_space.pct_block.or(child_space.fixed_block)
                            } else {
                                child_space.pct_block
                            },
                        )
                    };
                    let block_auto = block_size.fits_content()
                        || (block_size.has_percentage() && basis.is_none());
                    let clips = |mode: OverflowMode| {
                        !matches!(mode, OverflowMode::Visible | OverflowMode::Clip)
                    };
                    (
                        block_auto,
                        node.kind,
                        !clips(st.overflow_x) && !clips(st.overflow_y),
                        vertical,
                        st.writing_mode,
                        st.direction,
                    )
                },
            );
        let is_replaced = kind == BoxKind::Replaced;
        let child_edges = phys_extent(atom.padding, atom.border, child_mode, child_dir);
        let pb_inline_child = child_edges.inline_start + child_edges.inline_end;
        let pb_block_child = child_edges.block_start + child_edges.block_end;
        let child_size = atom.size.to_logical(child_mode);
        let content_inline_child = (child_size.inline - pb_inline_child).max(0.0);
        let content_block_child = (child_size.block - pb_block_child).max(0.0);
        let block_definite = is_replaced || !child_block_auto;
        let mut atom_space = if child_mode != mode || child_dir != direction {
            reproject_space(&child_space, child_mode, child_dir)
        } else {
            child_space.clone()
        };
        atom_space.writing_mode = child_mode;
        atom_space.direction = child_dir;
        // The box's own percentages resolve against the block that holds the line.
        atom_space.pct_inline = if kind == BoxKind::Ruby {
            Some(content_inline_child)
        } else {
            atom_space.pct_inline
        };
        atom_space.fixed_inline = Some(content_inline_child);
        atom_space.fixed_block = None;
        atom_space.available = LogicalSize {
            inline: content_inline_child,
            block: if block_definite {
                content_block_child
            } else {
                0.0
            },
        };
        atom_space.used_inline = Some(content_inline_child);
        atom_space.used_block = if block_definite {
            Some(content_block_child)
        } else {
            None
        };
        atom_space.pct_block = child_space.pct_block;
        atom_space.definite_block = block_definite;
        if !is_replaced {
            atom_space.set_replaced_block(None);
        }
        atom_space.set_annotation_space(0.0);
        atom_space.set_trim_start(false);
        atom_space.set_trim_end(false);
        if let Some(ruby) = &ruby {
            atom_space.set_tab_origin(ruby.tab_origin);
            atom_space.set_ruby_keeps_space(ruby.ruby_keeps_space);
            atom_space.set_ruby_under(ruby.ruby_under);
            atom_space.set_ruby_ends_line(ruby.ruby_ends_line);
        }
        let fragment = ctx.layout_child(id, &atom_space, exclusions);
        ctx.fragments.set_inline_level(fragment, !is_float);
        atom.fragment = Some(fragment);
        if let Some(child) = ctx.fragments.get(fragment) {
            let laid = PhysicalSize {
                width: child.border_rect.width,
                height: child.border_rect.height,
            };
            if laid.width > 0.0 || laid.height > 0.0 {
                atom.size = laid;
                let logical = laid.to_logical(mode);
                atom.inline = logical.inline;
                atom.block = logical.block;
            }
        }
        if kind == BoxKind::Ruby {
            let (start, end) =
                ruby_overhang(ctx, &mut s, idx, id, &atom_space, advance + atom.inline);
            atom.over_end = end;
            apply_ruby_overhang(ctx, fragment, &mut atom, start, end, mode.is_vertical());
            atom.ruby = ctx.fragments.ruby_extents(fragment);
        }
        let probed = ctx.measure_fragment(fragment);
        let contained = ctx.boxes.style(id).is_some_and(BoxStyle::hides_baselines);
        let first_baseline = probed.block_baseline(mode, false);
        let last_baseline = probed.block_baseline(mode, true);
        let under_margin_edge =
            block_baseline(mode, atom.block + atom.margin_after, -atom.margin_before);
        let center_baseline = (atom.block + atom.margin_after - atom.margin_before) * 0.5;
        let orthogonal = child_vertical != mode.is_vertical();
        let line_central = style.uses_central_baseline();
        let fallback = if line_central {
            center_baseline
        } else {
            under_margin_edge
        };
        let is_control = ctx.boxes.get(id).is_some_and(|node| {
            ctx.boxes.meta_of(id, node).is_form_control
                || node
                    .node_id
                    .is_some_and(|n| is_element(ctx, Some(n), "button"))
        });
        // Of the controls with layout containment, only buttons sit on their content box.
        let is_control = is_control && !(contained && is_image_button(ctx, id));
        let block_end = phys_extent(atom.padding, atom.border, mode, style.direction).block_end;
        let content_bottom = atom.block - block_end;
        let empty_control = is_control && !is_replaced && kind == BoxKind::InlineBlock;
        let baseline = if is_replaced {
            let control_style = ctx.boxes.style(id).unwrap_or(style);
            let content_height = (child_size.block - pb_block_child).max(0.0);
            text_input_baseline(
                ctx,
                id,
                atom.border.top + atom.padding.top,
                content_height,
                control_style,
            )
            .unwrap_or(fallback)
        } else if kind == BoxKind::Table {
            first_baseline.or(last_baseline).unwrap_or(fallback)
        } else if kind == BoxKind::InlineBlock {
            if orthogonal || !overflow_visible {
                fallback
            } else {
                let default = if empty_control {
                    content_bottom
                } else {
                    fallback
                };
                let inside = match ctx.fragments.get(fragment) {
                    Some(f) if !contained && f.baseline_in_children() => {
                        let own = last_baseline.filter(|_| is_control);
                        inline_block_baseline(ctx, fragment).or(own)
                    }
                    _ => last_baseline.or(first_baseline),
                };
                inside.unwrap_or(default)
            }
        } else {
            let own = if is_control { content_bottom } else { fallback };
            first_baseline.or(last_baseline).unwrap_or(own)
        };
        // Items may overflow a grid or a flex container, and their baseline with them.
        atom.baseline = if mode.is_vertical() {
            baseline
        } else {
            baseline.max(0.0)
        };
        ctx.fragments.set_padding(fragment, atom.padding);
        ctx.fragments.set_border(fragment, atom.border);
        ctx.fragments.set_margin(fragment, atom.margin);
        atom.offset_x += offset_x;
        atom.offset_y += offset_y;
        if is_float {
            if let Some(child) = ctx.fragments.get_mut(fragment) {
                child.set_float(true);
            }
            let float_style = ctx.boxes.style(id).unwrap_or(style);
            s.items[idx] = Item::Float(u32::try_from(s.floats.len()).unwrap_or(u32::MAX));
            s.refresh_item(idx);
            let size = LogicalSize {
                inline: atom.inline,
                block: atom.block,
            };
            let margin = LogicalEdges {
                inline_start: atom.margin_start,
                inline_end: atom.margin_end,
                block_start: atom.margin_before,
                block_end: atom.margin_after,
            };
            s.floats
                .push(LineFloat::new(size, margin, float_style, direction));
            s.float_atoms.push(atom);
            continue;
        }
        let at = s.push_atomic(atom);
        s.items[idx] = Item::Atomic(at);
        s.refresh_item(idx);
    }
    assign_edge_levels(
        &mut s.items,
        &mut s.edges_pool,
        &s.parts_pool,
        &s.atomics_pool,
        &mut s.edge_stack,
        &mut s.edge_pairs,
    );
    s.refresh_pass_flags(direction == Direction::Rtl);
    let indent = first_line_indent(ctx.boxes, box_id, style, Some(inline));
    let strut_height = strut_line_height(style, &ctx.text.fonts);
    let first_line_style = s
        .first_line
        .as_ref()
        .map(|line| style_by_id(ctx.boxes, &s.dom_styles, line.pseudo_style).clone());
    let (mut trim_start, mut trim_end) = crate::fc::text_box::asks(style, space);
    if crate::fc::text_box::ignores(ctx, box_id)
        || crate::fc::text_box::placeholder_line(ctx.boxes, box_id)
    {
        trim_start = false;
        trim_end = false;
    }
    let plan_input = PlanInput {
        items: &s.items,
        parts_pool: &s.parts_pool,
        atomics: &s.atomics_pool,
        edges: &s.edges_pool,
        advances: &s.item_advances,
        flags: &s.item_flags,
        clone_start: &s.clone_start,
        clone_end: &s.clone_end,
        fonts: &ctx.text.fonts,
        style,
        inline,
        block_origin: exclusion_block_origin,
        exclusion_inline_origin,
        indent,
        strut_height,
        first_line_style: first_line_style.as_ref(),
        wrap: style.white_space.allows_wrap(),
        quirks: strut_quirks,
        para_base: &s.para_base,
        // The padding above the first line is free for its annotations wherever the box is.
        annotation_space: space
            .annotation_space
            .max(edges.logical.block_start - edges.border_logical.block_start),
        track_ruby: ctx.boxes.has_ruby(),
        holds_annotations: space.fragmentainer_block_size.is_some() || space.span_inline.is_some(),
        line_ends: &[],
        trim_start,
    };
    let mut cleared_block = make_plans(
        plan_input,
        &mut s.alignment,
        &mut s.floats,
        exclusions,
        &mut s.plans,
    );
    wrap_style::apply(
        plan_input,
        &mut s.alignment,
        &mut s.floats,
        exclusions,
        &mut s.plans,
    );
    spacing_trim::restore_line_breaks(&mut s);
    if !s.rubies.is_empty() {
        ruby_lines::finish_ruby_lines(ctx, &mut s, style, &child_space);
    }
    if clamp(&mut s.plans, style.line_clamp()) {
        cleared_block = 0.0;
    }
    let mut end_trim = 0.0;
    if trim_end {
        if let Some((index, plan)) = s
            .plans
            .iter()
            .enumerate()
            .rev()
            .find(|(_, plan)| plan.visible && !plan.hidden)
        {
            let is_first = s.plans[..index]
                .iter()
                .all(|plan| !(plan.visible && !plan.hidden));
            let holder = if is_first {
                first_line_style.as_ref().unwrap_or(style)
            } else {
                style
            };
            end_trim = crate::fc::text_box::line_trim(
                &ctx.text.fonts,
                holder,
                plan.ascent,
                plan.descent,
                false,
                true,
            );
        }
    }
    let mut marker_block = make_room_for_marker(ctx, box_id, &mut s, style);
    let marker_only = marker_block > 0.0;
    if marker_only {
        if let Some(marker) = ctx.line_marker(box_id) {
            let (start, end) =
                crate::fc::text_box::marker_line_trims(ctx, marker, style, trim_start, trim_end);
            marker_block -= start + end;
        }
    }
    let marker_block = if marker_only {
        marker_block
    } else {
        marker_block - end_trim
    };
    let padding_end = edges.logical.block_end - edges.border_logical.block_end;
    let raw_lines_end = lines_end(&s.plans, padding_end);
    let cleared_block = if cleared_block > raw_lines_end + 1e-4 {
        cleared_block
    } else {
        0.0
    };
    let lines_extent = (raw_lines_end - end_trim)
        .max(marker_block)
        .max(cleared_block);
    let auto_content =
        lines_extent.max(root_block_size(style, space, pb_block, mode, block_sizing));
    let ratio_auto_min = if style.min_height().is_auto_sizing()
        && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip)
    {
        auto_content
    } else {
        0.0
    };
    let auto_content = if establishes_bfc && !s.floats.is_empty() {
        auto_content.max(exclusions.max_float_block_end())
    } else {
        auto_content
    };
    let calc_auto_height = |content: f32| {
        style
            .height
            .calc_size_auto(content, pb_block, block_sizing, block_basis)
    };
    let mut content_block = if style.height.is_auto_sizing() {
        ratio_derived_block.map_or_else(
            || {
                let auto = calc_auto_height(auto_content);
                let content_block = space
                    .used_block
                    .map_or(auto.max(min_h).min(max_h).max(0.0), |used| used.max(0.0));
                definite_block.map_or(content_block, |block| block.max(0.0))
            },
            |derived| {
                calc_auto_height(derived.max(ratio_auto_min))
                    .max(min_h)
                    .min(max_h)
                    .max(0.0)
            },
        )
    } else {
        let content_block = space
            .used_block
            .map_or(auto_content.max(min_h).min(max_h).max(0.0), |used| {
                used.max(0.0)
            });
        let content_block = definite_block.map_or(content_block, |block| block.max(0.0));
        // The height of a cell never cuts its content.
        if root.kind == BoxKind::TableCell && space.used_block.is_none() {
            content_block.max(lines_extent).min(max_h)
        } else {
            content_block
        }
    };
    if style.has_size_containment() && style.height.is_auto_sizing() {
        content_block = style
            .contain_intrinsic_block(mode)
            .max(min_h)
            .min(max_h)
            .max(0.0);
    }
    if let Some(fill) = quirks_fill_block(
        ctx,
        node_id,
        style,
        space,
        vertical,
        &edges,
        pb_block,
        definite_block,
    ) {
        content_block = content_block.max(fill);
    }
    let border_block = content_block + pb_block;
    // `align-content` moves the lines and floats together. Only their positions use this edge.
    let own_floats = if establishes_bfc && !s.floats.is_empty() {
        exclusions.max_float_block_end()
    } else {
        0.0
    };
    edges.logical.block_start +=
        align_content_shift(style, content_block - lines_extent.max(own_floats));
    let size = LogicalSize {
        inline: border_inline,
        block: border_block,
    }
    .to_physical(mode);
    style.resolve_deferred_transform(size.width, size.height);
    let container = PhysicalSize {
        width: size.width,
        height: size.height,
    };
    let own_band = (exclusion_inline_origin, exclusion_inline_origin + inline);
    let float_band = exclusions.available_band(exclusion_block_origin, border_block, own_band);
    let has_float_exclusion =
        float_band.0 > own_band.0 + FIT_SLACK || float_band.1 < own_band.1 - FIT_SLACK;
    // A floated letter stays shaped wherever it is, as the text beside its exclusion does.
    // Reshaping either one alone would lose the width that the float shrank to.
    let is_floated_letter = s
        .text_pieces
        .iter()
        .any(|piece| piece.letter_box == Some(box_id));
    let needs_float = has_float_exclusion || is_floated_letter || !s.floats.is_empty();
    // A positioned box in an element that blocks split is placed by the lines of its pieces.
    let is_split_piece = ctx.boxes.has_split_inlines() && s.items.iter().any(|item| {
        matches!(item, Item::Edge(index) if s.edges_pool.get(*index as usize).is_some_and(|edge| edge.node_id.is_some_and(|node| ctx.boxes.is_split_inline(node))))
    });
    let needs_lines = needs_float || is_split_piece;
    let retain_lines = needs_lines || space.keeps_inline_block(space.abs_block_y, border_block);
    let synthetic_offset = if root.node_id.is_none() {
        style
            .rare
            .as_ref()
            .and_then(|rare| rare.transform)
            .map_or((0.0, 0.0), |m| {
                if m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 {
                    (m[4], m[5])
                } else {
                    (0.0, 0.0)
                }
            })
    } else {
        (0.0, 0.0)
    };
    let mut scroll = container;
    let mut ink = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: size.width,
        height: size.height,
    };
    let mut first_baseline = None;
    let mut last_baseline = None;
    let mut visible_line_count = 0u32;
    let mut evicted_pieces: Vec<FragmentId> = Vec::new();
    let (has_inline_edge, has_stand_in_edge) = (s.has_inline_edges, s.has_stand_in_edge);
    if !retain_lines && !has_atomic_or_oof {
        let (mut first_plan, mut last_plan) = (None, None);
        for plan in &s.plans {
            if plan.hidden {
                continue;
            }
            if plan.visible || has_inline_edge {
                extend_scroll_for_plan(&mut scroll, *plan, style, edges, container, plan.height);
            }
            if !plan.visible {
                continue;
            }
            visible_line_count = visible_line_count.saturating_add(1);
            if first_plan.is_none() {
                first_plan = Some(*plan);
            }
            last_plan = Some(*plan);
            let line_direction = if plan.base_rtl {
                Direction::Rtl
            } else {
                Direction::Ltr
            };
            let rect = logical_rect(
                edges.logical.inline_start + plan.band.0,
                edges.logical.block_start + plan.block + synthetic_offset.1,
                plan.band.1 - plan.band.0,
                plan.height,
                container,
                style.writing_mode,
                line_direction,
            );
            ink = union_rect(ink, rect);
        }
        if let Some(first) = first_plan {
            let first_value = plan_baseline(style, edges, first);
            first_baseline = Some(first_value);
            let last = last_plan.expect("last visible plan exists with first");
            let same =
                last.start == first.start && last.end == first.end && last.block == first.block;
            last_baseline = Some(if same {
                first_value
            } else {
                plan_baseline(style, edges, last)
            });
        }
        let render = if has_stand_in_edge {
            stand_in_plans(&s)
        } else {
            Vec::new()
        };
        if has_inline_edge {
            note_plain_spans(&mut s, style.writing_mode, &render);
        }
        for pi in 0..s.plans.len() {
            if !render.get(pi).copied().unwrap_or(false) {
                continue;
            }
            let plan = s.plans[pi];
            let line = render_line(
                ctx,
                &mut s,
                LineRenderInput {
                    plan,
                    style,
                    edges,
                    container,
                    height: plan.height,
                    quirks: strut_quirks,
                    retain_lines: false,
                    offset: synthetic_offset,
                },
                &mut scroll,
            );
            if line.is_some() {
                keep_inline_pieces(ctx, box_id, &s.line_items, &mut evicted_pieces);
            }
        }
    } else {
        let plan_count = s.plans.len();
        for pi in 0..plan_count {
            let plan = s.plans[pi];
            let line = render_line(
                ctx,
                &mut s,
                LineRenderInput {
                    plan,
                    style,
                    edges,
                    container,
                    height: plan.height,
                    quirks: strut_quirks,
                    retain_lines,
                    offset: synthetic_offset,
                },
                &mut scroll,
            );
            if let Some(line) = line {
                if !plan.hidden {
                    ink = union_rect(ink, line.rect);
                    let block_ascent =
                        block_baseline(style.writing_mode, line.ascent, line.descent);
                    let bl =
                        edges.logical.block_start + plan.block + synthetic_offset.1 + block_ascent;
                    first_baseline = first_baseline.or(Some(bl));
                    last_baseline = Some(bl);
                    visible_line_count = visible_line_count.saturating_add(1);
                }
                if retain_lines {
                    s.lines.push(line);
                } else {
                    keep_inline_pieces(ctx, box_id, &s.line_items, &mut evicted_pieces);
                }
            }
        }
    }
    place_line_floats(ctx, &mut s, style, edges, container, &mut scroll);
    for &child in &s.children {
        let Some(child_frag) = ctx.fragments.get(child) else {
            continue;
        };
        let border = child_frag.border_rect;
        let local = child_frag.ink_overflow(ctx.fragments);
        let ink_parent = if local == border {
            border
        } else {
            PhysicalRect {
                x: border.x + local.x,
                y: border.y + local.y,
                width: local.width,
                height: local.height,
            }
        };
        ink = union_rect(ink, ink_parent);
    }
    let mut text_count = 0;
    if !retain_lines {
        // No line names these texts, and an edit or a caret still has to find where they are.
        let mut last = None;
        for index in 0..s.parts_pool.len() {
            if let Some(node) = s.parts_pool[index].node_id {
                mark_seen(&mut s, node);
                text_count += u32::from(last.replace(node) != Some(node));
            }
        }
    }
    let payload = if retain_lines {
        let (start, len) = ctx.fragments.push_lines(s.lines.iter().copied());
        FragmentPayload::LineRange { start, len }
    } else {
        FragmentPayload::EvictedInline {
            line_count: visible_line_count,
        }
    };
    let mut rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: size.width,
        height: size.height,
    };
    if is_root_box {
        let containing = if space.writing_mode.is_vertical() {
            PhysicalSize {
                width: space.available.block,
                height: space.available.inline,
            }
        } else {
            PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            }
        };
        let margins = edges.margin_logical;
        let placed = logical_place(
            containing,
            (0.0, 0.0),
            mode,
            direction,
            margins.inline_start,
            margins.block_start,
            border_inline,
            border_block,
        );
        rect.x = placed.x;
        rect.y = placed.y;
    }
    let stacking = ctx.creates_stacking_context(box_id);
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect)
            .padding(edges.padding)
            .border(edges.border)
            .margin(edges.margin)
            .scroll_overflow(scroll)
            .baselines(first_baseline, last_baseline)
            .z_index(style.z_index())
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
            .ink_overflow(ink)
            .clips_overflow(
                crate::fc::clips_own_overflow(ctx, box_id, style) || style.clips_paint_contain(),
            )
            .payload(payload),
    );
    if let Some(fragment) = ctx.fragments.get_mut(fragment) {
        fragment.set_evicted_text_count(text_count);
    }
    // Text with lines can lose them later, once it is far from the screen. Who asks for all rows
    // needs the lines wherever they are, and so does text that a float narrows.
    let can_lose_lines = !needs_lines && space.keep_inline_band.0 > f32::NEG_INFINITY;
    if can_lose_lines {
        let ends = s
            .plans
            .iter()
            .filter(|plan| plan.visible && !plan.hidden)
            .map(|plan| plan.block + plan.height);
        let content_end = edges.logical.block_start + ends.fold(0.0, f32::max) - end_trim;
        let lines_end = if retain_lines { 0.0 } else { content_end };
        ctx.fragments
            .keep_evicted_layout(fragment, space, lines_end);
        if !retain_lines && (ctx.columns_depth > 0 || ctx.column_trial.is_some()) {
            let top = edges.logical.block_start + synthetic_offset.1;
            let lines = s
                .plans
                .iter()
                .filter(|plan| plan.visible && !plan.hidden)
                .map(|plan| {
                    let block = top + plan.block;
                    let height = (plan.ascent + plan.descent).max(plan.height);
                    let rect = logical_rect(
                        edges.logical.inline_start,
                        block,
                        0.0,
                        height,
                        container,
                        style.writing_mode,
                        Direction::Ltr,
                    );
                    let (start, size) = if style.writing_mode.is_vertical() {
                        (rect.x, rect.width)
                    } else {
                        (rect.y, rect.height)
                    };
                    let baseline =
                        start + block_baseline(style.writing_mode, plan.ascent, plan.descent);
                    EvictedLine {
                        start,
                        end: start + size,
                        baseline,
                    }
                })
                .collect();
            ctx.fragments.set_evicted_lines(fragment, lines);
        }
    }
    ctx.fragments.set_children(fragment, &s.children);
    for &piece in &evicted_pieces {
        if let Some(piece_fragment) = ctx.fragments.get_mut(piece) {
            piece_fragment.parent = Some(fragment);
        }
        ctx.fragments.marks_above(piece);
    }
    if !evicted_pieces.is_empty() {
        ctx.fragments.mark_stand_in_parent(fragment);
    }
    if ctx.boxes.has_ruby() {
        if let Some(gap) = s
            .plans
            .iter()
            .rev()
            .find(|plan| plan.visible && !plan.hidden)
            .map(|plan| plan.bottom_gap)
        {
            ctx.fragments.set_inline_bottom_gap(fragment, gap.max(0.0));
        }
    }
    for node in s.seen_nodes.iter().copied() {
        if is_floated_letter {
            ctx.fragments.register_letter_node(node, fragment);
        } else {
            ctx.fragments.register_inline_node(node, fragment);
        }
        if ctx.boxes.is_split_inline(node) {
            ctx.fragments.register_split_part(node, fragment);
        }
    }
    ctx.fragments.note_wide_spans(&s.wide_spans);
    let cb = ctx.fragments.get(fragment).map_or(rect, |f| {
        let b = f.border(ctx.fragments);
        let p = f.padding_rect(ctx.fragments);
        PhysicalRect {
            x: b.left,
            y: b.top,
            width: p.width,
            height: p.height,
        }
    });
    let viewport = ctx.doc.map_or(
        PhysicalSize {
            width: space.available.inline,
            height: space.available.block,
        },
        |d| {
            let v = d.viewport();
            PhysicalSize {
                width: v.width,
                height: v.height,
            }
        },
    );
    let mut local_oofs = Vec::new();
    for &(id, static_pos, fixed, owner) in &s.oofs {
        let candidate = OofCandidate::new(id, static_pos, fixed);
        // Blocks split that element, so the block around its pieces resolves this box.
        let owner = owner.filter(|&owner| !ctx.boxes.is_split_inline(owner));
        let span_rect = owner
            .and_then(|owner| relative_cb_rect(s.relative_owners.get(&owner)?, direction, mode));
        let Some(span_rect) = span_rect else {
            ctx.oof_candidates.push(candidate);
            continue;
        };
        local_oofs.push(OofCandidate {
            is_fixed: false,
            ..candidate.with_containing_rect(box_id, span_rect)
        });
    }
    if !local_oofs.is_empty() {
        crate::fc::replaced_oof::layout_oof_candidates(ctx, fragment, cb, viewport, local_oofs);
    }
    if style.position == PositionKind::Sticky {
        let cb_frag = ctx.ancestor_fragment(box_id);
        let scroll_frag = ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(
            ctx,
            fragment,
            style,
            cb,
            cb_frag,
            scroll_frag,
        );
    }
    s.trim_large();
    ctx.inline_scratch = Some(s);
    fragment
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragment paint entry: backgrounds, borders, outlines and column rules.
use sand::computed::bg_filters::BgImage;
use sand::computed::{BorderCollapse, DisplayMode, StyleId, StylePool};
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{Direction, PhysicalPoint, PhysicalRect, WritingMode};
use wave_layout::view::{LayoutView, Piece, Rounded, StyleOwner};

use crate::backgrounds_text;
use crate::border_image;
use crate::borders_shadows;
use crate::display_list::clip_shape_for_radii;
use crate::fieldset;
use crate::markers::{content_image_layer, marker_image_layer};
use crate::replaced::paint_replaced_content;
use crate::sand_style;
use crate::selected_text;
use crate::sink::{ClipShape, PaintGlyph, PaintPartKind, PaintResourceProvider, PaintSink, Rgba8};
use crate::stacking;
use crate::tables::{
    has_collapsed_table_ancestor, paint_backgrounds_clipped_to_cells,
    paint_table_column_backgrounds,
};
use crate::text_field;
use crate::{elliptical_radii_xy, local_to_abs};

#[allow(clippy::too_many_arguments)]
fn column_rule_rect(
    content_abs: PhysicalRect,
    offset: f32,
    rule_width: f32,
    vertical: bool,
    reversed: bool,
) -> PhysicalRect {
    if vertical {
        let center = if reversed {
            content_abs.y + content_abs.height - offset
        } else {
            content_abs.y + offset
        };
        PhysicalRect {
            x: content_abs.x,
            y: center - rule_width * 0.5,
            width: content_abs.width,
            height: rule_width,
        }
    } else {
        let center = if reversed {
            content_abs.x + content_abs.width - offset
        } else {
            content_abs.x + offset
        };
        PhysicalRect {
            x: center - rule_width * 0.5,
            y: content_abs.y,
            width: rule_width,
            height: content_abs.height,
        }
    }
}

/// How far the content of a box has scrolled in it. The page's own scroll is applied elsewhere.
fn content_scroll(
    view: LayoutView,
    fragment: Piece,
    scroll: &wave_layout::query::ScrollState,
) -> PhysicalPoint {
    if view.clips_overflow(fragment) && view.root_piece() != Some(fragment) {
        view.scroll_offset_in(scroll, fragment)
    } else {
        PhysicalPoint::default()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_fragment_entry<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    fragment: Piece,
    entry: &stacking::PaintEntry,
    viewport_clip: PhysicalRect,
    scroll: &wave_layout::query::ScrollState,
    style: Option<&style::properties::ComputedValues>,
    pseudo_origin: Option<NodeId>,
    propagated_node: Option<NodeId>,
    resources: Option<&dyn PaintResourceProvider>,
    selection: Option<&selected_text::SelectedTexts>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    line_scratch: &mut backgrounds_text::LineScratch,
) {
    let node = view.node(fragment);
    let style_id = view.style_owner(fragment).and_then(|owner| match owner {
        StyleOwner::Node(node) => doc.style_id(node),
        StyleOwner::Pseudo(box_id) => {
            sand_style::box_styles::pseudo_box_in(doc, resources, box_id).map(|pseudo| pseudo.style)
        }
    });
    let hidden = {
        let styles = doc.styles();
        let pool = &styles.pool;
        view.visibility_hidden(fragment)
            || style_id.is_some_and(|sid| sand_style::replaced::visibility_hidden(pool, sid))
    };
    if entry.phase == stacking::PaintPhase::ForegroundAndLines {
        if view.has_lines(fragment) || view.lines(fragment).next().is_some() {
            let text_color = {
                let styles = doc.styles();
                let pool = &styles.pool;
                style_id.map_or(Rgba8::BLACK, |sid| {
                    sand_style::resolve_color(pool, sid, sand_style::current_color(pool, sid))
                })
            };
            let scrolled = content_scroll(view, fragment, scroll);
            let ctx = backgrounds_text::LinePaintContext {
                doc: Some(doc),
                frag_node: node,
                abs_origin: PhysicalPoint {
                    x: entry.abs_origin.x - scrolled.x,
                    y: entry.abs_origin.y - scrolled.y,
                },
                scrolled,
                text_color,
                opacity: 1.0,
                decoration: None,
                viewport_clip,
                provider: resources,
                fragment_hidden: hidden,
                inline_piece_totals: backgrounds_text::InlinePieceTotals::default(),
                selection,
            };
            backgrounds_text::paint_line_boxes_with_scratch(
                sink,
                view,
                fragment,
                &ctx,
                glyph_scratch,
                line_scratch,
            );
        }
        return;
    }
    if hidden {
        return;
    }
    let styles = doc.styles();
    let pool = &styles.pool;
    let box_id = view.box_id(fragment);
    let Some(Rounded(border_rect)) = view.border_box(fragment) else {
        return;
    };
    let Some(edges) = view.edges(fragment) else {
        return;
    };
    let needs_same_box_child = view.is_sticky(fragment)
        || (view.is_table_part(fragment)
            && style_id.is_none_or(|sid| {
                matches!(
                    pool.get(sid).display,
                    DisplayMode::Table | DisplayMode::InlineTable
                )
            }));
    let grid_child_id = if needs_same_box_child
        && matches!(
            entry.phase,
            stacking::PaintPhase::BackgroundAndBorders
                | stacking::PaintPhase::Floats
                | stacking::PaintPhase::Positioned
        ) {
        box_id.and_then(|box_id| {
            view.children(fragment)
                .find(|&child| view.box_id(child) == Some(box_id) && view.node(child).is_none())
        })
    } else {
        None
    };
    let grid_child = grid_child_id.and_then(|child| {
        let Rounded(border) = view.border_box(child)?;
        let edges = view.edges(child)?;
        Some((child, border, edges))
    });
    let paint_origin = match grid_child {
        Some((_, border, _)) => PhysicalPoint {
            x: entry.abs_origin.x + border.x,
            y: entry.abs_origin.y + border.y,
        },
        None => entry.abs_origin,
    };
    let paint_border_rect = grid_child.map_or(border_rect, |(_, border, _)| border);
    let bounds = PhysicalRect {
        x: paint_origin.x,
        y: paint_origin.y,
        width: paint_border_rect.width,
        height: paint_border_rect.height,
    }
    .pixel_snapped();
    let border_widths = grid_child.map_or(edges.border, |(_, _, edges)| edges.border);
    let padding_widths = grid_child.map_or(edges.padding, |(_, _, edges)| edges.padding);
    let full_bounds = bounds;
    if entry.phase == stacking::PaintPhase::Outline {
        paint_outline_entry(sink, pool, style_id, node, full_bounds);
        return;
    }
    let piece = fragment;
    let geometry_piece = grid_child.map_or(fragment, |(child, _, _)| child);
    let fieldset_paint = fieldset::fieldset_paint(doc, view, piece, full_bounds);
    let bounds = fieldset_paint
        .as_ref()
        .map_or(full_bounds, |paint| paint.bounds);
    let fieldset_gap = fieldset_paint.as_ref().map(|paint| paint.gap);
    let radii = style_id.map_or([borders_shadows::CornerRadius::ZERO; 4], |sid| {
        sand_style::borders::border_radii(pool, sid, bounds)
    });
    let suppress_empty_table = style_id.is_some_and(|sid| {
        let collapsed = matches!(pool.get(sid).display, DisplayMode::TableCell)
            && has_collapsed_table_ancestor(view, doc, fragment);
        sand_style::tables::should_suppress_empty_table_part(
            doc, view, piece, &styles, sid, collapsed,
        )
    });
    let has_shadows = !suppress_empty_table
        && style_id.is_some_and(|sid| sand_style::replaced::has_box_shadow(pool, sid));
    let shadows = if has_shadows {
        style_id.map_or_else(Vec::new, |sid| {
            sand_style::borders::extract_box_shadows(pool, sid, bounds, radii)
        })
    } else {
        Vec::new()
    };
    let (circular_radii, corner_shapes) = if has_shadows {
        (
            borders_shadows::shadow_radii(radii),
            style_id.map_or([borders_shadows::CornerShape::Round; 4], |sid| {
                sand_style::borders::border_corner_shapes(pool, sid)
            }),
        )
    } else {
        ([0.0; 4], [borders_shadows::CornerShape::Round; 4])
    };
    let is_canvas_source = node.is_some() && node == propagated_node;
    if shadows.iter().any(|shadow| !shadow.inset) {
        let outset_shadow_clip = if style_id.is_some_and(|sid| {
            !is_canvas_source
                && pool.paint(pool.get(sid).paint).opacity >= 1.0
                && sand_style::backgrounds::background_covers_border_box(pool, sid)
        }) && corner_shapes
            .iter()
            .all(|shape| *shape == borders_shadows::CornerShape::Round)
        {
            borders_shadows::OutsetShadowClip::Unclipped
        } else {
            borders_shadows::OutsetShadowClip::ToBorderShape
        };
        borders_shadows::paint_box_shadows(
            sink,
            bounds,
            circular_radii,
            corner_shapes,
            &shadows,
            Some(false),
            None,
            outset_shadow_clip,
        );
    }
    if let Some(sid) = style_id
        .filter(|&sid| !suppress_empty_table && sand_style::backgrounds::has_background(pool, sid))
    {
        if !is_canvas_source {
            let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
                return;
            };
            let Some(Rounded(content_local)) = view.content_box(geometry_piece) else {
                return;
            };
            let padding_abs = local_to_abs(padding_local, paint_border_rect, paint_origin);
            let content_abs = local_to_abs(content_local, paint_border_rect, paint_origin);
            let paint = pool.paint(pool.get(sid).paint);
            let images = &pool.effects(paint.effects).background_images;
            let plain_images =
                images.is_empty() || (images.len() == 1 && matches!(images[0], BgImage::None));
            let is_table_part = matches!(
                pool.get(sid).display,
                DisplayMode::TableRow
                    | DisplayMode::TableRowGroup
                    | DisplayMode::TableHeaderGroup
                    | DisplayMode::TableFooterGroup
            ) && matches!(
                pool.rare_layout(pool.get(sid).rare_layout).border_collapse,
                BorderCollapse::Separate
            );
            if plain_images
                && !is_table_part
                && !sand_style::backgrounds::has_background_clip_text(pool, sid)
            {
                if let Some(layer) = sand_style::backgrounds::solid_background_layer(
                    pool,
                    sid,
                    bounds,
                    padding_abs,
                    content_abs,
                    radii,
                    border_widths,
                    padding_widths,
                ) {
                    backgrounds_text::paint_backgrounds(
                        sink,
                        node,
                        bounds,
                        radii,
                        viewport_clip,
                        std::slice::from_ref(&layer),
                    );
                }
            } else {
                let layers = sand_style::backgrounds::extract_background_layers_with_viewport(
                    pool,
                    sid,
                    node.or(pseudo_origin),
                    bounds,
                    padding_abs,
                    content_abs,
                    radii,
                    border_widths,
                    padding_widths,
                    resources,
                    Some(viewport_clip),
                );
                if !layers.is_empty() {
                    paint_background_layers(
                        sink,
                        doc,
                        view,
                        piece,
                        node,
                        bounds,
                        radii,
                        viewport_clip,
                        &layers,
                        is_table_part,
                        paint_origin,
                    );
                }
            }
        }
    }
    if let Some(sid) = style_id {
        if matches!(
            entry.phase,
            stacking::PaintPhase::BackgroundAndBorders
                | stacking::PaintPhase::Floats
                | stacking::PaintPhase::Positioned
        ) && sand_style::tables::is_table_style(pool, sid)
        {
            if let Some(node) = node.filter(|node| Some(*node) != propagated_node) {
                let grid_piece = grid_child_id.unwrap_or(fragment);
                paint_table_column_backgrounds(
                    sink,
                    doc,
                    view,
                    node,
                    grid_piece,
                    paint_origin,
                    viewport_clip,
                    resources,
                );
            }
        }
    }
    if shadows.iter().any(|shadow| shadow.inset) {
        let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
            return;
        };
        let padding_abs = local_to_abs(padding_local, paint_border_rect, paint_origin);
        let padding_radii = style_id.map_or([borders_shadows::CornerRadius::ZERO; 4], |sid| {
            sand_style::borders::padding_clip_elliptical_radii(pool, sid, bounds)
        });
        let padding_circular = borders_shadows::shadow_radii(padding_radii);
        let radii_xy = Some(elliptical_radii_xy(padding_radii));
        borders_shadows::paint_box_shadows(
            sink,
            padding_abs,
            padding_circular,
            corner_shapes,
            &shadows,
            Some(true),
            radii_xy,
            borders_shadows::OutsetShadowClip::ToBorderShape,
        );
    }
    let grid_piece = grid_child_id.unwrap_or(fragment);
    if let Some(sid) = style_id {
        if sand_style::tables::is_collapsed_table_style(pool, sid) {
            if let Some(node) = node {
                borders_shadows::paint_collapsed_table_borders(
                    sink,
                    doc,
                    view,
                    Some(node),
                    grid_piece,
                    paint_origin,
                    viewport_clip,
                );
            }
        } else {
            let has_border = border_widths.top > 0.0
                || border_widths.right > 0.0
                || border_widths.bottom > 0.0
                || border_widths.left > 0.0;
            let collapsed_cell = sand_style::tables::is_collapsed_border_cell_style(pool, sid)
                && has_collapsed_table_ancestor(view, doc, fragment);
            let borderless_part = sand_style::tables::is_separated_borderless_table_part(pool, sid);
            let border_image_painted = if sand_style::masks::has_border_image_source(pool, sid)
                && !collapsed_cell
                && !suppress_empty_table
                && !borderless_part
            {
                if let Some(node) = node {
                    sink.begin_part(node, PaintPartKind::Border);
                }
                let painted = sand_style::masks::extract_border_image(
                    pool,
                    sid,
                    node.or(pseudo_origin),
                    bounds,
                    border_widths,
                    resources,
                )
                .is_some_and(|spec| {
                    border_image::paint_border_image_spec(sink, &spec);
                    true
                });
                if node.is_some() {
                    sink.end_part();
                }
                painted
            } else {
                false
            };
            if !border_image_painted
                && has_border
                && !collapsed_cell
                && !suppress_empty_table
                && !borderless_part
            {
                let spec =
                    sand_style::borders::extract_border_spec(pool, sid, border_widths, bounds);
                if let Some(node) = node {
                    sink.begin_part(node, PaintPartKind::Border);
                }
                let gap = fieldset_gap.filter(|gap| gap.width > 0.0 && gap.height > 0.0);
                if let Some(gap) = gap {
                    let x0 = bounds.x.min(gap.x);
                    let y0 = bounds.y.min(gap.y);
                    let x1 = (bounds.x + bounds.width).max(gap.x + gap.width);
                    let y1 = (bounds.y + bounds.height).max(gap.y + gap.height);
                    let area_rect = PhysicalRect {
                        x: x0,
                        y: y0,
                        width: x1 - x0,
                        height: y1 - y0,
                    };
                    let mut area = borders_shadows::build_contour_path_elliptical(
                        area_rect,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        borders_shadows::CornerShape::Round,
                    );
                    let hole = borders_shadows::build_contour_path_elliptical(
                        gap,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        borders_shadows::CornerShape::Round,
                    );
                    area.extend(hole.reverse_subpaths().elements().iter().copied());
                    sink.push_clip(ClipShape::Path(area));
                    borders_shadows::paint_borders(sink, bounds, &spec);
                    sink.pop_clip();
                } else {
                    borders_shadows::paint_borders(sink, bounds, &spec);
                }
                if node.is_some() {
                    sink.end_part();
                }
            }
        }
    } else if borders_shadows::is_anonymous_collapsed_table_root(doc, view, piece) {
        borders_shadows::paint_collapsed_table_borders(
            sink,
            doc,
            view,
            None,
            grid_piece,
            paint_origin,
            viewport_clip,
        );
    }
    if !paint_column_rules(
        sink,
        view,
        pool,
        style_id,
        fragment,
        geometry_piece,
        paint_border_rect,
        border_rect,
        paint_origin,
        scroll,
    ) {
        return;
    }
    drop(styles);
    let extra_layer = box_id.and_then(|box_id| {
        marker_image_layer(doc, node, box_id, bounds, resources)
            .or_else(|| content_image_layer(box_id, bounds, resources))
    });
    if let Some(layer) = extra_layer {
        backgrounds_text::paint_backgrounds(sink, None, bounds, radii, viewport_clip, &[layer]);
    }
    let text = view.field_text(fragment);
    if let Some((node, text)) = node.zip(text) {
        let field = text_field::TextField {
            doc,
            node,
            style,
            text,
            view,
            piece,
            abs_origin: entry.abs_origin,
            scroll: view.scroll_offset_in(scroll, fragment),
            bounds,
            provider: resources,
        };
        field.paint(sink);
        return;
    }
    paint_replaced_content(
        sink,
        doc,
        view,
        fragment,
        entry.abs_origin,
        bounds,
        style,
        resources,
    );
}

#[cold]
#[inline(never)]
fn paint_outline_entry<S: PaintSink>(
    sink: &mut S,
    pool: &StylePool,
    style_id: Option<StyleId>,
    node: Option<NodeId>,
    bounds: PhysicalRect,
) {
    let Some((sid, outline)) = style_id.and_then(|sid| {
        sand_style::borders::extract_outline(pool, sid).map(|outline| (sid, outline))
    }) else {
        return;
    };
    let radii = sand_style::borders::border_radii(pool, sid, bounds);
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Outline);
    }
    borders_shadows::paint_outline(
        sink,
        bounds,
        radii,
        outline.width,
        outline.offset,
        outline.style,
        outline.color,
    );
    if node.is_some() {
        sink.end_part();
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_column_rules<S: PaintSink>(
    sink: &mut S,
    view: LayoutView,
    pool: &StylePool,
    style_id: Option<StyleId>,
    fragment: Piece,
    geometry_piece: Piece,
    paint_border_rect: PhysicalRect,
    border_rect: PhysicalRect,
    paint_origin: PhysicalPoint,
    scroll: &wave_layout::query::ScrollState,
) -> bool {
    let Some(info) = view.column_info(fragment) else {
        return true;
    };
    let Some(sid) = style_id else {
        return true;
    };
    let Some((rule_width, color)) = sand_style::borders::extract_column_rule(pool, sid) else {
        return true;
    };
    let Some(Rounded(content_local)) = view.content_box(geometry_piece) else {
        return false;
    };
    let mut content_abs = local_to_abs(content_local, paint_border_rect, paint_origin);
    let scroll_offset = content_scroll(view, fragment, scroll);
    content_abs.x -= scroll_offset.x;
    content_abs.y -= scroll_offset.y;
    let used = info.used_columns.max(1);
    let (mode, direction) = sand_style::inline_text::inline_axis(pool, sid);
    let vertical = !matches!(mode, WritingMode::HorizontalTb);
    let reversed = matches!(
        (mode, direction),
        (WritingMode::SidewaysLr, Direction::Ltr) | (_, Direction::Rtl)
    );
    // Column rules are content: they follow the box's scroll offset and clip to its
    // own overflow like its children.
    let rule_clip = if view.clips_overflow(fragment) {
        let axes = sand_style::filters_text::overflow_clips_axes(pool, sid);
        let Some(Rounded(padding_local)) = view.padding_box(geometry_piece) else {
            return false;
        };
        let mut rect = local_to_abs(padding_local, paint_border_rect, paint_origin);
        let reach_x = ((!axes.0) as u8) as f32 * 1.0e6;
        let reach_y = ((!axes.1) as u8) as f32 * 1.0e6;
        rect.x -= reach_x;
        rect.width += reach_x * 2.0;
        rect.y -= reach_y;
        rect.height += reach_y * 2.0;
        let radii = sand_style::borders::padding_clip_elliptical_radii(pool, sid, border_rect);
        Some(clip_shape_for_radii(rect, radii))
    } else {
        None
    };
    let clipped = rule_clip.is_some();
    if let Some(clip) = rule_clip {
        sink.push_clip(clip);
    }
    for i in 1..used {
        let offset = i as f32 * (info.width + info.gap) - info.gap * 0.5;
        let rect = column_rule_rect(content_abs, offset, rule_width, vertical, reversed);
        sink.fill_rect(rect.pixel_snapped(), color);
    }
    if clipped {
        sink.pop_clip();
    }
    true
}
#[allow(clippy::too_many_arguments)]
fn paint_background_layers<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[backgrounds_text::BackgroundLayer],
    is_table_part: bool,
    paint_origin: PhysicalPoint,
) {
    let part_cells = if is_table_part {
        borders_shadows::table_part_cell_rects(doc, view, piece)
    } else {
        Vec::new()
    };
    if part_cells.is_empty() {
        backgrounds_text::paint_backgrounds(sink, node, bounds, radii, viewport_clip, layers);
    } else {
        paint_backgrounds_clipped_to_cells(
            sink,
            node,
            bounds,
            radii,
            viewport_clip,
            layers,
            part_cells.into_iter(),
            paint_origin,
        );
    }
}

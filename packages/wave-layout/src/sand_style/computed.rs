// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `getComputedStyle` values read from a Sand computed style. Each helper takes `(pool, style)`
//! where the Stylo twin took `&ComputedValues`; used values that layout decides come from the
//! layout tree and everything else from Sand's serializer.

use std::fmt::Write as _;

use sand::computed::{
    BoxSizing, Content, ContentItem, Direction, DisplayMode, FloatSide, LengthPct, LengthPctAuto,
    PositionKind, StyleId, StylePool, WritingMode,
};
use sand::properties::ext::ExtValue;
use sand::properties::resolve_logical_property;
pub use sand::properties::{
    longhands_for, lookup_property, lookup_shorthand, property_meta, PropertyId, ShorthandId,
};
use wave_dom::{Document, NodeId};

use crate::style_extract::{
    BoxStyle, DisplayMode as WaveDisplayMode, GridLine, GridLineNameList, GridTrackList,
    PositionKind as WavePositionKind, TrackSize,
};
use crate::view::Rounded;
use crate::LayoutEngine;

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const OUTSIDE_INLINE: &[&str] = &[
    "inline",
    "inline-block",
    "inline-flex",
    "inline-grid",
    "inline-table",
    "inline list-item",
    "inline flow-root list-item",
    "ruby",
    "ruby-base",
    "ruby-base-container",
    "ruby-text",
    "ruby-text-container",
    "table-row-group",
    "table-header-group",
    "table-footer-group",
    "table-row",
    "table-cell",
    "table-column",
    "table-column-group",
];

fn display_is_boxless(display: DisplayMode) -> bool {
    matches!(display, DisplayMode::None | DisplayMode::Contents)
}

fn is_vertical(wm: WritingMode) -> bool {
    matches!(
        wm,
        WritingMode::VerticalRl
            | WritingMode::VerticalLr
            | WritingMode::SidewaysRl
            | WritingMode::SidewaysLr
    )
}

fn box_edge(prop: PropertyId, wm: WritingMode, dir: Direction) -> Option<(usize, bool)> {
    let name = property_meta(resolve_logical_property(prop, wm, dir)).name();
    let (rest, margin) = name
        .strip_prefix("margin-")
        .map(|rest| (rest, true))
        .or_else(|| name.strip_prefix("padding-").map(|rest| (rest, false)))?;
    Some((SIDES.iter().position(|&side| side == rest)?, margin))
}

fn inset_side(prop: PropertyId, wm: WritingMode, dir: Direction) -> Option<usize> {
    let name = property_meta(resolve_logical_property(prop, wm, dir)).name();
    SIDES.iter().position(|&side| side == name)
}

fn is_margin_longhand(prop: PropertyId) -> bool {
    box_edge(prop, WritingMode::HorizontalTb, Direction::Ltr).is_some_and(|(_, margin)| margin)
}

fn is_inset_longhand(prop: PropertyId) -> bool {
    inset_side(prop, WritingMode::HorizontalTb, Direction::Ltr).is_some()
}

fn is_size_longhand(prop: PropertyId) -> bool {
    ["width", "height", "inline-size", "block-size"].contains(&property_meta(prop).name())
}

fn is_min_size_longhand(prop: PropertyId) -> bool {
    [
        "min-width",
        "min-height",
        "min-inline-size",
        "min-block-size",
    ]
    .contains(&property_meta(prop).name())
}

fn is_used_box_metric(prop: PropertyId) -> bool {
    is_size_longhand(prop) || box_edge(prop, WritingMode::HorizontalTb, Direction::Ltr).is_some()
}

fn contains_anchor(pool: &StylePool, value: LengthPct) -> bool {
    match value {
        LengthPct::Expr(id) => super::contains_anchor(pool.calc_expr(id)),
        _ => false,
    }
}

fn resolve_lp_px(pool: &StylePool, value: LengthPct, basis: f32) -> Option<f32> {
    let px = match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(pct) => pct / 100.0 * basis,
        LengthPct::Calc { px, pct } => px + pct / 100.0 * basis,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, basis),
    };
    px.is_finite().then_some(px)
}

fn resolve_margin_px(pool: &StylePool, value: LengthPctAuto, basis: f32) -> Option<f32> {
    let lp = match value {
        LengthPctAuto::Px(px) => LengthPct::Px(px),
        LengthPctAuto::Pct(pct) => LengthPct::Pct(pct),
        LengthPctAuto::Calc { px, pct } => LengthPct::Calc { px, pct },
        LengthPctAuto::Expr(id) => LengthPct::Expr(id),
        _ => return None,
    };
    (!contains_anchor(pool, lp))
        .then(|| resolve_lp_px(pool, lp, basis))
        .flatten()
}

fn css_px(value: f32) -> String {
    sand::computed::serialize::fmt_px(value)
}

fn depends_on_basis(pool: &StylePool, value: LengthPct, high: f32) -> bool {
    match value {
        LengthPct::Pct(_) => true,
        LengthPct::Calc { pct, .. } => pct != 0.0,
        LengthPct::Px(_) => false,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, 0.0) != pool.resolve_calc_expr(id, high),
    }
}

fn definite_lp(pool: &StylePool, value: LengthPctAuto) -> Option<LengthPct> {
    let lp = match value {
        LengthPctAuto::Px(px) => LengthPct::Px(px),
        LengthPctAuto::Pct(pct) => LengthPct::Pct(pct),
        LengthPctAuto::Calc { px, pct } => LengthPct::Calc { px, pct },
        LengthPctAuto::Expr(id) => LengthPct::Expr(id),
        _ => return None,
    };
    (!contains_anchor(pool, lp)).then_some(lp)
}

fn definite_bound(pool: &StylePool, value: LengthPctAuto, basis: f32, max: bool) -> Option<f32> {
    if value == LengthPctAuto::Auto {
        return Some(if max { f32::INFINITY } else { 0.0 });
    }
    let lp = definite_lp(pool, value)?;
    resolve_lp_px(pool, lp, basis).map(|px| px.max(0.0))
}
struct ExpandedAxis {
    len: usize,
    before: usize,
    repeated: usize,
    auto_count: usize,
}

/// Resolved `grid-template-columns` or `grid-template-rows` text for `node`.
pub fn grid_template_resolved(
    layout: &LayoutEngine,
    node_id: NodeId,
    columns: bool,
) -> Option<String> {
    let view = layout.view();
    let piece = view.grid_piece(node_id)?;
    let info = view.grid_info(piece)?;
    let boxes = layout.boxes();
    let box_id = view.box_id(piece)?;
    let style = boxes.style(box_id)?;
    let Rounded(border) = view.border_box(piece)?;
    let (list, sizes, extent, start, end, gap) = if columns {
        (
            style.grid_template_columns(),
            &info.col_sizes,
            border.width,
            1,
            3,
            style.column_gap(),
        )
    } else {
        (
            style.grid_template_rows(),
            &info.row_sizes,
            border.height,
            0,
            2,
            style.row_gap(),
        )
    };
    if matches!(list, GridTrackList::Subgrid) {
        return None;
    }
    let padding = style.padding()[start].resolve_or_zero(Some(extent))
        + style.padding()[end].resolve_or_zero(Some(extent));
    let content = (extent - padding - style.border[start] - style.border[end]).max(0.0);
    let gap = gap.resolve(content).max(0.0);
    let mut expanded = expand_axis(list, content, gap)?;
    expanded.len = expanded.len.max(area_extent(style, columns));
    let explicit_len = expanded.len;
    let mut has_items = false;
    let mut least_start = 0isize;
    let index = |line: GridLine| match line {
        GridLine::Line(n) if n > 0 => Some(isize::from(n) - 1),
        GridLine::Line(n) if n < 0 => Some(explicit_len as isize + 1 + isize::from(n)),
        _ => None,
    };
    for child in boxes.children(box_id) {
        let Some(child_style) = boxes.style(child) else {
            continue;
        };
        if matches!(
            child_style.position,
            WavePositionKind::Absolute | WavePositionKind::Fixed
        ) {
            continue;
        }
        has_items = true;
        let (start_line, end_line) = if columns {
            child_style.grid_column()
        } else {
            child_style.grid_row()
        };
        let start = index(start_line)
            .or_else(|| index(end_line).map(|end| end - 1))
            .unwrap_or(0);
        least_start = least_start.min(start);
    }
    if explicit_len == 0 && !has_items {
        return None;
    }
    let total = sizes.len();
    let leading = usize::try_from(least_start.saturating_neg())
        .unwrap_or(0)
        .min(total);
    let kept_explicit = total - leading;
    let kept_explicit_len = kept_explicit.min(explicit_len);
    let explicit_sizes = build_explicit_sizes(&expanded, sizes, leading, kept_explicit_len);
    let names = axis_names(style, columns, explicit_len, expanded.auto_count);
    let mut tokens: Vec<String> = sizes[..leading]
        .iter()
        .map(|&size| format_px(size))
        .collect();
    for (idx, &size) in explicit_sizes.iter().enumerate() {
        push_names(&mut tokens, names.get(idx));
        tokens.push(format_px(size));
    }
    push_names(&mut tokens, names.get(explicit_sizes.len()));
    tokens.extend(
        sizes
            .iter()
            .skip(leading + explicit_len)
            .map(|&size| format_px(size)),
    );
    Some(tokens.join(" "))
}

fn format_px(size: f32) -> String {
    let snapped = (size * 60.0).round() / 60.0;
    let snapped = if snapped == 0.0 { 0.0 } else { snapped };
    format!("{snapped}px")
}

fn push_names(tokens: &mut Vec<String>, names: Option<&Vec<String>>) {
    if let Some(names) = names {
        if !names.is_empty() {
            tokens.push(format!("[{}]", names.join(" ")));
        }
    }
}

fn area_extent(style: &BoxStyle, columns: bool) -> usize {
    style.grid_rare().map_or(0, |grid| {
        grid.areas
            .iter()
            .map(|area| {
                let end = if columns { area.col_end } else { area.row_end };
                end.saturating_sub(1) as usize
            })
            .max()
            .unwrap_or(0)
    })
}

fn auto_repeat_px(track: &TrackSize, basis: f32) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some((*px).max(0.0)),
        TrackSize::Percent(pct) => Some((basis * pct).max(0.0)),
        TrackSize::Calc { px, pct } => Some((px + basis * pct).max(0.0)),
        TrackSize::Math(math) => Some(math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, max) => {
            let min_px = auto_repeat_px(min, basis);
            match auto_repeat_px(max, basis) {
                Some(max_px) => Some(max_px.max(min_px.unwrap_or(0.0))),
                None => min_px,
            }
        }
        _ => None,
    }
}

fn expand_axis(list: &GridTrackList, basis: f32, gap: f32) -> Option<ExpandedAxis> {
    match list {
        GridTrackList::Tracks(tracks) => {
            let len = tracks.len();
            Some(ExpandedAxis {
                len,
                before: len,
                repeated: 0,
                auto_count: 0,
            })
        }
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => {
            let repeat_sum: f32 = repeated
                .iter()
                .map(|track| auto_repeat_px(track, basis).unwrap_or(0.0))
                .sum();
            let fixed_non_repeat: f32 = before
                .iter()
                .chain(after.iter())
                .filter_map(|track| auto_repeat_px(track, basis))
                .sum();
            let fixed_count = before.len() + after.len();
            let denominator = repeat_sum + gap.max(0.0) * repeated.len() as f32;
            let count = if repeated.is_empty() || denominator <= 0.0 {
                1
            } else {
                let numerator =
                    basis - fixed_non_repeat - gap.max(0.0) * (fixed_count as f32 - 1.0);
                let raw = (numerator / denominator).max(0.0);
                // Matches MAX_REPEAT_TRACKS in wave-layout/src/style_extract.rs.
                (raw.floor() as usize).max(1).min(10_000)
            };
            let repeated_len = repeated.len().saturating_mul(count);
            Some(ExpandedAxis {
                len: before.len() + repeated_len + after.len(),
                before: before.len(),
                repeated: repeated_len,
                auto_count: count,
            })
        }
        GridTrackList::Subgrid => None,
    }
}

fn build_explicit_sizes(
    expanded: &ExpandedAxis,
    sizes: &[f32],
    leading: usize,
    kept_len: usize,
) -> Vec<f32> {
    let end = leading.saturating_add(kept_len).min(sizes.len());
    let kept = &sizes[leading.min(end)..end];
    if expanded.repeated == 0 {
        let mut out = kept.to_vec();
        out.resize(expanded.len, 0.0);
        return out;
    }
    let after_len = expanded
        .len
        .saturating_sub(expanded.before + expanded.repeated);
    let mut out = Vec::with_capacity(expanded.len);
    let mut cursor = 0usize;
    let mut take = || {
        let value = kept.get(cursor).copied().unwrap_or(0.0);
        cursor += 1;
        value
    };
    out.extend((0..expanded.before).map(|_| take()));
    let kept_repeat = kept.len().saturating_sub(expanded.before + after_len);
    out.extend((0..expanded.repeated).map(|index| if index < kept_repeat { take() } else { 0.0 }));
    out.extend((0..after_len).map(|_| take()));
    out
}

fn expand_names(raw: &GridLineNameList, auto_count: usize) -> Vec<Vec<String>> {
    if !raw.auto_repeat {
        return raw.before.clone();
    }
    let mut out = raw.before.clone();
    if out.is_empty() {
        out.push(Vec::new());
    }
    let rlen = raw.repeated.len().saturating_sub(1);
    for _ in 0..auto_count {
        if let (Some(first), Some(last)) = (raw.repeated.first(), out.last_mut()) {
            last.extend(first.iter().cloned());
        }
        for index in 0..rlen {
            out.push(raw.repeated.get(index + 1).cloned().unwrap_or_default());
        }
    }
    if let (Some(first), Some(last)) = (raw.after.first(), out.last_mut()) {
        last.extend(first.iter().cloned());
    }
    for boundary in raw.after.iter().skip(1) {
        out.push(boundary.clone());
    }
    out
}

fn axis_names(
    style: &BoxStyle,
    columns: bool,
    explicit_len: usize,
    auto_count: usize,
) -> Vec<Vec<String>> {
    let grid = style.grid_rare();
    let mut names = match grid {
        Some(grid) => {
            let raw = if columns {
                &grid.col_names
            } else {
                &grid.row_names
            };
            expand_names(raw, auto_count)
        }
        None => vec![Vec::new(); explicit_len + 1],
    };
    if names.len() < explicit_len + 1 {
        names.resize_with(explicit_len + 1, Vec::new);
    }
    if let Some(grid) = grid {
        for area in &grid.areas {
            let (start, end) = if columns {
                (area.col_start, area.col_end)
            } else {
                (area.row_start, area.row_end)
            };
            let start = start.saturating_sub(1) as usize;
            let end = end.saturating_sub(1) as usize;
            for (index, suffix) in [(start, "start"), (end, "end")] {
                let Some(slot) = names.get_mut(index) else {
                    continue;
                };
                let name = format!("{}-{}", area.name, suffix);
                if !slot.contains(&name) {
                    slot.push(name);
                }
            }
        }
    }
    names
}
/// Whether the element is replaced by tag, matching the layout engine's leaf boxes.
pub fn is_replaced_element(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    matches!(
        &**doc.tag_name(el),
        "img" | "svg" | "canvas" | "video" | "embed" | "iframe"
    )
}
/// Whether the element generates a box at all: `display: none` and `contents` do not.
pub fn has_own_box(pool: &StylePool, style: StyleId) -> bool {
    !display_is_boxless(pool.get(style).display)
}

/// Whether `content` holds an image item, which replaces the element's contents.
pub fn content_replaces_element(pool: &StylePool, style: StyleId) -> bool {
    let content = pool.content(pool.rare_layout(pool.get(style).rare_layout).content);
    match content {
        Content::Items { items, .. } => items
            .iter()
            .any(|item| matches!(item, ContentItem::Image(_))),
        _ => false,
    }
}

/// Whether the element has a layout box connected to the document.
pub fn rendered_layout_box(
    doc: &Document,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    parent_style: impl Fn(NodeId) -> Option<StyleId>,
) -> bool {
    let root_id = doc.root();
    let mut connected = node == root_id;
    let mut has_box = !matches!(
        pool.get(style).display,
        DisplayMode::None | DisplayMode::Contents
    );
    let mut cur = doc.links(node).and_then(|links| links.parent);
    while has_box {
        let Some(pid) = cur else { break };
        if doc.is_element(pid) {
            if let Some(parent) = parent_style(pid) {
                if pool.get(parent).display == DisplayMode::None
                    || content_replaces_element(pool, parent)
                {
                    has_box = false;
                    break;
                }
            }
        }
        if pid == root_id {
            connected = true;
            break;
        }
        cur = doc.links(pid).and_then(|links| links.parent);
    }
    has_box && connected
}

/// Whether a width resolves here. Sand styles every node, so only inline flow needs checking.
pub fn width_applies(doc: &Document, node: NodeId, pool: &StylePool, style: StyleId) -> bool {
    is_replaced_element(doc, node) || pool.get(style).display != DisplayMode::Inline
}

/// Whether layout resolves this element's margins: a floating or inline box has none of its own.
pub fn layout_margin_available(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    box_.float == FloatSide::None && !OUTSIDE_INLINE.contains(&box_.display.as_str())
}

/// Per-element facts that decide whether a longhand reports a used value from layout.
#[derive(Clone, Copy)]
pub struct LonghandContext {
    has_box: bool,
    rendered_layout_box: bool,
    width_applies: bool,
    layout_margin_available: bool,
}

impl LonghandContext {
    /// Reads the per-element facts of `node` from `doc`.
    pub fn new(
        doc: &Document,
        node: NodeId,
        pool: &StylePool,
        style: StyleId,
        parent_style: impl Fn(NodeId) -> Option<StyleId>,
    ) -> Self {
        Self {
            has_box: has_own_box(pool, style),
            rendered_layout_box: rendered_layout_box(doc, node, pool, style, parent_style),
            width_applies: width_applies(doc, node, pool, style),
            layout_margin_available: layout_margin_available(pool, style),
        }
    }

    /// Whether layout resolves a box for this element.
    pub fn has_layout_box(&self) -> bool {
        self.has_box && self.rendered_layout_box && self.width_applies
    }
}

/// Blink's resolved transform matrix for the element's `transform` property and used size.
pub fn resolved_transform(pool: &StylePool, style: StyleId, width: f32, height: f32) -> String {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    if effects.transforms.is_empty() {
        return "none".to_string();
    }
    let ops = effects
        .transforms
        .iter()
        .map(|op| super::sand_transform_op(pool, op))
        .collect::<Option<Vec<_>>>();
    let Some(ops) = ops else {
        return "none".to_string();
    };
    let Some((matrix, _)) =
        crate::style_extract::compose_transform_mat4(&ops, (Some(width), Some(height)))
    else {
        return "none".to_string();
    };
    let a = matrix.map(|value| snap_near_zero(f64::from(value)));
    let affine = [2, 3, 6, 7, 8, 9, 11, 14].iter().all(|&i| a[i] == 0.0)
        && (a[10] - 1.0).abs() < 1e-12
        && (a[15] - 1.0).abs() < 1e-12;
    let (name, slots): (&str, &[usize]) = if affine {
        ("matrix(", &[0, 1, 4, 5, 12, 13])
    } else {
        (
            "matrix3d(",
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        )
    };
    let mut out = String::with_capacity(96);
    out.push_str(name);
    for (position, &index) in slots.iter().enumerate() {
        if position > 0 {
            out.push_str(", ");
        }
        push_number_g6(&mut out, a[index]);
    }
    out.push(')');
    out
}

/// Blink's resolved `transform`: `none` without a box, else the matrix of the used size.
pub fn transform_value(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
) -> String {
    if display_is_boxless(pool.get(style).display) {
        return "none".to_string();
    }
    let (width, height) = node_layout_size(layout, node);
    resolved_transform(pool, style, width, height)
}

/// `transform-origin` or `perspective-origin` resolved against the used border box.
pub fn origin_value(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
) -> String {
    let (width, height) = node_layout_size(layout, node);
    let box_ = pool.get(style);
    let items: &[ExtValue] = match pool.ext_value(box_.ext, prop) {
        Some(ExtValue::List { items, .. }) => items,
        _ => &[],
    };
    let component = |index: usize, basis: f32| {
        let value = match items.get(index) {
            Some(ExtValue::LengthPct(lp)) => *lp,
            _ => LengthPct::Pct(50.0),
        };
        resolve_lp_px(pool, value, basis).unwrap_or(0.0)
    };
    let (x, y) = (component(0, width), component(1, height));
    let depth = if prop == PropertyId::TransformOrigin {
        match items.get(2) {
            Some(ExtValue::Px(depth)) => *depth,
            _ => 0.0,
        }
    } else {
        0.0
    };
    if depth != 0.0 {
        format!("{} {} {}", css_px(x), css_px(y), css_px(depth))
    } else {
        format!("{} {}", css_px(x), css_px(y))
    }
}

/// A longhand whose value comes from the box or transform rather than Sand's computed text.
pub fn own_value_longhand(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
) -> Option<(&'static str, String)> {
    let value = match prop {
        PropertyId::GridTemplateColumns | PropertyId::GridTemplateRows => {
            let columns = prop == PropertyId::GridTemplateColumns;
            grid_template_resolved(layout, node, columns)?
        }
        PropertyId::Transform => transform_value(layout, node, pool, style),
        PropertyId::TransformOrigin | PropertyId::PerspectiveOrigin => {
            origin_value(layout, node, pool, style, prop)
        }
        _ => return None,
    };
    Some((property_meta(prop).name(), value))
}

/// Sand's CSSOM resolved value for one longhand.
pub fn resolved_value(pool: &StylePool, style: StyleId, prop: PropertyId) -> Option<String> {
    if prop == PropertyId::Custom {
        return None;
    }
    pool.serialize_property(style, property_meta(prop).name())
}

/// A shorthand's canonical text from its longhand values.
pub fn resolved_shorthand(
    pool: &StylePool,
    style: StyleId,
    shorthand: ShorthandId,
) -> Option<String> {
    let longhands = longhands_for(shorthand);
    let mut values = Vec::with_capacity(longhands.len());
    for &prop in longhands {
        values.push(resolved_value(pool, style, prop)?);
    }
    let texts: Vec<&str> = values.iter().map(String::as_str).collect();
    sand::cssom::shorthand_text::shorthand_text(shorthand, &texts)
}

/// The used size, margin, or padding this longhand reports from layout, when it has one.
pub fn used_box_metric(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_layout_box() || !is_used_box_metric(prop) {
        return None;
    }
    if let Some(used) = resolved_box_edge(layout, node, pool, style, prop, cx) {
        return Some(used);
    }
    let is_margin = is_margin_longhand(prop);
    let wants_used =
        is_size_longhand(prop) || (is_margin && value == "auto") || value.contains('%');
    if !wants_used || (is_margin && !cx.layout_margin_available) {
        return None;
    }
    let view = layout.view();
    let piece = view.own_pieces(node).next()?;
    let Rounded(rect) = view.border_box(piece)?;
    let edges = view.edges(piece)?;
    let margin = view.margin(piece)?;
    let box_ = pool.get(style);
    let (mut w, mut h) = if box_.box_sizing == BoxSizing::BorderBox {
        (rect.width, rect.height)
    } else {
        let p = edges.padding;
        let b = edges.border;
        (
            rect.width - p.left - p.right - b.left - b.right,
            rect.height - p.top - p.bottom - b.top - b.bottom,
        )
    };
    if let Some(width) = resolved_definite_axis(layout, node, pool, style, true) {
        w = width;
    }
    if let Some(height) = resolved_definite_axis(layout, node, pool, style, false) {
        h = height;
    }
    let (inline, block) = if is_vertical(box_.writing_mode) {
        (h, w)
    } else {
        (w, h)
    };
    Some(match property_meta(prop).name() {
        "width" => css_px(w),
        "height" => css_px(h),
        "inline-size" => css_px(inline),
        "block-size" => css_px(block),
        _ => {
            let side = box_edge(prop, box_.writing_mode, box_.direction)?.0;
            let edge = if is_margin {
                let margins = [margin.top, margin.right, margin.bottom, margin.left];
                margins[side]
            } else {
                let p = edges.padding;
                [p.top, p.right, p.bottom, p.left][side]
            };
            css_px(edge)
        }
    })
}

fn resolved_box_edge(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    cx: &LonghandContext,
) -> Option<String> {
    let box_ = pool.get(style);
    let side = box_edge(prop, box_.writing_mode, box_.direction)?.0;
    let (width, height) = containing_block_size(layout, node)?;
    let basis = if is_vertical(box_.writing_mode) {
        height
    } else {
        width
    };
    let px = if is_margin_longhand(prop) {
        if !cx.layout_margin_available {
            return None;
        }
        resolve_margin_px(pool, box_.margin[side], basis)?
    } else {
        resolve_lp_px(pool, box_.padding[side], basis)?.max(0.0)
    };
    Some(css_px(px))
}

fn resolved_definite_axis(
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    horizontal: bool,
) -> Option<f32> {
    let box_ = pool.get(style);
    let rare = pool.rare_layout(box_.rare_layout);
    let (size, min, max) = if horizontal {
        (box_.width, rare.min_width, rare.max_width)
    } else {
        (box_.height, rare.min_height, rare.max_height)
    };
    let lp = definite_lp(pool, size)?;
    if !horizontal && depends_on_basis(pool, lp, 1.0) {
        return None;
    }
    if horizontal {
        let view = layout.view();
        let grid_item = view
            .own_pieces(node)
            .next()
            .and_then(|piece| view.parent(piece))
            .is_some_and(|parent| view.grid_info(parent).is_some());
        if grid_item && depends_on_basis(pool, lp, 100.0) {
            return None;
        }
    }
    let (width, height) = containing_block_size(layout, node)?;
    let basis = if horizontal { width } else { height };
    let value = resolve_lp_px(pool, lp, basis)?.max(0.0);
    let min = definite_bound(pool, min, basis, false)?;
    let max = definite_bound(pool, max, basis, true)?;
    Some(value.clamp(min, max.max(min)))
}

/// `min-*: auto` reads as `0px` outside a flex or grid item, where Sand leaves it unresolved.
pub fn min_size_used_value(
    layout: &LayoutEngine,
    node: NodeId,
    prop: PropertyId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_box || value != "auto" {
        return None;
    }
    if !is_min_size_longhand(prop) || layout_parent_is_flex_or_grid(layout, node) {
        return None;
    }
    Some("0px".to_string())
}

/// An inset or margin that an anchor places reports `auto` as `0px`.
pub fn anchor_zero_inset_used_value(
    layout: &LayoutEngine,
    node: NodeId,
    prop: PropertyId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_layout_box() || value != "auto" {
        return None;
    }
    let horizontal = match property_meta(prop).name() {
        "left" | "right" | "margin-left" | "margin-right" => true,
        "top" | "bottom" | "margin-top" | "margin-bottom" => false,
        _ => return None,
    };
    let view = layout.view();
    let piece = view.own_pieces(node).next()?;
    let axes = view.anchor_zero_axes(piece)?;
    let bit = if horizontal { 1 } else { 2 };
    (axes & bit != 0).then(|| "0px".to_string())
}

/// A sticky element's inset reports its resolved offset before over-constraint adjustment.
pub fn sticky_inset_used_value(
    doc: &Document,
    layout: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    cx: &LonghandContext,
    resolved_insets: Option<[Option<f32>; 4]>,
) -> Option<String> {
    if !cx.has_box || !is_inset_longhand(prop) {
        return None;
    }
    let box_ = pool.get(style);
    if box_.position != PositionKind::Sticky {
        return None;
    }
    let index = inset_side(prop, box_.writing_mode, box_.direction)?;
    let insets = raw_sticky_insets(doc, layout, node).or(resolved_insets)?;
    Some(css_px(insets[index]?))
}

/// Typed OM's alternative for `text-decoration-color`, when the shorthand differs.
pub fn unresolved_alternative(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    value: &str,
) -> Option<String> {
    if prop != PropertyId::TextDecorationColor {
        return None;
    }
    let paint = pool.paint(pool.get(style).paint);
    if !paint.text_decoration_color.is_current() {
        return None;
    }
    let alternative = "currentcolor".to_string();
    (alternative != value).then_some(alternative)
}

/// Snap trigonometric residue so quarter-turn rotations match Blink.
pub fn snap_near_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 {
        0.0
    } else {
        v
    }
}

/// C's `%.6g`, which Blink's resolved-value numbers follow, with near-zero snapped to 0.
/// Writes into `out` so one matrix shares a buffer instead of allocating per number.
pub fn push_number_g6(out: &mut String, v: f64) {
    let v = snap_near_zero(v);
    if v == 0.0 {
        out.push('0');
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v:.5e}");
    let (exponent, mantissa_len) = {
        let sci = &out[start..];
        let (mantissa, exponent) = sci.split_once('e').unwrap_or((sci, "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        let len = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.').len()
        } else {
            mantissa.len()
        };
        (exponent, len)
    };
    if !(-4..6).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        out.truncate(start + mantissa_len);
        let _ = write!(out, "e{sign}{:02}", exponent.abs());
        return;
    }
    out.truncate(start);
    let decimals = (5 - exponent).max(0) as usize;
    let _ = write!(out, "{v:.decimals$}");
    let kept = {
        let digits = &out[start..];
        if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.').len()
        } else {
            digits.len()
        }
    };
    out.truncate(start + kept);
}
/// Sticky insets resolved against the per-axis scrollport before adjustment.
pub fn raw_sticky_insets(
    doc: &Document,
    layout: &LayoutEngine,
    node: NodeId,
) -> Option<[Option<f32>; 4]> {
    let viewport = doc.viewport();
    let viewport = crate::geometry::PhysicalSize {
        width: viewport.width,
        height: viewport.height,
    };
    layout.view().sticky_raw_insets(node, viewport)
}

/// The laid-out border box size of `node`.
pub fn node_layout_size(layout: &LayoutEngine, node: NodeId) -> (f32, f32) {
    let view = layout.view();
    view.own_pieces(node)
        .next()
        .and_then(|piece| view.border_box(piece))
        .map_or((0.0, 0.0), |Rounded(rect)| (rect.width, rect.height))
}

/// The containing block size of `node`.
pub fn containing_block_size(layout: &LayoutEngine, node: NodeId) -> Option<(f32, f32)> {
    let view = layout.view();
    let piece = view.own_pieces(node).next()?;
    let box_id = view.box_id(piece)?;
    let parent = view.parent(piece)?;
    let boxes = layout.boxes();
    let oof = boxes.style(box_id).is_some_and(|style| {
        matches!(
            style.position,
            WavePositionKind::Absolute | WavePositionKind::Fixed
        )
    });
    let rect = if oof {
        view.padding_box(parent)?.0
    } else {
        view.content_box(parent)?.0
    };
    Some((rect.width.max(0.0), rect.height.max(0.0)))
}

/// Whether `node`'s layout parent is a flex or grid container.
pub fn layout_parent_is_flex_or_grid(layout: &LayoutEngine, node: NodeId) -> bool {
    let view = layout.view();
    let boxes = layout.boxes();
    let parent = view
        .own_pieces(node)
        .next()
        .and_then(|piece| view.box_id(piece))
        .and_then(|box_id| boxes.get(box_id))
        .and_then(|b| b.parent);
    parent.is_some_and(|parent| {
        boxes.style(parent).is_some_and(|style| {
            matches!(
                style.display,
                WaveDisplayMode::Flex
                    | WaveDisplayMode::InlineFlex
                    | WaveDisplayMode::Grid
                    | WaveDisplayMode::InlineGrid
            )
        })
    })
}

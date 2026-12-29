// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM-style computed value serialization for StylePool entries.

use crate::computed::bg_filters::{
    write_filter_list, write_gradient_position, write_radial_shape, write_stop_color, BgImage,
    FilterOp, GradientStop, InterpMethod, StopPos,
};
use crate::computed::legacy_gradients;
use crate::computed::grid::{
    GridLine, GridTrackBreadth, GridTrackList, TrackLength, TrackListItem, TrackRepeatCount,
    TrackSize,
};
use crate::computed::shapes::write_clip_path;
use crate::computed::shadows_transforms::{
    write_box_shadows, write_text_shadows, write_transform, TransformLength, TransformOp,
};
use crate::computed::types::*;
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::properties::{
    lookup_property, property_meta, resolve_logical_property, PropertyId, ValueGrammar,
    CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_SIZE,
};
use crate::cascade::apply::parse::{CONTAINER_TYPE_ANCHORED, CONTAINER_TYPE_SCROLL_STATE};
use crate::values::calc::{AnchorSide, CalcCall, CalcNode};
use crate::values::color::serialize::push_i32;

impl StylePool {
    pub fn serialize_property(&self, id: StyleId, prop: &str) -> Option<String> {
        if prop.starts_with("--") {
            return self.serialize_custom_property(id, prop);
        }
        let lower = prop.to_ascii_lowercase();
        self.serialize_standard(id, &lower)
    }

    fn serialize_custom_property(&self, id: StyleId, prop: &str) -> Option<String> {
        let name = self.atoms.get(prop)?;
        let value = self.get_custom_prop(self.get(id).custom_props, name)?;
        Some(value.to_owned())
    }

    #[inline(never)]
    fn serialize_standard(&self, id: StyleId, prop: &str) -> Option<String> {
        let base_style = self.get(id);
        let inv_zoom = 1.0 / clamp_zoom(self.effective_zoom(id));
        let prop_id = lookup_property(prop).map(|prop_id| {
            let physical =
                resolve_logical_property(prop_id, base_style.writing_mode, base_style.direction);
            (prop_id, physical)
        });
        let prop = match prop_id {
            Some((_, physical)) => property_meta(physical).name(),
            None => prop,
        };
        if let Some((_, physical)) = prop_id {
            // The legacy origin component longhands have no computed value.
            if matches!(
                physical,
                PropertyId::TransformOriginXAxis
                    | PropertyId::TransformOriginYAxis
                    | PropertyId::TransformOriginZAxis
                    | PropertyId::PerspectiveOriginXAxis
                    | PropertyId::PerspectiveOriginYAxis
            ) {
                return None;
            }
            if matches!(
                physical,
                PropertyId::WebkitBorderHorizontalSpacing | PropertyId::WebkitBorderVerticalSpacing
            ) {
                let rare = self.rare_layout(base_style.rare_layout);
                let px = if physical == PropertyId::WebkitBorderHorizontalSpacing {
                    rare.border_spacing.0
                } else {
                    rare.border_spacing.1
                };
                return Some(fmt_px(unzoom_f32(px, inv_zoom)));
            }
            if property_meta(physical).grammar == ValueGrammar::Ext {
                let stored = self.ext_value(base_style.ext, physical);
                let from_row = stored.is_some();
                if physical == PropertyId::WebkitBoxReflect && stored.is_none() {
                    return Some("none".to_owned());
                }
                let mut value = stored
                    .cloned()
                    .or_else(|| crate::properties::ext::initial_value(self, physical))?;
                if from_row && inv_zoom != 1.0 {
                    crate::cascade::apply::scale_ext_value(&mut value, inv_zoom);
                }
                if from_row
                    && physical == PropertyId::AppRegion
                    && matches!(value, crate::properties::ext::ExtValue::Keyword("none"))
                {
                    return Some("no-drag".to_owned());
                }
                let paint = self.paint(base_style.paint);
                let current = paint.color;
                let mut out = String::new();
                let is_caret_auto = physical == PropertyId::CaretColor
                    && matches!(value, crate::properties::ext::ExtValue::Keyword("auto"));
                if is_caret_auto {
                    self.write_color(current, &mut out);
                } else {
                    value.write_with_current(self, current, &mut out);
                }
                return Some(out);
            }
        }
        let base_rare = self.rare_layout(base_style.rare_layout);
        let base_paint = self.paint(base_style.paint);
        let base_grid = self.grid(base_rare.grid);
        let base_effects = self.effects(base_paint.effects);
        let owned = if inv_zoom == 1.0 {
            None
        } else {
            let (mut style, mut rare, mut paint) = (*base_style, *base_rare, *base_paint);
            let (mut grid, mut effects) = (base_grid.clone(), base_effects.clone());
            unzoom_style(&mut style, &mut rare, &mut paint, inv_zoom);
            unzoom_cold(&mut effects, &mut grid, inv_zoom);
            Some((style, rare, paint, grid, effects))
        };
        let (style, rare, paint, grid, effects) = match &owned {
            Some((style, rare, paint, grid, effects)) => (style, rare, paint, grid, effects),
            None => (base_style, base_rare, base_paint, base_grid, base_effects),
        };
        let value = match prop {
            "display" => fmt_display(style),
            "position" => style.position.as_str().to_owned(),
            "float" => style.float.as_str().to_owned(),
            "clear" => style.clear.as_str().to_owned(),
            "box-sizing" => style.box_sizing.as_str().to_owned(),
            "writing-mode" => style.writing_mode.as_str().to_owned(),
            "direction" => style.direction.as_str().to_owned(),
            "width" => fmt_lpa(self, style.width),
            "height" => fmt_lpa(self, style.height),
            "overflow-x" => style.overflow_x.as_str().to_owned(),
            "overflow-y" => style.overflow_y.as_str().to_owned(),
            "color" => fmt_color_ref(paint.color, self),
            "background-color" => fmt_color_ref(paint.background_color, self),
            "opacity" => fmt_num(paint.opacity),
            "visibility" => paint.visibility.as_str().to_owned(),
            "font-size" => fmt_px(style.used_font_size(1.0)),
            "font-weight" => fmt_num(style.font_weight),
            "font-style" => fmt_font_style(style.font_style),
            "line-height" => fmt_line_height(style.line_height_px(1.0)),
            "text-align" => style.text_align.as_str().to_owned(),
            "white-space" => style.white_space.as_str().to_owned(),
            "white-space-collapse" => WhiteSpaceCollapse::from_flags(style.flags)
                .as_str()
                .to_owned(),
            "text-wrap" => fmt_text_wrap(style),
            "text-wrap-mode" => TextWrapMode::from_flags(style.flags).as_str().to_owned(),
            "text-wrap-style" => style.text_wrap.as_str().to_owned(),
            "-webkit-box-orient" => if rare.box_orient_vertical {
                "vertical"
            } else {
                "horizontal"
            }
            .to_owned(),
            "-webkit-line-clamp" => {
                if rare.line_clamp == 0 {
                    "none".to_owned()
                } else {
                    fmt_u32(rare.line_clamp)
                }
            }
            "z-index" => fmt_z_index(rare.z_index),
            "order" => fmt_i32(rare.order),
            "flex-direction" => rare.flex_direction.as_str().to_owned(),
            "flex-wrap" => rare.flex_wrap.as_str().to_owned(),
            "flex-grow" => fmt_num(rare.flex_grow),
            "flex-shrink" => fmt_num(rare.flex_shrink),
            "flex-basis" => fmt_lpa(self, rare.flex_basis),
            "align-items" => rare.align_items.as_str().to_owned(),
            "align-self" => rare.align_self.as_str().to_owned(),
            "align-content" => rare.align_content.as_str().to_owned(),
            "justify-content" => rare.justify_content.as_str().to_owned(),
            "justify-items" => rare.justify_items.as_str().to_owned(),
            "justify-self" => rare.justify_self.as_str().to_owned(),
            "row-gap" => fmt_gap(self, rare.row_gap),
            "column-gap" => fmt_gap(self, rare.column_gap),
            "outline-width" => fmt_px(paint.outline_width),
            "outline-style" => paint.outline_style.as_str().to_owned(),
            "aspect-ratio" => fmt_aspect_ratio(rare.aspect_ratio),
            "background-image" => fmt_bg_images(&effects.background_images, paint.color, self),
            "border-collapse" => rare.border_collapse.as_str().to_owned(),
            "border-spacing" => fmt_border_spacing(rare.border_spacing),
            "box-shadow" => write_box_shadows(&effects.box_shadows, paint.color, self),
            "caption-side" => rare.caption_side.as_str().to_owned(),
            "clip-path" => write_clip_path(self, effects.clip_path.as_ref()),
            "color-scheme" => fmt_color_scheme(self, style.flags, rare.color_scheme),
            "content" => self.content(rare.content).to_css(),
            "column-count" => {
                if rare.column_count == 0 {
                    "auto".to_owned()
                } else {
                    fmt_i32(rare.column_count)
                }
            }
            "column-width" => rare.column_width.map_or_else(|| "auto".to_owned(), fmt_px),
            "container-name" => fmt_container_name(self, rare.container_name),
            "container-type" => fmt_container_type(rare.container_type),
            "filter" => write_filter_list(&effects.filters, paint.color, self),
            "font-family" => fmt_font_family(self, style),
            "grid-auto-columns" => fmt_auto_tracks(self, &grid.auto_columns),
            "grid-auto-rows" => fmt_auto_tracks(self, &grid.auto_rows),
            "grid-auto-flow" => match grid.auto_flow {
                crate::computed::grid::GridAutoFlow::Row => "row".to_owned(),
                crate::computed::grid::GridAutoFlow::Column => "column".to_owned(),
                crate::computed::grid::GridAutoFlow::RowDense => "dense".to_owned(),
                crate::computed::grid::GridAutoFlow::ColumnDense => "column dense".to_owned(),
            },
            "grid-column-start" => fmt_grid_line(&grid.col_start),
            "grid-column-end" => fmt_grid_line(&grid.col_end),
            "grid-row-start" => fmt_grid_line(&grid.row_start),
            "grid-row-end" => fmt_grid_line(&grid.row_end),
            "grid-template-areas" => fmt_grid_areas(&grid.areas, grid.area_rows, grid.area_cols),
            "grid-template-columns" => {
                fmt_grid_tracks(self, &grid.template_columns, &grid.template_column_names)
            }
            "grid-template-rows" => {
                fmt_grid_tracks(self, &grid.template_rows, &grid.template_row_names)
            }
            "letter-spacing" => {
                if is_zero_len(rare.letter_spacing) {
                    "normal".to_owned()
                } else {
                    fmt_lp(self, rare.letter_spacing)
                }
            }
            "word-spacing" => fmt_lp(self, rare.word_spacing),
            "line-break" => style.line_break.as_str().to_owned(),
            "list-style-type" => {
                if rare.list_style_name.is_empty() {
                    rare.list_style_type.as_str().to_owned()
                } else {
                    self.atom_text(rare.list_style_name).to_owned()
                }
            }
            "max-height" => fmt_max_lpa(self, rare.max_height),
            "max-width" => fmt_max_lpa(self, rare.max_width),
            "min-height" => fmt_lpa(self, rare.min_height),
            "min-width" => fmt_lpa(self, rare.min_width),
            "mix-blend-mode" => paint.mix_blend_mode.as_str().to_owned(),
            "orphans" => fmt_i32(rare.orphans),
            "widows" => fmt_i32(rare.widows),
            "overflow-wrap" => style.overflow_wrap.as_str().to_owned(),
            "tab-size" => fmt_tab_size(rare.tab_size),
            "table-layout" => rare.table_layout.as_str().to_owned(),
            "text-decoration-color" => {
                fmt_color_or_current(paint.text_decoration_color, paint, self)
            }
            "text-decoration-line" => fmt_text_decoration_line(paint.text_decoration_line),
            "text-indent" => {
                let mut out = fmt_lp(self, rare.text_indent);
                if rare.text_indent_flags & 1 != 0 {
                    out.push_str(" hanging");
                }
                if rare.text_indent_flags & 2 != 0 {
                    out.push_str(" each-line");
                }
                out
            }
            "text-orientation" => style.text_orientation.as_str().to_owned(),
            "text-shadow" => write_text_shadows(&effects.text_shadows, paint.color, self),
            "transform" => write_transform(&effects.transforms),
            "word-break" => style.word_break.as_str().to_owned(),
            "outline-color" => fmt_color_or_current(paint.outline_color, paint, self),
            "-webkit-border-image" => fmt_webkit_border_image(self, id)?,
            "outline-offset" => {
                if paint.outline_offset == OUTLINE_OFFSET_INSET {
                    "inset".to_owned()
                } else {
                    fmt_px(paint.outline_offset)
                }
            }
            _ => serialize_side(self, prop, style, rare, paint)?,
        };
        Some(value)
    }
}

/// Computed text of `-webkit-border-image`: `none` without a source, else
/// the source, slice, width, outset and repeat longhands.
fn fmt_webkit_border_image(pool: &StylePool, id: StyleId) -> Option<String> {
    let source = pool.serialize_standard(id, "border-image-source")?;
    if source == "none" {
        return Some("none".to_owned());
    }
    Some(format!(
        "{source} {} / {} / {} {}",
        pool.serialize_standard(id, "border-image-slice")?,
        pool.serialize_standard(id, "border-image-width")?,
        pool.serialize_standard(id, "border-image-outset")?,
        pool.serialize_standard(id, "border-image-repeat")?,
    ))
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-right", "bottom-left"];

fn index_of(table: &[&str], word: &str) -> Option<usize> {
    table.iter().position(|&entry| entry == word)
}

/// Serialize a four-sided property from its side index.
fn serialize_side(
    pool: &StylePool,
    prop: &str,
    style: &ComputedBox,
    rare: &RareLayout,
    paint: &PaintStyle,
) -> Option<String> {
    let side = |word: &str| index_of(&SIDES, word);
    if let Some(word) = prop.strip_prefix("margin-") {
        return side(word).map(|index| fmt_lpa(pool, style.margin[index]));
    }
    if let Some(word) = prop.strip_prefix("padding-") {
        return side(word).map(|index| fmt_lp(pool, style.padding[index]));
    }
    if let Some(rest) = prop.strip_prefix("border-") {
        let (word, kind) = rest.rsplit_once('-')?;
        if kind == "radius" {
            return index_of(&CORNERS, word)
                .map(|index| fmt_corner(pool, paint.border_radius[index]));
        }
        let index = side(word)?;
        return match kind {
            "width" => Some(fmt_px(style.border_width[index])),
            "style" => Some(paint.border_style[index].as_str().to_owned()),
            "color" => Some(fmt_color_or_current(paint.border_color[index], paint, pool)),
            _ => None,
        };
    }
    side(prop).map(|index| fmt_lpa(pool, rare.inset[index]))
}

fn push_num(out: &mut String, value: f32) {
    crate::values::color::serialize::write_f32(out, canon_f32(value));
}

fn push_num_suffix(out: &mut String, value: f32, suffix: &str) {
    push_num(out, value);
    out.push_str(suffix);
}

fn fmt_num_suffix(value: f32, suffix: &str) -> String {
    let mut out = String::new();
    push_num_suffix(&mut out, value, suffix);
    out
}

fn push_u32(out: &mut String, mut value: u32) {
    if value == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    while value > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    for &b in &buf[i..] {
        out.push(b as char);
    }
}

fn fmt_i32(value: i32) -> String {
    let mut out = String::new();
    push_i32(&mut out, value);
    out
}

fn fmt_u32(value: u32) -> String {
    let mut out = String::new();
    push_u32(&mut out, value);
    out
}

pub(crate) fn fmt_num(value: f32) -> String {
    let mut out = String::new();
    push_num(&mut out, value);
    out
}

pub(crate) fn push_color(color: Rgba8, out: &mut String) {
    let [r, g, b, a] = color.0;
    if a == 255 {
        out.push_str("rgb(");
        push_rgb(out, [r, g, b]);
        out.push(')');
        return;
    }
    let exact = f32::from(a) / 255.0;
    let two = (exact * 100.0).round() / 100.0;
    let alpha = if (two * 255.0).round() as u8 == a {
        two
    } else {
        (exact * 1000.0).round() / 1000.0
    };
    out.push_str("rgba(");
    push_rgb(out, [r, g, b]);
    out.push_str(", ");
    push_num(out, alpha);
    out.push(')');
}

fn write_calc_linear(px: f32, pct: f32, out: &mut String) {
    if pct == 0.0 {
        push_num_suffix(out, px, "px");
    } else if px == 0.0 {
        push_num_suffix(out, pct, "%");
    } else {
        push_num_suffix(out, pct, "%");
        out.push_str(if px < 0.0 { " - " } else { " + " });
        push_num_suffix(out, px.abs(), "px");
    }
}

pub(crate) fn write_calc(px: f32, pct: f32, out: &mut String) {
    if pct == 0.0 || px == 0.0 {
        write_calc_linear(px, pct, out);
        return;
    }
    out.push_str("calc(");
    write_calc_linear(px, pct, out);
    out.push(')');
}

fn write_calc_lp(px: f32, pct: f32, out: &mut String) {
    if pct != 0.0 || px == 0.0 {
        write_calc(px, pct, out);
        return;
    }
    out.push_str("calc(0% ");
    out.push_str(if px < 0.0 { "- " } else { "+ " });
    push_num_suffix(out, px.abs(), "px");
    out.push(')');
}

pub(crate) fn write_lp(value: LengthPct, out: &mut String) {
    match value {
        LengthPct::Px(px) => push_num_suffix(out, px, "px"),
        LengthPct::Pct(pct) => push_num_suffix(out, pct, "%"),
        LengthPct::Calc { px, pct } => write_calc_lp(px, pct, out),
        LengthPct::Expr(_) => out.push_str("0px"),
    }
}

fn write_sum_items(items: &[CalcNode], out: &mut String, sub_neg: bool) {
    for (i, item) in items.iter().enumerate() {
        if i == 0 {
            write_calc_node_mode(item, out, sub_neg);
            continue;
        }
        if !sub_neg {
            out.push_str(" + ");
            write_calc_node_mode(item, out, sub_neg);
            continue;
        }
        let mut text = String::new();
        write_calc_node_mode(item, &mut text, sub_neg);
        if let Some(rest) = text.strip_prefix('-') {
            out.push_str(" - ");
            out.push_str(rest.trim_start());
        } else {
            out.push_str(" + ");
            out.push_str(&text);
        }
    }
}

fn write_calc_size_node(node: &CalcNode, out: &mut String, nested: bool) {
    match node {
        CalcNode::Linear { px, pct } => write_calc_linear(*px, *pct, out),
        CalcNode::Scale { factor, child } => {
            if nested {
                out.push('(');
            }
            push_num(out, *factor);
            out.push_str(" * ");
            write_calc_size_node(child, out, true);
            if nested {
                out.push(')');
            }
        }
        CalcNode::Sum(items) => {
            if nested {
                out.push('(');
            }
            for (i, item) in items.iter().enumerate() {
                let mut text = String::new();
                write_calc_size_node(item, &mut text, true);
                if i == 0 {
                    out.push_str(&text);
                } else if let Some(rest) = text.strip_prefix('-') {
                    out.push_str(" - ");
                    out.push_str(rest.trim_start());
                } else {
                    out.push_str(" + ");
                    out.push_str(&text);
                }
            }
            if nested {
                out.push(')');
            }
        }
        other => write_calc_node_mode(other, out, false),
    }
}

#[inline(never)]
fn write_calc_node_mode(node: &CalcNode, out: &mut String, sub_neg: bool) {
    match node {
        CalcNode::Linear { px, pct } => write_calc(*px, *pct, out),
        CalcNode::NonNegative(child) => write_calc_node_mode(child, out, sub_neg),
        CalcNode::Abs(child) => {
            out.push_str("abs(");
            write_calc_arg(child, out, sub_neg);
            out.push(')');
        }
        CalcNode::Call { kind, operands } => {
            let (head, sep, skip) = match kind {
                CalcCall::Mul => ("calc(", " * ", 0),
                CalcCall::Sign => ("sign(", ", ", 0),
                CalcCall::Mod => ("mod(", ", ", 0),
                CalcCall::Rem => ("rem(", ", ", 0),
                CalcCall::Hypot => ("hypot(", ", ", 0),
                CalcCall::Random => ("random(fixed ", ", ", 1),
            };
            out.push_str(head);
            if skip == 1 {
                if let Some(CalcNode::Linear { px, .. }) = operands.first() {
                    push_num(out, *px);
                }
            }
            for (i, item) in operands.iter().skip(skip).enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                let parens = matches!(kind, CalcCall::Mul) && matches!(item, CalcNode::Sum(_));
                if parens {
                    out.push('(');
                }
                write_calc_arg(item, out, sub_neg);
                if parens {
                    out.push(')');
                }
            }
            out.push(')');
        }
        CalcNode::Min(items) | CalcNode::Max(items) => {
            let name = if matches!(node, CalcNode::Min(_)) {
                "min"
            } else {
                "max"
            };
            out.push_str(name);
            out.push('(');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_calc_node_mode(item, out, sub_neg);
            }
            out.push(')');
        }
        CalcNode::Sum(items) => {
            out.push_str("calc(");
            write_sum_items(items, out, sub_neg);
            out.push(')');
        }
        CalcNode::Scale { factor, child } => {
            out.push_str("calc(");
            push_num(out, *factor);
            out.push_str(" * ");
            match child.as_ref() {
                CalcNode::Sum(items) => {
                    out.push('(');
                    write_sum_items(items, out, sub_neg);
                    out.push(')');
                }
                other => write_calc_node_mode(other, out, sub_neg),
            }
            out.push(')');
        }
        CalcNode::Size => out.push_str("size"),
        CalcNode::CalcSize { basis, expr } => {
            out.push_str("calc-size(");
            match basis {
                crate::values::calc::CalcSizeBasis::Keyword(name) => out.push_str(name),
                crate::values::calc::CalcSizeBasis::Node(node) => {
                    write_calc_size_node(node, out, false);
                }
            }
            out.push_str(", ");
            write_calc_size_node(expr, out, false);
            out.push(')');
        }
        CalcNode::Anchor(anchor) => {
            out.push_str("anchor(");
            if let Some(target) = &anchor.target {
                out.push_str(target);
                out.push(' ');
            }
            match anchor.side {
                AnchorSide::Keyword(keyword) => out.push_str(keyword.as_str()),
                AnchorSide::Percentage(pct) => push_num_suffix(out, pct, "%"),
            }
            if let Some(fallback) = &anchor.fallback {
                out.push_str(", ");
                write_calc_node_mode(fallback, out, sub_neg);
            }
            out.push(')');
        }
        CalcNode::AnchorSize(anchor) => {
            out.push_str("anchor-size(");
            let mut printed = false;
            if let Some(target) = &anchor.target {
                out.push_str(target);
                printed = true;
            }
            if let Some(size) = anchor.size {
                if printed {
                    out.push(' ');
                }
                out.push_str(size.as_str());
                printed = true;
            }
            if let Some(fallback) = &anchor.fallback {
                if printed {
                    out.push_str(", ");
                }
                write_calc_node_mode(fallback, out, sub_neg);
            }
            out.push(')');
        }
    }
}

fn write_calc_arg(node: &CalcNode, out: &mut String, sub_neg: bool) {
    match node {
        CalcNode::Linear { px, pct } => write_calc_linear(*px, *pct, out),
        CalcNode::Sum(items) => write_sum_items(items, out, sub_neg),
        _ => write_calc_node_mode(node, out, sub_neg),
    }
}

pub(crate) fn write_calc_node(node: &CalcNode, out: &mut String) {
    write_calc_node_mode(node, out, false);
}

pub(crate) fn fmt_calc(node: &CalcNode) -> String {
    let mut out = String::new();
    write_calc_node_mode(node, &mut out, true);
    out
}

pub(crate) fn write_length(pool: &StylePool, value: LengthPct, out: &mut String) {
    match value {
        LengthPct::Px(px) => push_num_suffix(out, px, "px"),
        LengthPct::Pct(pct) => push_num_suffix(out, pct, "%"),
        LengthPct::Calc { px, pct } => write_calc_lp(px, pct, out),
        LengthPct::Expr(id) => write_calc_node(pool.calc_expr(id), out),
    }
}

fn fmt_linear(px: f32, pct: f32) -> String {
    let mut out = String::new();
    write_calc_lp(px, pct, &mut out);
    out
}

fn fmt_font_style(style: FontStyle) -> String {
    match style.as_str() {
        "normal" => "normal".to_owned(),
        "italic" => "italic".to_owned(),
        _ => {
            if !style.is_explicit() && style.degrees() == 14.0 {
                "oblique".to_owned()
            } else {
                let mut out = String::from("oblique ");
                push_num_suffix(&mut out, style.degrees(), "deg");
                out
            }
        }
    }
}

fn fmt_aspect_ratio(value: AspectRatio) -> String {
    match (value.auto, value.ratio) {
        (_, None) => "auto".to_owned(),
        (auto, Some((w, h))) => {
            let mut out = String::new();
            if auto {
                out.push_str("auto ");
            }
            push_num(&mut out, w);
            out.push_str(" / ");
            push_num(&mut out, h);
            out
        }
    }
}

fn fmt_tab_size(value: TabSize) -> String {
    match value {
        TabSize::Number(n) => fmt_num(n),
        TabSize::Length(px) => fmt_px(px),
    }
}

fn fmt_border_spacing((x, y): (f32, f32)) -> String {
    if x == y {
        fmt_px(x)
    } else {
        let mut out = fmt_px(x);
        out.push(' ');
        out.push_str(&fmt_px(y));
        out
    }
}

fn fmt_gap(pool: &StylePool, value: GapValue) -> String {
    match value {
        GapValue::Normal => "normal".to_owned(),
        GapValue::Length(lp) => fmt_lp(pool, lp),
    }
}

fn fmt_corner(pool: &StylePool, corner: CornerRadius) -> String {
    if corner.x == corner.y {
        fmt_lp(pool, corner.x)
    } else {
        let mut out = fmt_lp(pool, corner.x);
        out.push(' ');
        out.push_str(&fmt_lp(pool, corner.y));
        out
    }
}

fn fmt_color_scheme(pool: &StylePool, flags: u32, id: FontFamilyId) -> String {
    let names = pool.font_families(id);
    if !names.is_empty() {
        let mut out = String::new();
        for (index, name) in names.iter().enumerate() {
            if index > 0 {
                out.push(' ');
            }
            serialize_identifier(name, &mut out);
        }
        return out;
    }
    const WORDS: [(u8, &str); 4] = [
        (COLOR_SCHEME_LIGHT, "light"),
        (COLOR_SCHEME_DARK, "dark"),
        (COLOR_SCHEME_NONE, "none"),
        (COLOR_SCHEME_ONLY, "only"),
    ];
    let bits = (flags & FLAG_COLOR_SCHEME_MASK) >> FLAG_COLOR_SCHEME_SHIFT;
    if bits & !u32::from(COLOR_SCHEME_ONLY) == 0 {
        return "normal".to_owned();
    }
    let set = WORDS.iter().filter(|(bit, _)| bits & u32::from(*bit) != 0);
    set.map(|(_, word)| *word).collect::<Vec<_>>().join(" ")
}

fn fmt_container_type(kind: u8) -> String {
    if kind == 0 {
        return "normal".to_owned();
    }
    let mut out = String::new();
    if kind & CONTAINER_TYPE_INLINE_SIZE != 0 {
        out.push_str("inline-size");
    } else if kind & CONTAINER_TYPE_SIZE != 0 {
        out.push_str("size");
    }
    if kind & CONTAINER_TYPE_SCROLL_STATE != 0 {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str("scroll-state");
    }
    if kind & CONTAINER_TYPE_ANCHORED != 0 {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str("anchored");
    }
    out
}

fn fmt_container_name(pool: &StylePool, id: FontFamilyId) -> String {
    let names = pool.font_families(id);
    if names.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        serialize_identifier(name, &mut out);
    }
    out
}

fn fmt_font_family(pool: &StylePool, style: &ComputedBox) -> String {
    let names = pool.font_families(style.font_family);
    if names.is_empty() {
        return style.generic_family.as_str().to_owned();
    }
    names.join(", ")
}

fn fmt_display(style: &ComputedBox) -> String {
    let webkit_box = style.flags & FLAG_WEBKIT_BOX != 0;
    match (style.display, webkit_box) {
        (DisplayMode::Flex, true) => "-webkit-box".to_owned(),
        (DisplayMode::InlineFlex, true) => "-webkit-inline-box".to_owned(),
        _ => style.display.as_str().to_owned(),
    }
}

fn fmt_max_lpa(pool: &StylePool, value: LengthPctAuto) -> String {
    match value {
        LengthPctAuto::Auto => "none".to_owned(),
        other => fmt_lpa(pool, other),
    }
}

fn fmt_text_decoration_line(bits: u8) -> String {
    if bits == 0 {
        return "none".to_owned();
    }
    let mut out = Vec::new();
    for (bit, name) in [
        (1u8, "underline"),
        (2, "overline"),
        (4, "line-through"),
        (8, "blink"),
        (16, "spelling-error"),
        (32, "grammar-error"),
    ] {
        if bits & bit != 0 {
            out.push(name);
        }
    }
    out.join(" ")
}

pub(crate) fn fmt_grid_line(line: &GridLine) -> String {
    match line {
        GridLine::Auto => "auto".to_owned(),
        GridLine::Number(n) => fmt_i32(*n),
        GridLine::Span(n) => {
            let mut out = String::from("span ");
            push_i32(&mut out, *n as i32);
            out
        }
        GridLine::Named(name, None) => {
            let mut out = String::new();
            serialize_identifier(name, &mut out);
            out
        }
        GridLine::Named(name, Some(n)) => {
            let mut out = fmt_i32(*n);
            out.push(' ');
            serialize_identifier(name, &mut out);
            out
        }
        GridLine::SpanNamed(n, name) => {
            let mut out = String::from("span");
            if *n != 1 {
                out.push(' ');
                push_i32(&mut out, *n as i32);
            }
            out.push(' ');
            serialize_identifier(name, &mut out);
            out
        }
    }
}

fn fmt_breadth(b: &GridTrackBreadth) -> String {
    match b {
        GridTrackBreadth::Auto => "auto".to_owned(),
        GridTrackBreadth::MinContent => "min-content".to_owned(),
        GridTrackBreadth::MaxContent => "max-content".to_owned(),
        GridTrackBreadth::Px(v) => fmt_px(*v),
        GridTrackBreadth::Pct(v) => fmt_num_suffix(*v, "%"),
        GridTrackBreadth::Calc(px, pct) => fmt_linear(*px, *pct),
        GridTrackBreadth::Fr(v) => fmt_num_suffix(*v, "fr"),
        GridTrackBreadth::Expr(node) => fmt_calc(node),
    }
}

fn fmt_track_length(value: &TrackLength) -> String {
    match value {
        TrackLength::Px(v) => fmt_px(*v),
        TrackLength::Pct(v) => fmt_num_suffix(*v, "%"),
        TrackLength::Calc { px, pct } => fmt_linear(*px, *pct),
        TrackLength::Expr(node) => fmt_calc(node),
    }
}

fn fmt_track(track: &TrackSize, _pool: &StylePool) -> String {
    match track {
        TrackSize::Single(b) => fmt_breadth(b),
        TrackSize::MinMax(a, b) => {
            let mut out = String::from("minmax(");
            out.push_str(&fmt_breadth(a));
            out.push_str(", ");
            out.push_str(&fmt_breadth(b));
            out.push(')');
            out
        }
        TrackSize::FitContent(lp) => {
            let mut out = String::from("fit-content(");
            out.push_str(&fmt_track_length(lp));
            out.push(')');
            out
        }
    }
}

fn push_grid_sep(out: &mut String) {
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn write_line_names(out: &mut String, names: &[String], index: &mut usize) {
    let Some(group) = names.get(*index) else {
        return;
    };
    *index += 1;
    if group.is_empty() {
        return;
    }
    push_grid_sep(out);
    out.push('[');
    out.push_str(group);
    out.push(']');
}

#[inline(never)]
fn fmt_track_items(items: &[TrackListItem], names: &[String], pool: &StylePool) -> String {
    let mut out = String::new();
    let mut name_index = 0;
    for item in items {
        write_line_names(&mut out, names, &mut name_index);
        match item {
            TrackListItem::Track(size) => {
                push_grid_sep(&mut out);
                out.push_str(&fmt_track(size, pool));
            }
            TrackListItem::Repeat(kind, sizes) => {
                push_grid_sep(&mut out);
                out.push_str("repeat(");
                match kind {
                    TrackRepeatCount::Count(n) => out.push_str(&n.to_string()),
                    TrackRepeatCount::AutoFill => out.push_str("auto-fill"),
                    TrackRepeatCount::AutoFit => out.push_str("auto-fit"),
                }
                out.push_str(", ");
                for size in sizes {
                    write_line_names(&mut out, names, &mut name_index);
                    push_grid_sep(&mut out);
                    out.push_str(&fmt_track(size, pool));
                }
                write_line_names(&mut out, names, &mut name_index);
                out.push(')');
            }
        }
    }
    write_line_names(&mut out, names, &mut name_index);
    out
}

pub(crate) fn fmt_grid_tracks(pool: &StylePool, list: &GridTrackList, names: &[String]) -> String {
    match list {
        GridTrackList::None => "none".to_owned(),
        GridTrackList::Subgrid => names.iter().fold("subgrid".to_owned(), |text, group| {
            if group.starts_with("repeat(") {
                format!("{text} {group}")
            } else {
                format!("{text} [{group}]")
            }
        }),
        GridTrackList::Tracks(items) => fmt_track_items(items, names, pool),
    }
}

fn fmt_auto_tracks(pool: &StylePool, tracks: &[TrackSize]) -> String {
    if tracks.is_empty() {
        "auto".to_owned()
    } else {
        tracks
            .iter()
            .map(|s| fmt_track(s, pool))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[inline(never)]
fn fmt_grid_areas(
    areas: &[crate::computed::grid::GridTemplateArea],
    area_rows: u32,
    area_cols: u32,
) -> String {
    let (rows, cols) = (area_rows as usize, area_cols as usize);
    if rows == 0 || cols == 0 {
        return "none".to_owned();
    }
    let mut grid = vec![vec!["."; cols]; rows];
    for area in areas {
        let r0 = (area.row_start as usize).saturating_sub(1);
        let r1 = (area.row_end as usize).saturating_sub(1).min(rows);
        let c0 = (area.col_start as usize).saturating_sub(1);
        let c1 = (area.col_end as usize).saturating_sub(1).min(cols);
        for r in r0..r1 {
            let Some(line) = grid.get_mut(r) else {
                continue;
            };
            for c in c0..c1 {
                if let Some(cell) = line.get_mut(c) {
                    *cell = area.name.as_str();
                }
            }
        }
    }
    grid.iter()
        .map(|line| format!("\"{}\"", line.join(" ")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn fmt_bg_images(images: &[BgImage], current: ColorRef, pool: &StylePool) -> String {
    if images.is_empty() {
        return "none".to_owned();
    }
    images
        .iter()
        .map(|image| fmt_bg_image(image, current, pool))
        .collect::<Vec<_>>()
        .join(", ")
}

fn pick_str<'a>(cond: bool, when_true: &'a str, when_false: &'a str) -> &'a str {
    if cond {
        when_true
    } else {
        when_false
    }
}

#[inline(never)]
pub(crate) fn fmt_bg_image(image: &BgImage, current: ColorRef, pool: &StylePool) -> String {
    match image {
        BgImage::None => "none".to_owned(),
        BgImage::Raw(r) => r.clone(),
        BgImage::ImageSet(items) => {
            let parts = items
                .iter()
                .map(|item| {
                    let mut out = fmt_bg_image(&item.image, current, pool);
                    if let Some(resolution) = &item.resolution {
                        out.push(' ');
                        out.push_str(resolution);
                    }
                    if let Some(type_fn) = &item.type_fn {
                        out.push(' ');
                        out.push_str(type_fn);
                    }
                    out
                })
                .collect::<Vec<_>>();
            format!("image-set({})", parts.join(", "))
        }
        BgImage::CrossFade(images, progress) => {
            let parts = images
                .iter()
                .map(|image| fmt_bg_image(image, current, pool))
                .collect::<Vec<_>>()
                .join(", ");
            let mut out = format!("-webkit-cross-fade({parts}, ");
            progress.write(&mut out);
            out.push(')');
            out
        }
        BgImage::Url(url) => {
            let mut out = String::from("url(");
            serialize_string(url, &mut out);
            out.push(')');
            out
        }
        BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
            legacy,
        } => {
            if let Some(legacy) = legacy {
                return legacy_gradients::write_legacy(legacy, stops, Some(current), pool);
            }
            let prefix = pick_str(*repeating, "repeating-linear-gradient", "linear-gradient");
            let mut head = String::new();
            if !dir.is_default() {
                dir.write(&mut head);
            }
            write_head(&mut head, interp, stops);
            let mut out = String::from(prefix);
            out.push('(');
            out.push_str(&head);
            out.push_str(&fmt_stops(stops, Some(current), pool));
            out.push(')');
            out
        }
        BgImage::RadialGradient {
            shape,
            position,
            stops,
            repeating,
            interp,
            legacy,
        } => {
            if let Some(legacy) = legacy {
                return legacy_gradients::write_legacy(legacy, stops, Some(current), pool);
            }
            let prefix = pick_str(*repeating, "repeating-radial-gradient", "radial-gradient");
            let mut head = String::new();
            write_radial_shape(*shape, pool, &mut head);
            write_gradient_position(*position, pool, &mut head);
            write_head(&mut head, interp, stops);
            let mut out = String::from(prefix);
            out.push('(');
            out.push_str(&head);
            out.push_str(&fmt_stops(stops, Some(current), pool));
            out.push(')');
            out
        }
        BgImage::ConicGradient {
            from_deg,
            position,
            stops,
            repeating,
            interp,
        } => {
            let prefix = pick_str(*repeating, "repeating-conic-gradient", "conic-gradient");
            let mut head = String::new();
            if *from_deg != 0.0 {
                head.push_str("from ");
                push_num_suffix(&mut head, *from_deg, "deg");
            }
            write_gradient_position(*position, pool, &mut head);
            write_head(&mut head, interp, stops);
            let mut out = String::from(prefix);
            out.push('(');
            out.push_str(&head);
            out.push_str(&fmt_stops(stops, Some(current), pool));
            out.push(')');
            out
        }
    }
}

fn write_head(head: &mut String, interp: &InterpMethod, stops: &[GradientStop]) {
    if *interp != InterpMethod::default_for(stops) {
        if !head.is_empty() {
            head.push(' ');
        }
        interp.write(head);
    }
    if !head.is_empty() {
        head.push_str(", ");
    }
}

fn fmt_stop_pos(position: StopPos, pool: &StylePool) -> String {
    match position {
        StopPos::Lp(lp) => {
            let mut out = String::new();
            write_length(pool, lp, &mut out);
            out
        }
        StopPos::Angle(deg) => fmt_num_suffix(deg, "deg"),
    }
}

pub(crate) fn fmt_stops(
    stops: &[GradientStop],
    current: Option<ColorRef>,
    pool: &StylePool,
) -> String {
    stops
        .iter()
        .map(|stop| {
            let mut out = String::new();
            match stop {
                GradientStop::Hint(position) => out.push_str(&fmt_stop_pos(*position, pool)),
                GradientStop::Stop { color, position } => {
                    write_stop_color(*color, current, pool, &mut out);
                    if let Some(position) = position {
                        out.push(' ');
                        out.push_str(&fmt_stop_pos(*position, pool));
                    }
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join(", ")
}
fn unzoom_f32(value: f32, inv: f32) -> f32 {
    let scaled = value * inv;
    if scaled.is_nan() {
        0.0
    } else {
        scaled.clamp(f32::MIN, f32::MAX)
    }
}

fn unzoom_lp(value: LengthPct, inv: f32) -> LengthPct {
    match value {
        LengthPct::Px(px) => LengthPct::Px(unzoom_f32(px, inv)),
        LengthPct::Calc { px, pct } => LengthPct::Calc {
            px: unzoom_f32(px, inv),
            pct,
        },
        other => other,
    }
}

fn unzoom_transform_length(value: &mut TransformLength, inv: f32) {
    if let TransformLength::Lp(lp) = value {
        *lp = unzoom_lp(*lp, inv);
    }
}

fn scale_pair(x: &mut TransformLength, y: &mut TransformLength, inv: f32) {
    unzoom_transform_length(x, inv);
    unzoom_transform_length(y, inv);
}
pub(crate) fn unzoom_cold(
    effects: &mut EffectsStyle,
    grid: &mut crate::computed::grid::GridStyle,
    inv: f32,
) {
    for s in &mut effects.box_shadows {
        for v in [&mut s.offset_x, &mut s.offset_y, &mut s.blur, &mut s.spread] {
            *v = unzoom_f32(*v, inv);
        }
    }
    for s in &mut effects.text_shadows {
        for v in [&mut s.offset_x, &mut s.offset_y, &mut s.blur] {
            *v = unzoom_f32(*v, inv);
        }
    }
    for op in &mut effects.transforms {
        match op {
            TransformOp::Translate(x, y) => scale_pair(x, y, inv),
            TransformOp::TranslateX(v) | TransformOp::TranslateY(v) => {
                unzoom_transform_length(v, inv);
            }
            TransformOp::TranslateZ(v) | TransformOp::Perspective(v) => *v = unzoom_f32(*v, inv),
            TransformOp::Translate3D(x, y, z) => {
                scale_pair(x, y, inv);
                *z = unzoom_f32(*z, inv);
            }
            _ => {}
        }
    }
    for op in &mut effects.filters {
        match op {
            FilterOp::Blur(v) => *v = unzoom_f32(*v, inv),
            FilterOp::DropShadow {
                offset_x,
                offset_y,
                blur,
                ..
            } => {
                *offset_x = unzoom_f32(*offset_x, inv);
                *offset_y = unzoom_f32(*offset_y, inv);
                *blur = unzoom_f32(*blur, inv);
            }
            _ => {}
        }
    }
    unzoom_track_list(&mut grid.template_columns, inv);
    unzoom_track_list(&mut grid.template_rows, inv);
    unzoom_tracks(&mut grid.auto_columns, inv);
    unzoom_tracks(&mut grid.auto_rows, inv);
}
fn unzoom_tracks(tracks: &mut [TrackSize], inv: f32) {
    for size in tracks {
        unzoom_track(size, inv);
    }
}
fn unzoom_track(size: &mut TrackSize, inv: f32) {
    let scale = |b: &mut GridTrackBreadth| match b {
        GridTrackBreadth::Px(v) => *v = unzoom_f32(*v, inv),
        GridTrackBreadth::Calc(px, _) => *px = unzoom_f32(*px, inv),
        _ => {}
    };
    match size {
        TrackSize::Single(b) => scale(b),
        TrackSize::MinMax(a, b) => {
            scale(a);
            scale(b);
        }
        TrackSize::FitContent(lp) => match lp {
            TrackLength::Px(v) => *v = unzoom_f32(*v, inv),
            TrackLength::Calc { px, .. } => *px = unzoom_f32(*px, inv),
            _ => {}
        },
    }
}
fn unzoom_track_list(list: &mut GridTrackList, inv: f32) {
    if let GridTrackList::Tracks(items) = list {
        for item in items {
            match item {
                TrackListItem::Track(size) => unzoom_track(size, inv),
                TrackListItem::Repeat(_, sizes) => unzoom_tracks(sizes, inv),
            }
        }
    }
}

fn unzoom_lpa(value: LengthPctAuto, inv: f32) -> LengthPctAuto {
    match value {
        LengthPctAuto::Px(px) => LengthPctAuto::Px(unzoom_f32(px, inv)),
        LengthPctAuto::Calc { px, pct } => LengthPctAuto::Calc {
            px: unzoom_f32(px, inv),
            pct,
        },
        LengthPctAuto::FitContentLimit(lp) => LengthPctAuto::FitContentLimit(unzoom_lp(lp, inv)),
        other => other,
    }
}

pub(crate) fn unzoom_style(
    style: &mut ComputedBox,
    rare: &mut RareLayout,
    paint: &mut PaintStyle,
    inv: f32,
) {
    style.width = unzoom_lpa(style.width, inv);
    style.height = unzoom_lpa(style.height, inv);
    style.margin = style.margin.map(|value| unzoom_lpa(value, inv));
    style.padding = style.padding.map(|value| unzoom_lp(value, inv));
    style.border_width = style.border_width.map(|value| unzoom_f32(value, inv));
    style.font_size = unzoom_f32(style.font_size.min(MAX_FONT_SIZE_PX), inv);
    if let LineHeightValue::Px(px) = style.line_height {
        style.line_height = LineHeightValue::Px(unzoom_f32(px, inv));
    }
    rare.inset = rare.inset.map(|value| unzoom_lpa(value, inv));
    rare.min_width = unzoom_lpa(rare.min_width, inv);
    rare.min_height = unzoom_lpa(rare.min_height, inv);
    rare.max_width = unzoom_lpa(rare.max_width, inv);
    rare.max_height = unzoom_lpa(rare.max_height, inv);
    rare.flex_basis = unzoom_lpa(rare.flex_basis, inv);
    if let GapValue::Length(lp) = rare.row_gap {
        rare.row_gap = GapValue::Length(unzoom_lp(lp, inv));
    }
    if let GapValue::Length(lp) = rare.column_gap {
        rare.column_gap = GapValue::Length(unzoom_lp(lp, inv));
    }
    rare.border_spacing = (
        unzoom_f32(rare.border_spacing.0, inv),
        unzoom_f32(rare.border_spacing.1, inv),
    );
    rare.letter_spacing = unzoom_lp(rare.letter_spacing, inv);
    rare.word_spacing = unzoom_lp(rare.word_spacing, inv);
    rare.text_indent = unzoom_lp(rare.text_indent, inv);
    if let TabSize::Length(px) = rare.tab_size {
        rare.tab_size = TabSize::Length(unzoom_f32(px, inv));
    }
    rare.column_width = rare.column_width.map(|px| unzoom_f32(px, inv));
    paint.outline_width = unzoom_f32(paint.outline_width, inv);
    if paint.outline_offset != OUTLINE_OFFSET_INSET {
        paint.outline_offset = unzoom_f32(paint.outline_offset, inv);
    }
    for corner in &mut paint.border_radius {
        corner.x = unzoom_lp(corner.x, inv);
        corner.y = unzoom_lp(corner.y, inv);
    }
}

pub(crate) fn fmt_px(value: f32) -> String {
    fmt_num_suffix(value, "px")
}

pub(crate) fn fmt_lp(pool: &StylePool, value: LengthPct) -> String {
    match value {
        LengthPct::Px(px) => fmt_px(px),
        LengthPct::Pct(pct) => fmt_num_suffix(pct, "%"),
        LengthPct::Calc { px, pct } => fmt_linear(px, pct),
        LengthPct::Expr(id) => fmt_calc(pool.calc_expr(id)),
    }
}

pub(crate) fn fmt_lpa(pool: &StylePool, value: LengthPctAuto) -> String {
    match value {
        LengthPctAuto::Auto => "auto".to_owned(),
        LengthPctAuto::Px(px) => fmt_px(px),
        LengthPctAuto::Pct(pct) => fmt_num_suffix(pct, "%"),
        LengthPctAuto::Calc { px, pct } => fmt_linear(px, pct),
        LengthPctAuto::Expr(id) => fmt_calc(pool.calc_expr(id)),
        LengthPctAuto::CalcSize(id) => fmt_calc(pool.calc_expr(id)),
        LengthPctAuto::MinContent => "min-content".to_owned(),
        LengthPctAuto::MaxContent => "max-content".to_owned(),
        LengthPctAuto::FitContent => "fit-content".to_owned(),
        LengthPctAuto::FitContentLimit(lp) => {
            let mut out = String::from("fit-content(");
            out.push_str(&fmt_lp(pool, lp));
            out.push(')');
            out
        }
        LengthPctAuto::Stretch => "stretch".to_owned(),
        LengthPctAuto::Content => "content".to_owned(),
    }
}

fn push_rgb(out: &mut String, [r, g, b]: [u8; 3]) {
    for (i, component) in [r, g, b].iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        push_i32(out, i32::from(*component));
    }
}

fn fmt_color_ref(color: ColorRef, pool: &StylePool) -> String {
    let mut out = String::new();
    pool.write_color(color, &mut out);
    out
}

pub(crate) fn fmt_color(color: Rgba8) -> String {
    let mut out = String::new();
    push_color(color, &mut out);
    out
}

/// Computed text of a `<color>` value, or None for keywords kept as written.
pub(crate) fn fmt_computed_color(value: &str, limits: &StyleLimits) -> Option<String> {
    let eval = crate::values::calc::EvalContext::default();
    let spec = crate::values::color::parse_specified_color(value, false, &eval, limits)?;
    let mut out = String::new();
    match &spec {
        crate::values::color::SpecifiedColor::Absolute(color) => color.write(&mut out),
        crate::values::color::SpecifiedColor::Expr(_) if !spec.uses_current_color() => spec
            .resolve_with_palette(
                crate::values::color::Color::BLACK,
                false,
                crate::values::color::Color::BLACK,
                &eval,
                limits,
            )
            .write(&mut out),
        _ => return None,
    }
    Some(out)
}

fn fmt_color_or_current(color: ColorRef, paint: &PaintStyle, pool: &StylePool) -> String {
    let color = if color.is_current() {
        paint.color
    } else {
        color
    };
    fmt_color_ref(color, pool)
}

pub(crate) fn fmt_text_wrap(style: &ComputedBox) -> String {
    let mode = TextWrapMode::from_flags(style.flags);
    let style_word = style.text_wrap.as_str();
    match (mode, style.text_wrap) {
        (TextWrapMode::Wrap, TextWrapStyle::Auto) => "wrap".to_owned(),
        (TextWrapMode::Nowrap, TextWrapStyle::Auto) => "nowrap".to_owned(),
        (TextWrapMode::Wrap, _) => style_word.to_owned(),
        (TextWrapMode::Nowrap, _) => {
            let mut out = String::from("nowrap ");
            out.push_str(style_word);
            out
        }
    }
}

pub(crate) fn fmt_line_height(value: Option<f32>) -> String {
    value.map_or_else(|| "normal".to_owned(), fmt_px)
}

pub(crate) fn fmt_z_index(value: Option<i32>) -> String {
    value.map_or_else(|| "auto".to_owned(), fmt_i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::StyleLimits;
    use crate::values::calc::{parse_length_or_pct_tree_with, AnchorFunctions, CalcLength, EvalContext};

    #[test]
    fn stored_custom_property_text_is_already_closed() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let resolve = |inline: &str, sheet: &str| {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", inline);
            dom.append_child(dom.root(), node);
            let (media, config) = (DefaultMediaEnv::default(), crate::SandConfig::default());
            let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[sheet]);
            let id = styles.style_for(node.as_usize());
            let get = |prop: &str| styles.pool.serialize_property(id, prop);
            (get("--x"), get("width"))
        };
        for (value, expected) in [
            ("a (b) \"c\"", Some("a (b) \"c\"")),
            ("(", Some("()")),
            ("f([{", Some("f([{}])")),
            ("(\"a)", Some("(\"a)\")")),
            ("'a", Some("'a'")),
            ("\"a\\", Some("\"a\\\n\"")),
            ("a /* b", Some("a")),
            ("(a /* b", Some("(a)")),
            ("url(a", Some("url(a)")),
            ("'a\\", Some("'a\\\n'")),
            ("a\\", Some("a\\\u{FFFD}")),
            (")", None),
            ("(]", None),
            ("a ) b", None),
            ("url(a b)", None),
            ("\"a\nb\"", None),
        ] {
            let (text, _) = resolve(&format!("--x: {value}"), "");
            assert_eq!(text.as_deref(), expected, "{value}");
            let Some(expected) = expected else {
                continue;
            };
            let sheet = format!("p {{ --x: {expected}; }} div {{ width: 7px }}");
            assert_eq!(resolve("", &sheet).1.as_deref(), Some("7px"), "{value}");
        }
    }

    #[test]
    fn serialized_custom_property_with_var_cannot_inject_rules() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let mut dom = TestDom::new();
        let a = dom.create_element("div");
        dom.set_attr(a, "class", "a");
        dom.set_attr(
            a,
            "style",
            "--b: ); --a: (var(--b) } .b { color: rgb(255, 0, 0) }",
        );
        let b = dom.create_element("div");
        dom.set_attr(b, "class", "b");
        dom.append_child(dom.root(), a);
        dom.append_child(dom.root(), b);
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
        let id = first.style_for(a.as_usize());
        assert_eq!(first.pool.serialize_property(id, "--b"), None);
        assert_eq!(first.pool.serialize_property(id, "--a"), None);
        assert_eq!(
            first.pool.serialize_property(id, "color").as_deref(),
            Some("rgb(0, 0, 0)")
        );
    }

    #[test]
    fn a_deeply_nested_var_result_is_kept() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let nested = |depth: usize| format!("{}x{}", "(".repeat(depth), ")".repeat(depth));
        let resolve = |inline: &str| {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", inline);
            dom.append_child(dom.root(), node);
            let (media, config) = (DefaultMediaEnv::default(), crate::SandConfig::default());
            let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
            let id = styles.style_for(node.as_usize());
            styles.pool.serialize_property(id, "--a")
        };
        let deep = format!("--b: {}; --a: (var(--b))", nested(300));
        assert_eq!(resolve(&deep), Some(format!("({})", nested(300))));
    }

    #[test]
    fn serializing_a_dense_custom_property_returns_the_stored_text() {
        let mut pool = StylePool::new();
        let mut style = pool.inherit_from(StyleId::INITIAL);
        let name = pool.intern_atom("--x");
        let value = format!("{}(", "a,".repeat(64 * 1024));
        style.custom_props = pool.set_custom_prop(CustomPropsId(0), name, value.as_str());
        let id = pool.intern_box(style);
        assert_eq!(
            pool.serialize_property(id, "--x").as_deref(),
            Some(value.as_str())
        );
    }

    fn intern_anchor(pool: &mut StylePool, input: &str) -> Option<CalcExprId> {
        let anchors = AnchorFunctions {
            anchor: true,
            anchor_size: true,
        };
        let tree = parse_length_or_pct_tree_with(
            input,
            &EvalContext::default(),
            &StyleLimits::default(),
            anchors,
        )?;
        match tree {
            CalcLength::Expr(node) => Some(pool.intern_calc_expr(node)),
            _ => None,
        }
    }

    fn serialize_width(input: &str) -> Option<String> {
        let mut pool = StylePool::new();
        let id = intern_anchor(&mut pool, input)?;
        let mut style = pool.inherit_from(StyleId::INITIAL);
        style.width = LengthPctAuto::Expr(id);
        let sid = pool.intern_box(style);
        pool.serialize_property(sid, "width")
    }

    fn serialize_left(input: &str) -> Option<String> {
        let mut pool = StylePool::new();
        let id = intern_anchor(&mut pool, input)?;
        let rare_id = pool.intern_rare_layout(RareLayout {
            inset: [
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Expr(id),
            ],
            ..RareLayout::default()
        });
        let mut style = pool.inherit_from(StyleId::INITIAL);
        style.rare_layout = rare_id;
        let sid = pool.intern_box(style);
        pool.serialize_property(sid, "left")
    }

    #[test]
    fn anchor_serialization_matches_stylo() {
        // WPT css-anchor-position/anchor-size-parse-valid.html expected values.
        assert_eq!(
            serialize_width("anchor-size(--foo width)").as_deref(),
            Some("anchor-size(--foo width)")
        );
        assert_eq!(
            serialize_width("anchor-size(width --foo, calc(50% + 1px))").as_deref(),
            Some("anchor-size(--foo width, calc(50% + 1px))")
        );
        assert_eq!(
            serialize_width("anchor-size()").as_deref(),
            Some("anchor-size()")
        );
        assert_eq!(
            serialize_width("anchor-size(10px)").as_deref(),
            Some("anchor-size(10px)")
        );
        assert_eq!(
            serialize_width("anchor-size(--a1)").as_deref(),
            Some("anchor-size(--a1)")
        );
        assert_eq!(
            serialize_width("calc(anchor-size(--a1)*2)").as_deref(),
            Some("calc(2 * anchor-size(--a1))")
        );
        assert_eq!(
            serialize_width("calc((anchor-size(--foo width) + anchor-size(--bar height)) / 2)")
                .as_deref(),
            Some("calc(0.5 * (anchor-size(--foo width) + anchor-size(--bar height)))")
        );
        assert_eq!(
            serialize_width("anchor-size(--foo width, calc(0.5 * anchor-size(--bar height)))")
                .as_deref(),
            Some("anchor-size(--foo width, calc(0.5 * anchor-size(--bar height)))")
        );
        assert_eq!(
            serialize_width("calc(anchor-size(--foo width, 1px) + 10%)").as_deref(),
            Some("calc(10% + anchor-size(--foo width, 1px))")
        );
        // WPT css-anchor-position/anchor-parse-valid.html expected values.
        assert_eq!(
            serialize_left("anchor(calc(50%) --foo)").as_deref(),
            Some("anchor(--foo 50%)")
        );
        assert_eq!(
            serialize_left("anchor(inside, 1px)").as_deref(),
            Some("anchor(inside, 1px)")
        );
        assert_eq!(
            serialize_left("anchor(--foo left, 0)").as_deref(),
            Some("anchor(--foo left, 0px)")
        );
        assert_eq!(
            serialize_left("anchor(--foo top, calc(0.5 * anchor(--bar bottom)))").as_deref(),
            Some("anchor(--foo top, calc(0.5 * anchor(--bar bottom)))")
        );
        assert_eq!(
            serialize_left("anchor(--foo left, anchor(--bar left, anchor(--baz right)))")
                .as_deref(),
            Some("anchor(--foo left, anchor(--bar left, anchor(--baz right)))")
        );
        assert_eq!(
            serialize_left("calc(anchor(--a1 left)*4)").as_deref(),
            Some("calc(4 * anchor(--a1 left))")
        );
        assert_eq!(
            serialize_left("calc((anchor(--foo top) + anchor(--bar bottom)) / 2)").as_deref(),
            Some("calc(0.5 * (anchor(--foo top) + anchor(--bar bottom)))")
        );
        assert_eq!(
            serialize_left("calc(anchor(--foo left, 1px) + 10%)").as_deref(),
            Some("calc(10% + anchor(--foo left, 1px))")
        );
    }

    #[test]
    fn color_scheme_serializes_none_and_only() {
        for (bits, expected) in [
            (0, "normal"),
            (COLOR_SCHEME_NONE, "none"),
            (COLOR_SCHEME_NONE | COLOR_SCHEME_ONLY, "none only"),
            (COLOR_SCHEME_LIGHT | COLOR_SCHEME_ONLY, "light only"),
            (COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK, "light dark"),
        ] {
            let flags = u32::from(bits) << FLAG_COLOR_SCHEME_SHIFT;
            assert_eq!(
                fmt_color_scheme(&StylePool::new(), flags, FontFamilyId(0)),
                expected
            );
        }
    }

    #[test]
    fn max_sizes_serialize_auto_as_none() {
        let pool = StylePool::new();
        let initial = StyleId::INITIAL;
        let cases = [
            ("max-block-size", "none"),
            ("max-inline-size", "none"),
            ("max-width", "none"),
            ("max-height", "none"),
            ("min-block-size", "auto"),
            ("min-inline-size", "auto"),
            ("min-width", "auto"),
            ("min-height", "auto"),
            ("width", "auto"),
            ("height", "auto"),
        ];
        for (name, expected) in cases {
            assert_eq!(
                pool.serialize_property(initial, name).as_deref(),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn serialized_url_cannot_inject_rules_on_reparse() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        use crate::limits::SandConfig;

        let mut dom = TestDom::new();
        let a = dom.create_element("div");
        dom.set_attr(a, "class", "a");
        let b = dom.create_element("div");
        dom.set_attr(b, "class", "b");
        dom.append_child(dom.root(), a);
        dom.append_child(dom.root(), b);
        let css =
            ".a { background-image: url(\"x\\\n); } .b { color: rgb(255, 0, 0); } .c { /*(\"); }";
        let cfg = SandConfig::default();
        let first = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &cfg,
            &[css],
        );
        let ser = first
            .pool
            .serialize_property(first.style_for(a.as_usize()), "background-image")
            .unwrap();
        assert!(!ser.contains('\n'));
        let reparsed = format!(".a {{ background-image: {ser}; }}");
        let second = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &cfg,
            &[&reparsed],
        );
        assert_eq!(
            second
                .pool
                .serialize_property(second.style_for(b.as_usize()), "color")
                .as_deref(),
            Some("rgb(0, 0, 0)")
        );
        let pool = StylePool::new();
        let plain = fmt_bg_image(
            &BgImage::Url("https://example.com/a.png".into()),
            ColorRef::BLACK,
            &pool,
        );
        assert_eq!(plain, "url(\"https://example.com/a.png\")");
    }

    #[test]
    fn zoom_scaling_keeps_lengths_finite_and_ordinary_values_unchanged() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        use crate::limits::SandConfig;

        let mut dom = TestDom::new();
        let root = dom.root();
        let div = dom.create_element("div");
        dom.append_child(root, div);
        let css = "div { zoom: 1e-40; outline-offset: 1e40px; }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &[css],
        );
        let id = styles.style_for(div.as_usize());
        assert_ne!(
            styles
                .pool
                .serialize_property(id, "outline-offset")
                .as_deref(),
            Some("inset")
        );
        assert_eq!(
            styles.pool.serialize_property(id, "padding-top").as_deref(),
            Some("0px")
        );

        let mut dom2 = TestDom::new();
        let r2 = dom2.root();
        let a = dom2.create_element("div");
        let b = dom2.create_element("div");
        dom2.set_attr(a, "class", "z");
        dom2.set_attr(b, "class", "z");
        dom2.append_child(r2, a);
        dom2.append_child(a, b);
        let styles2 = resolve_document(
            &dom2,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &[".z { zoom: 1e20; border-top-style: solid; }"],
        );
        let bid = styles2.style_for(b.as_usize());
        assert!(styles2.pool.effective_zoom(bid).is_finite());
        assert!(styles2.pool.get(bid).font_size.is_finite());
        assert!(styles2.pool.get(bid).border_width[0].is_finite());

        let mut dom3 = TestDom::new();
        let d3 = dom3.create_element("div");
        dom3.append_child(dom3.root(), d3);
        let styles3 = resolve_document(
            &dom3,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &["div { zoom: 2; padding-top: 10px; outline-offset: 4px; }"],
        );
        let id3 = styles3.style_for(d3.as_usize());
        assert_eq!(
            styles3
                .pool
                .serialize_property(id3, "padding-top")
                .as_deref(),
            Some("10px")
        );
        assert_eq!(
            styles3
                .pool
                .serialize_property(id3, "outline-offset")
                .as_deref(),
            Some("4px")
        );
        assert_eq!(clamp_zoom(0.5), 0.5);
    }

    #[test]
    fn font_family_serialization_parses_back() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        for (input, expected) in [
            ("\"-\"", "\"-\""),
            ("\"-1\"", "\"-1\""),
            ("\"- a\"", "\"- a\""),
            ("\"Times New Roman\"", "Times New Roman"),
            ("Arial, sans-serif", "Arial, sans-serif"),
        ] {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", &format!("font-family: {input}"));
            dom.append_child(dom.root(), node);
            let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
            let ser = first
                .pool
                .serialize_property(first.style_for(node.as_usize()), "font-family")
                .unwrap();
            assert_eq!(ser, expected, "input {input}");
            let mut again = TestDom::new();
            let node2 = again.create_element("div");
            again.set_attr(node2, "style", &format!("font-family: {ser}"));
            again.append_child(again.root(), node2);
            let second = resolve_document(&again, &media, &fonts, &cfg, &[]);
            assert_eq!(
                second
                    .pool
                    .serialize_property(second.style_for(node2.as_usize()), "font-family")
                    .as_deref(),
                Some(expected),
                "input {input}"
            );
        }
    }

    #[test]
    fn container_name_serialization_parses_back() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        for (input, expected) in [
            ("\\31 a", "\\31 a"),
            ("a\\ b", "a\\ b"),
            ("a\\\0", "a\u{FFFD}"),
            ("\\61  b", "a b"),
        ] {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", &format!("container-name: {input}"));
            dom.append_child(dom.root(), node);
            let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
            let ser = first
                .pool
                .serialize_property(first.style_for(node.as_usize()), "container-name")
                .unwrap();
            assert_eq!(ser, expected, "input {input}");
            let mut again = TestDom::new();
            let node2 = again.create_element("div");
            again.set_attr(node2, "style", &format!("container-name: {ser}"));
            again.append_child(again.root(), node2);
            let second = resolve_document(&again, &media, &fonts, &cfg, &[]);
            assert_eq!(
                second
                    .pool
                    .serialize_property(second.style_for(node2.as_usize()), "container-name")
                    .as_deref(),
                Some(expected),
                "input {input}"
            );
        }
    }

    #[test]
    fn gradient_position_with_side_offsets_round_trips() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        for (declaration, expected) in [
            (
                "radial-gradient(at left 10px top 20px, red, blue)",
                "radial-gradient(at 10px 20px, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "conic-gradient(from 45deg at right 30% bottom 10px, red, blue)",
                "conic-gradient(from 45deg at 70% calc(100% - 10px), rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
        ] {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.append_child(dom.root(), node);
            let sheet = format!("div {{ background-image: {declaration} }}");
            let first = resolve_document(&dom, &media, &fonts, &cfg, &[&sheet]);
            let ser = first
                .pool
                .serialize_property(first.style_for(node.as_usize()), "background-image")
                .unwrap();
            assert_eq!(ser, expected);
            let second = resolve_document(
                &dom,
                &media,
                &fonts,
                &cfg,
                &[&format!("div {{ background-image: {ser} }}")],
            );
            assert_eq!(
                second
                    .pool
                    .serialize_property(second.style_for(node.as_usize()), "background-image")
                    .as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn custom_list_style_names_and_span_names_serialize() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        let get = |decl: &str, prop: &str| {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", decl);
            dom.append_child(dom.root(), node);
            let styles = resolve_document(&dom, &media, &fonts, &cfg, &[]);
            styles
                .pool
                .serialize_property(styles.style_for(node.as_usize()), prop)
        };
        assert_eq!(
            get("list-style-type: foo", "list-style-type").as_deref(),
            Some("foo")
        );
        assert_eq!(
            get("list-style: foo", "list-style-type").as_deref(),
            Some("foo")
        );
        for (input, expected) in [
            ("disc", "disc"),
            ("lower-latin", "lower-latin"),
            ("'a\\'b'", "\"a'b\""),
            ("\\66oo", "foo"),
            ("disc; list-style-type: \"a\"b\"", "disc"),
        ] {
            let got = get(&format!("list-style-type: {input}"), "list-style-type");
            assert_eq!(got.as_deref(), Some(expected), "{input}");
        }
        assert_eq!(
            get("grid-row-start: span foo", "grid-row-start").as_deref(),
            Some("span foo")
        );
        assert_eq!(
            get("grid-row-start: span 2 foo", "grid-row-start").as_deref(),
            Some("span 2 foo")
        );
        let repeated = "1px [a] repeat(1, [b] 2px [c]) [d] 3px";
        for (property, input, expected) in [
            ("grid-template-columns", "[a] 1px [b]", "[a] 1px [b]"),
            ("grid-template-columns", repeated, repeated),
            ("grid-template-areas", "\"first ...\"", "\"first .\""),
            ("grid-template-areas", "\"a\" \".\"", "\"a\" \".\""),
            ("grid-auto-flow", "row dense", "dense"),
            ("grid-auto-flow", "dense row", "dense"),
        ] {
            let got = get(&format!("{property}: {input}"), property);
            assert_eq!(got.as_deref(), Some(expected), "{property}: {input}");
        }
    }

    #[test]
    fn serialized_font_url_ident_and_string_values_round_trip() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
        let cfg = crate::SandConfig::default();
        let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
        let serialize = |prop: &str, value: &str| {
            let mut dom = TestDom::new();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", &format!("{prop}: {value}"));
            dom.append_child(dom.root(), node);
            let styles = resolve_document(&dom, &media, &fonts, &cfg, &[]);
            styles
                .pool
                .serialize_property(styles.style_for(node.as_usize()), prop)
                .unwrap()
        };
        let cases = [
            ("font-family", "\"Times New Roman\"", "serif"),
            ("font-family", "\"a\\\"b\"", "serif"),
            ("font-family", "\"a\\\\b\"", "serif"),
            ("font-family", "\"a\\a b\"", "serif"),
            ("font-family", "\"a\\\nb\"", "serif"),
            ("font-family", "\"inherit foo\"", "serif"),
            ("font-family", "\"revert-rule\"", "serif"),
            ("font-family", "\"default foo\"", "serif"),
            ("font-family", "\"serif sans-serif\"", "serif"),
            ("background-image", "url(\"a\\\"b.png\")", "none"),
            ("background-image", "url(\"a\\a b.png\")", "none"),
            ("background-image", "url(\"a\\\nb.png\")", "none"),
            ("container-name", "\\31 a", "none"),
            ("container-name", "a\\ b", "none"),
            ("container-name", "a\\a b", "none"),
            ("hyphenate-character", "\"a\\\"b\"", "auto"),
            ("hyphenate-character", "\"a\\a b\"", "auto"),
            ("hyphenate-character", "\"a\\\nb\"", "auto"),
        ];
        for (prop, input, initial) in cases {
            let ser = serialize(prop, input);
            assert_ne!(ser, initial, "{prop}: {input}");
            assert_eq!(serialize(prop, &ser), ser, "{prop}: {input} -> {ser}");
        }
    }

    #[test]
    fn huge_grid_repeat_serializes_compact() {
        let pool = crate::computed::StylePool::new();
        let list = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(10_000_000),
            vec![TrackSize::Single(GridTrackBreadth::Px(10.0))],
        )]);
        assert_eq!(fmt_grid_tracks(&pool, &list, &[]), "repeat(10000000, 10px)");
    }
}

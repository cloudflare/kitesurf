// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM-style computed value serialization for StylePool entries.

use crate::computed::bg_filters::{
    write_filter_list, write_stop_color, BgImage, GradientStop, InterpMethod, StopPos,
};
use crate::computed::grid::{
    GridLine, GridTrackBreadth, GridTrackList, TrackListItem, TrackRepeatCount, TrackSize,
};
use crate::computed::shapes::write_clip_path;
use crate::computed::shadows_transforms::{write_box_shadows, write_text_shadows, write_transform};
use crate::computed::types::*;
use crate::computed::StylePool;
use crate::limits::MAX_GRID_TRACKS;
use crate::properties::{
    lookup_property, property_meta, resolve_logical_property, PropertyId, ValueGrammar,
};
use crate::values::calc::{AnchorSide, CalcNode};
use crate::values::color::Color;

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

    fn serialize_standard(&self, id: StyleId, prop: &str) -> Option<String> {
        let style = self.get(id);
        let prop_id = lookup_property(prop).map(|prop_id| {
            let physical = resolve_logical_property(prop_id, style.writing_mode, style.direction);
            (prop_id, physical)
        });
        let prop = match prop_id {
            Some((_, physical)) => property_meta(physical).name,
            None => prop,
        };
        if let Some((_, physical)) = prop_id {
            if property_meta(physical).grammar == ValueGrammar::Ext {
                let value = self
                    .ext_value(style.ext, physical)
                    .cloned()
                    .or_else(|| crate::properties::ext::initial_value(self, physical))?;
                let paint = self.paint(style.paint);
                let current = paint
                    .color_full
                    .unwrap_or_else(|| Color::from_rgba8(paint.color.0));
                let mut out = String::new();
                let is_caret_auto = physical == PropertyId::CaretColor
                    && matches!(value, crate::properties::ext::ExtValue::Keyword("auto"));
                if is_caret_auto {
                    current.write(&mut out);
                } else {
                    value.write_with_current(self, current, &mut out);
                }
                return Some(out);
            }
        }
        let rare = self.rare_layout(style.rare_layout);
        let paint = self.paint(style.paint);
        let grid = self.grid(rare.grid);
        let effects = self.effects(paint.effects);
        let value = match prop {
            "display" => style.display.as_str().to_owned(),
            "position" => style.position.as_str().to_owned(),
            "float" => style.float.as_str().to_owned(),
            "clear" => style.clear.as_str().to_owned(),
            "box-sizing" => style.box_sizing.as_str().to_owned(),
            "writing-mode" => style.writing_mode.as_str().to_owned(),
            "direction" => style.direction.as_str().to_owned(),
            "width" => fmt_lpa(self, style.width),
            "height" => fmt_lpa(self, style.height),
            "margin-top" => fmt_lpa(self, style.margin[0]),
            "margin-right" => fmt_lpa(self, style.margin[1]),
            "margin-bottom" => fmt_lpa(self, style.margin[2]),
            "margin-left" => fmt_lpa(self, style.margin[3]),
            "padding-top" => fmt_lp(self, rare.padding[0]),
            "padding-right" => fmt_lp(self, rare.padding[1]),
            "padding-bottom" => fmt_lp(self, rare.padding[2]),
            "padding-left" => fmt_lp(self, rare.padding[3]),
            "border-top-width" => fmt_px(style.border_width[0]),
            "border-right-width" => fmt_px(style.border_width[1]),
            "border-bottom-width" => fmt_px(style.border_width[2]),
            "border-left-width" => fmt_px(style.border_width[3]),
            "border-top-style" => paint.border_style[0].as_str().to_owned(),
            "border-right-style" => paint.border_style[1].as_str().to_owned(),
            "border-bottom-style" => paint.border_style[2].as_str().to_owned(),
            "border-left-style" => paint.border_style[3].as_str().to_owned(),
            "border-top-color" => fmt_opt_color(paint.border_color[0]),
            "border-right-color" => fmt_opt_color(paint.border_color[1]),
            "border-bottom-color" => fmt_opt_color(paint.border_color[2]),
            "border-left-color" => fmt_opt_color(paint.border_color[3]),
            "overflow-x" => style.overflow_x.as_str().to_owned(),
            "overflow-y" => style.overflow_y.as_str().to_owned(),
            "color" => {
                if let Some(color) = paint.color_full {
                    let mut out = String::new();
                    color.write(&mut out);
                    out
                } else {
                    fmt_color(paint.color)
                }
            }
            "background-color" => fmt_color(paint.background_color),
            "opacity" => fmt_num(paint.opacity),
            "visibility" => paint.visibility.as_str().to_owned(),
            "font-size" => fmt_px(style.font_size),
            "font-weight" => fmt_num(style.font_weight),
            "font-style" => fmt_font_style(style.font_style),
            "line-height" => fmt_line_height(style.line_height_px()),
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
                    rare.line_clamp.to_string()
                }
            }
            "z-index" => fmt_z_index(rare.z_index),
            "order" => rare.order.to_string(),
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
            "background-image" => fmt_bg_images(&effects.background_images, paint.color),
            "border-collapse" => rare.border_collapse.as_str().to_owned(),
            "border-spacing" => fmt_border_spacing(rare.border_spacing),
            "border-top-left-radius" => fmt_corner(self, paint.border_radius[0]),
            "border-top-right-radius" => fmt_corner(self, paint.border_radius[1]),
            "border-bottom-right-radius" => fmt_corner(self, paint.border_radius[2]),
            "border-bottom-left-radius" => fmt_corner(self, paint.border_radius[3]),
            "bottom" => fmt_lpa(self, rare.inset[2]),
            "box-shadow" => write_box_shadows(&effects.box_shadows, paint.color),
            "caption-side" => rare.caption_side.as_str().to_owned(),
            "clip-path" => write_clip_path(self, effects.clip_path.as_ref()),
            "color-scheme" => {
                let bits = (style.flags & FLAG_COLOR_SCHEME_MASK) >> FLAG_COLOR_SCHEME_SHIFT;
                if bits == 0 {
                    return None;
                }
                fmt_color_scheme(style.flags)
            }
            "column-count" => {
                if rare.column_count == 0 {
                    "auto".to_owned()
                } else {
                    rare.column_count.to_string()
                }
            }
            "column-width" => rare.column_width.map_or_else(|| "auto".to_owned(), fmt_px),
            "container-name" => fmt_container_name(self, rare.container_name),
            "container-type" => match rare.container_type {
                1 => "inline-size".to_owned(),
                2 => "size".to_owned(),
                _ => "normal".to_owned(),
            },
            "filter" => write_filter_list(&effects.filters, paint.color),
            "font-family" => fmt_font_family(self, style),
            "grid-auto-columns" => fmt_auto_tracks(self, &grid.auto_columns),
            "grid-auto-rows" => fmt_auto_tracks(self, &grid.auto_rows),
            "grid-auto-flow" => match grid.auto_flow {
                crate::computed::grid::GridAutoFlow::Row => "row".to_owned(),
                crate::computed::grid::GridAutoFlow::Column => "column".to_owned(),
                crate::computed::grid::GridAutoFlow::RowDense => "row dense".to_owned(),
                crate::computed::grid::GridAutoFlow::ColumnDense => "column dense".to_owned(),
            },
            "grid-column-start" => fmt_grid_line(&grid.col_start),
            "grid-column-end" => fmt_grid_line(&grid.col_end),
            "grid-row-start" => fmt_grid_line(&grid.row_start),
            "grid-row-end" => fmt_grid_line(&grid.row_end),
            "grid-template-areas" => fmt_grid_areas(&grid.areas),
            "grid-template-columns" => fmt_grid_tracks(self, &grid.template_columns),
            "grid-template-rows" => fmt_grid_tracks(self, &grid.template_rows),
            "left" => fmt_lpa(self, rare.inset[3]),
            "letter-spacing" => {
                if is_zero_lp(rare.letter_spacing) {
                    "normal".to_owned()
                } else {
                    fmt_lp(self, rare.letter_spacing)
                }
            }
            "word-spacing" => fmt_lp(self, rare.word_spacing),
            "line-break" => style.line_break.as_str().to_owned(),
            "list-style-type" => {
                if rare.list_style_type == ListStyleType::Other {
                    return None;
                }
                rare.list_style_type.as_str().to_owned()
            }
            "max-height" => fmt_lpa(self, rare.max_height),
            "max-width" => fmt_lpa(self, rare.max_width),
            "min-height" => fmt_lpa(self, rare.min_height),
            "min-width" => fmt_lpa(self, rare.min_width),
            "mix-blend-mode" => paint.mix_blend_mode.as_str().to_owned(),
            "orphans" => rare.orphans.to_string(),
            "widows" => rare.widows.to_string(),
            "overflow-wrap" => style.overflow_wrap.as_str().to_owned(),
            "right" => fmt_lpa(self, rare.inset[1]),
            "tab-size" => fmt_tab_size(rare.tab_size),
            "table-layout" => rare.table_layout.as_str().to_owned(),
            "text-decoration-color" => fmt_opt_color(paint.text_decoration_color),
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
            "text-shadow" => write_text_shadows(&effects.text_shadows, paint.color),
            "top" => fmt_lpa(self, rare.inset[0]),
            "transform" => write_transform(&effects.transforms),
            "word-break" => style.word_break.as_str().to_owned(),
            "outline-color" => fmt_opt_color(paint.outline_color),
            "outline-offset" => fmt_px(paint.outline_offset),
            _ => return None,
        };
        Some(value)
    }
}

pub(crate) fn fmt_num(value: f32) -> String {
    let mut out = String::new();
    crate::values::color::serialize::write_f32(&mut out, canon_f32(value));
    out
}

pub(crate) fn push_color(color: Rgba8, out: &mut String) {
    out.push_str(&fmt_color(color));
}

pub(crate) fn write_calc(px: f32, pct: f32, out: &mut String) {
    if pct == 0.0 {
        out.push_str(&format!("{}px", fmt_num(px)));
        return;
    }
    if px == 0.0 {
        out.push_str(&format!("{}%", fmt_num(pct)));
        return;
    }
    let op = if px < 0.0 { " -" } else { " +" };
    out.push_str(&format!(
        "calc({}%{} {}px)",
        fmt_num(pct),
        op,
        fmt_num(px.abs())
    ));
}

pub(crate) fn write_lp(value: LengthPct, out: &mut String) {
    match value {
        LengthPct::Px(px) => out.push_str(&format!("{}px", fmt_num(px))),
        LengthPct::Pct(pct) => out.push_str(&format!("{}%", fmt_num(pct))),
        LengthPct::Calc { px, pct } => write_calc(px, pct, out),
        LengthPct::Expr(_) => out.push_str("0px"),
    }
}

fn write_sum_items(items: &[CalcNode], out: &mut String) {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(" + ");
        }
        write_calc_node(item, out);
    }
}

fn write_anchor_side(side: AnchorSide, out: &mut String) {
    match side {
        AnchorSide::Keyword(keyword) => out.push_str(keyword.as_str()),
        AnchorSide::Percentage(pct) => out.push_str(&format!("{}%", fmt_num(pct))),
    }
}

pub(crate) fn write_calc_node(node: &CalcNode, out: &mut String) {
    match node {
        CalcNode::Linear { px, pct } => write_calc(*px, *pct, out),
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
                write_calc_node(item, out);
            }
            out.push(')');
        }
        CalcNode::Sum(items) => {
            out.push_str("calc(");
            write_sum_items(items, out);
            out.push(')');
        }
        CalcNode::Scale { factor, child } => {
            out.push_str(&format!("calc({} * ", fmt_num(*factor)));
            match child.as_ref() {
                CalcNode::Sum(items) => {
                    out.push('(');
                    write_sum_items(items, out);
                    out.push(')');
                }
                other => write_calc_node(other, out),
            }
            out.push(')');
        }
        CalcNode::Anchor(anchor) => {
            out.push_str("anchor(");
            if let Some(target) = &anchor.target {
                out.push_str(target);
                out.push(' ');
            }
            write_anchor_side(anchor.side, out);
            if let Some(fallback) = &anchor.fallback {
                out.push_str(", ");
                write_calc_node(fallback, out);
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
                write_calc_node(fallback, out);
            }
            out.push(')');
        }
    }
}

pub(crate) fn write_length(pool: &StylePool, value: LengthPct, out: &mut String) {
    match value {
        LengthPct::Px(px) => out.push_str(&format!("{}px", fmt_num(px))),
        LengthPct::Pct(pct) => out.push_str(&format!("{}%", fmt_num(pct))),
        LengthPct::Calc { px, pct } => write_calc(px, pct, out),
        LengthPct::Expr(id) => write_calc_node(pool.calc_expr(id), out),
    }
}

fn fmt_linear(px: f32, pct: f32) -> String {
    let mut out = String::new();
    write_calc(px, pct, &mut out);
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
                format!("oblique {}deg", fmt_num(style.degrees()))
            }
        }
    }
}

fn fmt_aspect_ratio(value: AspectRatio) -> String {
    match (value.auto, value.ratio) {
        (true, None) => "auto".to_owned(),
        (false, None) => "auto".to_owned(),
        (auto, Some((w, h))) => {
            let ratio = format!("{} / {}", fmt_num(w), fmt_num(h));
            if auto {
                format!("auto {ratio}")
            } else {
                ratio
            }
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
        format!("{} {}", fmt_px(x), fmt_px(y))
    }
}

fn is_zero_lp(value: LengthPct) -> bool {
    match value {
        LengthPct::Px(v) | LengthPct::Pct(v) => v == 0.0,
        LengthPct::Calc { px, pct } => px == 0.0 && pct == 0.0,
        LengthPct::Expr(_) => false,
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
        format!("{} {}", fmt_lp(pool, corner.x), fmt_lp(pool, corner.y))
    }
}

fn fmt_color_scheme(flags: u32) -> String {
    let bits = (flags & FLAG_COLOR_SCHEME_MASK) >> FLAG_COLOR_SCHEME_SHIFT;
    let light = bits & u32::from(COLOR_SCHEME_LIGHT) != 0;
    let dark = bits & u32::from(COLOR_SCHEME_DARK) != 0;
    match (light, dark) {
        (false, false) => "normal".to_owned(),
        (true, false) => "light".to_owned(),
        (false, true) => "dark".to_owned(),
        (true, true) => "light dark".to_owned(),
    }
}

fn fmt_container_name(pool: &StylePool, id: FontFamilyId) -> String {
    let names = pool.font_families(id);
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(" ")
    }
}

fn fmt_font_family(pool: &StylePool, style: &ComputedBox) -> String {
    let mut out: Vec<String> = pool
        .font_families(style.font_family)
        .iter()
        .map(|name| fmt_family_name(name))
        .collect();
    if out.is_empty() || style.generic_family != GenericFamily::Serif {
        out.push(style.generic_family.as_str().to_owned());
    }
    out.join(", ")
}

fn fmt_family_name(name: &str) -> String {
    let wide = matches!(
        name.to_ascii_lowercase().as_str(),
        "initial"
            | "inherit"
            | "unset"
            | "revert"
            | "revert-layer"
            | "revert-rule"
            | "default"
            | "serif"
            | "sans-serif"
            | "monospace"
            | "cursive"
            | "fantasy"
            | "system-ui"
    );
    let valid = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        && name.split_ascii_whitespace().all(|part| {
            part.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        });
    if wide || !valid {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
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

fn fmt_grid_line(line: &GridLine) -> String {
    match line {
        GridLine::Auto => "auto".to_owned(),
        GridLine::Number(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
        GridLine::Named(name, None) => name.clone(),
        GridLine::Named(name, Some(n)) => format!("{n} {name}"),
        GridLine::SpanNamed(n, name) => format!("span {n} {name}"),
    }
}

fn fmt_breadth(b: &GridTrackBreadth) -> String {
    match b {
        GridTrackBreadth::Auto => "auto".to_owned(),
        GridTrackBreadth::MinContent => "min-content".to_owned(),
        GridTrackBreadth::MaxContent => "max-content".to_owned(),
        GridTrackBreadth::Px(v) => fmt_px(*v),
        GridTrackBreadth::Pct(v) => format!("{}%", fmt_num(*v)),
        GridTrackBreadth::Calc(px, pct) => fmt_linear(*px, *pct),
        GridTrackBreadth::Fr(v) => format!("{}fr", fmt_num(*v)),
    }
}

fn fmt_track(track: &TrackSize, pool: &StylePool) -> String {
    match track {
        TrackSize::Single(b) => fmt_breadth(b),
        TrackSize::MinMax(a, b) => format!("minmax({}, {})", fmt_breadth(a), fmt_breadth(b)),
        TrackSize::FitContent(lp) => format!("fit-content({})", fmt_lp(pool, *lp)),
    }
}

fn fmt_track_items(items: &[TrackListItem], pool: &StylePool) -> String {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        match item {
            TrackListItem::Track(size) => out.push(fmt_track(size, pool)),
            TrackListItem::Repeat(TrackRepeatCount::Count(n), sizes) => {
                let unit: Vec<String> = sizes.iter().map(|s| fmt_track(s, pool)).collect();
                let added = usize::from(*n).saturating_mul(unit.len());
                if out.len().saturating_add(added) > MAX_GRID_TRACKS {
                    out.push(format!("repeat({n}, {})", unit.join(" ")));
                    continue;
                }
                for _ in 0..*n {
                    out.extend(unit.iter().cloned());
                }
            }
            TrackListItem::Repeat(kind, sizes) => {
                let keyword = if matches!(kind, TrackRepeatCount::AutoFill) {
                    "auto-fill"
                } else {
                    "auto-fit"
                };
                let inner: Vec<String> = sizes.iter().map(|s| fmt_track(s, pool)).collect();
                out.push(format!("repeat({keyword}, {})", inner.join(" ")));
            }
        }
    }
    out.join(" ")
}

pub(crate) fn fmt_grid_tracks(pool: &StylePool, list: &GridTrackList) -> String {
    match list {
        GridTrackList::None => "none".to_owned(),
        GridTrackList::Subgrid => "subgrid".to_owned(),
        GridTrackList::Tracks(items) => fmt_track_items(items, pool),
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

fn fmt_grid_areas(areas: &[crate::computed::grid::GridTemplateArea]) -> String {
    if areas.is_empty() {
        return "none".to_owned();
    }
    let max_row = areas.iter().map(|a| a.row_end).max().unwrap_or(1);
    let max_col = areas.iter().map(|a| a.col_end).max().unwrap_or(1);
    let mut rows = Vec::new();
    for r in 1..max_row {
        let mut cells = Vec::new();
        for c in 1..max_col {
            let name = areas
                .iter()
                .find(|a| a.row_start <= r && r < a.row_end && a.col_start <= c && c < a.col_end)
                .map_or(".", |a| a.name.as_str());
            cells.push(name);
        }
        rows.push(format!("\"{}\"", cells.join(" ")));
    }
    rows.join(" ")
}

fn fmt_bg_images(images: &[BgImage], current: Rgba8) -> String {
    if images.is_empty() {
        return "none".to_owned();
    }
    images
        .iter()
        .map(|image| fmt_bg_image(image, current))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fmt_bg_image(image: &BgImage, current: Rgba8) -> String {
    match image {
        BgImage::None => "none".to_owned(),
        BgImage::Raw(r) => r.clone(),
        BgImage::Url(url) => format!(
            "url(\"{}\")",
            url.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
        } => {
            let prefix = if *repeating {
                "repeating-linear-gradient"
            } else {
                "linear-gradient"
            };
            let mut head = String::new();
            if !dir.is_default() {
                dir.write(&mut head);
            }
            write_head(&mut head, interp, stops);
            format!("{prefix}({head}{})", fmt_stops(stops, current))
        }
        BgImage::RadialGradient {
            prelude,
            stops,
            repeating,
            interp,
        } => {
            let prefix = if *repeating {
                "repeating-radial-gradient"
            } else {
                "radial-gradient"
            };
            let mut head = prelude.clone();
            write_head(&mut head, interp, stops);
            format!("{prefix}({head}{})", fmt_stops(stops, current))
        }
        BgImage::ConicGradient {
            from_deg,
            pos,
            stops,
            repeating,
            interp,
        } => {
            let prefix = if *repeating {
                "repeating-conic-gradient"
            } else {
                "conic-gradient"
            };
            let mut head = String::new();
            if *from_deg != 0.0 {
                head.push_str(&format!("from {}deg", fmt_num(*from_deg)));
            }
            if !pos.is_empty() {
                if !head.is_empty() {
                    head.push(' ');
                }
                head.push_str(pos);
            }
            write_head(&mut head, interp, stops);
            format!("{prefix}({head}{})", fmt_stops(stops, current))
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

fn fmt_stop_pos(position: StopPos) -> String {
    match position {
        StopPos::Lp(lp) => fmt_linear_pct(lp),
        StopPos::Angle(deg) => format!("{}deg", fmt_num(deg)),
    }
}

fn fmt_stops(stops: &[GradientStop], current: Rgba8) -> String {
    stops
        .iter()
        .map(|stop| {
            let mut out = String::new();
            match stop {
                GradientStop::Hint(position) => out.push_str(&fmt_stop_pos(*position)),
                GradientStop::Stop { color, position } => {
                    write_stop_color(*color, Some(current), &mut out);
                    if let Some(position) = position {
                        out.push(' ');
                        out.push_str(&fmt_stop_pos(*position));
                    }
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn fmt_linear_pct(value: LengthPct) -> String {
    match value {
        LengthPct::Px(px) => fmt_px(px),
        LengthPct::Pct(pct) => format!("{}%", fmt_num(pct)),
        LengthPct::Calc { px, pct } => fmt_linear(px, pct),
        LengthPct::Expr(_) => "0px".to_owned(),
    }
}

pub(crate) fn fmt_px(value: f32) -> String {
    format!("{}px", fmt_num(value))
}

pub(crate) fn fmt_lp(pool: &StylePool, value: LengthPct) -> String {
    match value {
        LengthPct::Px(px) => fmt_px(px),
        LengthPct::Pct(pct) => format!("{}%", fmt_num(pct)),
        LengthPct::Calc { px, pct } => fmt_linear(px, pct),
        LengthPct::Expr(id) => fmt_calc(pool.calc_expr(id)),
    }
}

pub(crate) fn fmt_lpa(pool: &StylePool, value: LengthPctAuto) -> String {
    match value {
        LengthPctAuto::Auto => "auto".to_owned(),
        LengthPctAuto::Px(px) => fmt_px(px),
        LengthPctAuto::Pct(pct) => format!("{}%", fmt_num(pct)),
        LengthPctAuto::Calc { px, pct } => fmt_linear(px, pct),
        LengthPctAuto::Expr(id) => fmt_calc(pool.calc_expr(id)),
        LengthPctAuto::MinContent => "min-content".to_owned(),
        LengthPctAuto::MaxContent => "max-content".to_owned(),
        LengthPctAuto::FitContent => "fit-content".to_owned(),
        LengthPctAuto::FitContentLimit(lp) => format!("fit-content({})", fmt_lp(pool, lp)),
        LengthPctAuto::Stretch => "stretch".to_owned(),
        LengthPctAuto::Content => "content".to_owned(),
    }
}

fn fmt_sum_items(items: &[CalcNode]) -> String {
    let mut out = String::new();
    for (idx, item) in items.iter().enumerate() {
        let text = fmt_calc(item);
        if idx == 0 {
            out.push_str(&text);
        } else if let Some(rest) = text.strip_prefix("-") {
            out.push_str(" - ");
            out.push_str(rest.trim_start());
        } else {
            out.push_str(" + ");
            out.push_str(&text);
        }
    }
    out
}

fn fmt_anchor_side(side: AnchorSide) -> String {
    match side {
        AnchorSide::Keyword(keyword) => keyword.as_str().to_owned(),
        AnchorSide::Percentage(pct) => format!("{}%", fmt_num(pct)),
    }
}

pub(crate) fn fmt_calc(node: &CalcNode) -> String {
    match node {
        CalcNode::Linear { px, pct } => fmt_linear(*px, *pct),
        CalcNode::Min(items) => format!("min({})", fmt_calc_list(items)),
        CalcNode::Max(items) => format!("max({})", fmt_calc_list(items)),
        CalcNode::Sum(items) => format!("calc({})", fmt_sum_items(items)),
        CalcNode::Scale { factor, child } => {
            let inner = match child.as_ref() {
                CalcNode::Sum(items) => format!("({})", fmt_sum_items(items)),
                other => fmt_calc(other),
            };
            format!("calc({} * {})", fmt_num(*factor), inner)
        }
        CalcNode::Anchor(anchor) => {
            let mut out = String::from("anchor(");
            if let Some(target) = &anchor.target {
                out.push_str(target);
                out.push(' ');
            }
            out.push_str(&fmt_anchor_side(anchor.side));
            if let Some(fallback) = &anchor.fallback {
                out.push_str(", ");
                out.push_str(&fmt_calc(fallback));
            }
            out.push(')');
            out
        }
        CalcNode::AnchorSize(anchor) => {
            let mut out = String::from("anchor-size(");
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
                out.push_str(&fmt_calc(fallback));
            }
            out.push(')');
            out
        }
    }
}

pub(crate) fn fmt_calc_list(items: &[CalcNode]) -> String {
    fmt_calc_list_sep(items, ", ")
}

pub(crate) fn fmt_calc_list_sep(items: &[CalcNode], sep: &str) -> String {
    items.iter().map(fmt_calc).collect::<Vec<_>>().join(sep)
}

pub(crate) fn fmt_color(color: Rgba8) -> String {
    let [r, g, b, a] = color.0;
    if a == 255 {
        return format!("rgb({r}, {g}, {b})");
    }
    let exact = f32::from(a) / 255.0;
    let two = (exact * 100.0).round() / 100.0;
    let alpha = if (two * 255.0).round() as u8 == a {
        two
    } else {
        (exact * 1000.0).round() / 1000.0
    };
    format!("rgba({r}, {g}, {b}, {})", fmt_num(alpha))
}

pub(crate) fn fmt_opt_color(color: Option<Rgba8>) -> String {
    color.map_or_else(|| "currentcolor".to_owned(), fmt_color)
}

pub(crate) fn fmt_text_wrap(style: &ComputedBox) -> String {
    let mode = TextWrapMode::from_flags(style.flags);
    let style_word = style.text_wrap.as_str();
    match (mode, style.text_wrap) {
        (TextWrapMode::Wrap, TextWrapStyle::Auto) => "wrap".to_owned(),
        (TextWrapMode::Nowrap, TextWrapStyle::Auto) => "nowrap".to_owned(),
        (TextWrapMode::Wrap, _) => style_word.to_owned(),
        (TextWrapMode::Nowrap, _) => format!("nowrap {style_word}"),
    }
}

pub(crate) fn fmt_line_height(value: Option<f32>) -> String {
    value.map_or_else(|| "normal".to_owned(), fmt_px)
}

pub(crate) fn fmt_z_index(value: Option<i32>) -> String {
    value.map_or_else(|| "auto".to_owned(), |z| z.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::StyleLimits;
    use crate::values::calc::{parse_length_or_pct_tree_with, AnchorFunctions, CalcLength, EvalContext};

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
}

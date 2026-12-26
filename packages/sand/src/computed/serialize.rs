// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM-style computed value serialization for StylePool entries.

use crate::computed::types::*;
use crate::computed::StylePool;
use crate::properties::{
    lookup_property, property_meta, resolve_logical_property, PropertyId, ValueGrammar,
};
use crate::values::calc::CalcNode;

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
                let current = self.paint(style.paint).color;
                let mut out = String::new();
                let is_caret_auto = physical == PropertyId::CaretColor
                    && matches!(value, crate::properties::ext::ExtValue::Keyword("auto"));
                if is_caret_auto {
                    out.push_str(&fmt_color(current));
                } else {
                    value.write_with_current(self, current, &mut out);
                }
                return Some(out);
            }
        }
        let rare = self.rare_layout(style.rare_layout);
        let paint = self.paint(style.paint);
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
            "color" => fmt_color(paint.color),
            "background-color" => fmt_color(paint.background_color),
            "opacity" => fmt_num(paint.opacity),
            "visibility" => paint.visibility.as_str().to_owned(),
            "font-size" => fmt_px(style.font_size),
            "font-weight" => fmt_num(style.font_weight),
            "font-style" => style.font_style.as_str().to_owned(),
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
            "row-gap" => fmt_lp(self, rare.row_gap),
            "column-gap" => fmt_lp(self, rare.column_gap),
            "outline-width" => fmt_px(paint.outline_width),
            "outline-style" => paint.outline_style.as_str().to_owned(),
            "outline-color" => fmt_opt_color(paint.outline_color),
            "outline-offset" => fmt_px(paint.outline_offset),
            _ => return None,
        };
        Some(value)
    }
}

pub(crate) fn fmt_num(value: f32) -> String {
    format!("{}", canon_f32(value))
}

pub(crate) fn fmt_px(value: f32) -> String {
    format!("{}px", fmt_num(value))
}

pub(crate) fn fmt_lp(pool: &StylePool, value: LengthPct) -> String {
    match value {
        LengthPct::Px(px) => fmt_px(px),
        LengthPct::Pct(pct) => format!("{}%", fmt_num(pct)),
        LengthPct::Calc { px, pct } => {
            format!("calc({}px + {}%)", fmt_num(px), fmt_num(pct))
        }
        LengthPct::Expr(id) => fmt_calc(pool.calc_expr(id)),
    }
}

pub(crate) fn fmt_lpa(pool: &StylePool, value: LengthPctAuto) -> String {
    match value {
        LengthPctAuto::Auto => "auto".to_owned(),
        LengthPctAuto::Px(px) => fmt_px(px),
        LengthPctAuto::Pct(pct) => format!("{}%", fmt_num(pct)),
        LengthPctAuto::Calc { px, pct } => {
            format!("calc({}px + {}%)", fmt_num(px), fmt_num(pct))
        }
        LengthPctAuto::Expr(id) => fmt_calc(pool.calc_expr(id)),
        LengthPctAuto::MinContent => "min-content".to_owned(),
        LengthPctAuto::MaxContent => "max-content".to_owned(),
        LengthPctAuto::FitContent => "fit-content".to_owned(),
    }
}

pub(crate) fn fmt_calc(node: &CalcNode) -> String {
    match node {
        CalcNode::Linear { px, pct } => {
            if *pct == 0.0 {
                fmt_px(*px)
            } else if *px == 0.0 {
                format!("{}%", fmt_num(*pct))
            } else {
                format!("calc({}px + {}%)", fmt_num(*px), fmt_num(*pct))
            }
        }
        CalcNode::Min(items) => format!("min({})", fmt_calc_list(items)),
        CalcNode::Max(items) => format!("max({})", fmt_calc_list(items)),
        CalcNode::Sum(items) => format!("calc({})", fmt_calc_list_sep(items, " + ")),
        CalcNode::Scale { factor, child } => {
            format!("calc({} * {})", fmt_num(*factor), fmt_calc(child))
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

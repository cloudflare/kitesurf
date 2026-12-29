// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::fmt::Debug;

use rustc_hash::FxHashMap;
use sand::cascade::DocumentStyles;
use sand::computed::bg_filters::FilterOp;
use sand::computed::shapes::ClipPathSpec;
use sand::computed::grid::{
    GridLine as SLine, GridStyle, GridTrackBreadth, GridTrackList as STrackList, TrackLength,
    TrackListItem as STrackItem, TrackRepeatCount as STrackCount, TrackSize as STrack,
};
use sand::computed::shadows_transforms::{TransformLength, TransformOp};
use sand::computed::{
    AlignValue, ComputedBox, EffectsStyle, FontStyle, GapValue, LengthPct, LengthPctAuto,
    PaintStyle, RareLayout, StylePool, TabSize,
};
use sand::selectors::PseudoElement as SandPseudo;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement as StyloPseudo;
use style::servo_arc::Arc as ServoArc;
use style::typed_om::{MathValue, NumericValue, ToTyped, TypedValue};
use style::values::computed::basic_shape::{BasicShape, ClipPath};
use style::values::computed::{Filter, LengthPercentage, TransformOperation};
use wave_dom::Document;
use wave_layout::style_extract::{
    extract_box_style, BoxStyle, GridLine as WLine, GridRareStyle, GridTrackList as WTrackList,
    LengthPct as WLen, LengthPctAuto as WAuto, RareBoxStyle, TrackSize as WTrack,
};
use wave_paint::style_extract::{
    absolute_to_rgba8, blend_mode, computed_border_widths, current_color, resolve_color,
};

use crate::dom_adapter::WaveDomAdapter;
use crate::serialized::SerializedCache;

const MARGIN: [&str; 4] = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
const PADDING: [&str; 4] = [
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
];
const BORDER: [&str; 4] = [
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
];
const BORDER_STYLE: [&str; 4] = [
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
];
const INSET: [&str; 4] = ["top", "right", "bottom", "left"];
const PSEUDOS: [(StyloPseudo, SandPseudo, &str); 2] = [
    (StyloPseudo::Before, SandPseudo::Before, "::before"),
    (StyloPseudo::After, SandPseudo::After, "::after"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct MismatchSample {
    pub element_path: String,
    pub expected: String,
    pub actual: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PropertyBucket {
    pub property: String,
    pub mismatch_count: usize,
    pub sample: MismatchSample,
}

/// `(property, Stylo's value, Sand's value)` where Chrome 159 computes Sand's value. The report
/// still includes them. `*` stands for any property.
const KNOWN_DIFFS: &[(&str, &str, &str)] = &[
    ("alignment-baseline", "baseline", "auto"),
    ("alignment-baseline", "middle", "auto"),
    ("position-visibility", "anchors-visible", "anchor-visible"),
    ("ruby-position", "alternate", "over"),
    ("transform-origin", "50% 50% 0px", "50% 50%"),
    ("vertical-align", "baseline; 0px; auto", "baseline"),
    ("vertical-align", "middle; 0px; auto", "middle"),
    ("*", "rgb(109, 109, 109)", "rgb(128, 128, 128)"),
    ("*", "#6d6d6dff", "#808080ff"),
];

fn is_known_diff(property: &str, expected: &str, actual: &str) -> bool {
    KNOWN_DIFFS.iter().any(|&(name, stylo, sand)| {
        (name == "*" || name == property) && stylo == expected && sand == actual
    })
}

impl PropertyBucket {
    pub fn is_known(&self) -> bool {
        let property = self
            .property
            .strip_prefix("::before ")
            .or_else(|| self.property.strip_prefix("::after "))
            .unwrap_or(&self.property);
        is_known_diff(property, &self.sample.expected, &self.sample.actual)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OracleReport {
    pub elements_compared: usize,
    pub properties_compared: usize,
    pub total_mismatches: usize,
    pub buckets: Vec<PropertyBucket>,
}
impl OracleReport {
    pub fn merge(&mut self, other: OracleReport) {
        self.elements_compared += other.elements_compared;
        self.properties_compared += other.properties_compared;
        self.total_mismatches += other.total_mismatches;
        for bucket in other.buckets {
            match self
                .buckets
                .iter_mut()
                .find(|b| b.property == bucket.property && b.is_known() == bucket.is_known())
            {
                Some(existing) => existing.mismatch_count += bucket.mismatch_count,
                None => self.buckets.push(bucket),
            }
        }
        sort_buckets(&mut self.buckets);
    }

    pub fn unknown_mismatches(&self) -> usize {
        self.buckets
            .iter()
            .filter(|bucket| !bucket.is_known())
            .map(|bucket| bucket.mismatch_count)
            .sum()
    }

    pub fn parity_pct(&self) -> f64 {
        if self.properties_compared == 0 {
            return 100.0;
        }
        let matched = self
            .properties_compared
            .saturating_sub(self.total_mismatches);
        100.0 * matched as f64 / self.properties_compared as f64
    }
}

struct Sand<'a>(
    &'a ComputedBox,
    &'a RareLayout,
    &'a PaintStyle,
    &'a GridStyle,
    &'a EffectsStyle,
    &'a StylePool,
    f32,
);

pub fn diff_document(doc: &Document, ad: &WaveDomAdapter, st: &DocumentStyles) -> OracleReport {
    let mut c = Collector::new();
    let mut cache = SerializedCache::default();
    for &node in ad.nodes() {
        let Some(cv) = doc.primary_styles(node) else {
            continue;
        };
        let Some(id) = ad.sand_id(node) else {
            continue;
        };
        let sid = st.style_for(id.as_usize());
        let path = element_path(doc, node);
        c.elements += 1;
        let sand = sand_for(st, sid);
        compare_element(&mut c, &path, &cv, sid, &sand, &mut cache);
        for &(stylo_pseudo, sand_pseudo, name) in &PSEUDOS {
            let p = format!("{path}{name}");
            let expected = doc.probe_pseudo_style(node, stylo_pseudo);
            let actual = st.pseudo_style_for(id.as_usize(), sand_pseudo);
            c.pseudo = name;
            let expected_exists = expected
                .as_ref()
                .is_some_and(|pcv| content_exists(&stylo_content(pcv)));
            let actual_exists =
                actual.is_some_and(|psid| content_exists(&sand_content(&st.pool, psid)));
            let exp = if expected_exists { "yes" } else { "no" };
            let act = if actual_exists { "yes" } else { "no" };
            txt(&mut c, "exists", &p, exp, act);
            if let (true, Some(pcv), Some(psid)) =
                (expected_exists && actual_exists, expected, actual)
            {
                c.elements += 1;
                let psand = sand_for(st, psid);
                compare_element(&mut c, &p, &pcv, psid, &psand, &mut cache);
            }
        }
        c.pseudo = "";
    }
    c.finish()
}

fn sand_for(st: &DocumentStyles, sid: sand::computed::StyleId) -> Sand<'_> {
    let pool = &st.pool;
    let b = pool.get(sid);
    let r = pool.rare_layout(b.rare_layout);
    let p = pool.paint(b.paint);
    let g = pool.grid(r.grid);
    let e = pool.effects(p.effects);
    Sand(b, r, p, g, e, pool, pool.effective_zoom(sid))
}

/// Sand keeps `content` as the declared atom; an absent declaration means `normal`.
fn sand_content(pool: &StylePool, sid: sand::computed::StyleId) -> String {
    let box_style = pool.get(sid);
    let text = pool.atom_text(pool.rare_layout(box_style.rare_layout).content);
    if text.is_empty() {
        "normal".to_owned()
    } else {
        text.to_owned()
    }
}

fn stylo_content(cv: &ComputedValues) -> String {
    crate::coverage::stylo_property_value(cv, "content").unwrap_or_default()
}

/// A pseudo-element exists when its computed `content` is neither `none` nor `normal`.
fn content_exists(content: &str) -> bool {
    content != "none" && content != "normal"
}

fn compare_serialized(
    c: &mut Collector,
    p: &str,
    cv: &ServoArc<ComputedValues>,
    sid: sand::computed::StyleId,
    pool: &StylePool,
    cache: &mut SerializedCache,
) {
    let pair = cache.pair(cv, sid, pool);
    c.properties += pair.compared - pair.diffs.len();
    for diff in &pair.diffs {
        txt(c, diff.property, p, &diff.expected, &diff.actual);
    }
}

fn compare_element(
    c: &mut Collector,
    p: &str,
    cv: &ServoArc<ComputedValues>,
    sid: sand::computed::StyleId,
    s: &Sand,
    cache: &mut SerializedCache,
) {
    let w = extract_box_style(cv);
    let default_rare = RareBoxStyle::default();
    let wr = w.rare.as_deref().unwrap_or(&default_rare);
    let (b, r, pt) = (s.0, s.1, s.2);

    let exp_disp = crate::coverage::stylo_property_value(cv, "display").unwrap_or_default();
    let act_disp = s.5.serialize_property(sid, "display").unwrap_or_default();
    txt(c, "display", p, &exp_disp, &act_disp);
    dbg(c, "position", p, &w.position, &b.position);
    dbg(c, "float", p, &w.float, &b.float);
    dbg(c, "clear", p, &w.clear, &b.clear);
    dbg(c, "box-sizing", p, &w.box_sizing, &b.box_sizing);
    dbg(c, "writing-mode", p, &w.writing_mode, &b.writing_mode);
    dbg(c, "direction", p, &w.direction, &b.direction);
    let pool = s.5;
    let ctx = StyleCtx { cv, sid, pool };
    len_or_anchor(c, "width", p, &ctx, w.width, b.width);
    len_or_anchor(c, "height", p, &ctx, w.height, b.height);
    for i in 0..4 {
        len_or_anchor(c, MARGIN[i], p, &ctx, w.margin[i], b.margin[i]);
        len(c, PADDING[i], p, wl(wr.padding[i]), sl(b.padding[i], pool));
    }
    let border = computed_border_widths(cv);
    let edges = [border.top, border.right, border.bottom, border.left];
    for i in 0..4 {
        num(c, BORDER[i], p, edges[i], b.border_width[i], 0.01);
    }
    dbg(c, "overflow-x", p, &w.overflow_x, &b.overflow_x);
    dbg(c, "overflow-y", p, &w.overflow_y, &b.overflow_y);
    num(c, "font-size", p, stylo_font_size(cv), b.font_size, 0.01);
    num(c, "font-weight", p, w.font_weight, b.font_weight, 0.01);
    let wave_fs = wave_font_style(&w);
    let sand_fs = sand_font_style(b.font_style);
    txt(c, "font-style", p, &wave_fs, &sand_fs);
    opt(c, "line-height", p, w.line_height, b.line_height_px(s.6));
    dbg(c, "text-align", p, &w.text_align, &b.text_align);
    dbg(c, "white-space", p, &w.white_space, &b.white_space);

    let current = current_color(cv);
    if pt.color.is_full() || !current.is_legacy_syntax() {
        let expected = crate::coverage::stylo_property_value(cv, "color").unwrap_or_default();
        let actual = pool.serialize_property(sid, "color").unwrap_or_default();
        txt(c, "color", p, &expected, &actual);
    } else {
        let wc = absolute_to_rgba8(&current);
        col(c, "color", p, wc.0, pool.color_rgba8(pt.color).0);
    }
    let bg = resolve_color(&cv.get_background().background_color, &current);
    col(
        c,
        "background-color",
        p,
        bg.0,
        pool.color_rgba8(pt.background_color).0,
    );
    num(c, "opacity", p, wr.opacity, pt.opacity, 0.005);
    let vis = format!("{:?}", cv.get_inherited_box().visibility);
    let sand_vis = format!("{:?}", pt.visibility);
    txt(c, "visibility", p, &vis, &sand_vis);
    let wz = opt_i32(wr.z_index);
    let sz = opt_i32(r.z_index);
    txt(c, "z-index", p, &wz, &sz);
    let wd = &wr.flex_direction;
    let sd = &r.flex_direction;
    dbg(c, "flex-direction", p, wd, sd);
    dbg(
        c,
        "flex-wrap",
        p,
        &wr.flex_wrap,
        &sand_flex_wrap_for_diff(r.flex_wrap),
    );
    num(c, "flex-grow", p, wr.flex_grow, r.flex_grow, 0.005);
    num(c, "flex-shrink", p, wr.flex_shrink, r.flex_shrink, 0.005);
    let wo = wr.order.to_string();
    let so = r.order.to_string();
    txt(c, "order", p, &wo, &so);
    let ow = stylo_outline_width(cv);
    num(c, "outline-width", p, ow, pt.outline_width, 0.01);
    compare_sizing(c, p, &ctx, &w, s);
    compare_flex(c, p, &ctx, &w, s);
    compare_text(c, p, &w, s);
    compare_table(c, p, &w, r);
    compare_paint(c, p, cv, pt);
    compare_grid(c, p, &w, s);
    compare_effects(c, p, cv, s);
    for family in sand::properties::ext::FAMILIES {
        for row in *family {
            let name = sand::properties::property_meta(row.id).name();
            // Stylo does not know this property, so there is nothing to compare.
            let Some(expected) = crate::coverage::stylo_property_value(cv, name) else {
                continue;
            };
            let actual = s.5.serialize_property(sid, name).unwrap_or_default();
            txt(c, name, p, &expected, &actual);
        }
    }
    let expected = crate::coverage::stylo_property_value(cv, "content").unwrap_or_default();
    let actual = sand_content(pool, sid);
    txt(c, "content", p, &expected, &actual);
    compare_serialized(c, p, cv, sid, pool, cache);
}

struct StyleCtx<'a> {
    cv: &'a ComputedValues,
    sid: sand::StyleId,
    pool: &'a StylePool,
}

fn len_or_anchor(
    c: &mut Collector,
    prop: &'static str,
    p: &str,
    ctx: &StyleCtx<'_>,
    e: WAuto,
    a: LengthPctAuto,
) {
    if compare_calc_size(c, prop, p, ctx, a) {
        return;
    }
    let e_len = wa(e);
    let a_len = sa(a, ctx.pool);
    if e_len.tag == 0 || a_len.tag == 8 {
        let expected = crate::coverage::stylo_property_value(ctx.cv, prop).unwrap_or_default();
        let actual = ctx
            .pool
            .serialize_property(ctx.sid, prop)
            .unwrap_or_default();
        if expected.contains("anchor") || actual.contains("anchor") {
            txt(c, prop, p, &expected, &actual);
            return;
        }
    }
    len(c, prop, p, e_len, a_len);
}

fn compare_calc_size(
    c: &mut Collector,
    prop: &'static str,
    p: &str,
    ctx: &StyleCtx<'_>,
    a: LengthPctAuto,
) -> bool {
    let expected = crate::coverage::stylo_property_value(ctx.cv, prop).unwrap_or_default();
    let actual = ctx
        .pool
        .serialize_property(ctx.sid, prop)
        .unwrap_or_default();
    let expected_calc = is_keyword_calc_size(&expected);
    let actual_calc = matches!(a, LengthPctAuto::CalcSize(_)) || is_keyword_calc_size(&actual);
    if !expected_calc && !actual_calc {
        return false;
    }
    let ok = expected_calc && actual_calc && calc_size_matches(&expected, &actual);
    record(c, prop, p, ok, expected, actual);
    true
}

fn split_calc_size(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix("calc-size(")?.strip_suffix(')')?;
    let mut depth = 0usize;
    for (index, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                let basis = inner[..index].trim();
                let expr = inner[index + 1..].trim();
                if basis.is_empty() || expr.is_empty() {
                    return None;
                }
                return Some((basis, expr));
            }
            _ => {}
        }
    }
    None
}

fn is_keyword_calc_size(text: &str) -> bool {
    let Some((basis, _)) = split_calc_size(text) else {
        return false;
    };
    matches!(
        basis.to_ascii_lowercase().as_str(),
        "auto" | "min-content" | "max-content" | "fit-content" | "stretch" | "content"
    )
}

fn calc_size_matches(expected: &str, actual: &str) -> bool {
    let Some((expected_basis, expected_expr)) = split_calc_size(expected) else {
        return false;
    };
    let Some((actual_basis, actual_expr)) = split_calc_size(actual) else {
        return false;
    };
    if !expected_basis.eq_ignore_ascii_case(actual_basis) {
        return false;
    }
    match (
        parse_calc_size_expr(expected_expr),
        parse_calc_size_expr(actual_expr),
    ) {
        (Some(left), Some(right)) => calc_size_expr_matches(&left, &right),
        _ => expected_expr == actual_expr,
    }
}

fn parse_calc_size_expr(expr: &str) -> Option<ExprValue> {
    CalcSizeParser::new(expr).parse()
}

fn calc_size_expr_matches(left: &ExprValue, right: &ExprValue) -> bool {
    match (left, right) {
        (ExprValue::Scalar(a), ExprValue::Scalar(b)) => close(*a, *b, 1e-4),
        (ExprValue::Linear(a), ExprValue::Linear(b)) => a.close(*b),
        (
            ExprValue::MinMax {
                is_min: lm,
                args: la,
            },
            ExprValue::MinMax {
                is_min: rm,
                args: ra,
            },
        ) => lm == rm && args_match_unordered(la, ra),
        _ => false,
    }
}

fn args_match_unordered(left: &[ExprValue], right: &[ExprValue]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut used = vec![false; right.len()];
    for item in left {
        let Some(index) = right
            .iter()
            .enumerate()
            .position(|(i, candidate)| !used[i] && calc_size_expr_matches(item, candidate))
        else {
            return false;
        };
        used[index] = true;
    }
    true
}

#[derive(Clone, Copy)]
struct LinearSum {
    size: f32,
    px: f32,
    pct: f32,
}

impl LinearSum {
    fn plus(self, other: Self) -> Self {
        Self {
            size: self.size + other.size,
            px: self.px + other.px,
            pct: self.pct + other.pct,
        }
    }

    fn scale(self, factor: f32) -> Self {
        Self {
            size: self.size * factor,
            px: self.px * factor,
            pct: self.pct * factor,
        }
    }

    fn close(self, other: Self) -> bool {
        close(self.size, other.size, 1e-4)
            && close(self.px, other.px, 1e-3)
            && close(self.pct, other.pct, 1e-3)
    }
}

enum ExprValue {
    Scalar(f32),
    Linear(LinearSum),
    MinMax { is_min: bool, args: Vec<ExprValue> },
}

struct CalcSizeParser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> CalcSizeParser<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if !ch.is_ascii_whitespace() {
                break;
            }
            self.pos += ch.len_utf8();
        }
    }

    fn ident_char_at(&self, offset: usize) -> bool {
        self.text[self.pos + offset..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    }

    fn parse(mut self) -> Option<ExprValue> {
        let value = self.parse_sum()?;
        self.skip_ws();
        if self.pos != self.text.len() {
            return None;
        }
        match value {
            ExprValue::Scalar(_) => None,
            other => Some(other),
        }
    }

    fn parse_sum(&mut self) -> Option<ExprValue> {
        let mut value = self.parse_term()?;
        loop {
            self.skip_ws();
            let Some(ch) = self.peek() else {
                return Some(value);
            };
            if ch != '+' && ch != '-' {
                return Some(value);
            }
            self.pos += 1;
            let rhs = self.parse_term()?;
            value = add_values(value, rhs, ch == '-')?;
        }
    }

    fn parse_term(&mut self) -> Option<ExprValue> {
        let mut value = self.parse_unary()?;
        loop {
            self.skip_ws();
            let Some(ch) = self.peek() else {
                return Some(value);
            };
            if ch != '*' && ch != '/' {
                return Some(value);
            }
            self.pos += 1;
            let rhs = self.parse_unary()?;
            value = multiply_values(value, rhs, ch == '/')?;
        }
    }

    fn parse_unary(&mut self) -> Option<ExprValue> {
        self.skip_ws();
        match self.peek() {
            Some('+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some('-') => {
                self.pos += 1;
                Some(negate_value(self.parse_unary()?))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<ExprValue> {
        self.skip_ws();
        let ch = self.peek()?;
        if ch == '(' {
            self.pos += 1;
            let value = self.parse_sum()?;
            self.skip_ws();
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            return Some(value);
        }
        if self.rest().starts_with("calc(") {
            self.pos += "calc(".len();
            let value = self.parse_sum()?;
            self.skip_ws();
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            return Some(value);
        }
        if self.rest().starts_with("min(") {
            return self.parse_minmax(true);
        }
        if self.rest().starts_with("max(") {
            return self.parse_minmax(false);
        }
        if self.rest().starts_with("size") && !self.ident_char_at(4) {
            self.pos += 4;
            return Some(ExprValue::Linear(LinearSum {
                size: 1.0,
                px: 0.0,
                pct: 0.0,
            }));
        }
        if ch.is_ascii_digit() || ch == '.' {
            return self.parse_number();
        }
        None
    }

    fn parse_minmax(&mut self, is_min: bool) -> Option<ExprValue> {
        let name = if is_min { "min(" } else { "max(" };
        self.pos += name.len();
        let mut args = Vec::new();
        loop {
            args.push(self.parse_sum()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(')') => {
                    self.pos += 1;
                    return Some(ExprValue::MinMax { is_min, args });
                }
                _ => return None,
            }
        }
    }
    fn parse_number(&mut self) -> Option<ExprValue> {
        let start = self.pos;
        let mut digits = false;
        while let Some(ch) = self.peek() {
            if !ch.is_ascii_digit() {
                break;
            }
            self.pos += 1;
            digits = true;
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            while let Some(ch) = self.peek() {
                if !ch.is_ascii_digit() {
                    break;
                }
                self.pos += 1;
                digits = true;
            }
        }
        if !digits {
            return None;
        }
        self.consume_exponent();
        let value: f32 = self.text[start..self.pos].parse().ok()?;
        if !value.is_finite() {
            return None;
        }
        let rest = self.rest();
        if rest.starts_with("px") && !self.ident_char_at(2) {
            self.pos += 2;
            return Some(ExprValue::Linear(LinearSum {
                size: 0.0,
                px: value,
                pct: 0.0,
            }));
        }
        if rest.starts_with('%') {
            self.pos += 1;
            return Some(ExprValue::Linear(LinearSum {
                size: 0.0,
                px: 0.0,
                pct: value,
            }));
        }
        if rest
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            return None;
        }
        Some(ExprValue::Scalar(value))
    }

    fn consume_exponent(&mut self) {
        let rest = self.rest();
        let Some(first) = rest.chars().next() else {
            return;
        };
        if first != 'e' && first != 'E' {
            return;
        }
        let after = &rest[1..];
        let signed = after.starts_with('+') || after.starts_with('-');
        let digits_start = usize::from(signed);
        let has_digit = after[digits_start..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit());
        if !has_digit {
            return;
        }
        self.pos += 1 + digits_start;
        while let Some(ch) = self.peek() {
            if !ch.is_ascii_digit() {
                break;
            }
            self.pos += 1;
        }
    }
}

fn add_values(left: ExprValue, right: ExprValue, subtract: bool) -> Option<ExprValue> {
    let right = if subtract { negate_value(right) } else { right };
    match (left, right) {
        (ExprValue::Scalar(a), ExprValue::Scalar(b)) => Some(ExprValue::Scalar(a + b)),
        (ExprValue::Linear(a), ExprValue::Linear(b)) => Some(ExprValue::Linear(a.plus(b))),
        _ => None,
    }
}

fn negate_value(value: ExprValue) -> ExprValue {
    match value {
        ExprValue::Scalar(value) => ExprValue::Scalar(-value),
        ExprValue::Linear(sum) => ExprValue::Linear(sum.scale(-1.0)),
        ExprValue::MinMax { is_min, args } => ExprValue::MinMax {
            is_min: !is_min,
            args: args.into_iter().map(negate_value).collect(),
        },
    }
}

fn multiply_values(left: ExprValue, right: ExprValue, divide: bool) -> Option<ExprValue> {
    match (left, right) {
        (ExprValue::Scalar(a), ExprValue::Scalar(b)) => {
            if divide && b == 0.0 {
                return None;
            }
            Some(ExprValue::Scalar(if divide { a / b } else { a * b }))
        }
        (ExprValue::Linear(sum), ExprValue::Scalar(b)) => {
            if divide && b == 0.0 {
                return None;
            }
            let factor = if divide { 1.0 / b } else { b };
            Some(ExprValue::Linear(sum.scale(factor)))
        }
        (ExprValue::Scalar(a), ExprValue::Linear(sum)) if !divide => {
            Some(ExprValue::Linear(sum.scale(a)))
        }
        _ => None,
    }
}

fn compare_sizing(c: &mut Collector, p: &str, ctx: &StyleCtx<'_>, w: &BoxStyle, s: &Sand) {
    let r = s.1;
    len_or_anchor(c, "min-width", p, ctx, w.min_width(), r.min_width);
    len_or_anchor(c, "min-height", p, ctx, w.min_height(), r.min_height);
    len_or_anchor(c, "max-width", p, ctx, w.max_width(), r.max_width);
    len_or_anchor(c, "max-height", p, ctx, w.max_height(), r.max_height);
    let inset = w.inset();
    for i in 0..4 {
        len_or_anchor(c, INSET[i], p, ctx, inset[i], r.inset[i]);
    }
}

fn compare_flex(c: &mut Collector, p: &str, ctx: &StyleCtx<'_>, w: &BoxStyle, s: &Sand) {
    let r = s.1;
    let pool = s.5;
    let basis = w.flex_basis();
    if !compare_calc_size(c, "flex-basis", p, ctx, r.flex_basis) {
        len(c, "flex-basis", p, wa(basis), sa(r.flex_basis, pool));
    }
    dbg(c, "align-items", p, &w.align_items(), &r.align_items);
    dbg(c, "align-self", p, &w.align_self(), &r.align_self);
    dbg(c, "align-content", p, &w.align_content(), &r.align_content);
    dbg(
        c,
        "justify-content",
        p,
        &w.justify_content(),
        &r.justify_content,
    );
    dbg(
        c,
        "justify-items",
        p,
        &w.justify_items(),
        &sand_align_for_diff(r.justify_items),
    );
    dbg(c, "justify-self", p, &w.justify_self(), &r.justify_self);
    len(c, "row-gap", p, wl(w.row_gap()), sgap(r.row_gap, pool));
    len(
        c,
        "column-gap",
        p,
        wl(w.column_gap()),
        sgap(r.column_gap, pool),
    );
}

fn compare_text(c: &mut Collector, p: &str, w: &BoxStyle, s: &Sand) {
    let r = s.1;
    let font_size = s.0.used_font_size(s.6);
    num(
        c,
        "letter-spacing",
        p,
        w.letter_spacing(),
        resolve_lp_px(r.letter_spacing, font_size, s.5),
        0.01,
    );
    num(
        c,
        "word-spacing",
        p,
        w.word_spacing(),
        resolve_lp_px(r.word_spacing, font_size, s.5),
        0.01,
    );
    len(
        c,
        "text-indent",
        p,
        wl(w.text_indent()),
        sl(r.text_indent, s.5),
    );
    num(
        c,
        "tab-size",
        p,
        w.tab_size(),
        sand_tab_size(r.tab_size),
        0.01,
    );
    let sand_wb = if s.0.word_break == sand::computed::WordBreak::BreakWord {
        sand::computed::WordBreak::Normal
    } else {
        s.0.word_break
    };
    let sand_ow = if s.0.word_break == sand::computed::WordBreak::BreakWord {
        sand::computed::OverflowWrap::Anywhere
    } else {
        s.0.overflow_wrap
    };
    dbg(c, "word-break", p, &w.word_break, &sand_wb);
    dbg(c, "overflow-wrap", p, &w.overflow_wrap, &sand_ow);
    dbg(
        c,
        "generic-family",
        p,
        &w.generic_family,
        &s.0.generic_family,
    );
}

fn compare_table(c: &mut Collector, p: &str, w: &BoxStyle, r: &RareLayout) {
    dbg(c, "table-layout", p, &w.table_layout(), &r.table_layout);
    dbg(
        c,
        "border-collapse",
        p,
        &w.border_collapse(),
        &r.border_collapse,
    );
    dbg(c, "caption-side", p, &w.caption_side(), &r.caption_side);
    dbg(
        c,
        "list-style-type",
        p,
        &w.list_style_type(),
        &r.list_style_type,
    );
}

fn compare_paint(c: &mut Collector, p: &str, cv: &ComputedValues, pt: &PaintStyle) {
    dbg(c, "mix-blend-mode", p, &blend_mode(cv), &pt.mix_blend_mode);
    let border = cv.get_border();
    let styles = [
        border.border_top_style,
        border.border_right_style,
        border.border_bottom_style,
        border.border_left_style,
    ];
    for i in 0..4 {
        dbg(c, BORDER_STYLE[i], p, &styles[i], &pt.border_style[i]);
    }
}

fn compare_grid(c: &mut Collector, p: &str, w: &BoxStyle, s: &Sand) {
    let g = s.3;
    let flow = match (w.grid_auto_flow_column(), w.grid_auto_flow_dense()) {
        (false, false) => "Row",
        (true, false) => "Column",
        (false, true) => "RowDense",
        (true, true) => "ColumnDense",
    };
    let sf = format!("{:?}", g.auto_flow);
    txt(c, "grid-auto-flow", p, flow, &sf);
    let cols = wave_tracks(w.grid_template_columns());
    let rows = wave_tracks(w.grid_template_rows());
    txt(
        c,
        "grid-template-columns",
        p,
        &cols,
        &sand_tracks(&g.template_columns),
    );
    txt(
        c,
        "grid-template-rows",
        p,
        &rows,
        &sand_tracks(&g.template_rows),
    );
    let (cs, ce) = w.grid_column();
    let (rs, re) = w.grid_row();
    let rare = w.grid_rare();
    let cl = wave_line(cs, rare, false, false);
    let cr = wave_line(ce, rare, false, true);
    let rl = wave_line(rs, rare, true, false);
    let rr = wave_line(re, rare, true, true);
    txt(c, "grid-column-start", p, &cl, &sand_line(&g.col_start));
    txt(c, "grid-column-end", p, &cr, &sand_line(&g.col_end));
    txt(c, "grid-row-start", p, &rl, &sand_line(&g.row_start));
    txt(c, "grid-row-end", p, &rr, &sand_line(&g.row_end));
    let mut wa: Vec<String> =
        rare.map_or_else(Vec::new, |r| r.areas.iter().map(wave_area).collect());
    wa.sort();
    let mut sa: Vec<String> = g.areas.iter().map(sand_area).collect();
    sa.sort();
    txt(c, "grid-template-areas", p, &wa.join("; "), &sa.join("; "));
}

fn wave_area(a: &wave_layout::style_extract::GridArea) -> String {
    format!(
        "{}:{}-{}, {}-{}",
        a.name, a.row_start, a.row_end, a.col_start, a.col_end
    )
}

fn sand_area(a: &sand::computed::grid::GridTemplateArea) -> String {
    format!(
        "{}:{}-{}, {}-{}",
        a.name, a.row_start, a.row_end, a.col_start, a.col_end
    )
}

fn wave_line(line: WLine, rare: Option<&GridRareStyle>, row: bool, end: bool) -> String {
    let named = rare.and_then(|r| match (row, end) {
        (false, false) => r.col_start.as_ref(),
        (false, true) => r.col_end.as_ref(),
        (true, false) => r.row_start.as_ref(),
        _ => r.row_end.as_ref(),
    });
    if let Some(n) = named {
        if n.is_span {
            return format!("span {} {}", n.line_num.max(1), n.name);
        }
        if n.line_num != 0 {
            return format!("{} {}", n.line_num, n.name);
        }
        return n.name.clone();
    }
    match line {
        WLine::Auto => "auto".to_owned(),
        WLine::Line(n) => n.to_string(),
        WLine::Span(n) => format!("span {}", n),
    }
}

fn sand_line(line: &SLine) -> String {
    match line {
        SLine::Auto => "auto".to_owned(),
        SLine::Number(n) => n.to_string(),
        SLine::Span(n) => format!("span {}", n),
        SLine::Named(name, None) => name.clone(),
        SLine::Named(name, Some(n)) => format!("{} {}", n, name),
        SLine::SpanNamed(n, name) => format!("span {} {}", n, name),
    }
}

fn wave_tracks(list: &WTrackList) -> String {
    let tracks: Vec<String> = match list {
        WTrackList::Tracks(tracks) => tracks.iter().map(wave_track).collect(),
        WTrackList::Subgrid => vec!["subgrid".to_owned()],
        WTrackList::AutoRepeat {
            auto_fit,
            before,
            repeated,
            after,
        } => {
            let mut out: Vec<String> = before.iter().map(wave_track).collect();
            let kind = if *auto_fit { "auto-fit" } else { "auto-fill" };
            let inner: Vec<String> = repeated.iter().map(wave_track).collect();
            out.push(format!("repeat({}, {})", kind, inner.join(" ")));
            out.extend(after.iter().map(wave_track));
            out
        }
    };
    tracks.join(" ")
}

fn wave_track(track: &WTrack) -> String {
    match track {
        WTrack::Px(v) => format!("{}px", fmt_track_px(*v)),
        WTrack::Percent(v) => format!("{}%", fmt_num(*v * 100.0)),
        WTrack::Fr(v) => format!("{}fr", fmt_num(*v)),
        WTrack::Auto => "auto".to_owned(),
        WTrack::MinContent => "min-content".to_owned(),
        WTrack::MaxContent => "max-content".to_owned(),
        WTrack::MinMax(a, b) => format!("minmax({}, {})", wave_track(a), wave_track(b)),
        WTrack::FitContent(lp) => format!("fit-content({})", fmt_track_len(wl(*lp))),
        WTrack::Math(lp) => fmt_track_len(wl(*lp)),
        WTrack::Calc { px, pct } => {
            format!("calc({}px + {}%)", fmt_track_px(*px), fmt_num(*pct * 100.0))
        }
    }
}

fn sand_tracks(list: &STrackList) -> String {
    match list {
        STrackList::None => String::new(),
        STrackList::Subgrid => "subgrid".to_owned(),
        STrackList::Tracks(items) => items.iter().map(sand_item).collect::<Vec<_>>().join(" "),
    }
}

fn sand_item(item: &STrackItem) -> String {
    match item {
        STrackItem::Track(size) => sand_track(size),
        STrackItem::Repeat(STrackCount::Count(n), sizes) => (0..*n)
            .map(|_| sand_list(sizes))
            .collect::<Vec<_>>()
            .join(" "),
        STrackItem::Repeat(STrackCount::AutoFill, sizes) => {
            format!("repeat(auto-fill, {})", sand_list(sizes))
        }
        STrackItem::Repeat(STrackCount::AutoFit, sizes) => {
            format!("repeat(auto-fit, {})", sand_list(sizes))
        }
    }
}

fn sand_list(sizes: &[STrack]) -> String {
    sizes.iter().map(sand_track).collect::<Vec<_>>().join(" ")
}

fn sand_track(track: &STrack) -> String {
    match track {
        STrack::Single(b) => sand_breadth(b),
        STrack::MinMax(a, b) => format!("minmax({}, {})", sand_breadth(a), sand_breadth(b)),
        STrack::FitContent(lp) => format!("fit-content({})", fmt_track_len(track_len(lp))),
    }
}

fn track_len(v: &TrackLength) -> Len {
    match v {
        TrackLength::Px(px) => Len::simple(1, *px, 0.0),
        TrackLength::Pct(pct) => Len::simple(2, *pct, 0.0),
        TrackLength::Calc { px, pct } => Len::simple(3, *px, *pct),
        TrackLength::Expr(_) => Len::BAD,
    }
}

fn sand_breadth(b: &GridTrackBreadth) -> String {
    match b {
        GridTrackBreadth::Auto => "auto".to_owned(),
        GridTrackBreadth::MinContent => "min-content".to_owned(),
        GridTrackBreadth::MaxContent => "max-content".to_owned(),
        GridTrackBreadth::Px(v) => format!("{}px", fmt_track_px(*v)),
        GridTrackBreadth::Pct(v) => format!("{}%", fmt_num(*v)),
        GridTrackBreadth::Calc(px, pct) => {
            format!("calc({}px + {}%)", fmt_track_px(*px), fmt_num(*pct))
        }
        GridTrackBreadth::Fr(v) => format!("{}fr", fmt_num(*v)),
        GridTrackBreadth::Expr(_) => "unsupported".to_owned(),
    }
}

fn compare_effects(c: &mut Collector, p: &str, cv: &ComputedValues, s: &Sand) {
    let fx = s.4;
    let pool = s.5;
    let current = current_color(cv);
    let shadows = &cv.get_effects().box_shadow.0;
    txt(
        c,
        "box-shadow-count",
        p,
        &shadows.len().to_string(),
        &fx.box_shadows.len().to_string(),
    );
    for (e, a) in shadows.iter().zip(&fx.box_shadows) {
        num(
            c,
            "box-shadow-x",
            p,
            e.base.horizontal.px(),
            a.offset_x,
            0.02,
        );
        num(c, "box-shadow-y", p, e.base.vertical.px(), a.offset_y, 0.02);
        num(c, "box-shadow-blur", p, e.base.blur.0.px(), a.blur, 0.02);
        num(c, "box-shadow-spread", p, e.spread.px(), a.spread, 0.02);
        let wc = resolve_color(&e.base.color, &current).0;
        col(
            c,
            "box-shadow-color",
            p,
            wc,
            sand_color(a.color, pool, pool.color_rgba8(s.2.color).0),
        );
        let wi = e.inset.to_string();
        let ai = a.inset.to_string();
        txt(c, "box-shadow-inset", p, &wi, &ai);
    }
    compare_text_shadows(c, p, cv, fx, s.2, pool);
    compare_transforms(c, p, cv, fx, pool);
    compare_filters(c, p, cv, fx, s.2, pool);
    let wk = stylo_clip_kind(cv);
    let sk = sand_clip_kind(fx.clip_path.as_ref());
    txt(c, "clip-path", p, wk, sk);
}

fn sand_color(color: sand::computed::ColorRef, pool: &StylePool, current: [u8; 4]) -> [u8; 4] {
    if color.is_current() {
        current
    } else {
        pool.color_rgba8(color).0
    }
}

fn compare_text_shadows(
    c: &mut Collector,
    p: &str,
    cv: &ComputedValues,
    fx: &EffectsStyle,
    pt: &PaintStyle,
    pool: &StylePool,
) {
    let shadows = &cv.get_inherited_text().text_shadow.0;
    txt(
        c,
        "text-shadow-count",
        p,
        &shadows.len().to_string(),
        &fx.text_shadows.len().to_string(),
    );
    let current = current_color(cv);
    for (e, a) in shadows.iter().zip(&fx.text_shadows) {
        num(c, "text-shadow-x", p, e.horizontal.px(), a.offset_x, 0.02);
        num(c, "text-shadow-y", p, e.vertical.px(), a.offset_y, 0.02);
        num(c, "text-shadow-blur", p, e.blur.0.px(), a.blur, 0.02);
        let wc = resolve_color(&e.color, &current).0;
        col(
            c,
            "text-shadow-color",
            p,
            wc,
            sand_color(a.color, pool, pool.color_rgba8(pt.color).0),
        );
    }
}

fn compare_transforms(
    c: &mut Collector,
    p: &str,
    cv: &ComputedValues,
    fx: &EffectsStyle,
    pool: &StylePool,
) {
    let ops = &cv.get_box().transform.0;
    txt(
        c,
        "transform-count",
        p,
        &ops.len().to_string(),
        &fx.transforms.len().to_string(),
    );
    for (e, a) in ops.iter().zip(&fx.transforms) {
        compare_transform(c, p, e, a, pool);
    }
}

fn compare_transform(
    c: &mut Collector,
    p: &str,
    e: &TransformOperation,
    a: &TransformOp,
    pool: &StylePool,
) {
    match (e, a) {
        (TransformOperation::Translate(x, y), TransformOp::Translate(ax, ay)) => {
            compare_lp(c, "transform-x", p, x, ax, pool);
            compare_lp(c, "transform-y", p, y, ay, pool);
        }
        (TransformOperation::TranslateX(x), TransformOp::TranslateX(ax)) => {
            compare_lp(c, "transform-x", p, x, ax, pool);
        }
        (TransformOperation::TranslateY(y), TransformOp::TranslateY(ay)) => {
            compare_lp(c, "transform-y", p, y, ay, pool);
        }
        (TransformOperation::Scale(x, y), TransformOp::Scale(ax, ay)) => {
            num(c, "transform-x", p, *x, *ax, 0.02);
            num(c, "transform-y", p, *y, *ay, 0.02);
        }
        (TransformOperation::ScaleX(x), TransformOp::ScaleX(ax)) => {
            num(c, "transform-x", p, *x, *ax, 0.02);
        }
        (TransformOperation::ScaleY(y), TransformOp::ScaleY(ay)) => {
            num(c, "transform-y", p, *y, *ay, 0.02);
        }
        (TransformOperation::Rotate(angle), TransformOp::Rotate(deg)) => {
            num(c, "transform-angle", p, angle.degrees(), *deg, 0.02);
        }
        (TransformOperation::Skew(x, y), TransformOp::Skew(ax, ay)) => {
            num(c, "transform-x", p, x.degrees(), *ax, 0.02);
            num(c, "transform-y", p, y.degrees(), *ay, 0.02);
        }
        (TransformOperation::SkewX(x), TransformOp::SkewX(ax)) => {
            num(c, "transform-x", p, x.degrees(), *ax, 0.02);
        }
        (TransformOperation::SkewY(y), TransformOp::SkewY(ay)) => {
            num(c, "transform-y", p, y.degrees(), *ay, 0.02);
        }
        (TransformOperation::Matrix(m), TransformOp::Matrix(am)) => {
            let wm = [m.a, m.b, m.c, m.d, m.e, m.f];
            for i in 0..6 {
                num(c, "transform-matrix", p, wm[i], am[i], 0.02);
            }
        }
        (TransformOperation::Perspective(pf), TransformOp::Perspective(dist)) => {
            let d = pf.infinity_or(|l| l.px());
            num(c, "transform-perspective", p, d, *dist, 0.02);
        }
        (TransformOperation::TranslateZ(z), TransformOp::TranslateZ(az)) => {
            num(c, "transform-z", p, z.px(), *az, 0.02);
        }
        (TransformOperation::Translate3D(x, y, z), TransformOp::Translate3D(ax, ay, az)) => {
            compare_lp(c, "transform-x", p, x, ax, pool);
            compare_lp(c, "transform-y", p, y, ay, pool);
            num(c, "transform-z", p, z.px(), *az, 0.02);
        }
        (TransformOperation::ScaleZ(z), TransformOp::ScaleZ(az)) => {
            num(c, "transform-z", p, *z, *az, 0.02);
        }
        (TransformOperation::Scale3D(x, y, z), TransformOp::Scale3D(ax, ay, az)) => {
            num(c, "transform-x", p, *x, *ax, 0.02);
            num(c, "transform-y", p, *y, *ay, 0.02);
            num(c, "transform-z", p, *z, *az, 0.02);
        }
        (TransformOperation::RotateX(a), TransformOp::RotateX(d)) => {
            num(c, "transform-angle", p, a.degrees(), *d, 0.02);
        }
        (TransformOperation::RotateY(a), TransformOp::RotateY(d)) => {
            num(c, "transform-angle", p, a.degrees(), *d, 0.02);
        }
        (TransformOperation::RotateZ(a), TransformOp::RotateZ(d)) => {
            num(c, "transform-angle", p, a.degrees(), *d, 0.02);
        }
        (TransformOperation::Rotate3D(x, y, z, a), TransformOp::Rotate3D(ax, ay, az, d)) => {
            num(c, "transform-x", p, *x, *ax, 0.02);
            num(c, "transform-y", p, *y, *ay, 0.02);
            num(c, "transform-z", p, *z, *az, 0.02);
            num(c, "transform-angle", p, a.degrees(), *d, 0.02);
        }
        (TransformOperation::Matrix3D(m), TransformOp::Matrix3D(am)) => {
            let wm = [
                m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
                m.m41, m.m42, m.m43, m.m44,
            ];
            for i in 0..16 {
                num(c, "transform-matrix", p, wm[i], am[i], 0.02);
            }
        }
        _ => {
            let we = format!("{:?}", e);
            let ae = format!("{:?}", a);
            txt(c, "transform-op", p, &we, &ae);
        }
    }
}

fn compare_lp(
    c: &mut Collector,
    prop: &'static str,
    p: &str,
    e: &LengthPercentage,
    a: &TransformLength,
    pool: &StylePool,
) {
    len(c, prop, p, stylo_lp(e), transform_len(a, pool));
}

fn transform_len(v: &TransformLength, pool: &StylePool) -> Len {
    match v {
        TransformLength::Lp(lp) => sl(*lp, pool),
        TransformLength::Expr(_) => Len::BAD,
    }
}

/// Stylo's computed font size before the font-size-adjust step.
fn stylo_font_size(cv: &ComputedValues) -> f32 {
    cv.get_font().font_size.computed_size().px()
}

/// Stylo's computed outline width, which does not depend on the outline style.
fn stylo_outline_width(cv: &ComputedValues) -> f32 {
    let outline = cv.get_outline();
    outline.outline_width.0.to_f32_px()
}

/// Reads the typed calc tree as a px + percent linear expression; min/max stay unsupported.
fn stylo_lp(value: &LengthPercentage) -> Len {
    let Some(TypedValue::Numeric(numeric)) = value.to_typed_value() else {
        return Len::BAD;
    };
    if let NumericValue::Unit(unit) = &numeric {
        return match unit.unit_str() {
            "px" => Len::simple(1, unit.value, 0.0),
            "percent" => Len::simple(2, unit.value, 0.0),
            _ => Len::BAD,
        };
    }
    match calc_numeric(&numeric) {
        Some((px, 0.0)) => Len::simple(1, px, 0.0),
        Some((0.0, pct)) => Len::simple(2, pct, 0.0),
        Some((px, pct)) => Len::simple(3, px, pct),
        None => Len::BAD,
    }
}

fn calc_numeric(value: &NumericValue) -> Option<(f32, f32)> {
    match value {
        NumericValue::Unit(unit) => match unit.unit_str() {
            "px" => Some((unit.value, 0.0)),
            "percent" => Some((0.0, unit.value)),
            _ => None,
        },
        NumericValue::Math(MathValue::Sum(sum)) => {
            sum.values.iter().try_fold((0.0, 0.0), |(px, pct), child| {
                let (add_px, add_pct) = calc_numeric(child)?;
                Some((px + add_px, pct + add_pct))
            })
        }
        NumericValue::Math(MathValue::Negate(negate)) => {
            let (px, pct) = calc_numeric(&negate.value)?;
            Some((-px, -pct))
        }
        NumericValue::Math(_) => None,
    }
}

fn compare_filters(
    c: &mut Collector,
    p: &str,
    cv: &ComputedValues,
    fx: &EffectsStyle,
    pt: &PaintStyle,
    pool: &StylePool,
) {
    let filters = &cv.get_effects().filter.0;
    txt(
        c,
        "filter-count",
        p,
        &filters.len().to_string(),
        &fx.filters.len().to_string(),
    );
    let current = current_color(cv);
    for (e, a) in filters.iter().zip(&fx.filters) {
        compare_filter(c, p, e, a, &current, pt.color, pool);
    }
}

fn compare_filter(
    c: &mut Collector,
    p: &str,
    e: &Filter,
    a: &FilterOp,
    current: &style::color::AbsoluteColor,
    sand_current: sand::computed::ColorRef,
    pool: &StylePool,
) {
    match (e, a) {
        (Filter::Blur(l), FilterOp::Blur(v)) => num(c, "filter-blur", p, l.0.px(), *v, 0.02),
        (Filter::Brightness(f), FilterOp::Brightness(v)) => {
            num(c, "filter-brightness", p, f.0, *v, 0.02);
        }
        (Filter::Contrast(f), FilterOp::Contrast(v)) => {
            num(c, "filter-contrast", p, f.0, *v, 0.02);
        }
        (Filter::Grayscale(f), FilterOp::Grayscale(v)) => {
            num(c, "filter-grayscale", p, f.0, *v, 0.02);
        }
        (Filter::HueRotate(angle), FilterOp::HueRotate(v)) => {
            num(c, "filter-hue", p, angle.degrees(), *v, 0.02);
        }
        (Filter::Invert(f), FilterOp::Invert(v)) => num(c, "filter-invert", p, f.0, *v, 0.02),
        (Filter::Opacity(f), FilterOp::Opacity(v)) => num(c, "filter-opacity", p, f.0, *v, 0.02),
        (Filter::Saturate(f), FilterOp::Saturate(v)) => {
            num(c, "filter-saturate", p, f.0, *v, 0.02);
        }
        (Filter::Sepia(f), FilterOp::Sepia(v)) => num(c, "filter-sepia", p, f.0, *v, 0.02),
        (
            Filter::DropShadow(s),
            FilterOp::DropShadow {
                offset_x,
                offset_y,
                blur,
                color,
            },
        ) => {
            num(c, "filter-shadow-x", p, s.horizontal.px(), *offset_x, 0.02);
            num(c, "filter-shadow-y", p, s.vertical.px(), *offset_y, 0.02);
            num(c, "filter-shadow-blur", p, s.blur.0.px(), *blur, 0.02);
            let wc = resolve_color(&s.color, current).0;
            col(
                c,
                "filter-shadow-color",
                p,
                wc,
                sand_color(*color, pool, pool.color_rgba8(sand_current).0),
            );
        }
        (Filter::Url(u), FilterOp::Url(v)) => {
            let quote =
                |s: &str| format!("url(\"{}\")", s.replace('\\', "\\\\").replace('"', "\\\""));
            let expected = match u {
                style::url::ComputedUrl::Valid(url) => quote(url.as_str()),
                style::url::ComputedUrl::Fragment(_, original) => quote(original),
                style::url::ComputedUrl::Invalid(invalid) => quote(invalid),
            };
            let actual = quote(v);
            txt(c, "filter-url", p, &expected, &actual);
        }
        _ => {
            let we = format!("{:?}", e);
            let ae = format!("{:?}", a);
            txt(c, "filter-op", p, &we, &ae);
        }
    }
}

fn stylo_clip_kind(cv: &ComputedValues) -> &'static str {
    match &cv.get_svg().clip_path {
        ClipPath::None | ClipPath::Url(_) => "none",
        ClipPath::Box(_) => "box",
        ClipPath::Shape(shape, _) => match shape.as_ref() {
            BasicShape::Rect(_) => "inset",
            BasicShape::Circle(_) => "circle",
            BasicShape::Ellipse(_) => "ellipse",
            BasicShape::Polygon(_) => "polygon",
            _ => "other",
        },
    }
}

fn sand_clip_kind(spec: Option<&ClipPathSpec>) -> &'static str {
    match spec {
        None | Some(ClipPathSpec::None | ClipPathSpec::Url(_)) => "none",
        Some(ClipPathSpec::Inset { .. }) => "inset",
        Some(ClipPathSpec::Circle { .. }) => "circle",
        Some(ClipPathSpec::Ellipse { .. }) => "ellipse",
        Some(ClipPathSpec::Polygon { .. }) => "polygon",
        Some(ClipPathSpec::Box(_)) => "box",
        Some(ClipPathSpec::Path { .. } | ClipPathSpec::Shape { .. }) => "other",
    }
}

fn wave_font_style(w: &BoxStyle) -> String {
    format!("{:?}", w.font_style)
}

fn sand_font_style(style: FontStyle) -> String {
    match style.as_str() {
        "normal" => "Normal".to_owned(),
        "italic" => "Italic".to_owned(),
        _ => format!("Oblique({:?})", style.degrees()),
    }
}

fn sand_flex_wrap_for_diff(value: sand::computed::FlexWrap) -> sand::computed::FlexWrap {
    use sand::computed::FlexWrap;
    match value {
        FlexWrap::Balance => FlexWrap::NoWrap,
        FlexWrap::WrapReverseBalance => FlexWrap::WrapReverse,
        other => other,
    }
}

fn sand_align_for_diff(value: AlignValue) -> AlignValue {
    match value {
        AlignValue::Legacy => AlignValue::Normal,
        AlignValue::LegacyLeft => AlignValue::Left,
        AlignValue::LegacyRight => AlignValue::Right,
        AlignValue::LegacyCenter => AlignValue::Center,
        other => other,
    }
}

fn sgap(value: GapValue, pool: &StylePool) -> Len {
    match value {
        GapValue::Normal => Len::simple(1, 0.0, 0.0),
        GapValue::Length(lp) => sl(lp, pool),
    }
}

fn sand_tab_size(value: TabSize) -> f32 {
    match value {
        TabSize::Number(n) => n,
        TabSize::Length(px) => px,
    }
}

fn resolve_lp_px(value: LengthPct, basis: f32, pool: &StylePool) -> f32 {
    match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(pct) => basis * pct / 100.0,
        LengthPct::Calc { px, pct } => px + basis * pct / 100.0,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, basis),
    }
}

fn element_path(doc: &Document, node: wave_dom::NodeId) -> String {
    let mut parts = Vec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        if doc.element(id).is_some() {
            parts.push(element_component(doc, id));
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    parts.reverse();
    parts.join(" > ")
}

fn element_component(doc: &Document, node: wave_dom::NodeId) -> String {
    let Some(el) = doc.element(node) else {
        return String::new();
    };
    let name: &str = doc.attr_pool().tag_name(el);
    let mut out = String::from(name);
    if let Some(id) = el.id_str(doc.attr_pool(), doc.strings()) {
        out.push('#');
        out.push_str(id);
    }
    for class in el.classes(doc.attr_pool()) {
        out.push('.');
        out.push_str(&class.0);
    }
    out
}

#[derive(Default)]
struct Collector {
    elements: usize,
    properties: usize,
    mismatches: usize,
    /// Known and unknown differences of one property stay apart, so neither hides the other.
    buckets: FxHashMap<(String, bool), PropertyBucket>,
    pseudo: &'static str,
}

impl Collector {
    fn new() -> Self {
        Self::default()
    }

    fn finish(self) -> OracleReport {
        let mut buckets: Vec<PropertyBucket> = self.buckets.into_values().collect();
        sort_buckets(&mut buckets);
        OracleReport {
            elements_compared: self.elements,
            properties_compared: self.properties,
            total_mismatches: self.mismatches,
            buckets,
        }
    }
}

fn sort_buckets(buckets: &mut [PropertyBucket]) {
    buckets.sort_by(|a, b| {
        b.mismatch_count
            .cmp(&a.mismatch_count)
            .then_with(|| a.property.cmp(&b.property))
    });
}

fn record(c: &mut Collector, prop: &str, p: &str, ok: bool, e: String, a: String) {
    c.properties += 1;
    if ok {
        return;
    }
    c.mismatches += 1;
    let name = if c.pseudo.is_empty() {
        prop.to_owned()
    } else {
        format!("{} {}", c.pseudo, prop)
    };
    let known = is_known_diff(prop, &e, &a);
    let bucket = c
        .buckets
        .entry((name.clone(), known))
        .or_insert_with(|| PropertyBucket {
            property: name,
            mismatch_count: 0,
            sample: MismatchSample {
                element_path: p.to_owned(),
                expected: e,
                actual: a,
            },
        });
    bucket.mismatch_count += 1;
}

fn txt(c: &mut Collector, prop: &str, p: &str, e: &str, a: &str) {
    record(c, prop, p, e == a, e.to_owned(), a.to_owned());
}

fn dbg(c: &mut Collector, prop: &str, p: &str, e: &dyn Debug, a: &dyn Debug) {
    txt(c, prop, p, &format!("{:?}", e), &format!("{:?}", a));
}

fn num(c: &mut Collector, prop: &str, p: &str, e: f32, a: f32, tol: f32) {
    record(c, prop, p, close(e, a, tol), fmt_num(e), fmt_num(a));
}

fn opt(c: &mut Collector, prop: &str, p: &str, e: Option<f32>, a: Option<f32>) {
    let ok = match (e, a) {
        (None, None) => true,
        (Some(x), Some(y)) => close(x, y, 0.025),
        _ => false,
    };
    let et = e.map_or_else(|| "normal".to_owned(), fmt_num);
    let at = a.map_or_else(|| "normal".to_owned(), fmt_num);
    record(c, prop, p, ok, et, at);
}

fn col(c: &mut Collector, prop: &str, p: &str, e: [u8; 4], a: [u8; 4]) {
    record(c, prop, p, e == a, fmt_col(e), fmt_col(a));
}

const BASES: [f32; 5] = [0.0, 100.0, 317.0, 1000.0, 5000.0];

fn non_negative_length(prop: &str) -> bool {
    prop.starts_with("padding-")
        || matches!(
            prop,
            "width"
                | "height"
                | "min-width"
                | "min-height"
                | "max-width"
                | "max-height"
                | "flex-basis"
                | "row-gap"
                | "column-gap"
        )
}

fn len(c: &mut Collector, prop: &str, p: &str, e: Len, a: Len) {
    let (e, a) = if non_negative_length(prop) {
        (nonneg(e), nonneg(a))
    } else {
        (e, a)
    };
    let ok = e.close(a, 0.02);
    let (et, at) = if e.tag == 8 || a.tag == 8 {
        (e.format_samples(), a.format_samples())
    } else {
        (e.format(), a.format())
    };
    record(c, prop, p, ok, et, at);
}

#[derive(Clone, Copy)]
struct Len {
    tag: u8,
    x: f32,
    y: f32,
    samples: [f32; 5],
}

impl Len {
    const AUTO: Self = Self::simple(0, 0.0, 0.0);
    const MIN: Self = Self::simple(4, 0.0, 0.0);
    const MAX: Self = Self::simple(5, 0.0, 0.0);
    const FIT: Self = Self::simple(6, 0.0, 0.0);
    const BAD: Self = Self::simple(7, 0.0, 0.0);

    const fn simple(tag: u8, x: f32, y: f32) -> Self {
        Self {
            tag,
            x,
            y,
            samples: [0.0; 5],
        }
    }

    fn eval_samples(self) -> Option<[f32; 5]> {
        match self.tag {
            1 => Some([self.x; 5]),
            2 => Some(BASES.map(|basis| self.x * basis / 100.0)),
            3 => Some(BASES.map(|basis| self.x + self.y * basis / 100.0)),
            8 => Some(self.samples),
            _ => None,
        }
    }

    fn close(self, other: Self, tol: f32) -> bool {
        if self.tag == 8 || other.tag == 8 {
            let (Some(left), Some(right)) = (self.eval_samples(), other.eval_samples()) else {
                return false;
            };
            return left.iter().zip(right).all(|(a, b)| close(*a, b, tol));
        }
        self.tag == other.tag
            && (self.tag >= 4 || close(self.x, other.x, tol) && close(self.y, other.y, tol))
    }

    fn format(self) -> String {
        match self.tag {
            0 => "auto".to_owned(),
            1 => format!("{}px", fmt_num(self.x)),
            2 => format!("{}%", fmt_num(self.x)),
            3 => format!("calc({}px + {}%)", fmt_num(self.x), fmt_num(self.y)),
            4 => "min-content".to_owned(),
            5 => "max-content".to_owned(),
            6 => "fit-content".to_owned(),
            8 => self.format_samples(),
            _ => "unsupported".to_owned(),
        }
    }

    fn format_samples(self) -> String {
        let Some(samples) = self.eval_samples() else {
            return self.format();
        };
        let parts: Vec<String> = BASES
            .iter()
            .zip(samples)
            .map(|(basis, value)| format!("{}:{}", fmt_num(*basis), fmt_num(value)))
            .collect();
        format!("[{}]", parts.join(", "))
    }
}

/// Clamp a used length to zero for a property that forbids negative values.
fn nonneg(len: Len) -> Len {
    let Some(samples) = len.eval_samples() else {
        return len;
    };
    if samples.iter().all(|value| *value >= 0.0) {
        return len;
    }
    Len {
        tag: 8,
        x: 0.0,
        y: 0.0,
        samples: samples.map(|value| value.max(0.0)),
    }
}

fn expr_len(sample: impl Fn(f32) -> Option<f32>) -> Len {
    let mut samples = [0.0f32; 5];
    for (slot, basis) in samples.iter_mut().zip(BASES) {
        let Some(value) = sample(basis) else {
            return Len::BAD;
        };
        if !value.is_finite() {
            return Len::BAD;
        }
        *slot = value;
    }
    Len {
        tag: 8,
        x: 0.0,
        y: 0.0,
        samples,
    }
}

fn wl(v: WLen) -> Len {
    match v {
        WLen::Px(px) => Len::simple(1, px, 0.0),
        WLen::Percent(pct) => Len::simple(2, pct * 100.0, 0.0),
        WLen::Calc { px, pct } => Len::simple(3, px, pct * 100.0),
        WLen::MinConstPct { .. } | WLen::MaxConstPct { .. } | WLen::CalcExpr(_) => {
            expr_len(|basis| Some(v.resolve(basis)))
        }
    }
}

fn wa(v: WAuto) -> Len {
    match v {
        WAuto::Auto => Len::AUTO,
        WAuto::Px(px) => Len::simple(1, px, 0.0),
        WAuto::Percent(pct) => Len::simple(2, pct * 100.0, 0.0),
        WAuto::Calc { px, pct } => Len::simple(3, px, pct * 100.0),
        WAuto::MinConstPct { .. } | WAuto::MaxConstPct { .. } | WAuto::CalcExpr(_) => {
            expr_len(|basis| v.resolve(Some(basis)))
        }
        WAuto::MinContent => Len::MIN,
        WAuto::MaxContent => Len::MAX,
        WAuto::FitContent => Len::FIT,
        _ => Len::BAD,
    }
}

fn sl(v: LengthPct, pool: &StylePool) -> Len {
    match v {
        LengthPct::Px(px) => Len::simple(1, px, 0.0),
        LengthPct::Pct(pct) => Len::simple(2, pct, 0.0),
        LengthPct::Calc { px, pct } => Len::simple(3, px, pct),
        LengthPct::Expr(id) => expr_len(|basis| Some(pool.resolve_calc_expr(id, basis))),
    }
}

fn sa(v: LengthPctAuto, pool: &StylePool) -> Len {
    match v {
        LengthPctAuto::Auto => Len::AUTO,
        LengthPctAuto::Px(px) => Len::simple(1, px, 0.0),
        LengthPctAuto::Pct(pct) => Len::simple(2, pct, 0.0),
        LengthPctAuto::Calc { px, pct } => Len::simple(3, px, pct),
        LengthPctAuto::Expr(id) => expr_len(|basis| Some(pool.resolve_calc_expr(id, basis))),
        LengthPctAuto::CalcSize(_) => Len::BAD,
        LengthPctAuto::MinContent => Len::MIN,
        LengthPctAuto::MaxContent => Len::MAX,
        LengthPctAuto::FitContent => Len::FIT,
        LengthPctAuto::FitContentLimit(_) | LengthPctAuto::Content => Len::AUTO,
        LengthPctAuto::Stretch => Len::BAD,
    }
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    a == b || (a - b).abs() <= tol
}

fn fmt_num(value: f32) -> String {
    format!("{:.2}", value)
}

// Rounds track px to 0.1px so Stylo's 1/60px Au quantization matches.
fn fmt_track_px(value: f32) -> String {
    let rounded = if value.abs() < 0.05 { 0.0 } else { value };
    format!("{:.1}", rounded)
}

fn fmt_track_len(v: Len) -> String {
    match v.tag {
        1 => format!("{}px", fmt_track_px(v.x)),
        2 => format!("{}%", fmt_num(v.x)),
        3 => format!("calc({}px + {}%)", fmt_track_px(v.x), fmt_num(v.y)),
        _ => v.format(),
    }
}

fn opt_i32(value: Option<i32>) -> String {
    value.map_or_else(|| "auto".to_owned(), |x| x.to_string())
}

fn fmt_col(c: [u8; 4]) -> String {
    format!("#{:02x}{:02x}{:02x}{:02x}", c[0], c[1], c[2], c[3])
}

pub fn format_report(report: &OracleReport) -> String {
    let mut widths = [8usize, 10, 8, 6, 7];
    for b in &report.buckets {
        widths[0] = widths[0].max(b.property.len());
        widths[1] = widths[1].max(b.mismatch_count.to_string().len());
        widths[2] = widths[2].max(b.sample.expected.len());
        widths[3] = widths[3].max(b.sample.actual.len());
        widths[4] = widths[4].max(b.sample.element_path.len());
    }
    let mut out = String::new();
    let headers = ["property", "mismatches", "expected", "actual", "element"];
    push_row(&mut out, &headers, &widths);
    let sep: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
    out.push_str(&sep.join("-+-"));
    out.push('\n');
    for b in &report.buckets {
        let s = &b.sample;
        let count = b.mismatch_count.to_string();
        let cells = [&b.property, &count, &s.expected, &s.actual, &s.element_path];
        push_row(&mut out, &cells, &widths);
    }
    out
}

fn push_row<S: AsRef<str>>(out: &mut String, cells: &[S; 5], w: &[usize; 5]) {
    let padded: Vec<String> = cells
        .iter()
        .zip(w)
        .map(|(c, x)| format!("{:<x$}", c.as_ref(), x = *x))
        .collect();
    out.push_str(&padded.join(" | "));
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_div_style(html: &str, check: impl FnOnce(&ComputedValues)) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        for (node, _) in doc.iter_nodes() {
            let Some(cv) = doc.primary_styles(node) else {
                continue;
            };
            let Some(el) = doc.element(node) else {
                continue;
            };
            let name: &str = doc.attr_pool().tag_name(el);
            if name == "div" {
                check(&cv);
                return;
            }
        }
        panic!("no styled div");
    }

    fn translate_x(cv: &ComputedValues) -> &LengthPercentage {
        let ops = &cv.get_box().transform.0;
        match ops.first() {
            Some(TransformOperation::TranslateX(lp)) => lp,
            other => panic!("expected translateX, got {other:?}"),
        }
    }

    #[test]
    fn outline_width_reads_computed_width() {
        with_div_style(
            "<!doctype html><div style='outline: 2px solid transparent'></div>",
            |cv| assert_eq!(stylo_outline_width(cv), 2.0),
        );
        with_div_style(
            "<!doctype html><div style='outline-width: 8px; outline-style: none'></div>",
            |cv| assert_eq!(stylo_outline_width(cv), 8.0),
        );
    }

    #[test]
    fn font_size_reads_computed_size_before_adjust() {
        with_div_style(
            "<!doctype html><div style='font-size: 16px; font-size-adjust: 0.52'></div>",
            |cv| {
                assert_eq!(cv.get_font().font_size.computed_size().px(), 16.0);
                let adjusted = wave_layout::style_extract::extract_box_style(cv).font_size;
                assert!(adjusted > 16.0, "adjusted {adjusted}");
            },
        );
        with_div_style("<!doctype html><div style='font-size: 20px'></div>", |cv| {
            assert_eq!(cv.get_font().font_size.computed_size().px(), 20.0)
        });
    }

    #[test]
    fn translate_calc_is_linear_and_min_with_percent_is_unsupported() {
        with_div_style(
            "<!doctype html><div style='transform: translateX(calc(-16px + -100%))'></div>",
            |cv| {
                assert_eq!(
                    stylo_lp(translate_x(cv)).format(),
                    "calc(-16.00px + -100.00%)"
                )
            },
        );
        with_div_style(
            "<!doctype html><div style='transform: translateX(min(100px, 50%))'></div>",
            |cv| assert_eq!(stylo_lp(translate_x(cv)).format(), "unsupported"),
        );
    }

    /// Compare Stylo's styles for one page with Sand's for a page of the same shape.
    fn compare_pages(stylo_css: &str, sand_css: &str) -> OracleReport {
        let page = |css: &str| format!("<!doctype html><style>{css}</style><div id='a'></div>");
        let mut doc = Document::from_html(&page(stylo_css));
        doc.resolve_styles();
        let other = Document::from_html(&page(sand_css));
        let sand_dom = WaveDomAdapter::new(&other);
        let config = sand::limits::SandConfig {
            ua_stylesheet: crate::HTML_UA_CSS.to_owned(),
            ..Default::default()
        };
        let sheets = sand_dom.author_stylesheets();
        let sheets: Vec<&str> = sheets.iter().map(String::as_str).collect();
        let media = crate::WaveMediaEnv::from_viewport(other.viewport());
        let fonts = crate::OracleFontMetrics;
        let styles = sand::cascade::resolve_document(&sand_dom, &media, &fonts, &config, &sheets);
        diff_document(&doc, &WaveDomAdapter::new(&doc), &styles)
    }

    #[test]
    fn element_content_mismatch_is_reported() {
        let report = compare_pages("#a { content: 'hi' }", "#a { content: normal }");
        let bucket = report
            .buckets
            .iter()
            .find(|b| b.property == "content")
            .unwrap_or_else(|| panic!("no content bucket: {report:?}"));
        assert_eq!(bucket.sample.expected, "\"hi\"");
        assert_eq!(bucket.sample.actual, "normal");
        let same = compare_pages("#a { content: 'hi' }", "#a { content: 'hi' }");
        assert_eq!(same.unknown_mismatches(), 0, "{same:?}");
    }

    #[test]
    fn pseudo_escaped_content_matches_stylo() {
        let html = r#"<!doctype html><style>#a::before { content: "\41"; }</style>
            <div id="a"></div>"#;
        let report = crate::compare_html(html);
        assert!(
            !report
                .buckets
                .iter()
                .any(|b| b.property == "::before content"),
            "{report:?}"
        );
    }

    #[test]
    fn pseudo_existence_mismatch_is_reported() {
        let report = compare_pages("#a::before { content: 'hi' }", "#a::before { color: red }");
        let bucket = report
            .buckets
            .iter()
            .find(|b| b.property == "::before exists")
            .unwrap_or_else(|| panic!("no ::before exists bucket: {report:?}"));
        assert_eq!(bucket.sample.expected, "yes");
        assert_eq!(bucket.sample.actual, "no");
    }

    #[test]
    fn pseudo_without_content_does_not_exist() {
        let html = r#"<!doctype html><style>#a::before { color: red; }</style>
            <div id="a"></div>"#;
        let report = crate::compare_html(html);
        let exists: Vec<&PropertyBucket> = report
            .buckets
            .iter()
            .filter(|b| b.property == "::before exists")
            .collect();
        assert!(exists.is_empty(), "{exists:?}");
    }

    #[test]
    fn pseudo_elements_compare_the_element_properties() {
        let plain = r#"<!doctype html><style>#a { color: red; }</style><div id="a"></div>"#;
        let with_after = r#"<!doctype html><style>
            #a { color: red; } #a::after { content: "x"; }
        </style><div id="a"></div>"#;
        let plain = crate::compare_html(plain);
        let with_after = crate::compare_html(with_after);
        assert_eq!(with_after.elements_compared, plain.elements_compared + 1);
        let added = with_after.properties_compared - plain.properties_compared;
        assert!(added > 50, "pseudo compared only {added} properties");
    }

    #[test]
    fn anchor_and_wide_color_compare_by_serialization() {
        let html = r#"<!doctype html><style>
            #a { top: anchor(inside); width: anchor-size(--x width); color: color(a98-rgb 10% 10% 10%); }
        </style><div id="a"></div>"#;
        let report = crate::compare_html(html);
        let props: Vec<&str> = report.buckets.iter().map(|b| b.property.as_str()).collect();
        assert!(
            !props.contains(&"top"),
            "unexpected top mismatch: {report:?}"
        );
        assert!(
            !props.contains(&"width"),
            "unexpected width mismatch: {report:?}"
        );
        assert!(
            !props.contains(&"color"),
            "unexpected color mismatch: {report:?}"
        );
    }

    #[test]
    fn calc_size_values_compare_by_basis_and_expression() {
        assert!(calc_size_matches(
            "calc-size(fit-content, 30px + (0.5 * size))",
            "calc-size(fit-content, size * 0.5 + 30px)"
        ));
        assert!(calc_size_matches(
            "calc-size(auto, size)",
            "calc-size(auto, size)"
        ));
        assert!(calc_size_matches(
            "calc-size(auto, min(size, 100px))",
            "calc-size(auto, min(100px, size))"
        ));
        assert!(!calc_size_matches(
            "calc-size(auto, min(size, 100px))",
            "calc-size(auto, max(size, 100px))"
        ));
        assert!(!calc_size_matches(
            "calc-size(min-content, 2 * size)",
            "calc-size(max-content, 2 * size)"
        ));
        assert!(!calc_size_matches(
            "calc-size(min-content, 2 * size)",
            "calc-size(min-content, 3 * size)"
        ));
        assert!(!calc_size_matches("calc-size(auto, size)", "auto"));
        assert!(is_keyword_calc_size("calc-size(auto, size)"));
        assert!(!is_keyword_calc_size("auto"));
    }
}

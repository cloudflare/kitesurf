// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::fmt::Debug;

use rustc_hash::FxHashMap;
use sand::cascade::DocumentStyles;
use sand::computed::{ComputedBox, LengthPct, LengthPctAuto, PaintStyle, RareLayout};
use style::properties::ComputedValues;
use wave_dom::Document;
use wave_layout::style_extract::{
    extract_box_style, BoxStyle, LengthPct as WLen, LengthPctAuto as WAuto, RareBoxStyle,
};
use wave_paint::style_extract::{
    absolute_to_rgba8, blend_mode, computed_border_widths, current_color, extract_outline,
    resolve_color,
};

use crate::dom_adapter::WaveDomAdapter;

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
                .find(|b| b.property == bucket.property)
            {
                Some(existing) => existing.mismatch_count += bucket.mismatch_count,
                None => self.buckets.push(bucket),
            }
        }
        sort_buckets(&mut self.buckets);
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

struct Sand<'a>(&'a ComputedBox, &'a RareLayout, &'a PaintStyle);

pub fn diff_document(doc: &Document, ad: &WaveDomAdapter, st: &DocumentStyles) -> OracleReport {
    let mut c = Collector::new();
    for &node in ad.nodes() {
        let Some(cv) = doc.primary_styles(node) else {
            continue;
        };
        let Some(id) = ad.sand_id(node) else {
            continue;
        };
        let sid = st.style_for(id.as_usize());
        let b = st.pool.get(sid);
        let r = st.pool.rare_layout(b.rare_layout);
        let p = st.pool.paint(b.paint);
        let path = element_path(doc, node);
        c.elements += 1;
        compare_element(&mut c, &path, &cv, &Sand(b, r, p));
    }
    c.finish()
}

fn compare_element(c: &mut Collector, p: &str, cv: &ComputedValues, s: &Sand) {
    let w = extract_box_style(cv);
    let default_rare = RareBoxStyle::default();
    let wr = w.rare.as_deref().unwrap_or(&default_rare);
    let (b, r, pt) = (s.0, s.1, s.2);

    dbg(c, "display", p, &w.display, &b.display);
    dbg(c, "position", p, &w.position, &b.position);
    dbg(c, "float", p, &w.float, &b.float);
    dbg(c, "clear", p, &w.clear, &b.clear);
    dbg(c, "box-sizing", p, &w.box_sizing, &b.box_sizing);
    dbg(c, "writing-mode", p, &w.writing_mode, &b.writing_mode);
    dbg(c, "direction", p, &w.direction, &b.direction);
    len(c, "width", p, wa(w.width), sa(b.width));
    len(c, "height", p, wa(w.height), sa(b.height));
    for i in 0..4 {
        len(c, MARGIN[i], p, wa(w.margin[i]), sa(b.margin[i]));
        len(c, PADDING[i], p, wl(wr.padding[i]), sl(r.padding[i]));
    }
    let border = computed_border_widths(cv);
    let edges = [border.top, border.right, border.bottom, border.left];
    for i in 0..4 {
        num(c, BORDER[i], p, edges[i], b.border_width[i], 0.01);
    }
    dbg(c, "overflow-x", p, &w.overflow_x, &b.overflow_x);
    dbg(c, "overflow-y", p, &w.overflow_y, &b.overflow_y);
    num(c, "font-size", p, w.font_size, b.font_size, 0.01);
    num(c, "font-weight", p, w.font_weight, b.font_weight, 0.01);
    let wave_fs = wave_font_style(&w);
    let sand_fs = format!("{:?}", b.font_style);
    txt(c, "font-style", p, &wave_fs, &sand_fs);
    opt(c, "line-height", p, w.line_height, b.line_height_px());
    dbg(c, "text-align", p, &w.text_align, &b.text_align);
    dbg(c, "white-space", p, &w.white_space, &b.white_space);

    let current = current_color(cv);
    let wc = absolute_to_rgba8(&current);
    col(c, "color", p, wc.0, pt.color.0);
    let bg = resolve_color(&cv.get_background().background_color, &current);
    col(c, "background-color", p, bg.0, pt.background_color.0);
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
    dbg(c, "flex-wrap", p, &wr.flex_wrap, &r.flex_wrap);
    num(c, "flex-grow", p, wr.flex_grow, r.flex_grow, 0.005);
    num(c, "flex-shrink", p, wr.flex_shrink, r.flex_shrink, 0.005);
    let wo = wr.order.to_string();
    let so = r.order.to_string();
    txt(c, "order", p, &wo, &so);
    let ow = extract_outline(cv).map_or(0.0, |o| o.width);
    num(c, "outline-width", p, ow, pt.outline_width, 0.01);
    compare_sizing(c, p, &w, s);
    compare_flex(c, p, &w, r);
    compare_text(c, p, &w, s);
    compare_table(c, p, &w, r);
    compare_paint(c, p, cv, pt);
}

fn compare_sizing(c: &mut Collector, p: &str, w: &BoxStyle, s: &Sand) {
    let r = s.1;
    len(c, "min-width", p, wa(w.min_width()), sa(r.min_width));
    len(c, "min-height", p, wa(w.min_height()), sa(r.min_height));
    len(c, "max-width", p, wa(w.max_width()), sa(r.max_width));
    len(c, "max-height", p, wa(w.max_height()), sa(r.max_height));
    let inset = w.inset();
    for i in 0..4 {
        len(c, INSET[i], p, wa(inset[i]), sa(r.inset[i]));
    }
}

fn compare_flex(c: &mut Collector, p: &str, w: &BoxStyle, r: &RareLayout) {
    len(c, "flex-basis", p, wa(w.flex_basis()), sa(r.flex_basis));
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
    dbg(c, "justify-items", p, &w.justify_items(), &r.justify_items);
    dbg(c, "justify-self", p, &w.justify_self(), &r.justify_self);
    len(c, "row-gap", p, wl(w.row_gap()), sl(r.row_gap));
    len(c, "column-gap", p, wl(w.column_gap()), sl(r.column_gap));
}

fn compare_text(c: &mut Collector, p: &str, w: &BoxStyle, s: &Sand) {
    let r = s.1;
    num(
        c,
        "letter-spacing",
        p,
        w.letter_spacing(),
        r.letter_spacing,
        0.01,
    );
    num(c, "word-spacing", p, w.word_spacing(), r.word_spacing, 0.01);
    len(c, "text-indent", p, wl(w.text_indent()), sl(r.text_indent));
    num(c, "tab-size", p, w.tab_size(), r.tab_size, 0.01);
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

fn wave_font_style(w: &BoxStyle) -> String {
    let raw = format!("{:?}", w.font_style);
    if raw.starts_with("Oblique") {
        return "Oblique".to_owned();
    }
    raw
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
    let mut out = String::from(&*el.local_name);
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
    buckets: FxHashMap<&'static str, PropertyBucket>,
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

fn record(c: &mut Collector, prop: &'static str, p: &str, ok: bool, e: String, a: String) {
    c.properties += 1;
    if ok {
        return;
    }
    c.mismatches += 1;
    let bucket = c.buckets.entry(prop).or_insert_with(|| PropertyBucket {
        property: prop.to_owned(),
        mismatch_count: 0,
        sample: MismatchSample {
            element_path: p.to_owned(),
            expected: e,
            actual: a,
        },
    });
    bucket.mismatch_count += 1;
}

fn txt(c: &mut Collector, prop: &'static str, p: &str, e: &str, a: &str) {
    record(c, prop, p, e == a, e.to_owned(), a.to_owned());
}

fn dbg(c: &mut Collector, prop: &'static str, p: &str, e: &dyn Debug, a: &dyn Debug) {
    txt(c, prop, p, &format!("{:?}", e), &format!("{:?}", a));
}

fn num(c: &mut Collector, prop: &'static str, p: &str, e: f32, a: f32, tol: f32) {
    record(c, prop, p, close(e, a, tol), fmt_num(e), fmt_num(a));
}

fn opt(c: &mut Collector, prop: &'static str, p: &str, e: Option<f32>, a: Option<f32>) {
    let ok = match (e, a) {
        (None, None) => true,
        (Some(x), Some(y)) => close(x, y, 0.025),
        _ => false,
    };
    let et = e.map_or_else(|| "normal".to_owned(), fmt_num);
    let at = a.map_or_else(|| "normal".to_owned(), fmt_num);
    record(c, prop, p, ok, et, at);
}

fn col(c: &mut Collector, prop: &'static str, p: &str, e: [u8; 4], a: [u8; 4]) {
    record(c, prop, p, e == a, fmt_col(e), fmt_col(a));
}

fn len(c: &mut Collector, prop: &'static str, p: &str, e: Len, a: Len) {
    record(c, prop, p, e.close(a, 0.02), e.format(), a.format());
}

#[derive(Clone, Copy)]
struct Len(u8, f32, f32);

impl Len {
    const AUTO: Self = Self(0, 0.0, 0.0);
    const MIN: Self = Self(4, 0.0, 0.0);
    const MAX: Self = Self(5, 0.0, 0.0);
    const FIT: Self = Self(6, 0.0, 0.0);
    const BAD: Self = Self(7, 0.0, 0.0);

    fn close(self, other: Self, tol: f32) -> bool {
        self.0 == other.0
            && (self.0 >= 4 || close(self.1, other.1, tol) && close(self.2, other.2, tol))
    }

    fn format(self) -> String {
        match self.0 {
            0 => "auto".to_owned(),
            1 => format!("{}px", fmt_num(self.1)),
            2 => format!("{}%", fmt_num(self.1)),
            3 => format!("calc({}px + {}%)", fmt_num(self.1), fmt_num(self.2)),
            4 => "min-content".to_owned(),
            5 => "max-content".to_owned(),
            6 => "fit-content".to_owned(),
            _ => "unsupported".to_owned(),
        }
    }
}

fn wl(v: WLen) -> Len {
    match v {
        WLen::Px(px) => Len(1, px, 0.0),
        WLen::Percent(pct) => Len(2, pct * 100.0, 0.0),
        WLen::Calc { px, pct } => Len(3, px, pct * 100.0),
        _ => Len::BAD,
    }
}

fn wa(v: WAuto) -> Len {
    match v {
        WAuto::Auto => Len::AUTO,
        WAuto::Px(px) => Len(1, px, 0.0),
        WAuto::Percent(pct) => Len(2, pct * 100.0, 0.0),
        WAuto::Calc { px, pct } => Len(3, px, pct * 100.0),
        WAuto::MinContent => Len::MIN,
        WAuto::MaxContent => Len::MAX,
        WAuto::FitContent => Len::FIT,
        _ => Len::BAD,
    }
}

fn sl(v: LengthPct) -> Len {
    match v {
        LengthPct::Px(px) => Len(1, px, 0.0),
        LengthPct::Pct(pct) => Len(2, pct, 0.0),
        LengthPct::Calc { px, pct } => Len(3, px, pct),
    }
}

fn sa(v: LengthPctAuto) -> Len {
    match v {
        LengthPctAuto::Auto => Len::AUTO,
        LengthPctAuto::Px(px) => Len(1, px, 0.0),
        LengthPctAuto::Pct(pct) => Len(2, pct, 0.0),
        LengthPctAuto::Calc { px, pct } => Len(3, px, pct),
        LengthPctAuto::MinContent => Len::MIN,
        LengthPctAuto::MaxContent => Len::MAX,
        LengthPctAuto::FitContent => Len::FIT,
    }
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    a == b || (a - b).abs() <= tol
}

fn fmt_num(value: f32) -> String {
    format!("{:.2}", value)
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

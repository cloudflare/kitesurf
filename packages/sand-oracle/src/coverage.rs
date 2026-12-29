// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use sand::cascade::DocumentIndex;
use sand::computed::{
    CalcExprId, CustomPropsId, EffectsStyleId, ExtId, FontFamilyId, GridStyleId, PaintStyleId,
    RareLayoutId, StyleId, StylePool,
};
use sand::limits::SandConfig;
use sand::properties::{lookup_property, property_meta, ValueGrammar};
use serde_json::Value;
use style::custom_properties::Name;
use style::properties::{ComputedValues, NonCustomPropertyId, PropertyDeclarationId, PropertyId};
use wave_dom::ua_css::HTML_UA_CSS;
use wave_dom::Document;

use crate::diff::{diff_document, OracleReport};
use crate::dom_adapter::{WaveDomAdapter, WaveMediaEnv};
use crate::BaselineCounts;

#[derive(Clone, Debug)]
pub struct Case {
    pub file: String,
    pub kind: String,
    pub property: Option<String>,
    pub value: String,
    pub css: String,
    pub body: String,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Status {
    Wrong,
    Missing,
    Extra,
    Match,
    NoEffect,
    Crash,
}

impl Status {
    pub const ALL: [Self; 6] = [
        Self::Wrong,
        Self::Missing,
        Self::Extra,
        Self::Match,
        Self::NoEffect,
        Self::Crash,
    ];

    pub fn as_str(self) -> &'static str {
        ["wrong", "missing", "extra", "match", "no-effect", "crash"][self as usize]
    }
}

#[derive(Clone, Debug)]
pub struct CaseResult {
    pub case: Case,
    pub status: Status,
    pub stylo_value: Option<String>,
    pub sand_value: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub by_property: BTreeMap<String, BTreeMap<Status, usize>>,
    pub totals: BTreeMap<Status, usize>,
    pub uncovered: Vec<String>,
}

pub fn parse_case(line: &str) -> Result<Case, String> {
    let value: Value = serde_json::from_str(line).map_err(|err| format!("invalid JSON: {err}"))?;
    let text = |key: &str| value[key].as_str().unwrap_or("").to_owned();
    let kind = text("kind");
    if kind.is_empty() {
        return Err("missing kind".to_owned());
    }
    let property = text("property");
    Ok(Case {
        file: text("file"),
        kind,
        property: (!property.is_empty()).then_some(property),
        value: text("value"),
        css: text("css"),
        body: text("body"),
    })
}

pub fn read_cases(path: &Path) -> Result<Vec<Case>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let mut cases = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if !line.trim().is_empty() {
            let case = parse_case(line)
                .map_err(|err| format!("{}:{}: {err}", path.display(), index + 1))?;
            cases.push(case);
        }
    }
    Ok(cases)
}

fn page(css: &str, body: &str) -> String {
    format!("<!doctype html><html><head><style>{css}</style></head><body>{body}</body></html>")
}

fn has_target_id(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("id=\"target\"") || lower.contains("id='target'") || lower.contains("id=target")
}

fn stylo_longhands(cv: &ComputedValues) -> Vec<String> {
    let mut out = Vec::new();
    for id in NonCustomPropertyId::iter().filter_map(|id| id.as_longhand()) {
        out.push(cv.computed_value_to_string(PropertyDeclarationId::Longhand(id)));
    }
    out
}

pub(crate) fn stylo_property_value(cv: &ComputedValues, property: &str) -> Option<String> {
    if let Some(stripped) = property.strip_prefix("--") {
        let name = Name::from(stripped);
        return Some(cv.computed_value_to_string(PropertyDeclarationId::Custom(&name)));
    }
    let PropertyId::NonCustom(id) = PropertyId::parse_unchecked_for_testing(property).ok()? else {
        return None;
    };
    let id = id.unaliased();
    if let Some(longhand) = id.as_longhand() {
        return Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)));
    }
    let shorthand = id.as_shorthand()?;
    let values: Vec<String> = shorthand
        .longhands()
        .map(|lh| cv.computed_value_to_string(PropertyDeclarationId::Longhand(lh)))
        .collect();
    Some(values.join("; "))
}

fn resolve_calc_ids(pool: &StylePool, text: &str) -> String {
    let mut out = String::new();
    for (index, part) in text.split("CalcExprId(").enumerate() {
        if index == 0 {
            out.push_str(part);
            continue;
        }
        let (raw, rest) = part.split_once(')').unwrap_or((part, ""));
        if let Ok(number) = raw.parse::<u32>() {
            let id = CalcExprId(number);
            let a = pool.resolve_calc_expr(id, 0.0);
            let b = pool.resolve_calc_expr(id, 100.0);
            let c = pool.resolve_calc_expr(id, 1000.0);
            let _ = write!(out, "calc({a},{b},{c})");
        } else {
            out.push_str("CalcExprId(");
            out.push_str(raw);
        }
        out.push_str(rest);
    }
    out
}

fn sand_snapshot(pool: &StylePool, sid: StyleId) -> String {
    let box_style = *pool.get(sid);
    let mut rare = *pool.rare_layout(box_style.rare_layout);
    let mut paint = *pool.paint(box_style.paint);
    for slot in &mut paint.border_color {
        if slot.is_current() {
            *slot = paint.color;
        }
    }
    if paint.outline_color.is_current() {
        paint.outline_color = paint.color;
    }
    if paint.text_decoration_color.is_current() {
        paint.text_decoration_color = paint.color;
    }
    let grid = pool.grid(rare.grid);
    let effects = pool.effects(paint.effects);
    let ext = pool.ext_style(box_style.ext);
    let fonts = pool.font_families(box_style.font_family);
    let container_fonts = pool.font_families(rare.container_name);
    let mut view = box_style;
    view.rare_layout = RareLayoutId(0);
    view.paint = PaintStyleId(0);
    view.custom_props = CustomPropsId(0);
    view.ext = ExtId(0);
    view.font_family = FontFamilyId(0);
    rare.grid = GridStyleId(0);
    rare.container_name = FontFamilyId(0);
    paint.effects = EffectsStyleId(0);
    let raw = format!(
        "{view:?}|{rare:?}|{paint:?}|{grid:?}|{effects:?}|{ext:?}|{fonts:?}|{container_fonts:?}"
    );
    resolve_calc_ids(pool, &raw)
}

// (report, longhands, sand snapshot, stylo value, sand value)
type PageInfo = (
    OracleReport,
    Vec<String>,
    String,
    Option<String>,
    Option<String>,
);

fn analyze_page(html: &str, property: &str) -> PageInfo {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let target = doc.get_element_by_id("target");
    let stylo = target.and_then(|node| doc.primary_styles(node));
    let (longhands, stylo_value) = match &stylo {
        Some(cv) => (stylo_longhands(cv), stylo_property_value(cv, property)),
        None => (Vec::new(), None),
    };
    let adapter = WaveDomAdapter::new(&doc);
    let media = WaveMediaEnv::from_viewport(doc.viewport());
    let fonts = crate::OracleFontMetrics;
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let sheets = adapter.author_stylesheets();
    let refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
    let index = DocumentIndex::build(&adapter, &media, &config, &refs);
    let styles = index.resolve(&fonts);
    let sand_id = target.and_then(|node| adapter.sand_id(node));
    let sid = sand_id.map(|id| styles.style_for(id.as_usize()));
    let sand = match sid {
        Some(sid) => sand_snapshot(&styles.pool, sid),
        None => String::new(),
    };
    let sand_value = match sid {
        Some(sid) => styles.pool.serialize_property(sid, property),
        None => None,
    };
    let report = diff_document(&doc, &adapter, &styles);
    (report, longhands, sand, stylo_value, sand_value)
}

fn has_new_mismatch(base: &OracleReport, changed: &OracleReport) -> bool {
    if changed.unknown_mismatches() > base.unknown_mismatches() {
        return true;
    }
    changed
        .buckets
        .iter()
        .filter(|bucket| !bucket.is_known())
        .any(|bucket| {
            let previous = base
                .buckets
                .iter()
                .find(|item| item.property == bucket.property);
            previous.is_none_or(|previous| {
                bucket.mismatch_count > previous.mismatch_count
                    || (bucket.mismatch_count == previous.mismatch_count
                        && bucket.sample != previous.sample)
            })
        })
}

fn selector_status(case: &Case) -> Status {
    let css = format!("{}, #never {{ color: rgb(1, 2, 3) }}", case.value);
    let report = crate::compare_html(&page(&css, &case.body));
    if report.unknown_mismatches() == 0 {
        Status::Match
    } else {
        Status::Wrong
    }
}

fn property_status(mismatch: bool, stylo_changed: bool, sand_changed: bool) -> Status {
    match (mismatch, stylo_changed, sand_changed) {
        (true, _, _) => Status::Wrong,
        (false, true, true) => Status::Match,
        (false, true, false) => Status::Missing,
        (false, false, true) => Status::Extra,
        (false, false, false) => Status::NoEffect,
    }
}

fn make_result(case: &Case, status: Status) -> CaseResult {
    CaseResult {
        case: case.clone(),
        status,
        stylo_value: None,
        sand_value: None,
    }
}

pub fn evaluate_case(case: &Case) -> CaseResult {
    if case.kind.ends_with("-selector") {
        return make_result(case, selector_status(case));
    }
    let Some(property) = case.property.as_deref().filter(|name| !name.is_empty()) else {
        return make_result(case, Status::NoEffect);
    };
    let mut body = case.body.clone();
    if !has_target_id(&body) {
        body.push_str("<div id=\"target\"></div>");
    }
    let extra = format!("#target {{ {property}: {} }}", case.value);
    let changed_css = format!("{}\n{extra}", case.css);
    let (br, bl, bs, bv, bsv) = analyze_page(&page(&case.css, &body), property);
    let (cr, cl, cs, cv, csv) = analyze_page(&page(&changed_css, &body), property);
    let custom = property.starts_with("--");
    let stylo_changed = bl != cl || (custom && bv != cv);
    let sand_changed = bs != cs || (custom && bsv != csv);
    let mismatch = has_new_mismatch(&br, &cr);
    let ext_row =
        lookup_property(property).is_some_and(|id| property_meta(id).grammar == ValueGrammar::Ext);
    let status = if ext_row && stylo_changed && sand_changed && cv != csv {
        Status::Wrong
    } else {
        property_status(mismatch, stylo_changed, sand_changed)
    };
    CaseResult {
        case: case.clone(),
        status,
        stylo_value: cv,
        sand_value: csv,
    }
}

pub fn evaluate_guarded(case: &Case) -> CaseResult {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| evaluate_case(case)))
        .unwrap_or_else(|_| make_result(case, Status::Crash))
}

fn stylo_known_properties() -> BTreeSet<String> {
    let enabled =
        |id: NonCustomPropertyId| PropertyId::parse_enabled_for_all_content(id.name()).is_ok();
    NonCustomPropertyId::iter()
        .filter(|id| enabled(*id))
        .map(|id| id.name().to_owned())
        .collect()
}

pub fn summarize(results: &[CaseResult]) -> Summary {
    let mut by_property: BTreeMap<String, BTreeMap<Status, usize>> = BTreeMap::new();
    let mut totals = BTreeMap::new();
    for result in results {
        *totals.entry(result.status).or_insert(0) += 1;
        if let Some(property) = &result.case.property {
            let counts = by_property.entry(property.clone()).or_default();
            *counts.entry(result.status).or_insert(0) += 1;
        }
    }
    let covered: BTreeSet<&str> = by_property.keys().map(String::as_str).collect();
    let uncovered = stylo_known_properties()
        .into_iter()
        .filter(|name| !covered.contains(name.as_str()))
        .collect();
    Summary {
        by_property,
        totals,
        uncovered,
    }
}

pub fn format_summary(summary: &Summary) -> String {
    let line = |counts: &BTreeMap<Status, usize>| {
        let mut parts = Vec::new();
        for status in Status::ALL {
            parts.push(counts.get(&status).copied().unwrap_or(0).to_string());
        }
        parts.join("\t")
    };
    let rank = |counts: &BTreeMap<Status, usize>| {
        counts.get(&Status::Wrong).copied().unwrap_or(0)
            + counts.get(&Status::Missing).copied().unwrap_or(0)
    };
    let mut rows: Vec<_> = summary.by_property.iter().collect();
    rows.sort_by_key(|(name, counts)| (std::cmp::Reverse(rank(counts)), (*name).to_string()));
    let mut out = String::from("property\twrong\tmissing\textra\tmatch\tno-effect\tcrash\n");
    for (property, counts) in rows {
        let _ = writeln!(out, "{property}\t{}", line(counts));
    }
    let _ = writeln!(out, "TOTAL\t{}", line(&summary.totals));
    out.push_str("== uncovered ==\n");
    for property in &summary.uncovered {
        out.push_str(property);
        out.push('\n');
    }
    out
}

pub fn baseline_counts(results: &[CaseResult]) -> BaselineCounts {
    let mut counts = BaselineCounts::new();
    for result in results {
        let Some(property) = &result.case.property else {
            continue;
        };
        if matches!(
            result.status,
            Status::Wrong | Status::Missing | Status::Extra
        ) {
            *counts
                .entry((property.clone(), result.status.as_str().to_owned()))
                .or_insert(0) += 1;
        }
    }
    counts
}

pub fn format_show(result: &CaseResult) -> String {
    format!(
        "{}\t{}\t{}\t{}\tstylo={}\tsand={}",
        result.case.file,
        result.case.kind,
        result.case.value,
        result.status.as_str(),
        result.stylo_value.as_deref().unwrap_or("<none>"),
        result.sand_value.as_deref().unwrap_or("<none>"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(json: &str) -> Status {
        let case = parse_case(json).expect("parse case");
        evaluate_guarded(&case).status
    }

    #[test]
    fn length_percentage_zero_percent_survives_serialization() {
        let values = [
            ("calc(0% + 10px)", "calc(0% + 10px)"),
            ("calc(10% + 0px)", "10%"),
        ];
        let properties = [
            "width",
            "margin-left",
            "padding-left",
            "top",
            "background-position-x",
            "background-position-y",
            "flex-basis",
        ];
        for property in properties {
            for (value, expected) in values {
                let css = format!("#target {{ {property}: {value} }}");
                let html = page(&css, "<div id=\"target\"></div>");
                let (_, _, _, stylo, sand) = analyze_page(&html, property);
                assert_eq!(
                    stylo.as_deref(),
                    Some(expected),
                    "stylo {property}: {value}"
                );
                assert_eq!(sand.as_deref(), Some(expected), "sand {property}: {value}");
            }
        }
    }

    #[test]
    fn a_mismatch_is_wrong_whatever_changed() {
        for (stylo, sand) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(property_status(true, stylo, sand), Status::Wrong);
        }
    }

    #[test]
    fn classifies_each_property_status() {
        assert_eq!(property_status(false, true, false), Status::Missing);
        assert_eq!(property_status(false, false, true), Status::Extra);
        assert_eq!(
            run(
                r#"{"file":"a","kind":"computed","property":"width","value":"10px","body":"<div>x</div>"}"#
            ),
            Status::Match
        );
        assert_eq!(
            run(
                r#"{"file":"a","kind":"invalid","property":"display","value":"bogus-display","body":"<div>x</div>"}"#
            ),
            Status::NoEffect
        );
    }

    #[test]
    fn classifies_selector_cases() {
        assert_eq!(
            run(r#"{"file":"s","kind":"valid-selector","value":"div","body":"<div>x</div>"}"#),
            Status::Match
        );
        assert_eq!(
            run(
                r#"{"file":"s","kind":"invalid-selector","value":".a, :unknown","body":"<div class=a>x</div>"}"#
            ),
            Status::Match
        );
    }

    #[test]
    fn summary_and_baseline_cover_property_statuses() {
        let cases = [
            r#"{"file":"a","kind":"valid","property":"width","value":"10px","body":"<div>x</div>"}"#,
            r#"{"file":"a","kind":"valid","property":"width","value":"bogus","body":"<div>x</div>"}"#,
            r#"{"file":"s","kind":"valid-selector","value":"div","body":"<div>x</div>"}"#,
        ];
        let results: Vec<CaseResult> = cases
            .iter()
            .map(|line| evaluate_guarded(&parse_case(line).expect("case")))
            .collect();
        let summary = summarize(&results);
        assert_eq!(summary.by_property["width"][&Status::Match], 1);
        assert_eq!(summary.by_property["width"][&Status::NoEffect], 1);
        assert_eq!(summary.totals[&Status::Match], 2);
        assert!(summary.uncovered.iter().any(|name| name == "caret-color"));
        assert!(!summary.uncovered.iter().any(|name| name == "width"));
        assert!(baseline_counts(&results).is_empty());
        let rendered = format_summary(&summary);
        assert!(rendered.contains("property\twrong"));
        assert!(rendered.contains("TOTAL\t0\t0\t0\t2\t1\t0"));
    }
}

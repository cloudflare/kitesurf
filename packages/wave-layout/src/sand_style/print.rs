// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Print page boxes and media-type changes read from Sand's rules.

use sand::at_rules::page::{
    Margin, PageOrientation, PagePseudo, PageRule, PageSelector, PageSelectorList, PageSize,
    PageSizeOrientation, PaperSize,
};
use sand::cascade::at_rule_index::AtRuleValue;
use sand::cascade::rule_index::{CascadeKey, Origin, RuleIndex};
use sand::conditional::eval_media_query_list;
use sand::dom::MediaEnv;
use sand::limits::StyleLimits;
use sand::selectors::Specificity;
use sand::syntax::{parse_stylesheet, Rule};
use sand::values::ResolvedLengthPct;

pub struct PrintSheet<'a> {
    pub css: &'a str,
    pub media: Option<&'a str>,
}

pub fn compute_page_box(index: &RuleIndex, is_ltr: bool) -> String {
    let odd = PagePseudo {
        right: is_ltr,
        left: !is_ltr,
        ..Default::default()
    };
    let even = PagePseudo {
        right: !is_ltr,
        left: is_ltr,
        ..Default::default()
    };
    let first = PagePseudo { first: true, ..odd };
    let (mut json, has_selectors) = page_box_of(index, first, None);
    if has_selectors {
        let (even_json, _) = page_box_of(index, even, None);
        let (odd_json, _) = page_box_of(index, odd, None);
        json.pop();
        json.push_str(",\"laterPages\":[");
        json.push_str(&even_json);
        json.push(',');
        json.push_str(&odd_json);
        json.push_str("]}");
    }
    json
}

pub fn page_box_of(index: &RuleIndex, flags: PagePseudo, name: Option<&str>) -> (String, bool) {
    type Matched<'a> = (&'a PageRule, Origin, u16, u32, Specificity);
    let mut has_selectors = false;
    let mut matched: Vec<Matched<'_>> = Vec::new();
    let pages = index
        .page_rules()
        .filter(|r| r.origin == Origin::Author && r.owner.is_none());
    for rule in pages {
        let AtRuleValue::Page {
            selectors,
            rule: parsed,
        } = rule.value
        else {
            continue;
        };
        let empty = selectors.selectors.is_empty();
        let named = selectors
            .selectors
            .iter()
            .any(|s| s.name.as_deref() == name);
        if (empty && name.is_some()) || (!empty && !named) {
            continue;
        }
        has_selectors |= !empty;
        let spec = if empty {
            Some(Specificity::ZERO)
        } else {
            max_specificity(selectors, &flags, name)
        };
        let Some((parsed, spec)) = parsed.as_ref().zip(spec) else {
            continue;
        };
        matched.push((parsed, rule.origin, rule.layer_rank, rule.sheet_rank, spec));
    }

    let mut size_pt = None;
    let mut margins = [None::<f64>; 4];
    let mut orientation = PageOrientation::Upright;
    let mut apply = |rule: &PageRule, important: bool| {
        if let Some(declared) = rule.size.as_ref().filter(|d| d.important == important) {
            let sized = match declared.value {
                PageSize::Auto => None,
                PageSize::Size(w, h) => Some((px_to_pt(w), px_to_pt(h))),
                PageSize::Orientation(value) => Some(oriented(paper_edges(PaperSize::A4), value)),
                PageSize::Paper(paper, value) => Some(oriented(paper_edges(paper), value)),
            };
            if let Some(pts) = sized {
                size_pt = Some(pts);
            }
        }
        if let Some(declared) = rule
            .orientation
            .as_ref()
            .filter(|d| d.important == important)
        {
            orientation = declared.value;
        }
        let m = &rule.margins;
        let sides = [&m.top, &m.right, &m.bottom, &m.left];
        for (side, declared) in sides.into_iter().enumerate() {
            let Some(declared) = declared.as_ref().filter(|d| d.important == important) else {
                continue;
            };
            match declared.value {
                Margin::Auto => margins[side] = Some(0.0),
                Margin::Length(ResolvedLengthPct::Px(px)) => margins[side] = Some(px_to_pt(px)),
                Margin::Length(_) => {}
            }
        }
    };
    for important in [false, true] {
        // Stable, so rules that tie keep the cascade order of `page_rules`.
        matched.sort_by_key(|&(_, origin, layer, sheet, spec)| {
            let key = CascadeKey::new(origin, important, layer, 0, spec, 0);
            (key, sheet)
        });
        for &(rule, ..) in &matched {
            apply(rule, important);
        }
    }
    (page_box_json(size_pt, margins, orientation), has_selectors)
}

fn max_specificity(
    list: &PageSelectorList,
    flags: &PagePseudo,
    name: Option<&str>,
) -> Option<Specificity> {
    list.selectors
        .iter()
        .filter(|s| s.name.as_deref() == name)
        .filter_map(|s| page_specificity(s, flags))
        .max()
}

fn page_specificity(selector: &PageSelector, flags: &PagePseudo) -> Option<Specificity> {
    let p = selector.pseudo;
    let ok = (!p.first || flags.first)
        && (!p.left || flags.left)
        && (!p.right || flags.right)
        && (!p.blank || flags.blank);
    if !ok {
        return None;
    }
    let g = u32::from(p.first) + u32::from(p.blank);
    let h = u32::from(p.left) + u32::from(p.right);
    Some(Specificity::new(u32::from(selector.name.is_some()), g, h))
}

fn px_to_pt(px: f32) -> f64 {
    px as f64 * 0.75
}

const PX_PER_IN: f32 = 96.0;
const PX_PER_MM: f32 = PX_PER_IN / 25.4;

fn paper_edges(paper: PaperSize) -> (f64, f64) {
    let (short, long) = match paper {
        PaperSize::A5 => (148.0 * PX_PER_MM, 210.0 * PX_PER_MM),
        PaperSize::A4 => (210.0 * PX_PER_MM, 297.0 * PX_PER_MM),
        PaperSize::A3 => (297.0 * PX_PER_MM, 420.0 * PX_PER_MM),
        PaperSize::B5 => (176.0 * PX_PER_MM, 250.0 * PX_PER_MM),
        PaperSize::B4 => (250.0 * PX_PER_MM, 353.0 * PX_PER_MM),
        PaperSize::JisB5 => (182.0 * PX_PER_MM, 257.0 * PX_PER_MM),
        PaperSize::JisB4 => (257.0 * PX_PER_MM, 364.0 * PX_PER_MM),
        PaperSize::Letter => (8.5 * PX_PER_IN, 11.0 * PX_PER_IN),
        PaperSize::Legal => (8.5 * PX_PER_IN, 14.0 * PX_PER_IN),
        PaperSize::Ledger => (11.0 * PX_PER_IN, 17.0 * PX_PER_IN),
    };
    (px_to_pt(short), px_to_pt(long))
}

fn oriented(edges: (f64, f64), value: PageSizeOrientation) -> (f64, f64) {
    if value == PageSizeOrientation::Landscape {
        (edges.1, edges.0)
    } else {
        edges
    }
}

fn page_box_json(
    size_pt: Option<(f64, f64)>,
    margins: [Option<f64>; 4],
    orientation: PageOrientation,
) -> String {
    let (width, height) = size_pt.unwrap_or((0.0, 0.0));
    let side = |v: Option<f64>| v.map_or_else(|| String::from("null"), |p| format!("{p}"));
    let orient = match orientation {
        PageOrientation::Upright => "upright",
        PageOrientation::RotateLeft => "rotate-left",
        PageOrientation::RotateRight => "rotate-right",
    };
    let (has_size, has_margin) = (size_pt.is_some(), margins.iter().any(|p| p.is_some()));
    let [top, right, bottom, left] = margins.map(side);
    format!(
        "{{\"hasSize\":{has_size},\"hasMargin\":{has_margin},\"widthPt\":{width},\
         \"heightPt\":{height},\"marginTopPt\":{top},\"marginRightPt\":{right},\
         \"marginBottomPt\":{bottom},\"marginLeftPt\":{left},\"orientation\":\"{orient}\"}}",
    )
}

pub fn media_type_matters<M: MediaEnv>(sheets: &[PrintSheet<'_>], screen: &M, print: &M) -> bool {
    let limits = StyleLimits::default();
    sheets.iter().any(|sheet| {
        if let Some(media) = sheet.media {
            let a = eval_media_query_list(media, screen, &limits);
            if a != eval_media_query_list(media, print, &limits) {
                return true;
            }
        }
        let parsed = parse_stylesheet(sheet.css, &limits);
        rules_differ(sheet.css, &parsed.rules, screen, print, &limits)
    })
}

fn rules_differ<M: MediaEnv>(
    src: &str,
    rules: &[Rule],
    screen: &M,
    print: &M,
    limits: &StyleLimits,
) -> bool {
    rules.iter().any(|rule| match rule {
        Rule::Style(style) => rules_differ(src, &style.nested_rules, screen, print, limits),
        Rule::At(at) => {
            let name = at.name_span.slice(src).trim_start_matches('@');
            let fixed = ["page", "import", "custom-media"];
            if fixed.iter().any(|w| name.eq_ignore_ascii_case(w)) {
                return true;
            }
            if name.eq_ignore_ascii_case("media") {
                let prelude = at.prelude_span.slice(src);
                let a = eval_media_query_list(prelude, screen, limits);
                if a != eval_media_query_list(prelude, print, limits) {
                    return true;
                }
            }
            rules_differ(src, &at.nested_rules, screen, print, limits)
        }
    })
}

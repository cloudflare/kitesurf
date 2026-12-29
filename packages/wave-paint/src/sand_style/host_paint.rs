// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Color parsing and paint, damage and fragmentation reads from a Sand computed style.

use sand::cascade::DocumentStyles;
use sand::computed::{LengthPct, StyleId, StylePool};
use sand::limits::StyleLimits;
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement as SandPseudo;
pub use sand::values::color::{ColorSpace, SpecifiedColor};
use sand::values::color::{parse_specified_color, Color, IS_LEGACY_SRGB};
use sand::values::EvalContext;
use wave_dom::NodeId;
use wave_layout::sand_style::box_style;
use wave_layout::style_extract::BreakValue;

use super::host_geometry::{filter_reach as style_filter_reach, spread};
use wave_layout::sand_style::urls::is_near_pseudo;

/// The pseudo-elements with boxes, as `wave_dom::BOX_PSEUDOS` names them.
const BOX_PSEUDOS: [SandPseudo; 3] = [
    SandPseudo::Before,
    SandPseudo::After,
    SandPseudo::FirstLetter,
];

/// The thickness share `reach_into_content` adds for wavy lines.
const WAVY: f64 = 1.5;

/// Parse a standalone `<color>` through Sand. `currentcolor` stays symbolic.
pub fn parse_computed_color(css: &str) -> Option<SpecifiedColor> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let spec = parse_specified_color(css, false, &eval, &limits)?;
    match spec {
        SpecifiedColor::Absolute(_) | SpecifiedColor::CurrentColor => Some(spec),
        _ => {
            let color =
                spec.resolve_with_palette(Color::BLACK, false, Color::BLACK, &eval, &limits);
            Some(SpecifiedColor::Absolute(color))
        }
    }
}

/// A color with its missing channels resolved, keeping only its legacy-sRGB flag.
fn resolved(color: Color) -> Color {
    let legacy = color.flags & IS_LEGACY_SRGB != 0;
    Color {
        flags: if legacy { IS_LEGACY_SRGB } else { 0 },
        ..color
    }
}

/// Canvas's modern color parse: `currentcolor` resolves to black.
pub(crate) fn parse_modern_css_color(css: &str) -> Option<Color> {
    match parse_computed_color(css)? {
        SpecifiedColor::Absolute(color) => Some(resolved(color)),
        SpecifiedColor::CurrentColor => Some(Color::BLACK),
        _ => None,
    }
}

/// Canvas's modern color serialization, matching Stylo's legacy hex/rgba output.
pub fn serialize_modern_css_color(css: &str) -> Option<String> {
    let color = parse_modern_css_color(css)?;
    if color.flags & IS_LEGACY_SRGB != 0 && color.alpha == 1.0 {
        let [r, g, b, _] = color.to_rgba8();
        return Some(format!("#{r:02x}{g:02x}{b:02x}"));
    }
    let mut out = String::new();
    color.write(&mut out);
    Some(out)
}

/// How far the filters of an element and its box pseudos carry a change around them.
pub fn filter_reach(styles: &DocumentStyles, id: NodeId) -> f64 {
    let pool = &styles.pool;
    let index = id.index() as usize;
    let primary = styles.style_for(index);
    let mut reach = style_filter_reach(pool, primary);
    for pseudo in BOX_PSEUDOS {
        let Some(style) = styles.pseudo_style_for(index, pseudo) else {
            continue;
        };
        let around = style_filter_reach(pool, style);
        if around > 0.0 && !is_near_pseudo(pool, primary, style) {
            return f64::INFINITY;
        }
        reach = reach.max(around);
    }
    reach
}

/// How far an element makes the ink of all in it reach, or `None` when uncertain.
pub fn reach_into_content(styles: &DocumentStyles, id: NodeId) -> Option<f64> {
    let pool = &styles.pool;
    let index = id.index() as usize;
    let box_ = pool.get(styles.style_for(index));
    let paint = pool.paint(box_.paint);
    let has_first_line = styles
        .pseudo_style_for(index, SandPseudo::FirstLine)
        .is_some();
    if has_first_line || spread(&pool.effects(paint.effects).filters) > 0.0 {
        return None;
    }
    if paint.text_decoration_line == 0 {
        return Some(0.0);
    }
    let thickness = pool.ext_value(box_.ext, PropertyId::TextDecorationThickness);
    let Some(ExtValue::LengthPct(value)) = thickness else {
        return Some(0.0);
    };
    Some(f64::from(length_px(*value)?) * WAVY)
}

fn length_px(value: LengthPct) -> Option<f32> {
    match value {
        LengthPct::Px(px) => Some(px),
        LengthPct::Calc { px, pct } if pct == 0.0 => Some(px),
        _ => None,
    }
}

/// The `break-before`, `break-after` and `break-inside` values of `style`.
pub fn break_values(pool: &StylePool, style: StyleId) -> (BreakValue, BreakValue, BreakValue) {
    let style = box_style(pool, style);
    (
        style.break_before(),
        style.break_after(),
        style.break_inside(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use style::values::specified::box_::{BreakBetween, BreakWithin};
    use wave_dom::sand_dom::styled_by_both;
    use wave_dom::Document;

    fn with_style(css: &str) -> (Document, DocumentStyles, NodeId) {
        let (doc, styles) = styled_by_both(&format!("<div id=t style=\"{css}\"></div>"));
        let node = doc.query_selector(doc.root(), "#t").unwrap().unwrap();
        (doc, styles, node)
    }

    #[test]
    fn break_values_match_stylo() {
        let cases = "|break-before: page|break-after: column|break-inside: avoid-page";
        let forces = |v: BreakBetween| {
            !matches!(
                v,
                BreakBetween::Auto | BreakBetween::Column | BreakBetween::Region
            ) && !matches!(v, BreakBetween::Avoid | BreakBetween::AvoidPage)
                && !matches!(v, BreakBetween::AvoidColumn | BreakBetween::AvoidRegion)
        };
        let forced = |v: BreakValue| matches!(v, BreakValue::Always | BreakValue::Page);
        for css in cases.split('|') {
            let (doc, styles, node) = with_style(css);
            let cv = doc.computed_style(node).expect("stylo style");
            let block = cv.get_box();
            let inside = *block.get_break_inside();
            let expected = (
                forces(*block.get_break_before()),
                forces(*block.get_break_after()),
                matches!(inside, BreakWithin::Avoid | BreakWithin::AvoidPage),
            );
            let (before, after, inside) =
                break_values(&styles.pool, styles.style_for(node.index() as usize));
            let actual = (forced(before), forced(after), inside == BreakValue::Avoid);
            assert_eq!(actual, expected, "{css}");
        }
    }
}

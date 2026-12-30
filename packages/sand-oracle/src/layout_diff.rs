// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sand::cascade::{AuthorSheet, DocumentIndex};
use sand::dom::NodeId;
use sand::limits::SandConfig;
use wave_dom::sand_dom::{collect_author_sheets, SandDom};
use wave_dom::ua_css::HTML_UA_CSS;
use wave_dom::Document;
use wave_layout::sand_style::box_style as sand_box_style;
use wave_layout::style_extract as ws;
use wave_layout::style_extract::{extract_box_style, BoxStyle, ColdRare, RareBoxStyle};

use crate::OracleFontMetrics;

const MAX_EXAMPLES: usize = 3;
const MAX_VALUE_CHARS: usize = 80;

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutExample {
    pub element: String,
    pub stylo: String,
    pub sand: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutFieldDiff {
    pub count: usize,
    pub examples: Vec<LayoutExample>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutReport {
    pub elements: usize,
    pub fields: BTreeMap<String, LayoutFieldDiff>,
}

impl LayoutReport {
    pub fn total_differences(&self) -> usize {
        self.fields.values().map(|diff| diff.count).sum()
    }

    pub fn field_count(&self, field: &str) -> usize {
        self.fields.get(field).map_or(0, |diff| diff.count)
    }

    fn record(&mut self, field: &str, element: &str, stylo: String, sand: String) {
        let entry = self.fields.entry(field.to_owned()).or_default();
        entry.count += 1;
        if entry.examples.len() < MAX_EXAMPLES {
            entry.examples.push(LayoutExample {
                element: element.to_owned(),
                stylo: clip(stylo),
                sand: clip(sand),
            });
        }
    }
}

fn clip(text: String) -> String {
    text.chars().take(MAX_VALUE_CHARS).collect()
}

macro_rules! compare_fields {
    ($report:expr, $label:expr, $prefix:literal, $left:expr, $right:expr;
     $($field:ident),* $(,)?) => {{
        let (left, right) = ($left, $right);
        $(
            if left.$field != right.$field {
                let (stylo, sand) = (format!("{:?}", left.$field), format!("{:?}", right.$field));
                $report.record(concat!($prefix, stringify!($field)), $label, stylo, sand);
            }
        )*
    }};
}

macro_rules! compare_flags {
    ($report:expr, $label:expr, $left:expr, $right:expr; $($flag:ident),* $(,)?) => {{
        let (left, right) = ($left, $right);
        $(
            let bit = ws::$flag;
            let (expected, actual) = (left & bit != 0, right & bit != 0);
            if expected != actual {
                let (stylo, sand) = (expected.to_string(), actual.to_string());
                $report.record(stringify!($flag), $label, stylo, sand);
            }
        )*
    }};
}

pub fn compare_box_styles(
    report: &mut LayoutReport,
    label: &str,
    stylo: &BoxStyle,
    sand: &BoxStyle,
) {
    compare_fields!(report, label, "", stylo, sand;
        display, position, float, clear, box_sizing, writing_mode, text_orientation,
        direction, width, height, margin, border, overflow_x, overflow_y, flags,
        font_size, line_height, font_families, generic_family, font_weight, font_style,
        text_align, white_space, text_wrap, word_break, overflow_wrap, line_break,
        vertical_align,
    );
    let default_rare = RareBoxStyle::default();
    let stylo_rare = stylo.rare.as_deref().unwrap_or(&default_rare);
    let sand_rare = sand.rare.as_deref().unwrap_or(&default_rare);
    compare_fields!(report, label, "rare.", stylo_rare, sand_rare;
        transform, deferred_transform, transform_origin_pct, align_content_unsafe,
        clips_paint_contain,
        aspect_ratio_auto, grid, column_count, column_width, column_height, block_align,
        anchor, cold, padding, inset, min_width, min_height, max_width, max_height,
        aspect_ratio, z_index, opacity, order, flex_direction, flex_wrap, flex_grow,
        flex_shrink, flex_basis, align_items, align_self, align_content, justify_content,
        justify_items, justify_self, row_gap, column_gap, table_layout, border_collapse,
        border_spacing, caption_side, font_stretch, text_align_last, text_indent,
        indented_lines, orphans, widows, tab_size, letter_spacing, word_spacing,
        list_style_type, ruby_align, ruby_overhang, line_clamp, text_box, break_before,
        break_after, break_inside,
    );
    let default_cold = ColdRare::default();
    let stylo_cold = stylo_rare.cold.as_deref().unwrap_or(&default_cold);
    let sand_cold = sand_rare.cold.as_deref().unwrap_or(&default_cold);
    compare_fields!(report, label, "cold.", stylo_cold, sand_cold;
        content_text, content_pieces, content_none, content_image, align_self_unsafe,
        justify_self_unsafe, safe_align_items, safe_align_self, safe_align_content,
        safe_justify_content, safe_justify_items, safe_justify_self, will_change_cb,
        will_change_stacking, column_fill, column_wrap, column_span,
        text_overflow_ellipsis, clone_decoration, contain_intrinsic_width,
        contain_intrinsic_height, contain_intrinsic_width_auto,
        contain_intrinsic_height_auto, keeps_auto_min, hides_baselines,
    );
    compare_flags!(report, label, stylo.flags, sand.flags;
        FLAG_HAS_INLINE_EDGES, FLAG_HAS_TRANSFORM, FLAG_HAS_BACKDROP_FILTER, FLAG_HAS_FILTER,
        FLAG_HAS_ISOLATION, FLAG_HAS_MIX_BLEND_MODE, FLAG_HAS_CLIP_PATH, FLAG_HAS_MASK,
        FLAG_HAS_PERSPECTIVE, FLAG_GRID_AUTO_FLOW_COLUMN, FLAG_HAS_CONTAIN_CB,
        FLAG_GRID_AUTO_FLOW_DENSE, FLAG_VISIBILITY_HIDDEN, FLAG_POINTER_EVENTS_NONE,
        FLAG_INLINE_LIST_ITEM, FLAG_ORIGINAL_INLINE_LEVEL, FLAG_IS_SIZE_CONTAINER,
        FLAG_FONT_KERNING, FLAG_FONT_LIGATURES, FLAG_HYPHENS_NONE, FLAG_TAB_SIZE_IS_LENGTH,
        FLAG_LIST_STYLE_INSIDE, FLAG_RUBY_UNDER, FLAG_TEXT_TRANSFORM_UPPERCASE,
        FLAG_TEXT_TRANSFORM_LOWERCASE, FLAG_TEXT_TRANSFORM_CAPITALIZE,
        FLAG_TEXT_SPACING_TRIM_NONE, FLAG_HAS_INLINE_SIZE_CONTAINMENT,
        FLAG_COLUMN_GAP_NORMAL, FLAG_ROW_GAP_NORMAL, FLAG_HAS_SIZE_CONTAINMENT,
        FLAG_SKIPS_CONTENTS,
    );
}

pub fn compare_layout_styles(html: &str) -> LayoutReport {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let dom = SandDom::new(&doc);
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let owned_sheets = collect_author_sheets(&doc);
    let sheets: Vec<AuthorSheet<'_>> = owned_sheets.iter().map(|sheet| sheet.as_sheet()).collect();
    let index = DocumentIndex::build_with_owners(&dom, &dom, &config, &sheets);
    let styles = index.resolve(&OracleFontMetrics);
    let mut report = LayoutReport::default();
    let root = doc.root();
    let nodes = std::iter::once(root).chain(
        doc.iter_nodes()
            .map(|(node, _)| node)
            .filter(|node| *node != root),
    );
    for node in nodes {
        let Some(cv) = doc.primary_styles(node) else {
            continue;
        };
        let id = NodeId(node.index());
        let label = element_label(&doc, node);
        let stylo = extract_box_style(&cv);
        let sand = sand_box_style(&styles.pool, styles.style_for(id.as_usize()));
        report.elements += 1;
        compare_box_styles(&mut report, &label, &stylo, &sand);
    }
    report
}

fn element_label(doc: &Document, node: wave_dom::NodeId) -> String {
    let Some(el) = doc.element(node) else {
        return String::from("?");
    };
    let pool = doc.attr_pool();
    let tag: &str = pool.tag_name(el);
    if let Some(id) = el.id_str(pool, doc.strings()) {
        return format!("{tag}#{id}");
    }
    match el.classes(pool).first() {
        Some(class) => format!("{tag}.{}", &*class.0),
        None => tag.to_owned(),
    }
}

pub fn format_layout_report(report: &LayoutReport) -> String {
    let mut rows: Vec<(&str, &LayoutFieldDiff)> = report
        .fields
        .iter()
        .filter(|(_, diff)| diff.count > 0)
        .map(|(name, diff)| (name.as_str(), diff))
        .collect();
    rows.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(b.0)));
    let mut out = String::new();
    let _ = writeln!(
        out,
        "elements {} | field | differences | element | stylo | sand",
        report.elements
    );
    for (field, diff) in rows {
        for (index, example) in diff.examples.iter().enumerate() {
            let name = if index == 0 { field } else { "" };
            let count = if index == 0 {
                diff.count.to_string()
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "{name} | {count} | {} | {} | {}",
                example.element, example.stylo, example.sand
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wave_layout::style_extract::LengthPctAuto;

    #[test]
    fn declarative_shadow_root_sheets_match_stylo() {
        let html = "<div><template shadowrootmode=open><style>p{width:40px} \
                    ::slotted(b){width:9px} :host{height:7px}</style><p></p><slot></slot>\
                    </template><b></b></div>";
        let report = compare_layout_styles(html);
        assert_eq!(
            report.total_differences(),
            0,
            "{}",
            format_layout_report(&report)
        );
    }

    #[test]
    fn layout_report_counts_only_changed_fields() {
        let html = "<!doctype html><html><body><div style=\"width: 10px\"></div></body></html>";
        let report = compare_layout_styles(html);
        assert!(report.elements > 0);
        assert_eq!(report.field_count("width"), 0);
        let left = BoxStyle::default();
        let mut right = left.clone();
        right.width = LengthPctAuto::Px(20.0);
        let mut changed = LayoutReport::default();
        compare_box_styles(&mut changed, "div", &left, &right);
        assert_eq!(changed.total_differences(), 1);
        assert_eq!(changed.fields.len(), 1);
        assert_eq!(changed.field_count("width"), 1);
        assert_eq!(changed.fields["width"].examples[0].element, "div");
    }
}

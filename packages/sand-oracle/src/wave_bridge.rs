// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use sand::cascade::DocumentStyles;
use sand::cascade::apply::parse;
use sand::computed as sc;
use sand::computed::{
    BlendMode as SBlend, LengthPct as SLen, LengthPctAuto as SAuto, Visibility as SVis,
};
use wave_dom::Document;
use wave_layout::geometry::{Direction, WritingMode};
use wave_layout::style_extract as ws;
use wave_layout::style_extract::{
    BoxStyle, FontFamilyEntry, LengthPct as WLen, LengthPctAuto as WAuto, RareBoxStyle,
    FLAG_COLUMN_GAP_NORMAL, FLAG_FONT_KERNING, FLAG_FONT_LIGATURES, FLAG_HAS_INLINE_EDGES,
    FLAG_HAS_MIX_BLEND_MODE, FLAG_ROW_GAP_NORMAL, FLAG_VISIBILITY_HIDDEN,
};

macro_rules! map_enum {
    ($fn_name:ident, $from:ty => $to:ty { $($variant:ident),* $(,)? }) => {
        fn $fn_name(value: $from) -> $to {
            match value {
                $(<$from>::$variant => <$to>::$variant,)*
            }
        }
    };
}

fn map_display(v: sc::DisplayMode) -> ws::DisplayMode {
    use sc::DisplayMode as S;
    use ws::DisplayMode as W;
    match v {
        S::None => W::None,
        S::Contents => W::Contents,
        S::Block => W::Block,
        S::Inline => W::Inline,
        S::InlineBlock => W::InlineBlock,
        S::Flex => W::Flex,
        S::InlineFlex => W::InlineFlex,
        S::Grid => W::Grid,
        S::InlineGrid => W::InlineGrid,
        S::Table => W::Table,
        S::InlineTable => W::InlineTable,
        S::TableRowGroup => W::TableRowGroup,
        S::TableHeaderGroup => W::TableHeaderGroup,
        S::TableFooterGroup => W::TableFooterGroup,
        S::TableRow => W::TableRow,
        S::TableCell => W::TableCell,
        S::TableColumn => W::TableColumn,
        S::TableColumnGroup => W::TableColumnGroup,
        S::TableCaption => W::TableCaption,
        S::ListItem | S::FlowRootListItem | S::InlineListItem | S::InlineFlowRootListItem => {
            W::ListItem
        }
        S::FlowRoot => W::FlowRoot,
        S::Ruby => W::Ruby,
        S::BlockRuby => W::BlockRuby,
        S::RubyBase => W::RubyBase,
        S::RubyBaseContainer => W::RubyBaseContainer,
        S::RubyText => W::RubyText,
        S::RubyTextContainer => W::RubyTextContainer,
    }
}
map_enum!(map_position, sc::PositionKind => ws::PositionKind { Static, Relative, Absolute, Fixed, Sticky });
fn map_float(value: sc::FloatSide, ltr: bool) -> ws::FloatSide {
    use sc::FloatSide as S;
    use ws::FloatSide as W;
    match value {
        S::None => W::None,
        S::Left => W::Left,
        S::Right => W::Right,
        S::InlineStart if ltr => W::Left,
        S::InlineStart => W::Right,
        S::InlineEnd if ltr => W::Right,
        S::InlineEnd => W::Left,
    }
}
fn map_clear(value: sc::ClearSide, ltr: bool) -> ws::ClearSide {
    use sc::ClearSide as S;
    use ws::ClearSide as W;
    match value {
        S::None => W::None,
        S::Left => W::Left,
        S::Right => W::Right,
        S::Both => W::Both,
        S::InlineStart if ltr => W::Left,
        S::InlineStart => W::Right,
        S::InlineEnd if ltr => W::Right,
        S::InlineEnd => W::Left,
    }
}
map_enum!(map_box_sizing, sc::BoxSizing => ws::BoxSizing { ContentBox, BorderBox });
map_enum!(map_writing_mode, sc::WritingMode => WritingMode { HorizontalTb, VerticalRl, VerticalLr, SidewaysRl, SidewaysLr });
map_enum!(map_text_orientation, sc::TextOrientation => ws::TextOrientation { Mixed, Upright, Sideways });
map_enum!(map_direction, sc::Direction => Direction { Ltr, Rtl });
map_enum!(map_overflow, sc::OverflowMode => ws::OverflowMode { Visible, Hidden, Clip, Scroll, Auto });
fn map_text_align(value: sc::TextAlign) -> ws::TextAlign {
    use sc::TextAlign as S;
    use ws::TextAlign as W;
    match value {
        S::Start => W::Start,
        S::End => W::End,
        S::Left => W::Left,
        S::Right => W::Right,
        S::Center => W::Center,
        S::Justify => W::Justify,
        S::WebkitCenter => W::Center,
        S::WebkitLeft => W::Left,
        S::WebkitRight => W::Right,
    }
}
fn map_text_wrap(value: sc::TextWrapStyle) -> ws::TextWrapStyle {
    match value {
        sc::TextWrapStyle::Balance => ws::TextWrapStyle::Balance,
        sc::TextWrapStyle::Pretty => ws::TextWrapStyle::Pretty,
        _ => ws::TextWrapStyle::Auto,
    }
}
map_enum!(map_flex_direction, sc::FlexDirection => ws::FlexDirection { Row, RowReverse, Column, ColumnReverse });
fn map_flex_wrap(value: sc::FlexWrap) -> ws::FlexWrap {
    match value {
        sc::FlexWrap::Wrap => ws::FlexWrap::Wrap,
        sc::FlexWrap::WrapReverse | sc::FlexWrap::WrapReverseBalance => ws::FlexWrap::WrapReverse,
        _ => ws::FlexWrap::NoWrap,
    }
}

fn map_align(value: sc::AlignValue) -> ws::AlignValue {
    match value {
        sc::AlignValue::Legacy => ws::AlignValue::Normal,
        sc::AlignValue::LegacyLeft => ws::AlignValue::Left,
        sc::AlignValue::LegacyRight => ws::AlignValue::Right,
        sc::AlignValue::LegacyCenter => ws::AlignValue::Center,
        sc::AlignValue::Auto => ws::AlignValue::Auto,
        sc::AlignValue::Normal => ws::AlignValue::Normal,
        sc::AlignValue::Stretch => ws::AlignValue::Stretch,
        sc::AlignValue::Start => ws::AlignValue::Start,
        sc::AlignValue::End => ws::AlignValue::End,
        sc::AlignValue::FlexStart => ws::AlignValue::FlexStart,
        sc::AlignValue::FlexEnd => ws::AlignValue::FlexEnd,
        sc::AlignValue::SelfStart => ws::AlignValue::SelfStart,
        sc::AlignValue::SelfEnd => ws::AlignValue::SelfEnd,
        sc::AlignValue::Left => ws::AlignValue::Left,
        sc::AlignValue::Right => ws::AlignValue::Right,
        sc::AlignValue::Center => ws::AlignValue::Center,
        sc::AlignValue::AnchorCenter => ws::AlignValue::Center,
        sc::AlignValue::Baseline => ws::AlignValue::Baseline,
        sc::AlignValue::LastBaseline => ws::AlignValue::LastBaseline,
        sc::AlignValue::SpaceBetween => ws::AlignValue::SpaceBetween,
        sc::AlignValue::SpaceAround => ws::AlignValue::SpaceAround,
        sc::AlignValue::SpaceEvenly => ws::AlignValue::SpaceEvenly,
        sc::AlignValue::SafeStart | sc::AlignValue::UnsafeStart => ws::AlignValue::Start,
        sc::AlignValue::SafeEnd | sc::AlignValue::UnsafeEnd => ws::AlignValue::End,
        sc::AlignValue::SafeFlexStart | sc::AlignValue::UnsafeFlexStart => {
            ws::AlignValue::FlexStart
        }
        sc::AlignValue::SafeFlexEnd | sc::AlignValue::UnsafeFlexEnd => ws::AlignValue::FlexEnd,
        sc::AlignValue::SafeSelfStart | sc::AlignValue::UnsafeSelfStart => {
            ws::AlignValue::SelfStart
        }
        sc::AlignValue::SafeSelfEnd | sc::AlignValue::UnsafeSelfEnd => ws::AlignValue::SelfEnd,
        sc::AlignValue::SafeLeft | sc::AlignValue::UnsafeLeft => ws::AlignValue::Left,
        sc::AlignValue::SafeRight | sc::AlignValue::UnsafeRight => ws::AlignValue::Right,
        sc::AlignValue::SafeCenter | sc::AlignValue::UnsafeCenter => ws::AlignValue::Center,
    }
}
map_enum!(map_table_layout, sc::TableLayoutMode => ws::TableLayoutMode { Auto, Fixed });
map_enum!(map_border_collapse, sc::BorderCollapse => ws::BorderCollapse { Separate, Collapse });
map_enum!(map_caption_side, sc::CaptionSide => ws::CaptionSide { Top, Bottom });
map_enum!(map_list_style_type, sc::ListStyleType => ws::ListStyleType { None, Disc, Circle, Square, Decimal, DecimalLeadingZero, LowerRoman, UpperRoman, LowerAlpha, UpperAlpha, LowerGreek, Armenian, Georgian, DisclosureOpen, DisclosureClosed, Other });
fn map_line_break(value: sc::LineBreakMode) -> ws::LineBreakStrictnessMode {
    use sc::LineBreakMode as S;
    use ws::LineBreakStrictnessMode as W;
    match value {
        S::Auto => W::Auto,
        S::Loose => W::Loose,
        S::Normal => W::Normal,
        S::Strict => W::Strict,
        S::Anywhere => W::Anywhere,
        // Wave has no after-white-space keyword; its computed value is auto.
        S::AfterWhiteSpace => W::Auto,
    }
}
map_enum!(map_overflow_wrap, sc::OverflowWrap => ws::OverflowWrap { Normal, BreakWord, Anywhere });

fn map_word_break_wrap(b: &sc::ComputedBox) -> (ws::WordBreak, ws::OverflowWrap) {
    let word_break = match b.word_break {
        sc::WordBreak::BreakAll => ws::WordBreak::BreakAll,
        sc::WordBreak::KeepAll => ws::WordBreak::KeepAll,
        _ => ws::WordBreak::Normal,
    };
    if b.word_break == sc::WordBreak::BreakWord {
        return (ws::WordBreak::Normal, ws::OverflowWrap::Anywhere);
    }
    (word_break, map_overflow_wrap(b.overflow_wrap))
}

fn map_lp(value: SLen) -> WLen {
    match value {
        SLen::Px(px) => WLen::Px(px),
        SLen::Pct(pct) => WLen::Percent(pct / 100.0),
        SLen::Calc { px, pct } => WLen::Calc {
            px,
            pct: pct / 100.0,
        },
        // The oracle diff evaluates sand expressions directly.
        SLen::Expr(_) => WLen::Px(0.0),
    }
}

fn map_gap(value: sc::GapValue) -> WLen {
    match value {
        sc::GapValue::Normal => WLen::Px(0.0),
        sc::GapValue::Length(lp) => map_lp(lp),
    }
}

fn resolve_lp(value: SLen, basis: f32) -> f32 {
    match value {
        SLen::Px(px) => px,
        SLen::Pct(pct) => basis * pct / 100.0,
        SLen::Calc { px, pct } => px + basis * pct / 100.0,
        SLen::Expr(_) => 0.0,
    }
}

fn map_lpa(value: SAuto) -> WAuto {
    match value {
        SAuto::Auto => WAuto::Auto,
        SAuto::Px(px) => WAuto::Px(px),
        SAuto::Pct(pct) => WAuto::Percent(pct / 100.0),
        SAuto::Calc { px, pct } => WAuto::Calc {
            px,
            pct: pct / 100.0,
        },
        SAuto::MinContent => WAuto::MinContent,
        SAuto::MaxContent => WAuto::MaxContent,
        SAuto::FitContent => WAuto::FitContent,
        SAuto::FitContentLimit(_) | SAuto::Stretch | SAuto::Content => WAuto::Auto,
        // wave-layout's CalcSizeData is private, so the oracle maps it to auto.
        SAuto::CalcSize(_) => WAuto::Auto,
        // The oracle diff evaluates sand expressions directly.
        SAuto::Expr(_) => WAuto::Px(0.0),
    }
}

// wave-layout keeps these three enums private, so read each variant from a cached
// Stylo extraction instead of naming the types here.
const VARIANT_HTML: &str = r#"<!doctype html><html><head><style>div:nth-child(1){white-space:normal;font-style:normal;font-family:serif}div:nth-child(2){white-space:nowrap;font-style:italic;font-family:sans-serif}div:nth-child(3){white-space:pre;font-style:oblique;font-family:monospace}div:nth-child(4){white-space:pre-wrap;font-style:normal;font-family:cursive}div:nth-child(5){white-space:pre-line;font-style:italic;font-family:fantasy}div:nth-child(6){white-space:break-spaces;font-style:oblique;font-family:system-ui}</style></head><body><div></div><div></div><div></div><div></div><div></div><div></div></body></html>"#;

thread_local! {
    static VARIANTS: RefCell<Option<[BoxStyle; 6]>> = const { RefCell::new(None) };
}

fn extract_div_styles(html: &str) -> Vec<BoxStyle> {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    doc.iter_nodes()
        .filter_map(|(node, _)| {
            let el = doc.element(node)?;
            let name: &str = doc.attr_pool().tag_name(el);
            if !el.ns().is_html() || name != "div" {
                return None;
            }
            doc.primary_styles(node)
                .map(|cv| ws::extract_box_style(&cv))
        })
        .collect()
}

fn build_variants() -> [BoxStyle; 6] {
    let styles = extract_div_styles(VARIANT_HTML);
    std::array::from_fn(|i| styles.get(i).map_or_else(BoxStyle::default, Clone::clone))
}

fn with_variants<R>(fill: impl FnOnce(&[BoxStyle; 6]) -> R) -> R {
    VARIANTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        fill(slot.get_or_insert_with(build_variants))
    })
}

// Wave's font style carries an oblique angle, so read it from a cached Stylo
// extraction instead of naming the private type.
thread_local! {
    static OBLIQUE_STYLES: RefCell<HashMap<u32, BoxStyle>> = RefCell::new(HashMap::new());
}

fn oblique_box_style(degrees: f32) -> BoxStyle {
    let bits = degrees.to_bits();
    OBLIQUE_STYLES.with(|cell| {
        if let Some(style) = cell.borrow().get(&bits) {
            return style.clone();
        }
        let html = format!(
            "<!doctype html><html><head><style>div{{font-style:oblique {degrees}deg}}</style></head><body><div></div></body></html>"
        );
        let style = extract_div_styles(&html)
            .into_iter()
            .next()
            .expect("the oblique probe has one styled div");
        cell.borrow_mut().insert(bits, style.clone());
        style
    })
}

fn map_flags(b: &sc::ComputedBox, rare: &sc::RareLayout, paint: &sc::PaintStyle) -> u32 {
    let mut flags = b.flags & (FLAG_FONT_KERNING | FLAG_FONT_LIGATURES);
    let has_edges = b.border_width.iter().any(|w| *w != 0.0)
        || paint.opacity < 1.0
        || b.margin
            .iter()
            .any(|v| map_lpa(*v).resolve(Some(1.0)).is_some_and(|x| x != 0.0))
        || b.padding.iter().any(|v| map_lp(*v).resolve(1.0) != 0.0);
    let hidden = paint.visibility != SVis::Visible;
    let blend = paint.mix_blend_mode != SBlend::Normal;
    let row_normal = rare.row_gap == sc::GapValue::Normal;
    let col_normal = rare.column_gap == sc::GapValue::Normal;
    flags |= if has_edges { FLAG_HAS_INLINE_EDGES } else { 0 };
    flags |= if hidden { FLAG_VISIBILITY_HIDDEN } else { 0 };
    flags |= if blend { FLAG_HAS_MIX_BLEND_MODE } else { 0 };
    flags |= if row_normal { FLAG_ROW_GAP_NORMAL } else { 0 };
    flags |= if col_normal {
        FLAG_COLUMN_GAP_NORMAL
    } else {
        0
    };
    flags
}

fn map_rare(rare: &sc::RareLayout, font_size: f32) -> RareBoxStyle {
    let mut out = RareBoxStyle::default();
    out.inset = rare.inset.map(map_lpa);
    out.min_width = map_lpa(rare.min_width);
    out.min_height = map_lpa(rare.min_height);
    out.max_width = map_lpa(rare.max_width);
    out.max_height = map_lpa(rare.max_height);
    out.aspect_ratio = rare
        .aspect_ratio
        .ratio
        .filter(|(w, h)| *w != 0.0 && *h != 0.0)
        .map(|(w, h)| w / h);
    out.z_index = rare.z_index;
    out.order = rare.order;
    out.flex_direction = map_flex_direction(rare.flex_direction);
    out.flex_wrap = map_flex_wrap(rare.flex_wrap);
    out.flex_grow = rare.flex_grow;
    out.flex_shrink = rare.flex_shrink;
    out.flex_basis = map_lpa(rare.flex_basis);
    out.align_items = map_align(rare.align_items);
    out.align_self = map_align(rare.align_self);
    out.align_content = map_align(rare.align_content);
    out.justify_content = map_align(rare.justify_content);
    out.justify_items = map_align(rare.justify_items);
    out.justify_self = map_align(rare.justify_self);
    out.row_gap = map_gap(rare.row_gap);
    out.column_gap = map_gap(rare.column_gap);
    out.table_layout = map_table_layout(rare.table_layout);
    out.border_collapse = map_border_collapse(rare.border_collapse);
    out.border_spacing = rare.border_spacing;
    out.caption_side = map_caption_side(rare.caption_side);
    out.letter_spacing = resolve_lp(rare.letter_spacing, font_size);
    out.word_spacing = resolve_lp(rare.word_spacing, font_size);
    out.text_indent = map_lp(rare.text_indent);
    out.tab_size = match rare.tab_size {
        sc::TabSize::Number(n) => n,
        sc::TabSize::Length(px) => px,
    };
    out.list_style_type = map_list_style_type(rare.list_style_type);
    out.column_count = u16::try_from(rare.column_count).unwrap_or(u16::MAX);
    out.column_width = rare.column_width;
    out.orphans = u8::try_from(rare.orphans).unwrap_or(u8::MAX);
    out.widows = u8::try_from(rare.widows).unwrap_or(u8::MAX);
    out
}

pub fn to_wave_box_style(styles: &DocumentStyles, node_idx: usize) -> ws::BoxStyle {
    let id = styles.style_for(node_idx);
    let zoom = styles.pool.effective_zoom(id);
    let b = styles.pool.get(id);
    let rare_layout = styles.pool.rare_layout(b.rare_layout);
    let paint = styles.pool.paint(b.paint);
    let margin = b.margin.map(map_lpa);
    let flags = map_flags(b, rare_layout, paint);
    let has_padding = b.padding.iter().any(|v| map_lp(*v).resolve(1.0) != 0.0);
    let used_font_size = b.used_font_size(zoom);
    let rare = if b.rare_layout == sc::RareLayoutId(0) && !has_padding {
        None
    } else {
        let mut rare_box = map_rare(rare_layout, used_font_size);
        rare_box.padding = b.padding.map(map_lp);
        // BoxStyle::rare is an Arc although RareBoxStyle is not Sync.
        #[allow(clippy::arc_with_non_send_sync)]
        let rare_box = Arc::new(rare_box);
        Some(rare_box)
    };
    let (word_break, overflow_wrap) = map_word_break_wrap(b);
    with_variants(|variants| {
        let generic_family = variants[b.generic_family as usize].generic_family;
        let mut families: Vec<FontFamilyEntry> = styles
            .pool
            .font_families(b.font_family)
            .iter()
            .map(|entry| match parse::generic_family(entry) {
                Some(generic) => {
                    FontFamilyEntry::Generic(variants[generic as usize].generic_family)
                }
                None => FontFamilyEntry::Named(Arc::from(parse::family_name(entry).as_ref())),
            })
            .collect();
        if families.is_empty() && b.generic_family != sc::GenericFamily::Serif {
            families.push(FontFamilyEntry::Generic(generic_family));
        }
        ws::BoxStyle {
            display: map_display(b.display),
            position: map_position(b.position),
            float: map_float(b.float, b.direction == sc::Direction::Ltr),
            clear: map_clear(b.clear, b.direction == sc::Direction::Ltr),
            box_sizing: map_box_sizing(b.box_sizing),
            writing_mode: map_writing_mode(b.writing_mode),
            text_orientation: map_text_orientation(b.text_orientation),
            direction: map_direction(b.direction),
            width: map_lpa(b.width),
            height: map_lpa(b.height),
            margin,
            border: b.border_width,
            overflow_x: map_overflow(b.overflow_x),
            overflow_y: map_overflow(b.overflow_y),
            flags,
            font_size: used_font_size,
            line_height: b.line_height_px(zoom),
            font_families: families.into(),
            generic_family,
            font_weight: b.font_weight,
            font_style: match b.font_style.as_str() {
                "normal" => variants[0].font_style,
                "italic" => variants[1].font_style,
                _ => oblique_box_style(b.font_style.degrees()).font_style,
            },
            text_align: map_text_align(b.text_align),
            white_space: variants[b.white_space as usize].white_space,
            text_wrap: map_text_wrap(b.text_wrap),
            word_break,
            overflow_wrap,
            line_break: map_line_break(b.line_break),
            rare,
            ..ws::BoxStyle::default()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_adapter::{WaveDomAdapter, WaveMediaEnv};
    use crate::OracleFontMetrics;
    use sand::cascade::resolve_document;
    use sand::limits::SandConfig;
    use wave_dom::ua_css::HTML_UA_CSS;
    use wave_layout::style_extract::extract_box_style;

    macro_rules! assert_fields {
        ($a:expr; $b:expr; $($field:ident);* $(;)?) => {
            $( assert_eq!($a.$field, $b.$field, stringify!($field)); )*
        };
    }

    const HTML: &str = r#"<!doctype html><html><head><style>
.probe { width: 120px; height: 50%; margin: 4px 6px; border: 2px solid; font-size: 20px; line-height: 1.5; font-weight: 700; font-style: italic; font-family: monospace; text-align: center; white-space: pre-wrap; text-wrap: balance; word-break: break-all; overflow-wrap: anywhere; line-break: strict; }
.rare { display: flex; padding: 4px 8px; top: 5px; min-width: 10px; max-height: 50%; aspect-ratio: 2; z-index: 3; order: 2; flex-direction: column; flex-wrap: wrap; flex-grow: 2; flex-shrink: 0.5; flex-basis: 25%; align-items: center; align-self: flex-end; align-content: space-between; justify-content: space-around; justify-items: center; justify-self: stretch; row-gap: 6px; column-gap: 12px; table-layout: fixed; border-collapse: collapse; border-spacing: 2px 4px; caption-side: bottom; letter-spacing: 1px; word-spacing: 2px; text-indent: 10px; tab-size: 4; list-style-type: square; column-count: 2; column-width: 100px; orphans: 3; widows: 4; }
</style></head><body><div class="probe"></div><div class="probe rare"></div></body></html>"#;

    fn is_probe(doc: &Document, node: wave_dom::NodeId) -> bool {
        let Some(el) = doc.element(node) else {
            return false;
        };
        let name: &str = doc.attr_pool().tag_name(el);
        name == "div" && el.classes(doc.attr_pool()).iter().any(|c| &*c.0 == "probe")
    }

    #[test]
    fn sand_box_style_matches_stylo() {
        let mut doc = Document::from_html(HTML);
        doc.resolve_styles();
        let adapter = WaveDomAdapter::new(&doc);
        let media = WaveMediaEnv::from_viewport(doc.viewport());
        let config = SandConfig {
            ua_stylesheet: HTML_UA_CSS.to_owned(),
            ..SandConfig::default()
        };
        let sheets = adapter.author_stylesheets();
        let author_refs: Vec<&str> = sheets.iter().map(String::as_str).collect();
        let styles = resolve_document(&adapter, &media, &OracleFontMetrics, &config, &author_refs);
        let mut compared = 0usize;
        for &node in adapter.nodes() {
            if !is_probe(&doc, node) {
                continue;
            }
            let Some(cv) = doc.primary_styles(node) else {
                continue;
            };
            let Some(id) = adapter.sand_id(node) else {
                continue;
            };
            let wave = extract_box_style(&cv);
            let sand = to_wave_box_style(&styles, id.as_usize());
            compared += 1;
            assert_fields! { sand; wave;
                display; position; float; clear; box_sizing; writing_mode; text_orientation;
                direction; width; height; margin; border; overflow_x; overflow_y; flags;
                font_size; line_height; font_families; generic_family; font_weight; font_style;
                text_align; white_space; text_wrap; word_break; overflow_wrap; line_break;
                vertical_align;
            }
            match (&sand.rare, &wave.rare) {
                (None, None) => {}
                (Some(sr), Some(wr)) => {
                    assert_fields! { sr; wr;
                        padding; inset; min_width; min_height; max_width; max_height;
                        aspect_ratio; z_index; order; flex_direction; flex_wrap; flex_grow;
                        flex_shrink; flex_basis; align_items; align_self; align_content;
                        justify_content; justify_items; justify_self; row_gap; column_gap;
                        table_layout; border_collapse; border_spacing; caption_side;
                        letter_spacing; word_spacing; text_indent; tab_size; list_style_type;
                        column_count; column_width; orphans; widows;
                    }
                }
                (s, w) => panic!("rare presence mismatch: {s:?} vs {w:?}"),
            }
        }
        assert_eq!(compared, 2);
    }
}

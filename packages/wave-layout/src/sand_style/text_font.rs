// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text, font and generated-content fields of a box style from a Sand style.

use std::num::NonZeroU32;
use std::sync::Arc;

use sand::cascade::apply::parse;
use sand::computed as sc;
use sand::limits::StyleLimits;
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::syntax::{tokenize, unescape_css, TokenKind};
use sand::{StyleId, StylePool};
use style::counter_style::{CounterStyle, Symbol, Symbols, SymbolsType};
use style::values::CustomIdent;
use style::{ArcSlice, Atom, OwnedStr};
use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WhiteSpaceMode, WordBreak};
use wave_text::fonts::{FontStyle, GenericFamily};

use super::lengths;
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{
    clamp_used_length, content_join_text, layout_length, used_font_size, AlignValue, BoxStyle,
    ContentPiece, FontFamilies, FontFamilyEntry, FontVariantCapsMode, IndentedLines, ListStyleType,
    OverEdge, RareBoxStyle, RubyAlign, RubyOverhang, TextAlign, TextBox, TextOrientation,
    TextWrapStyle, UnderEdge, VerticalAlign, FLAG_FONT_KERNING, FLAG_FONT_LIGATURES,
    FLAG_HYPHENS_NONE, FLAG_LIST_STYLE_INSIDE, FLAG_POINTER_EVENTS_NONE, FLAG_RUBY_UNDER,
    FLAG_TAB_SIZE_IS_LENGTH, FLAG_TEXT_SPACING_TRIM_NONE, FLAG_TEXT_TRANSFORM_CAPITALIZE,
    FLAG_TEXT_TRANSFORM_LOWERCASE, FLAG_TEXT_TRANSFORM_UPPERCASE, FLAG_VISIBILITY_HIDDEN,
};

macro_rules! map_direct {
    ($name:ident, $from:ty, $to:ty, [$($v:ident),* $(,)?]) => {
        fn $name(value: $from) -> $to {
            match value { $(<$from>::$v => <$to>::$v,)* }
        }
    };
}

macro_rules! keyword_map {
    ($name:ident, $to:ty, $default:expr, [$($key:literal => $value:expr),* $(,)?]) => {
        fn $name(word: &str) -> $to {
            match word { $($key => $value,)* _ => $default }
        }
    };
}

map_direct!(
    map_writing_mode,
    sc::WritingMode,
    WritingMode,
    [HorizontalTb, VerticalRl, VerticalLr, SidewaysRl, SidewaysLr]
);
map_direct!(
    map_text_orientation,
    sc::TextOrientation,
    TextOrientation,
    [Mixed, Upright, Sideways]
);
map_direct!(map_direction, sc::Direction, Direction, [Ltr, Rtl]);
map_direct!(
    map_white_space,
    sc::WhiteSpaceMode,
    WhiteSpaceMode,
    [Normal, Nowrap, Pre, PreWrap, PreLine, BreakSpaces]
);
map_direct!(
    map_list_style_type,
    sc::ListStyleType,
    ListStyleType,
    [
        None,
        Disc,
        Circle,
        Square,
        Decimal,
        DecimalLeadingZero,
        LowerRoman,
        UpperRoman,
        LowerAlpha,
        UpperAlpha,
        LowerGreek,
        Armenian,
        Georgian,
        DisclosureOpen,
        DisclosureClosed,
        Other
    ]
);
map_direct!(
    map_overflow_wrap,
    sc::OverflowWrap,
    OverflowWrap,
    [Normal, BreakWord, Anywhere]
);
map_direct!(
    map_generic_family,
    sc::GenericFamily,
    GenericFamily,
    [Serif, SansSerif, Monospace, Cursive, Fantasy, SystemUi]
);

keyword_map!(map_variant_caps, FontVariantCapsMode, FontVariantCapsMode::Normal, [
    "small-caps" => FontVariantCapsMode::SmallCaps,
    "all-small-caps" => FontVariantCapsMode::AllSmallCaps,
    "petite-caps" => FontVariantCapsMode::PetiteCaps,
    "all-petite-caps" => FontVariantCapsMode::AllPetiteCaps,
    "unicase" => FontVariantCapsMode::Unicase,
    "titling-caps" => FontVariantCapsMode::TitlingCaps,
]);

keyword_map!(map_text_align_last, Option<TextAlign>, None, [
    "start" => Some(TextAlign::Start),
    "end" => Some(TextAlign::End),
    "left" => Some(TextAlign::Left),
    "right" => Some(TextAlign::Right),
    "center" => Some(TextAlign::Center),
    "justify" => Some(TextAlign::Justify),
]);

keyword_map!(map_ruby_align, RubyAlign, RubyAlign::SpaceAround, [
    "start" => RubyAlign::Start,
    "center" => RubyAlign::Center,
    "space-between" => RubyAlign::SpaceBetween,
]);

keyword_map!(map_ruby_overhang, RubyOverhang, RubyOverhang::Auto, [
    "spaces" => RubyOverhang::Spaces,
]);

keyword_map!(map_vertical_align_word, VerticalAlign, VerticalAlign::Baseline, [
    "sub" => VerticalAlign::Sub,
    "super" => VerticalAlign::Super,
    "top" => VerticalAlign::Top,
    "text-top" => VerticalAlign::TextTop,
    "middle" => VerticalAlign::Middle,
    "-webkit-baseline-middle" => VerticalAlign::Middle,
    "bottom" => VerticalAlign::Bottom,
    "text-bottom" => VerticalAlign::TextBottom,
]);

fn map_text_align(value: sc::TextAlign) -> TextAlign {
    use sc::TextAlign as S;
    match value {
        S::Start => TextAlign::Start,
        S::End => TextAlign::End,
        S::Left | S::WebkitLeft => TextAlign::Left,
        S::Right | S::WebkitRight => TextAlign::Right,
        S::Center | S::WebkitCenter => TextAlign::Center,
        S::Justify => TextAlign::Justify,
    }
}

fn map_text_wrap(value: sc::TextWrapStyle) -> TextWrapStyle {
    match value {
        sc::TextWrapStyle::Balance => TextWrapStyle::Balance,
        sc::TextWrapStyle::Pretty => TextWrapStyle::Pretty,
        _ => TextWrapStyle::Auto,
    }
}

fn map_line_break(value: sc::LineBreakMode) -> LineBreakStrictnessMode {
    match value {
        sc::LineBreakMode::Loose => LineBreakStrictnessMode::Loose,
        sc::LineBreakMode::Normal => LineBreakStrictnessMode::Normal,
        sc::LineBreakMode::Strict => LineBreakStrictnessMode::Strict,
        sc::LineBreakMode::Anywhere => LineBreakStrictnessMode::Anywhere,
        _ => LineBreakStrictnessMode::Auto,
    }
}

fn map_font_style(value: sc::FontStyle) -> FontStyle {
    match value.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        _ => FontStyle::Oblique(value.degrees()),
    }
}

fn map_word_break_wrap(b: &sc::ComputedBox) -> (WordBreak, OverflowWrap) {
    let word_break = match b.word_break {
        sc::WordBreak::BreakAll => WordBreak::BreakAll,
        sc::WordBreak::KeepAll => WordBreak::KeepAll,
        _ => WordBreak::Normal,
    };
    if b.word_break == sc::WordBreak::BreakWord {
        return (WordBreak::Normal, OverflowWrap::Anywhere);
    }
    (word_break, map_overflow_wrap(b.overflow_wrap))
}

fn map_line_height(value: sc::LineHeightValue, font_size: f32) -> Option<f32> {
    match value {
        sc::LineHeightValue::Normal => None,
        sc::LineHeightValue::Number(n) => {
            Some(layout_length((font_size * 64.0).round() / 64.0 * n))
        }
        sc::LineHeightValue::Px(px) => Some((clamp_used_length(px) * 64.0).round() / 64.0),
    }
}

fn resolve_length_pct(pool: &StylePool, value: sc::LengthPct, basis: f32) -> f32 {
    match value {
        sc::LengthPct::Px(px) => px,
        sc::LengthPct::Pct(pct) => basis * pct / 100.0,
        sc::LengthPct::Calc { px, pct } => px + basis * pct / 100.0,
        sc::LengthPct::Expr(id) => pool.resolve_calc_expr(id, basis),
    }
}

fn ext_keyword(
    pool: &StylePool,
    b: &sc::ComputedBox,
    prop: PropertyId,
    default: &'static str,
) -> &'static str {
    match pool.ext_value(b.ext, prop) {
        Some(ExtValue::Keyword(word)) => *word,
        _ => default,
    }
}

fn value_has_word(value: Option<&ExtValue>, word: &str) -> bool {
    match value {
        Some(ExtValue::Keyword(keyword)) => *keyword == word,
        Some(ExtValue::List { items, .. }) => items
            .iter()
            .any(|item| matches!(item, ExtValue::Keyword(keyword) if *keyword == word)),
        _ => false,
    }
}

fn map_font_families(
    pool: &StylePool,
    b: &sc::ComputedBox,
) -> (Vec<FontFamilyEntry>, GenericFamily) {
    let mut families = Vec::new();
    for entry in pool.font_families(b.font_family) {
        if let Some(generic) = parse::generic_family(entry) {
            families.push(FontFamilyEntry::Generic(map_generic_family(generic)));
        } else {
            let name = parse::family_name(entry);
            families.push(FontFamilyEntry::Named(Arc::from(name.as_ref())));
        }
    }
    let generic = map_generic_family(b.generic_family);
    if families.is_empty() && b.generic_family != sc::GenericFamily::Serif {
        families.push(FontFamilyEntry::Generic(generic));
    }
    (families, generic)
}

fn feature_settings(pool: &StylePool, b: &sc::ComputedBox) -> Vec<([u8; 4], u32)> {
    let Some(ExtValue::List { items, .. }) = pool.ext_value(b.ext, PropertyId::FontFeatureSettings)
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter() {
        let (tag, value) = match item {
            ExtValue::Str(tag) => (tag, 1),
            ExtValue::List { items: pair, .. } => match pair.as_ref() {
                [ExtValue::Str(tag), ExtValue::Integer(value)] => {
                    (tag, u32::try_from(*value).unwrap_or(0))
                }
                _ => continue,
            },
            _ => continue,
        };
        if let Ok(bytes) = <[u8; 4]>::try_from(tag.as_bytes()) {
            out.push((bytes, value));
        }
    }
    out
}

fn font_stretch(pool: &StylePool, b: &sc::ComputedBox) -> f32 {
    match pool.ext_value(b.ext, PropertyId::FontWidth) {
        Some(ExtValue::Percent(pct)) => *pct,
        _ => 100.0,
    }
}

fn over_edge(word: &str) -> OverEdge {
    match word {
        "cap" => OverEdge::Cap,
        "ex" => OverEdge::Ex,
        _ => OverEdge::Text,
    }
}

fn under_edge(word: &str) -> UnderEdge {
    if word == "alphabetic" {
        UnderEdge::Alphabetic
    } else {
        UnderEdge::Text
    }
}

fn text_box(pool: &StylePool, b: &sc::ComputedBox) -> TextBox {
    let trim = ext_keyword(pool, b, PropertyId::TextBoxTrim, "none");
    let (trim_start, trim_end) = match trim {
        "trim-start" => (true, false),
        "trim-end" => (false, true),
        "trim-both" => (true, true),
        _ => (false, false),
    };
    let (over, under) = match pool.ext_value(b.ext, PropertyId::TextBoxEdge) {
        Some(ExtValue::Keyword(word)) if *word != "auto" => (over_edge(*word), UnderEdge::Text),
        Some(ExtValue::List { items, .. }) => match items.as_ref() {
            [ExtValue::Keyword(over), ExtValue::Keyword(under)] => {
                (over_edge(over), under_edge(under))
            }
            _ => (OverEdge::Text, UnderEdge::Text),
        },
        _ => (OverEdge::Text, UnderEdge::Text),
    };
    TextBox::new(trim_start, trim_end, over, under)
}

fn vertical_align_length(value: sc::LengthPct) -> VerticalAlign {
    match value {
        sc::LengthPct::Px(px) => {
            let px = layout_length(px);
            if px == 0.0 {
                VerticalAlign::Baseline
            } else {
                VerticalAlign::Length(px)
            }
        }
        sc::LengthPct::Pct(pct) => VerticalAlign::Percent(pct / 100.0),
        sc::LengthPct::Calc { px, pct } => {
            let pct = pct / 100.0;
            if px == 0.0 {
                VerticalAlign::Percent(pct)
            } else if pct == 0.0 {
                VerticalAlign::Length(layout_length(px))
            } else {
                VerticalAlign::Calc { px, pct }
            }
        }
        sc::LengthPct::Expr(_) => VerticalAlign::Baseline,
    }
}

fn vertical_align(pool: &StylePool, b: &sc::ComputedBox) -> VerticalAlign {
    match pool.ext_value(b.ext, PropertyId::VerticalAlign) {
        Some(ExtValue::Keyword(word)) => map_vertical_align_word(*word),
        Some(ExtValue::LengthPct(lp)) => vertical_align_length(*lp),
        _ => VerticalAlign::Baseline,
    }
}

fn block_align(value: sc::TextAlign) -> Option<AlignValue> {
    match value {
        sc::TextAlign::WebkitCenter => Some(AlignValue::Center),
        sc::TextAlign::WebkitLeft => Some(AlignValue::Left),
        sc::TextAlign::WebkitRight => Some(AlignValue::Right),
        _ => None,
    }
}

fn is_ellipsis(pool: &StylePool, b: &sc::ComputedBox) -> bool {
    matches!(
        pool.ext_value(b.ext, PropertyId::TextOverflow),
        Some(ExtValue::Keyword("ellipsis"))
    )
}

fn unquote_css_string(raw: &str) -> String {
    let inner = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            raw.strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(raw);
    unescape_css(inner).into_owned()
}

fn symbols_type(word: &str) -> Option<SymbolsType> {
    for (name, ty) in [
        ("cyclic", SymbolsType::Cyclic),
        ("numeric", SymbolsType::Numeric),
        ("alphabetic", SymbolsType::Alphabetic),
        ("symbolic", SymbolsType::Symbolic),
        ("fixed", SymbolsType::Fixed),
    ] {
        if word.eq_ignore_ascii_case(name) {
            return Some(ty);
        }
    }
    None
}

fn parse_symbols(inner: &str) -> CounterStyle {
    let tokens = tokenize(inner, &StyleLimits::default());
    let mut ty = SymbolsType::Symbolic;
    let mut symbols = Vec::new();
    let mut first = true;
    for token in &tokens {
        let text = token.span.slice(inner);
        match token.kind {
            TokenKind::Whitespace | TokenKind::Eof => continue,
            TokenKind::Ident => {
                let word = unescape_css(text);
                let type_keyword = if first { symbols_type(&word) } else { None };
                if let Some(found) = type_keyword {
                    ty = found;
                } else {
                    symbols.push(Symbol::Ident(CustomIdent(Atom::from(word.as_ref()))));
                }
            }
            TokenKind::String => {
                symbols.push(Symbol::String(OwnedStr::from(unquote_css_string(text))));
            }
            _ => {}
        }
        first = false;
    }
    CounterStyle::Symbols {
        ty,
        symbols: Symbols(ArcSlice::from_iter(symbols.into_iter())),
    }
}

fn counter_style(style: &str) -> CounterStyle {
    let inner = style
        .get(..8)
        .filter(|prefix| prefix.eq_ignore_ascii_case("symbols("))
        .and_then(|_| style.strip_suffix(')'))
        .map(|rest| &rest[8..]);
    match inner {
        Some(inner) => parse_symbols(inner),
        None => CounterStyle::Name(CustomIdent(Atom::from(style))),
    }
}

fn content_pieces(items: &[sc::ContentItem]) -> Box<[ContentPiece]> {
    let mut pieces = Vec::new();
    for item in items {
        match item {
            sc::ContentItem::Text(text) => pieces.push(ContentPiece::String(text.clone())),
            sc::ContentItem::Url(url) => pieces.push(ContentPiece::Image(url.clone())),
            sc::ContentItem::Counter { name, style } => pieces.push(ContentPiece::Counter {
                name: name.clone(),
                style: counter_style(style),
            }),
            sc::ContentItem::Counters {
                name,
                separator,
                style,
            } => pieces.push(ContentPiece::Counters {
                name: name.clone(),
                separator: separator.clone(),
                style: counter_style(style),
            }),
            sc::ContentItem::OpenQuote => pieces.push(ContentPiece::OpenQuote),
            sc::ContentItem::CloseQuote => pieces.push(ContentPiece::CloseQuote),
            sc::ContentItem::NoOpenQuote => pieces.push(ContentPiece::NoOpenQuote),
            sc::ContentItem::NoCloseQuote => pieces.push(ContentPiece::NoCloseQuote),
            sc::ContentItem::Image(_) => {}
        }
    }
    pieces.into_boxed_slice()
}

pub(crate) fn fill(
    pool: &StylePool,
    style: StyleId,
    out: &mut BoxStyle,
    rare: &mut RareBoxStyle,
    flags: &mut u32,
) {
    let b = pool.get(style);
    let layout = pool.rare_layout(b.rare_layout);
    let zoom = pool.effective_zoom(style);
    let used_size = b.used_font_size(zoom);

    out.writing_mode = map_writing_mode(b.writing_mode);
    out.text_orientation = map_text_orientation(b.text_orientation);
    out.direction = map_direction(b.direction);
    out.font_size = used_font_size(used_size);
    out.line_height = map_line_height(b.line_height, used_size);
    let caps = map_variant_caps(ext_keyword(pool, b, PropertyId::FontVariantCaps, "normal"));
    let settings = feature_settings(pool, b);
    let (families, generic) = map_font_families(pool, b);
    out.font_families = FontFamilies::new(families, caps, settings);
    out.generic_family = generic;
    out.font_weight = b.font_weight;
    out.font_style = map_font_style(b.font_style);
    out.text_align = map_text_align(b.text_align);
    let white_space = map_white_space(b.white_space);
    out.white_space = white_space;
    out.text_wrap = map_text_wrap(b.text_wrap);
    let (word_break, overflow_wrap) = map_word_break_wrap(b);
    out.word_break = word_break;
    out.overflow_wrap = overflow_wrap;
    out.line_break = map_line_break(b.line_break);
    out.vertical_align = vertical_align(pool, b);

    rare.font_stretch = font_stretch(pool, b);
    rare.text_align_last =
        map_text_align_last(ext_keyword(pool, b, PropertyId::TextAlignLast, "auto"));
    if let Some(indent) = lengths::length_pct(pool, layout.text_indent) {
        rare.text_indent = indent;
    }
    rare.indented_lines = IndentedLines::new(
        layout.text_indent_flags & 1 != 0,
        layout.text_indent_flags & 2 != 0,
    );
    rare.orphans = layout.orphans.clamp(1, 255) as u8;
    rare.widows = layout.widows.clamp(1, 255) as u8;
    rare.tab_size = match layout.tab_size {
        sc::TabSize::Number(n) => n,
        sc::TabSize::Length(px) => px,
    };
    if matches!(layout.tab_size, sc::TabSize::Length(_)) {
        *flags |= FLAG_TAB_SIZE_IS_LENGTH;
    }
    rare.letter_spacing =
        clamp_used_length(resolve_length_pct(pool, layout.letter_spacing, used_size));
    rare.word_spacing = clamp_used_length(resolve_length_pct(pool, layout.word_spacing, used_size));
    rare.list_style_type = map_list_style_type(layout.list_style_type);
    rare.ruby_align = map_ruby_align(ext_keyword(pool, b, PropertyId::RubyAlign, "space-around"));
    rare.ruby_overhang = map_ruby_overhang(ext_keyword(pool, b, PropertyId::RubyOverhang, "auto"));
    rare.text_box = text_box(pool, b);
    rare.block_align = block_align(b.text_align);
    rare.line_clamp = if layout.box_orient_vertical && layout.line_clamp != 0 {
        NonZeroU32::new(layout.line_clamp)
    } else {
        None
    };

    let content = pool.content(layout.content);
    rare.content_none = matches!(content, sc::Content::None);
    if let sc::Content::Items { items, .. } = content {
        let pieces = content_pieces(items);
        rare.content_text = content_join_text(&pieces);
        rare.content_pieces = pieces;
        rare.content_image = matches!(items.as_slice(), [sc::ContentItem::Image(_)]);
    }
    let ellipsis = is_ellipsis(pool, b)
        && !white_space.allows_wrap()
        && b.overflow_x != sc::OverflowMode::Visible;
    if ellipsis {
        rare.text_overflow_ellipsis = true;
    }

    // Both flags are on in the default box style.
    *flags &= !(FLAG_FONT_KERNING | FLAG_FONT_LIGATURES);
    if ext_keyword(pool, b, PropertyId::FontKerning, "auto") != "none" {
        *flags |= FLAG_FONT_KERNING;
    }
    let ligatures = pool.ext_value(b.ext, PropertyId::FontVariantLigatures);
    if !value_has_word(ligatures, "none") && !value_has_word(ligatures, "no-common-ligatures") {
        *flags |= FLAG_FONT_LIGATURES;
    }
    if ext_keyword(pool, b, PropertyId::Hyphens, "manual") == "none" {
        *flags |= FLAG_HYPHENS_NONE;
    }
    if ext_keyword(pool, b, PropertyId::ListStylePosition, "outside") == "inside" {
        *flags |= FLAG_LIST_STYLE_INSIDE;
    }
    let ruby = ext_keyword(pool, b, PropertyId::RubyPosition, "over");
    if ruby == "under" || ruby == "alternate under" {
        *flags |= FLAG_RUBY_UNDER;
    }
    let transform = pool.ext_value(b.ext, PropertyId::TextTransform);
    if value_has_word(transform, "uppercase") {
        *flags |= FLAG_TEXT_TRANSFORM_UPPERCASE;
    } else if value_has_word(transform, "lowercase") {
        *flags |= FLAG_TEXT_TRANSFORM_LOWERCASE;
    } else if value_has_word(transform, "capitalize") {
        *flags |= FLAG_TEXT_TRANSFORM_CAPITALIZE;
    }
    if ext_keyword(pool, b, PropertyId::TextSpacingTrim, "normal") == "space-all" {
        *flags |= FLAG_TEXT_SPACING_TRIM_NONE;
    }
    if pool.paint(b.paint).visibility != sc::Visibility::Visible {
        *flags |= FLAG_VISIBILITY_HIDDEN;
    }
    if ext_keyword(pool, b, PropertyId::PointerEvents, "auto") == "none" {
        *flags |= FLAG_POINTER_EVENTS_NONE;
    }
}

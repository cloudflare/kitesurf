// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Data-driven property table, shorthand expansion, and CSS-wide keywords.

pub mod shorthand;

pub use shorthand::expand_shorthand;

/// Static metadata for one longhand property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PropertyMeta {
    pub id: PropertyId,
    pub name: &'static str,
    pub inherited: bool,
    pub grammar: ValueGrammar,
}

macro_rules! properties {
    ($($id:ident $name:literal $inherited:literal $grammar:ident;)*) => {
        /// Identifier of every supported longhand property, in table order.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(u16)]
        pub enum PropertyId { $($id,)* Custom }

        static PROPERTY_TABLE: &[PropertyMeta] = &[
            $(p(PropertyId::$id, $name, $inherited, ValueGrammar::$grammar),)*
        ];
    };
}

properties! {
    AlignContent "align-content" false Keyword;
    AlignItems "align-items" false Keyword;
    AlignSelf "align-self" false Keyword;
    AspectRatio "aspect-ratio" false AspectRatio;
    BackgroundColor "background-color" false Color;
    BorderBottomColor "border-bottom-color" false Color;
    BorderBottomLeftRadius "border-bottom-left-radius" false LengthPct;
    BorderBottomRightRadius "border-bottom-right-radius" false LengthPct;
    BorderBottomStyle "border-bottom-style" false Keyword;
    BorderBottomWidth "border-bottom-width" false BorderWidth;
    BorderCollapse "border-collapse" true Keyword;
    BorderLeftColor "border-left-color" false Color;
    BorderLeftStyle "border-left-style" false Keyword;
    BorderLeftWidth "border-left-width" false BorderWidth;
    BorderRightColor "border-right-color" false Color;
    BorderRightStyle "border-right-style" false Keyword;
    BorderRightWidth "border-right-width" false BorderWidth;
    BorderTopColor "border-top-color" false Color;
    BorderTopLeftRadius "border-top-left-radius" false LengthPct;
    BorderTopRightRadius "border-top-right-radius" false LengthPct;
    BorderTopStyle "border-top-style" false Keyword;
    BorderTopWidth "border-top-width" false BorderWidth;
    Bottom "bottom" false LengthPctAuto;
    BoxSizing "box-sizing" false Keyword;
    Color "color" true Color;
    ColumnCount "column-count" false Integer;
    ColumnGap "column-gap" false LengthPct;
    ColumnWidth "column-width" false LengthPct;
    Display "display" false Keyword;
    FlexBasis "flex-basis" false LengthPctAuto;
    FlexDirection "flex-direction" false Keyword;
    FlexGrow "flex-grow" false Number;
    FlexShrink "flex-shrink" false Number;
    FlexWrap "flex-wrap" false Keyword;
    Float "float" false Keyword;
    FontFamily "font-family" true FontFamily;
    FontSize "font-size" true FontSize;
    FontStyle "font-style" true Keyword;
    FontWeight "font-weight" true FontWeight;
    GridAutoFlow "grid-auto-flow" false Keyword;
    GridAutoRows "grid-auto-rows" false Raw;
    GridTemplateColumns "grid-template-columns" false Raw;
    GridTemplateRows "grid-template-rows" false Raw;
    Height "height" false LengthPctAuto;
    JustifyContent "justify-content" false Keyword;
    JustifyItems "justify-items" false Keyword;
    JustifySelf "justify-self" false Keyword;
    Left "left" false LengthPctAuto;
    LineHeight "line-height" true LineHeight;
    ListStyleImage "list-style-image" true Raw;
    ListStylePosition "list-style-position" true Keyword;
    ListStyleType "list-style-type" true Keyword;
    MarginBottom "margin-bottom" false LengthPctAuto;
    MarginLeft "margin-left" false LengthPctAuto;
    MarginRight "margin-right" false LengthPctAuto;
    MarginTop "margin-top" false LengthPctAuto;
    MaxHeight "max-height" false LengthPctAuto;
    MaxWidth "max-width" false LengthPctAuto;
    MinHeight "min-height" false LengthPctAuto;
    MinWidth "min-width" false LengthPctAuto;
    Opacity "opacity" false Number;
    Order "order" false Integer;
    OutlineColor "outline-color" false Color;
    OutlineStyle "outline-style" false Keyword;
    OutlineWidth "outline-width" false BorderWidth;
    OverflowX "overflow-x" false Keyword;
    OverflowY "overflow-y" false Keyword;
    PaddingBottom "padding-bottom" false LengthPct;
    PaddingLeft "padding-left" false LengthPct;
    PaddingRight "padding-right" false LengthPct;
    PaddingTop "padding-top" false LengthPct;
    Position "position" false Keyword;
    Right "right" false LengthPctAuto;
    RowGap "row-gap" false LengthPct;
    TableLayout "table-layout" false Keyword;
    TextAlign "text-align" true Keyword;
    TextDecorationColor "text-decoration-color" false Color;
    TextDecorationLine "text-decoration-line" false Keyword;
    TextDecorationStyle "text-decoration-style" false Keyword;
    TextDecorationThickness "text-decoration-thickness" false LengthPctAuto;
    TextShadow "text-shadow" true Shadow;
    TextTransform "text-transform" true Keyword;
    Top "top" false LengthPctAuto;
    Transform "transform" false Raw;
    VerticalAlign "vertical-align" false LengthPctAuto;
    Visibility "visibility" true Keyword;
    WhiteSpace "white-space" true Keyword;
    Width "width" false LengthPctAuto;
    WordBreak "word-break" true Keyword;
    ZIndex "z-index" false ZIndex;
}

use self::PropertyId::*;

const fn p(
    id: PropertyId,
    name: &'static str,
    inherited: bool,
    grammar: ValueGrammar,
) -> PropertyMeta {
    PropertyMeta {
        id,
        name,
        inherited,
        grammar,
    }
}

/// Identifier of every supported shorthand property.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u16)]
pub enum ShorthandId {
    Margin,
    Padding,
    Inset,
    Border,
    BorderWidth,
    BorderStyle,
    BorderColor,
    BorderTop,
    BorderRight,
    BorderBottom,
    BorderLeft,
    BorderRadius,
    Background,
    Font,
    Flex,
    FlexFlow,
    Gap,
    Overflow,
    PlaceContent,
    PlaceItems,
    PlaceSelf,
    Outline,
    TextDecoration,
    ListStyle,
    GridGap,
}

/// CSS-wide keywords accepted by every property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssWideKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

/// Value grammar family used for validation and computed-value storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValueGrammar {
    Keyword,
    LengthPct,
    LengthPctAuto,
    Color,
    Number,
    Integer,
    LineHeight,
    FontSize,
    FontWeight,
    FontFamily,
    AspectRatio,
    ZIndex,
    BorderWidth,
    Shadow,
    Raw,
}

static CUSTOM_META: PropertyMeta = PropertyMeta {
    id: PropertyId::Custom,
    name: "--*",
    inherited: true,
    grammar: ValueGrammar::Raw,
};

static SHORTHANDS: &[(&str, ShorthandId)] = &[
    ("margin", ShorthandId::Margin),
    ("padding", ShorthandId::Padding),
    ("inset", ShorthandId::Inset),
    ("border", ShorthandId::Border),
    ("border-width", ShorthandId::BorderWidth),
    ("border-style", ShorthandId::BorderStyle),
    ("border-color", ShorthandId::BorderColor),
    ("border-top", ShorthandId::BorderTop),
    ("border-right", ShorthandId::BorderRight),
    ("border-bottom", ShorthandId::BorderBottom),
    ("border-left", ShorthandId::BorderLeft),
    ("border-radius", ShorthandId::BorderRadius),
    ("background", ShorthandId::Background),
    ("font", ShorthandId::Font),
    ("flex", ShorthandId::Flex),
    ("flex-flow", ShorthandId::FlexFlow),
    ("gap", ShorthandId::Gap),
    ("overflow", ShorthandId::Overflow),
    ("place-content", ShorthandId::PlaceContent),
    ("place-items", ShorthandId::PlaceItems),
    ("place-self", ShorthandId::PlaceSelf),
    ("outline", ShorthandId::Outline),
    ("text-decoration", ShorthandId::TextDecoration),
    ("list-style", ShorthandId::ListStyle),
    ("grid-gap", ShorthandId::GridGap),
];

/// Look up a longhand or custom property name.
pub fn lookup_property(name: &str) -> Option<PropertyId> {
    let trimmed = name.trim();
    if trimmed.starts_with("--") {
        return Some(Custom);
    }
    let lower = trimmed.to_ascii_lowercase();
    let idx = PROPERTY_TABLE
        .binary_search_by(|m| m.name.cmp(&lower))
        .ok()?;
    PROPERTY_TABLE.get(idx).map(|m| m.id)
}

/// Look up a shorthand property name.
pub fn lookup_shorthand(name: &str) -> Option<ShorthandId> {
    let trimmed = name.trim();
    let (_, id) = SHORTHANDS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(trimmed))?;
    Some(*id)
}

/// Metadata for a longhand property id.
pub fn property_meta(id: PropertyId) -> &'static PropertyMeta {
    if id == Custom {
        return &CUSTOM_META;
    }
    PROPERTY_TABLE.get(id as usize).unwrap_or(&CUSTOM_META)
}

/// Parse a CSS-wide keyword such as initial, inherit, unset, revert, or revert-layer.
pub fn parse_css_wide(value: &str) -> Option<CssWideKeyword> {
    let lower = value.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "initial" => CssWideKeyword::Initial,
        "inherit" => CssWideKeyword::Inherit,
        "unset" => CssWideKeyword::Unset,
        "revert" => CssWideKeyword::Revert,
        "revert-layer" => CssWideKeyword::RevertLayer,
        _ => return None,
    })
}

/// One longhand declaration produced by expanding a shorthand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpandedDecl {
    pub property: PropertyId,
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_lookup() {
        assert!(PROPERTY_TABLE.windows(2).all(|w| w[0].name < w[1].name));
        for (i, meta) in PROPERTY_TABLE.iter().enumerate() {
            assert_eq!(meta.id as usize, i);
            assert_eq!(lookup_property(meta.name), Some(meta.id));
            assert_eq!(property_meta(meta.id).name, meta.name);
        }
        assert_eq!(lookup_property("--brand"), Some(Custom));
        assert_eq!(property_meta(Custom).name, "--*");
        assert_eq!(lookup_property("Color"), Some(Color));
        assert_eq!(parse_css_wide(" Inherit "), Some(CssWideKeyword::Inherit));
        assert_eq!(
            parse_css_wide("revert-layer"),
            Some(CssWideKeyword::RevertLayer)
        );
        assert_eq!(parse_css_wide("10px"), None);
        assert_eq!(lookup_shorthand("GRID-GAP"), Some(ShorthandId::GridGap));
        assert_eq!(lookup_shorthand("margin-top"), None);
    }
}

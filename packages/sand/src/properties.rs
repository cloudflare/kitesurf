// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Data-driven property table, shorthand expansion, and CSS-wide keywords.

use std::sync::OnceLock;

pub mod ext;
pub mod logical;
pub mod shorthand;

pub use logical::resolve_logical_property;
pub use shorthand::{expand_shorthand, expand_shorthand_into, shorthand_longhands};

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
    BoxOrient "-webkit-box-orient" false Keyword;
    LineClamp "-webkit-line-clamp" false Integer;
    WebkitTextFillColor "-webkit-text-fill-color" true Pending;
    WebkitTextSecurity "-webkit-text-security" true Pending;
    AccentColor "accent-color" true Pending;
    AlignContent "align-content" false Keyword;
    AlignItems "align-items" false Keyword;
    AlignSelf "align-self" false Keyword;
    AlignmentBaseline "alignment-baseline" false Pending;
    AnchorName "anchor-name" false Pending;
    AnchorScope "anchor-scope" false Pending;
    AnimationComposition "animation-composition" false Pending;
    AnimationDelay "animation-delay" false Pending;
    AnimationDirection "animation-direction" false Pending;
    AnimationDuration "animation-duration" false Pending;
    AnimationFillMode "animation-fill-mode" false Pending;
    AnimationIterationCount "animation-iteration-count" false Pending;
    AnimationName "animation-name" false Pending;
    AnimationPlayState "animation-play-state" false Pending;
    AnimationRangeEnd "animation-range-end" false Pending;
    AnimationRangeStart "animation-range-start" false Pending;
    AnimationTimeline "animation-timeline" false Pending;
    AnimationTimingFunction "animation-timing-function" false Pending;
    Appearance "appearance" false Pending;
    AspectRatio "aspect-ratio" false AspectRatio;
    BackdropFilter "backdrop-filter" false Pending;
    BackfaceVisibility "backface-visibility" false Ext;
    BackgroundAttachment "background-attachment" false Pending;
    BackgroundBlendMode "background-blend-mode" false Pending;
    BackgroundClip "background-clip" false Pending;
    BackgroundColor "background-color" false Color;
    BackgroundImage "background-image" false Raw;
    BackgroundOrigin "background-origin" false Pending;
    BackgroundPositionX "background-position-x" false Pending;
    BackgroundPositionY "background-position-y" false Pending;
    BackgroundRepeat "background-repeat" false Pending;
    BackgroundSize "background-size" false Pending;
    BaselineShift "baseline-shift" false Pending;
    BaselineSource "baseline-source" false Pending;
    BlockSize "block-size" false LengthPctAuto;
    BlockStepAlign "block-step-align" false Pending;
    BlockStepInsert "block-step-insert" false Pending;
    BlockStepRound "block-step-round" false Pending;
    BlockStepSize "block-step-size" false Pending;
    BorderBlockEndColor "border-block-end-color" false Color;
    BorderBlockEndStyle "border-block-end-style" false Keyword;
    BorderBlockEndWidth "border-block-end-width" false BorderWidth;
    BorderBlockStartColor "border-block-start-color" false Color;
    BorderBlockStartStyle "border-block-start-style" false Keyword;
    BorderBlockStartWidth "border-block-start-width" false BorderWidth;
    BorderBottomColor "border-bottom-color" false Color;
    BorderBottomLeftRadius "border-bottom-left-radius" false LengthPct;
    BorderBottomRightRadius "border-bottom-right-radius" false LengthPct;
    BorderBottomStyle "border-bottom-style" false Keyword;
    BorderBottomWidth "border-bottom-width" false BorderWidth;
    BorderCollapse "border-collapse" true Keyword;
    BorderEndEndRadius "border-end-end-radius" false LengthPct;
    BorderEndStartRadius "border-end-start-radius" false LengthPct;
    BorderImageOutset "border-image-outset" false Pending;
    BorderImageRepeat "border-image-repeat" false Pending;
    BorderImageSlice "border-image-slice" false Pending;
    BorderImageSource "border-image-source" false Pending;
    BorderImageWidth "border-image-width" false Pending;
    BorderInlineEndColor "border-inline-end-color" false Color;
    BorderInlineEndStyle "border-inline-end-style" false Keyword;
    BorderInlineEndWidth "border-inline-end-width" false BorderWidth;
    BorderInlineStartColor "border-inline-start-color" false Color;
    BorderInlineStartStyle "border-inline-start-style" false Keyword;
    BorderInlineStartWidth "border-inline-start-width" false BorderWidth;
    BorderLeftColor "border-left-color" false Color;
    BorderLeftStyle "border-left-style" false Keyword;
    BorderLeftWidth "border-left-width" false BorderWidth;
    BorderRightColor "border-right-color" false Color;
    BorderRightStyle "border-right-style" false Keyword;
    BorderRightWidth "border-right-width" false BorderWidth;
    BorderSpacing "border-spacing" true LengthPct;
    BorderStartEndRadius "border-start-end-radius" false LengthPct;
    BorderStartStartRadius "border-start-start-radius" false LengthPct;
    BorderTopColor "border-top-color" false Color;
    BorderTopLeftRadius "border-top-left-radius" false LengthPct;
    BorderTopRightRadius "border-top-right-radius" false LengthPct;
    BorderTopStyle "border-top-style" false Keyword;
    BorderTopWidth "border-top-width" false BorderWidth;
    Bottom "bottom" false LengthPctAuto;
    BoxDecorationBreak "box-decoration-break" false Pending;
    BoxShadow "box-shadow" false Shadow;
    BoxShadowBlur "box-shadow-blur" false Pending;
    BoxShadowColor "box-shadow-color" false Pending;
    BoxShadowOffset "box-shadow-offset" false Pending;
    BoxShadowPosition "box-shadow-position" false Pending;
    BoxShadowSpread "box-shadow-spread" false Pending;
    BoxSizing "box-sizing" false Keyword;
    BreakAfter "break-after" false Pending;
    BreakBefore "break-before" false Pending;
    BreakInside "break-inside" false Pending;
    CaptionSide "caption-side" true Keyword;
    CaretColor "caret-color" true Pending;
    Clear "clear" false Keyword;
    Clip "clip" false Pending;
    ClipPath "clip-path" false Raw;
    ClipRule "clip-rule" true Pending;
    Color "color" true Color;
    ColorInterpolation "color-interpolation" true Pending;
    ColorInterpolationFilters "color-interpolation-filters" true Pending;
    ColorScheme "color-scheme" true Keyword;
    ColumnCount "column-count" false Integer;
    ColumnFill "column-fill" false Ext;
    ColumnGap "column-gap" false LengthPct;
    ColumnRuleColor "column-rule-color" false Pending;
    ColumnRuleStyle "column-rule-style" false Pending;
    ColumnRuleWidth "column-rule-width" false Pending;
    ColumnSpan "column-span" false Ext;
    ColumnWidth "column-width" false LengthPct;
    Contain "contain" false Pending;
    ContainIntrinsicBlockSize "contain-intrinsic-block-size" false Pending;
    ContainIntrinsicHeight "contain-intrinsic-height" false Pending;
    ContainIntrinsicInlineSize "contain-intrinsic-inline-size" false Pending;
    ContainIntrinsicWidth "contain-intrinsic-width" false Pending;
    ContainerName "container-name" false Raw;
    ContainerType "container-type" false Raw;
    Content "content" false Raw;
    CornerBottomLeftShape "corner-bottom-left-shape" false Pending;
    CornerBottomRightShape "corner-bottom-right-shape" false Pending;
    CornerEndEndShape "corner-end-end-shape" false Pending;
    CornerEndStartShape "corner-end-start-shape" false Pending;
    CornerStartEndShape "corner-start-end-shape" false Pending;
    CornerStartStartShape "corner-start-start-shape" false Pending;
    CornerTopLeftShape "corner-top-left-shape" false Pending;
    CornerTopRightShape "corner-top-right-shape" false Pending;
    CounterIncrement "counter-increment" false Pending;
    CounterReset "counter-reset" false Pending;
    CounterSet "counter-set" false Pending;
    Cursor "cursor" true Pending;
    Cx "cx" false Pending;
    Cy "cy" false Pending;
    D "d" false Pending;
    Direction "direction" true Keyword;
    Display "display" false Keyword;
    DominantBaseline "dominant-baseline" true Pending;
    EmptyCells "empty-cells" true Ext;
    FieldSizing "field-sizing" false Pending;
    Fill "fill" true Pending;
    FillOpacity "fill-opacity" true Pending;
    FillRule "fill-rule" true Pending;
    Filter "filter" false Raw;
    FitTolerance "fit-tolerance" false Pending;
    FlexBasis "flex-basis" false LengthPctAuto;
    FlexDirection "flex-direction" false Keyword;
    FlexGrow "flex-grow" false Number;
    FlexLineCount "flex-line-count" false Pending;
    FlexShrink "flex-shrink" false Number;
    FlexWrap "flex-wrap" false Keyword;
    Float "float" false Keyword;
    FloodColor "flood-color" false Pending;
    FloodOpacity "flood-opacity" false Pending;
    FontFamily "font-family" true FontFamily;
    FontFeatureSettings "font-feature-settings" true Pending;
    FontKerning "font-kerning" true Pending;
    FontLanguageOverride "font-language-override" true Pending;
    FontOpticalSizing "font-optical-sizing" true Pending;
    FontPalette "font-palette" true Pending;
    FontSize "font-size" true FontSize;
    FontSizeAdjust "font-size-adjust" true Pending;
    FontStyle "font-style" true Keyword;
    FontSynthesisPosition "font-synthesis-position" true Pending;
    FontSynthesisSmallCaps "font-synthesis-small-caps" true Pending;
    FontSynthesisStyle "font-synthesis-style" true Pending;
    FontSynthesisWeight "font-synthesis-weight" true Pending;
    FontVariantAlternates "font-variant-alternates" true Pending;
    FontVariantCaps "font-variant-caps" true Pending;
    FontVariantEastAsian "font-variant-east-asian" true Pending;
    FontVariantEmoji "font-variant-emoji" true Pending;
    FontVariantLigatures "font-variant-ligatures" true Pending;
    FontVariantNumeric "font-variant-numeric" true Pending;
    FontVariantPosition "font-variant-position" true Pending;
    FontVariationSettings "font-variation-settings" true Pending;
    FontWeight "font-weight" true FontWeight;
    FontWidth "font-width" true Pending;
    ForcedColorAdjust "forced-color-adjust" true Pending;
    GridAutoColumns "grid-auto-columns" false Raw;
    GridAutoFlow "grid-auto-flow" false Keyword;
    GridAutoRows "grid-auto-rows" false Raw;
    GridColumnEnd "grid-column-end" false Raw;
    GridColumnStart "grid-column-start" false Raw;
    GridRowEnd "grid-row-end" false Raw;
    GridRowStart "grid-row-start" false Raw;
    GridTemplateAreas "grid-template-areas" false Raw;
    GridTemplateColumns "grid-template-columns" false Raw;
    GridTemplateRows "grid-template-rows" false Raw;
    Height "height" false LengthPctAuto;
    HyphenateCharacter "hyphenate-character" true Pending;
    HyphenateLimitChars "hyphenate-limit-chars" true Pending;
    Hyphens "hyphens" true Ext;
    ImageOrientation "image-orientation" true Pending;
    ImageRendering "image-rendering" true Ext;
    InitialLetter "initial-letter" false Pending;
    InlineSize "inline-size" false LengthPctAuto;
    InsetBlockEnd "inset-block-end" false LengthPctAuto;
    InsetBlockStart "inset-block-start" false LengthPctAuto;
    InsetInlineEnd "inset-inline-end" false LengthPctAuto;
    InsetInlineStart "inset-inline-start" false LengthPctAuto;
    Interactivity "interactivity" true Pending;
    Isolation "isolation" false Ext;
    JustifyContent "justify-content" false Keyword;
    JustifyItems "justify-items" false Keyword;
    JustifySelf "justify-self" false Keyword;
    Left "left" false LengthPctAuto;
    LetterSpacing "letter-spacing" true LengthPct;
    LightingColor "lighting-color" false Pending;
    LineBreak "line-break" true Keyword;
    LineHeight "line-height" true LineHeight;
    ListStyleImage "list-style-image" true Raw;
    ListStylePosition "list-style-position" true Keyword;
    ListStyleType "list-style-type" true Keyword;
    MarginBlockEnd "margin-block-end" false LengthPctAuto;
    MarginBlockStart "margin-block-start" false LengthPctAuto;
    MarginBottom "margin-bottom" false LengthPctAuto;
    MarginInlineEnd "margin-inline-end" false LengthPctAuto;
    MarginInlineStart "margin-inline-start" false LengthPctAuto;
    MarginLeft "margin-left" false LengthPctAuto;
    MarginRight "margin-right" false LengthPctAuto;
    MarginTop "margin-top" false LengthPctAuto;
    MarkerEnd "marker-end" true Pending;
    MarkerMid "marker-mid" true Pending;
    MarkerStart "marker-start" true Pending;
    MaskClip "mask-clip" false Pending;
    MaskComposite "mask-composite" false Pending;
    MaskImage "mask-image" false Pending;
    MaskMode "mask-mode" false Pending;
    MaskOrigin "mask-origin" false Pending;
    MaskPositionX "mask-position-x" false Pending;
    MaskPositionY "mask-position-y" false Pending;
    MaskRepeat "mask-repeat" false Pending;
    MaskSize "mask-size" false Pending;
    MaskType "mask-type" false Pending;
    MathDepth "math-depth" true Pending;
    MathStyle "math-style" true Pending;
    MaxBlockSize "max-block-size" false LengthPctAuto;
    MaxHeight "max-height" false LengthPctAuto;
    MaxInlineSize "max-inline-size" false LengthPctAuto;
    MaxWidth "max-width" false LengthPctAuto;
    MinBlockSize "min-block-size" false LengthPctAuto;
    MinHeight "min-height" false LengthPctAuto;
    MinInlineSize "min-inline-size" false LengthPctAuto;
    MinWidth "min-width" false LengthPctAuto;
    MixBlendMode "mix-blend-mode" false Keyword;
    ObjectFit "object-fit" false Pending;
    ObjectPosition "object-position" false Pending;
    OffsetPath "offset-path" false Pending;
    Opacity "opacity" false Number;
    Order "order" false Integer;
    Orphans "orphans" true Integer;
    OutlineColor "outline-color" false Color;
    OutlineOffset "outline-offset" false LengthPct;
    OutlineStyle "outline-style" false Keyword;
    OutlineWidth "outline-width" false BorderWidth;
    OverflowBlock "overflow-block" false Keyword;
    OverflowClipMargin "overflow-clip-margin" false Pending;
    OverflowInline "overflow-inline" false Keyword;
    OverflowWrap "overflow-wrap" true Keyword;
    OverflowX "overflow-x" false Keyword;
    OverflowY "overflow-y" false Keyword;
    OverscrollBehaviorBlock "overscroll-behavior-block" false Pending;
    OverscrollBehaviorInline "overscroll-behavior-inline" false Pending;
    OverscrollBehaviorX "overscroll-behavior-x" false Pending;
    OverscrollBehaviorY "overscroll-behavior-y" false Pending;
    PaddingBlockEnd "padding-block-end" false LengthPct;
    PaddingBlockStart "padding-block-start" false LengthPct;
    PaddingBottom "padding-bottom" false LengthPct;
    PaddingInlineEnd "padding-inline-end" false LengthPct;
    PaddingInlineStart "padding-inline-start" false LengthPct;
    PaddingLeft "padding-left" false LengthPct;
    PaddingRight "padding-right" false LengthPct;
    PaddingTop "padding-top" false LengthPct;
    Page "page" false Pending;
    PageOrientation "page-orientation" false Pending;
    PaintOrder "paint-order" true Pending;
    Perspective "perspective" false Pending;
    PerspectiveOrigin "perspective-origin" false Pending;
    PointerEvents "pointer-events" true Pending;
    Position "position" false Keyword;
    PositionAnchor "position-anchor" false Pending;
    PositionArea "position-area" false Pending;
    PositionTryFallbacks "position-try-fallbacks" false Pending;
    PositionTryOrder "position-try-order" false Pending;
    PositionVisibility "position-visibility" false Pending;
    Quotes "quotes" true Pending;
    R "r" false Pending;
    ReadingFlow "reading-flow" false Pending;
    ReadingOrder "reading-order" false Pending;
    Resize "resize" false Ext;
    Right "right" false LengthPctAuto;
    Rotate "rotate" false Pending;
    RowGap "row-gap" false LengthPct;
    RubyAlign "ruby-align" true Pending;
    RubyPosition "ruby-position" true Pending;
    Rx "rx" false Pending;
    Ry "ry" false Pending;
    Scale "scale" false Pending;
    ScrollBehavior "scroll-behavior" false Ext;
    ScrollbarColor "scrollbar-color" true Pending;
    ScrollbarGutter "scrollbar-gutter" false Pending;
    ScrollbarWidth "scrollbar-width" false Pending;
    ShapeImageThreshold "shape-image-threshold" false Pending;
    ShapeMargin "shape-margin" false Pending;
    ShapeOutside "shape-outside" false Pending;
    ShapeRendering "shape-rendering" true Pending;
    Size "size" false Pending;
    StopColor "stop-color" false Pending;
    StopOpacity "stop-opacity" false Pending;
    Stroke "stroke" true Pending;
    StrokeDasharray "stroke-dasharray" true Pending;
    StrokeDashoffset "stroke-dashoffset" true Pending;
    StrokeLinecap "stroke-linecap" true Pending;
    StrokeLinejoin "stroke-linejoin" true Pending;
    StrokeMiterlimit "stroke-miterlimit" true Pending;
    StrokeOpacity "stroke-opacity" true Pending;
    StrokeWidth "stroke-width" true Pending;
    TabSize "tab-size" true Number;
    TableLayout "table-layout" false Keyword;
    TextAlign "text-align" true Keyword;
    TextAlignAll "text-align-all" true Pending;
    TextAlignLast "text-align-last" true Ext;
    TextAnchor "text-anchor" true Pending;
    TextAutospace "text-autospace" true Pending;
    TextBoxEdge "text-box-edge" true Pending;
    TextBoxTrim "text-box-trim" false Pending;
    TextCombineUpright "text-combine-upright" true Pending;
    TextDecorationColor "text-decoration-color" false Color;
    TextDecorationInset "text-decoration-inset" false Pending;
    TextDecorationLine "text-decoration-line" false Keyword;
    TextDecorationSkipInk "text-decoration-skip-ink" true Pending;
    TextDecorationStyle "text-decoration-style" false Keyword;
    TextDecorationThickness "text-decoration-thickness" false LengthPctAuto;
    TextEmphasisColor "text-emphasis-color" true Pending;
    TextEmphasisPosition "text-emphasis-position" true Pending;
    TextEmphasisStyle "text-emphasis-style" true Pending;
    TextGroupAlign "text-group-align" true Pending;
    TextIndent "text-indent" true LengthPct;
    TextJustify "text-justify" true Pending;
    TextOrientation "text-orientation" true Keyword;
    TextOverflow "text-overflow" false Pending;
    TextRendering "text-rendering" true Pending;
    TextShadow "text-shadow" true Shadow;
    TextTransform "text-transform" true Keyword;
    TextUnderlineOffset "text-underline-offset" true Pending;
    TextUnderlinePosition "text-underline-position" true Pending;
    TextWrapMode "text-wrap-mode" true Keyword;
    TextWrapStyle "text-wrap-style" true Keyword;
    Top "top" false LengthPctAuto;
    TouchAction "touch-action" false Pending;
    Transform "transform" false Raw;
    TransformBox "transform-box" false Ext;
    TransformOrigin "transform-origin" false Pending;
    TransformStyle "transform-style" false Ext;
    TransitionBehavior "transition-behavior" false Pending;
    TransitionDelay "transition-delay" false Pending;
    TransitionDuration "transition-duration" false Pending;
    TransitionProperty "transition-property" false Pending;
    TransitionTimingFunction "transition-timing-function" false Pending;
    Translate "translate" false Pending;
    UnicodeBidi "unicode-bidi" false Pending;
    UserSelect "user-select" false Ext;
    VectorEffect "vector-effect" false Pending;
    VerticalAlign "vertical-align" false LengthPctAuto;
    ViewTransitionClass "view-transition-class" false Pending;
    ViewTransitionName "view-transition-name" false Pending;
    Visibility "visibility" true Keyword;
    WhiteSpaceCollapse "white-space-collapse" true Keyword;
    Widows "widows" true Integer;
    Width "width" false LengthPctAuto;
    WillChange "will-change" false Pending;
    WordBreak "word-break" true Keyword;
    WordSpacing "word-spacing" true LengthPct;
    WritingMode "writing-mode" true Keyword;
    X "x" false Pending;
    Y "y" false Pending;
    ZIndex "z-index" false ZIndex;
    Zoom "zoom" false Pending;
}

use self::PropertyId::*;
use self::ShorthandId::*;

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
    TextWrap,
    WhiteSpace,
    ListStyle,
    GridGap,
    MarginBlock,
    MarginInline,
    PaddingBlock,
    PaddingInline,
    InsetBlock,
    InsetInline,
    BorderBlock,
    BorderInline,
    BorderBlockWidth,
    BorderInlineWidth,
    BorderBlockStyle,
    BorderInlineStyle,
    BorderBlockColor,
    BorderInlineColor,
    BorderBlockStart,
    BorderBlockEnd,
    BorderInlineStart,
    BorderInlineEnd,
    GridColumn,
    GridRow,
    GridArea,
    GridTemplate,
    Grid,
    Container,
    All,
}

/// CSS-wide keywords accepted by every property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssWideKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
    RevertRule,
}

/// Values for the u8 stored in RareLayout::container_type.
pub const CONTAINER_TYPE_NORMAL: u8 = 0;
pub const CONTAINER_TYPE_INLINE_SIZE: u8 = 1;
pub const CONTAINER_TYPE_SIZE: u8 = 2;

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
    /// A row of the `ext` value engine.
    Ext,
    /// Known to Stylo but not supported yet: acts like an unknown property.
    Pending,
}

/// Number of longhand ids, with `Custom` as the last one.
pub(crate) const PROPERTY_ID_COUNT: usize = PropertyId::Custom as usize + 1;

static CUSTOM_META: PropertyMeta = PropertyMeta {
    id: PropertyId::Custom,
    name: "--*",
    inherited: true,
    grammar: ValueGrammar::Raw,
};

#[cfg(test)]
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
    ("text-wrap", ShorthandId::TextWrap),
    ("white-space", ShorthandId::WhiteSpace),
    ("list-style", ShorthandId::ListStyle),
    ("grid-gap", ShorthandId::GridGap),
    ("margin-block", ShorthandId::MarginBlock),
    ("margin-inline", ShorthandId::MarginInline),
    ("padding-block", ShorthandId::PaddingBlock),
    ("padding-inline", ShorthandId::PaddingInline),
    ("inset-block", ShorthandId::InsetBlock),
    ("inset-inline", ShorthandId::InsetInline),
    ("border-block", ShorthandId::BorderBlock),
    ("border-inline", ShorthandId::BorderInline),
    ("border-block-width", ShorthandId::BorderBlockWidth),
    ("border-inline-width", ShorthandId::BorderInlineWidth),
    ("border-block-style", ShorthandId::BorderBlockStyle),
    ("border-inline-style", ShorthandId::BorderInlineStyle),
    ("border-block-color", ShorthandId::BorderBlockColor),
    ("border-inline-color", ShorthandId::BorderInlineColor),
    ("border-block-start", ShorthandId::BorderBlockStart),
    ("border-block-end", ShorthandId::BorderBlockEnd),
    ("border-inline-start", ShorthandId::BorderInlineStart),
    ("border-inline-end", ShorthandId::BorderInlineEnd),
    ("grid-column", ShorthandId::GridColumn),
    ("grid-row", ShorthandId::GridRow),
    ("grid-area", ShorthandId::GridArea),
    ("grid-template", ShorthandId::GridTemplate),
    ("grid", ShorthandId::Grid),
    ("container", ShorthandId::Container),
    ("all", ShorthandId::All),
];

/// Physical longhands reset by the `all` shorthand, computed once from the table.
static ALL_RESET_PROPS: OnceLock<Vec<PropertyId>> = OnceLock::new();

fn is_excluded_from_all(name: &str) -> bool {
    name.contains("block")
        || name.contains("inline")
        || name == "direction"
        || name == "unicode-bidi"
}

/// Longhand properties reset by `all`, excluding logical properties and `direction`.
pub(crate) fn all_reset_props() -> &'static [PropertyId] {
    ALL_RESET_PROPS.get_or_init(|| {
        PROPERTY_TABLE
            .iter()
            .filter(|meta| meta.grammar != ValueGrammar::Pending)
            .filter(|meta| !is_excluded_from_all(meta.name))
            .map(|meta| meta.id)
            .collect()
    })
}

const MAX_STACK_PROPERTY_LEN: usize = 64;

/// Lowercase ASCII into `buf`, returning `None` when `input` exceeds its capacity.
fn lower_ascii<'a>(input: &str, buf: &'a mut [u8; MAX_STACK_PROPERTY_LEN]) -> Option<&'a str> {
    let bytes = input.as_bytes();
    if bytes.len() > buf.len() {
        return None;
    }
    for (slot, byte) in buf.iter_mut().zip(bytes) {
        *slot = byte.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

static PROPERTY_BUCKETS: OnceLock<[(usize, usize); 26]> = OnceLock::new();

fn property_buckets() -> &'static [(usize, usize); 26] {
    PROPERTY_BUCKETS.get_or_init(|| {
        let mut buckets = [(0usize, 0usize); 26];
        for (letter, bucket) in buckets.iter_mut().enumerate() {
            let target = b'a' + letter as u8;
            let start = PROPERTY_TABLE.partition_point(|m| m.name.as_bytes()[0] < target);
            let end = PROPERTY_TABLE.partition_point(|m| m.name.as_bytes()[0] <= target);
            *bucket = (start, end);
        }
        buckets
    })
}

static WEBKIT_ALIAS_BASES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "appearance",
    "backface-visibility",
    "background-clip",
    "background-origin",
    "background-size",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-image",
    "border-radius",
    "border-top-left-radius",
    "border-top-right-radius",
    "box-shadow",
    "box-sizing",
    "clip-path",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "font-feature-settings",
    "justify-content",
    "mask",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-origin",
    "mask-position",
    "mask-position-x",
    "mask-position-y",
    "mask-repeat",
    "mask-size",
    "order",
    "perspective-origin",
    "transform-origin",
    "transform-style",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "user-select",
];

static MOZ_ALIAS_BASES: &[&str] = &[
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "backface-visibility",
    "border-image",
    "box-sizing",
    "font-feature-settings",
    "font-language-override",
    "hyphens",
    "perspective",
    "perspective-origin",
    "transform",
    "transform-origin",
    "transform-style",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "user-select",
];

fn is_known(id: PropertyId) -> bool {
    property_meta(id).grammar != ValueGrammar::Pending
}

fn prefixed_alias_base<'a>(lower: &'a str, prefix: &str, bases: &[&str]) -> Option<&'a str> {
    let base = lower.strip_prefix(prefix)?;
    bases.binary_search(&base).ok().map(|_| base)
}

fn alias_property_id(lower: &str) -> Option<PropertyId> {
    if let Some(base) = prefixed_alias_base(lower, "-webkit-", WEBKIT_ALIAS_BASES)
        .or_else(|| prefixed_alias_base(lower, "-moz-", MOZ_ALIAS_BASES))
    {
        return property_id_for_lower(base).filter(|id| is_known(*id));
    }
    let id = match lower {
        "-webkit-box-orient" | "-moz-box-orient" => BoxOrient,
        "-webkit-line-clamp" => LineClamp,
        "-webkit-perspective" => Perspective,
        "-webkit-text-fill-color" => WebkitTextFillColor,
        "-webkit-text-security" => WebkitTextSecurity,
        "-webkit-transform" => Transform,
        _ => return None,
    };
    Some(id).filter(|id| is_known(*id))
}

fn property_id_for_lower(lower: &str) -> Option<PropertyId> {
    if lower.starts_with('-') {
        return alias_property_id(lower);
    }
    match lower {
        "word-wrap" => return Some(OverflowWrap),
        "line-clamp" => return Some(LineClamp),
        "font-stretch" => return Some(FontWidth).filter(|id| is_known(*id)),
        "grid-column-gap" => return Some(ColumnGap),
        "grid-row-gap" => return Some(RowGap),
        _ => {}
    }
    let known = is_known;
    let first = *lower.as_bytes().first()?;
    if !first.is_ascii_lowercase() {
        return None;
    }
    let (start, end) = property_buckets()[(first - b'a') as usize];
    let bucket = PROPERTY_TABLE.get(start..end)?;
    let idx = bucket.binary_search_by(|m| cmp_name(m.name, lower)).ok()?;
    bucket.get(idx).map(|m| m.id).filter(|id| known(*id))
}

// Bytewise name order without a memcmp call: property names are short.
fn cmp_name(left: &str, right: &str) -> std::cmp::Ordering {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    let mut index = 0usize;
    while let (Some(&a), Some(&b)) = (left.get(index), right.get(index)) {
        if a != b {
            return a.cmp(&b);
        }
        index += 1;
    }
    left.len().cmp(&right.len())
}

/// Look up a longhand or custom property name.
pub fn lookup_property(name: &str) -> Option<PropertyId> {
    let trimmed = name.trim_ascii();
    let bytes = trimmed.as_bytes();
    if bytes.starts_with(b"--") {
        return Some(Custom);
    }
    if !(3..=40).contains(&bytes.len()) {
        return None;
    }
    if !bytes.iter().any(|b| b.is_ascii_uppercase()) {
        return property_id_for_lower(trimmed);
    }
    let mut buf = [0u8; MAX_STACK_PROPERTY_LEN];
    lower_ascii(trimmed, &mut buf).and_then(property_id_for_lower)
}

fn alias_shorthand(lower: &str) -> Option<ShorthandId> {
    let base = prefixed_alias_base(lower, "-webkit-", WEBKIT_ALIAS_BASES)
        .or_else(|| prefixed_alias_base(lower, "-moz-", MOZ_ALIAS_BASES))?;
    lookup_shorthand(base)
}

/// Look up a shorthand property name.
pub fn lookup_shorthand(name: &str) -> Option<ShorthandId> {
    let trimmed = name.trim_ascii();
    let bytes = trimmed.as_bytes();
    if !(3..=30).contains(&bytes.len()) {
        return None;
    }
    if bytes[0] == b'-' {
        let mut buf = [0u8; MAX_STACK_PROPERTY_LEN];
        let lower = lower_ascii(trimmed, &mut buf)?;
        return alias_shorthand(lower);
    }
    let candidates: &[(&str, ShorthandId)] = match (bytes.len(), bytes[0].to_ascii_lowercase()) {
        (3, b'a') => &[("all", All)],
        (3, b'g') => &[("gap", Gap)],
        (9, b'c') => &[("container", Container)],
        (4, b'f') => &[("font", Font), ("flex", Flex)],
        (4, b'g') => &[("grid", Grid)],
        (5, b'i') => &[("inset", Inset)],
        (6, b'b') => &[("border", Border)],
        (6, b'm') => &[("margin", Margin)],
        (7, b'o') => &[("outline", Outline)],
        (7, b'p') => &[("padding", Padding)],
        (8, b'g') => &[("grid-gap", GridGap), ("grid-row", GridRow)],
        (8, b'o') => &[("overflow", Overflow)],
        (9, b'f') => &[("flex-flow", FlexFlow)],
        (9, b'g') => &[("grid-area", GridArea)],
        (9, b't') => &[("text-wrap", TextWrap)],
        (10, b'b') => &[("border-top", BorderTop), ("background", Background)],
        (10, b'l') => &[("list-style", ListStyle)],
        (10, b'p') => &[("place-self", PlaceSelf)],
        (11, b'b') => &[("border-left", BorderLeft)],
        (11, b'g') => &[("grid-column", GridColumn)],
        (11, b'i') => &[("inset-block", InsetBlock)],
        (11, b'p') => &[("place-items", PlaceItems)],
        (11, b'w') => &[("white-space", WhiteSpace)],
        (12, b'b') => &[
            ("border-width", BorderWidth),
            ("border-style", BorderStyle),
            ("border-color", BorderColor),
            ("border-right", BorderRight),
            ("border-block", BorderBlock),
        ],
        (12, b'i') => &[("inset-inline", InsetInline)],
        (12, b'm') => &[("margin-block", MarginBlock)],
        (13, b'b') => &[
            ("border-bottom", BorderBottom),
            ("border-radius", BorderRadius),
            ("border-inline", BorderInline),
        ],
        (13, b'g') => &[("grid-template", GridTemplate)],
        (13, b'm') => &[("margin-inline", MarginInline)],
        (13, b'p') => &[
            ("place-content", PlaceContent),
            ("padding-block", PaddingBlock),
        ],
        (14, b'p') => &[("padding-inline", PaddingInline)],
        (15, b't') => &[("text-decoration", TextDecoration)],
        (16, b'b') => &[("border-block-end", BorderBlockEnd)],
        (17, b'b') => &[("border-inline-end", BorderInlineEnd)],
        (18, b'b') => &[
            ("border-block-width", BorderBlockWidth),
            ("border-block-style", BorderBlockStyle),
            ("border-block-color", BorderBlockColor),
            ("border-block-start", BorderBlockStart),
        ],
        (19, b'b') => &[
            ("border-inline-width", BorderInlineWidth),
            ("border-inline-style", BorderInlineStyle),
            ("border-inline-color", BorderInlineColor),
            ("border-inline-start", BorderInlineStart),
        ],
        _ => return None,
    };
    candidates
        .iter()
        .find(|(key, _)| trimmed.eq_ignore_ascii_case(key))
        .map(|(_, id)| *id)
}

/// All longhand metadata rows, in property id order.
#[cfg(test)]
pub(crate) fn property_table() -> &'static [PropertyMeta] {
    PROPERTY_TABLE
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
    const KEYWORDS: [(&str, CssWideKeyword); 6] = [
        ("initial", CssWideKeyword::Initial),
        ("inherit", CssWideKeyword::Inherit),
        ("unset", CssWideKeyword::Unset),
        ("revert", CssWideKeyword::Revert),
        ("revert-layer", CssWideKeyword::RevertLayer),
        ("revert-rule", CssWideKeyword::RevertRule),
    ];
    let trimmed = value.trim_ascii();
    KEYWORDS
        .iter()
        .find(|(keyword, _)| trimmed.eq_ignore_ascii_case(keyword))
        .map(|(_, keyword)| *keyword)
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
            let supported = meta.grammar != ValueGrammar::Pending;
            assert_eq!(lookup_property(meta.name), supported.then_some(meta.id));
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

    #[test]
    fn lookup_orders_prefix_and_long_names() {
        assert_eq!(lookup_property("color-scheme"), Some(ColorScheme));
        assert_eq!(lookup_property("colour"), None);
        assert_eq!(lookup_property("background-colour"), None);
        assert_eq!(lookup_property("border-top-widths"), None);
        assert_eq!(lookup_property("word-wrap"), Some(OverflowWrap));
    }

    #[test]
    fn grid_effects_and_content_properties() {
        for (name, id) in [
            ("background-image", BackgroundImage),
            ("box-shadow", BoxShadow),
            ("clip-path", ClipPath),
            ("content", Content),
            ("filter", Filter),
            ("grid-auto-columns", GridAutoColumns),
            ("grid-column-end", GridColumnEnd),
            ("grid-column-start", GridColumnStart),
            ("grid-row-end", GridRowEnd),
            ("grid-row-start", GridRowStart),
            ("grid-template-areas", GridTemplateAreas),
        ] {
            assert_eq!(lookup_property(name), Some(id));
        }
        let column = Some(ShorthandId::GridColumn);
        assert_eq!(lookup_shorthand("grid-column"), column);
        assert_eq!(lookup_shorthand("grid-row"), Some(ShorthandId::GridRow));
        assert_eq!(lookup_shorthand("grid-area"), Some(ShorthandId::GridArea));
    }

    #[test]
    fn case_insensitive_lookup_matches_lowercase() {
        for meta in PROPERTY_TABLE {
            let upper = meta.name.to_ascii_uppercase();
            let supported = meta.grammar != ValueGrammar::Pending;
            assert_eq!(lookup_property(meta.name), supported.then_some(meta.id));
            assert_eq!(lookup_property(&upper), supported.then_some(meta.id));
        }
        for (name, id) in SHORTHANDS {
            let upper = name.to_ascii_uppercase();
            assert_eq!(lookup_shorthand(name), Some(*id));
            assert_eq!(lookup_shorthand(&upper), Some(*id));
        }
        assert_eq!(lookup_property("--BRAND"), Some(Custom));
        assert_eq!(lookup_property("--"), Some(Custom));
    }

    #[test]
    fn prefixed_aliases_resolve_and_unknown_prefix_fails() {
        assert_eq!(
            lookup_property("-webkit-transform-style"),
            Some(TransformStyle)
        );
        assert_eq!(
            lookup_property("-moz-transform-style"),
            Some(TransformStyle)
        );
        assert_eq!(lookup_property("-webkit-box-shadow"), Some(BoxShadow));
        assert_eq!(lookup_property("-webkit-user-select"), Some(UserSelect));
        assert_eq!(lookup_property("-webkit-background-clip"), None);
        assert_eq!(lookup_property("-webkit-mask-image"), None);
        assert_eq!(lookup_property("-webkit-transform"), Some(Transform));
        assert_eq!(lookup_property("-ms-transform"), None);
        assert_eq!(lookup_property("-o-transform"), None);
        assert_eq!(lookup_property("-webkit-unknown"), None);
        assert_eq!(lookup_shorthand("-webkit-flex"), Some(ShorthandId::Flex));
        assert_eq!(
            lookup_shorthand("-webkit-border-radius"),
            Some(ShorthandId::BorderRadius)
        );
        assert_eq!(lookup_shorthand("-ms-flex"), None);
    }

    #[test]
    fn legacy_aliases_and_logical_edge_shorthands() {
        assert_eq!(lookup_property("word-wrap"), Some(OverflowWrap));
        assert_eq!(lookup_property("WORD-WRAP"), Some(OverflowWrap));
        assert_eq!(lookup_property("grid-column-gap"), Some(ColumnGap));
        assert_eq!(lookup_property("grid-row-gap"), Some(RowGap));
        assert_eq!(lookup_shorthand("grid-gap"), Some(ShorthandId::GridGap));
        assert_eq!(
            lookup_shorthand("white-space"),
            Some(ShorthandId::WhiteSpace)
        );
        assert_eq!(lookup_shorthand("text-wrap"), Some(ShorthandId::TextWrap));
        assert_eq!(lookup_property("line-clamp"), Some(LineClamp));
        assert_eq!(lookup_property("-webkit-line-clamp"), Some(LineClamp));
        assert_eq!(lookup_property("-moz-box-orient"), Some(BoxOrient));
        let edges = [
            ("border-block-start", ShorthandId::BorderBlockStart),
            ("border-block-end", ShorthandId::BorderBlockEnd),
            ("border-inline-start", ShorthandId::BorderInlineStart),
            ("border-inline-end", ShorthandId::BorderInlineEnd),
        ];
        for (name, id) in edges {
            assert_eq!(lookup_shorthand(name), Some(id));
        }
    }
}

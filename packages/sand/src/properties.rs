// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Data-driven property table, shorthand expansion, and CSS-wide keywords.

pub mod ext;
pub mod logical;
pub mod shorthand;

pub use logical::resolve_logical_property;
pub use shorthand::{expand_shorthand, expand_shorthand_into, shorthand_longhands};

/// Static metadata for one longhand property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PropertyMeta {
    pub id: PropertyId,
    name_off: u16,
    name_len: u8,
    pub inherited: bool,
    pub grammar: ValueGrammar,
}

impl PropertyMeta {
    #[inline]
    pub fn name(&self) -> &'static str {
        let names: &'static str = PROP_NAMES;
        let start = self.name_off as usize;
        names
            .get(start..start + self.name_len as usize)
            .unwrap_or("")
    }
}

macro_rules! properties {
    ($($id:ident $name:literal $inherited:literal $grammar:ident;)*) => {
        /// Identifier of every supported longhand property, in table order.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[repr(u16)]
        pub enum PropertyId { $($id,)* Custom }

        /// All property names concatenated, addressed by offsets in the table.
        const PROP_NAMES: &str = concat!("--*", $($name,)*);

        const PROP_CUSTOM_NAME_LEN: u8 = "--*".len() as u8;

        const PROPERTY_COUNT: usize = PropertyId::Custom as usize;

        const PROP_NAME_LENS: [u8; PROPERTY_COUNT] = [$($name.len() as u8,)*];

        const PROP_IDS: [PropertyId; PROPERTY_COUNT] = [$(PropertyId::$id,)*];

        const PROP_INHERITED: [bool; PROPERTY_COUNT] = [$($inherited,)*];

        const PROP_GRAMMARS: [ValueGrammar; PROPERTY_COUNT] =
            [$(ValueGrammar::$grammar,)*];

        const fn build_property_table() -> [PropertyMeta; PROPERTY_COUNT] {
            let mut table = [PropertyMeta {
                id: PropertyId::Custom,
                name_off: 0,
                name_len: 0,
                inherited: false,
                grammar: ValueGrammar::Pending,
            }; PROPERTY_COUNT];
            let mut i = 0usize;
            let mut off = PROP_CUSTOM_NAME_LEN as usize;
            while i < PROPERTY_COUNT {
                let len = PROP_NAME_LENS[i];
                table[i] = PropertyMeta {
                    id: PROP_IDS[i],
                    name_off: off as u16,
                    name_len: len,
                    inherited: PROP_INHERITED[i],
                    grammar: PROP_GRAMMARS[i],
                };
                off += len as usize;
                i += 1;
            }
            table
        }

        static PROPERTY_TABLE: [PropertyMeta; PROPERTY_COUNT] = build_property_table();
    };
}

properties! {
    BoxOrient "-webkit-box-orient" false Keyword;
    LineClamp "-webkit-line-clamp" false Integer;
    WebkitTextFillColor "-webkit-text-fill-color" true Ext;
    WebkitTextSecurity "-webkit-text-security" true Ext;
    AccentColor "accent-color" true Ext;
    AlignContent "align-content" false Keyword;
    AlignItems "align-items" false Keyword;
    AlignSelf "align-self" false Keyword;
    AlignmentBaseline "alignment-baseline" false Pending;
    AnchorName "anchor-name" false Ext;
    AnchorScope "anchor-scope" false Ext;
    AnimationComposition "animation-composition" false Ext;
    AnimationDelay "animation-delay" false Ext;
    AnimationDirection "animation-direction" false Ext;
    AnimationDuration "animation-duration" false Ext;
    AnimationFillMode "animation-fill-mode" false Ext;
    AnimationIterationCount "animation-iteration-count" false Ext;
    AnimationName "animation-name" false Ext;
    AnimationPlayState "animation-play-state" false Ext;
    AnimationRangeEnd "animation-range-end" false Ext;
    AnimationRangeStart "animation-range-start" false Ext;
    AnimationTimeline "animation-timeline" false Pending;
    AnimationTimingFunction "animation-timing-function" false Ext;
    Appearance "appearance" false Ext;
    AspectRatio "aspect-ratio" false AspectRatio;
    BackdropFilter "backdrop-filter" false Ext;
    BackfaceVisibility "backface-visibility" false Ext;
    BackgroundAttachment "background-attachment" false Ext;
    BackgroundBlendMode "background-blend-mode" false Ext;
    BackgroundClip "background-clip" false Ext;
    BackgroundColor "background-color" false Color;
    BackgroundImage "background-image" false Raw;
    BackgroundOrigin "background-origin" false Ext;
    BackgroundPositionX "background-position-x" false Ext;
    BackgroundPositionY "background-position-y" false Ext;
    BackgroundRepeat "background-repeat" false Ext;
    BackgroundSize "background-size" false Ext;
    BaselineShift "baseline-shift" false Ext;
    BaselineSource "baseline-source" false Ext;
    BlockSize "block-size" false LengthPctAuto;
    BlockStepAlign "block-step-align" false Ext;
    BlockStepInsert "block-step-insert" false Ext;
    BlockStepRound "block-step-round" false Ext;
    BlockStepSize "block-step-size" false Ext;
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
    BorderImageOutset "border-image-outset" false Ext;
    BorderImageRepeat "border-image-repeat" false Ext;
    BorderImageSlice "border-image-slice" false Ext;
    BorderImageSource "border-image-source" false Ext;
    BorderImageWidth "border-image-width" false Ext;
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
    BoxDecorationBreak "box-decoration-break" false Ext;
    BoxShadow "box-shadow" false Shadow;
    BoxShadowBlur "box-shadow-blur" false Ext;
    BoxShadowColor "box-shadow-color" false Ext;
    BoxShadowOffset "box-shadow-offset" false Ext;
    BoxShadowPosition "box-shadow-position" false Ext;
    BoxShadowSpread "box-shadow-spread" false Ext;
    BoxSizing "box-sizing" false Keyword;
    BreakAfter "break-after" false Ext;
    BreakBefore "break-before" false Ext;
    BreakInside "break-inside" false Ext;
    CaptionSide "caption-side" true Keyword;
    CaretColor "caret-color" true Ext;
    Clear "clear" false Keyword;
    Clip "clip" false Ext;
    ClipPath "clip-path" false Raw;
    ClipRule "clip-rule" true Ext;
    Color "color" true Color;
    ColorInterpolation "color-interpolation" true Ext;
    ColorInterpolationFilters "color-interpolation-filters" true Ext;
    ColorScheme "color-scheme" true Keyword;
    ColumnCount "column-count" false Integer;
    ColumnFill "column-fill" false Ext;
    ColumnGap "column-gap" false LengthPct;
    ColumnHeight "column-height" false Ext;
    ColumnRuleColor "column-rule-color" false Ext;
    ColumnRuleStyle "column-rule-style" false Ext;
    ColumnRuleWidth "column-rule-width" false Ext;
    ColumnSpan "column-span" false Ext;
    ColumnWidth "column-width" false LengthPct;
    ColumnWrap "column-wrap" false Ext;
    Contain "contain" false Ext;
    ContainIntrinsicBlockSize "contain-intrinsic-block-size" false Pending;
    ContainIntrinsicHeight "contain-intrinsic-height" false Ext;
    ContainIntrinsicInlineSize "contain-intrinsic-inline-size" false Pending;
    ContainIntrinsicWidth "contain-intrinsic-width" false Ext;
    ContainerName "container-name" false Raw;
    ContainerType "container-type" false Raw;
    Content "content" false Raw;
    ContentVisibility "content-visibility" false Ext;
    CornerBottomLeftShape "corner-bottom-left-shape" false Ext;
    CornerBottomRightShape "corner-bottom-right-shape" false Ext;
    CornerEndEndShape "corner-end-end-shape" false Ext;
    CornerEndStartShape "corner-end-start-shape" false Ext;
    CornerStartEndShape "corner-start-end-shape" false Ext;
    CornerStartStartShape "corner-start-start-shape" false Ext;
    CornerTopLeftShape "corner-top-left-shape" false Ext;
    CornerTopRightShape "corner-top-right-shape" false Ext;
    CounterIncrement "counter-increment" false Ext;
    CounterReset "counter-reset" false Ext;
    CounterSet "counter-set" false Ext;
    Cursor "cursor" true Ext;
    Cx "cx" false Ext;
    Cy "cy" false Ext;
    D "d" false Ext;
    Direction "direction" true Keyword;
    Display "display" false Keyword;
    DominantBaseline "dominant-baseline" true Ext;
    EmptyCells "empty-cells" true Ext;
    FieldSizing "field-sizing" false Ext;
    Fill "fill" true Ext;
    FillOpacity "fill-opacity" true Ext;
    FillRule "fill-rule" true Ext;
    Filter "filter" false Raw;
    FitTolerance "fit-tolerance" false Pending;
    FlexBasis "flex-basis" false LengthPctAuto;
    FlexDirection "flex-direction" false Keyword;
    FlexGrow "flex-grow" false Number;
    FlexLineCount "flex-line-count" false Ext;
    FlexShrink "flex-shrink" false Number;
    FlexWrap "flex-wrap" false Keyword;
    Float "float" false Keyword;
    FloodColor "flood-color" false Ext;
    FloodOpacity "flood-opacity" false Ext;
    FontFamily "font-family" true FontFamily;
    FontFeatureSettings "font-feature-settings" true Ext;
    FontKerning "font-kerning" true Ext;
    FontLanguageOverride "font-language-override" true Ext;
    FontOpticalSizing "font-optical-sizing" true Ext;
    FontPalette "font-palette" true Ext;
    FontSize "font-size" true FontSize;
    FontSizeAdjust "font-size-adjust" true Ext;
    FontStyle "font-style" true Keyword;
    FontSynthesisPosition "font-synthesis-position" true Ext;
    FontSynthesisSmallCaps "font-synthesis-small-caps" true Ext;
    FontSynthesisStyle "font-synthesis-style" true Ext;
    FontSynthesisWeight "font-synthesis-weight" true Ext;
    FontVariantAlternates "font-variant-alternates" true Ext;
    FontVariantCaps "font-variant-caps" true Ext;
    FontVariantEastAsian "font-variant-east-asian" true Ext;
    FontVariantEmoji "font-variant-emoji" true Ext;
    FontVariantLigatures "font-variant-ligatures" true Ext;
    FontVariantNumeric "font-variant-numeric" true Ext;
    FontVariantPosition "font-variant-position" true Ext;
    FontVariationSettings "font-variation-settings" true Ext;
    FontWeight "font-weight" true FontWeight;
    FontWidth "font-width" true Ext;
    ForcedColorAdjust "forced-color-adjust" true Ext;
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
    HyphenateCharacter "hyphenate-character" true Ext;
    HyphenateLimitChars "hyphenate-limit-chars" true Ext;
    Hyphens "hyphens" true Ext;
    ImageOrientation "image-orientation" true Ext;
    ImageRendering "image-rendering" true Ext;
    InitialLetter "initial-letter" false Pending;
    InlineSize "inline-size" false LengthPctAuto;
    InsetBlockEnd "inset-block-end" false LengthPctAuto;
    InsetBlockStart "inset-block-start" false LengthPctAuto;
    InsetInlineEnd "inset-inline-end" false LengthPctAuto;
    InsetInlineStart "inset-inline-start" false LengthPctAuto;
    Interactivity "interactivity" true Ext;
    Isolation "isolation" false Ext;
    JustifyContent "justify-content" false Keyword;
    JustifyItems "justify-items" false Keyword;
    JustifySelf "justify-self" false Keyword;
    Left "left" false LengthPctAuto;
    LetterSpacing "letter-spacing" true LengthPct;
    LightingColor "lighting-color" false Ext;
    LineBreak "line-break" true Keyword;
    LineHeight "line-height" true LineHeight;
    ListStyleImage "list-style-image" true Ext;
    ListStylePosition "list-style-position" true Ext;
    ListStyleType "list-style-type" true Keyword;
    MarginBlockEnd "margin-block-end" false LengthPctAuto;
    MarginBlockStart "margin-block-start" false LengthPctAuto;
    MarginBottom "margin-bottom" false LengthPctAuto;
    MarginInlineEnd "margin-inline-end" false LengthPctAuto;
    MarginInlineStart "margin-inline-start" false LengthPctAuto;
    MarginLeft "margin-left" false LengthPctAuto;
    MarginRight "margin-right" false LengthPctAuto;
    MarginTop "margin-top" false LengthPctAuto;
    MarkerEnd "marker-end" true Ext;
    MarkerMid "marker-mid" true Ext;
    MarkerStart "marker-start" true Ext;
    MaskClip "mask-clip" false Ext;
    MaskComposite "mask-composite" false Ext;
    MaskImage "mask-image" false Ext;
    MaskMode "mask-mode" false Ext;
    MaskOrigin "mask-origin" false Ext;
    MaskPositionX "mask-position-x" false Ext;
    MaskPositionY "mask-position-y" false Ext;
    MaskRepeat "mask-repeat" false Ext;
    MaskSize "mask-size" false Ext;
    MaskType "mask-type" false Ext;
    MathDepth "math-depth" true Pending;
    MathStyle "math-style" true Ext;
    MaxBlockSize "max-block-size" false LengthPctAuto;
    MaxHeight "max-height" false LengthPctAuto;
    MaxInlineSize "max-inline-size" false LengthPctAuto;
    MaxWidth "max-width" false LengthPctAuto;
    MinBlockSize "min-block-size" false LengthPctAuto;
    MinHeight "min-height" false LengthPctAuto;
    MinInlineSize "min-inline-size" false LengthPctAuto;
    MinWidth "min-width" false LengthPctAuto;
    MixBlendMode "mix-blend-mode" false Keyword;
    ObjectFit "object-fit" false Ext;
    ObjectPosition "object-position" false Ext;
    OffsetPath "offset-path" false Ext;
    Opacity "opacity" false Number;
    Order "order" false Integer;
    Orphans "orphans" true Integer;
    OutlineColor "outline-color" false Color;
    OutlineOffset "outline-offset" false LengthPct;
    OutlineStyle "outline-style" false Keyword;
    OutlineWidth "outline-width" false BorderWidth;
    OverflowBlock "overflow-block" false Keyword;
    OverflowClipMargin "overflow-clip-margin" false Ext;
    OverflowInline "overflow-inline" false Keyword;
    OverflowWrap "overflow-wrap" true Keyword;
    OverflowX "overflow-x" false Keyword;
    OverflowY "overflow-y" false Keyword;
    OverscrollBehaviorBlock "overscroll-behavior-block" false Ext;
    OverscrollBehaviorInline "overscroll-behavior-inline" false Ext;
    OverscrollBehaviorX "overscroll-behavior-x" false Ext;
    OverscrollBehaviorY "overscroll-behavior-y" false Ext;
    PaddingBlockEnd "padding-block-end" false LengthPct;
    PaddingBlockStart "padding-block-start" false LengthPct;
    PaddingBottom "padding-bottom" false LengthPct;
    PaddingInlineEnd "padding-inline-end" false LengthPct;
    PaddingInlineStart "padding-inline-start" false LengthPct;
    PaddingLeft "padding-left" false LengthPct;
    PaddingRight "padding-right" false LengthPct;
    PaddingTop "padding-top" false LengthPct;
    Page "page" false Ext;
    PageOrientation "page-orientation" false Pending;
    PaintOrder "paint-order" true Ext;
    Perspective "perspective" false Ext;
    PerspectiveOrigin "perspective-origin" false Ext;
    PointerEvents "pointer-events" true Ext;
    Position "position" false Keyword;
    PositionAnchor "position-anchor" false Ext;
    PositionArea "position-area" false Ext;
    PositionTryFallbacks "position-try-fallbacks" false Ext;
    PositionTryOrder "position-try-order" false Ext;
    PositionVisibility "position-visibility" false Ext;
    Quotes "quotes" true Ext;
    R "r" false Ext;
    ReadingFlow "reading-flow" false Ext;
    ReadingOrder "reading-order" false Ext;
    Resize "resize" false Ext;
    Right "right" false LengthPctAuto;
    Rotate "rotate" false Ext;
    RowGap "row-gap" false LengthPct;
    RubyAlign "ruby-align" true Ext;
    RubyOverhang "ruby-overhang" true Ext;
    RubyPosition "ruby-position" true Ext;
    Rx "rx" false Ext;
    Ry "ry" false Ext;
    Scale "scale" false Ext;
    ScrollBehavior "scroll-behavior" false Ext;
    ScrollbarColor "scrollbar-color" true Ext;
    ScrollbarGutter "scrollbar-gutter" false Ext;
    ScrollbarWidth "scrollbar-width" false Ext;
    ShapeImageThreshold "shape-image-threshold" false Ext;
    ShapeMargin "shape-margin" false Ext;
    ShapeOutside "shape-outside" false Ext;
    ShapeRendering "shape-rendering" true Ext;
    Size "size" false Pending;
    StopColor "stop-color" false Ext;
    StopOpacity "stop-opacity" false Ext;
    Stroke "stroke" true Ext;
    StrokeDasharray "stroke-dasharray" true Ext;
    StrokeDashoffset "stroke-dashoffset" true Ext;
    StrokeLinecap "stroke-linecap" true Ext;
    StrokeLinejoin "stroke-linejoin" true Ext;
    StrokeMiterlimit "stroke-miterlimit" true Ext;
    StrokeOpacity "stroke-opacity" true Ext;
    StrokeWidth "stroke-width" true Ext;
    TabSize "tab-size" true Number;
    TableLayout "table-layout" false Keyword;
    TextAlign "text-align" true Keyword;
    TextAlignAll "text-align-all" true Ext;
    TextAlignLast "text-align-last" true Ext;
    TextAnchor "text-anchor" true Ext;
    TextAutospace "text-autospace" true Ext;
    TextBoxEdge "text-box-edge" true Ext;
    TextBoxTrim "text-box-trim" false Ext;
    TextCombineUpright "text-combine-upright" true Ext;
    TextDecorationColor "text-decoration-color" false Color;
    TextDecorationInset "text-decoration-inset" false Ext;
    TextDecorationLine "text-decoration-line" false Keyword;
    TextDecorationSkipInk "text-decoration-skip-ink" true Ext;
    TextDecorationStyle "text-decoration-style" false Ext;
    TextDecorationThickness "text-decoration-thickness" false Ext;
    TextEmphasisColor "text-emphasis-color" true Ext;
    TextEmphasisPosition "text-emphasis-position" true Ext;
    TextEmphasisStyle "text-emphasis-style" true Ext;
    TextGroupAlign "text-group-align" true Ext;
    TextIndent "text-indent" true LengthPct;
    TextJustify "text-justify" true Ext;
    TextOrientation "text-orientation" true Keyword;
    TextOverflow "text-overflow" false Ext;
    TextRendering "text-rendering" true Ext;
    TextShadow "text-shadow" true Shadow;
    TextSpacingTrim "text-spacing-trim" true Ext;
    TextTransform "text-transform" true Ext;
    TextUnderlineOffset "text-underline-offset" true Ext;
    TextUnderlinePosition "text-underline-position" true Ext;
    TextWrapMode "text-wrap-mode" true Keyword;
    TextWrapStyle "text-wrap-style" true Keyword;
    Top "top" false LengthPctAuto;
    TouchAction "touch-action" false Ext;
    Transform "transform" false Raw;
    TransformBox "transform-box" false Ext;
    TransformOrigin "transform-origin" false Ext;
    TransformStyle "transform-style" false Ext;
    TransitionBehavior "transition-behavior" false Ext;
    TransitionDelay "transition-delay" false Ext;
    TransitionDuration "transition-duration" false Ext;
    TransitionProperty "transition-property" false Ext;
    TransitionTimingFunction "transition-timing-function" false Ext;
    Translate "translate" false Ext;
    UnicodeBidi "unicode-bidi" false Ext;
    UserSelect "user-select" false Ext;
    VectorEffect "vector-effect" false Ext;
    VerticalAlign "vertical-align" false LengthPctAuto;
    ViewTransitionClass "view-transition-class" false Ext;
    ViewTransitionName "view-transition-name" false Ext;
    Visibility "visibility" true Keyword;
    WhiteSpaceCollapse "white-space-collapse" true Keyword;
    Widows "widows" true Integer;
    Width "width" false LengthPctAuto;
    WillChange "will-change" false Ext;
    WordBreak "word-break" true Keyword;
    WordSpacing "word-spacing" true LengthPct;
    WritingMode "writing-mode" true Keyword;
    X "x" false Ext;
    Y "y" false Ext;
    ZIndex "z-index" false ZIndex;
    Zoom "zoom" false Ext;
}

use self::PropertyId::*;
use self::ShorthandId::*;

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
    BackgroundPosition,
    BlockStep,
    FontSynthesis,
    FontVariant,
    Mask,
    BorderImage,
    ColumnRule,
    ContainIntrinsicSize,
    MaskPosition,
    OverscrollBehavior,
    PositionTry,
    Transition,
    Animation,
    Columns,
    BorderTopRadius,
    BorderRightRadius,
    BorderBottomRadius,
    BorderLeftRadius,
    BorderBlockStartRadius,
    BorderBlockEndRadius,
    BorderInlineStartRadius,
    BorderInlineEndRadius,
    TextBox,
    CornerShape,
    CornerTopShape,
    CornerRightShape,
    CornerBottomShape,
    CornerLeftShape,
    CornerBlockStartShape,
    CornerBlockEndShape,
    CornerInlineStartShape,
    CornerInlineEndShape,
    TextEmphasis,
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
    name_off: 0,
    name_len: PROP_CUSTOM_NAME_LEN,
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

/// Bytewise substring test, usable during const evaluation.
const fn name_contains(bytes: &[u8], needle: &[u8]) -> bool {
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        let mut j = 0;
        while j < needle.len() && bytes[i + j] == needle[j] {
            j += 1;
        }
        if j == needle.len() {
            return true;
        }
        i += 1;
    }
    false
}

/// Bytewise equality test, usable during const evaluation.
const fn name_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn meta_name_bytes(meta: &PropertyMeta) -> &'static [u8] {
    let names: &'static str = PROP_NAMES;
    let bytes = names.as_bytes();
    let start = meta.name_off as usize;
    bytes.split_at(start).1.split_at(meta.name_len as usize).0
}

const fn is_excluded_from_all(name: &[u8]) -> bool {
    name_contains(name, b"block")
        || name_contains(name, b"inline")
        || name_eq(name, b"direction")
        || name_eq(name, b"unicode-bidi")
}

const fn is_all_reset(meta: &PropertyMeta) -> bool {
    let pending = matches!(meta.grammar, ValueGrammar::Pending);
    !pending && !is_excluded_from_all(meta_name_bytes(meta))
}

const fn count_all_reset_props() -> usize {
    let mut count = 0;
    let mut i = 0;
    while i < PROPERTY_TABLE.len() {
        if is_all_reset(&PROPERTY_TABLE[i]) {
            count += 1;
        }
        i += 1;
    }
    count
}

const fn build_all_reset_props() -> [PropertyId; ALL_RESET_PROPS_LEN] {
    let mut props = [PropertyId::Custom; ALL_RESET_PROPS_LEN];
    let mut next = 0;
    let mut i = 0;
    while i < PROPERTY_TABLE.len() {
        let meta = PROPERTY_TABLE[i];
        if is_all_reset(&meta) {
            props[next] = meta.id;
            next += 1;
        }
        i += 1;
    }
    props
}

/// Physical longhands reset by the `all` shorthand, built at compile time.
const ALL_RESET_PROPS_LEN: usize = count_all_reset_props();
const ALL_RESET_PROPS: [PropertyId; ALL_RESET_PROPS_LEN] = build_all_reset_props();

/// Longhand properties reset by `all`, excluding logical properties and `direction`.
pub(crate) fn all_reset_props() -> &'static [PropertyId] {
    &ALL_RESET_PROPS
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

/// Index where the first name byte passes `target`, exclusive or inclusive.
const fn bucket_bound(target: u8, inclusive: bool) -> usize {
    let mut i = 0;
    while i < PROPERTY_TABLE.len() {
        let first = meta_name_bytes(&PROPERTY_TABLE[i])[0];
        let advance = if inclusive {
            first <= target
        } else {
            first < target
        };
        if !advance {
            break;
        }
        i += 1;
    }
    i
}

const fn build_property_buckets() -> [(usize, usize); 26] {
    let mut buckets = [(0usize, 0usize); 26];
    let mut letter = 0;
    while letter < 26 {
        let target = b'a' + letter as u8;
        buckets[letter] = (bucket_bound(target, false), bucket_bound(target, true));
        letter += 1;
    }
    buckets
}

/// Per-letter ranges into the sorted property table, built at compile time.
const PROPERTY_BUCKETS: [(usize, usize); 26] = build_property_buckets();

fn property_buckets() -> &'static [(usize, usize); 26] {
    &PROPERTY_BUCKETS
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
    let idx = bucket
        .binary_search_by(|m| cmp_name(m.name(), lower))
        .ok()?;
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
    if !(1..=40).contains(&bytes.len()) {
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
        (9, b'a') => &[("animation", Animation)],
        (9, b'c') => &[("container", Container)],
        (4, b'f') => &[("font", Font), ("flex", Flex)],
        (4, b'g') => &[("grid", Grid)],
        (4, b'm') => &[("mask", Mask)],
        (5, b'i') => &[("inset", Inset)],
        (6, b'b') => &[("border", Border)],
        (6, b'm') => &[("margin", Margin)],
        (7, b'c') => &[("columns", Columns)],
        (7, b'o') => &[("outline", Outline)],
        (7, b'p') => &[("padding", Padding)],
        (8, b'g') => &[("grid-gap", GridGap), ("grid-row", GridRow)],
        (8, b'o') => &[("overflow", Overflow)],
        (8, b't') => &[("text-box", TextBox)],
        (9, b'f') => &[("flex-flow", FlexFlow)],
        (9, b'g') => &[("grid-area", GridArea)],
        (9, b't') => &[("text-wrap", TextWrap)],
        (10, b'b') => &[
            ("border-top", BorderTop),
            ("background", Background),
            ("block-step", BlockStep),
        ],
        (10, b'l') => &[("list-style", ListStyle)],
        (10, b't') => &[("transition", Transition)],
        (10, b'p') => &[("place-self", PlaceSelf)],
        (11, b'b') => &[("border-left", BorderLeft)],
        (11, b'g') => &[("grid-column", GridColumn)],
        (11, b'i') => &[("inset-block", InsetBlock)],
        (11, b'c') => &[("column-rule", ColumnRule)],
        (11, b'p') => &[("place-items", PlaceItems)],
        (11, b'w') => &[("white-space", WhiteSpace)],
        (12, b'c') => &[("corner-shape", CornerShape)],
        (12, b'b') => &[
            ("border-width", BorderWidth),
            ("border-style", BorderStyle),
            ("border-color", BorderColor),
            ("border-right", BorderRight),
            ("border-block", BorderBlock),
            ("border-image", BorderImage),
        ],
        (12, b'f') => &[("font-variant", FontVariant)],
        (12, b'i') => &[("inset-inline", InsetInline)],
        (12, b'm') => &[("margin-block", MarginBlock)],
        (12, b'p') => &[("position-try", PositionTry)],
        (13, b'b') => &[
            ("border-bottom", BorderBottom),
            ("border-radius", BorderRadius),
            ("border-inline", BorderInline),
        ],
        (13, b'g') => &[("grid-template", GridTemplate)],
        (13, b't') => &[("text-emphasis", TextEmphasis)],
        (13, b'm') => &[
            ("margin-inline", MarginInline),
            ("mask-position", MaskPosition),
        ],
        (13, b'p') => &[
            ("place-content", PlaceContent),
            ("padding-block", PaddingBlock),
        ],
        (14, b'f') => &[("font-synthesis", FontSynthesis)],
        (14, b'p') => &[("padding-inline", PaddingInline)],
        (15, b't') => &[("text-decoration", TextDecoration)],
        (16, b'c') => &[("corner-top-shape", CornerTopShape)],
        (16, b'b') => &[("border-block-end", BorderBlockEnd)],
        (17, b'c') => &[("corner-left-shape", CornerLeftShape)],
        (17, b'b') => &[
            ("border-inline-end", BorderInlineEnd),
            ("border-top-radius", BorderTopRadius),
        ],
        (18, b'c') => &[("corner-right-shape", CornerRightShape)],
        (18, b'b') => &[
            ("border-block-width", BorderBlockWidth),
            ("border-block-style", BorderBlockStyle),
            ("border-block-color", BorderBlockColor),
            ("border-block-start", BorderBlockStart),
            ("border-left-radius", BorderLeftRadius),
        ],
        (19, b'b') => &[
            ("border-inline-width", BorderInlineWidth),
            ("border-inline-style", BorderInlineStyle),
            ("border-inline-color", BorderInlineColor),
            ("border-inline-start", BorderInlineStart),
            ("background-position", BackgroundPosition),
            ("border-right-radius", BorderRightRadius),
        ],
        (20, b'b') => &[("border-bottom-radius", BorderBottomRadius)],
        (23, b'b') => &[("border-block-end-radius", BorderBlockEndRadius)],
        (24, b'b') => &[("border-inline-end-radius", BorderInlineEndRadius)],
        (25, b'b') => &[("border-block-start-radius", BorderBlockStartRadius)],
        (26, b'b') => &[("border-inline-start-radius", BorderInlineStartRadius)],
        (19, b'c') => &[("corner-bottom-shape", CornerBottomShape)],
        (19, b'o') => &[("overscroll-behavior", OverscrollBehavior)],
        (22, b'c') => &[
            ("contain-intrinsic-size", ContainIntrinsicSize),
            ("corner-block-end-shape", CornerBlockEndShape),
        ],
        (23, b'c') => &[("corner-inline-end-shape", CornerInlineEndShape)],
        (24, b'c') => &[("corner-block-start-shape", CornerBlockStartShape)],
        (25, b'c') => &[("corner-inline-start-shape", CornerInlineStartShape)],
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
    &PROPERTY_TABLE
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
        assert!(PROPERTY_TABLE.windows(2).all(|w| w[0].name() < w[1].name()));
        for (i, meta) in PROPERTY_TABLE.iter().enumerate() {
            assert_eq!(meta.id as usize, i);
            let supported = meta.grammar != ValueGrammar::Pending;
            assert_eq!(lookup_property(meta.name()), supported.then_some(meta.id));
            assert_eq!(property_meta(meta.id).name(), meta.name());
        }
        assert_eq!(lookup_property("--brand"), Some(Custom));
        assert_eq!(property_meta(Custom).name(), "--*");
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
        for (name, id) in [
            ("cx", Cx),
            ("cy", Cy),
            ("r", R),
            ("rx", Rx),
            ("ry", Ry),
            ("x", X),
            ("y", Y),
        ] {
            assert_eq!(lookup_property(name), Some(id));
        }
        assert_eq!(lookup_property("q"), None);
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
        for meta in &PROPERTY_TABLE {
            let upper = meta.name().to_ascii_uppercase();
            let supported = meta.grammar != ValueGrammar::Pending;
            assert_eq!(lookup_property(meta.name()), supported.then_some(meta.id));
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
        assert_eq!(
            lookup_property("-webkit-background-clip"),
            Some(BackgroundClip)
        );
        assert_eq!(lookup_property("-webkit-mask-image"), Some(MaskImage));
        assert_eq!(lookup_property("-webkit-overscroll-behavior-block"), None);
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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Data-driven property table, shorthand expansion, and CSS-wide keywords.

pub mod ext;
pub mod logical;
pub mod shorthand;

pub use logical::resolve_logical_property;
pub use shorthand::{expand_shorthand, expand_shorthand_into, shorthand_longhands};

/// Builds a packed table of concatenated names plus parallel offset and length arrays.
macro_rules! packed_names {
    ($names:ident, $offsets:ident, $lens:ident; $($name:literal),* $(,)?) => {
        const $names: &str = concat!($($name,)*);
        const $lens: [u8; { let mut count = 0usize; $(let _ = $name; count += 1;)* count }] =
            [$($name.len() as u8,)*];
        const $offsets: [u16; $lens.len()] =
            $crate::properties::packed_offsets($lens);
    };
}

/// Builds a packed name table plus a parallel array of values.
macro_rules! packed_values {
    ($names:ident, $offsets:ident, $lens:ident, $values:ident: $ty:ty;
        $($name:literal => $value:expr),* $(,)?) => {
        $crate::properties::packed_names!($names, $offsets, $lens; $($name),*);
        const $values: [$ty; $lens.len()] = [$($value,)*];
    };
}

pub(crate) use packed_names;
pub(crate) use packed_values;

/// Offsets of concatenated names given their lengths.
pub(crate) const fn packed_offsets<const N: usize>(lens: [u8; N]) -> [u16; N] {
    let mut offsets = [0u16; N];
    let mut offset = 0usize;
    let mut index = 0usize;
    while index < N {
        offsets[index] = offset as u16;
        offset += lens[index] as usize;
        index += 1;
    }
    offsets
}

#[inline]
fn packed_bytes<'a>(
    names: &'a [u8],
    offsets: &[u16],
    lens: &[u8],
    index: usize,
) -> Option<&'a [u8]> {
    let start = *offsets.get(index)? as usize;
    let len = *lens.get(index)? as usize;
    names.get(start..start + len)
}

/// Returns the name at `index` from a packed table.
#[cfg(test)]
pub(crate) fn packed_get<'a>(
    names: &'a str,
    offsets: &[u16],
    lens: &[u8],
    index: usize,
) -> Option<&'a str> {
    let start = *offsets.get(index)? as usize;
    let len = *lens.get(index)? as usize;
    names.get(start..start + len)
}

/// Case-insensitive linear search over a packed name table.
#[inline(never)]
pub(crate) fn packed_find_ci(
    names: &str,
    offsets: &[u16],
    lens: &[u8],
    needle: &str,
) -> Option<usize> {
    let bytes = names.as_bytes();
    let needle = needle.as_bytes();
    let mut index = 0usize;
    while index < lens.len() {
        let matched = usize::from(lens[index]) == needle.len()
            && packed_bytes(bytes, offsets, lens, index)
                .is_some_and(|entry| entry.eq_ignore_ascii_case(needle));
        if matched {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Bytewise binary search over a packed, sorted name table.
#[inline(never)]
pub(crate) fn packed_binary_search(
    names: &str,
    offsets: &[u16],
    lens: &[u8],
    needle: &str,
) -> Option<usize> {
    let bytes = names.as_bytes();
    let needle = needle.as_bytes();
    let mut low = 0usize;
    let mut high = lens.len();
    while low < high {
        let mid = low + (high - low) / 2;
        let entry = packed_bytes(bytes, offsets, lens, mid).unwrap_or(&[]);
        match entry.cmp(needle) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => return Some(mid),
        }
    }
    None
}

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
    WebkitBorderHorizontalSpacing "-webkit-border-horizontal-spacing" true Ext;
    WebkitBorderVerticalSpacing "-webkit-border-vertical-spacing" true Ext;
    WebkitBoxAlign "-webkit-box-align" false Ext;
    WebkitBoxDirection "-webkit-box-direction" false Ext;
    WebkitBoxFlex "-webkit-box-flex" false Ext;
    WebkitBoxOrdinalGroup "-webkit-box-ordinal-group" false Ext;
    BoxOrient "-webkit-box-orient" false Keyword;
    WebkitBoxPack "-webkit-box-pack" false Ext;
    WebkitBoxReflect "-webkit-box-reflect" false Ext;
    WebkitFontSmoothing "-webkit-font-smoothing" true Ext;
    LineClamp "-webkit-line-clamp" false Integer;
    WebkitLocale "-webkit-locale" true Ext;
    WebkitMaskBoxImageOutset "-webkit-mask-box-image-outset" false Ext;
    WebkitMaskBoxImageRepeat "-webkit-mask-box-image-repeat" false Ext;
    WebkitMaskBoxImageSlice "-webkit-mask-box-image-slice" false Ext;
    WebkitMaskBoxImageSource "-webkit-mask-box-image-source" false Ext;
    WebkitMaskBoxImageWidth "-webkit-mask-box-image-width" false Ext;
    PerspectiveOriginXAxis "-webkit-perspective-origin-x" false Ext;
    PerspectiveOriginYAxis "-webkit-perspective-origin-y" false Ext;
    WebkitRtlOrdering "-webkit-rtl-ordering" true Ext;
    WebkitRubyPosition "-webkit-ruby-position" true Ext;
    WebkitTapHighlightColor "-webkit-tap-highlight-color" true Ext;
    WebkitTextCombine "-webkit-text-combine" true Ext;
    WebkitTextDecorationsInEffect "-webkit-text-decorations-in-effect" true Ext;
    WebkitTextFillColor "-webkit-text-fill-color" true Ext;
    WebkitTextOrientation "-webkit-text-orientation" true Ext;
    WebkitTextSecurity "-webkit-text-security" true Ext;
    WebkitTextStrokeColor "-webkit-text-stroke-color" true Ext;
    WebkitTextStrokeWidth "-webkit-text-stroke-width" true Ext;
    TransformOriginXAxis "-webkit-transform-origin-x" false Ext;
    TransformOriginYAxis "-webkit-transform-origin-y" false Ext;
    TransformOriginZAxis "-webkit-transform-origin-z" false Ext;
    WebkitUserDrag "-webkit-user-drag" false Ext;
    WebkitUserModify "-webkit-user-modify" true Ext;
    AccentColor "accent-color" true Ext;
    AlignContent "align-content" false Keyword;
    AlignItems "align-items" false Keyword;
    AlignSelf "align-self" false Keyword;
    AlignmentBaseline "alignment-baseline" false Ext;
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
    AnimationTimeline "animation-timeline" false Ext;
    AnimationTimingFunction "animation-timing-function" false Ext;
    AnimationTrigger "animation-trigger" false Ext;
    AppRegion "app-region" true Ext;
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
    BorderShape "border-shape" false Ext;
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
    BufferedRendering "buffered-rendering" false Ext;
    CaptionSide "caption-side" true Keyword;
    CaretAnimation "caret-animation" true Ext;
    CaretColor "caret-color" true Ext;
    CaretShape "caret-shape" true Ext;
    Clear "clear" false Keyword;
    Clip "clip" false Ext;
    ClipPath "clip-path" false Raw;
    ClipRule "clip-rule" true Ext;
    Color "color" true Color;
    ColorInterpolation "color-interpolation" true Ext;
    ColorInterpolationFilters "color-interpolation-filters" true Ext;
    ColorRendering "color-rendering" true Ext;
    ColorScheme "color-scheme" true Keyword;
    ColumnCount "column-count" false Integer;
    ColumnFill "column-fill" false Ext;
    ColumnGap "column-gap" false LengthPct;
    ColumnHeight "column-height" false Ext;
    ColumnRuleBreak "column-rule-break" false Ext;
    ColumnRuleColor "column-rule-color" false Ext;
    ColumnRuleInsetCapEnd "column-rule-inset-cap-end" false Ext;
    ColumnRuleInsetCapStart "column-rule-inset-cap-start" false Ext;
    ColumnRuleInsetJunctionEnd "column-rule-inset-junction-end" false Ext;
    ColumnRuleInsetJunctionStart "column-rule-inset-junction-start" false Ext;
    ColumnRuleStyle "column-rule-style" false Ext;
    ColumnRuleVisibilityItems "column-rule-visibility-items" false Ext;
    ColumnRuleWidth "column-rule-width" false Ext;
    ColumnSpan "column-span" false Ext;
    ColumnWidth "column-width" false LengthPct;
    ColumnWrap "column-wrap" false Ext;
    Contain "contain" false Ext;
    ContainIntrinsicBlockSize "contain-intrinsic-block-size" false Ext;
    ContainIntrinsicHeight "contain-intrinsic-height" false Ext;
    ContainIntrinsicInlineSize "contain-intrinsic-inline-size" false Ext;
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
    DynamicRangeLimit "dynamic-range-limit" true Ext;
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
    FrameSizing "frame-sizing" false Ext;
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
    InitialLetter "initial-letter" false Ext;
    InlineSize "inline-size" false LengthPctAuto;
    InsetBlockEnd "inset-block-end" false LengthPctAuto;
    InsetBlockStart "inset-block-start" false LengthPctAuto;
    InsetInlineEnd "inset-inline-end" false LengthPctAuto;
    InsetInlineStart "inset-inline-start" false LengthPctAuto;
    Interactivity "interactivity" true Ext;
    InterestDelayEnd "interest-delay-end" false Ext;
    InterestDelayStart "interest-delay-start" false Ext;
    InterpolateSize "interpolate-size" true Ext;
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
    MarginTrim "margin-trim" false Ext;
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
    MathDepth "math-depth" true Ext;
    MathShift "math-shift" true Ext;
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
    ObjectViewBox "object-view-box" false Ext;
    OffsetAnchor "offset-anchor" false Ext;
    OffsetDistance "offset-distance" false Ext;
    OffsetPath "offset-path" false Ext;
    OffsetPosition "offset-position" false Ext;
    OffsetRotate "offset-rotate" false Ext;
    Opacity "opacity" false Number;
    Order "order" false Integer;
    Orphans "orphans" true Integer;
    OutlineColor "outline-color" false Color;
    OutlineOffset "outline-offset" false LengthPct;
    OutlineStyle "outline-style" false Keyword;
    OutlineWidth "outline-width" false BorderWidth;
    OverflowAnchor "overflow-anchor" false Ext;
    OverflowBlock "overflow-block" false Keyword;
    OverflowClipMargin "overflow-clip-margin" false Ext;
    OverflowInline "overflow-inline" false Keyword;
    OverflowWrap "overflow-wrap" true Keyword;
    OverflowX "overflow-x" false Keyword;
    OverflowY "overflow-y" false Keyword;
    Overlay "overlay" false Ext;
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
    PageMarginSafety "page-margin-safety" false Ext;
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
    PrintColorAdjust "print-color-adjust" true Ext;
    Quotes "quotes" true Ext;
    R "r" false Ext;
    ReadingFlow "reading-flow" false Ext;
    ReadingOrder "reading-order" false Ext;
    Resize "resize" false Ext;
    Right "right" false LengthPctAuto;
    Rotate "rotate" false Ext;
    RowGap "row-gap" false LengthPct;
    RowRuleBreak "row-rule-break" false Ext;
    RowRuleColor "row-rule-color" false Ext;
    RowRuleInsetCapEnd "row-rule-inset-cap-end" false Ext;
    RowRuleInsetCapStart "row-rule-inset-cap-start" false Ext;
    RowRuleInsetJunctionEnd "row-rule-inset-junction-end" false Ext;
    RowRuleInsetJunctionStart "row-rule-inset-junction-start" false Ext;
    RowRuleStyle "row-rule-style" false Ext;
    RowRuleVisibilityItems "row-rule-visibility-items" false Ext;
    RowRuleWidth "row-rule-width" false Ext;
    RubyAlign "ruby-align" true Ext;
    RubyOverhang "ruby-overhang" true Ext;
    RubyPosition "ruby-position" true Ext;
    RuleOverlap "rule-overlap" false Ext;
    Rx "rx" false Ext;
    Ry "ry" false Ext;
    Scale "scale" false Ext;
    ScrollAxisLock "scroll-axis-lock" false Ext;
    ScrollBehavior "scroll-behavior" false Ext;
    ScrollInitialTarget "scroll-initial-target" false Ext;
    ScrollMarginBlockEnd "scroll-margin-block-end" false Ext;
    ScrollMarginBlockStart "scroll-margin-block-start" false Ext;
    ScrollMarginBottom "scroll-margin-bottom" false Ext;
    ScrollMarginInlineEnd "scroll-margin-inline-end" false Ext;
    ScrollMarginInlineStart "scroll-margin-inline-start" false Ext;
    ScrollMarginLeft "scroll-margin-left" false Ext;
    ScrollMarginRight "scroll-margin-right" false Ext;
    ScrollMarginTop "scroll-margin-top" false Ext;
    ScrollMarkerGroup "scroll-marker-group" false Ext;
    ScrollPaddingBlockEnd "scroll-padding-block-end" false Ext;
    ScrollPaddingBlockStart "scroll-padding-block-start" false Ext;
    ScrollPaddingBottom "scroll-padding-bottom" false Ext;
    ScrollPaddingInlineEnd "scroll-padding-inline-end" false Ext;
    ScrollPaddingInlineStart "scroll-padding-inline-start" false Ext;
    ScrollPaddingLeft "scroll-padding-left" false Ext;
    ScrollPaddingRight "scroll-padding-right" false Ext;
    ScrollPaddingTop "scroll-padding-top" false Ext;
    ScrollSnapAlign "scroll-snap-align" false Ext;
    ScrollSnapStop "scroll-snap-stop" false Ext;
    ScrollSnapType "scroll-snap-type" false Ext;
    ScrollTargetGroup "scroll-target-group" false Ext;
    ScrollTimelineAxis "scroll-timeline-axis" false Ext;
    ScrollTimelineName "scroll-timeline-name" false Ext;
    ScrollbarColor "scrollbar-color" true Ext;
    ScrollbarGutter "scrollbar-gutter" false Ext;
    ScrollbarWidth "scrollbar-width" false Ext;
    ShapeImageThreshold "shape-image-threshold" false Ext;
    ShapeMargin "shape-margin" false Ext;
    ShapeOutside "shape-outside" false Ext;
    ShapeRendering "shape-rendering" true Ext;
    Size "size" false Pending;
    Speak "speak" true Ext;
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
    TextFit "text-fit" true Ext;
    TextGroupAlign "text-group-align" true Ext;
    TextIndent "text-indent" true LengthPct;
    TextJustify "text-justify" true Ext;
    TextOrientation "text-orientation" true Keyword;
    TextOverflow "text-overflow" false Ext;
    TextRendering "text-rendering" true Ext;
    TextShadow "text-shadow" true Shadow;
    TextSizeAdjust "text-size-adjust" true Ext;
    TextSpacingTrim "text-spacing-trim" true Ext;
    TextTransform "text-transform" true Ext;
    TextUnderlineOffset "text-underline-offset" true Ext;
    TextUnderlinePosition "text-underline-position" true Ext;
    TextWrapMode "text-wrap-mode" true Keyword;
    TextWrapStyle "text-wrap-style" true Keyword;
    TimelineScope "timeline-scope" false Ext;
    TimelineTriggerActivationRangeEnd "timeline-trigger-activation-range-end" false Ext;
    TimelineTriggerActivationRangeStart "timeline-trigger-activation-range-start" false Ext;
    TimelineTriggerActiveRangeEnd "timeline-trigger-active-range-end" false Ext;
    TimelineTriggerActiveRangeStart "timeline-trigger-active-range-start" false Ext;
    TimelineTriggerName "timeline-trigger-name" false Ext;
    TimelineTriggerSource "timeline-trigger-source" false Ext;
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
    TriggerScope "trigger-scope" false Ext;
    UnicodeBidi "unicode-bidi" false Ext;
    UserSelect "user-select" false Ext;
    VectorEffect "vector-effect" false Ext;
    VerticalAlign "vertical-align" false Ext;
    ViewTimelineAxis "view-timeline-axis" false Ext;
    ViewTimelineInset "view-timeline-inset" false Ext;
    ViewTimelineName "view-timeline-name" false Ext;
    ViewTransitionClass "view-transition-class" false Ext;
    ViewTransitionGroup "view-transition-group" false Ext;
    ViewTransitionName "view-transition-name" false Ext;
    ViewTransitionScope "view-transition-scope" false Ext;
    Visibility "visibility" true Keyword;
    WhiteSpaceCollapse "white-space-collapse" true Keyword;
    Widows "widows" true Integer;
    Width "width" false LengthPctAuto;
    WillChange "will-change" false Ext;
    WindowDrag "window-drag" true Ext;
    WordBreak "word-break" true Keyword;
    WordSpacing "word-spacing" true LengthPct;
    WritingMode "writing-mode" true Keyword;
    X "x" false Ext;
    Y "y" false Ext;
    ZIndex "z-index" false ZIndex;
    Zoom "zoom" false Ext;
}

use self::PropertyId::*;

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

packed_names!(
    WEBKIT_ALIAS_NAMES, WEBKIT_ALIAS_OFFSETS, WEBKIT_ALIAS_LENS;
    "align-content", "align-items", "align-self", "animation",
    "animation-delay", "animation-direction", "animation-duration",
    "animation-fill-mode", "animation-iteration-count", "animation-name",
    "animation-play-state", "animation-timing-function", "app-region", "appearance",
    "backface-visibility", "background-clip", "background-origin",
    "background-size", "border-after", "border-after-color",
    "border-after-style", "border-after-width", "border-before",
    "border-before-color", "border-before-style", "border-before-width",
    "border-bottom-left-radius", "border-bottom-right-radius", "border-end",
    "border-end-color", "border-end-style", "border-end-width",
    "border-image", "border-radius", "border-start", "border-start-color",
    "border-start-style", "border-start-width", "border-top-left-radius",
    "border-top-right-radius", "box-decoration-break", "box-shadow",
    "box-sizing", "clip-path",
    "column-count", "column-gap", "column-rule", "column-rule-color",
    "column-rule-style", "column-rule-width", "column-span", "column-width",
    "columns", "filter", "flex", "flex-basis", "flex-direction", "flex-flow",
    "flex-grow", "flex-shrink", "flex-wrap", "font-feature-settings",
    "hyphenate-character", "justify-content", "line-break",
    "logical-height", "logical-width", "margin-after", "margin-before", "margin-end",
    "margin-start", "mask", "mask-clip", "mask-composite", "mask-image",
    "mask-origin", "mask-position", "mask-position-x", "mask-position-y",
    "mask-repeat", "mask-size", "max-logical-height", "max-logical-width",
    "min-logical-height", "min-logical-width", "opacity", "order",
    "padding-after", "padding-before", "padding-end", "padding-start",
    "perspective", "perspective-origin", "print-color-adjust",
    "shape-image-threshold", "shape-margin", "shape-outside",
    "text-combine-upright", "text-emphasis", "text-emphasis-color",
    "text-emphasis-position", "text-emphasis-style",
    "text-size-adjust", "transform",
    "transform-origin", "transform-style", "transition", "transition-delay",
    "transition-duration", "transition-property",
    "transition-timing-function", "user-select", "writing-mode",
);

#[inline]
fn is_known(id: PropertyId) -> bool {
    property_meta(id).grammar != ValueGrammar::Pending
}

#[cold]
fn prefixed_alias_base<'a>(
    lower: &'a str,
    prefix: &str,
    names: &str,
    offsets: &[u16],
    lens: &[u8],
) -> Option<&'a str> {
    let base = lower.strip_prefix(prefix)?;
    packed_binary_search(names, offsets, lens, base).map(|_| base)
}

/// Legacy prefixed names whose unprefixed target has a different name.
fn renamed_webkit_alias(base: &str) -> &str {
    const RENAMED: &[(&str, &str)] = &[
        ("border-after", "border-block-end"),
        ("border-after-color", "border-block-end-color"),
        ("border-after-style", "border-block-end-style"),
        ("border-after-width", "border-block-end-width"),
        ("border-before", "border-block-start"),
        ("border-before-color", "border-block-start-color"),
        ("border-before-style", "border-block-start-style"),
        ("border-before-width", "border-block-start-width"),
        ("border-end", "border-inline-end"),
        ("border-end-color", "border-inline-end-color"),
        ("border-end-style", "border-inline-end-style"),
        ("border-end-width", "border-inline-end-width"),
        ("border-start", "border-inline-start"),
        ("border-start-color", "border-inline-start-color"),
        ("border-start-style", "border-inline-start-style"),
        ("border-start-width", "border-inline-start-width"),
        ("logical-height", "block-size"),
        ("logical-width", "inline-size"),
        ("margin-after", "margin-block-end"),
        ("margin-before", "margin-block-start"),
        ("margin-end", "margin-inline-end"),
        ("margin-start", "margin-inline-start"),
        ("max-logical-height", "max-block-size"),
        ("max-logical-width", "max-inline-size"),
        ("min-logical-height", "min-block-size"),
        ("min-logical-width", "min-inline-size"),
        ("padding-after", "padding-block-end"),
        ("padding-before", "padding-block-start"),
        ("padding-end", "padding-inline-end"),
        ("padding-start", "padding-inline-start"),
    ];
    RENAMED
        .binary_search_by(|(alias, _)| (*alias).cmp(base))
        .map_or(base, |index| RENAMED[index].1)
}

#[cold]
fn alias_property_id(lower: &str) -> Option<PropertyId> {
    if let Some(base) = prefixed_alias_base(
        lower,
        "-webkit-",
        WEBKIT_ALIAS_NAMES,
        &WEBKIT_ALIAS_OFFSETS,
        &WEBKIT_ALIAS_LENS,
    ) {
        let target = renamed_webkit_alias(base);
        return property_id_for_lower(target).filter(|id| is_known(*id));
    }
    let id = match lower {
        "-webkit-border-horizontal-spacing" => WebkitBorderHorizontalSpacing,
        "-webkit-border-vertical-spacing" => WebkitBorderVerticalSpacing,
        "-webkit-box-align" => WebkitBoxAlign,
        "-webkit-box-direction" => WebkitBoxDirection,
        "-webkit-box-flex" => WebkitBoxFlex,
        "-webkit-box-ordinal-group" => WebkitBoxOrdinalGroup,
        "-webkit-box-orient" => BoxOrient,
        "-webkit-box-pack" => WebkitBoxPack,
        "-webkit-box-reflect" => WebkitBoxReflect,
        "-webkit-font-smoothing" => WebkitFontSmoothing,
        "-webkit-line-clamp" => LineClamp,
        "-webkit-locale" => WebkitLocale,
        "-webkit-mask-box-image-outset" => WebkitMaskBoxImageOutset,
        "-webkit-mask-box-image-repeat" => WebkitMaskBoxImageRepeat,
        "-webkit-mask-box-image-slice" => WebkitMaskBoxImageSlice,
        "-webkit-mask-box-image-source" => WebkitMaskBoxImageSource,
        "-webkit-mask-box-image-width" => WebkitMaskBoxImageWidth,
        "-webkit-perspective-origin-x" => PerspectiveOriginXAxis,
        "-webkit-perspective-origin-y" => PerspectiveOriginYAxis,
        "-webkit-rtl-ordering" => WebkitRtlOrdering,
        "-webkit-ruby-position" => WebkitRubyPosition,
        "-webkit-tap-highlight-color" => WebkitTapHighlightColor,
        "-webkit-text-combine" => WebkitTextCombine,
        "-webkit-text-decorations-in-effect" => WebkitTextDecorationsInEffect,
        "-webkit-text-fill-color" => WebkitTextFillColor,
        "-webkit-text-orientation" => WebkitTextOrientation,
        "-webkit-text-security" => WebkitTextSecurity,
        "-webkit-text-stroke-color" => WebkitTextStrokeColor,
        "-webkit-text-stroke-width" => WebkitTextStrokeWidth,
        "-webkit-transform-origin-x" => TransformOriginXAxis,
        "-webkit-transform-origin-y" => TransformOriginYAxis,
        "-webkit-transform-origin-z" => TransformOriginZAxis,
        "-webkit-user-drag" => WebkitUserDrag,
        "-webkit-user-modify" => WebkitUserModify,
        _ => return None,
    };
    Some(id).filter(|id| is_known(*id))
}

#[inline]
fn property_id_for_lower(lower: &str) -> Option<PropertyId> {
    if lower.starts_with('-') {
        return alias_property_id(lower);
    }
    match lower {
        "word-wrap" => return Some(OverflowWrap),
        "font-stretch" => return Some(FontWidth).filter(|id| is_known(*id)),
        "grid-column-gap" => return Some(ColumnGap),
        "grid-row-gap" => return Some(RowGap),
        _ => {}
    }
    let first = *lower.as_bytes().first()?;
    if !first.is_ascii_lowercase() {
        return None;
    }
    let (start, end) = property_buckets()[(first - b'a') as usize];
    let bucket = PROPERTY_TABLE.get(start..end)?;
    let idx = bucket
        .binary_search_by(|m| cmp_name(m.name(), lower))
        .ok()?;
    let meta = bucket.get(idx)?;
    (meta.grammar != ValueGrammar::Pending).then_some(meta.id)
}

// Bytewise name order without a memcmp call: property names are short.
#[inline]
fn cmp_name(left: &str, right: &str) -> std::cmp::Ordering {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    for (&a, &b) in left.iter().zip(right) {
        if a != b {
            return a.cmp(&b);
        }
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
    match lower {
        "-webkit-border-image" => return Some(ShorthandId::WebkitBorderImage),
        "-webkit-column-break-after" => return Some(ShorthandId::WebkitColumnBreakAfter),
        "-webkit-column-break-before" => return Some(ShorthandId::WebkitColumnBreakBefore),
        "-webkit-column-break-inside" => return Some(ShorthandId::WebkitColumnBreakInside),
        "-webkit-mask-box-image" => return Some(ShorthandId::WebkitMaskBoxImage),
        "-webkit-mask-position" => return Some(ShorthandId::WebkitMaskPosition),
        "-webkit-perspective" => return Some(ShorthandId::WebkitPerspective),
        "-webkit-perspective-origin-x" => return Some(ShorthandId::WebkitPerspectiveOriginX),
        "-webkit-perspective-origin-y" => return Some(ShorthandId::WebkitPerspectiveOriginY),
        "-webkit-text-stroke" => return Some(ShorthandId::WebkitTextStroke),
        "-webkit-transform" => return Some(ShorthandId::WebkitTransform),
        "-webkit-transform-origin-x" => return Some(ShorthandId::WebkitTransformOriginX),
        "-webkit-transform-origin-y" => return Some(ShorthandId::WebkitTransformOriginY),
        "-webkit-transform-origin-z" => return Some(ShorthandId::WebkitTransformOriginZ),
        _ => {}
    }
    let base = prefixed_alias_base(
        lower,
        "-webkit-",
        WEBKIT_ALIAS_NAMES,
        &WEBKIT_ALIAS_OFFSETS,
        &WEBKIT_ALIAS_LENS,
    )?;
    lookup_shorthand(renamed_webkit_alias(base))
}

/// Builds the shorthand id enum, packed name table, and longhand table from one list.
macro_rules! shorthands {
    ($($id:ident $name:literal => [$($longhand:ident),*];)*) => {
        /// Identifier of every supported shorthand property, in table order.
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        #[repr(u16)]
        pub enum ShorthandId { $($id,)* }

        const SHORTHAND_COUNT: usize =
            { let mut count = 0usize; $(let _ = $name; count += 1;)* count };

        const SHORTHAND_NAMES: &str = concat!($($name,)*);

        const SHORTHAND_LENS: [u8; SHORTHAND_COUNT] = [$($name.len() as u8,)*];

        const SHORTHAND_OFFSETS: [u16; SHORTHAND_COUNT] =
            $crate::properties::packed_offsets(SHORTHAND_LENS);

        const SHORTHAND_VALUES: [ShorthandId; SHORTHAND_COUNT] = [$(ShorthandId::$id,)*];

        const SHORTHAND_LONGHANDS: [&'static [PropertyId]; SHORTHAND_COUNT] =
            [$(&[$(PropertyId::$longhand),*],)*];

        /// Longhands a shorthand expands to; `all` resets every supported physical longhand.
        pub(crate) fn longhands_for(shorthand: ShorthandId) -> &'static [PropertyId] {
            if matches!(shorthand, ShorthandId::All) {
                all_reset_props()
            } else {
                SHORTHAND_LONGHANDS[shorthand as usize]
            }
        }

        /// Canonical lowercase name of a shorthand id.
        pub(crate) fn shorthand_name(shorthand: ShorthandId) -> &'static str {
            let index = shorthand as usize;
            let start = SHORTHAND_OFFSETS[index] as usize;
            SHORTHAND_NAMES
                .get(start..start + SHORTHAND_LENS[index] as usize)
                .unwrap_or("")
        }
    };
}

shorthands! {
    WebkitBorderImage "-webkit-border-image" => [BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat];
    WebkitColumnBreakAfter "-webkit-column-break-after" => [BreakAfter];
    WebkitColumnBreakBefore "-webkit-column-break-before" => [BreakBefore];
    WebkitColumnBreakInside "-webkit-column-break-inside" => [BreakInside];
    WebkitMaskBoxImage "-webkit-mask-box-image" => [WebkitMaskBoxImageSource, WebkitMaskBoxImageSlice, WebkitMaskBoxImageWidth, WebkitMaskBoxImageOutset, WebkitMaskBoxImageRepeat];
    WebkitMaskPosition "-webkit-mask-position" => [MaskPositionX, MaskPositionY];
    WebkitPerspective "-webkit-perspective" => [Perspective];
    WebkitPerspectiveOriginX "-webkit-perspective-origin-x" => [PerspectiveOriginXAxis];
    WebkitPerspectiveOriginY "-webkit-perspective-origin-y" => [PerspectiveOriginYAxis];
    WebkitTextStroke "-webkit-text-stroke" => [WebkitTextStrokeWidth, WebkitTextStrokeColor];
    WebkitTransform "-webkit-transform" => [Transform];
    WebkitTransformOriginX "-webkit-transform-origin-x" => [TransformOriginXAxis];
    WebkitTransformOriginY "-webkit-transform-origin-y" => [TransformOriginYAxis];
    WebkitTransformOriginZ "-webkit-transform-origin-z" => [TransformOriginZAxis];
    All "all" => [];
    Animation "animation" => [AnimationDuration, AnimationTimingFunction, AnimationDelay, AnimationIterationCount, AnimationDirection, AnimationFillMode, AnimationPlayState, AnimationName, AnimationTimeline, AnimationRangeStart, AnimationRangeEnd];
    AnimationRange "animation-range" => [AnimationRangeStart, AnimationRangeEnd];
    Background "background" => [BackgroundImage, BackgroundPositionX, BackgroundPositionY, BackgroundSize, BackgroundRepeat, BackgroundAttachment, BackgroundOrigin, BackgroundClip, BackgroundColor];
    BackgroundPosition "background-position" => [BackgroundPositionX, BackgroundPositionY];
    BlockStep "block-step" => [BlockStepSize, BlockStepInsert, BlockStepAlign, BlockStepRound];
    Border "border" => [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth, BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle, BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor, BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat];
    BorderBlock "border-block" => [BorderBlockStartWidth, BorderBlockEndWidth, BorderBlockStartStyle, BorderBlockEndStyle, BorderBlockStartColor, BorderBlockEndColor];
    BorderBlockColor "border-block-color" => [BorderBlockStartColor, BorderBlockEndColor];
    BorderBlockEnd "border-block-end" => [BorderBlockEndWidth, BorderBlockEndStyle, BorderBlockEndColor];
    BorderBlockEndRadius "border-block-end-radius" => [BorderEndStartRadius, BorderEndEndRadius];
    BorderBlockStart "border-block-start" => [BorderBlockStartWidth, BorderBlockStartStyle, BorderBlockStartColor];
    BorderBlockStartRadius "border-block-start-radius" => [BorderStartStartRadius, BorderStartEndRadius];
    BorderBlockStyle "border-block-style" => [BorderBlockStartStyle, BorderBlockEndStyle];
    BorderBlockWidth "border-block-width" => [BorderBlockStartWidth, BorderBlockEndWidth];
    BorderBottom "border-bottom" => [BorderBottomWidth, BorderBottomStyle, BorderBottomColor];
    BorderBottomRadius "border-bottom-radius" => [BorderBottomLeftRadius, BorderBottomRightRadius];
    BorderColor "border-color" => [BorderTopColor, BorderRightColor, BorderBottomColor, BorderLeftColor];
    BorderImage "border-image" => [BorderImageSource, BorderImageSlice, BorderImageWidth, BorderImageOutset, BorderImageRepeat];
    BorderInline "border-inline" => [BorderInlineStartWidth, BorderInlineEndWidth, BorderInlineStartStyle, BorderInlineEndStyle, BorderInlineStartColor, BorderInlineEndColor];
    BorderInlineColor "border-inline-color" => [BorderInlineStartColor, BorderInlineEndColor];
    BorderInlineEnd "border-inline-end" => [BorderInlineEndWidth, BorderInlineEndStyle, BorderInlineEndColor];
    BorderInlineEndRadius "border-inline-end-radius" => [BorderStartEndRadius, BorderEndEndRadius];
    BorderInlineStart "border-inline-start" => [BorderInlineStartWidth, BorderInlineStartStyle, BorderInlineStartColor];
    BorderInlineStartRadius "border-inline-start-radius" => [BorderStartStartRadius, BorderEndStartRadius];
    BorderInlineStyle "border-inline-style" => [BorderInlineStartStyle, BorderInlineEndStyle];
    BorderInlineWidth "border-inline-width" => [BorderInlineStartWidth, BorderInlineEndWidth];
    BorderLeft "border-left" => [BorderLeftWidth, BorderLeftStyle, BorderLeftColor];
    BorderLeftRadius "border-left-radius" => [BorderTopLeftRadius, BorderBottomLeftRadius];
    BorderRadius "border-radius" => [BorderTopLeftRadius, BorderTopRightRadius, BorderBottomRightRadius, BorderBottomLeftRadius];
    BorderRight "border-right" => [BorderRightWidth, BorderRightStyle, BorderRightColor];
    BorderRightRadius "border-right-radius" => [BorderTopRightRadius, BorderBottomRightRadius];
    BorderStyle "border-style" => [BorderTopStyle, BorderRightStyle, BorderBottomStyle, BorderLeftStyle];
    BorderTop "border-top" => [BorderTopWidth, BorderTopStyle, BorderTopColor];
    BorderTopRadius "border-top-radius" => [BorderTopLeftRadius, BorderTopRightRadius];
    BorderWidth "border-width" => [BorderTopWidth, BorderRightWidth, BorderBottomWidth, BorderLeftWidth];
    ColumnRule "column-rule" => [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor];
    ColumnRuleInset "column-rule-inset" => [ColumnRuleInsetCapStart, ColumnRuleInsetCapEnd, ColumnRuleInsetJunctionStart, ColumnRuleInsetJunctionEnd];
    ColumnRuleInsetCap "column-rule-inset-cap" => [ColumnRuleInsetCapStart, ColumnRuleInsetCapEnd];
    ColumnRuleInsetEnd "column-rule-inset-end" => [ColumnRuleInsetCapEnd, ColumnRuleInsetJunctionEnd];
    ColumnRuleInsetJunction "column-rule-inset-junction" => [ColumnRuleInsetJunctionStart, ColumnRuleInsetJunctionEnd];
    ColumnRuleInsetStart "column-rule-inset-start" => [ColumnRuleInsetCapStart, ColumnRuleInsetJunctionStart];
    Columns "columns" => [ColumnWidth, ColumnCount, ColumnHeight, ColumnWrap];
    ContainIntrinsicSize "contain-intrinsic-size" => [ContainIntrinsicWidth, ContainIntrinsicHeight];
    Container "container" => [ContainerName, ContainerType];
    CornerBlockEndShape "corner-block-end-shape" => [CornerEndStartShape, CornerEndEndShape];
    CornerBlockStartShape "corner-block-start-shape" => [CornerStartStartShape, CornerStartEndShape];
    CornerBottomShape "corner-bottom-shape" => [CornerBottomLeftShape, CornerBottomRightShape];
    CornerInlineEndShape "corner-inline-end-shape" => [CornerStartEndShape, CornerEndEndShape];
    CornerInlineStartShape "corner-inline-start-shape" => [CornerStartStartShape, CornerEndStartShape];
    CornerLeftShape "corner-left-shape" => [CornerTopLeftShape, CornerBottomLeftShape];
    CornerRightShape "corner-right-shape" => [CornerTopRightShape, CornerBottomRightShape];
    CornerShape "corner-shape" => [CornerTopLeftShape, CornerTopRightShape, CornerBottomRightShape, CornerBottomLeftShape];
    CornerTopShape "corner-top-shape" => [CornerTopLeftShape, CornerTopRightShape];
    Flex "flex" => [FlexGrow, FlexShrink, FlexBasis];
    FlexFlow "flex-flow" => [FlexDirection, FlexWrap];
    Font "font" => [FontStyle, FontVariantCaps, FontVariantLigatures, FontVariantNumeric, FontVariantEastAsian, FontVariantAlternates, FontSizeAdjust, FontLanguageOverride, FontKerning, FontOpticalSizing, FontFeatureSettings, FontVariationSettings, FontVariantPosition, FontVariantEmoji, FontWeight, FontWidth, FontSize, LineHeight, FontFamily];
    FontSynthesis "font-synthesis" => [FontSynthesisWeight, FontSynthesisStyle, FontSynthesisSmallCaps];
    FontVariant "font-variant" => [FontVariantLigatures, FontVariantCaps, FontVariantNumeric, FontVariantEastAsian, FontVariantAlternates, FontVariantPosition, FontVariantEmoji];
    Gap "gap" => [RowGap, ColumnGap];
    Grid "grid" => [GridTemplateRows, GridTemplateColumns, GridTemplateAreas, GridAutoFlow, GridAutoColumns, GridAutoRows];
    GridArea "grid-area" => [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    GridColumn "grid-column" => [GridColumnStart, GridColumnEnd];
    GridGap "grid-gap" => [RowGap, ColumnGap];
    GridRow "grid-row" => [GridRowStart, GridRowEnd];
    GridTemplate "grid-template" => [GridTemplateRows, GridTemplateColumns, GridTemplateAreas];
    Inset "inset" => [Top, Right, Bottom, Left];
    InsetBlock "inset-block" => [InsetBlockStart, InsetBlockEnd];
    InsetInline "inset-inline" => [InsetInlineStart, InsetInlineEnd];
    InterestDelay "interest-delay" => [InterestDelayStart, InterestDelayEnd];
    ListStyle "list-style" => [ListStylePosition, ListStyleImage, ListStyleType];
    Margin "margin" => [MarginTop, MarginRight, MarginBottom, MarginLeft];
    MarginBlock "margin-block" => [MarginBlockStart, MarginBlockEnd];
    MarginInline "margin-inline" => [MarginInlineStart, MarginInlineEnd];
    Marker "marker" => [MarkerStart, MarkerMid, MarkerEnd];
    Mask "mask" => [MaskImage, MaskPositionX, MaskPositionY, MaskSize, MaskRepeat, MaskOrigin, MaskClip, MaskComposite, MaskMode];
    MaskPosition "mask-position" => [MaskPositionX, MaskPositionY];
    Offset "offset" => [OffsetPosition, OffsetPath, OffsetDistance, OffsetRotate, OffsetAnchor];
    Outline "outline" => [OutlineWidth, OutlineStyle, OutlineColor];
    Overflow "overflow" => [OverflowX, OverflowY];
    OverscrollBehavior "overscroll-behavior" => [OverscrollBehaviorX, OverscrollBehaviorY];
    Padding "padding" => [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
    PaddingBlock "padding-block" => [PaddingBlockStart, PaddingBlockEnd];
    PaddingInline "padding-inline" => [PaddingInlineStart, PaddingInlineEnd];
    PageBreakAfter "page-break-after" => [BreakAfter];
    PageBreakBefore "page-break-before" => [BreakBefore];
    PageBreakInside "page-break-inside" => [BreakInside];
    PlaceContent "place-content" => [AlignContent, JustifyContent];
    PlaceItems "place-items" => [AlignItems, JustifyItems];
    PlaceSelf "place-self" => [AlignSelf, JustifySelf];
    PositionTry "position-try" => [PositionTryOrder, PositionTryFallbacks];
    RowRule "row-rule" => [RowRuleWidth, RowRuleStyle, RowRuleColor];
    RowRuleInset "row-rule-inset" => [RowRuleInsetCapStart, RowRuleInsetCapEnd, RowRuleInsetJunctionStart, RowRuleInsetJunctionEnd];
    RowRuleInsetCap "row-rule-inset-cap" => [RowRuleInsetCapStart, RowRuleInsetCapEnd];
    RowRuleInsetEnd "row-rule-inset-end" => [RowRuleInsetCapEnd, RowRuleInsetJunctionEnd];
    RowRuleInsetJunction "row-rule-inset-junction" => [RowRuleInsetJunctionStart, RowRuleInsetJunctionEnd];
    RowRuleInsetStart "row-rule-inset-start" => [RowRuleInsetCapStart, RowRuleInsetJunctionStart];
    Rule "rule" => [ColumnRuleWidth, ColumnRuleStyle, ColumnRuleColor, RowRuleWidth, RowRuleStyle, RowRuleColor];
    RuleBreak "rule-break" => [RowRuleBreak, ColumnRuleBreak];
    RuleColor "rule-color" => [ColumnRuleColor, RowRuleColor];
    RuleInset "rule-inset" => [RowRuleInsetCapStart, RowRuleInsetCapEnd, RowRuleInsetJunctionStart, RowRuleInsetJunctionEnd, ColumnRuleInsetCapStart, ColumnRuleInsetCapEnd, ColumnRuleInsetJunctionStart, ColumnRuleInsetJunctionEnd];
    RuleInsetCap "rule-inset-cap" => [RowRuleInsetCapStart, RowRuleInsetCapEnd, ColumnRuleInsetCapStart, ColumnRuleInsetCapEnd];
    RuleInsetEnd "rule-inset-end" => [ColumnRuleInsetCapEnd, ColumnRuleInsetJunctionEnd, RowRuleInsetCapEnd, RowRuleInsetJunctionEnd];
    RuleInsetJunction "rule-inset-junction" => [RowRuleInsetJunctionStart, RowRuleInsetJunctionEnd, ColumnRuleInsetJunctionStart, ColumnRuleInsetJunctionEnd];
    RuleInsetStart "rule-inset-start" => [ColumnRuleInsetCapStart, ColumnRuleInsetJunctionStart, RowRuleInsetCapStart, RowRuleInsetJunctionStart];
    RuleStyle "rule-style" => [ColumnRuleStyle, RowRuleStyle];
    RuleVisibilityItems "rule-visibility-items" => [ColumnRuleVisibilityItems, RowRuleVisibilityItems];
    RuleWidth "rule-width" => [ColumnRuleWidth, RowRuleWidth];
    ScrollMargin "scroll-margin" => [ScrollMarginTop, ScrollMarginRight, ScrollMarginBottom, ScrollMarginLeft];
    ScrollMarginBlock "scroll-margin-block" => [ScrollMarginBlockStart, ScrollMarginBlockEnd];
    ScrollMarginInline "scroll-margin-inline" => [ScrollMarginInlineStart, ScrollMarginInlineEnd];
    ScrollPadding "scroll-padding" => [ScrollPaddingTop, ScrollPaddingRight, ScrollPaddingBottom, ScrollPaddingLeft];
    ScrollPaddingBlock "scroll-padding-block" => [ScrollPaddingBlockStart, ScrollPaddingBlockEnd];
    ScrollPaddingInline "scroll-padding-inline" => [ScrollPaddingInlineStart, ScrollPaddingInlineEnd];
    ScrollTimeline "scroll-timeline" => [ScrollTimelineName, ScrollTimelineAxis];
    TextBox "text-box" => [TextBoxTrim, TextBoxEdge];
    TextDecoration "text-decoration" => [TextDecorationLine, TextDecorationThickness, TextDecorationStyle, TextDecorationColor];
    TextEmphasis "text-emphasis" => [TextEmphasisStyle, TextEmphasisColor];
    TextWrap "text-wrap" => [TextWrapMode, TextWrapStyle];
    TimelineTrigger "timeline-trigger" => [TimelineTriggerName, TimelineTriggerSource, TimelineTriggerActivationRangeStart, TimelineTriggerActivationRangeEnd, TimelineTriggerActiveRangeStart, TimelineTriggerActiveRangeEnd];
    TimelineTriggerActivationRange "timeline-trigger-activation-range" => [TimelineTriggerActivationRangeStart, TimelineTriggerActivationRangeEnd];
    TimelineTriggerActiveRange "timeline-trigger-active-range" => [TimelineTriggerActiveRangeStart, TimelineTriggerActiveRangeEnd];
    Transition "transition" => [TransitionProperty, TransitionDuration, TransitionTimingFunction, TransitionDelay, TransitionBehavior];
    ViewTimeline "view-timeline" => [ViewTimelineName, ViewTimelineAxis, ViewTimelineInset];
    WhiteSpace "white-space" => [WhiteSpaceCollapse, TextWrapMode];
}

/// Look up a shorthand property name.
pub fn lookup_shorthand(name: &str) -> Option<ShorthandId> {
    let trimmed = name.trim_ascii();
    let bytes = trimmed.as_bytes();
    if !(3..=40).contains(&bytes.len()) {
        return None;
    }
    if bytes[0] == b'-' {
        let mut buf = [0u8; MAX_STACK_PROPERTY_LEN];
        let lower = lower_ascii(trimmed, &mut buf)?;
        return alias_shorthand(lower);
    }
    let mut buf = [0u8; MAX_STACK_PROPERTY_LEN];
    let lower = if bytes.iter().any(|byte| byte.is_ascii_uppercase()) {
        lower_ascii(trimmed, &mut buf)?
    } else {
        trimmed
    };
    let index = packed_binary_search(SHORTHAND_NAMES, &SHORTHAND_OFFSETS, &SHORTHAND_LENS, lower)?;
    SHORTHAND_VALUES.get(index).copied()
}

/// All longhand metadata rows, in property id order.
#[cfg(test)]
pub(crate) fn property_table() -> &'static [PropertyMeta] {
    &PROPERTY_TABLE
}

/// All shorthand ids, in table order.
#[cfg(test)]
pub(crate) fn shorthand_table() -> &'static [ShorthandId] {
    &SHORTHAND_VALUES
}

/// Metadata for a longhand property id.
pub fn property_meta(id: PropertyId) -> &'static PropertyMeta {
    if id == Custom {
        return &CUSTOM_META;
    }
    PROPERTY_TABLE.get(id as usize).unwrap_or(&CUSTOM_META)
}

packed_values!(
    CSS_WIDE_NAMES,
    CSS_WIDE_OFFSETS,
    CSS_WIDE_LENS,
    CSS_WIDE_VALUES: CssWideKeyword;
    "initial" => CssWideKeyword::Initial,
    "inherit" => CssWideKeyword::Inherit,
    "unset" => CssWideKeyword::Unset,
    "revert" => CssWideKeyword::Revert,
    "revert-layer" => CssWideKeyword::RevertLayer,
    "revert-rule" => CssWideKeyword::RevertRule,
);

/// Parse a CSS-wide keyword such as initial, inherit, unset, revert, or revert-layer.
pub fn parse_css_wide(value: &str) -> Option<CssWideKeyword> {
    let trimmed = value.trim_ascii();
    // Every value is checked, and most start with another letter.
    let first = trimmed.as_bytes().first()? | 0x20;
    if !matches!(first, b'i' | b'u' | b'r') {
        return None;
    }
    let index = packed_find_ci(CSS_WIDE_NAMES, &CSS_WIDE_OFFSETS, &CSS_WIDE_LENS, trimmed)?;
    CSS_WIDE_VALUES.get(index).copied()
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
        for (index, &id) in SHORTHAND_VALUES.iter().enumerate() {
            let name = packed_get(SHORTHAND_NAMES, &SHORTHAND_OFFSETS, &SHORTHAND_LENS, index)
                .unwrap_or("");
            let upper = name.to_ascii_uppercase();
            assert_eq!(lookup_shorthand(name), Some(id));
            assert_eq!(lookup_shorthand(&upper), Some(id));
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
        assert_eq!(lookup_property("-moz-transform-style"), None);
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
        let aliases = [
            ("-webkit-margin-start", MarginInlineStart),
            ("-webkit-margin-before", MarginBlockStart),
            ("-webkit-padding-end", PaddingInlineEnd),
            ("-webkit-border-end-width", BorderInlineEndWidth),
            ("-webkit-logical-width", InlineSize),
            ("-webkit-min-logical-height", MinBlockSize),
            ("-webkit-column-count", ColumnCount),
            ("-webkit-opacity", Opacity),
            ("-webkit-writing-mode", WritingMode),
            ("-webkit-shape-outside", ShapeOutside),
            ("-webkit-perspective", Perspective),
            ("-webkit-box-decoration-break", BoxDecorationBreak),
            ("-webkit-line-break", LineBreak),
            ("-webkit-text-combine", WebkitTextCombine),
            ("-webkit-ruby-position", WebkitRubyPosition),
            ("-webkit-text-orientation", WebkitTextOrientation),
        ];
        for (name, id) in aliases {
            assert_eq!(lookup_property(name), Some(id), "{name}");
        }
        let shorthands = [
            ("-webkit-border-end", ShorthandId::BorderInlineEnd),
            ("-webkit-columns", ShorthandId::Columns),
            ("-webkit-text-emphasis", ShorthandId::TextEmphasis),
        ];
        for (name, id) in shorthands {
            assert_eq!(lookup_shorthand(name), Some(id), "{name}");
        }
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
        assert_eq!(lookup_property("vertical-align"), Some(VerticalAlign));
        assert_eq!(lookup_shorthand("vertical-align"), None);
        assert_eq!(lookup_property("line-clamp"), None);
        assert_eq!(lookup_property("-webkit-line-clamp"), Some(LineClamp));
        assert_eq!(lookup_property("-moz-box-orient"), None);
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

    #[test]
    fn prefixed_and_legacy_aliases_accept_values() {
        use crate::cascade::apply::longhand_accepts;
        let limits = crate::limits::StyleLimits::default();
        let cases: &[(&str, PropertyId, &str, &str)] = &[
            ("-webkit-appearance", Appearance, "auto", "bogus"),
            ("-webkit-line-clamp", LineClamp, "2", "bogus"),
            ("-webkit-perspective", Perspective, "10px", "bogus"),
            ("-webkit-transform", Transform, "rotate(1deg)", "bogus"),
        ];
        for &(name, id, normal, invalid) in cases {
            assert_eq!(lookup_property(name), Some(id), "{name}");
            assert!(longhand_accepts(id, normal, &limits), "{name} {normal}");
            assert!(longhand_accepts(id, "inherit", &limits), "{name}");
            assert!(longhand_accepts(id, "var(--x)", &limits), "{name}");
            assert!(!longhand_accepts(id, invalid, &limits), "{name} {invalid}");
        }
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact computed style value types, arena ids, and structural hashing helpers.

use std::hash::{Hash, Hasher};

use crate::atom::AtomId;

use super::bg_filters::{BgImage, ClipPathSpec, FilterOp, GradientStop};
use super::shadows_transforms::{BoxShadow, TextShadow, TransformOp};

/// Canonical float for structural hashing: -0.0 becomes +0.0 and NaN becomes 0.0.
pub(crate) fn canon_f32(value: f32) -> f32 {
    if value.is_nan() || value == 0.0 {
        0.0
    } else {
        value
    }
}

fn is_canonical_f32(value: f32) -> bool {
    canon_f32(value).to_bits() == value.to_bits()
}

/// Packed non-premultiplied sRGB color with 8-bit channels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgba8(pub [u8; 4]);

impl Rgba8 {
    pub const TRANSPARENT: Self = Self([0, 0, 0, 0]);
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255, 255, 255, 255]);

    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }
}

/// Canonicalization and hashing for every field stored in an interned style struct.
trait FieldOps: Clone + Sized {
    fn canon_field(&self) -> Self {
        self.clone()
    }
    fn is_canonical(&self) -> bool {
        true
    }
    fn hash_field<H: Hasher>(&self, state: &mut H);
}

macro_rules! identity_ops {
    ($($ty:ty),* $(,)?) => {
        $(
            impl FieldOps for $ty {
                fn hash_field<H: Hasher>(&self, state: &mut H) {
                    self.hash(state);
                }
            }
        )*
    };
}

identity_ops!(u8, u16, u32, i32, bool, Rgba8);

impl FieldOps for f32 {
    fn canon_field(&self) -> Self {
        canon_f32(*self)
    }
    fn is_canonical(&self) -> bool {
        is_canonical_f32(*self)
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        state.write_u32(canon_f32(*self).to_bits());
    }
}

impl<T: FieldOps> FieldOps for Option<T> {
    fn canon_field(&self) -> Self {
        self.as_ref().map(|value| value.canon_field())
    }
    fn is_canonical(&self) -> bool {
        self.as_ref().is_none_or(|value| value.is_canonical())
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        state.write_u8(u8::from(self.is_some()));
        if let Some(value) = self {
            value.hash_field(state);
        }
    }
}

impl<T: FieldOps, const N: usize> FieldOps for [T; N] {
    fn canon_field(&self) -> Self {
        std::array::from_fn(|index| self[index].canon_field())
    }
    fn is_canonical(&self) -> bool {
        self.iter().all(|item| item.is_canonical())
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        for item in self {
            item.hash_field(state);
        }
    }
}

impl<A: FieldOps, B: FieldOps> FieldOps for (A, B) {
    fn canon_field(&self) -> Self {
        (self.0.canon_field(), self.1.canon_field())
    }
    fn is_canonical(&self) -> bool {
        self.0.is_canonical() && self.1.is_canonical()
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        self.0.hash_field(state);
        self.1.hash_field(state);
    }
}

macro_rules! id_type {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
            pub struct $name(pub u32);
        )*
    };
}

id_type!(
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    CssomExtraId,
    FontFamilyId,
    GridStyleId,
    EffectsStyleId
);

impl StyleId {
    pub const INITIAL: Self = Self(0);
}

/// Interned id of a basis-dependent calc expression in the style pool.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct CalcExprId(pub u32);

/// Length with pixels, percentage, a calc sum of both, or an expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPct {
    Px(f32),
    Pct(f32),
    Calc { px: f32, pct: f32 },
    Expr(CalcExprId),
}

impl Default for LengthPct {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

fn hash_length<H: Hasher>(state: &mut H, tag: u8, px: f32, pct: f32) {
    state.write_u8(tag);
    state.write_u32(canon_f32(px).to_bits());
    state.write_u32(canon_f32(pct).to_bits());
}

impl FieldOps for LengthPct {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Px(px) => Self::Px(canon_f32(px)),
            Self::Pct(pct) => Self::Pct(canon_f32(pct)),
            Self::Calc { px, pct } => Self::Calc {
                px: canon_f32(px),
                pct: canon_f32(pct),
            },
            Self::Expr(id) => Self::Expr(id),
        }
    }
    fn is_canonical(&self) -> bool {
        match *self {
            Self::Px(px) | Self::Pct(px) => is_canonical_f32(px),
            Self::Calc { px, pct } => is_canonical_f32(px) && is_canonical_f32(pct),
            Self::Expr(_) => true,
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        let (tag, px, pct) = match self.canon_field() {
            Self::Px(px) => (0, px, 0.0),
            Self::Pct(pct) => (1, 0.0, pct),
            Self::Calc { px, pct } => (2, px, pct),
            Self::Expr(id) => {
                state.write_u8(3);
                state.write_u32(id.0);
                return;
            }
        };
        hash_length(state, tag, px, pct);
    }
}

/// Auto, length-percentage, or intrinsic sizing keyword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LengthPctAuto {
    #[default]
    Auto,
    Px(f32),
    Pct(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    Expr(CalcExprId),
    MinContent,
    MaxContent,
    FitContent,
}

impl FieldOps for LengthPctAuto {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Px(px) => Self::Px(canon_f32(px)),
            Self::Pct(pct) => Self::Pct(canon_f32(pct)),
            Self::Calc { px, pct } => Self::Calc {
                px: canon_f32(px),
                pct: canon_f32(pct),
            },
            other => other,
        }
    }
    fn is_canonical(&self) -> bool {
        match *self {
            Self::Px(px) | Self::Pct(px) => is_canonical_f32(px),
            Self::Calc { px, pct } => is_canonical_f32(px) && is_canonical_f32(pct),
            Self::Auto | Self::Expr(_) | Self::MinContent | Self::MaxContent | Self::FitContent => {
                true
            }
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        let (tag, px, pct) = match self.canon_field() {
            Self::Auto => (0, 0.0, 0.0),
            Self::Px(px) => (1, px, 0.0),
            Self::Pct(pct) => (2, 0.0, pct),
            Self::Calc { px, pct } => (3, px, pct),
            Self::Expr(id) => {
                state.write_u8(7);
                state.write_u32(id.0);
                return;
            }
            Self::MinContent => (4, 0.0, 0.0),
            Self::MaxContent => (5, 0.0, 0.0),
            Self::FitContent => (6, 0.0, 0.0),
        };
        hash_length(state, tag, px, pct);
    }
}

/// Line height: the normal keyword, a unitless multiplier, or a pixel length.
#[derive(Clone, Copy, Debug, Default)]
pub enum LineHeightValue {
    #[default]
    Normal,
    Number(f32),
    Px(f32),
}

impl LineHeightValue {
    fn hash_key(self) -> (u8, f32) {
        match self {
            Self::Normal => (0, 0.0),
            Self::Number(n) => (1, canon_f32(n)),
            Self::Px(px) => (2, canon_f32(px)),
        }
    }

    /// Resolve to pixels against the element font size, or None for normal.
    pub fn resolve_px(self, font_size: f32) -> Option<f32> {
        match self {
            Self::Normal => None,
            Self::Number(n) => Some(font_size * n),
            Self::Px(px) => Some(px),
        }
    }
}

impl PartialEq for LineHeightValue {
    fn eq(&self, other: &Self) -> bool {
        self.hash_key() == other.hash_key()
    }
}

impl Eq for LineHeightValue {}

impl Hash for LineHeightValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (tag, value) = self.hash_key();
        state.write_u8(tag);
        state.write_u32(value.to_bits());
    }
}

impl FieldOps for LineHeightValue {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Normal => Self::Normal,
            Self::Number(n) => Self::Number(canon_f32(n)),
            Self::Px(px) => Self::Px(canon_f32(px)),
        }
    }
    fn is_canonical(&self) -> bool {
        match *self {
            Self::Normal => true,
            Self::Number(n) | Self::Px(n) => is_canonical_f32(n),
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        self.hash(state);
    }
}

impl FieldOps for String {
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        self.hash(state);
    }
}

impl<T: FieldOps> FieldOps for Vec<T> {
    fn canon_field(&self) -> Self {
        self.iter().map(|item| item.canon_field()).collect()
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.len());
        for item in self {
            item.hash_field(state);
        }
    }
}

macro_rules! field_hash {
    (struct $ty:ty; $pat:pat => [$($field:ident),*]) => {
        impl FieldOps for $ty {
            fn hash_field<H: Hasher>(&self, state: &mut H) {
                let $pat = self;
                $( $field.hash_field(state); )*
            }
        }
    };
    ($ty:ty; $($pat:pat => [$($field:ident),*]),* $(,)?) => {
        impl FieldOps for $ty {
            fn hash_field<H: Hasher>(&self, state: &mut H) {
                std::mem::discriminant(self).hash(state);
                match self {
                    $($pat => { $( $field.hash_field(state); )* })*
                }
            }
        }
    };
}

field_hash!(struct GradientStop; GradientStop { color, position } => [color, position]);
field_hash!(struct BoxShadow; BoxShadow { offset_x, offset_y, blur, spread, color, inset } =>
    [offset_x, offset_y, blur, spread, color, inset]);
field_hash!(struct TextShadow; TextShadow { offset_x, offset_y, blur, color } =>
    [offset_x, offset_y, blur, color]);
field_hash!(TransformOp;
    TransformOp::Translate(x, y) => [x, y],
    TransformOp::TranslateX(v) | TransformOp::TranslateY(v) => [v],
    TransformOp::Scale(x, y) | TransformOp::Skew(x, y) => [x, y],
    TransformOp::ScaleX(v) | TransformOp::ScaleY(v) | TransformOp::Rotate(v)
        | TransformOp::SkewX(v) | TransformOp::SkewY(v) | TransformOp::Perspective(v) => [v],
    TransformOp::Matrix(m) => [m],
);
field_hash!(FilterOp;
    FilterOp::Blur(v) | FilterOp::Brightness(v) | FilterOp::Contrast(v)
        | FilterOp::Grayscale(v) | FilterOp::HueRotate(v) | FilterOp::Invert(v)
        | FilterOp::Opacity(v) | FilterOp::Saturate(v) | FilterOp::Sepia(v) => [v],
    FilterOp::DropShadow { offset_x, offset_y, blur, color } => [offset_x, offset_y, blur, color],
);
field_hash!(BgImage;
    BgImage::None => [],
    BgImage::Url(url) => [url],
    BgImage::LinearGradient { angle_deg, stops, repeating }
        | BgImage::ConicGradient { from_deg: angle_deg, stops, repeating } =>
        [angle_deg, stops, repeating],
    BgImage::RadialGradient { stops, repeating } => [stops, repeating],
);
field_hash!(ClipPathSpec;
    ClipPathSpec::None => [],
    ClipPathSpec::Inset { edges, radius } => [edges, radius],
    ClipPathSpec::Rect { edges, radius } => [edges, radius],
    ClipPathSpec::Circle { radius } => [radius],
    ClipPathSpec::Ellipse { rx, ry } => [rx, ry],
    ClipPathSpec::Polygon { points } => [points],
);

macro_rules! css_enums {
    (
        $(
            $(#[$meta:meta])*
            $name:ident default $default:ident {
                $($variant:ident => $text:literal),* $(,)?
            }
        );* $(;)?
    ) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
            #[repr(u8)]
            pub enum $name {
                $($variant),*
            }

            // Variant order is public API; keep explicit Default instead of deriving.
            #[allow(clippy::derivable_impls)]
            impl Default for $name {
                fn default() -> Self {
                    Self::$default
                }
            }

            impl $name {
                #[inline]
                pub const fn as_str(self) -> &'static str {
                    match self {
                        $(Self::$variant => $text),*
                    }
                }
            }
        )*
    };
}

css_enums! {
    DisplayMode default Inline { None => "none", Contents => "contents", Block => "block", Inline => "inline", InlineBlock => "inline-block", Flex => "flex", InlineFlex => "inline-flex", Grid => "grid", InlineGrid => "inline-grid", Table => "table", InlineTable => "inline-table", TableRowGroup => "table-row-group", TableHeaderGroup => "table-header-group", TableFooterGroup => "table-footer-group", TableRow => "table-row", TableCell => "table-cell", TableColumn => "table-column", TableColumnGroup => "table-column-group", TableCaption => "table-caption", ListItem => "list-item", FlowRoot => "flow-root", Ruby => "ruby", BlockRuby => "block ruby", RubyBase => "ruby-base", RubyBaseContainer => "ruby-base-container", RubyText => "ruby-text", RubyTextContainer => "ruby-text-container" };
    PositionKind default Static { Static => "static", Relative => "relative", Absolute => "absolute", Fixed => "fixed", Sticky => "sticky" };
    FloatSide default None { None => "none", Left => "left", Right => "right" };
    ClearSide default None { None => "none", Left => "left", Right => "right", Both => "both" };
    BoxSizing default ContentBox { ContentBox => "content-box", BorderBox => "border-box" };
    WritingMode default HorizontalTb { HorizontalTb => "horizontal-tb", VerticalRl => "vertical-rl", VerticalLr => "vertical-lr", SidewaysRl => "sideways-rl", SidewaysLr => "sideways-lr" };
    TextOrientation default Mixed { Mixed => "mixed", Upright => "upright", Sideways => "sideways" };
    Direction default Ltr { Ltr => "ltr", Rtl => "rtl" };
    OverflowMode default Visible { Visible => "visible", Hidden => "hidden", Clip => "clip", Scroll => "scroll", Auto => "auto" };
    TextAlign default Start { Start => "start", End => "end", Left => "left", Right => "right", Center => "center", Justify => "justify" };
    WhiteSpaceMode default Normal { Normal => "normal", Nowrap => "nowrap", Pre => "pre", PreWrap => "pre-wrap", PreLine => "pre-line", BreakSpaces => "break-spaces" };
    WhiteSpaceCollapse default Collapse { Collapse => "collapse", Preserve => "preserve", PreserveBreaks => "preserve-breaks", BreakSpaces => "break-spaces", PreserveSpaces => "preserve-spaces" };
    TextWrapMode default Wrap { Wrap => "wrap", Nowrap => "nowrap" };
    TextWrapStyle default Auto { Auto => "auto", Balance => "balance", Pretty => "pretty" };
    WordBreak default Normal { Normal => "normal", BreakAll => "break-all", KeepAll => "keep-all", BreakWord => "break-word" };
    OverflowWrap default Normal { Normal => "normal", BreakWord => "break-word", Anywhere => "anywhere" };
    LineBreakMode default Auto { Auto => "auto", Loose => "loose", Normal => "normal", Strict => "strict", Anywhere => "anywhere" };
    FontStyle default Normal { Normal => "normal", Italic => "italic", Oblique => "oblique" };
    GenericFamily default Serif { Serif => "serif", SansSerif => "sans-serif", Monospace => "monospace", Cursive => "cursive", Fantasy => "fantasy", SystemUi => "system-ui" };
    BorderStyle default None { None => "none", Hidden => "hidden", Dotted => "dotted", Dashed => "dashed", Solid => "solid", Double => "double", Groove => "groove", Ridge => "ridge", Inset => "inset", Outset => "outset" };
    Visibility default Visible { Visible => "visible", Hidden => "hidden", Collapse => "collapse" };
    FlexDirection default Row { Row => "row", RowReverse => "row-reverse", Column => "column", ColumnReverse => "column-reverse" };
    FlexWrap default NoWrap { NoWrap => "nowrap", Wrap => "wrap", WrapReverse => "wrap-reverse" };
    AlignValue default Normal { Auto => "auto", Normal => "normal", Stretch => "stretch", Start => "start", End => "end", FlexStart => "flex-start", FlexEnd => "flex-end", SelfStart => "self-start", SelfEnd => "self-end", Left => "left", Right => "right", Center => "center", Baseline => "baseline", LastBaseline => "last baseline", SpaceBetween => "space-between", SpaceAround => "space-around", SpaceEvenly => "space-evenly" };
    TableLayoutMode default Auto { Auto => "auto", Fixed => "fixed" };
    BorderCollapse default Separate { Separate => "separate", Collapse => "collapse" };
    CaptionSide default Top { Top => "top", Bottom => "bottom" };
    ListStyleType default Disc { None => "none", Disc => "disc", Circle => "circle", Square => "square", Decimal => "decimal", DecimalLeadingZero => "decimal-leading-zero", LowerRoman => "lower-roman", UpperRoman => "upper-roman", LowerAlpha => "lower-alpha", UpperAlpha => "upper-alpha", LowerGreek => "lower-greek", Armenian => "armenian", Georgian => "georgian", DisclosureOpen => "disclosure-open", DisclosureClosed => "disclosure-closed", Other => "other" };
    BlendMode default Normal { Normal => "normal", Multiply => "multiply", Screen => "screen", Overlay => "overlay", Darken => "darken", Lighten => "lighten", ColorDodge => "color-dodge", ColorBurn => "color-burn", HardLight => "hard-light", SoftLight => "soft-light", Difference => "difference", Exclusion => "exclusion", Hue => "hue", Saturation => "saturation", Color => "color", Luminosity => "luminosity" };
}

identity_ops!(
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    CssomExtraId,
    FontFamilyId,
    GridStyleId,
    EffectsStyleId,
    DisplayMode,
    PositionKind,
    FloatSide,
    ClearSide,
    BoxSizing,
    WritingMode,
    TextOrientation,
    Direction,
    OverflowMode,
    TextAlign,
    WhiteSpaceMode,
    WhiteSpaceCollapse,
    TextWrapMode,
    TextWrapStyle,
    WordBreak,
    OverflowWrap,
    LineBreakMode,
    FontStyle,
    GenericFamily,
    BorderStyle,
    Visibility,
    FlexDirection,
    FlexWrap,
    AlignValue,
    TableLayoutMode,
    BorderCollapse,
    CaptionSide,
    ListStyleType,
    BlendMode
);

impl WhiteSpaceCollapse {
    pub fn from_flags(flags: u32) -> Self {
        match (flags >> FLAG_WS_COLLAPSE_SHIFT) & 0b111 {
            1 => Self::Preserve,
            2 => Self::PreserveBreaks,
            3 => Self::BreakSpaces,
            4 => Self::PreserveSpaces,
            _ => Self::Collapse,
        }
    }
}

impl TextWrapMode {
    pub fn from_flags(flags: u32) -> Self {
        if flags & FLAG_WS_NOWRAP != 0 {
            Self::Nowrap
        } else {
            Self::Wrap
        }
    }
}

/// One link in a copy-on-write custom property chain.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CustomPropsEntry {
    pub parent: CustomPropsId,
    pub name: AtomId,
    pub value: Option<AtomId>,
}

/// Layout-unused CSSOM properties stored in a shared side table.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct CssomExtra {
    pub cursor: Option<String>,
    pub pointer_events: Option<String>,
    pub user_select: Option<String>,
    pub text_transform: Option<String>,
    pub object_fit: Option<String>,
    pub resize: Option<String>,
    pub content: Option<String>,
}

/// Visual effects stored in the pool's effects table.
#[derive(Clone, Debug, Default)]
pub struct EffectsStyle {
    pub box_shadows: Vec<BoxShadow>,
    pub text_shadows: Vec<TextShadow>,
    pub transforms: Vec<TransformOp>,
    pub filters: Vec<FilterOp>,
    pub background_images: Vec<BgImage>,
    pub clip_path: Option<ClipPathSpec>,
}

// Inner effects lack Eq/Hash; compare fields and hash canonical float bits.
#[allow(clippy::derivable_impls)]
impl PartialEq for EffectsStyle {
    #[cold]
    #[inline(never)]
    fn eq(&self, other: &Self) -> bool {
        self.box_shadows == other.box_shadows
            && self.text_shadows == other.text_shadows
            && self.transforms == other.transforms
            && self.filters == other.filters
            && self.background_images == other.background_images
            && self.clip_path == other.clip_path
    }
}

impl Eq for EffectsStyle {}

impl Hash for EffectsStyle {
    #[cold]
    #[inline(never)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.box_shadows.hash_field(state);
        self.text_shadows.hash_field(state);
        self.transforms.hash_field(state);
        self.filters.hash_field(state);
        self.background_images.hash_field(state);
        self.clip_path.hash_field(state);
    }
}

/// Marks a font-size that still tracks the default rather than an explicit declaration.
pub const FLAG_FONT_SIZE_DEFAULT: u32 = 1 << 15;
/// Bits 0..2 hold white-space-collapse; bit 3 is text-wrap-mode nowrap.
pub const FLAG_WS_COLLAPSE_SHIFT: u32 = 0;
pub const FLAG_WS_COLLAPSE_MASK: u32 = 0b111 << FLAG_WS_COLLAPSE_SHIFT;
pub const FLAG_WS_NOWRAP: u32 = 1 << 3;
/// Bits 4..5 hold the used color-scheme light/dark flags.
pub const FLAG_COLOR_SCHEME_SHIFT: u32 = 4;
pub const FLAG_COLOR_SCHEME_MASK: u32 = 0b11 << FLAG_COLOR_SCHEME_SHIFT;
pub const COLOR_SCHEME_LIGHT: u8 = 1;
pub const COLOR_SCHEME_DARK: u8 = 2;
/// Set while display is an authored -webkit-box or -webkit-inline-box.
pub const FLAG_WEBKIT_BOX: u32 = 1 << 6;

/// Bits copied from the parent box: the properties they encode inherit.
pub(crate) const INHERITED_FLAGS: u32 = FLAG_FONT_SIZE_DEFAULT
    | FLAG_WS_COLLAPSE_MASK
    | FLAG_WS_NOWRAP
    | FLAG_COLOR_SCHEME_MASK
    | (1 << 12)
    | (1 << 13)
    | (1 << 17)
    | (1 << 18)
    | (1 << 19)
    | (1 << 20)
    | (1 << 21)
    | (1 << 22)
    | (1 << 23)
    | (1 << 24)
    | (1 << 25)
    | (1 << 26);

/// Initial flags: default font-size, normal gaps, font kerning and ligatures.
pub(crate) const INITIAL_FLAGS: u32 =
    FLAG_FONT_SIZE_DEFAULT | (1 << 17) | (1 << 18) | (1 << 28) | (1 << 29);

macro_rules! style_struct {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($field:ident: $ty:ty = $default:expr),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $name {
            $(pub $field: $ty,)*
        }

        impl Default for $name {
            fn default() -> Self {
                Self { $($field: $default,)* }
            }
        }

        impl $name {
            pub(crate) fn canonical(self) -> Self {
                Self { $($field: self.$field.canon_field(),)* }
            }

            pub(crate) fn is_canonical(&self) -> bool {
                true $(&& self.$field.is_canonical())*
            }
        }

        impl Eq for $name {}

        impl Hash for $name {
            fn hash<H: Hasher>(&self, state: &mut H) {
                $(self.$field.hash_field(state);)*
            }
        }
    };
}

style_struct! {
    /// Compact computed style for one box, with cold values interned by id.
    ComputedBox {
        display: DisplayMode = DisplayMode::Inline, position: PositionKind = PositionKind::Static,
        float: FloatSide = FloatSide::None, clear: ClearSide = ClearSide::None,
        box_sizing: BoxSizing = BoxSizing::ContentBox,
        writing_mode: WritingMode = WritingMode::HorizontalTb,
        text_orientation: TextOrientation = TextOrientation::Mixed,
        direction: Direction = Direction::Ltr,
        width: LengthPctAuto = LengthPctAuto::Auto, height: LengthPctAuto = LengthPctAuto::Auto,
        margin: [LengthPctAuto; 4] = [LengthPctAuto::Px(0.0); 4],
        border_width: [f32; 4] = [0.0; 4],
        overflow_x: OverflowMode = OverflowMode::Visible, overflow_y: OverflowMode = OverflowMode::Visible,
        flags: u32 = INITIAL_FLAGS, font_size: f32 = 16.0,
        line_height: LineHeightValue = LineHeightValue::Normal,
        font_family: FontFamilyId = FontFamilyId(0),
        generic_family: GenericFamily = GenericFamily::Serif, font_weight: f32 = 400.0,
        font_style: FontStyle = FontStyle::Normal, text_align: TextAlign = TextAlign::Start,
        white_space: WhiteSpaceMode = WhiteSpaceMode::Normal,
        text_wrap: TextWrapStyle = TextWrapStyle::Auto,
        word_break: WordBreak = WordBreak::Normal, overflow_wrap: OverflowWrap = OverflowWrap::Normal,
        line_break: LineBreakMode = LineBreakMode::Auto,
        rare_layout: RareLayoutId = RareLayoutId(0), paint: PaintStyleId = PaintStyleId(0),
        custom_props: CustomPropsId = CustomPropsId(0),
        cssom_extra: CssomExtraId = CssomExtraId(0),
    }
}

impl ComputedBox {
    /// Resolved line height in pixels, or None for the normal keyword.
    pub fn line_height_px(&self) -> Option<f32> {
        self.line_height.resolve_px(self.font_size)
    }
}

style_struct! {
    /// Cold layout properties stored in the pool's rare table.
    RareLayout {
        padding: [LengthPct; 4] = [LengthPct::Px(0.0); 4],
        inset: [LengthPctAuto; 4] = [LengthPctAuto::Auto; 4],
        min_width: LengthPctAuto = LengthPctAuto::Auto,
        min_height: LengthPctAuto = LengthPctAuto::Auto,
        max_width: LengthPctAuto = LengthPctAuto::Auto,
        max_height: LengthPctAuto = LengthPctAuto::Auto,
        aspect_ratio: Option<f32> = None, z_index: Option<i32> = None, order: i32 = 0,
        flex_direction: FlexDirection = FlexDirection::Row, flex_wrap: FlexWrap = FlexWrap::NoWrap,
        flex_grow: f32 = 0.0, flex_shrink: f32 = 1.0,
        flex_basis: LengthPctAuto = LengthPctAuto::Auto,
        align_items: AlignValue = AlignValue::Normal, align_self: AlignValue = AlignValue::Auto,
        align_content: AlignValue = AlignValue::Normal,
        justify_content: AlignValue = AlignValue::Normal,
        justify_items: AlignValue = AlignValue::Normal, justify_self: AlignValue = AlignValue::Auto,
        row_gap: LengthPct = LengthPct::Px(0.0), column_gap: LengthPct = LengthPct::Px(0.0),
        table_layout: TableLayoutMode = TableLayoutMode::Auto,
        border_collapse: BorderCollapse = BorderCollapse::Separate,
        border_spacing: (f32, f32) = (0.0, 0.0), caption_side: CaptionSide = CaptionSide::Top,
        letter_spacing: f32 = 0.0, word_spacing: f32 = 0.0,
        text_indent: LengthPct = LengthPct::Px(0.0), tab_size: f32 = 8.0,
        list_style_type: ListStyleType = ListStyleType::Disc,
        column_count: u16 = 0, column_width: Option<f32> = None,
        orphans: u8 = 2, widows: u8 = 2, grid: GridStyleId = GridStyleId(0),
        container_type: u8 = 0, container_name: FontFamilyId = FontFamilyId(0),
        box_orient_vertical: bool = false, line_clamp: u32 = 0,
    }
}

style_struct! {
    /// Paint properties stored in the pool's paint table.
    PaintStyle {
        color: Rgba8 = Rgba8::BLACK, background_color: Rgba8 = Rgba8::TRANSPARENT,
        border_color: [Option<Rgba8>; 4] = [None; 4],
        border_style: [BorderStyle; 4] = [BorderStyle::None; 4],
        border_radius: [LengthPct; 4] = [LengthPct::Px(0.0); 4],
        opacity: f32 = 1.0, visibility: Visibility = Visibility::Visible,
        mix_blend_mode: BlendMode = BlendMode::Normal,
        outline_width: f32 = 3.0, outline_style: BorderStyle = BorderStyle::None,
        outline_color: Option<Rgba8> = None,
        outline_offset: f32 = 0.0, effects: EffectsStyleId = EffectsStyleId(0),
        text_decoration_line: u8 = 0, text_decoration_color: Option<Rgba8> = None,
    }
}

impl RareLayout {
    #[cold]
    #[inline(never)]
    pub(crate) fn inherited_projection(self) -> Self {
        Self {
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            text_indent: self.text_indent,
            tab_size: self.tab_size,
            list_style_type: self.list_style_type,
            border_collapse: self.border_collapse,
            border_spacing: self.border_spacing,
            caption_side: self.caption_side,
            orphans: self.orphans,
            widows: self.widows,
            ..Self::default()
        }
    }
}

impl PaintStyle {
    pub(crate) fn inherited_projection(self) -> Self {
        Self {
            color: self.color,
            visibility: self.visibility,
            outline_width: 0.0,
            ..Self::default()
        }
    }
}

const _: () = assert!(std::mem::size_of::<ComputedBox>() <= 192);
const _: () = assert!(std::mem::size_of::<LengthPct>() == 12);

#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<ComputedBox>() <= 168);

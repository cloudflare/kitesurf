// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-generic cascade declaration application and value resolution.

pub mod parse;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};

use crate::dom::{FontMetrics, FontRelativeMetrics, FontRequest};
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::TokenKind;

use rustc_hash::FxHashMap;

use crate::hash::{KeyedState, TextMap};
use crate::inline_vec::InlineVec;

use crate::atom::AtomId;
use crate::cascade::rule_index::{
    compile_value, contains_substitution, CascadeKey, CompiledValue, CustomNames,
};
use crate::cascade::rule_index::IndexedDecl;
use crate::computed::bg_filters::{
    parse_background_images, parse_filter_list, BgImage, GradientStop, StopPos,
};
use crate::computed::legacy_gradients::Legacy;
use crate::computed::shapes::{
    parse_clip_path, ClipPathSpec, OffsetPathValue, ShapeCommand, ShapeControl, ShapeRadius,
};
use crate::computed::grid::{self, GridStyle, TrackSize};
use crate::computed::shadows_transforms::{parse_box_shadows, parse_text_shadows, parse_transform_list};
use crate::computed::types::{clamp_length_px, clamp_zoom, finite, MAX_FONT_SIZE_PX};
use crate::computed::{
    AlignValue, BorderStyle, ComputedBox, Content as ContentValue, CornerRadius, CustomPropsId,
    DisplayMode, EffectsStyle, INITIAL_ROOT_LINE_HEIGHT, EffectsStyleId, ExtId, ExtStyle,
    FlexDirection, FloatSide, FontFamilyId, GenericFamily, GapValue, GridStyleId, LengthPct,
    LengthPctAuto, LineHeightValue, OutlineStyle as OutlineStyleValue, only_transforms, ColorRef,
    OverflowMode, PaintStyle, PositionKind, RareLayout, StyleId, StylePool,
    TabSize as TabSizeValue, TextAlign as TextAlignValue, TextOrientation,
    TextWrapMode as TextWrapModeValue, WhiteSpaceCollapse as WhiteSpaceCollapseValue,
    WhiteSpaceMode, WritingMode, COLOR_SCHEME_DARK, COLOR_SCHEME_LIGHT, FLAG_COLOR_SCHEME_MASK,
    FLAG_COLOR_SCHEME_SHIFT, FLAG_FONT_KEYWORD_MASK, FLAG_FONT_SIZE_FLOOR, FLAG_LONE_GENERIC,
    FLAG_IN_RUBY, FLAG_ORIGINAL_INLINE_LEVEL, FLAG_RESOLVED, FLAG_WEBKIT_BOX,
    FLAG_WS_COLLAPSE_MASK, FLAG_WS_COLLAPSE_SHIFT, FLAG_WS_NOWRAP, FLAG_ZOOMED, font_size_keyword,
    set_font_size_keyword,
};
use crate::cssom::property_reg::{list_items, matching_component, ComponentRef, Multiplier, SyntaxType};
use crate::cssom::{PropertyRegistration, PropertyRegistry, PropertySyntax};
use crate::limits::StyleLimits;
use crate::properties::ext;
use crate::properties::shorthand::BORDER_IMAGE_RESETS;
use crate::properties::{
    expand_shorthand, parse_css_wide, property_meta, resolve_logical_property, CssWideKeyword,
    ExpandedDecl, PropertyId, ShorthandId, ValueGrammar, PROPERTY_ID_COUNT,
};
use crate::values::var::{
    collect_var_references, substitute_into_with_limit, substitute_with_limit,
    try_borrow_simple_var, Sources,
};
use crate::values::EvalContext;

macro_rules! assign_some {
    ($slot:expr, $value:expr) => {
        match $value {
            Some(value) => {
                $slot = value;
                true
            }
            None => false,
        }
    };
}

/// Write only when the value differs, avoiding a cold-struct copy on no-ops.
macro_rules! set_cold {
    ($s:expr, $pool:expr, $ref:ident, $mut:ident, $field:ident, $v:expr) => {{
        let v = $v;
        if $s.$ref($pool).$field != v {
            $s.$mut($pool).$field = v;
        }
        true
    }};
    ($s:expr, $pool:expr, $ref:ident, $mut:ident, $field:ident[$i:expr], $v:expr) => {{
        let v = $v;
        if $s.$ref($pool).$field[$i] != v {
            $s.$mut($pool).$field[$i] = v;
        }
        true
    }};
}

macro_rules! set_rare {
    ($s:expr, $pool:expr, $field:ident $( [ $i:expr ] )?, $v:expr) => {
        set_cold!($s, $pool, rare_ref, rare_mut, $field $( [ $i ] )?, $v)
    };
}

macro_rules! set_paint {
    ($s:expr, $pool:expr, $field:ident $( [ $i:expr ] )?, $v:expr) => {
        set_cold!($s, $pool, paint_ref, paint_mut, $field $( [ $i ] )?, $v)
    };
}

macro_rules! set_grid {
    ($s:expr, $pool:expr, $field:ident, $v:expr) => {
        set_cold!($s, $pool, grid_ref, grid_mut, $field, $v)
    };
}

/// Element attributes readable by attr() during one element's style pass.
pub trait ElementAttrs {
    /// Value of the lowercase attribute `name`, when the element carries it.
    fn get(&self, name: &str) -> Option<&str>;
}
#[derive(Clone, Copy)]
pub struct ResolveEnv<'a> {
    /// The element is the document root, so its `rlh` starts from the initial line height.
    pub is_root: bool,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub container_width: f32,
    pub container_height: f32,
    pub sibling_index: u32,
    pub sibling_count: u32,
    pub element_id: u32,
    pub dark_mode: bool,
    pub root_font_size: f32,
    pub ch_ratio: f32,
    pub ex_ratio: f32,
    pub ic_ratio: f32,
    pub cap_ratio: f32,
    pub fonts: &'a dyn FontMetrics,
    /// Some declaration in this document or element uses a font-relative unit.
    pub font_relative: bool,
    /// Ratios of the root element's font, filled once when the root is resolved.
    pub root_metrics: FontRelativeMetrics,
}

/// Resolution inputs that travel together for one value.
#[derive(Clone, Copy)]
pub(crate) struct ValueCtx<'a> {
    pub eval: EvalContext,
    pub env: ResolveEnv<'a>,
    pub limits: &'a StyleLimits,
}

impl<'a> ValueCtx<'a> {
    /// Syntax checks accept every valid value regardless of element metrics.
    fn syntax(limits: &'a StyleLimits) -> Self {
        static FONTS: crate::dom::DefaultFontMetrics = crate::dom::DefaultFontMetrics;
        let env = super::resolve_env(&crate::dom::DefaultMediaEnv::default(), &FONTS);
        Self {
            eval: EvalContext::default(),
            env,
            limits,
        }
    }
}

/// One candidate declaration with its computed cascade sort key.
#[derive(Clone, Copy, Debug)]
pub struct WinnerDecl<'a> {
    pub key: CascadeKey,
    pub property: PropertyId,
    /// Custom property name id, meaningful when the property is `Custom`.
    pub custom_id: u32,
    pub value: &'a str,
    pub pending_shorthand: Option<ShorthandId>,
    pub compiled: CompiledValue,
    /// Whether `value` calls var(), env() or attr().
    pub has_substitution: bool,
}

/// One sort entry: cascade key plus a handle to the declaration behind it.
#[derive(Clone, Copy)]
pub struct WinnerEntry {
    pub key: CascadeKey,
    pub compiled: CompiledValue,
    /// Arena tag in the top two bits, index in the rest; see [`src_handle`].
    pub src: u32,
    pub property: PropertyId,
    pub border_image_reset: bool,
}

/// [`WinnerEntry::src`] arena tags; the low 30 bits hold the declaration index.
pub const SRC_EAGER: u32 = 0;
pub const SRC_LAZY: u32 = 1 << 30;
pub const SRC_HINT: u32 = 2 << 30;
pub const SRC_INLINE: u32 = 3 << 30;
const SRC_INDEX_MASK: u32 = (1 << 30) - 1;

pub const fn src_handle(kind: u32, index: u32) -> u32 {
    // 2^30 stored declarations exceed the 4 GiB a wasm32 module can address.
    debug_assert!(index <= SRC_INDEX_MASK);
    kind | (index & SRC_INDEX_MASK)
}

/// The declaration arenas a [`WinnerEntry::src`] selects from.
pub struct WinnerSources<'a> {
    pub eager: &'a [IndexedDecl],
    pub lazy: &'a [IndexedDecl],
    pub hints: &'a [(PropertyId, String)],
    pub inline: &'a [IndexedDecl],
    pub eager_arena: &'a str,
    pub lazy_arena: &'a str,
    pub inline_arena: &'a str,
    pub attrs: &'a dyn ElementAttrs,
    /// The index or the inline style calls attr(), so attr() checks can fire.
    pub has_attr: bool,
}

impl<'a> WinnerSources<'a> {
    /// Rebuild the declaration view behind a winner entry.
    pub fn decl(&self, entry: WinnerEntry) -> Option<WinnerDecl<'a>> {
        let index = (entry.src & SRC_INDEX_MASK) as usize;
        let (custom_id, value, pending_shorthand, has_substitution) =
            match entry.src & !SRC_INDEX_MASK {
                SRC_HINT => {
                    let (property, value) = self.hints.get(index)?;
                    let alias = parse::hint_alias(*property);
                    let substitutes = crate::values::var::contains_call(value);
                    (alias, value.as_str(), None, substitutes)
                }
                kind => {
                    let (decl, arena) = match kind {
                        SRC_LAZY => (self.lazy.get(index)?, self.lazy_arena),
                        SRC_INLINE => (self.inline.get(index)?, self.inline_arena),
                        _ => (self.eager.get(index)?, self.eager_arena),
                    };
                    let value = decl.value.get(arena)?;
                    (
                        decl.custom_id,
                        value,
                        decl.pending_shorthand,
                        matches!(decl.compiled, CompiledValue::Raw),
                    )
                }
            };
        Some(WinnerDecl {
            key: entry.key,
            property: entry.property,
            custom_id,
            value,
            pending_shorthand,
            compiled: entry.compiled,
            has_substitution,
        })
    }
}

#[derive(Clone, Copy)]
struct WinnerSet<'w, 'a> {
    entries: &'w [WinnerEntry],
    sources: &'w WinnerSources<'a>,
}

/// Source-text cache of interned font families for one pass's pool; bounded.
const FONT_FAMILY_CACHE_MAX: usize = 32;
/// Long enough for the usual system font list with emoji fonts, about 190 bytes.
const FONT_FAMILY_KEY_MAX: usize = 256;

#[derive(Default)]
pub(crate) struct ColdApplyState {
    rare: Option<RareLayout>,
    paint: Option<PaintStyle>,
    grid: Option<GridStyle>,
    effects: Option<EffectsStyle>,
    ext: Option<Vec<(PropertyId, ext::ExtValue)>>,
    touched: bool,
    var_buf: String,
    font_families: TextMap<String, (FontFamilyId, GenericFamily, bool)>,
    custom_seen_epochs: Vec<u32>,
    custom_seen_epoch: u32,
}

impl ColdApplyState {
    pub(crate) fn clear(&mut self) {
        if !self.is_touched() {
            return;
        }
        self.rare = None;
        self.paint = None;
        self.grid = None;
        self.effects = None;
        self.ext = None;
        self.touched = false;
    }

    pub(crate) fn is_touched(&self) -> bool {
        self.touched
    }

    fn begin_custom_seen(&mut self) -> u32 {
        self.custom_seen_epoch = self.custom_seen_epoch.wrapping_add(1);
        if self.custom_seen_epoch == 0 {
            self.custom_seen_epochs.clear();
            self.custom_seen_epoch = 1;
        }
        self.custom_seen_epoch
    }

    fn custom_seen(&self, atom: AtomId, epoch: u32) -> bool {
        self.custom_seen_epochs.get(atom.as_u32() as usize) == Some(&epoch)
    }

    fn mark_custom_seen(&mut self, atom: AtomId, epoch: u32) {
        let index = atom.as_u32() as usize;
        if self.custom_seen_epochs.len() <= index {
            self.custom_seen_epochs.resize(index + 1, 0);
        }
        if let Some(slot) = self.custom_seen_epochs.get_mut(index) {
            *slot = epoch;
        }
    }
}

/// Font-relative units used by one declaration value.
#[derive(Clone, Copy, Default)]
struct FontUnits {
    element: bool,
    root: bool,
    lh: bool,
}

impl FontUnits {
    fn merge(&mut self, other: Self) {
        self.element |= other.element;
        self.root |= other.root;
        self.lh |= other.lh;
    }
}

fn is_font_unit(unit: &str, units: &mut FontUnits) {
    if unit.eq_ignore_ascii_case("lh") {
        units.element = true;
        units.lh = true;
    } else if unit.eq_ignore_ascii_case("ch")
        || unit.eq_ignore_ascii_case("ex")
        || unit.eq_ignore_ascii_case("cap")
        || unit.eq_ignore_ascii_case("ic")
    {
        units.element = true;
    } else if unit.eq_ignore_ascii_case("rch")
        || unit.eq_ignore_ascii_case("rex")
        || unit.eq_ignore_ascii_case("rcap")
        || unit.eq_ignore_ascii_case("ric")
        || unit.eq_ignore_ascii_case("rlh")
    {
        units.root = true;
    }
}

/// Finds the font-relative units a declaration value uses.
fn scan_font_units(text: &str, limits: &StyleLimits) -> FontUnits {
    let mut units = FontUnits::default();
    if !crate::cascade::contains_font_relative_unit(text) {
        return units;
    }
    with_tokens(text, limits, |tokens| {
        for token in tokens {
            if let TokenKind::Dimension {
                unit_start,
                unit_end,
                ..
            } = token.kind
            {
                if let Some(unit) = text.get(unit_start as usize..unit_end as usize) {
                    is_font_unit(unit, &mut units);
                }
            }
        }
    });
    units
}

/// Metrics of one computed box's first available font.
pub(crate) fn box_metrics(
    fonts: &dyn FontMetrics,
    pool: &StylePool,
    boxed: &ComputedBox,
) -> FontRelativeMetrics {
    let stored = pool.font_families(boxed.font_family);
    let mut families: Vec<&str> = stored.iter().map(String::as_str).collect();
    if families.is_empty() {
        families.push(boxed.generic_family.as_str());
    }
    fonts.relative_metrics(FontRequest {
        families: &families,
        size: boxed.font_size,
        weight: boxed.font_weight,
        stretch: 100.0,
        style: boxed.font_style,
        writing_mode: boxed.writing_mode,
    })
}

/// Provider and root metrics shared by every declaration of one element.
#[derive(Clone, Copy)]
struct MetricsCtx<'s> {
    fonts: &'s dyn FontMetrics,
    used: &'s Cell<bool>,
}

struct ApplyState<'s> {
    parent: StyleId,
    parent_facts: ParentFacts,
    box_style: ComputedBox,
    cold: &'s mut ColdApplyState,
    metrics: Option<MetricsCtx<'s>>,
    specified_border_w: [f32; 4],
    specified_outline_w: f32,
    bg_is_current: bool,
    root_line_height: f32,
    is_root: bool,
    keyword_font_size: bool,
    specified_zoom: f32,
    effective_zoom: f32,
    early_seen: u8,
    /// The element's own `color`, for nested `currentcolor` expressions.
    current_color: ColorRef,
    /// True once a `color` winner has been applied to this element.
    color_settled: bool,
}

impl<'s> ApplyState<'s> {
    fn new(
        parent: StyleId,
        parent_facts: ParentFacts,
        pool: &StylePool,
        cold: &'s mut ColdApplyState,
    ) -> Self {
        let box_style = pool.inherit_from(parent);
        let parent_paint = pool.paint(pool.get(parent).paint);
        let current_color = parent_paint.color;
        cold.clear();
        if parent_paint.effects.0 != 0 {
            let parent_shadows = &pool.effects(parent_paint.effects).text_shadows;
            if !parent_shadows.is_empty() {
                cold.effects = Some(EffectsStyle {
                    text_shadows: parent_shadows.clone(),
                    ..EffectsStyle::default()
                });
                cold.touched = true;
            }
        }
        let effective_zoom = if box_style.flags & FLAG_ZOOMED != 0 {
            pool.rare_layout(box_style.rare_layout).effective_zoom
        } else {
            1.0
        };
        Self {
            parent,
            parent_facts,
            box_style,
            cold,
            metrics: None,
            specified_border_w: [3.0 * effective_zoom; 4],
            specified_outline_w: 3.0 * effective_zoom,
            bg_is_current: false,
            root_line_height: pool.root_line_height,
            is_root: false,
            keyword_font_size: false,
            specified_zoom: 1.0,
            effective_zoom,
            early_seen: 0,
            current_color,
            color_settled: false,
        }
    }

    /// Record an authored zoom and the effective zoom it produces.
    fn set_zoom(&mut self, specified: f32, pool: &StylePool) {
        let effective = clamp_zoom(finite(self.effective_zoom * specified));
        self.specified_zoom = specified;
        self.effective_zoom = effective;
        if specified != 1.0 {
            for width in &mut self.specified_border_w {
                *width *= specified;
            }
            self.specified_outline_w *= specified;
        }
        if specified == 1.0 && effective == 1.0 {
            self.box_style.flags &= !FLAG_ZOOMED;
            return;
        }
        self.box_style.flags |= FLAG_ZOOMED;
        let rare = self.rare_mut(pool);
        rare.zoom = specified;
        rare.effective_zoom = effective;
    }

    /// Caps the size before zoom only, so that a zoomed-out child still inherits all of it.
    /// `used_font_size` caps the zoomed size.
    fn set_font_size(&mut self, px: f32) {
        self.box_style.font_size = px.min(MAX_FONT_SIZE_PX * self.effective_zoom);
    }

    /// Inherited font-size follows the child's specified zoom before other lengths resolve.
    fn rescale_inherited_font_size(&mut self) {
        if self.specified_zoom == 1.0 {
            return;
        }
        self.set_font_size(self.box_style.font_size * self.specified_zoom);
    }

    #[inline(always)]
    fn cold_mut(&mut self) -> &mut ColdApplyState {
        self.cold.touched = true;
        self.cold
    }

    fn with_metrics(mut self, metrics: MetricsCtx<'s>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Metrics of one box's first available font, marking the provider as called.
    fn metrics_for(&self, pool: &StylePool, boxed: &ComputedBox) -> FontRelativeMetrics {
        let Some(metrics) = self.metrics else {
            return FontRelativeMetrics::default();
        };
        metrics.used.set(true);
        box_metrics(metrics.fonts, pool, boxed)
    }

    /// Fills `env` unit ratios from the declaration's units and returns its line ratio.
    fn fill_metrics(
        &self,
        env: &mut ResolveEnv<'_>,
        pool: &StylePool,
        units: FontUnits,
        parent_font: bool,
    ) -> f32 {
        if !units.element && !units.root {
            return 1.2;
        }
        let m = if units.root {
            env.root_metrics
        } else if parent_font {
            self.metrics_for(pool, self.parent_box(pool))
        } else {
            self.metrics_for(pool, &self.box_style)
        };
        env.ch_ratio = m.ch;
        env.ex_ratio = m.ex;
        env.ic_ratio = m.ic;
        env.cap_ratio = m.cap;
        if units.lh {
            m.line_height
        } else {
            1.2
        }
    }

    fn parent_box<'a>(&self, pool: &'a StylePool) -> &'a ComputedBox {
        pool.get(self.parent)
    }

    fn parent_font_size(&self, pool: &StylePool) -> f32 {
        self.parent_box(pool).font_size
    }

    fn parent_paint<'a>(&self, pool: &'a StylePool) -> &'a PaintStyle {
        pool.paint(self.parent_box(pool).paint)
    }

    #[inline(never)]
    fn rare_mut(&mut self, pool: &StylePool) -> &mut RareLayout {
        let id = self.box_style.rare_layout;
        self.cold_mut()
            .rare
            .get_or_insert_with(|| *pool.rare_layout(id))
    }

    fn paint_ref<'a>(&'a self, pool: &'a StylePool) -> &'a PaintStyle {
        match self.cold.paint.as_ref() {
            Some(paint) => paint,
            None => pool.paint(self.box_style.paint),
        }
    }

    fn rare_ref<'a>(&'a self, pool: &'a StylePool) -> &'a RareLayout {
        match self.cold.rare.as_ref() {
            Some(rare) => rare,
            None => pool.rare_layout(self.box_style.rare_layout),
        }
    }

    fn effects_ref<'a>(&'a self, pool: &'a StylePool) -> &'a EffectsStyle {
        match self.cold.effects.as_ref() {
            Some(effects) => effects,
            None => pool.effects(self.paint_ref(pool).effects),
        }
    }

    #[inline(never)]
    fn paint_mut(&mut self, pool: &StylePool) -> &mut PaintStyle {
        let id = self.box_style.paint;
        self.cold_mut().paint.get_or_insert_with(|| *pool.paint(id))
    }

    fn rare_grid_id(&self, pool: &StylePool) -> GridStyleId {
        match self.cold.rare.as_ref() {
            Some(rare) => rare.grid,
            None => pool.rare_layout(self.box_style.rare_layout).grid,
        }
    }

    fn paint_effects_id(&self, pool: &StylePool) -> EffectsStyleId {
        match self.cold.paint.as_ref() {
            Some(paint) => paint.effects,
            None => pool.paint(self.box_style.paint).effects,
        }
    }

    fn grid_ref<'a>(&'a self, pool: &'a StylePool) -> &'a GridStyle {
        match self.cold.grid.as_ref() {
            Some(grid) => grid,
            None => pool.grid(self.rare_grid_id(pool)),
        }
    }

    #[inline(never)]
    fn grid_mut(&mut self, pool: &StylePool) -> &mut GridStyle {
        let id = self.rare_grid_id(pool);
        self.cold_mut()
            .grid
            .get_or_insert_with(|| pool.grid(id).clone())
    }

    #[inline(never)]
    fn effects_mut(&mut self, pool: &StylePool) -> &mut EffectsStyle {
        let id = self.paint_effects_id(pool);
        self.cold_mut()
            .effects
            .get_or_insert_with(|| pool.effects(id).clone())
    }

    fn ext_mut(&mut self, pool: &StylePool) -> &mut Vec<(PropertyId, ext::ExtValue)> {
        let id = self.box_style.ext;
        self.cold_mut()
            .ext
            .get_or_insert_with(|| pool.ext_style(id).0.to_vec())
    }

    fn current_ext(&self, prop: PropertyId, pool: &StylePool) -> Option<ext::ExtValue> {
        let Some(rows) = self.cold.ext.as_ref() else {
            return pool.ext_value(self.box_style.ext, prop).cloned();
        };
        let index = rows.binary_search_by_key(&prop, |(id, _)| *id).ok()?;
        rows.get(index).map(|entry| entry.1.clone())
    }

    fn set_ext(&mut self, prop: PropertyId, value: ext::ExtValue, pool: &StylePool) {
        // An explicit `app-region: none` computes to `no-drag`, so its row must stay.
        if prop != PropertyId::AppRegion
            && ext::initial_value(pool, prop).is_some_and(|initial| initial == value)
        {
            self.clear_ext(prop, pool);
            return;
        }
        self.store_ext(prop, value, pool);
    }

    fn copy_ext(&mut self, prop: PropertyId, value: Option<ext::ExtValue>, pool: &StylePool) {
        match value {
            Some(value) => self.store_ext(prop, value, pool),
            None => self.clear_ext(prop, pool),
        }
    }

    fn store_ext(&mut self, prop: PropertyId, value: ext::ExtValue, pool: &StylePool) {
        let rows = self.ext_mut(pool);
        match rows.binary_search_by_key(&prop, |(id, _)| *id) {
            Ok(index) => rows[index].1 = value,
            Err(index) => rows.insert(index, (prop, value)),
        }
    }

    /// Reset an Ext longhand to its initial value, which is stored as a missing row.
    fn clear_ext(&mut self, prop: PropertyId, pool: &StylePool) {
        if self.cold.ext.is_none() && pool.ext_value(self.box_style.ext, prop).is_none() {
            return;
        }
        let rows = self.ext_mut(pool);
        if let Ok(index) = rows.binary_search_by_key(&prop, |(id, _)| *id) {
            rows.remove(index);
        }
    }

    fn adjust_webkit_box(&mut self, pool: &StylePool) {
        if self.box_style.flags & FLAG_WEBKIT_BOX == 0 {
            return;
        }
        let rare = match self.cold.rare.as_ref() {
            Some(rare) => *rare,
            None => *pool.rare_layout(self.box_style.rare_layout),
        };
        let inline = match self.box_style.display {
            DisplayMode::Flex => false,
            DisplayMode::InlineFlex => true,
            _ => return,
        };
        if rare.box_orient_vertical && rare.line_clamp != 0 {
            self.box_style.display = if inline {
                DisplayMode::InlineBlock
            } else {
                DisplayMode::FlowRoot
            };
            self.box_style.flags &= !FLAG_WEBKIT_BOX;
            return;
        }
        let direction = if rare.box_orient_vertical {
            FlexDirection::Column
        } else {
            FlexDirection::Row
        };
        if rare.flex_direction != direction {
            self.rare_mut(pool).flex_direction = direction;
        }
    }

    fn effective_env<'e>(&self, mut env: ResolveEnv<'e>) -> ResolveEnv<'e> {
        let bits = (self.box_style.flags & FLAG_COLOR_SCHEME_MASK) >> FLAG_COLOR_SCHEME_SHIFT;
        let light = bits & u32::from(COLOR_SCHEME_LIGHT) != 0;
        let dark = bits & u32::from(COLOR_SCHEME_DARK) != 0;
        let used_dark = if dark != light {
            dark
        } else {
            dark && env.dark_mode
        };
        env.dark_mode = used_dark;
        env
    }

    fn value_ctx<'a>(
        &self,
        font_size: f32,
        env: ResolveEnv<'a>,
        limits: &'a StyleLimits,
        prop: PropertyId,
        line_ratio: f32,
    ) -> ValueCtx<'a> {
        let mut eval = self.eval_ctx(font_size, env, line_ratio);
        eval.random_property = prop as u32;
        ValueCtx { eval, env, limits }
    }

    fn eval_ctx(&self, font_size: f32, env: ResolveEnv<'_>, line_ratio: f32) -> EvalContext {
        EvalContext {
            font_size,
            root_font_size: env.root_font_size,
            root_line_height: self.root_line_height,
            viewport_width: env.viewport_width,
            viewport_height: env.viewport_height,
            container_width: env.container_width,
            container_height: env.container_height,
            writing_mode: self.box_style.writing_mode,
            sibling_index: env.sibling_index,
            sibling_count: env.sibling_count,
            element_id: env.element_id,
            random_property: 0,
            line_height: self
                .box_style
                .line_height_px(self.effective_zoom)
                .unwrap_or(self.box_style.used_font_size(self.effective_zoom) * line_ratio),
            ch_ratio: env.ch_ratio,
            ex_ratio: env.ex_ratio,
            ic_ratio: env.ic_ratio,
            cap_ratio: env.cap_ratio,
            zoom: self.effective_zoom,
            current_color: self.current_color,
        }
    }

    fn eval_ctx_parent_line(
        &self,
        font_size: f32,
        env: ResolveEnv<'_>,
        pool: &StylePool,
        line_ratio: f32,
    ) -> EvalContext {
        let parent = self.parent_box(pool);
        let parent_zoom = pool.effective_zoom(self.parent);
        let line_height = zoomed(
            parent
                .line_height_px(parent_zoom)
                .unwrap_or(parent.used_font_size(parent_zoom) * line_ratio),
            self.specified_zoom,
        );
        let mut ctx = self.eval_ctx(font_size, env, line_ratio);
        ctx.line_height = line_height;
        ctx
    }

    /// `visible` becomes `auto` beside a scrolling axis, while `clip` stays `clip`.
    fn pair_overflow_axes(&mut self) {
        use OverflowMode::*;
        let (x, y) = (self.box_style.overflow_x, self.box_style.overflow_y);
        let scrolls = |mode: OverflowMode| matches!(mode, Hidden | Scroll | Auto);
        if x == Visible && scrolls(y) {
            self.box_style.overflow_x = Auto;
        }
        if y == Visible && scrolls(x) {
            self.box_style.overflow_y = Auto;
        }
    }

    #[inline(never)]
    fn intern_cold_prefix(&mut self, pool: &mut StylePool) {
        let grid = self.cold.grid.take();
        if let Some(grid) = grid {
            let id = pool.intern_grid(grid);
            if self.rare_grid_id(pool) != id {
                self.rare_mut(pool).grid = id;
            }
        }
        let effects = self.cold.effects.take();
        if let Some(effects) = effects {
            let id = pool.intern_effects(effects);
            if self.paint_effects_id(pool) != id {
                self.paint_mut(pool).effects = id;
            }
        }
        let ext = self.cold.ext.take();
        if let Some(rows) = ext {
            self.box_style.ext = pool.intern_ext(ExtStyle(rows.into_boxed_slice()));
        }
    }

    #[inline(never)]
    fn intern_cold_tail(&mut self, pool: &mut StylePool) {
        let rare = self.cold.rare.take();
        if let Some(rare) = rare {
            self.box_style.rare_layout = pool.intern_rare_layout(rare);
        }
        let paint = self.cold.paint.take();
        if let Some(paint) = paint {
            self.box_style.paint = pool.intern_paint(paint);
        }
        self.cold.touched = false;
    }

    #[inline(never)]
    fn finish(&mut self, pool: &mut StylePool) -> StyleId {
        self.box_style.flags |= FLAG_RESOLVED;
        self.box_style.white_space = white_space_mode(
            WhiteSpaceCollapseValue::from_flags(self.box_style.flags),
            TextWrapModeValue::from_flags(self.box_style.flags),
        );
        self.pair_overflow_axes();
        let touched = self.cold.is_touched();
        if touched {
            self.intern_cold_prefix(pool);
        }
        let out_of_flow = matches!(
            self.box_style.position,
            PositionKind::Absolute | PositionKind::Fixed
        );
        // Absolute and fixed boxes ignore float regardless of declaration order.
        if out_of_flow {
            self.box_style.float = FloatSide::None;
        }
        let abs_or_float = out_of_flow || self.box_style.float != FloatSide::None;
        // A flex or grid item has no inline position to keep.
        if out_of_flow
            && !self.parent_facts.is_flex_grid()
            && is_inline_level(self.box_style.display)
        {
            self.box_style.flags |= FLAG_ORIGINAL_INLINE_LEVEL;
        }
        let blockified = blockify_display(self.box_style.display);
        if blockified != self.box_style.display
            && (abs_or_float || self.parent_facts.is_flex_grid())
        {
            self.box_style.display = blockified;
        }
        if self.parent_facts.is_ruby() && !out_of_flow {
            self.box_style.flags |= FLAG_IN_RUBY;
            self.box_style.float = FloatSide::None;
            self.box_style.display = ruby_child_display(self.box_style.display);
        }
        if self.is_root {
            self.box_style.display = if self.box_style.display == DisplayMode::Contents {
                DisplayMode::Block
            } else {
                blockify_display(self.box_style.display)
            };
        }
        if inherits_parent_writing_mode(self.box_style.display) {
            self.box_style.writing_mode = self.parent_facts.writing_mode();
            self.box_style.text_orientation = self.parent_facts.text_orientation();
        }
        self.adjust_webkit_box(pool);
        if self.box_style.paint.0 != 0 || touched {
            let (border_none, outline_width) = {
                let paint = self.paint_ref(pool);
                let border_none = [
                    matches!(
                        paint.border_style[0],
                        BorderStyle::None | BorderStyle::Hidden
                    ),
                    matches!(
                        paint.border_style[1],
                        BorderStyle::None | BorderStyle::Hidden
                    ),
                    matches!(
                        paint.border_style[2],
                        BorderStyle::None | BorderStyle::Hidden
                    ),
                    matches!(
                        paint.border_style[3],
                        BorderStyle::None | BorderStyle::Hidden
                    ),
                ];
                (border_none, paint.outline_width)
            };
            let specified_w = self.specified_border_w;
            let widths = self.box_style.border_width.iter_mut();
            for ((width, &is_none), &specified) in
                widths.zip(border_none.iter()).zip(specified_w.iter())
            {
                *width = if is_none {
                    0.0
                } else {
                    snap_border_width(specified)
                };
            }
            let new_outline = snap_border_width(self.specified_outline_w);
            if (outline_width - new_outline).abs() > f32::EPSILON {
                self.paint_mut(pool).outline_width = new_outline;
            }
        } else {
            // The initial paint already carries the medium outline width, so
            // untouched elements skip cloning and interning PaintStyle here.
            let new_outline = snap_border_width(self.specified_outline_w);
            if pool.paint(self.box_style.paint).outline_width != new_outline {
                self.paint_mut(pool).outline_width = new_outline;
            }
        }
        if self.bg_is_current {
            let color = self.paint_ref(pool).color;
            if self.paint_ref(pool).background_color != color {
                self.paint_mut(pool).background_color = color;
            }
        }
        if self.cold.is_touched() {
            self.intern_cold_tail(pool);
        }
        if self.is_root {
            self.sync_root_line_height(pool);
            pool.root_line_height = self.root_line_height;
        }
        pool.intern_box_ref(&self.box_style)
    }

    /// What `rem` means in every property of the root element except its font-size.
    fn own_root_font_size(&self) -> f32 {
        crate::cascade::unzoom_root(self.box_style.font_size, self.effective_zoom)
    }

    /// Refreshes the root line-height basis after the root's own early properties apply.
    fn sync_root_line_height(&mut self, pool: &StylePool) {
        let ratio =
            if self.metrics.is_some() && self.box_style.line_height == LineHeightValue::Normal {
                self.metrics_for(pool, &self.box_style).line_height
            } else {
                1.2
            };
        let line_height = self
            .box_style
            .line_height_px(self.effective_zoom)
            .unwrap_or(self.box_style.used_font_size(self.effective_zoom) * ratio);
        self.root_line_height = if self.effective_zoom == 1.0 {
            line_height
        } else {
            line_height / self.effective_zoom
        };
    }
}

/// A declaration text compared by address: all longhands of one shorthand share it.
#[derive(Clone, Copy)]
struct SharedText<'a>(&'a str);

impl PartialEq for SharedText<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for SharedText<'_> {}

impl std::hash::Hash for SharedText<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self.0.as_ptr(), state);
    }
}

type ShorthandCache<'a> = TextMap<(ShorthandId, SharedText<'a>), Option<Vec<ExpandedDecl>>>;

struct ApplyScratch<'a> {
    cache: Option<ShorthandCache<'a>>,
    buf: String,
}

/// Apply declarations reusing one caller-owned cold buffer across elements.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_declarations_with_scratch<'a, 'e: 'a>(
    parent: StyleId,
    parent_facts: ParentFacts,
    winners: &mut [WinnerEntry],
    sources: &WinnerSources<'a>,
    env: ResolveEnv<'e>,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
    cold_scratch: &'a mut ColdApplyState,
    names: CustomNames<'a>,
    atoms: &mut CustomAtoms,
    used: &'a Cell<bool>,
) -> StyleId {
    let mut scratch: ApplyScratch<'a> = ApplyScratch {
        cache: None,
        buf: std::mem::take(&mut cold_scratch.var_buf),
    };
    let mut state = ApplyState::new(parent, parent_facts, pool, cold_scratch);
    if env.font_relative {
        state = state.with_metrics(MetricsCtx {
            fonts: env.fonts,
            used,
        });
    }
    if env.is_root {
        state.is_root = true;
        state.root_line_height = INITIAL_ROOT_LINE_HEIGHT;
    }
    let style = apply_with_state(
        &mut state,
        winners,
        sources,
        env,
        limits,
        registry,
        pool,
        &mut scratch,
        names,
        atoms,
    );
    cold_scratch.var_buf = scratch.buf;
    style
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn apply_with_state<'a>(
    state: &mut ApplyState<'_>,
    winners: &mut [WinnerEntry],
    sources: &WinnerSources<'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
    names: CustomNames<'a>,
    atoms: &mut CustomAtoms,
) -> StyleId {
    let parent = state.parent;
    if winners.is_empty()
        && registry.is_empty()
        && font_size_keyword(state.box_style.flags).is_none()
    {
        return state.finish(pool);
    }
    let mut early_indices: EarlyIndices = InlineVec::new();
    let (has_custom_winner, sorted, has_component) = scan_winners(winners, &mut early_indices);
    let has_early = !early_indices.is_empty();
    if !sorted {
        sort_winners(winners);
        if has_early {
            collect_early(winners, &mut early_indices);
        }
    }
    let entries: &[WinnerEntry] = winners;
    let set = WinnerSet { entries, sources };
    let early_first =
        has_early && registry.needs_length_context() && !early_needs_custom(set, &early_indices);
    if early_first {
        apply_early_pass(state, set, &early_indices, env, limits, pool, scratch);
    }
    if !registry.is_empty() || has_custom_winner {
        if !registry.is_empty() {
            pool.sync_registry_revision(registry.revision());
        }
        let reuse = !registry.is_empty() && !has_custom_winner && parent != StyleId::INITIAL;
        let cached = if reuse {
            pool.cached_inherited_custom_props(state.box_style.custom_props)
        } else {
            None
        };
        if let Some(cached) = cached {
            state.box_style.custom_props = cached;
        } else {
            apply_custom_pass(state, set, env, limits, registry, pool, names, atoms);
        }
    }
    if !early_first && (has_early || font_size_keyword(state.box_style.flags).is_some()) {
        apply_early_pass(state, set, &early_indices, env, limits, pool, scratch);
    }
    let mut env = state.effective_env(env);
    if state.is_root {
        state.sync_root_line_height(pool);
        env.root_font_size = state.own_root_font_size();
    }
    if state.effective_zoom != 1.0 {
        apply_main_pass::<true>(state, set, env, limits, pool, scratch, has_component);
    } else {
        apply_main_pass::<false>(state, set, env, limits, pool, scratch, has_component);
    }
    state.finish(pool)
}

/// Whether an early-pass winner needs custom properties resolved first.
fn early_needs_custom(set: WinnerSet<'_, '_>, early_indices: &[u32]) -> bool {
    early_indices.iter().any(|&raw_idx| {
        let Some(entry) = set.entries.get(raw_idx as usize) else {
            return false;
        };
        set.sources
            .decl(*entry)
            .is_some_and(|decl| decl.pending_shorthand.is_some() || decl.has_substitution)
    })
}

// One bit per property id: eight words hold every property id in 64 bytes.
const SEEN_WORD_COUNT: usize = 8;
const _: () = assert!(PROPERTY_ID_COUNT <= SEEN_WORD_COUNT * 64);
const BORDER_IMAGE_SLOT: usize = (BORDER_IMAGE_RESETS[0] as usize) >> 6;
const BORDER_IMAGE_MASK: u64 = {
    let mut mask = 0u64;
    let mut i = 0;
    while i < BORDER_IMAGE_RESETS.len() {
        assert!((BORDER_IMAGE_RESETS[i] as usize) >> 6 == BORDER_IMAGE_SLOT);
        mask |= 1u64 << ((BORDER_IMAGE_RESETS[i] as usize) & 63);
        i += 1;
    }
    mask
};

fn is_special_base(prop: PropertyId) -> bool {
    use PropertyId::*;
    matches!(prop, BorderSpacing | TransformOrigin | PerspectiveOrigin)
}

/// Longhands that write one component of another property.
const COMPONENT: [(PropertyId, PropertyId, usize); 7] = [
    (
        PropertyId::WebkitBorderHorizontalSpacing,
        PropertyId::BorderSpacing,
        0,
    ),
    (
        PropertyId::WebkitBorderVerticalSpacing,
        PropertyId::BorderSpacing,
        1,
    ),
    (
        PropertyId::TransformOriginXAxis,
        PropertyId::TransformOrigin,
        0,
    ),
    (
        PropertyId::TransformOriginYAxis,
        PropertyId::TransformOrigin,
        1,
    ),
    (
        PropertyId::TransformOriginZAxis,
        PropertyId::TransformOrigin,
        2,
    ),
    (
        PropertyId::PerspectiveOriginXAxis,
        PropertyId::PerspectiveOrigin,
        0,
    ),
    (
        PropertyId::PerspectiveOriginYAxis,
        PropertyId::PerspectiveOrigin,
        1,
    ),
];

#[inline]
fn component_slot(prop: PropertyId) -> Option<(PropertyId, usize)> {
    if !has_flag(prop, PF_COMPONENT) {
        return None;
    }
    let row = COMPONENT.iter().find(|row| row.0 == prop)?;
    Some((row.1, row.2))
}

fn write_component(
    s: &mut ApplyState,
    base: PropertyId,
    index: usize,
    value: ext::ExtValue,
    pool: &StylePool,
) -> bool {
    if base == PropertyId::BorderSpacing {
        let ext::ExtValue::Px(px) = value else {
            return false;
        };
        let (mut x, mut y) = s.rare_ref(pool).border_spacing;
        let slot = if index == 0 { &mut x } else { &mut y };
        *slot = px;
        s.rare_mut(pool).border_spacing = (x, y);
        return true;
    }
    let current = s
        .current_ext(base, pool)
        .or_else(|| ext::initial_value(pool, base));
    let Some(ext::ExtValue::List { items, .. }) = current else {
        return false;
    };
    let mut items = items.to_vec();
    while items.len() <= index {
        if base == PropertyId::TransformOrigin && items.len() == 2 {
            items.push(ext::ExtValue::Px(0.0));
        } else {
            return false;
        }
    }
    let Some(slot) = items.get_mut(index) else {
        return false;
    };
    *slot = value;
    let list = ext::ExtValue::List {
        sep: ext::Sep::Space,
        items: items.into_boxed_slice(),
    };
    s.set_ext(base, list, pool);
    true
}

/// Apply winners that survived the custom and early passes, in priority order.
/// Outlined so the main loop keeps its locals apart from the other passes.
#[inline(never)]
fn apply_main_pass<'a, const ZOOMED: bool>(
    state: &mut ApplyState<'_>,
    set: WinnerSet<'_, 'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
    has_component: bool,
) {
    let mut ctx = MainPass {
        state,
        set,
        env,
        limits,
        pool,
        scratch,
        ceilings: None,
    };
    let entries = ctx.set.entries;
    let mut seen = [0u64; SEEN_WORD_COUNT];
    let mut border_unseen = 0u64;
    let mut deferred: Option<Vec<(WinnerEntry, PropertyId)>> = None;
    let mut specials: Vec<(WinnerEntry, PropertyId)> = Vec::new();
    // Writing mode and direction are settled by the early pass, so hoist them.
    let writing_mode = ctx.state.box_style.writing_mode;
    let direction = ctx.state.box_style.direction;
    for entry in entries.iter().rev() {
        use CompiledValue::{Raw, RawNoVar, Wide};
        let property = entry.property;
        if property == PropertyId::Custom || is_early_prop(property) {
            continue;
        }
        if has_component && (is_special_base(property) || component_slot(property).is_some()) {
            specials.push((*entry, property));
            continue;
        }
        if entry.border_image_reset {
            border_unseen = ctx.reset_border_image(entry.key, &mut seen);
        }
        let physical = resolve_logical_property(property, writing_mode, direction);
        let index = physical as usize;
        let slot = (index >> 6).min(SEEN_WORD_COUNT - 1);
        let bit = 1u64 << (index & 63);
        if seen[slot] & bit != 0 {
            if entry.border_image_reset && border_unseen != 0 && matches!(entry.compiled, Raw) {
                ctx.skipped_border_wide(entry, border_unseen, &mut seen[BORDER_IMAGE_SLOT]);
            }
            continue;
        }
        let allowed = match ctx.ceilings.as_deref() {
            Some(table) => table.allows(physical, entry.key),
            None => true,
        };
        if !allowed {
            if entry.border_image_reset && border_unseen != 0 && matches!(entry.compiled, Raw) {
                ctx.skipped_border_wide(entry, border_unseen, &mut seen[BORDER_IMAGE_SLOT]);
            }
            continue;
        }
        let compiled = entry.compiled;
        let mut pending_current = false;
        let applied = if matches!(compiled, Raw | RawNoVar | Wide(_)) {
            let ok = ctx.apply_cold(entry, physical, border_unseen);
            pending_current = ctx.pool.take_current_color_pending();
            ok
        } else if apply_compiled::<ZOOMED>(
            &mut *ctx.state,
            physical,
            compiled,
            &ctx.env,
            &mut *ctx.pool,
        ) {
            true
        } else {
            let ok = ctx.apply_cold(entry, physical, border_unseen);
            pending_current = ctx.pool.take_current_color_pending();
            ok
        };
        if !applied {
            if entry.border_image_reset {
                seen[BORDER_IMAGE_SLOT] &= !border_unseen;
            }
            continue;
        }
        if pending_current && !ctx.state.color_settled {
            deferred
                .get_or_insert_with(Vec::new)
                .push((*entry, physical));
        }
        seen[slot] |= bit;
    }
    for &(entry, physical) in specials.iter().rev() {
        // A compiled value has no text for the cold path.
        let applied = apply_compiled::<ZOOMED>(
            &mut *ctx.state,
            physical,
            entry.compiled,
            &ctx.env,
            &mut *ctx.pool,
        );
        if applied || ctx.apply_cold(&entry, physical, 0) {
            let index = physical as usize;
            seen[index >> 6] |= 1u64 << (index & 63);
        }
    }
    let color_settled = ctx.state.color_settled;
    if let Some(deferred) = deferred.filter(|_| color_settled) {
        reapply_deferred(&mut ctx, &deferred);
    }
    if ctx.state.specified_zoom != 1.0 {
        rescale_inherited_zoom_lengths(&mut *ctx.state, &seen, &mut *ctx.pool);
    }
}

/// Re-apply colour properties that resolved nested `currentcolor` before `color` settled.
#[cold]
#[inline(never)]
fn reapply_deferred<'x, 's, 'w, 'a>(
    ctx: &mut MainPass<'x, 's, 'w, 'a>,
    deferred: &[(WinnerEntry, PropertyId)],
) {
    for &(entry, physical) in deferred {
        let _ = ctx.apply_cold(&entry, physical, 0);
        let _ = ctx.pool.take_current_color_pending();
    }
}

/// Rescale inherited lengths that Stylo recomputes when a child changes zoom.
#[cold]
#[inline(never)]
fn rescale_inherited_zoom_lengths(
    s: &mut ApplyState,
    seen: &[u64; SEEN_WORD_COUNT],
    pool: &mut StylePool,
) {
    let zoom = s.specified_zoom;
    let early_seen = s.early_seen;
    let declared = |prop: PropertyId| -> bool {
        if is_early_prop(prop) {
            return early_seen & early_bit(prop) != 0;
        }
        let index = prop as usize;
        seen[index >> 6] & (1u64 << (index & 63)) != 0
    };
    if !declared(PropertyId::LineHeight) {
        if let LineHeightValue::Px(px) = s.box_style.line_height {
            s.box_style.line_height = LineHeightValue::Px(zoomed(px, zoom));
        }
    }
    {
        let rare = s.rare_mut(pool);
        if !declared(PropertyId::LetterSpacing) {
            rare.letter_spacing = scale_lp(rare.letter_spacing, zoom);
        }
        if !declared(PropertyId::WordSpacing) {
            rare.word_spacing = scale_lp(rare.word_spacing, zoom);
        }
        if !declared(PropertyId::TextIndent) {
            rare.text_indent = scale_lp(rare.text_indent, zoom);
        }
        if !declared(PropertyId::BorderSpacing) {
            let (x, y) = rare.border_spacing;
            rare.border_spacing = (zoomed(x, zoom), zoomed(y, zoom));
        }
        if !declared(PropertyId::TabSize) {
            if let TabSizeValue::Length(px) = rare.tab_size {
                rare.tab_size = TabSizeValue::Length(zoomed(px, zoom));
            }
        }
    }
    if !declared(PropertyId::TextShadow) && !s.effects_ref(pool).text_shadows.is_empty() {
        for shadow in &mut s.effects_mut(pool).text_shadows {
            shadow.offset_x = zoomed(shadow.offset_x, zoom);
            shadow.offset_y = zoomed(shadow.offset_y, zoom);
            shadow.blur = zoomed(shadow.blur, zoom);
        }
    }
    let rows = s.ext_mut(pool);
    for (prop, value) in rows.iter_mut() {
        if ext_zooms(*prop) && !declared(*prop) {
            scale_ext_value(value, zoom);
        }
    }
}

/// Every ext value scales its lengths; non-length values ignore the zoom.
fn ext_zooms(_prop: PropertyId) -> bool {
    true
}

pub(crate) fn scale_lp(value: LengthPct, zoom: f32) -> LengthPct {
    match value {
        LengthPct::Px(px) => LengthPct::Px(zoomed(px, zoom)),
        LengthPct::Calc { px, pct } => LengthPct::Calc {
            px: zoomed(px, zoom),
            pct,
        },
        other => other,
    }
}

pub(crate) fn scale_ext_value(value: &mut ext::ExtValue, zoom: f32) {
    match value {
        ext::ExtValue::Px(px) => *px = zoomed(*px, zoom),
        ext::ExtValue::LengthPct(lp) => *lp = scale_lp(*lp, zoom),
        ext::ExtValue::List { items, .. } => {
            for item in items.iter_mut() {
                scale_ext_value(item, zoom);
            }
        }
        ext::ExtValue::Func { args, .. } => scale_ext_value(args, zoom),
        ext::ExtValue::Image(image) => scale_image(image, zoom),
        ext::ExtValue::ShapeOutside(value) => scale_shape(&mut value.shape, zoom),
        ext::ExtValue::Shape(value) => scale_shape(value, zoom),
        ext::ExtValue::OffsetPath(value) => scale_offset_path(value, zoom),
        _ => {}
    }
}

fn scale_pair(x: &mut LengthPct, y: &mut LengthPct, zoom: f32) {
    *x = scale_lp(*x, zoom);
    *y = scale_lp(*y, zoom);
}
fn scale_control(control: &mut ShapeControl, zoom: f32) {
    match control {
        ShapeControl::Absolute(x, y) | ShapeControl::Relative(x, y, _) => scale_pair(x, y, zoom),
    }
}
fn scale_command(command: &mut ShapeCommand, zoom: f32) {
    use ShapeCommand::*;
    match command {
        Move(_, x, y) | Line(_, x, y) | SmoothQuad(_, x, y) => scale_pair(x, y, zoom),
        HLine(_, x) | VLine(_, x) => *x = scale_lp(*x, zoom),
        CubicCurve(_, x, y, first, second) => {
            scale_pair(x, y, zoom);
            scale_control(first, zoom);
            scale_control(second, zoom);
        }
        QuadCurve(_, x, y, control) | SmoothCubic(_, x, y, control) => {
            scale_pair(x, y, zoom);
            scale_control(control, zoom);
        }
        Arc(_, x, y, rx, ry, ..) => {
            scale_pair(x, y, zoom);
            *rx = scale_lp(*rx, zoom);
            if let Some(ry) = ry {
                *ry = scale_lp(*ry, zoom);
            }
        }
        Close => {}
    }
}
fn scale_shape(spec: &mut ClipPathSpec, zoom: f32) {
    use ClipPathSpec::*;
    match spec {
        Inset { edges, round, .. } => {
            edges.iter_mut().for_each(|v| *v = scale_lp(*v, zoom));
            if let Some(round) = round {
                round
                    .widths
                    .iter_mut()
                    .for_each(|v| *v = scale_lp(*v, zoom));
                round
                    .heights
                    .iter_mut()
                    .for_each(|v| *v = scale_lp(*v, zoom));
            }
        }
        Circle {
            radius, position, ..
        } => {
            if let ShapeRadius::Length(lp) = radius {
                *lp = scale_lp(*lp, zoom);
            }
            if let Some((x, y)) = position {
                scale_pair(x, y, zoom);
            }
        }
        Ellipse {
            rx, ry, position, ..
        } => {
            if let ShapeRadius::Length(lp) = rx {
                *lp = scale_lp(*lp, zoom);
            }
            if let ShapeRadius::Length(lp) = ry {
                *lp = scale_lp(*lp, zoom);
            }
            if let Some((x, y)) = position {
                scale_pair(x, y, zoom);
            }
        }
        Polygon { points, .. } => {
            for (x, y) in points {
                scale_pair(x, y, zoom);
            }
        }
        Path { commands, .. } | Shape { commands, .. } => {
            for command in commands {
                scale_command(command, zoom);
            }
        }
        None | Box(_) | Url(_) => {}
    }
}
fn scale_offset_path(value: &mut OffsetPathValue, zoom: f32) {
    match value {
        OffsetPathValue::Ray(ray, _) => {
            if let Some((x, y)) = &mut ray.position {
                scale_pair(x, y, zoom);
            }
        }
        OffsetPathValue::Shape(shape, _) => scale_shape(shape, zoom),
        OffsetPathValue::Url(..) => {}
    }
}
fn scale_image(image: &mut BgImage, zoom: f32) {
    let stops = match image {
        BgImage::LinearGradient { stops, legacy, .. }
        | BgImage::RadialGradient { stops, legacy, .. } => {
            if let Some(Legacy::Points { start, end, radii }) = legacy {
                start
                    .iter_mut()
                    .chain(end.iter_mut())
                    .for_each(|lp| *lp = scale_lp(*lp, zoom));
                if let Some(radii) = radii {
                    radii.iter_mut().for_each(|r| *r = zoomed(*r, zoom));
                }
            }
            stops
        }
        BgImage::ConicGradient { stops, .. } => stops,
        BgImage::ImageSet(items) => {
            items
                .iter_mut()
                .for_each(|item| scale_image(&mut item.image, zoom));
            return;
        }
        BgImage::CrossFade(images, _) => {
            images.iter_mut().for_each(|image| scale_image(image, zoom));
            return;
        }
        _ => return,
    };
    for stop in stops {
        let position = match stop {
            GradientStop::Hint(position) => Some(position),
            GradientStop::Stop { position, .. } => position.as_mut(),
        };
        if let Some(StopPos::Lp(lp)) = position {
            *lp = scale_lp(*lp, zoom);
        }
    }
}

struct MainPass<'x, 's, 'w, 'a> {
    state: &'x mut ApplyState<'s>,
    set: WinnerSet<'w, 'a>,
    env: ResolveEnv<'x>,
    limits: &'x StyleLimits,
    pool: &'x mut StylePool,
    scratch: &'x mut ApplyScratch<'a>,
    ceilings: Option<Box<CeilingTable<PropertyId>>>,
}

impl<'x, 's, 'w, 'a> MainPass<'x, 's, 'w, 'a> {
    #[inline(always)]
    fn reset_border_image(&mut self, key: CascadeKey, seen: &mut [u64; SEEN_WORD_COUNT]) -> u64 {
        let unseen = BORDER_IMAGE_MASK & !seen[BORDER_IMAGE_SLOT];
        if unseen == 0 {
            return 0;
        }
        if self.ceilings.is_some() {
            return self.reset_border_image_cold(key, unseen, &mut seen[BORDER_IMAGE_SLOT]);
        }
        if self.state.cold.ext.is_some() {
            for &prop in &BORDER_IMAGE_RESETS {
                if unseen & (1u64 << ((prop as usize) & 63)) != 0 {
                    self.state.clear_ext(prop, &*self.pool);
                }
            }
        }
        seen[BORDER_IMAGE_SLOT] |= BORDER_IMAGE_MASK;
        unseen
    }

    #[cold]
    #[inline(never)]
    fn reset_border_image_cold(&mut self, key: CascadeKey, unseen: u64, seen: &mut u64) -> u64 {
        let Some(table) = self.ceilings.as_deref() else {
            return 0;
        };
        for &prop in &BORDER_IMAGE_RESETS {
            let bit = 1u64 << ((prop as usize) & 63);
            if unseen & bit != 0 && table.allows(prop, key) {
                self.state.clear_ext(prop, &*self.pool);
                *seen |= bit;
            }
        }
        unseen & *seen
    }

    #[cold]
    #[inline(never)]
    fn skipped_border_wide(&mut self, entry: &WinnerEntry, unseen: u64, seen: &mut u64) {
        let Some(decl) = self.set.sources.decl(*entry) else {
            return;
        };
        let sources = self.set.sources;
        let wide = resolve_winner_value(
            &decl,
            self.state,
            self.limits,
            self.pool,
            self.scratch,
            sources,
        );
        let Some(wide) = wide.and_then(|v| {
            let normalized = crate::syntax::normalize_value(v.as_ref());
            parse_css_wide(normalized.as_ref())
        }) else {
            return;
        };
        let key = entry.key;
        for &prop in &BORDER_IMAGE_RESETS {
            let bit = 1u64 << ((prop as usize) & 63);
            if unseen & bit != 0
                && !note_wide(self.state, prop, key, wide, &mut self.ceilings, self.pool)
            {
                *seen &= !bit;
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn apply_cold(
        &mut self,
        entry: &WinnerEntry,
        physical: PropertyId,
        border_unseen: u64,
    ) -> bool {
        if let CompiledValue::Wide(wide) = entry.compiled {
            return note_wide(
                &mut *self.state,
                physical,
                entry.key,
                wide,
                &mut self.ceilings,
                &*self.pool,
            );
        }
        decide_main_raw(
            &mut *self.state,
            entry,
            physical,
            border_unseen,
            self.env,
            self.limits,
            &mut *self.pool,
            &mut *self.scratch,
            &mut self.ceilings,
            self.set,
        )
    }
}

type EarlyIndices = InlineVec<u32, 4>;

fn collect_early(winners: &[WinnerEntry], early: &mut EarlyIndices) {
    early.clear();
    for (idx, entry) in winners.iter().enumerate() {
        if is_early_prop(entry.property) {
            early.push(idx as u32);
        }
    }
}

fn scan_winners(winners: &[WinnerEntry], early: &mut EarlyIndices) -> (bool, bool, bool) {
    let mut has_custom = false;
    let mut sorted = true;
    let mut has_component = false;
    let mut prev: Option<CascadeKey> = None;
    early.clear();
    for (idx, entry) in winners.iter().enumerate() {
        has_custom |= entry.property == PropertyId::Custom;
        has_component |= has_flag(entry.property, PF_COMPONENT);
        if is_early_prop(entry.property) {
            early.push(idx as u32);
        }
        if let Some(prev_key) = prev {
            sorted &= prev_key <= entry.key;
        }
        prev = Some(entry.key);
    }
    (has_custom, sorted, has_component)
}

fn sort_winners(winners: &mut [WinnerEntry]) {
    if winners.len() > 1 {
        sort_winners_large(winners);
    }
}

#[cold]
#[inline(never)]
fn sort_winners_large(winners: &mut [WinnerEntry]) {
    if winners.len() <= 24 {
        insertion_sort_winners(winners);
    } else {
        merge_sort_winners(winners);
    }
}

fn insertion_sort_winners(winners: &mut [WinnerEntry]) {
    for i in 1..winners.len() {
        let mut j = i;
        while j > 0 && winners[j - 1].key > winners[j].key {
            winners.swap(j - 1, j);
            j -= 1;
        }
    }
}

fn merge_sort_winners(winners: &mut [WinnerEntry]) {
    let len = winners.len();
    let mut buf = vec![winners[0]; len];
    let mut width = 1;
    while width < len {
        for (chunk, out) in winners.chunks_mut(2 * width).zip(buf.chunks_mut(2 * width)) {
            let (left, right) = chunk.split_at(width.min(chunk.len()));
            // Expanded shorthands come in order, so most halves need no merge.
            let in_order = match (left.last(), right.first()) {
                (Some(last), Some(first)) => last.key <= first.key,
                _ => true,
            };
            if in_order {
                continue;
            }
            merge_runs(left, right, out);
            chunk.copy_from_slice(out);
        }
        width *= 2;
    }
}

fn merge_runs(left: &[WinnerEntry], right: &[WinnerEntry], out: &mut [WinnerEntry]) {
    let (mut i, mut j) = (0usize, 0usize);
    for slot in out {
        let take_left = j >= right.len() || (i < left.len() && left[i].key <= right[j].key);
        if take_left {
            *slot = left[i];
            i += 1;
        } else {
            *slot = right[j];
            j += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_pending(
    raw: &str,
    shorthand: ShorthandId,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut String,
    attrs: &dyn ElementAttrs,
    substitutes: bool,
) -> Option<Vec<ExpandedDecl>> {
    let substituted =
        resolve_var_or_unset(raw, custom_id, limits, pool, scratch, attrs, substitutes)?;
    let normalized = crate::syntax::normalize_value(substituted);
    expand_shorthand(shorthand, normalized.as_ref(), limits)
}

fn pending_expansion<'a, 'c>(
    decl: &WinnerDecl<'a>,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    cache: &'c mut Option<ShorthandCache<'a>>,
    scratch: &mut String,
    attrs: &dyn ElementAttrs,
) -> Option<&'c ExpandedDecl> {
    let sh_name = decl.pending_shorthand?;
    let value = decl.value;
    let cache = cache.get_or_insert_with(TextMap::default);
    let expanded: &'c Option<Vec<ExpandedDecl>> = cache
        .entry((sh_name, SharedText(value)))
        .or_insert_with(|| {
            expand_pending(
                value,
                sh_name,
                custom_id,
                limits,
                pool,
                scratch,
                attrs,
                decl.has_substitution,
            )
        });
    let list = expanded.as_ref()?;
    if sh_name == ShorthandId::All {
        return list.first();
    }
    list.iter()
        .rev()
        .find(|entry| entry.property == decl.property)
}
#[inline(never)]
fn resolve_winner_value<'v, 'a: 'v>(
    decl: &WinnerDecl<'a>,
    state: &ApplyState,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &'v mut ApplyScratch<'a>,
    sources: &WinnerSources<'_>,
) -> Option<Cow<'v, str>> {
    let attrs = sources.attrs;
    if decl.pending_shorthand.is_none() && !decl.has_substitution {
        return Some(Cow::Borrowed(decl.value));
    }
    let ApplyScratch { cache, buf } = scratch;
    let custom_id = state.box_style.custom_props;
    if decl.pending_shorthand.is_none() && !pool.has_custom_taint() {
        let lookup = |name: &str| {
            let atom = pool.lookup_atom(name)?;
            pool.get_custom_prop(custom_id, atom)
        };
        if let Some(borrowed) = try_borrow_simple_var(decl.value, lookup) {
            if borrowed.trim_ascii().is_empty() {
                return None;
            }
            buf.clear();
            buf.push_str(borrowed);
            return Some(Cow::Borrowed(buf.as_str()));
        }
    }
    if decl.pending_shorthand.is_some() {
        let entry = pending_expansion(decl, custom_id, limits, pool, cache, buf, attrs)?;
        return Some(Cow::Borrowed(entry.value.as_str()));
    }
    let resolved = resolve_var_or_unset(
        decl.value,
        custom_id,
        limits,
        pool,
        buf,
        attrs,
        decl.has_substitution,
    )?;
    Some(Cow::Borrowed(resolved))
}

#[derive(Clone, Copy)]
enum Ceiling {
    Band(u8, u16),
    Layer(u8, u16),
    Key(CascadeKey),
    Inline(u8),
}

impl Ceiling {
    fn allows(self, key: CascadeKey) -> bool {
        match self {
            Self::Band(band, layer) => (key.origin_band(), key.layer_key()) < (band, layer),
            Self::Layer(band, layer) => layer_order(key) < (band, layer),
            Self::Key(ceil) => key < ceil,
            Self::Inline(band) => key.origin_band() < band,
        }
    }
}

const INLINE_BAND: u8 = 3;
const INLINE_IMPORTANT_BAND: u8 = 5;

/// Origin band and layer rank of the normal declarations beside `key`.
/// `revert-layer` drops a whole layer, so an important one also skips its normal rules.
fn layer_order(key: CascadeKey) -> (u8, u16) {
    let band = key.origin_band();
    if band > INLINE_BAND {
        let normal = match band {
            4 => 2,
            INLINE_IMPORTANT_BAND => INLINE_BAND,
            6 => 1,
            _ => 0,
        };
        return (normal, !key.layer_key());
    }
    (band, key.layer_key())
}

fn rollback_ceiling(key: CascadeKey, wide: CssWideKeyword) -> Ceiling {
    match wide {
        CssWideKeyword::RevertRule => {
            if matches!(key.origin_band(), INLINE_BAND | INLINE_IMPORTANT_BAND) {
                Ceiling::Inline(key.origin_band())
            } else {
                Ceiling::Key(key)
            }
        }
        CssWideKeyword::RevertLayer => {
            let (band, layer) = layer_order(key);
            Ceiling::Layer(band, layer)
        }
        _ => Ceiling::Band(
            match key.origin_band() {
                2..=5 => 1,
                0 | 7 => 0,
                band => band,
            },
            0,
        ),
    }
}

const CEILING_MAP_MIN: usize = 16;

struct CeilingTable<K: Copy + Eq + std::hash::Hash> {
    small: Vec<(K, Ceiling)>,
    map: Option<FxHashMap<K, Ceiling>>,
}

impl<K: Copy + Eq + std::hash::Hash> CeilingTable<K> {
    fn new() -> Self {
        Self {
            small: Vec::new(),
            map: None,
        }
    }

    #[inline(never)]
    fn allows(&self, id: K, key: CascadeKey) -> bool {
        let ceiling = match &self.map {
            Some(map) => map.get(&id).copied(),
            None => self
                .small
                .iter()
                .find(|entry| entry.0 == id)
                .map(|&(_, ceiling)| ceiling),
        };
        ceiling.is_none_or(|ceiling| ceiling.allows(key))
    }

    fn set(&mut self, id: K, ceiling: Ceiling) {
        if let Some(map) = &mut self.map {
            map.insert(id, ceiling);
            return;
        }
        if let Some(slot) = self.small.iter_mut().find(|entry| entry.0 == id) {
            slot.1 = ceiling;
            return;
        }
        if self.small.len() >= CEILING_MAP_MIN {
            let mut map = FxHashMap::default();
            map.reserve(self.small.len() + 1);
            for &(key, old) in &self.small {
                map.insert(key, old);
            }
            map.insert(id, ceiling);
            self.small.clear();
            self.map = Some(map);
        } else {
            self.small.push((id, ceiling));
        }
    }
}

#[cold]
#[inline(never)]
fn note_wide(
    state: &mut ApplyState,
    physical: PropertyId,
    key: CascadeKey,
    wide: CssWideKeyword,
    ceilings: &mut Option<Box<CeilingTable<PropertyId>>>,
    pool: &StylePool,
) -> bool {
    match wide {
        CssWideKeyword::RevertRule | CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
            let table = ceilings.get_or_insert_with(|| Box::new(CeilingTable::new()));
            table.set(physical, rollback_ceiling(key, wide));
            false
        }
        other => {
            apply_wide(state, physical, other, pool);
            true
        }
    }
}

/// Decodes escapes and drops comments that a substitution brought in. Text without one was
/// normalized when its declaration was read.
fn normalize_resolved(resolved: &str, substituted: bool) -> Cow<'_, str> {
    if substituted {
        return crate::syntax::normalize_value(resolved);
    }
    Cow::Borrowed(resolved)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn decide_main_raw<'a>(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    physical: PropertyId,
    border_unseen: u64,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
    ceilings: &mut Option<Box<CeilingTable<PropertyId>>>,
    set: WinnerSet<'_, 'a>,
) -> bool {
    let Some(decl) = set.sources.decl(*entry) else {
        return false;
    };
    let alias = decl_alias(physical, decl.custom_id);
    let substituted = decl.has_substitution || decl.pending_shorthand.is_some();
    let sources = set.sources;
    let Some(resolved) = resolve_winner_value(&decl, state, limits, pool, scratch, sources) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    };
    let normalized = normalize_resolved(&resolved, substituted);
    let trimmed = normalized.trim_ascii();
    let wide = if css_wide_candidate(trimmed) {
        parse_css_wide(trimmed)
    } else {
        None
    };
    if let Some(wide) = wide {
        drop(normalized);
        drop(resolved);
        if entry.border_image_reset {
            for &prop in &BORDER_IMAGE_RESETS {
                if border_unseen & (1u64 << ((prop as usize) & 63)) != 0 {
                    note_wide(state, prop, entry.key, wide, ceilings, pool);
                }
            }
        }
        return note_wide(state, physical, entry.key, wide, ceilings, pool);
    }
    let mut env = env;
    let line_ratio = if env.font_relative {
        let units = scan_font_units(trimmed, limits);
        state.fill_metrics(&mut env, pool, units, false)
    } else {
        1.2
    };
    let ctx = state.value_ctx(state.box_style.font_size, env, limits, physical, line_ratio);
    if apply_one(state, physical, trimmed, alias, &ctx, pool) {
        return true;
    }
    if substituted {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn decide_early_entry<'a>(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    physical: PropertyId,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
    ceilings: &mut Option<Box<CeilingTable<PropertyId>>>,
    set: WinnerSet<'_, 'a>,
) -> bool {
    if let CompiledValue::Wide(wide) = entry.compiled {
        return note_wide(state, physical, entry.key, wide, ceilings, pool);
    }
    let skip_fast = matches!(entry.compiled, CompiledValue::Raw | CompiledValue::RawNoVar);
    if !skip_fast && apply_early_compiled(state, entry, env, pool) {
        return true;
    }
    let Some(decl) = set.sources.decl(*entry) else {
        return false;
    };
    let alias = decl_alias(physical, decl.custom_id);
    let substituted = decl.has_substitution || decl.pending_shorthand.is_some();
    let sources = set.sources;
    let Some(resolved) = resolve_winner_value(&decl, state, limits, pool, scratch, sources) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    };
    let normalized = normalize_resolved(&resolved, substituted);
    let trimmed = normalized.trim_ascii();
    let wide = if css_wide_candidate(trimmed) {
        parse_css_wide(trimmed)
    } else {
        None
    };
    if let Some(wide) = wide {
        drop(normalized);
        drop(resolved);
        return note_wide(state, physical, entry.key, wide, ceilings, pool);
    }
    let mut env = env;
    let line_ratio = if env.font_relative {
        let units = scan_font_units(trimmed, limits);
        let parent_font = physical == PropertyId::FontSize;
        state.fill_metrics(&mut env, pool, units, parent_font)
    } else {
        1.2
    };
    let mut eval = if physical == PropertyId::LineHeight {
        state.eval_ctx_parent_line(state.box_style.font_size, env, pool, line_ratio)
    } else if physical == PropertyId::FontSize {
        state.eval_ctx(
            state.parent_font_size(pool) * state.specified_zoom,
            env,
            line_ratio,
        )
    } else {
        state.eval_ctx(state.parent_font_size(pool), env, line_ratio)
    };
    eval.random_property = physical as u32;
    let ctx = ValueCtx { eval, env, limits };
    if apply_early_resolved(state, physical, trimmed, alias, &ctx, pool) {
        return true;
    }
    if substituted {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    }
    false
}

/// Per-property predicate bits, folded once into `PROP_FLAGS` at compile time.
const PF_NEG_LENGTH: u32 = 1 << 0;
const PF_NONE_LEN_AUTO: u32 = 1 << 1;
const PF_ANCHOR: u32 = 1 << 2;
const PF_ANCHOR_SIZE: u32 = 1 << 3;
const PF_SIZING: u32 = 1 << 4;
const PF_REJECT_PCT: u32 = 1 << 5;
const PF_LEN_AUTO: u32 = 1 << 6;
const PF_EARLY_SHIFT: u32 = 7;
const PF_SIDE_SHIFT: u32 = 14;
const PF_CORNER_SHIFT: u32 = 16;
const PF_COMPONENT: u32 = 1 << 18;

const NEG_LENGTH: [PropertyId; 12] = [
    PropertyId::MarginTop,
    PropertyId::MarginRight,
    PropertyId::MarginBottom,
    PropertyId::MarginLeft,
    PropertyId::Top,
    PropertyId::Right,
    PropertyId::Bottom,
    PropertyId::Left,
    PropertyId::TextIndent,
    PropertyId::LetterSpacing,
    PropertyId::WordSpacing,
    PropertyId::OutlineOffset,
];

const NONE_LEN_AUTO: [PropertyId; 4] = [
    PropertyId::MaxWidth,
    PropertyId::MaxHeight,
    PropertyId::MaxInlineSize,
    PropertyId::MaxBlockSize,
];

const ANCHOR: [PropertyId; 8] = [
    PropertyId::Top,
    PropertyId::Right,
    PropertyId::Bottom,
    PropertyId::Left,
    PropertyId::InsetBlockStart,
    PropertyId::InsetBlockEnd,
    PropertyId::InsetInlineStart,
    PropertyId::InsetInlineEnd,
];

const ANCHOR_SIZE_EXTRA: [PropertyId; 20] = [
    PropertyId::Width,
    PropertyId::Height,
    PropertyId::MinWidth,
    PropertyId::MaxWidth,
    PropertyId::MinHeight,
    PropertyId::MaxHeight,
    PropertyId::InlineSize,
    PropertyId::BlockSize,
    PropertyId::MinInlineSize,
    PropertyId::MaxInlineSize,
    PropertyId::MinBlockSize,
    PropertyId::MaxBlockSize,
    PropertyId::MarginTop,
    PropertyId::MarginRight,
    PropertyId::MarginBottom,
    PropertyId::MarginLeft,
    PropertyId::MarginBlockStart,
    PropertyId::MarginBlockEnd,
    PropertyId::MarginInlineStart,
    PropertyId::MarginInlineEnd,
];

const SIZING: [PropertyId; 13] = [
    PropertyId::Width,
    PropertyId::Height,
    PropertyId::MinWidth,
    PropertyId::MinHeight,
    PropertyId::MaxWidth,
    PropertyId::MaxHeight,
    PropertyId::InlineSize,
    PropertyId::BlockSize,
    PropertyId::MinInlineSize,
    PropertyId::MinBlockSize,
    PropertyId::MaxInlineSize,
    PropertyId::MaxBlockSize,
    PropertyId::FlexBasis,
];

const REJECT_PCT: [PropertyId; 8] = [
    PropertyId::BorderTopWidth,
    PropertyId::BorderRightWidth,
    PropertyId::BorderBottomWidth,
    PropertyId::BorderLeftWidth,
    PropertyId::OutlineWidth,
    PropertyId::BorderSpacing,
    PropertyId::ColumnWidth,
    PropertyId::OutlineOffset,
];

const LEN_AUTO: [PropertyId; 15] = [
    PropertyId::Width,
    PropertyId::Height,
    PropertyId::MarginTop,
    PropertyId::MarginRight,
    PropertyId::MarginBottom,
    PropertyId::MarginLeft,
    PropertyId::Top,
    PropertyId::Right,
    PropertyId::Bottom,
    PropertyId::Left,
    PropertyId::MinWidth,
    PropertyId::MinHeight,
    PropertyId::MaxWidth,
    PropertyId::MaxHeight,
    PropertyId::FlexBasis,
];

const EARLY: [(PropertyId, u32); 7] = [
    (PropertyId::WritingMode, 1),
    (PropertyId::Direction, 2),
    (PropertyId::Zoom, 4),
    (PropertyId::FontSize, 8),
    (PropertyId::FontFamily, 16),
    (PropertyId::ColorScheme, 32),
    (PropertyId::LineHeight, 64),
];

const SIDE: [(PropertyId, u32); 24] = [
    (PropertyId::PaddingTop, 0),
    (PropertyId::Top, 0),
    (PropertyId::BorderTopColor, 0),
    (PropertyId::BorderTopStyle, 0),
    (PropertyId::BorderTopWidth, 0),
    (PropertyId::MarginTop, 0),
    (PropertyId::PaddingRight, 1),
    (PropertyId::Right, 1),
    (PropertyId::BorderRightColor, 1),
    (PropertyId::BorderRightStyle, 1),
    (PropertyId::BorderRightWidth, 1),
    (PropertyId::MarginRight, 1),
    (PropertyId::PaddingBottom, 2),
    (PropertyId::Bottom, 2),
    (PropertyId::BorderBottomColor, 2),
    (PropertyId::BorderBottomStyle, 2),
    (PropertyId::BorderBottomWidth, 2),
    (PropertyId::MarginBottom, 2),
    (PropertyId::PaddingLeft, 3),
    (PropertyId::Left, 3),
    (PropertyId::BorderLeftColor, 3),
    (PropertyId::BorderLeftStyle, 3),
    (PropertyId::BorderLeftWidth, 3),
    (PropertyId::MarginLeft, 3),
];

const CORNER: [(PropertyId, u32); 4] = [
    (PropertyId::BorderTopLeftRadius, 0),
    (PropertyId::BorderTopRightRadius, 1),
    (PropertyId::BorderBottomRightRadius, 2),
    (PropertyId::BorderBottomLeftRadius, 3),
];

const PROP_FLAGS: [u32; PROPERTY_ID_COUNT] = build_prop_flags();

const fn build_prop_flags() -> [u32; PROPERTY_ID_COUNT] {
    let mut table = [0u32; PROPERTY_ID_COUNT];
    macro_rules! mark {
        ($flag:expr, $list:ident) => {
            let mut i = 0;
            while i < $list.len() {
                table[$list[i] as usize] |= $flag;
                i += 1;
            }
        };
    }
    macro_rules! mark_val {
        ($shift:expr, $list:ident) => {
            let mut i = 0;
            while i < $list.len() {
                table[$list[i].0 as usize] |= $list[i].1 << $shift;
                i += 1;
            }
        };
    }
    mark!(PF_NEG_LENGTH, NEG_LENGTH);
    mark!(PF_NONE_LEN_AUTO, NONE_LEN_AUTO);
    mark!(PF_ANCHOR, ANCHOR);
    mark!(PF_ANCHOR_SIZE, ANCHOR);
    mark!(PF_ANCHOR_SIZE, ANCHOR_SIZE_EXTRA);
    mark!(PF_SIZING, SIZING);
    mark!(PF_REJECT_PCT, REJECT_PCT);
    mark!(PF_LEN_AUTO, LEN_AUTO);
    let mut row = 0;
    while row < COMPONENT.len() {
        table[COMPONENT[row].0 as usize] |= PF_COMPONENT;
        row += 1;
    }
    mark_val!(PF_EARLY_SHIFT, EARLY);
    mark_val!(PF_SIDE_SHIFT, SIDE);
    mark_val!(PF_CORNER_SHIFT, CORNER);
    table
}

fn has_flag(prop: PropertyId, flag: u32) -> bool {
    PROP_FLAGS[prop as usize] & flag != 0
}

/// Side index (0 top, 1 right, 2 bottom, 3 left) for a four-side property group.
fn side_idx(prop: PropertyId) -> usize {
    (PROP_FLAGS[prop as usize] >> PF_SIDE_SHIFT) as usize & 3
}

/// Corner index (0 top-left, 1 top-right, 2 bottom-right, 3 bottom-left).
fn corner_idx(prop: PropertyId) -> usize {
    (PROP_FLAGS[prop as usize] >> PF_CORNER_SHIFT) as usize & 3
}

fn rejects_percent(prop: PropertyId) -> bool {
    has_flag(prop, PF_REJECT_PCT)
}

/// Distinct bit per early property, OR'd into one mask across a block.
fn early_bit(prop: PropertyId) -> u8 {
    ((PROP_FLAGS[prop as usize] >> PF_EARLY_SHIFT) & 0x7f) as u8
}

fn is_early_prop(prop: PropertyId) -> bool {
    early_bit(prop) != 0
}

fn resolve_var_or_unset<'v>(
    raw: &'v str,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &'v mut String,
    attrs: &dyn ElementAttrs,
    substitutes: bool,
) -> Option<&'v str> {
    if !substitutes {
        return Some(raw);
    }
    #[cfg(test)]
    VAR_SUBSTITUTIONS.with(|c| c.set(c.get() + 1));
    let ok = {
        let lookup = |name: &str| {
            let atom = pool.lookup_atom(name)?;
            pool.get_custom_prop(custom_id, atom)
        };
        let attr = |name: &str| attrs.get(name);
        let custom_tainted = |name: &str| {
            pool.has_custom_taint()
                && pool
                    .lookup_atom(name)
                    .is_some_and(|atom| pool.custom_prop_tainted(custom_id, atom))
        };
        let sources = Sources {
            custom: &lookup,
            attr: &attr,
            custom_tainted: &custom_tainted,
        };
        substitute_into_with_limit(raw, &sources, limits, scratch).is_ok()
    };
    if !ok {
        return None;
    }
    if scratch.trim_ascii().is_empty() {
        return None;
    }
    Some(scratch.as_str())
}

pub(crate) fn is_flex_grid(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    )
}

/// Parent facts a child's box needs beyond inheritance, packed in one byte.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ParentFacts(u8);

impl ParentFacts {
    const KIND_MASK: u8 = 0b11;
    const WRITING_MODE_SHIFT: u8 = 2;
    const WRITING_MODE_MASK: u8 = 0b111;
    const TEXT_ORIENTATION_SHIFT: u8 = 5;
    const TEXT_ORIENTATION_MASK: u8 = 0b11;

    pub(crate) const PLAIN: Self = Self(0);

    /// Facts of a box whose computed style is `boxed`.
    pub(crate) fn from_style(boxed: &ComputedBox) -> Self {
        let kind = if is_flex_grid(boxed.display) {
            1
        } else if matches!(
            boxed.display,
            DisplayMode::Ruby | DisplayMode::BlockRuby | DisplayMode::RubyText
        ) {
            2
        } else {
            0
        };
        let writing_mode =
            (boxed.writing_mode as u8 & Self::WRITING_MODE_MASK) << Self::WRITING_MODE_SHIFT;
        let text_orientation = (boxed.text_orientation as u8 & Self::TEXT_ORIENTATION_MASK)
            << Self::TEXT_ORIENTATION_SHIFT;
        Self(kind | writing_mode | text_orientation)
    }

    /// The same facts for a box whose children are inline-level because of a ruby ancestor.
    pub(crate) fn in_ruby(self) -> Self {
        Self((self.0 & !Self::KIND_MASK) | 2)
    }

    pub(crate) fn raw(self) -> u8 {
        self.0 & 0x7F
    }

    pub(crate) fn is_flex_grid(self) -> bool {
        self.0 & Self::KIND_MASK == 1
    }

    pub(crate) fn is_ruby(self) -> bool {
        self.0 & Self::KIND_MASK == 2
    }

    pub(crate) fn writing_mode(self) -> WritingMode {
        match (self.0 >> Self::WRITING_MODE_SHIFT) & Self::WRITING_MODE_MASK {
            1 => WritingMode::VerticalRl,
            2 => WritingMode::VerticalLr,
            3 => WritingMode::SidewaysRl,
            4 => WritingMode::SidewaysLr,
            _ => WritingMode::HorizontalTb,
        }
    }

    pub(crate) fn text_orientation(self) -> TextOrientation {
        match (self.0 >> Self::TEXT_ORIENTATION_SHIFT) & Self::TEXT_ORIENTATION_MASK {
            1 => TextOrientation::Upright,
            2 => TextOrientation::Sideways,
            _ => TextOrientation::Mixed,
        }
    }
}

/// Inline-level display a child of a ruby box gets; other displays stay put.
fn ruby_child_display(display: DisplayMode) -> DisplayMode {
    match display {
        DisplayMode::Block | DisplayMode::FlowRoot => DisplayMode::InlineBlock,
        DisplayMode::Table => DisplayMode::InlineTable,
        DisplayMode::Flex => DisplayMode::InlineFlex,
        DisplayMode::Grid => DisplayMode::InlineGrid,
        DisplayMode::ListItem => DisplayMode::InlineListItem,
        DisplayMode::BlockRuby => DisplayMode::Ruby,
        other => other,
    }
}

/// Table row group boxes take writing mode and orientation from their parent.
fn inherits_parent_writing_mode(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::TableRowGroup
            | DisplayMode::TableHeaderGroup
            | DisplayMode::TableFooterGroup
            | DisplayMode::TableRow
            | DisplayMode::TableColumn
            | DisplayMode::TableColumnGroup
    )
}

fn white_space_mode(collapse: WhiteSpaceCollapseValue, wrap: TextWrapModeValue) -> WhiteSpaceMode {
    match (collapse, wrap) {
        (WhiteSpaceCollapseValue::Collapse, TextWrapModeValue::Wrap) => WhiteSpaceMode::Normal,
        (WhiteSpaceCollapseValue::Collapse, TextWrapModeValue::Nowrap) => WhiteSpaceMode::Nowrap,
        (WhiteSpaceCollapseValue::Preserve, TextWrapModeValue::Wrap) => WhiteSpaceMode::PreWrap,
        (WhiteSpaceCollapseValue::Preserve, TextWrapModeValue::Nowrap) => WhiteSpaceMode::Pre,
        (WhiteSpaceCollapseValue::PreserveBreaks, TextWrapModeValue::Wrap) => {
            WhiteSpaceMode::PreLine
        }
        (WhiteSpaceCollapseValue::PreserveBreaks, TextWrapModeValue::Nowrap) => WhiteSpaceMode::Pre,
        (WhiteSpaceCollapseValue::BreakSpaces, _) => WhiteSpaceMode::BreakSpaces,
        (WhiteSpaceCollapseValue::PreserveSpaces, TextWrapModeValue::Wrap) => {
            WhiteSpaceMode::PreWrap
        }
        (WhiteSpaceCollapseValue::PreserveSpaces, TextWrapModeValue::Nowrap) => WhiteSpaceMode::Pre,
    }
}

fn set_ws_collapse(flags: &mut u32, value: WhiteSpaceCollapseValue) {
    *flags = (*flags & !FLAG_WS_COLLAPSE_MASK) | (u32::from(value as u8) << FLAG_WS_COLLAPSE_SHIFT);
}

fn set_ws_mode(flags: &mut u32, value: TextWrapModeValue) {
    let bit = if value == TextWrapModeValue::Nowrap {
        FLAG_WS_NOWRAP
    } else {
        0
    };
    *flags = (*flags & !FLAG_WS_NOWRAP) | bit;
}

fn blockify_display(display: DisplayMode) -> DisplayMode {
    match display {
        DisplayMode::Inline
        | DisplayMode::InlineBlock
        | DisplayMode::Ruby
        | DisplayMode::RubyBase
        | DisplayMode::RubyBaseContainer
        | DisplayMode::RubyText
        | DisplayMode::RubyTextContainer
        | DisplayMode::TableRowGroup
        | DisplayMode::TableHeaderGroup
        | DisplayMode::TableFooterGroup
        | DisplayMode::TableRow
        | DisplayMode::TableCell
        | DisplayMode::TableColumn
        | DisplayMode::TableColumnGroup
        | DisplayMode::TableCaption => DisplayMode::Block,
        DisplayMode::InlineFlex => DisplayMode::Flex,
        DisplayMode::InlineGrid => DisplayMode::Grid,
        DisplayMode::InlineTable => DisplayMode::Table,
        DisplayMode::InlineListItem | DisplayMode::InlineFlowRootListItem => DisplayMode::ListItem,
        other => other,
    }
}

fn is_inline_level(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::Inline
            | DisplayMode::InlineBlock
            | DisplayMode::InlineFlex
            | DisplayMode::InlineGrid
            | DisplayMode::InlineTable
            | DisplayMode::InlineListItem
            | DisplayMode::InlineFlowRootListItem
            | DisplayMode::Ruby
    )
}

/// Custom properties an element must set before indexing the inherited ones pays off.
const CUSTOM_VIEW_MIN: usize = 16;

/// Lazily filled translation from custom declaration ids to pool atoms.
#[derive(Default)]
pub(crate) struct CustomAtoms {
    /// Name atom and value atom plus one per custom declaration id; zero is unknown.
    entries: Vec<(AtomId, u32)>,
}

impl CustomAtoms {
    /// Pool atom for a custom declaration id, interned from `name` on first use.
    #[inline]
    fn get(&mut self, id: u32, name: &str, pool: &mut StylePool) -> AtomId {
        match self.entries.get(id as usize) {
            Some(&(atom, _)) if !atom.is_empty() => atom,
            _ => self.intern_slow(id, name, pool),
        }
    }

    #[cold]
    #[inline(never)]
    fn intern_slow(&mut self, id: u32, name: &str, pool: &mut StylePool) -> AtomId {
        let atom = pool.intern_atom(name);
        let index = id as usize;
        self.entries
            .resize(self.entries.len().max(index + 1), (AtomId::EMPTY, 0));
        self.entries[index].0 = atom;
        atom
    }

    /// Set a plain custom declaration, reusing its value atom after the first use.
    #[inline]
    fn apply_value(
        &mut self,
        key: Option<u32>,
        raw: &str,
        current: CustomPropsId,
        atom: AtomId,
        pool: &mut StylePool,
    ) -> CustomPropsId {
        let stored = key
            .and_then(|id| self.entries.get(id as usize))
            .map_or(0, |entry| entry.1);
        if stored != 0 {
            return pool.set_custom_prop_id(current, atom, AtomId(stored - 1));
        }
        let next = pool.set_custom_prop(current, atom, raw);
        if let (Some(id), Some(value_id)) = (key, pool.custom_prop_atom(next, atom)) {
            let index = id as usize;
            self.entries
                .resize(self.entries.len().max(index + 1), (AtomId::EMPTY, 0));
            self.entries[index].1 = value_id.as_u32().wrapping_add(1);
        }
        next
    }
}

#[derive(Clone, Copy)]
struct CustomChoice<'a, 'r> {
    atom: AtomId,
    name: &'a str,
    raw: &'a str,
    memo: Option<u32>,
    reg: Option<&'r PropertyRegistration>,
    has_substitution: bool,
}

pub(crate) enum CustomValue<'a> {
    Borrowed(&'a str),
    Owned(String),
}

impl CustomValue<'_> {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(text) => text,
            Self::Owned(text) => text.as_str(),
        }
    }
}

enum ResolvedCustom<'a> {
    Value(CustomValue<'a>),
    Unset,
    RestoreRegistered,
    Wide(CssWideKeyword),
}

fn invalid_custom<'a>(reg: Option<&PropertyRegistration>) -> ResolvedCustom<'a> {
    match reg {
        Some(reg) if !matches!(reg.syntax, PropertySyntax::Universal) => {
            ResolvedCustom::RestoreRegistered
        }
        _ => ResolvedCustom::Unset,
    }
}

#[inline(never)]
fn resolve_custom_value<'a, 'b>(
    raw: &'a str,
    reg: Option<&PropertyRegistration>,
    sources: &Sources<'_, 'b>,
    limits: &StyleLimits,
    ctx: Option<&EvalContext>,
    substitutes: bool,
) -> (ResolvedCustom<'a>, bool) {
    if !substitutes {
        let valid =
            reg.is_none_or(|reg| PropertyRegistry::validate_value(&reg.syntax, raw, limits));
        let outcome = if valid {
            ResolvedCustom::Value(CustomValue::Borrowed(raw))
        } else {
            ResolvedCustom::RestoreRegistered
        };
        return (outcome, false);
    }
    let result = substitute_with_limit(raw, sources, limits);
    match result {
        Ok((value, tainted)) => {
            let Some(closed) = crate::properties::ext::syntax::declaration_value(&value, limits)
            else {
                return (invalid_custom(reg), false);
            };
            if let Some(wide) = parse_css_wide(closed.as_ref()) {
                return (ResolvedCustom::Wide(wide), false);
            }
            if reg
                .is_some_and(|reg| !PropertyRegistry::validate_value(&reg.syntax, &closed, limits))
            {
                return (ResolvedCustom::RestoreRegistered, false);
            }
            let outcome = match reg {
                Some(reg) => ResolvedCustom::Value(CustomValue::Owned(
                    registered_value(&reg.syntax, &closed, limits, ctx)
                        .as_str()
                        .to_owned(),
                )),
                None => {
                    let stored = match closed {
                        Cow::Owned(text) => Some(text),
                        Cow::Borrowed(_) => None,
                    };
                    ResolvedCustom::Value(CustomValue::Owned(stored.unwrap_or(value)))
                }
            };
            let tainted = tainted && matches!(&outcome, ResolvedCustom::Value(_));
            (outcome, tainted)
        }
        Err(_) => (invalid_custom(reg), false),
    }
}

#[inline(always)]
fn set_slot<T>(slice: &mut [T], index: usize, value: T) {
    if let Some(slot) = slice.get_mut(index) {
        *slot = value;
    }
}

type GraphEdges = InlineVec<InlineVec<(usize, Option<usize>), 2>, 8>;
type DepEdges = InlineVec<InlineVec<usize, 2>, 8>;

const LINEAR_LOOKUP_MAX: usize = 16;

enum NameLookup<'c, 'a, 'r> {
    Linear(&'c [CustomChoice<'a, 'r>]),
    Map(TextMap<&'a str, usize>),
}

impl NameLookup<'_, '_, '_> {
    fn node(&self, name: &str) -> Option<usize> {
        match self {
            Self::Linear(chosen) => {
                for (index, choice) in chosen.iter().enumerate().rev() {
                    if choice.name == name {
                        return Some(index);
                    }
                }
                None
            }
            Self::Map(map) => map.get(name).copied(),
        }
    }
}

#[inline(never)]
fn build_custom_graph<'c, 'a, 'r>(
    chosen: &'c [CustomChoice<'a, 'r>],
    sources: &WinnerSources<'_>,
) -> (NameLookup<'c, 'a, 'r>, GraphEdges) {
    let n = chosen.len();
    let name_to_node = if n <= LINEAR_LOOKUP_MAX {
        NameLookup::Linear(chosen)
    } else {
        let mut map: TextMap<&'a str, usize> = TextMap::with_capacity_and_hasher(n, KeyedState);
        for (index, choice) in chosen.iter().enumerate() {
            map.insert(choice.name, index);
        }
        NameLookup::Map(map)
    };
    let mut edges: GraphEdges = InlineVec::from_elem(InlineVec::new(), n);
    let mut refs: Vec<(&str, Option<&str>)> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for (index, choice) in chosen.iter().enumerate() {
        refs.clear();
        collect_var_references(choice.raw, &mut refs);
        if sources.has_attr && crate::values::attr::contains_call(choice.raw) {
            names.clear();
            crate::values::attr::collect_names(choice.raw, &mut names);
            for name in &names {
                if let Some(value) = sources.attrs.get(name) {
                    collect_var_references(value, &mut refs);
                }
            }
        }
        for &(reference, guard) in refs.iter() {
            let Some(dep) = name_to_node.node(&crate::syntax::unescape_css(reference)) else {
                continue;
            };
            let guard =
                guard.and_then(|name| name_to_node.node(&crate::syntax::unescape_css(name)));
            if let Some(edge) = edges.get_mut(index) {
                edge.push((dep, guard));
            }
        }
    }
    (name_to_node, edges)
}

#[cold]
#[inline(never)]
fn mark_component(
    v: usize,
    stack: &mut InlineVec<usize, 8>,
    on_stack: &mut [bool],
    cyclic: &mut [bool],
    self_edge: &[bool],
) {
    let mut members: InlineVec<usize, 4> = InlineVec::new();
    while let Some(w) = stack.pop() {
        set_slot(on_stack, w, false);
        members.push(w);
        if w == v {
            break;
        }
    }
    if members.len() > 1 {
        for node in members {
            set_slot(cyclic, node, true);
        }
    } else if members.first() == Some(&v) && self_edge.get(v).copied().unwrap_or(false) {
        set_slot(cyclic, v, true);
    }
}

#[inline(never)]
fn guard_is_closed(index: &[usize], on_stack: &[bool], cyclic: &[bool], guard: usize) -> bool {
    let visited = index.get(guard).copied().unwrap_or(usize::MAX) != usize::MAX;
    let open = on_stack.get(guard).copied().unwrap_or(false);
    visited && !open && !cyclic.get(guard).copied().unwrap_or(false)
}

#[inline(never)]
fn find_cyclic_components(edges: &[InlineVec<(usize, Option<usize>), 2>]) -> InlineVec<bool, 8> {
    let n = edges.len();
    let mut index = InlineVec::<usize, 8>::from_elem(usize::MAX, n);
    let mut low = InlineVec::<usize, 8>::from_elem(0usize, n);
    let mut on_stack = InlineVec::<bool, 8>::from_elem(false, n);
    let mut stack: InlineVec<usize, 8> = InlineVec::new();
    let mut call: InlineVec<(usize, usize), 8> = InlineVec::new();
    let mut cyclic = InlineVec::<bool, 8>::from_elem(false, n);
    let mut self_edge = InlineVec::<bool, 8>::from_elem(false, n);
    let mut next = 0usize;
    for start in 0..n {
        if index.get(start).copied() != Some(usize::MAX) {
            continue;
        }
        set_slot(&mut index, start, next);
        set_slot(&mut low, start, next);
        next += 1;
        stack.push(start);
        set_slot(&mut on_stack, start, true);
        call.push((start, 0usize));
        while let Some(&(v, pos)) = call.last() {
            let edge_len = edges.get(v).map_or(0, |edge| edge.len());
            if pos < edge_len {
                if let Some(top) = call.last_mut() {
                    top.1 = pos + 1;
                }
                let Some(&(w, guard)) = edges.get(v).and_then(|edge| edge.get(pos)) else {
                    continue;
                };
                if guard.is_some_and(|guard| guard_is_closed(&index, &on_stack, &cyclic, guard)) {
                    continue;
                }
                if w == v {
                    set_slot(&mut self_edge, v, true);
                }
                let index_w = index.get(w).copied().unwrap_or(usize::MAX);
                if index_w == usize::MAX {
                    set_slot(&mut index, w, next);
                    set_slot(&mut low, w, next);
                    next += 1;
                    stack.push(w);
                    set_slot(&mut on_stack, w, true);
                    call.push((w, 0));
                } else if on_stack.get(w).copied().unwrap_or(false) {
                    let low_v = low.get(v).copied().unwrap_or(0);
                    set_slot(&mut low, v, low_v.min(index_w));
                }
                continue;
            }
            call.pop();
            let low_v = low.get(v).copied().unwrap_or(0);
            if low_v == index.get(v).copied().unwrap_or(usize::MAX) {
                mark_component(v, &mut stack, &mut on_stack, &mut cyclic, &self_edge);
            }
            if let Some(&(parent, _)) = call.last() {
                let low_parent = low.get(parent).copied().unwrap_or(0);
                set_slot(&mut low, parent, low_parent.min(low_v));
            }
        }
    }
    cyclic
}

/// Computed text for a declared registered property value.
pub(crate) fn registered_value<'a>(
    syntax: &PropertySyntax,
    value: &'a str,
    limits: &StyleLimits,
    ctx: Option<&EvalContext>,
) -> CustomValue<'a> {
    let matched = match syntax {
        PropertySyntax::Universal => return CustomValue::Borrowed(value),
        PropertySyntax::Simple(kind) => {
            let computed_kind = matches!(
                kind,
                SyntaxType::Length
                    | SyntaxType::LengthPercentage
                    | SyntaxType::Number
                    | SyntaxType::Integer
                    | SyntaxType::Percentage
                    | SyntaxType::Angle
                    | SyntaxType::Resolution
            );
            if !computed_kind {
                return CustomValue::Borrowed(value);
            }
            if matches!(kind, SyntaxType::Length | SyntaxType::LengthPercentage)
                && zero_length_text(value)
            {
                return CustomValue::Borrowed("0px");
            }
            return match compute_item(ComponentRef::Type(*kind), value, limits, ctx) {
                Some(computed) => CustomValue::Owned(computed),
                None => CustomValue::Borrowed(value),
            };
        }
        PropertySyntax::Complex(_) => match matching_component(syntax, value, limits) {
            Some(matched) => matched,
            None => return CustomValue::Borrowed(value),
        },
    };
    if matched.multiplier == Multiplier::Single {
        return match compute_item(matched.item, value, limits, ctx) {
            Some(computed) => CustomValue::Owned(computed),
            None => CustomValue::Borrowed(value),
        };
    }
    compute_list(matched.item, matched.multiplier, value, limits, ctx)
}

fn zero_length_text(value: &str) -> bool {
    let trimmed = value.trim_ascii();
    matches!(
        trimmed.as_bytes().first().copied(),
        Some(b'0' | b'+' | b'-' | b'.')
    ) && crate::values::calc::parse_css_number(trimmed) == Some(0.0)
}

fn compute_item(
    item: ComponentRef<'_>,
    value: &str,
    limits: &StyleLimits,
    ctx: Option<&EvalContext>,
) -> Option<String> {
    let ComponentRef::Type(kind) = item else {
        return None;
    };
    match kind {
        SyntaxType::Length | SyntaxType::LengthPercentage => {
            compute_length_item(value, limits, ctx)
        }
        SyntaxType::Number | SyntaxType::Integer | SyntaxType::Percentage | SyntaxType::Angle => {
            let trimmed = value.trim_ascii();
            if !crate::values::calc::is_math_function(trimmed) {
                return None;
            }
            let default_ctx = EvalContext::default();
            let ctx = ctx.unwrap_or(&default_ctx);
            compute_math_item(kind, trimmed, ctx, limits)
        }
        SyntaxType::Resolution => {
            let resolution = crate::conditional::parse_resolution(value.trim_ascii(), limits)?;
            let mut out = String::new();
            crate::values::color::serialize::write_f32(&mut out, resolution);
            out.push_str("dppx");
            Some(out)
        }
        _ => None,
    }
}

fn compute_length_item(
    value: &str,
    limits: &StyleLimits,
    ctx: Option<&EvalContext>,
) -> Option<String> {
    let trimmed = value.trim_ascii();
    if zero_length_text(trimmed) {
        return Some("0px".to_owned());
    }
    let number = trimmed.strip_suffix("px");
    if number.is_some_and(|number| !number.contains('(')) {
        return None;
    }
    let px = crate::cssom::property_reg::font_relative_px(trimmed, ctx?, limits)?;
    let mut out = String::new();
    crate::values::color::serialize::write_f32(&mut out, px);
    out.push_str("px");
    Some(out)
}

fn compute_math_item(
    kind: SyntaxType,
    value: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<String> {
    let mut out = String::new();
    match kind {
        SyntaxType::Number | SyntaxType::Integer => {
            let number = crate::values::calc::eval_number(value, ctx, limits)?;
            if kind == SyntaxType::Integer && number.fract() != 0.0 {
                return None;
            }
            crate::values::color::serialize::write_f32(&mut out, number as f32);
        }
        SyntaxType::Percentage => {
            if !value.contains('%') {
                return None;
            }
            let fraction = crate::values::calc::eval_number_or_percentage(value, ctx, limits)?;
            crate::values::color::serialize::write_f32(&mut out, (fraction * 100.0) as f32);
            out.push('%');
        }
        SyntaxType::Angle => {
            let degrees = crate::values::calc::eval_angle(value, ctx, limits)?;
            crate::values::color::serialize::write_f32(&mut out, degrees as f32);
            out.push_str("deg");
        }
        _ => return None,
    }
    Some(out)
}

fn compute_list<'a>(
    item: ComponentRef<'_>,
    multiplier: Multiplier,
    value: &'a str,
    limits: &StyleLimits,
    ctx: Option<&EvalContext>,
) -> CustomValue<'a> {
    let Some(items) = list_items(value, multiplier, limits) else {
        return CustomValue::Borrowed(value);
    };
    let separator = if multiplier == Multiplier::Comma {
        ", "
    } else {
        " "
    };
    let mut out = String::new();
    for (index, part) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        let trimmed = part.trim_ascii();
        match compute_item(item, trimmed, limits, ctx) {
            Some(computed) => out.push_str(&computed),
            None => out.push_str(trimmed),
        }
    }
    CustomValue::Owned(out)
}

fn registered_initial(
    reg: Option<&PropertyRegistration>,
    current: CustomPropsId,
    atom: AtomId,
    pool: &mut StylePool,
) -> CustomPropsId {
    match reg.and_then(|reg| reg.initial_value.as_deref()) {
        Some(init) => pool.set_custom_prop(current, atom, init),
        None => pool.unset_custom_prop(current, atom),
    }
}

fn apply_custom_wide(
    wide: CssWideKeyword,
    atom: AtomId,
    reg: Option<&PropertyRegistration>,
    current: CustomPropsId,
    parent_custom: CustomPropsId,
    pool: &mut StylePool,
) -> CustomPropsId {
    match wide {
        CssWideKeyword::Inherit => inherit_custom_prop(pool, current, parent_custom, atom),
        CssWideKeyword::Initial => registered_initial(reg, current, atom, pool),
        _ => match reg {
            Some(reg) if !reg.inherits => registered_initial(Some(reg), current, atom, pool),
            _ => inherit_custom_prop(pool, current, parent_custom, atom),
        },
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn apply_custom_pass<'a>(
    state: &mut ApplyState,
    set: WinnerSet<'_, 'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
    names: CustomNames<'a>,
    atoms: &mut CustomAtoms,
) {
    let is_root = state.parent == StyleId::INITIAL;
    let inherited_custom = state.box_style.custom_props;
    let parent_custom = state.parent_box(pool).custom_props;
    if !registry.is_empty() {
        let cached = if is_root {
            None
        } else {
            pool.cached_inherited_custom_props(inherited_custom)
        };
        if let Some(cached) = cached {
            state.box_style.custom_props = cached;
        } else {
            let base = pool.deferred_custom_reset(inherited_custom);
            let short = base
                .filter(|_| !is_root)
                .and_then(|base| child_reset_chain(pool, registry, base, inherited_custom));
            match short {
                Some(reset) => state.box_style.custom_props = reset,
                None => apply_registered_props(state, registry, is_root, pool),
            }
            if !is_root {
                let reset = state.box_style.custom_props;
                pool.cache_inherited_custom_props(inherited_custom, reset);
                pool.cache_inherited_custom_props(reset, reset);
            }
        }
    }
    let reset_base = state.box_style.custom_props;
    let is_custom = |entry: &&WinnerEntry| entry.property == PropertyId::Custom;
    let many_custom = set
        .entries
        .iter()
        .filter(is_custom)
        .nth(CUSTOM_VIEW_MIN)
        .is_some();
    if many_custom {
        pool.open_custom_prop_view(state.box_style.custom_props);
    }
    let reg_map = if many_custom && registry.iter().len() > CEILING_MAP_MIN {
        let mut map = TextMap::default();
        for reg in registry.iter() {
            map.insert(reg.name.as_str(), reg);
        }
        Some(map)
    } else {
        None
    };
    let seen_epoch = state.cold.begin_custom_seen();
    let mut chosen: Vec<CustomChoice<'a, '_>> = Vec::new();
    let mut ceilings: CeilingTable<AtomId> = CeilingTable::new();
    for entry in set.entries.iter().rev() {
        if entry.property != PropertyId::Custom {
            continue;
        }
        let Some(decl) = set.sources.decl(*entry) else {
            continue;
        };
        let Some(name) = names.get(decl.custom_id) else {
            continue;
        };
        let atom = atoms.get(decl.custom_id, name, pool);
        if state.cold.custom_seen(atom, seen_epoch) {
            continue;
        }
        if !ceilings.allows(atom, entry.key) {
            continue;
        }
        let wide = match parse_css_wide(decl.value) {
            Some(
                wide @ (CssWideKeyword::RevertRule
                | CssWideKeyword::Revert
                | CssWideKeyword::RevertLayer),
            ) => {
                ceilings.set(atom, rollback_ceiling(entry.key, wide));
                continue;
            }
            other => other,
        };
        let reg = match &reg_map {
            Some(map) => map.get(name).copied(),
            None => registry.get(name),
        };
        state.cold.mark_custom_seen(atom, seen_epoch);
        match wide {
            Some(wide) => {
                let current = state.box_style.custom_props;
                state.box_style.custom_props =
                    apply_custom_wide(wide, atom, reg, current, parent_custom, pool);
            }
            None => {
                let kind = entry.src & !SRC_INDEX_MASK;
                let memo = matches!(kind, SRC_EAGER | SRC_LAZY).then_some(decl.custom_id);
                chosen.push(CustomChoice {
                    atom,
                    name,
                    raw: decl.value,
                    memo,
                    reg,
                    has_substitution: decl.has_substitution,
                });
            }
        }
    }
    let needs_ctx = chosen.iter().any(|choice| {
        choice
            .reg
            .is_some_and(|reg| reg.syntax.needs_length_context())
    });
    let mut env = env;
    let mut line_ratio = 1.2;
    if needs_ctx && env.font_relative {
        let mut units = FontUnits::default();
        for choice in &chosen {
            if choice
                .reg
                .is_some_and(|reg| reg.syntax.needs_length_context())
            {
                units.merge(scan_font_units(choice.raw, limits));
            }
        }
        line_ratio = state.fill_metrics(&mut env, pool, units, false);
    }
    let ctx = needs_ctx.then(|| state.eval_ctx(state.box_style.font_size, env, line_ratio));
    let base_custom = state.box_style.custom_props;
    let has_substitution = chosen.iter().any(|choice| choice.has_substitution);
    let current = if has_substitution {
        apply_custom_graph(
            &chosen,
            (base_custom, parent_custom),
            limits,
            pool,
            atoms,
            ctx.as_ref(),
            set.sources,
        )
    } else {
        apply_custom_literals(&chosen, base_custom, limits, pool, atoms, ctx.as_ref())
    };
    state.box_style.custom_props = current;
    if !registry.is_empty() {
        pool.defer_custom_reset(current, reset_base);
    }
}

/// Chain a child inherits: the nodes above `base` minus non-inherited registered properties.
/// Nodes below the deepest dropped one are shared with the parent chain.
fn child_reset_chain(
    pool: &mut StylePool,
    registry: &PropertyRegistry,
    base: CustomPropsId,
    current: CustomPropsId,
) -> Option<CustomPropsId> {
    let mut kept: InlineVec<(AtomId, Option<AtomId>, bool), 4> = InlineVec::new();
    let mut at = current;
    let mut shared = current;
    let mut rebuilt = 0;
    while at != base {
        let (parent, name, value, taint) = pool.custom_prop_entry(at)?;
        let non_inherited = registry
            .get(pool.atom_text(name))
            .is_some_and(|reg| !reg.inherits);
        if non_inherited {
            shared = parent;
            rebuilt = kept.len();
        } else {
            kept.push((name, value, taint));
        }
        at = parent;
    }
    let mut out = shared;
    for &(name, value, taint) in kept.iter().take(rebuilt).rev() {
        out = pool.push_custom_prop(out, name, value, taint);
    }
    Some(out)
}

#[inline(never)]
fn apply_custom_literals<'a>(
    chosen: &[CustomChoice<'a, '_>],
    mut current: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    atoms: &mut CustomAtoms,
    ctx: Option<&EvalContext>,
) -> CustomPropsId {
    for choice in chosen.iter().rev() {
        let CustomChoice {
            atom,
            raw,
            memo,
            reg,
            ..
        } = *choice;
        current = match reg {
            Some(reg) => {
                if !PropertyRegistry::validate_value(&reg.syntax, raw, limits) {
                    current
                } else {
                    pool.try_set_expanded_custom_prop(
                        current,
                        atom,
                        registered_value(&reg.syntax, raw, limits, ctx).as_str(),
                        false,
                    )
                }
            }
            None => atoms.apply_value(memo, raw, current, atom, pool),
        };
    }
    current
}

#[cold]
#[inline(never)]
fn seed_cyclic<'a>(
    chosen: &[CustomChoice<'a, '_>],
    cyclic: &[bool],
    resolved: &mut [Option<ResolvedCustom<'a>>],
) {
    for ((slot, choice), &is_cyclic) in resolved.iter_mut().zip(chosen).zip(cyclic) {
        if is_cyclic {
            *slot = Some(invalid_custom(choice.reg));
        }
    }
}

#[cold]
#[inline(never)]
fn apply_custom_graph<'a>(
    chosen: &[CustomChoice<'a, '_>],
    bases: (CustomPropsId, CustomPropsId),
    limits: &StyleLimits,
    pool: &mut StylePool,
    atoms: &mut CustomAtoms,
    ctx: Option<&EvalContext>,
    sources: &WinnerSources<'_>,
) -> CustomPropsId {
    let (base_custom, parent_custom) = bases;
    let (name_to_node, edges) = build_custom_graph(chosen, sources);
    let cyclic = find_cyclic_components(&edges);
    let n = chosen.len();
    let mut resolved: InlineVec<Option<ResolvedCustom<'a>>, 8> = InlineVec::new();
    resolved.resize_with(n, || None);
    seed_cyclic(chosen, &cyclic, &mut resolved);
    let mut resolved_tainted = InlineVec::<bool, 8>::from_elem(false, n);
    let mut remaining = InlineVec::<usize, 8>::from_elem(0usize, n);
    let mut dependents: DepEdges = InlineVec::from_elem(InlineVec::new(), n);
    for (index, (&is_cyclic, edge)) in cyclic.iter().zip(edges.iter()).enumerate() {
        if is_cyclic {
            continue;
        }
        let mut count = 0usize;
        for &(dep, guard) in edge {
            if guard.is_some_and(|guard| !cyclic.get(guard).copied().unwrap_or(false)) {
                continue;
            }
            if cyclic.get(dep).copied().unwrap_or(true) {
                continue;
            }
            count += 1;
            if let Some(list) = dependents.get_mut(dep) {
                list.push(index);
            }
        }
        set_slot(&mut remaining, index, count);
    }
    let mut queue: InlineVec<usize, 8> = InlineVec::new();
    for (index, (&is_cyclic, &rem)) in cyclic.iter().zip(remaining.iter()).enumerate() {
        if !is_cyclic && rem == 0 {
            queue.push(index);
        }
    }
    let mut head = 0usize;
    while let Some(&index) = queue.get(head) {
        head += 1;
        let Some(&choice) = chosen.get(index) else {
            continue;
        };
        let (raw, reg, substitutes) = (choice.raw, choice.reg, choice.has_substitution);
        let (outcome, tainted) = {
            let lookup = |lookup_name: &str| -> Option<&str> {
                if let Some(dep) = name_to_node.node(lookup_name) {
                    return match resolved.get(dep)?.as_ref()? {
                        ResolvedCustom::Value(value) => Some(value.as_str()),
                        ResolvedCustom::Unset => None,
                        ResolvedCustom::RestoreRegistered => {
                            pool.get_custom_prop(base_custom, chosen.get(dep)?.atom)
                        }
                        ResolvedCustom::Wide(wide) => {
                            let choice = chosen.get(dep)?;
                            match wide {
                                CssWideKeyword::Inherit => {
                                    pool.get_custom_prop(parent_custom, choice.atom)
                                }
                                CssWideKeyword::Initial => {
                                    choice.reg.and_then(|reg| reg.initial_value.as_deref())
                                }
                                _ => match choice.reg {
                                    Some(reg) if !reg.inherits => reg.initial_value.as_deref(),
                                    _ => pool.get_custom_prop(parent_custom, choice.atom),
                                },
                            }
                        }
                    };
                }
                let lookup_atom = pool.lookup_atom(lookup_name)?;
                pool.get_custom_prop(base_custom, lookup_atom)
            };
            let attr = |name: &str| sources.attrs.get(name);
            let custom_tainted = |lookup_name: &str| {
                if let Some(dep) = name_to_node.node(lookup_name) {
                    if matches!(
                        resolved.get(dep).and_then(|slot| slot.as_ref()),
                        Some(ResolvedCustom::RestoreRegistered)
                    ) {
                        return chosen.get(dep).is_some_and(|choice| {
                            pool.has_custom_taint()
                                && pool.custom_prop_tainted(base_custom, choice.atom)
                        });
                    }
                    return resolved_tainted.get(dep).copied().unwrap_or(false);
                }
                pool.has_custom_taint()
                    && pool
                        .lookup_atom(lookup_name)
                        .is_some_and(|atom| pool.custom_prop_tainted(base_custom, atom))
            };
            let custom_sources = Sources {
                custom: &lookup,
                attr: &attr,
                custom_tainted: &custom_tainted,
            };
            resolve_custom_value(raw, reg, &custom_sources, limits, ctx, substitutes)
        };
        let tainted = tainted && matches!(&outcome, ResolvedCustom::Value(_));
        set_slot(&mut resolved_tainted, index, tainted);
        set_slot(&mut resolved, index, Some(outcome));
        if let Some(list) = dependents.get(index) {
            for &dependent in list {
                let rem = remaining.get(dependent).copied().unwrap_or(0);
                let next = rem.saturating_sub(1);
                set_slot(&mut remaining, dependent, next);
                if next == 0 {
                    queue.push(dependent);
                }
            }
        }
    }
    let mut current = base_custom;
    for (index, choice) in chosen.iter().enumerate().rev() {
        let CustomChoice {
            atom,
            memo,
            reg,
            has_substitution,
            ..
        } = *choice;
        let outcome = match resolved.get_mut(index).and_then(|slot| slot.take()) {
            Some(outcome) => outcome,
            None => invalid_custom(reg),
        };
        let tainted = resolved_tainted.get(index).copied().unwrap_or(false);
        current = match outcome {
            ResolvedCustom::Unset => pool.unset_custom_prop(current, atom),
            ResolvedCustom::RestoreRegistered => current,
            ResolvedCustom::Wide(wide) => {
                apply_custom_wide(wide, atom, reg, current, parent_custom, pool)
            }
            ResolvedCustom::Value(value) => {
                if has_substitution {
                    pool.try_set_expanded_custom_prop(current, atom, value.as_str(), tainted)
                } else if let Some(reg) = reg {
                    pool.try_set_expanded_custom_prop(
                        current,
                        atom,
                        registered_value(&reg.syntax, value.as_str(), limits, ctx).as_str(),
                        false,
                    )
                } else {
                    atoms.apply_value(memo, value.as_str(), current, atom, pool)
                }
            }
        };
    }
    current
}

fn inherit_custom_prop(
    pool: &mut StylePool,
    current: CustomPropsId,
    parent_custom: CustomPropsId,
    atom: AtomId,
) -> CustomPropsId {
    let inherited = pool.get_custom_prop(parent_custom, atom);
    let tainted = pool.custom_prop_tainted(parent_custom, atom);
    if pool.get_custom_prop(current, atom) == inherited
        && pool.custom_prop_tainted(current, atom) == tainted
    {
        return current;
    }
    let Some(value) = inherited else {
        return pool.unset_custom_prop(current, atom);
    };
    let copied = value.to_owned();
    pool.set_custom_prop_tainted(current, atom, &copied, tainted)
}

#[cfg(test)]
thread_local! {
    static REGISTRY_WALK_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static VAR_SUBSTITUTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Registry registrations walked by the registered-property reset so far.
#[cfg(test)]
pub(crate) fn registry_walk_steps() -> usize {
    REGISTRY_WALK_STEPS.with(|steps| steps.get())
}

/// Zero the registered-property walk counter.
#[cfg(test)]
pub(crate) fn reset_registry_walk_steps() {
    REGISTRY_WALK_STEPS.with(|steps| steps.set(0));
}

#[cold]
#[inline(never)]
fn apply_registered_props(
    state: &mut ApplyState,
    registry: &PropertyRegistry,
    is_root: bool,
    pool: &mut StylePool,
) {
    pool.open_custom_prop_view(state.box_style.custom_props);
    for reg in registry.iter() {
        #[cfg(test)]
        REGISTRY_WALK_STEPS.with(|steps| steps.set(steps.get() + 1));
        let atom = pool.intern_atom(&reg.name);
        let current = state.box_style.custom_props;
        let next = if !reg.inherits {
            match reg.initial_value.as_deref() {
                Some(init) => pool.set_custom_prop(current, atom, init),
                None => pool.unset_custom_prop(current, atom),
            }
        } else if is_root && pool.get_custom_prop(current, atom).is_none() {
            match reg.initial_value.as_deref() {
                Some(init) => pool.set_custom_prop(current, atom, init),
                None => current,
            }
        } else {
            current
        };
        state.box_style.custom_props = next;
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_early_property<'a>(
    state: &mut ApplyState,
    set: WinnerSet<'_, 'a>,
    early_indices: &[u32],
    prop: PropertyId,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) -> bool {
    let mut ceilings: Option<Box<CeilingTable<PropertyId>>> = None;
    for &raw_idx in early_indices.iter().rev() {
        let Some(entry) = set.entries.get(raw_idx as usize) else {
            continue;
        };
        if entry.property != prop
            || ceilings
                .as_deref()
                .is_some_and(|c| !c.allows(prop, entry.key))
        {
            continue;
        }
        if decide_early_entry(
            state,
            entry,
            prop,
            env,
            limits,
            pool,
            scratch,
            &mut ceilings,
            set,
        ) {
            return true;
        }
    }
    false
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn apply_early_pass<'a>(
    state: &mut ApplyState,
    set: WinnerSet<'_, 'a>,
    early_indices: &[u32],
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) {
    let mut mask = 0u8;
    for &raw_idx in early_indices {
        if let Some(entry) = set.entries.get(raw_idx as usize) {
            mask |= early_bit(entry.property);
        }
    }
    let stage = [
        PropertyId::WritingMode,
        PropertyId::Direction,
        PropertyId::Zoom,
        PropertyId::FontSize,
        PropertyId::FontFamily,
        PropertyId::ColorScheme,
    ];
    for prop in stage {
        if mask & early_bit(prop) != 0
            && apply_early_property(state, set, early_indices, prop, env, limits, pool, scratch)
        {
            state.early_seen |= early_bit(prop);
        }
        if prop == PropertyId::FontSize
            && state.specified_zoom != 1.0
            && state.early_seen & early_bit(PropertyId::FontSize) == 0
        {
            state.rescale_inherited_font_size();
        }
    }
    if let Some(index) = font_size_keyword(state.box_style.flags) {
        let monospace = state.box_style.generic_family == GenericFamily::Monospace
            && state.box_style.flags & FLAG_LONE_GENERIC != 0;
        if state.keyword_font_size {
            state.box_style.font_size =
                parse::font_size_keyword_px(index, monospace) * state.effective_zoom;
        } else {
            let parent_mono = state.parent_box(pool).generic_family == GenericFamily::Monospace
                && state.parent_box(pool).flags & FLAG_LONE_GENERIC != 0;
            if monospace != parent_mono {
                state.box_style.font_size *= parse::font_size_keyword_px(index, monospace)
                    / parse::font_size_keyword_px(index, parent_mono);
            }
        }
    }
    let mut env = env;
    if state.is_root {
        env.root_font_size = state.own_root_font_size();
    }
    if mask & early_bit(PropertyId::LineHeight) != 0
        && apply_early_property(
            state,
            set,
            early_indices,
            PropertyId::LineHeight,
            env,
            limits,
            pool,
            scratch,
        )
    {
        state.early_seen |= early_bit(PropertyId::LineHeight);
    }
}

fn apply_early_compiled(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    env: ResolveEnv,
    pool: &mut StylePool,
) -> bool {
    match (entry.property, entry.compiled) {
        (PropertyId::WritingMode, CompiledValue::WritingMode(wm)) => {
            state.box_style.writing_mode = wm;
            true
        }
        (PropertyId::Direction, CompiledValue::Direction(dir)) => {
            state.box_style.direction = dir;
            true
        }
        (PropertyId::FontSize, compiled) => apply_early_font_size(state, compiled, env, pool),
        (PropertyId::FontFamily, CompiledValue::FontFamily(generic)) => {
            state.box_style.font_family = FontFamilyId(0);
            state.box_style.generic_family = generic;
            state.box_style.flags |= FLAG_LONE_GENERIC;
            true
        }
        (PropertyId::LineHeight, compiled) => {
            if state.effective_zoom != 1.0 {
                apply_compiled::<true>(state, PropertyId::LineHeight, compiled, &env, pool)
            } else {
                apply_compiled::<false>(state, PropertyId::LineHeight, compiled, &env, pool)
            }
        }
        _ => false,
    }
}

fn apply_early_font_size(
    state: &mut ApplyState,
    compiled: CompiledValue,
    env: ResolveEnv,
    pool: &StylePool,
) -> bool {
    let zoom = state.effective_zoom;
    let parent_px = state.parent_font_size(pool) * state.specified_zoom;
    let px = match compiled {
        CompiledValue::Px(v) if v >= 0.0 && v.is_finite() => zoomed(v, zoom).max(0.0),
        CompiledValue::Pct(v) if v >= 0.0 && v.is_finite() => parent_px * (v / 100.0),
        CompiledValue::Em(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(parent_px)) as f32).max(0.0)
        }
        CompiledValue::Rem(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.root_font_size) * f64::from(zoom)) as f32).max(0.0)
        }
        CompiledValue::Vw(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.viewport_width) / 100.0 * f64::from(zoom)) as f32)
                .max(0.0)
        }
        CompiledValue::Vh(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.viewport_height) / 100.0 * f64::from(zoom)) as f32)
                .max(0.0)
        }
        _ => return false,
    };
    if px.is_nan() {
        return false;
    }
    state.set_font_size(px);
    let keeps_keyword = matches!(compiled, CompiledValue::Pct(_) | CompiledValue::Em(_))
        && font_size_keyword(state.parent_box(pool).flags).is_some();
    if !keeps_keyword {
        set_font_size_keyword(&mut state.box_style.flags, None);
    }
    true
}

/// Intern a font family list once per distinct source text.
fn apply_font_family(state: &mut ApplyState, value: &str, pool: &mut StylePool) -> bool {
    if let Some(&(id, generic, lone)) = state.cold.font_families.get(value) {
        set_font_family(state, id, generic, lone);
        return true;
    }
    let Some((names, generic, lone)) = parse::parse_font_family(value) else {
        return false;
    };
    let id = pool.intern_font_families(names);
    if value.len() <= FONT_FAMILY_KEY_MAX && state.cold.font_families.len() < FONT_FAMILY_CACHE_MAX
    {
        state
            .cold
            .font_families
            .insert(value.to_owned(), (id, generic, lone));
    }
    set_font_family(state, id, generic, lone);
    true
}

fn set_font_family(state: &mut ApplyState, id: FontFamilyId, generic: GenericFamily, lone: bool) {
    state.box_style.font_family = id;
    state.box_style.generic_family = generic;
    let bit = if lone { FLAG_LONE_GENERIC } else { 0 };
    state.box_style.flags = (state.box_style.flags & !FLAG_LONE_GENERIC) | bit;
}

fn decl_alias(prop: PropertyId, custom_id: u32) -> u32 {
    if prop == PropertyId::Custom {
        parse::ALIAS_NONE
    } else {
        custom_id
    }
}

#[inline(never)]
fn apply_early_resolved(
    state: &mut ApplyState,
    prop: PropertyId,
    resolved: &str,
    alias: u32,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, limits) = (&vc.eval, vc.limits);
    match prop {
        PropertyId::WritingMode => {
            let parsed = if alias == parse::ALIAS_WEBKIT_WRITING_MODE {
                parse::parse_webkit_writing_mode(resolved)
            } else {
                parse::parse_writing_mode(resolved)
            };
            match parsed {
                Some(wm) => {
                    state.box_style.writing_mode = wm;
                    true
                }
                None => false,
            }
        }
        PropertyId::Direction => match parse::parse_direction(resolved) {
            Some(dir) => {
                state.box_style.direction = dir;
                true
            }
            None => false,
        },
        PropertyId::Zoom => {
            let ext_ctx = ext::ExtCtx {
                eval: ctx,
                dark_mode: false,
                limits,
                writing_mode: state.box_style.writing_mode,
                parent_ext: ExtId(0),
            };
            let Some(value) = parse_ext(PropertyId::Zoom, resolved, pool, &ext_ctx) else {
                return false;
            };
            let ext::ExtValue::Number(specified) = &value else {
                return false;
            };
            if !specified.is_finite() || *specified <= 0.0 {
                return false;
            }
            let specified = *specified;
            state.set_zoom(specified, pool);
            state.set_ext(PropertyId::Zoom, value, pool);
            true
        }
        PropertyId::FontSize => {
            let parent_px = state.parent_font_size(pool) * state.specified_zoom;
            match parse::parse_font_size(resolved, parent_px, ctx, limits) {
                Some(px) => {
                    state.set_font_size(px);
                    let trimmed = resolved.trim_ascii();
                    let keyword = parse::font_size_keyword(trimmed);
                    state.keyword_font_size = keyword.is_some();
                    let parent_keyword = font_size_keyword(state.parent_box(pool).flags).is_some();
                    if keyword.is_some() {
                        set_font_size_keyword(&mut state.box_style.flags, keyword);
                    } else if !parent_keyword || !parse::font_size_keeps_keyword(trimmed) {
                        let floor = parent_keyword && parse::font_size_uses_keyword_floor(trimmed);
                        set_font_size_keyword(&mut state.box_style.flags, None);
                        if floor {
                            state.box_style.flags |= FLAG_FONT_SIZE_FLOOR;
                        }
                    }
                    true
                }
                None => false,
            }
        }
        PropertyId::FontFamily => apply_font_family(state, resolved, pool),
        PropertyId::ColorScheme => match parse::parse_color_scheme(resolved) {
            Some(value) => {
                let mask = FLAG_COLOR_SCHEME_MASK;
                state.box_style.flags = (state.box_style.flags & !mask)
                    | (u32::from(value.bits) << FLAG_COLOR_SCHEME_SHIFT);
                let id = pool.intern_font_families(value.names);
                state.rare_mut(pool).color_scheme = id;
                true
            }
            None => false,
        },
        PropertyId::LineHeight => {
            match parse::parse_line_height(resolved, state.box_style.font_size, ctx, limits) {
                Some(value) => {
                    state.box_style.line_height = value;
                    true
                }
                None => false,
            }
        }
        _ => false,
    }
}

#[inline(always)]
fn set<T>(slot: &mut T, value: T) -> bool {
    *slot = value;
    true
}

/// Pick the first slot when `prop == first`, else the second.
fn pick<'a, T>(prop: PropertyId, first: PropertyId, a: &'a mut T, b: &'a mut T) -> &'a mut T {
    if prop == first {
        a
    } else {
        b
    }
}

#[inline(always)]
fn scaled(value: f32, factor: f64) -> LengthPct {
    LengthPct::Px(clamp_length_px((f64::from(value) * factor) as f32))
}

#[inline(always)]
fn zoomed(value: f32, zoom: f32) -> f32 {
    if zoom == 1.0 {
        value
    } else {
        clamp_length_px(value * zoom)
    }
}

/// Font size `em` resolves against, in the order the cascade sets it.
#[inline]
fn em_font_size(s: &ApplyState, prop: PropertyId, pool: &StylePool) -> f32 {
    if prop == PropertyId::FontSize {
        s.parent_font_size(pool)
    } else {
        s.box_style.font_size
    }
}

#[inline(never)]
fn apply_compiled<const ZOOMED: bool>(
    s: &mut ApplyState,
    prop: PropertyId,
    value: CompiledValue,
    env: &ResolveEnv,
    pool: &mut StylePool,
) -> bool {
    use CompiledValue::*;
    match value {
        Raw | RawNoVar | Wide(_) => false,
        None => apply_compiled_none(s, prop, pool),
        EmptyContent => {
            prop == PropertyId::Content && apply_compiled_content(s, ContentValue::text(""), pool)
        }
        Color(rgba) => apply_compiled_color(s, prop, ColorRef::from_rgba8(rgba), pool),
        CurrentColor => apply_compiled_color(s, prop, ColorRef::CURRENT, pool),
        Px(_) | Pct(_) | Em(_) | Rem(_) | Vw(_) | Vh(_) => {
            let zoom = s.effective_zoom;
            let length = match value {
                Px(v) if ZOOMED => LengthPct::Px(zoomed(v, zoom)),
                Px(v) => LengthPct::Px(v),
                Pct(v) => LengthPct::Pct(v),
                Em(v) => scaled(v, f64::from(em_font_size(s, prop, pool))),
                Rem(v) if ZOOMED => scaled(v, f64::from(env.root_font_size) * f64::from(zoom)),
                Rem(v) => scaled(v, f64::from(env.root_font_size)),
                Vw(v) if ZOOMED => {
                    scaled(v, f64::from(env.viewport_width) / 100.0 * f64::from(zoom))
                }
                Vw(v) => scaled(v, f64::from(env.viewport_width) / 100.0),
                Vh(v) if ZOOMED => {
                    scaled(v, f64::from(env.viewport_height) / 100.0 * f64::from(zoom))
                }
                Vh(v) => scaled(v, f64::from(env.viewport_height) / 100.0),
                _ => return false,
            };
            apply_compiled_length(s, prop, length, pool)
        }
        Num(v) => apply_compiled_num(s, prop, v, pool),
        Int(v) => apply_compiled_int(s, prop, v, pool),
        Auto | Normal | MinContent | MaxContent | FitContent => {
            apply_compiled_keyword(s, prop, value, pool)
        }
        Display(x) => {
            s.box_style.display = x;
            s.box_style.flags &= !FLAG_WEBKIT_BOX;
            true
        }
        Position(x) => set(&mut s.box_style.position, x),
        Float(x) => set(&mut s.box_style.float, x),
        Clear(x) => set(&mut s.box_style.clear, x),
        BoxSizing(x) => set(&mut s.box_style.box_sizing, x),
        WritingMode(x) => set(&mut s.box_style.writing_mode, x),
        TextOrientation(x) => set(&mut s.box_style.text_orientation, x),
        Direction(x) => set(&mut s.box_style.direction, x),
        Overflow(x) => match prop {
            PropertyId::OverflowX => set(&mut s.box_style.overflow_x, x),
            PropertyId::OverflowY => set(&mut s.box_style.overflow_y, x),
            _ => false,
        },
        TextAlign(x) => set(&mut s.box_style.text_align, x),
        WhiteSpace(x) => set(&mut s.box_style.white_space, x),
        TextWrap(x) => set(&mut s.box_style.text_wrap, x),
        WordBreak(x) => set(&mut s.box_style.word_break, x),
        OverflowWrap(x) => set(&mut s.box_style.overflow_wrap, x),
        LineBreak(x) => set(&mut s.box_style.line_break, x),
        BorderStyle(x) => apply_compiled_border_style(s, prop, x, pool),
        Visibility(_) | BlendMode(_) | FlexDirection(_) | FlexWrap(_) | TableLayout(_)
        | BorderCollapse(_) | CaptionSide(_) | ListStyle(_) | GridAutoFlow(_) => {
            apply_compiled_rare(s, value, pool)
        }
        Align(x) => apply_compiled_align(s, prop, x, pool),
        FontStyle(x) => set(&mut s.box_style.font_style, x),
        FontFamily(x) => {
            s.box_style.font_family = FontFamilyId(0);
            s.box_style.flags |= FLAG_LONE_GENERIC;
            set(&mut s.box_style.generic_family, x)
        }
    }
}

#[inline(never)]
fn apply_compiled_rare(s: &mut ApplyState, value: CompiledValue, pool: &StylePool) -> bool {
    use CompiledValue::*;
    match value {
        Visibility(x) => set_paint!(s, pool, visibility, x),
        BlendMode(x) => set_paint!(s, pool, mix_blend_mode, x),
        FlexDirection(x) => set_rare!(s, pool, flex_direction, x),
        FlexWrap(x) => set_rare!(s, pool, flex_wrap, x),
        TableLayout(x) => set_rare!(s, pool, table_layout, x),
        BorderCollapse(x) => set_rare!(s, pool, border_collapse, x),
        CaptionSide(x) => set_rare!(s, pool, caption_side, x),
        ListStyle(x) => set_rare!(s, pool, list_style_type, x),
        GridAutoFlow(x) => set_grid!(s, pool, auto_flow, x),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_none(s: &mut ApplyState, prop: PropertyId, pool: &mut StylePool) -> bool {
    use PropertyId::*;
    match prop {
        Content => apply_compiled_content(s, ContentValue::None, pool),
        TextDecorationLine => set_paint!(s, pool, text_decoration_line, 0),
        BoxShadow => clear_effects(
            s,
            pool,
            |fx| fx.box_shadows.is_empty(),
            |fx| fx.box_shadows.clear(),
        ),
        TextShadow => clear_effects(
            s,
            pool,
            |fx| fx.text_shadows.is_empty(),
            |fx| fx.text_shadows.clear(),
        ),
        Transform => clear_effects(
            s,
            pool,
            |fx| fx.transforms.is_empty(),
            |fx| fx.transforms.clear(),
        ),
        Filter => clear_effects(s, pool, |fx| fx.filters.is_empty(), |fx| fx.filters.clear()),
        BackgroundImage => clear_effects(
            s,
            pool,
            |fx| fx.background_images.is_empty(),
            |fx| fx.background_images.clear(),
        ),
        ClipPath => clear_effects(
            s,
            pool,
            |fx| fx.clip_path.is_none(),
            |fx| fx.clip_path = None,
        ),
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn clear_effects(
    s: &mut ApplyState,
    pool: &StylePool,
    is_empty: fn(&EffectsStyle) -> bool,
    clear: fn(&mut EffectsStyle),
) -> bool {
    if is_empty(s.effects_ref(pool)) {
        return true;
    }
    clear(s.effects_mut(pool));
    true
}

#[inline(never)]
fn apply_compiled_content(s: &mut ApplyState, content: ContentValue, pool: &mut StylePool) -> bool {
    let id = pool.intern_content(content);
    set_rare!(s, pool, content, id)
}

/// Generate a compare-then-write setter that clones the cold struct only on change.
macro_rules! set_cold_field {
    ($name:ident, $ty:ty, $value:ident, $prop:ident, $ref:ident, $mut:ident, $($pat:pat => $field:ident $( [ $i:expr ] )? ),+ $(,)?) => {
        #[inline(never)]
        fn $name(s: &mut ApplyState, pool: &StylePool, $prop: PropertyId, $value: $ty) -> bool {
            let same = match $prop {
                $( $pat => s.$ref(pool).$field $( [ $i ] )? == $value, )+
                _ => return false,
            };
            if same {
                return true;
            }
            let r = s.$mut(pool);
            match $prop {
                $( $pat => r.$field $( [ $i ] )? = $value, )+
                _ => {}
            }
            true
        }
    };
}

set_cold_field!(set_rare_auto, LengthPctAuto, value, prop, rare_ref, rare_mut,
    PropertyId::Top => inset[0], PropertyId::Right => inset[1],
    PropertyId::Bottom => inset[2], PropertyId::Left => inset[3],
    PropertyId::MinWidth => min_width, PropertyId::MinHeight => min_height,
    PropertyId::MaxWidth => max_width, PropertyId::MaxHeight => max_height,
    PropertyId::FlexBasis => flex_basis);

set_cold_field!(set_rare_pct, LengthPct, length, prop, rare_ref, rare_mut,
    PropertyId::LetterSpacing => letter_spacing, PropertyId::WordSpacing => word_spacing);

set_cold_field!(set_border_color_at, ColorRef, value, prop, paint_ref, paint_mut,
    PropertyId::BorderTopColor => border_color[side_idx(prop)],
    PropertyId::BorderRightColor => border_color[side_idx(prop)],
    PropertyId::BorderBottomColor => border_color[side_idx(prop)],
    PropertyId::BorderLeftColor => border_color[side_idx(prop)]);

set_cold_field!(set_border_style_at, BorderStyle, value, prop, paint_ref, paint_mut,
    PropertyId::BorderTopStyle => border_style[side_idx(prop)],
    PropertyId::BorderRightStyle => border_style[side_idx(prop)],
    PropertyId::BorderBottomStyle => border_style[side_idx(prop)],
    PropertyId::BorderLeftStyle => border_style[side_idx(prop)]);

set_cold_field!(set_border_radius_at, CornerRadius, corner, prop, paint_ref, paint_mut,
    PropertyId::BorderTopLeftRadius => border_radius[corner_idx(prop)],
    PropertyId::BorderTopRightRadius => border_radius[corner_idx(prop)],
    PropertyId::BorderBottomRightRadius => border_radius[corner_idx(prop)],
    PropertyId::BorderBottomLeftRadius => border_radius[corner_idx(prop)]);

#[inline(never)]
fn apply_compiled_color(
    s: &mut ApplyState,
    prop: PropertyId,
    color: ColorRef,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        Color => {
            let color = if color.is_current() {
                s.parent_paint(pool).color
            } else {
                color
            };
            s.current_color = color;
            s.color_settled = true;
            if s.paint_ref(pool).color == color {
                return true;
            }
            s.paint_mut(pool).color = color;
            true
        }
        BackgroundColor => {
            if color.is_current() {
                s.bg_is_current = true;
                true
            } else {
                s.bg_is_current = false;
                set_paint!(s, pool, background_color, color)
            }
        }
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => {
            set_border_color_at(s, pool, prop, color)
        }
        OutlineColor => set_paint!(s, pool, outline_color, color),
        TextDecorationColor => set_paint!(s, pool, text_decoration_color, color),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_border_style(
    s: &mut ApplyState,
    prop: PropertyId,
    style: BorderStyle,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle => {
            set_border_style_at(s, pool, prop, style)
        }
        OutlineStyle => {
            if style == BorderStyle::Hidden {
                false
            } else {
                set_paint!(s, pool, outline_style, OutlineStyleValue::Style(style))
            }
        }
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn apply_compiled_align(
    s: &mut ApplyState,
    prop: PropertyId,
    align: AlignValue,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        AlignContent => set_rare!(s, pool, align_content, align),
        AlignItems => set_rare!(s, pool, align_items, align),
        AlignSelf => set_rare!(s, pool, align_self, align),
        JustifyContent => set_rare!(s, pool, justify_content, align),
        JustifyItems => set_rare!(s, pool, justify_items, align),
        JustifySelf => set_rare!(s, pool, justify_self, align),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_num(s: &mut ApplyState, prop: PropertyId, value: f32, pool: &StylePool) -> bool {
    use PropertyId::*;
    match prop {
        Opacity => set_paint!(s, pool, opacity, value.clamp(0.0, 1.0)),
        FlexGrow => set_rare!(s, pool, flex_grow, value.max(0.0)),
        FlexShrink => set_rare!(s, pool, flex_shrink, value.max(0.0)),
        TabSize => set_rare!(s, pool, tab_size, TabSizeValue::Number(value.max(0.0))),
        FontWeight => set(&mut s.box_style.font_weight, value.clamp(1.0, 1000.0)),
        LineHeight => set(
            &mut s.box_style.line_height,
            LineHeightValue::Number(value.max(0.0)),
        ),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_int(s: &mut ApplyState, prop: PropertyId, value: i32, pool: &StylePool) -> bool {
    use PropertyId::*;
    match prop {
        FontWeight => set(
            &mut s.box_style.font_weight,
            (value as f32).clamp(1.0, 1000.0),
        ),
        ZIndex => set_rare!(s, pool, z_index, Some(value)),
        Order => set_rare!(s, pool, order, value),
        ColumnCount if value >= 1 => set_rare!(s, pool, column_count, value),
        Orphans | Widows => {
            if value < 1 {
                return false;
            }
            if prop == Orphans {
                set_rare!(s, pool, orphans, value)
            } else {
                set_rare!(s, pool, widows, value)
            }
        }
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_keyword(
    s: &mut ApplyState,
    prop: PropertyId,
    value: CompiledValue,
    pool: &mut StylePool,
) -> bool {
    use CompiledValue::*;
    use PropertyId::*;
    match value {
        Normal => match prop {
            LineHeight => set(&mut s.box_style.line_height, LineHeightValue::Normal),
            LetterSpacing => set_rare!(s, pool, letter_spacing, LengthPct::Px(0.0)),
            WordSpacing => set_rare!(s, pool, word_spacing, LengthPct::Px(0.0)),
            Content => apply_compiled_content(s, ContentValue::Normal, pool),
            _ => false,
        },
        Auto => match prop {
            ZIndex => set_rare!(s, pool, z_index, Option::None),
            ColumnCount => set_rare!(s, pool, column_count, 0),
            ColumnWidth => set_rare!(s, pool, column_width, Option::None),
            _ => set_length_auto(s, prop, LengthPctAuto::Auto, pool),
        },
        MinContent if has_flag(prop, PF_SIZING) => {
            set_length_auto(s, prop, LengthPctAuto::MinContent, pool)
        }
        MaxContent if has_flag(prop, PF_SIZING) => {
            set_length_auto(s, prop, LengthPctAuto::MaxContent, pool)
        }
        FitContent if has_flag(prop, PF_SIZING) => {
            set_length_auto(s, prop, LengthPctAuto::FitContent, pool)
        }
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_length(
    s: &mut ApplyState,
    prop: PropertyId,
    length: LengthPct,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        FontSize => {
            let size = match length {
                LengthPct::Px(px) if px >= 0.0 => px,
                LengthPct::Pct(pct) if pct >= 0.0 => em_font_size(s, prop, pool) * (pct / 100.0),
                LengthPct::Calc { px, pct } => {
                    (px + em_font_size(s, prop, pool) * pct / 100.0).max(0.0)
                }
                _ => return false,
            };
            if size.is_nan() {
                return false;
            }
            s.set_font_size(size);
            let keeps_keyword = matches!(length, LengthPct::Pct(_))
                && font_size_keyword(s.parent_box(pool).flags).is_some();
            if !keeps_keyword {
                set_font_size_keyword(&mut s.box_style.flags, None);
            }
            return true;
        }
        LineHeight => {
            let font_size = s.box_style.font_size;
            let px = match length {
                LengthPct::Px(px) => px,
                LengthPct::Pct(pct) => font_size * pct / 100.0,
                LengthPct::Calc { px, pct } => px + font_size * pct / 100.0,
                LengthPct::Expr(_) => return false,
            };
            let px = clamp_length_px(px);
            if px < 0.0 {
                return false;
            }
            return set(&mut s.box_style.line_height, LineHeightValue::Px(px));
        }
        _ => {}
    }
    if set_length_auto(s, prop, length_auto(length), pool) {
        return true;
    }
    set_length_pct(s, prop, length, pool)
}

fn length_auto(length: LengthPct) -> LengthPctAuto {
    match length {
        LengthPct::Px(px) => LengthPctAuto::Px(px),
        LengthPct::Pct(pct) => LengthPctAuto::Pct(pct),
        LengthPct::Calc { px, pct } => LengthPctAuto::Calc { px, pct },
        LengthPct::Expr(id) => LengthPctAuto::Expr(id),
    }
}

#[inline(never)]
fn set_length_auto(
    s: &mut ApplyState,
    prop: PropertyId,
    value: LengthPctAuto,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        Width => set(&mut s.box_style.width, value),
        Height => set(&mut s.box_style.height, value),
        MarginTop | MarginRight | MarginBottom | MarginLeft => {
            set(&mut s.box_style.margin[side_idx(prop)], value)
        }
        Top | Right | Bottom | Left | MinWidth | MinHeight | MaxWidth | MaxHeight | FlexBasis => {
            set_rare_auto(s, pool, prop, value)
        }
        TextDecorationThickness => true,
        _ => false,
    }
}

#[inline(never)]
fn set_length_pct(
    s: &mut ApplyState,
    prop: PropertyId,
    length: LengthPct,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft => {
            set(&mut s.box_style.padding[side_idx(prop)], length)
        }
        LetterSpacing | WordSpacing => set_rare_pct(s, pool, prop, length),
        RowGap => set_rare!(s, pool, row_gap, GapValue::Length(length)),
        ColumnGap => set_rare!(s, pool, column_gap, GapValue::Length(length)),
        TextIndent => {
            let same = {
                let r = s.rare_ref(pool);
                r.text_indent == length && r.text_indent_flags == 0
            };
            if !same {
                let r = s.rare_mut(pool);
                r.text_indent = length;
                r.text_indent_flags = 0;
            }
            true
        }
        BorderTopLeftRadius
        | BorderTopRightRadius
        | BorderBottomRightRadius
        | BorderBottomLeftRadius => set_border_radius_at(s, pool, prop, corner(length)),
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => {
            set_border_width(&mut s.specified_border_w[side_idx(prop)], length)
        }
        OutlineWidth => set_border_width(&mut s.specified_outline_w, length),
        BorderSpacing => match length {
            LengthPct::Px(px) if px >= 0.0 => set_rare!(s, pool, border_spacing, (px, px)),
            _ => false,
        },
        ColumnWidth => match length {
            LengthPct::Px(px) if px >= 0.0 => set_rare!(s, pool, column_width, Some(px)),
            _ => false,
        },
        OutlineOffset => match length {
            LengthPct::Px(px) if px.is_finite() => set_paint!(s, pool, outline_offset, px),
            _ => false,
        },
        TabSize => match length {
            LengthPct::Px(px) if px.is_finite() => {
                set_rare!(s, pool, tab_size, TabSizeValue::Length(px.max(0.0)))
            }
            _ => false,
        },
        _ => false,
    }
}

fn corner(length: LengthPct) -> CornerRadius {
    CornerRadius {
        x: length,
        y: length,
    }
}

/// Snap a border or outline width to a computed value at dpr 1: zero stays
/// zero, a positive sub-pixel width becomes 1px, larger widths floor.
fn snap_border_width(px: f32) -> f32 {
    if !px.is_finite() || px <= 0.0 {
        return 0.0;
    }
    if px < 1.0 {
        return 1.0;
    }
    px.floor()
}

fn set_border_width(slot: &mut f32, length: LengthPct) -> bool {
    let LengthPct::Px(px) = length else {
        return false;
    };
    if px < 0.0 {
        return false;
    }
    set(slot, px)
}

/// True when a trimmed value has the length and first byte of a CSS-wide keyword.
pub(crate) fn css_wide_candidate(trimmed: &str) -> bool {
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    matches!(
        (first | 0x20, trimmed.len()),
        (b'i', 7) | (b'u', 5) | (b'r', 6) | (b'r', 12) | (b'r', 11)
    )
}

#[cold]
#[inline(never)]
fn apply_wide(state: &mut ApplyState, prop: PropertyId, wide: CssWideKeyword, pool: &StylePool) {
    let use_parent = match wide {
        CssWideKeyword::Initial => false,
        CssWideKeyword::Inherit => true,
        CssWideKeyword::Unset
        | CssWideKeyword::Revert
        | CssWideKeyword::RevertLayer
        | CssWideKeyword::RevertRule => property_meta(prop).inherited,
    };
    let source = if use_parent {
        state.parent
    } else {
        StyleId::INITIAL
    };
    let b = pool.get(source);
    let r = pool.rare_layout(b.rare_layout);
    let p = pool.paint(b.paint);
    if use_parent && prop != PropertyId::FontSize && state.specified_zoom != 1.0 {
        let (mut b, mut r, mut p) = (*b, *r, *p);
        crate::computed::serialize::unzoom_style(&mut b, &mut r, &mut p, state.specified_zoom);
        copy_property(state, prop, &b, &r, &p, pool, use_parent);
        return;
    }
    copy_property(state, prop, b, r, p, pool, use_parent);
}

#[cold]
#[inline(never)]
fn copy_property(
    s: &mut ApplyState,
    prop: PropertyId,
    b: &ComputedBox,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
    use_parent: bool,
) {
    use PropertyId::*;
    if prop == Zoom {
        let specified = r.zoom;
        let value = pool.ext_value(b.ext, Zoom).cloned();
        s.copy_ext(Zoom, value, pool);
        s.set_zoom(specified, pool);
        return;
    }
    let z = if use_parent {
        s.specified_zoom
    } else {
        s.effective_zoom
    };
    if let Some((base, index)) = component_slot(prop) {
        if base == BorderSpacing {
            let spacing = r.border_spacing;
            let px = if index == 0 { spacing.0 } else { spacing.1 };
            let mut next = s.rare_ref(pool).border_spacing;
            if index == 0 {
                next.0 = px;
            } else {
                next.1 = px;
            }
            if s.cold.rare.is_some() || next != s.rare_ref(pool).border_spacing {
                s.rare_mut(pool).border_spacing = next;
            }
            return;
        }
        let value = pool
            .ext_value(b.ext, base)
            .cloned()
            .or_else(|| ext::initial_value(pool, base));
        if let Some(ext::ExtValue::List { items, .. }) = value {
            if let Some(mut item) = items.get(index).cloned() {
                scale_ext_value(&mut item, z);
                write_component(s, base, index, item, pool);
            }
        }
        return;
    }
    if property_meta(prop).grammar == ValueGrammar::Ext {
        let mut value = pool.ext_value(b.ext, prop).cloned();
        if ext_zooms(prop) {
            if let Some(v) = value.as_mut() {
                scale_ext_value(v, z);
            }
        }
        s.copy_ext(prop, value, pool);
        return;
    }
    match prop {
        Display => {
            s.box_style.display = b.display;
            let mask = FLAG_WEBKIT_BOX;
            s.box_style.flags = (s.box_style.flags & !mask) | (b.flags & mask);
        }
        Position => s.box_style.position = b.position,
        Float => s.box_style.float = b.float,
        Clear => s.box_style.clear = b.clear,
        BoxSizing => s.box_style.box_sizing = b.box_sizing,
        WritingMode => s.box_style.writing_mode = b.writing_mode,
        TextOrientation => s.box_style.text_orientation = b.text_orientation,
        Direction => s.box_style.direction = b.direction,
        Width => s.box_style.width = b.width,
        Height => s.box_style.height = b.height,
        MarginTop | MarginRight | MarginBottom | MarginLeft => {
            let i = side_idx(prop);
            s.box_style.margin[i] = b.margin[i];
        }
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft => {
            let i = side_idx(prop);
            s.box_style.padding[i] = b.padding[i];
        }
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => {
            let i = side_idx(prop);
            s.specified_border_w[i] = if use_parent {
                b.border_width[i]
            } else {
                3.0 * z
            };
        }
        OverflowX => s.box_style.overflow_x = b.overflow_x,
        OverflowY => s.box_style.overflow_y = b.overflow_y,
        FontSize => {
            s.set_font_size(b.font_size * z);
            s.box_style.flags =
                (s.box_style.flags & !FLAG_FONT_KEYWORD_MASK) | (b.flags & FLAG_FONT_KEYWORD_MASK);
            s.keyword_font_size = !use_parent;
        }
        LineHeight => s.box_style.line_height = b.line_height,
        FontFamily => {
            s.box_style.font_family = b.font_family;
            s.box_style.generic_family = b.generic_family;
            s.box_style.flags =
                (s.box_style.flags & !FLAG_LONE_GENERIC) | (b.flags & FLAG_LONE_GENERIC);
        }
        FontWeight => s.box_style.font_weight = b.font_weight,
        FontStyle => s.box_style.font_style = b.font_style,
        TextAlign => s.box_style.text_align = b.text_align,
        WhiteSpaceCollapse => {
            let mask = FLAG_WS_COLLAPSE_MASK;
            s.box_style.flags = (s.box_style.flags & !mask) | (b.flags & mask);
        }
        TextWrapMode => {
            let mask = FLAG_WS_NOWRAP;
            s.box_style.flags = (s.box_style.flags & !mask) | (b.flags & mask);
        }
        ColorScheme => {
            let mask = FLAG_COLOR_SCHEME_MASK;
            s.box_style.flags = (s.box_style.flags & !mask) | (b.flags & mask);
            s.rare_mut(pool).color_scheme = r.color_scheme;
        }
        TextWrapStyle => s.box_style.text_wrap = b.text_wrap,
        WordBreak => s.box_style.word_break = b.word_break,
        OverflowWrap => s.box_style.overflow_wrap = b.overflow_wrap,
        LineBreak => s.box_style.line_break = b.line_break,
        _ => copy_rare_or_paint(s, prop, r, p, pool, use_parent),
    }
}

/// Copy one rare or paint field, writing the cold overlay only when it changed.
#[cold]
#[inline(never)]
fn copy_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
    use_parent: bool,
) {
    use PropertyId::*;
    let mut rare = *s.rare_ref(pool);
    match prop {
        Top | Right | Bottom | Left => rare.inset[side_idx(prop)] = r.inset[side_idx(prop)],
        MinWidth => rare.min_width = r.min_width,
        MinHeight => rare.min_height = r.min_height,
        MaxWidth => rare.max_width = r.max_width,
        MaxHeight => rare.max_height = r.max_height,
        AspectRatio => rare.aspect_ratio = r.aspect_ratio,
        ZIndex => rare.z_index = r.z_index,
        Order => rare.order = r.order,
        FlexDirection => rare.flex_direction = r.flex_direction,
        FlexWrap => rare.flex_wrap = r.flex_wrap,
        BoxOrient => rare.box_orient_vertical = r.box_orient_vertical,
        LineClamp => rare.line_clamp = r.line_clamp,
        FlexGrow => rare.flex_grow = r.flex_grow,
        FlexShrink => rare.flex_shrink = r.flex_shrink,
        FlexBasis => rare.flex_basis = r.flex_basis,
        AlignItems => rare.align_items = r.align_items,
        AlignSelf => rare.align_self = r.align_self,
        AlignContent => rare.align_content = r.align_content,
        JustifyContent => rare.justify_content = r.justify_content,
        JustifyItems => rare.justify_items = r.justify_items,
        JustifySelf => rare.justify_self = r.justify_self,
        RowGap => rare.row_gap = r.row_gap,
        ColumnGap => rare.column_gap = r.column_gap,
        TableLayout => rare.table_layout = r.table_layout,
        BorderCollapse => rare.border_collapse = r.border_collapse,
        BorderSpacing => rare.border_spacing = r.border_spacing,
        CaptionSide => rare.caption_side = r.caption_side,
        LetterSpacing => rare.letter_spacing = r.letter_spacing,
        WordSpacing => rare.word_spacing = r.word_spacing,
        TabSize => rare.tab_size = r.tab_size,
        ListStyleType => {
            rare.list_style_type = r.list_style_type;
            rare.list_style_name = r.list_style_name;
        }
        ColumnCount => rare.column_count = r.column_count,
        ColumnWidth => rare.column_width = r.column_width,
        Orphans => rare.orphans = r.orphans,
        Widows => rare.widows = r.widows,
        ContainerType => rare.container_type = r.container_type,
        ContainerName => rare.container_name = r.container_name,
        Content => rare.content = r.content,
        TextIndent => {
            rare.text_indent = r.text_indent;
            rare.text_indent_flags = r.text_indent_flags;
        }
        _ => return copy_paint(s, prop, r, p, pool, use_parent),
    }
    if s.cold.rare.is_some() || rare != *s.rare_ref(pool) {
        *s.rare_mut(pool) = rare;
    }
}

#[cold]
#[inline(never)]
fn copy_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
    use_parent: bool,
) {
    use PropertyId::*;
    let mut paint = *s.paint_ref(pool);
    match prop {
        Opacity => paint.opacity = p.opacity,
        Visibility => paint.visibility = p.visibility,
        MixBlendMode => paint.mix_blend_mode = p.mix_blend_mode,
        OutlineStyle => paint.outline_style = p.outline_style,
        OutlineColor => paint.outline_color = p.outline_color,
        OutlineOffset => paint.outline_offset = p.outline_offset,
        TextDecorationLine => paint.text_decoration_line = p.text_decoration_line,
        TextDecorationColor => paint.text_decoration_color = p.text_decoration_color,
        Color => {
            paint.color = p.color;
            s.current_color = p.color;
            s.color_settled = true;
        }
        BackgroundColor => {
            s.bg_is_current = false;
            paint.background_color = p.background_color;
        }
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => {
            paint.border_color[side_idx(prop)] = p.border_color[side_idx(prop)];
        }
        BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle => {
            paint.border_style[side_idx(prop)] = p.border_style[side_idx(prop)];
        }
        BorderTopLeftRadius
        | BorderTopRightRadius
        | BorderBottomRightRadius
        | BorderBottomLeftRadius => {
            paint.border_radius[corner_idx(prop)] = p.border_radius[corner_idx(prop)];
        }
        OutlineWidth => {
            s.specified_outline_w = if use_parent {
                p.outline_width
            } else {
                3.0 * s.effective_zoom
            }
        }
        _ => return copy_extras(s, prop, r, p, pool, use_parent),
    }
    if s.cold.paint.is_some() || paint != *s.paint_ref(pool) {
        *s.paint_mut(pool) = paint;
    }
}

#[cold]
#[inline(never)]
fn copy_extras(
    s: &mut ApplyState,
    prop: PropertyId,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
    use_parent: bool,
) {
    use PropertyId::*;
    let z = if use_parent {
        s.specified_zoom
    } else {
        s.effective_zoom
    };
    let mut grid = pool.grid(r.grid).clone();
    let mut fx = pool.effects(p.effects).clone();
    crate::computed::serialize::unzoom_cold(&mut fx, &mut grid, z);
    match prop {
        GridTemplateColumns => {
            let g = s.grid_mut(pool);
            g.template_columns = grid.template_columns.clone();
            g.template_column_names = grid.template_column_names.clone();
        }
        GridTemplateRows => {
            let g = s.grid_mut(pool);
            g.template_rows = grid.template_rows.clone();
            g.template_row_names = grid.template_row_names.clone();
        }
        GridAutoColumns => s.grid_mut(pool).auto_columns = grid.auto_columns.clone(),
        GridAutoRows => s.grid_mut(pool).auto_rows = grid.auto_rows.clone(),
        GridAutoFlow => s.grid_mut(pool).auto_flow = grid.auto_flow,
        GridTemplateAreas => {
            let g = s.grid_mut(pool);
            g.areas = grid.areas.clone();
            g.area_rows = grid.area_rows;
            g.area_cols = grid.area_cols;
        }
        GridRowStart => s.grid_mut(pool).row_start = grid.row_start.clone(),
        GridRowEnd => s.grid_mut(pool).row_end = grid.row_end.clone(),
        GridColumnStart => s.grid_mut(pool).col_start = grid.col_start.clone(),
        GridColumnEnd => s.grid_mut(pool).col_end = grid.col_end.clone(),
        BoxShadow => s.effects_mut(pool).box_shadows = fx.box_shadows.clone(),
        TextShadow => s.effects_mut(pool).text_shadows = fx.text_shadows.clone(),
        Transform => s.effects_mut(pool).transforms = fx.transforms.clone(),
        Filter => s.effects_mut(pool).filters = fx.filters.clone(),
        BackgroundImage => s.effects_mut(pool).background_images = fx.background_images.clone(),
        ClipPath => s.effects_mut(pool).clip_path = fx.clip_path.clone(),
        _ => {}
    }
}

/// Apply keyword properties through the shared compiled-value dispatch.
/// Returns `None` when the property is handled elsewhere in the raw path.
#[cold]
#[inline(never)]
fn apply_keyword_via_compiled(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    env: &ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> Option<bool> {
    use PropertyId::*;
    let covered = matches!(
        prop,
        Position
            | BoxSizing
            | TextOrientation
            | OverflowX
            | OverflowY
            | TextWrapStyle
            | WordBreak
            | OverflowWrap
            | LineBreak
            | FlexDirection
            | TableLayout
            | BorderCollapse
            | CaptionSide
            | Visibility
            | MixBlendMode
            | GridAutoFlow
            | BorderTopStyle
            | BorderRightStyle
            | BorderBottomStyle
            | BorderLeftStyle
    );
    if !covered {
        return None;
    }
    let compiled = compile_value(prop, v, limits);
    if matches!(
        compiled,
        CompiledValue::Raw | CompiledValue::RawNoVar | CompiledValue::Wide(_)
    ) {
        return Some(false);
    }
    Some(apply_compiled::<false>(s, prop, compiled, env, pool))
}

fn parse_ext(
    prop: PropertyId,
    v: &str,
    pool: &mut StylePool,
    ctx: &ext::ExtCtx,
) -> Option<ext::ExtValue> {
    ext::parse(ext::row(prop)?.syntax, v, pool, ctx)
}

fn match_parent_align(parent: &ComputedBox, is_root: bool) -> TextAlignValue {
    if is_root {
        return TextAlignValue::Start;
    }
    let ltr = parent.direction == crate::computed::Direction::Ltr;
    match parent.text_align {
        TextAlignValue::Start if ltr => TextAlignValue::Left,
        TextAlignValue::Start => TextAlignValue::Right,
        TextAlignValue::End if ltr => TextAlignValue::Right,
        TextAlignValue::End => TextAlignValue::Left,
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_one(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    alias: u32,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, env, limits) = (&vc.eval, &vc.env, vc.limits);
    use PropertyId::*;
    if property_meta(prop).grammar == ValueGrammar::Ext {
        let component = component_slot(prop);
        if component.is_none()
            && prop != WebkitBoxReflect
            && prop != AppRegion
            && ext::row(prop).is_some_and(|row| row.initial == v)
        {
            s.clear_ext(prop, pool);
            return true;
        }
        if alias == parse::ALIAS_PATH_ATTR {
            s.set_ext(prop, ext::ExtValue::PathAttr(v.into()), pool);
            return true;
        }
        let parent_ext = if prop == MathDepth {
            s.parent_box(pool).ext
        } else {
            ExtId(0)
        };
        let ext_ctx = ext::ExtCtx {
            eval: ctx,
            dark_mode: env.dark_mode,
            limits,
            writing_mode: s.box_style.writing_mode,
            parent_ext,
        };
        let syntax =
            parse::ext_syntax_for(prop, alias).or_else(|| ext::row(prop).map(|row| row.syntax));
        let Some(syntax) = syntax else {
            return false;
        };
        let Some(value) = ext::parse(syntax, v, pool, &ext_ctx) else {
            return false;
        };
        if let Some((base, index)) = component {
            return write_component(s, base, index, value, pool);
        }
        s.set_ext(prop, value, pool);
        return true;
    }
    if alias == parse::ALIAS_WEBKIT_LINE_BREAK {
        return parse::parse_webkit_line_break(v).is_some_and(|value| {
            s.box_style.line_break = value;
            true
        });
    }
    if let Some(applied) = apply_keyword_via_compiled(s, prop, v, env, limits, pool) {
        return applied;
    }
    if has_flag(prop, PF_LEN_AUTO) {
        return parse::parse_length_pct_auto(v, ctx, limits, pool, prop)
            .is_some_and(|value| set_length_auto(s, prop, value, pool));
    }
    match prop {
        Display => match parse::parse_display(v) {
            Some((x, webkit_box)) => {
                s.box_style.display = x;
                if webkit_box {
                    s.box_style.flags |= FLAG_WEBKIT_BOX;
                } else {
                    s.box_style.flags &= !FLAG_WEBKIT_BOX;
                }
                true
            }
            None => false,
        },
        Float => assign_some!(s.box_style.float, parse::parse_float(v)),
        Clear => assign_some!(s.box_style.clear, parse::parse_clear(v)),
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => {
            set_specified_width(&mut s.specified_border_w[side_idx(prop)], v, ctx, limits)
        }
        LineHeight => assign_some!(
            s.box_style.line_height,
            parse::parse_line_height(v, s.box_style.font_size, ctx, limits)
        ),
        FontFamily => apply_font_family(s, v, pool),
        FontWeight => assign_some!(
            s.box_style.font_weight,
            parse::parse_font_weight_ctx(v, s.parent_box(pool).font_weight, ctx, limits)
        ),
        FontStyle => assign_some!(
            s.box_style.font_style,
            parse::parse_font_style_ctx(v, ctx, limits)
        ),
        TextAlign => {
            if parse::is_internal_center(v) {
                let parent = s.parent_box(pool).text_align;
                s.box_style.text_align = if parent == TextAlignValue::Start {
                    TextAlignValue::Center
                } else {
                    parent
                };
                true
            } else if parse::is_match_parent(v) {
                let align = match_parent_align(s.parent_box(pool), s.is_root);
                s.box_style.text_align = align;
                true
            } else {
                assign_some!(s.box_style.text_align, parse::parse_text_align(v))
            }
        }
        WhiteSpaceCollapse => match parse::parse_white_space_collapse(v) {
            Some(x) => {
                set_ws_collapse(&mut s.box_style.flags, x);
                true
            }
            None => false,
        },
        TextWrapMode => match parse::parse_text_wrap_mode(v) {
            Some(x) => {
                set_ws_mode(&mut s.box_style.flags, x);
                true
            }
            None => false,
        },
        ContainerType => assign_some!(
            s.rare_mut(pool).container_type,
            parse::parse_container_type(v)
        ),
        ContainerName => match parse::parse_container_name(v) {
            Some(names) => {
                let id = pool.intern_font_families(names);
                s.rare_mut(pool).container_name = id;
                true
            }
            None => false,
        },
        ClipPath => apply_clip_path(s, v, ctx, limits, pool),
        _ => apply_rare_or_paint(s, prop, v, vc, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, limits) = (&vc.eval, vc.limits);
    use PropertyId::*;
    match prop {
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft => {
            let i = side_idx(prop);
            assign_some!(
                s.box_style.padding[i],
                parse::parse_length_pct(v, ctx, limits, pool, prop)
            )
        }
        AspectRatio => assign_some!(
            s.rare_mut(pool).aspect_ratio,
            parse::parse_aspect_ratio(v, ctx, limits)
        ),
        ZIndex => {
            if crate::ascii::eq_ci(v.trim_ascii(), "auto") {
                s.rare_mut(pool).z_index = None;
                true
            } else {
                assign_some!(
                    s.rare_mut(pool).z_index,
                    parse::parse_integer(v, ctx, limits).map(Some)
                )
            }
        }
        Order => assign_some!(s.rare_mut(pool).order, parse::parse_integer(v, ctx, limits)),
        BoxOrient => assign_some!(
            s.rare_mut(pool).box_orient_vertical,
            parse::parse_box_orient(v)
        ),
        LineClamp => assign_some!(
            s.rare_mut(pool).line_clamp,
            parse::parse_line_clamp(v, ctx, limits)
        ),
        FlexWrap => assign_some!(s.rare_mut(pool).flex_wrap, parse::parse_flex_wrap(v)),
        FlexGrow | FlexShrink => match parse::parse_number(v, ctx, limits) {
            Some(x) if x >= 0.0 && x.is_finite() => {
                let rare = s.rare_mut(pool);
                *pick(prop, FlexGrow, &mut rare.flex_grow, &mut rare.flex_shrink) = x;
                true
            }
            _ => false,
        },
        AlignItems | AlignSelf | AlignContent | JustifyContent | JustifySelf => {
            match parse::parse_align_for(prop, v) {
                Some(align) => apply_compiled_align(s, prop, align, pool),
                None => false,
            }
        }
        JustifyItems => {
            let value = match parse::parse_align_for(prop, v) {
                Some(AlignValue::Legacy) => {
                    let parent = pool
                        .rare_layout(s.parent_box(pool).rare_layout)
                        .justify_items;
                    if matches!(
                        parent,
                        AlignValue::LegacyLeft | AlignValue::LegacyRight | AlignValue::LegacyCenter
                    ) {
                        parent
                    } else {
                        AlignValue::Normal
                    }
                }
                Some(value) => value,
                None => return false,
            };
            set(&mut s.rare_mut(pool).justify_items, value)
        }
        RowGap | ColumnGap => match parse::parse_gap(v, ctx, limits, pool, prop) {
            Some(gap) => {
                let rare = s.rare_mut(pool);
                *pick(prop, RowGap, &mut rare.row_gap, &mut rare.column_gap) = gap;
                true
            }
            None => false,
        },
        _ => apply_cold_rare_or_paint(s, prop, v, vc, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_cold_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, limits) = (&vc.eval, vc.limits);
    use PropertyId::*;
    match prop {
        BorderSpacing => apply_border_spacing(s, v, ctx, limits, pool),
        LetterSpacing | WordSpacing => match parse_spacing(v, ctx, limits, pool, prop) {
            Some(length) => set_rare_pct(s, pool, prop, length),
            None => false,
        },
        TextIndent => {
            if let Some((lp, flags)) = parse::parse_text_indent(v, ctx, limits, pool) {
                let r = s.rare_mut(pool);
                r.text_indent = lp;
                r.text_indent_flags = flags;
                true
            } else {
                false
            }
        }
        TabSize => assign_some!(
            s.rare_mut(pool).tab_size,
            parse::parse_tab_size(v, ctx, limits)
        ),
        ListStyleType => match parse::parse_list_style_type(v, pool) {
            Some((style, name)) => {
                let rare = s.rare_mut(pool);
                rare.list_style_type = style;
                rare.list_style_name = name;
                true
            }
            None => false,
        },
        ColumnCount => apply_column_count(s, v, ctx, limits, pool),
        ColumnWidth => apply_column_width(s, v, ctx, limits, pool),
        Orphans | Widows => match parse_positive_count(v, ctx, limits, i32::MAX as u32) {
            Some(count) => {
                let rare = s.rare_mut(pool);
                *pick(prop, Orphans, &mut rare.orphans, &mut rare.widows) = count;
                true
            }
            None => false,
        },
        _ => apply_paint(s, prop, v, vc, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, env, limits) = (&vc.eval, &vc.env, vc.limits);
    use PropertyId::*;
    match prop {
        Color => {
            let parent_color = s.parent_paint(pool).color;
            match parse::resolve_current_color(v, env.dark_mode, parent_color, ctx, limits, pool) {
                Some(color) => {
                    s.current_color = color;
                    s.color_settled = true;
                    set_paint!(s, pool, color, color)
                }
                None => false,
            }
        }
        BackgroundColor => {
            let fallback = ColorRef::TRANSPARENT;
            match parse::resolve_color_ref(v, env.dark_mode, fallback, ctx, limits, pool) {
                Some(color) if color.is_current() => {
                    s.bg_is_current = true;
                    true
                }
                Some(color) => {
                    s.bg_is_current = false;
                    set_paint!(s, pool, background_color, color)
                }
                None => false,
            }
        }
        Opacity => assign_some!(s.paint_mut(pool).opacity, parse_opacity(v, ctx, limits)),
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => {
            let i = side_idx(prop);
            let fallback = ColorRef::BLACK;
            match parse::resolve_color_ref(v, env.dark_mode, fallback, ctx, limits, pool) {
                Some(color) => set_paint!(s, pool, border_color[i], color),
                None => false,
            }
        }
        BorderTopLeftRadius
        | BorderTopRightRadius
        | BorderBottomRightRadius
        | BorderBottomLeftRadius => {
            let i = corner_idx(prop);
            assign_some!(
                s.paint_mut(pool).border_radius[i],
                parse::parse_corner_radius(v, ctx, limits, pool, prop)
            )
        }
        OutlineWidth => set_specified_width(&mut s.specified_outline_w, v, ctx, limits),
        OutlineStyle => assign_some!(
            s.paint_mut(pool).outline_style,
            parse::parse_outline_style(v)
        ),
        OutlineColor => {
            let fallback = ColorRef::BLACK;
            match parse::resolve_color_ref(v, env.dark_mode, fallback, ctx, limits, pool) {
                Some(color) => set_paint!(s, pool, outline_color, color),
                None => false,
            }
        }
        OutlineOffset => assign_some!(
            s.paint_mut(pool).outline_offset,
            parse::parse_outline_offset(v, ctx, limits)
        ),
        TextDecorationLine => assign_some!(
            s.paint_mut(pool).text_decoration_line,
            parse::parse_text_decoration_line(v)
        ),
        TextDecorationColor => {
            let fallback = ColorRef::BLACK;
            match parse::resolve_color_ref(v, env.dark_mode, fallback, ctx, limits, pool) {
                Some(color) => set_paint!(s, pool, text_decoration_color, color),
                None => false,
            }
        }

        TextDecorationThickness => {
            crate::ascii::eq_ci(v.trim_ascii(), "from-font")
                || parse::parse_length_pct_auto(v, ctx, limits, pool, prop).is_some()
        }

        _ => apply_extras(s, prop, v, vc, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_extras(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    vc: &ValueCtx,
    pool: &mut StylePool,
) -> bool {
    let (ctx, env, limits) = (&vc.eval, &vc.env, vc.limits);
    use PropertyId::*;
    match prop {
        Content => {
            let text = v.trim_ascii();
            let Some(content) = parse::parse_content(text, ctx, limits, pool) else {
                return false;
            };
            apply_compiled_content(s, content, pool)
        }
        GridTemplateColumns | GridTemplateRows => match grid::parse_track_named(v, ctx, limits) {
            Some((tracks, names)) => {
                let grid = s.grid_mut(pool);
                let slot = pick(
                    prop,
                    GridTemplateColumns,
                    &mut grid.template_columns,
                    &mut grid.template_rows,
                );
                *slot = tracks;
                let names_slot = pick(
                    prop,
                    GridTemplateColumns,
                    &mut grid.template_column_names,
                    &mut grid.template_row_names,
                );
                *names_slot = names;
                true
            }
            None => false,
        },
        GridAutoColumns | GridAutoRows => match parse_auto_tracks(v, ctx, limits) {
            Some(tracks) => {
                let grid = s.grid_mut(pool);
                let slot = pick(
                    prop,
                    GridAutoColumns,
                    &mut grid.auto_columns,
                    &mut grid.auto_rows,
                );
                *slot = tracks;
                true
            }
            None => false,
        },
        GridTemplateAreas => {
            let Some((areas, rows, cols)) = grid::parse_grid_template_areas(v, limits) else {
                return false;
            };
            let grid = s.grid_mut(pool);
            grid.areas = areas;
            grid.area_rows = rows;
            grid.area_cols = cols;
            true
        }
        GridRowStart | GridRowEnd | GridColumnStart | GridColumnEnd => {
            set_grid_line(s, pool, prop, v, ctx, limits)
        }
        BoxShadow => assign_some!(
            s.effects_mut(pool).box_shadows,
            parse_box_shadows(v, ctx, env.dark_mode, limits, pool)
        ),
        TextShadow => assign_some!(
            s.effects_mut(pool).text_shadows,
            parse_text_shadows(v, ctx, env.dark_mode, limits, pool)
        ),
        Transform => {
            let Some(ops) = parse_transform_list(v, ctx, limits) else {
                return false;
            };
            if s.cold.effects.is_none() && only_transforms(s.effects_ref(pool)) {
                let id = pool.intern_effects_transforms(&ops);
                s.paint_mut(pool).effects = id;
                return true;
            }
            s.effects_mut(pool).transforms = ops;
            true
        }
        Filter => assign_some!(
            s.effects_mut(pool).filters,
            parse_filter_list(v, ctx, env.dark_mode, limits, pool)
        ),
        BackgroundImage => {
            if crate::ascii::eq_ci(v.trim_ascii(), "none") {
                clear_effects(
                    s,
                    pool,
                    |fx| fx.background_images.is_empty(),
                    |fx| fx.background_images.clear(),
                )
            } else {
                assign_some!(
                    s.effects_mut(pool).background_images,
                    parse_background_images(v, ctx, env.dark_mode, limits, pool)
                )
            }
        }
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn apply_clip_path(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    let Some(shape) = parse_clip_path(v, ctx, limits, pool) else {
        return false;
    };
    if matches!(shape, ClipPathSpec::None) {
        return clear_effects(
            s,
            pool,
            |fx| fx.clip_path.is_none(),
            |fx| fx.clip_path = None,
        );
    }
    s.effects_mut(pool).clip_path = Some(shape);
    true
}

fn parse_auto_tracks(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<Vec<TrackSize>> {
    grid::parse_implicit_tracks(v, ctx, limits)
}

fn set_grid_line(
    s: &mut ApplyState,
    pool: &StylePool,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> bool {
    let Some(line) = grid::parse_grid_line_with(v, ctx, limits) else {
        return false;
    };
    let grid = s.grid_mut(pool);
    let slot = match prop {
        PropertyId::GridRowStart => &mut grid.row_start,
        PropertyId::GridRowEnd => &mut grid.row_end,
        PropertyId::GridColumnStart => &mut grid.col_start,
        _ => &mut grid.col_end,
    };
    *slot = line;
    true
}

/// Parse a border width and store it as the specified width for one slot.
fn set_specified_width(slot: &mut f32, v: &str, ctx: &EvalContext, limits: &StyleLimits) -> bool {
    if let Some(width) = parse::border_width_keyword(v.trim_ascii()) {
        return set(slot, width * ctx.zoom);
    }
    assign_some!(*slot, parse::parse_border_width(v, ctx, limits))
}

fn parse_opacity(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let n = crate::values::calc::eval_number_or_percentage(v, ctx, limits)?;
    Some((n as f32).clamp(0.0, 1.0))
}

fn parse_spacing(
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
    prop: PropertyId,
) -> Option<LengthPct> {
    if crate::ascii::eq_ci(v.trim_ascii(), "normal") {
        return Some(LengthPct::Px(0.0));
    }
    parse::parse_length_pct(v, ctx, limits, pool, prop)
}

fn parse_positive_count(v: &str, ctx: &EvalContext, limits: &StyleLimits, max: u32) -> Option<i32> {
    let trimmed = v.trim_ascii();
    if !trimmed.contains('(') {
        return crate::cascade::rule_index::compiled_val::positive_int_clamped(trimmed, max);
    }
    let num = crate::values::calc::eval_number(trimmed, ctx, limits)?;
    let hi = f64::from(max);
    let clamped = crate::ascii::clamp_f64(num, 1.0, hi);
    Some(crate::ascii::clamp_f64((clamped + 0.5).floor(), 1.0, hi) as i32)
}

fn parse_border_spacing(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<(f32, f32)> {
    let parts = crate::computed::shapes::split_tokens(
        v,
        crate::computed::shapes::Sep::Whitespace,
        limits,
        false,
    )?;
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let first = parse::parse_px_non_neg(parts[0], ctx, limits)?;
    let second = match parts.get(1) {
        Some(&token) => parse::parse_px_non_neg(token, ctx, limits)?,
        None => first,
    };
    Some((first, second))
}

fn apply_border_spacing(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &StylePool,
) -> bool {
    match parse_border_spacing(v, ctx, limits) {
        Some(spacing) => {
            s.rare_mut(pool).border_spacing = spacing;
            true
        }
        None => false,
    }
}

fn parse_column_count(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<i32> {
    let t = v.trim_ascii();
    if crate::ascii::eq_ci(t, "auto") {
        return Some(0);
    }
    let max = i32::MAX as u32;
    if !t.contains('(') {
        return crate::cascade::rule_index::compiled_val::positive_int_clamped(t, max);
    }
    let num = crate::values::calc::eval_number(t, ctx, limits)?;
    let hi = f64::from(max);
    let clamped = num.clamp(1.0, hi);
    Some((clamped + 0.5).floor().clamp(1.0, hi) as i32)
}

fn apply_column_count(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &StylePool,
) -> bool {
    match parse_column_count(v, ctx, limits) {
        Some(count) => {
            s.rare_mut(pool).column_count = count;
            true
        }
        None => false,
    }
}

fn apply_column_width(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &StylePool,
) -> bool {
    if crate::ascii::eq_ci(v.trim_ascii(), "auto") {
        s.rare_mut(pool).column_width = None;
        true
    } else if let Some(px) = parse::parse_px_non_neg(v, ctx, limits) {
        s.rare_mut(pool).column_width = Some(px);
        true
    } else {
        false
    }
}

/// Checks run on one scratch style before its interned values are dropped.
const ACCEPT_SCRATCH_USES: u32 = 256;
/// Longest value a scratch style is kept after. With the use limit, this bounds what it retains.
const ACCEPT_SCRATCH_VALUE_BYTES: usize = 1024;
/// Most heap bytes a scratch pool may retain to be kept for the next check.
const ACCEPT_SCRATCH_RETAINED_BYTES: usize = 64 * 1024;

type AcceptScratch = Option<(StylePool, ColdApplyState, u32)>;

thread_local! {
    /// Scratch style for value checks. The font cache in `ColdApplyState` holds ids
    /// from this pool, so both are always replaced together.
    static ACCEPT_SCRATCH: RefCell<AcceptScratch> = const { RefCell::new(None) };
}

/// Run the real apply path on a scratch style and report whether it took the value.
#[inline(never)]
fn longhand_accept_raw(physical: PropertyId, trimmed: &str, limits: &StyleLimits) -> bool {
    let ctx = ValueCtx::syntax(limits);
    // The early pass owns these two, so `apply_one` never sees them.
    match physical {
        PropertyId::FontSize => {
            return parse::parse_font_size(trimmed, 16.0, &ctx.eval, limits).is_some();
        }
        PropertyId::ColorScheme => return parse::parse_color_scheme(trimmed).is_some(),
        _ => {}
    }
    let mut scratch = ACCEPT_SCRATCH.with(|cell| cell.borrow_mut().take());
    if matches!(scratch, Some((_, _, uses)) if uses >= ACCEPT_SCRATCH_USES) {
        scratch = None;
    }
    let result;
    {
        let (pool, cold, uses) =
            scratch.get_or_insert_with(|| (StylePool::new(), ColdApplyState::default(), 0));
        *uses += 1;
        result = accept_on_scratch(physical, trimmed, &ctx, pool, cold);
    }
    let small = trimmed.len() <= ACCEPT_SCRATCH_VALUE_BYTES
        && scratch
            .as_ref()
            .is_some_and(|(pool, _, _)| pool.retained_bytes() <= ACCEPT_SCRATCH_RETAINED_BYTES);
    if let Some(value) = scratch.filter(|_| small) {
        ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = Some(value));
    }
    result
}

fn accept_on_scratch(
    physical: PropertyId,
    trimmed: &str,
    ctx: &ValueCtx,
    pool: &mut StylePool,
    cold: &mut ColdApplyState,
) -> bool {
    if property_meta(physical).grammar == ValueGrammar::Ext {
        let ext_ctx = ext::ExtCtx {
            eval: &ctx.eval,
            dark_mode: ctx.env.dark_mode,
            limits: ctx.limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
            parent_ext: ExtId(0),
        };
        return parse_ext(physical, trimmed, pool, &ext_ctx).is_some();
    }
    let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, pool, cold);
    apply_one(&mut state, physical, trimmed, parse::ALIAS_NONE, ctx, pool)
}

/// Answer whether a prefixed alias accepts a value through its own grammar.
pub(crate) fn longhand_accepts_alias(
    alias: u32,
    prop: PropertyId,
    value: &str,
    limits: &StyleLimits,
) -> bool {
    if alias == parse::ALIAS_NONE {
        return longhand_accepts(prop, value, limits);
    }
    let trimmed = value.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if parse_css_wide(trimmed).is_some() || contains_substitution(trimmed) {
        return true;
    }
    if alias == parse::ALIAS_WEBKIT_WRITING_MODE {
        return parse::parse_webkit_writing_mode(trimmed).is_some();
    }
    if alias == parse::ALIAS_WEBKIT_LINE_BREAK {
        return parse::parse_webkit_line_break(trimmed).is_some();
    }
    let Some(syntax) = parse::ext_syntax_for(prop, alias) else {
        return false;
    };
    let ctx = ValueCtx::syntax(limits);
    let ext_ctx = ext::ExtCtx {
        eval: &ctx.eval,
        dark_mode: ctx.env.dark_mode,
        limits,
        writing_mode: crate::computed::WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    let mut pool = StylePool::new();
    ext::parse(syntax, trimmed, &mut pool, &ext_ctx).is_some()
}

/// Answer whether a longhand accepts a value through its real parser.
pub(crate) fn longhand_accepts(prop: PropertyId, value: &str, limits: &StyleLimits) -> bool {
    let trimmed = value.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if parse_css_wide(trimmed).is_some() || contains_substitution(trimmed) {
        return true;
    }
    let physical = resolve_logical_property(
        prop,
        crate::computed::WritingMode::HorizontalTb,
        crate::computed::Direction::Ltr,
    );
    let compiled = crate::cascade::rule_index::compile_value(physical, trimmed, limits);
    let needs_raw = match compiled {
        CompiledValue::Wide(_) => return true,
        CompiledValue::Raw | CompiledValue::RawNoVar => true,
        CompiledValue::Pct(_) if rejects_percent(physical) => return false,
        CompiledValue::BorderStyle(BorderStyle::Hidden) if physical == PropertyId::OutlineStyle => {
            return false;
        }
        CompiledValue::MinContent | CompiledValue::MaxContent | CompiledValue::FitContent
            if physical == PropertyId::ColumnWidth =>
        {
            return false;
        }
        _ => false,
    };
    if !needs_raw {
        return true;
    }
    longhand_accept_raw(physical, trimmed, limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::rule_index::{Origin, push_text};
    use crate::cascade::{resolve_document, DocumentStyles};
    use crate::computed::{AlignValue, ClearSide, Direction, Rgba8, TextWrapStyle};
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
    use crate::selectors::Specificity;

    struct NoAttrs;
    impl ElementAttrs for NoAttrs {
        fn get(&self, _name: &str) -> Option<&str> {
            None
        }
    }
    static NO_ATTRS: NoAttrs = NoAttrs;

    fn style(css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.append_child(dom.root(), node);
        style_in(&dom, node, css)
    }

    /// The style of a `div` below the root element, whose own display is always block-level.
    fn nested_style(css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
        let mut dom = TestDom::new();
        let html = dom.create_element("html");
        dom.append_child(dom.root(), html);
        let node = dom.create_element("div");
        dom.append_child(html, node);
        style_in(&dom, node, css)
    }

    fn style_in(dom: &TestDom, node: NodeId, css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(dom, &media, &DefaultFontMetrics, &config, &[css]);
        let id = styles.style_for(node.as_usize());
        let boxed = *styles.pool.get(id);
        (styles, id, boxed)
    }

    #[test]
    fn ruby_position_starts_over_and_webkit_ruby_position_keeps_before() {
        let (styles, id, _) = style("div { -webkit-ruby-position: before }");
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "ruby-position")
                .as_deref(),
            Some("over")
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "-webkit-ruby-position")
                .as_deref(),
            Some("before")
        );
        let (styles, id, _) = style("div { -webkit-ruby-position: after }");
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "-webkit-ruby-position")
                .as_deref(),
            Some("after")
        );
    }

    #[test]
    fn webkit_line_break_accepts_after_white_space() {
        let (styles, id, _) = style("div { -webkit-line-break: after-white-space }");
        assert_eq!(
            styles.pool.serialize_property(id, "line-break").as_deref(),
            Some("after-white-space")
        );
        let (styles, id, _) = style("div { line-break: after-white-space }");
        assert_eq!(
            styles.pool.serialize_property(id, "line-break").as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn webkit_mask_box_keywords_alias_the_box_edges() {
        for (decl, prop, expected) in [
            ("-webkit-mask-clip: padding", "mask-clip", "padding-box"),
            ("-webkit-mask-clip: border", "mask-clip", "border-box"),
            ("-webkit-mask-clip: content", "mask-clip", "content-box"),
            ("-webkit-mask-origin: padding", "mask-origin", "padding-box"),
            ("-webkit-mask-origin: border", "mask-origin", "border-box"),
            ("-webkit-mask-origin: content", "mask-origin", "content-box"),
        ] {
            let (styles, id, _) = style(&format!("div {{ {decl} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, prop).as_deref(),
                Some(expected),
                "{decl}"
            );
        }
        let (styles, id, _) = style("div { -webkit-mask-clip: no-clip }");
        assert_eq!(
            styles.pool.serialize_property(id, "mask-clip").as_deref(),
            Some("border-box")
        );
        let (styles, id, _) = style("div { mask-clip: padding }");
        assert_eq!(
            styles.pool.serialize_property(id, "mask-clip").as_deref(),
            Some("border-box")
        );
    }

    #[test]
    fn webkit_text_orientation_keeps_its_own_initial_value() {
        let (styles, id, _) = style("div { }");
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "-webkit-text-orientation")
                .as_deref(),
            Some("vertical-right")
        );
        let (styles, id, _) = style("div { -webkit-text-orientation: vertical-right }");
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "-webkit-text-orientation")
                .as_deref(),
            Some("vertical-right")
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "text-orientation")
                .as_deref(),
            Some("mixed")
        );
    }

    #[test]
    fn revert_rule_rolls_back_same_rule_declarations() {
        let (styles, id, _) = style(
            "div { color: rgb(0, 128, 0) } div { color: rgb(255, 0, 0); color: revert-rule }",
        );
        let paint = styles.pool.paint(styles.pool.get(id).paint);
        assert_eq!(
            styles.pool.color_rgba8(paint.color),
            Rgba8::rgba(0, 128, 0, 255)
        );
        let (styles, id) = resolve_chain(&["color: rgb(0, 128, 0); color: revert-rule"]);
        let paint = styles.pool.paint(styles.pool.get(id).paint);
        assert_eq!(styles.pool.color_rgba8(paint.color), Rgba8::BLACK);
    }

    #[test]
    fn zoom_rescales_inherited_font_size_without_applied_font_size() {
        let plain = style("div { zoom: 2; }").2.font_size;
        let reverted = style("div { zoom: 2; font-size: revert; }").2.font_size;
        let invalid = style("div { zoom: 2; font-size: not-a-size; }").2.font_size;
        assert_eq!(reverted, plain);
        assert_eq!(invalid, plain);
        let explicit = style("div { zoom: 2; font-size: 10px; }").2.font_size;
        assert_eq!(explicit, 20.0);
        assert_ne!(explicit, plain);
    }

    #[test]
    fn sibling_index_in_compiled_numbers_resolves_per_element() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = dom.create_element("ul");
        dom.append_child(root, ul);
        let li1 = dom.create_element("li");
        dom.append_child(ul, li1);
        let li2 = dom.create_element("li");
        dom.append_child(ul, li2);
        let li3 = dom.create_element("li");
        dom.append_child(ul, li3);
        let css = "li { flex-grow: sibling-index(); column-count: calc(sibling-count()); }";
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let grow = |node: crate::dom::NodeId| {
            let id = styles.style_for(node.as_usize());
            styles
                .pool
                .rare_layout(styles.pool.get(id).rare_layout)
                .flex_grow
        };
        let cols = |node: crate::dom::NodeId| {
            let id = styles.style_for(node.as_usize());
            styles
                .pool
                .rare_layout(styles.pool.get(id).rare_layout)
                .column_count
        };
        assert_eq!(grow(li1), 1.0);
        assert_eq!(grow(li2), 2.0);
        assert_eq!(grow(li3), 3.0);
        assert_eq!(cols(li1), 3);
        assert_eq!(cols(li3), 3);
        let (styles, id, _) = style("div { flex-grow: calc(2 * 3); }");
        let grow = styles
            .pool
            .rare_layout(styles.pool.get(id).rare_layout)
            .flex_grow;
        assert_eq!(grow, 6.0);
    }

    #[test]
    fn media_query_container_units_follow_the_viewport() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.append_child(root, node);
        let media = DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            ..Default::default()
        };
        let config = crate::limits::SandConfig::default();
        let resolve = |css: &str| {
            let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
            let id = styles.style_for(node.as_usize());
            styles
                .pool
                .color_rgba8(styles.pool.paint(styles.pool.get(id).paint).color)
        };
        assert_eq!(
            resolve("@media (width >= 100cqw) { div { color: rgb(255, 0, 0) } }"),
            Rgba8::rgba(255, 0, 0, 255)
        );
        assert_eq!(
            resolve("@media (width > 100cqw) { div { color: rgb(255, 0, 0) } }"),
            Rgba8::BLACK
        );
    }

    #[test]
    fn registered_initial_value_computes_zero_relative_units() {
        let (styles, id, _) = style(
            "@property --zero { syntax: \"<length>\"; inherits: false; initial-value: 0em } \
             @property --em { syntax: \"<length>\"; inherits: false; initial-value: 1em } \
             div { color: red }",
        );
        assert_eq!(custom_prop(&styles, id, "--zero"), Some("0px"));
        assert_eq!(custom_prop(&styles, id, "--em"), None);
    }

    #[test]
    fn registered_initial_value_requires_context_independence() {
        let (styles, id, _) = style(
            "@property --px { syntax: \"<length>\"; inherits: false; initial-value: 1px } \
             @property --cqw { syntax: \"<length>\"; inherits: false; initial-value: 1cqw } \
             @property --ch { syntax: \"<length>\"; inherits: false; initial-value: 1ch } \
             @property --sib { syntax: \"<length>\"; inherits: false; \
             initial-value: calc(sibling-index() * 1px) } \
             @property --red { syntax: \"<color>\"; inherits: false; initial-value: red } \
             @property --cur { syntax: \"<color>\"; inherits: false; initial-value: currentcolor } \
             @property --ld { syntax: \"<color>\"; inherits: false; \
             initial-value: light-dark(red, blue) } \
             div { color: red }",
        );
        assert_eq!(custom_prop(&styles, id, "--px"), Some("1px"));
        assert_eq!(custom_prop(&styles, id, "--red"), Some("rgb(255, 0, 0)"));
        assert_eq!(custom_prop(&styles, id, "--cqw"), None);
        assert_eq!(custom_prop(&styles, id, "--ch"), None);
        assert_eq!(custom_prop(&styles, id, "--sib"), None);
        assert_eq!(custom_prop(&styles, id, "--cur"), Some("currentcolor"));
        assert_eq!(custom_prop(&styles, id, "--ld"), Some("rgb(255, 0, 0)"));
    }

    #[test]
    fn registered_props_on_root_apply_in_bulk() {
        let css: String = (0..64)
            .map(|i| {
                format!("@property --p{i} {{ syntax: \"*\"; inherits: true; initial-value: {i} }}")
            })
            .collect();
        let mut dom = TestDom::new();
        let html = dom.create_element("html");
        dom.append_child(dom.root(), html);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[&css],
        );
        let id = styles.style_for(html.as_usize());
        assert_eq!(custom_prop(&styles, id, "--p63"), Some("63"));
        assert_eq!(custom_prop(&styles, id, "--p0"), Some("0"));
        assert_eq!(custom_prop(&styles, id, "--missing"), None);
    }

    #[test]
    fn universal_registered_invalid_var_is_guaranteed_invalid() {
        let css = "@property --t { syntax: \"*\"; inherits: false; initial-value: none }";
        let (styles, id, _) = style(&format!("{css} div {{ --t: var(--zz) }}"));
        assert_eq!(custom_prop(&styles, id, "--t"), None);
        let (styles, id, _) = style(&format!("{css} div {{ --t: 5 }}"));
        assert_eq!(custom_prop(&styles, id, "--t"), Some("5"));
        let typed = "@property --t { syntax: \"<length>\"; inherits: false; initial-value: 5px }";
        let (styles, id, _) = style(&format!("{typed} div {{ --t: var(--zz) }}"));
        assert_eq!(custom_prop(&styles, id, "--t"), Some("5px"));
    }

    #[test]
    fn pending_shorthands_substitute_once() {
        VAR_SUBSTITUTIONS.with(|c| c.set(0));
        let (styles, id) = resolve_chain(&["--b: 2px solid rgb(255, 0, 0); border: var(--b)"]);
        assert_eq!(styles.pool.get(id).border_width, [2.0; 4]);
        assert_eq!(
            serialized(&styles, id, "border-top-color"),
            "rgb(255, 0, 0)"
        );
        assert_eq!(VAR_SUBSTITUTIONS.with(|c| c.get()), 1);
        let (styles, id) = resolve_chain(&["--w: initial; all: var(--w)"]);
        assert_eq!(serialized(&styles, id, "color"), "rgb(0, 0, 0)");
        let (styles, id) = resolve_chain(&["--b: not-a-border; border: var(--b)"]);
        assert_eq!(styles.pool.get(id).border_width, [0.0; 4]);
    }

    #[test]
    fn intrinsic_keywords_only_on_sizing_properties() {
        let cases = [
            ("width: min-content", "width", Some("min-content")),
            ("top: 5px; top: min-content", "top", Some("5px")),
            (
                "margin-top: 5px; margin-top: min-content",
                "margin-top",
                Some("5px"),
            ),
            (
                "inset-inline-start: 5px; inset-inline-start: min-content",
                "inset-inline-start",
                Some("5px"),
            ),
            ("column-width: min-content", "column-width", Some("auto")),
        ];
        for (css, prop, expected) in cases {
            let (styles, id, _) = style(&format!("div {{ {css} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, prop).as_deref(),
                expected,
                "{css}"
            );
        }
    }

    #[test]
    fn orphans_widows_and_column_count_accept_large_positive_integers() {
        let (styles, id, _) = style("div { orphans: 300; widows: 300; column-count: 70000; }");
        for (prop, expected) in [
            ("orphans", "300"),
            ("widows", "300"),
            ("column-count", "70000"),
        ] {
            assert_eq!(
                styles.pool.serialize_property(id, prop).as_deref(),
                Some(expected),
                "{prop}"
            );
        }
        let (styles, id, _) = style("div { orphans: calc(300); column-count: calc(70000); }");
        assert_eq!(
            styles.pool.serialize_property(id, "orphans").as_deref(),
            Some("300")
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "column-count")
                .as_deref(),
            Some("70000")
        );
        let (styles, id, _) = style("div { orphans: 5000000000; }");
        assert_eq!(
            styles.pool.serialize_property(id, "orphans").as_deref(),
            Some("2147483647")
        );
    }

    #[test]
    fn webkit_legacy_perspective_and_transform() {
        let cases = [
            (
                "-webkit-perspective: 1000",
                "-webkit-perspective",
                Some("1000px"),
            ),
            (
                "-webkit-perspective: 3.5em",
                "-webkit-perspective",
                Some("56px"),
            ),
            (
                "-webkit-perspective: calc(1 + 1)",
                "-webkit-perspective",
                Some("none"),
            ),
            ("perspective: 1000", "perspective", Some("none")),
            (
                "-webkit-transform: perspective(1000)",
                "-webkit-transform",
                Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.001, 0, 0, 0, 1)"),
            ),
            (
                "-webkit-transform: perspective(3.5em)",
                "-webkit-transform",
                Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.0178571, 0, 0, 0, 1)"),
            ),
            ("transform: perspective(1000)", "transform", Some("none")),
        ];
        for (css, prop, expected) in cases {
            let (styles, id, _) = style(&format!("div {{ {css} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, prop).as_deref(),
                expected,
                "{css}"
            );
        }
    }

    #[test]
    fn webkit_legacy_shorthand_keeps_cascade_features() {
        let value = |css: &str, prop: &str| {
            let (styles, id, _) = style(&format!("div {{ {css} }}"));
            styles.pool.serialize_property(id, prop)
        };
        assert_eq!(
            value("-webkit-perspective: initial", "perspective").as_deref(),
            Some("none")
        );
        assert_eq!(
            value("-webkit-transform: initial", "transform").as_deref(),
            Some("none")
        );
        assert_eq!(
            value(
                "--t: translateX(10px); -webkit-transform: var(--t)",
                "transform"
            )
            .as_deref(),
            Some("translateX(10px)")
        );
        assert_eq!(
            value("--p: 10px; -webkit-perspective: var(--p)", "perspective").as_deref(),
            Some("10px")
        );
        assert_eq!(
            value(
                "-webkit-perspective: 1000 !important; -webkit-perspective: 2000",
                "perspective"
            )
            .as_deref(),
            Some("1000px")
        );
        assert_eq!(
            value("transform: translateX(10px)", "-webkit-transform").as_deref(),
            Some("translateX(10px)")
        );
        assert_eq!(
            value("transition: -webkit-transform 1s", "transition-property").as_deref(),
            Some("transform")
        );
        let (styles, id, _) = style("@supports (-webkit-transform: none) { div { width: 10px } }");
        assert_eq!(
            styles.pool.serialize_property(id, "width").as_deref(),
            Some("10px")
        );
    }

    #[test]
    fn origin_component_longhands_have_no_computed_value() {
        let (styles, id, _) = style(
            "div { -webkit-transform-origin-x: 10px; -webkit-transform-origin-y: 20px; \
             -webkit-transform-origin-z: 30px; -webkit-perspective-origin-x: 10px; \
             -webkit-perspective-origin-y: 20px; }",
        );
        for prop in [
            "-webkit-transform-origin-x",
            "-webkit-transform-origin-y",
            "-webkit-transform-origin-z",
            "-webkit-perspective-origin-x",
            "-webkit-perspective-origin-y",
        ] {
            assert_eq!(styles.pool.serialize_property(id, prop), None, "{prop}");
        }
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "transform-origin")
                .as_deref(),
            Some("10px 20px 30px")
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "perspective-origin")
                .as_deref(),
            Some("10px 20px")
        );
    }

    #[test]
    fn webkit_border_image_reads_the_border_image_longhands() {
        let value = |css: &str| {
            let (styles, id, _) = style(&format!("div {{ {css} }}"));
            styles.pool.serialize_property(id, "-webkit-border-image")
        };
        assert_eq!(value("-webkit-border-image: 30").as_deref(), Some("none"));
        assert_eq!(
            value("-webkit-border-image: url(a.png) 30").as_deref(),
            Some("url(\"a.png\") 30 fill / 1 / 0 stretch")
        );
        assert_eq!(
            value("-webkit-border-image: url(a.png) 1.5 fill / 10px / 5px round").as_deref(),
            Some("url(\"a.png\") 2 fill / 10px / 5px round")
        );
        assert_eq!(
            value("border-image: url(a.png)").as_deref(),
            Some("url(\"a.png\") 100% / 1 / 0 stretch")
        );
    }

    fn custom_prop<'a>(styles: &'a DocumentStyles, id: StyleId, name: &str) -> Option<&'a str> {
        let atom = styles.pool.lookup_atom(name)?;
        let custom = styles.pool.get(id).custom_props;
        styles.pool.get_custom_prop(custom, atom)
    }

    #[test]
    fn wide_keyword_copies_keep_the_used_outline_width() {
        let child_outline = |child_css: &str| {
            let mut dom = TestDom::new();
            let parent = dom.create_element("section");
            dom.append_child(dom.root(), parent);
            let child = dom.create_element("div");
            dom.append_child(parent, child);
            let css =
                format!("section {{ color: red; outline: 2px solid; }} div {{ {child_css} }}");
            let config = crate::limits::SandConfig::default();
            let media = DefaultMediaEnv::default();
            let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[&css]);
            let boxed = *styles.pool.get(styles.style_for(child.as_usize()));
            styles.pool.paint(boxed.paint).outline_width
        };
        // An element without its own outline-width uses the medium initial width.
        assert_eq!(child_outline("color: inherit"), 3.0);
        assert_eq!(child_outline("outline-style: initial"), 3.0);
        assert_eq!(child_outline("outline-width: inherit"), 2.0);
        assert_eq!(child_outline("outline-style: inherit"), 3.0);
        let both = "outline-style: inherit; outline-width: inherit";
        assert_eq!(child_outline(both), 2.0);
    }

    #[test]
    fn outline_width_ignores_the_outline_style() {
        let width = |css: &str| {
            let (styles, _, b) = style(css);
            styles.pool.paint(b.paint).outline_width
        };
        assert_eq!(width("div { outline: red; }"), 3.0);
        assert_eq!(width("div { outline-width: 5px; }"), 5.0);
        assert_eq!(
            width("div { outline-width: 1.6px; outline-style: none; }"),
            1.0
        );
    }

    #[test]
    fn border_widths_snap_to_whole_pixels() {
        let css = "div { border-style: solid; border-width: 1.6px 0.4px 4px 0px; \
                   outline-style: solid; outline-width: 1.6px; }";
        let (styles, _, b) = style(css);
        assert_eq!(b.border_width, [1.0, 1.0, 4.0, 0.0]);
        assert_eq!(styles.pool.paint(b.paint).outline_width, 1.0);
        let css = "div { border-style: solid; border-width: thin thick medium; }";
        assert_eq!(style(css).2.border_width, [1.0, 5.0, 3.0, 5.0]);
        let css = "div { font-size: 10px; --w: 2.7px; border-top: var(--w) solid; \
                   border-left: calc(2.5px) solid; border-right: 0.16em solid; }";
        let w = style(css).2.border_width;
        assert_eq!((w[0], w[1], w[3]), (2.0, 1.0, 2.0));
    }

    #[test]
    fn line_height_calc_number_inherits_as_number() {
        let css = "div { font-size: 14px; line-height: calc(1.25/.875); }";
        let (styles, id, b) = style(css);
        assert_eq!(b.line_height, LineHeightValue::Number(1.25 / 0.875));
        assert!((b.line_height_px(1.0).unwrap_or_default() - 20.0).abs() < 1e-3);
        assert_eq!(styles.pool.inherit_from(id).line_height, b.line_height);
        let css = "div { --lh: calc(1.25/.875); line-height: var(--lh); }";
        assert_eq!(style(css).2.line_height, b.line_height);
        let css = "div { font-size: 14px; line-height: calc(10px + 5%); }";
        let px = LineHeightValue::Px(10.6875);
        assert_eq!(style(css).2.line_height, px);
    }

    #[test]
    fn font_size_keywords_use_the_monospace_base() {
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let chain = |styles: &[&str]| {
            let mut dom = TestDom::new();
            let mut parent = dom.root();
            for css in styles {
                let node = dom.create_element("div");
                dom.set_attr(node, "style", css);
                dom.append_child(parent, node);
                parent = node;
            }
            let r = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
            r.pool.get(r.style_for(parent.as_usize())).font_size
        };
        let serif = "font-size:medium;font-family:serif";
        let mono = "font-size:medium;font-family:monospace";
        let mono2 = "font-size:medium;font-family:monospace,monospace";
        let xl = "font-size:xx-large;font-family:serif";
        let xlm = "font-size:xx-large;font-family:monospace";
        let xl_list = "font-size:xx-large;font-family:monospace,serif";
        let two = "font-size:2em;font-family:monospace";
        let px20 = "font-size:20px;font-family:monospace";
        let small = "font-size:smaller;font-family:monospace";
        assert_eq!(chain(&["font:100 xx-large/1.2 monospace"]), 26.0);
        assert_eq!(chain(&["font-size:xx-large;font-family:serif"]), 32.0);
        assert_eq!(chain(&[xl_list]), 32.0);
        assert_eq!(chain(&["font-size:medium;font-family:monospace"]), 13.0);
        assert_eq!(chain(&["font-size:medium;font-family:serif"]), 16.0);
        assert_eq!(chain(&[mono2]), 16.0);
        assert_eq!(chain(&["font-size:32px;font-family:monospace"]), 32.0);
        assert_eq!(chain(&[xl, "font-family:monospace"]), 26.0);
        assert_eq!(chain(&[xlm, "font-family:serif"]), 32.0);
        assert!((chain(&[serif, "font:85% monospace"]) - 11.05).abs() < 1e-3);
        assert_eq!(chain(&[serif, two]), 26.0);
        assert_eq!(chain(&[serif, two, "font-family:serif"]), 32.0);
        assert_eq!(chain(&[mono, "font-size:1em"]), 13.0);
        assert_eq!(chain(&[px20]), 20.0);
        assert_eq!(chain(&[px20, "font-family:serif"]), 20.0);
        assert!((chain(&[serif, small]) - 13.0 / 1.2).abs() < 1e-3);
    }

    #[test]
    fn font_size_keyword_relative_floor_raises_only_used_size() {
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let resolve = |css: &str| {
            let mut dom = TestDom::new();
            let mut parent = dom.root();
            for part in css.split('|') {
                let node = dom.create_element("div");
                dom.set_attr(node, "style", part);
                dom.append_child(parent, node);
                parent = node;
            }
            let r = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
            let id = r.style_for(parent.as_usize());
            let boxed = *r.pool.get(id);
            (r, id, boxed)
        };
        type Case = (&'static str, f32, f32, &'static str, Option<f32>);
        let cases: &[Case] = &[
            ("font:20%/1.2 serif", 3.2, 9.0, "9px", Some(10.8)),
            ("font-size:0%", 0.0, 0.0, "0px", None),
            ("font-size:3px", 3.0, 3.0, "3px", None),
            (
                "font:20%/1.2 serif|font-size:200%",
                6.4,
                9.0,
                "9px",
                Some(10.8),
            ),
            (
                "font:20%/1.2 serif|font-size:20px",
                20.0,
                20.0,
                "20px",
                Some(24.0),
            ),
            (
                "font-size:x-small|font-size:smaller|font-size:smaller",
                10.0 / 1.44,
                9.0,
                "9px",
                None,
            ),
            (
                "font:20%/1.2 serif|font-size:2ex",
                3.2,
                9.0,
                "9px",
                Some(10.8),
            ),
        ];
        for &(css, computed, used, serialized, line) in cases {
            let (r, id, b) = resolve(css);
            assert!((b.font_size - computed).abs() < 1e-3, "{css}");
            assert!((b.used_font_size(1.0) - used).abs() < 1e-3, "{css}");
            let font_size = r.pool.serialize_property(id, "font-size");
            assert_eq!(font_size.as_deref(), Some(serialized));
            match line {
                Some(px) => assert!(
                    (b.line_height_px(1.0).unwrap_or_default() - px).abs() < 1e-3,
                    "{css}"
                ),
                None => assert_eq!(b.line_height_px(1.0), None, "{css}"),
            }
        }
        let (_, _, b) = resolve("font:20%/1.2 serif;width:1em");
        assert!(matches!(b.width, LengthPctAuto::Px(px) if (px - 3.2).abs() < 1e-3));
        assert_eq!(b.used_font_size(2.0), 18.0);
        let (_, _, b) = resolve("font:20%/1.2 serif|font-size:2ex|font-size:200%");
        assert_eq!(b.used_font_size(1.0), 6.4);
        for unit in ["2rex", "2rch", "2rcap", "2ric"] {
            assert!(!parse::font_size_uses_keyword_floor(unit), "{unit}");
        }
        assert!(parse::font_size_uses_keyword_floor("1e2ex"));
    }

    #[test]
    fn float_computes_to_none_when_out_of_flow() {
        let css = "div { float: left; position: absolute; }";
        let b = style(css).2;
        assert_eq!((b.float, b.display), (FloatSide::None, DisplayMode::Block));
        let css = "div { position: fixed; float: left; }";
        assert_eq!(style(css).2.float, FloatSide::None);
        let css = "div { float: left; position: relative; }";
        assert_eq!(style(css).2.float, FloatSide::Left);
    }

    #[test]
    fn math_min_max_mix_applies_and_invalid_falls_back() {
        let css = "div { width: 50px; width: min(10px, 50%); \
                   max-height: min(10px, 50%); margin-left: calc(10px + min(5%, 20px)); \
                   padding-top: clamp(100px, 50%, 300px); }";
        let (styles, _, b) = style(css);
        let LengthPctAuto::Expr(id) = b.width else {
            panic!("width should be an expression");
        };
        assert_eq!(styles.pool.resolve_calc_expr(id, 100.0), 10.0);
        assert!(matches!(b.margin[3], LengthPctAuto::Expr(_)));
        let rare = styles.pool.rare_layout(b.rare_layout);
        assert!(matches!(rare.max_height, LengthPctAuto::Expr(_)));
        assert!(matches!(b.padding[0], LengthPct::Expr(_)));
        let css = "div { width: 50px; width: min(10px, 5); }";
        assert_eq!(style(css).2.width, LengthPctAuto::Px(50.0));
    }

    #[test]
    fn calc_size_keyword_basis_is_sizing_only() {
        use crate::values::calc::CalcNode;
        let (styles, id, b) = style("div { width: calc-size(auto, size) }");
        let LengthPctAuto::CalcSize(expr) = b.width else {
            panic!("width should be a calc-size expression");
        };
        assert!(matches!(
            styles.pool.calc_expr(expr),
            CalcNode::CalcSize {
                basis: crate::values::calc::CalcSizeBasis::Keyword("auto"),
                ..
            }
        ));
        assert_eq!(
            styles.pool.serialize_property(id, "width").as_deref(),
            Some("calc-size(auto, size)")
        );
        let (styles, id, _) = style("div { width: calc-size(fit-content, 50% + size / 2) }");
        assert_eq!(
            styles.pool.serialize_property(id, "width").as_deref(),
            Some("calc-size(fit-content, 50% + (0.5 * size))")
        );
        let (styles, _, b) = style("div { max-width: 50px; max-width: calc-size(auto, size) }");
        assert_eq!(
            styles.pool.rare_layout(b.rare_layout).max_width,
            LengthPctAuto::Px(50.0)
        );
        let (styles, _, b) = style("div { max-width: calc-size(max-content, size) }");
        assert!(matches!(
            styles.pool.rare_layout(b.rare_layout).max_width,
            LengthPctAuto::CalcSize(_)
        ));
        let (_, _, b) =
            style("div { margin-left: 7px; margin-left: calc-size(min-content, size) }");
        assert_eq!(b.margin[3], LengthPctAuto::Px(7.0));
        let (_, _, b) = style("div { padding-top: 7px; padding-top: calc-size(auto, size) }");
        assert_eq!(b.padding[0], LengthPct::Px(7.0));
        let (styles, _, b) = style("div { flex-basis: content }");
        assert_eq!(
            styles.pool.rare_layout(b.rare_layout).flex_basis,
            LengthPctAuto::Content
        );
        let (styles, _, b) = style("div { flex-basis: calc-size(content, size) }");
        assert!(matches!(
            styles.pool.rare_layout(b.rare_layout).flex_basis,
            LengthPctAuto::CalcSize(_)
        ));
        let (_, _, b) = style("div { width: 10px; width: content }");
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
        let (_, _, b) = style("div { width: 10px; width: calc-size(content, size) }");
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
        let (_, _, b) = style("div { width: calc-size(stretch, size) }");
        assert!(matches!(b.width, LengthPctAuto::CalcSize(_)));
        let (_, _, b) = style("div { width: calc-size(100px, size + 10px) }");
        assert_eq!(b.width, LengthPctAuto::Px(110.0));
    }

    #[test]
    fn calc_size_wpt_parsing_table() {
        let limits = crate::limits::StyleLimits::default();
        let valid = "width|calc-size(auto, size);min-width|calc-size(auto, size);height|calc-size(auto, size);min-height|calc-size(auto, size);width|calc-size(max-content, size);height|calc-size(max-content, size);max-width|calc-size(max-content, size);max-height|calc-size(max-content, size);min-width|calc-size(max-content, size);min-height|calc-size(max-content, size);block-size|calc-size(max-content, size);inline-size|calc-size(max-content, size);max-block-size|calc-size(max-content, size);max-inline-size|calc-size(max-content, size);min-block-size|calc-size(max-content, size);min-inline-size|calc-size(max-content, size);width|calc-size(fit-content, size);height|calc-size(min-content, size * 2);max-width|calc-size(max-content, size / 2);max-height|calc-size(fit-content, 30px + size / 2);width|calc-size(fit-content, 50% + size / 2);width|calc-size(any, 25em);width|calc-size(any, 40%);width|calc-size(any, 50px + 30%);width|calc-size(calc-size(any, 30px), size);width|calc-size(10px, sign(size) * size);width|calc-size(30px, 25em);width|calc-size(calc-size(any, 30px), 25em);width|calc-size(calc-size(2in, 30px), 25em);width|calc-size(calc-size(min-content, 30px), 25em);width|calc-size(calc-size(min-content, size), size);flex-basis|calc-size(any, 50px);flex-basis|calc-size(auto, size);flex-basis|calc-size(min-content, size);flex-basis|calc-size(max-content, size);flex-basis|calc-size(fit-content, size);flex-basis|calc-size(content, size);width|calc-size(0px, 0px)";
        let invalid = "max-height|calc-size(auto, size);max-width|calc-size(auto, size);height|calc-size(none, size);width|calc-size(none, size);min-height|calc-size(none, size);min-width|calc-size(none, size);max-height|calc-size(none, size);max-width|calc-size(none, size);max-inline-size|calc-size(auto, size);width|calc-size(any, size);width|calc-size(any, fit-content);width|calc-size(any, max-content);width|calc-size(any, min-content);width|size;width|sign(size);width|calc(50px * sign(size));width|calc-size(any, calc-size(10px, sign(size) * size));width|calc-size(any, calc-size(any, 10px));width|calc(calc-size(auto, size));width|calc(50px * sign(calc-size(auto, size)));width|calc(calc-size(auto, size) + calc-size(auto, size));width|calc(abs(calc-size(auto, size)));width|calc(100px * progress(calc-size(auto, size) from calc-size(auto, 0px) to calc-size(auto, size)));width|calc(100px * progress(calc-size(auto, size) from 0px to 100px));width|calc(100px * progress(50px from calc-size(auto, 0px) to calc-size(auto, size)));width|min(calc-size(auto, 0px), calc-size(auto, size));width|calc(min(calc-size(auto, 0px), calc-size(auto, size)));width|max(calc-size(auto, 0px), calc-size(auto, size));width|calc(max(calc-size(auto, 0px), calc-size(auto, size)));width|clamp(calc-size(auto, 0px), calc-size(auto, 30px), calc-size(auto, size));width|calc(clamp(calc-size(auto, 0px), calc-size(auto, 30px), calc-size(auto, size)));width|calc(cos(calc-size(auto, 0px)));width|calc(atan2(calc-size(auto, size), calc-size(auto, 50px)));width|calc(sqrt(calc-size(auto, 0px)));width|calc(hypot(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(round(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(round(calc-size(auto, size * 0.5)));width|calc(mod(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(rem(calc-size(auto, size * 0.5), calc-size(auto, size)));height|calc(12% + calc-size(any, 31%));width|calc-size(30px);width|calc-size(min(30px, 2em));width|calc-size(any);width|calc-size(calc-size(any, 30px));width|calc-size(size);width|calc-size(fit-content);width|calc-size(calc-size(fit-content, size * 2));width|calc-size(calc-size(30px));width|calc-size(content, size);height|calc-size(content, size);max-width|calc-size(content, size);max-height|calc-size(content, size);min-width|calc-size(content, size);min-height|calc-size(content, size);width|calc-size(0, 0px);width|calc-size(0px, 0);width|calc-size(0, 0)";
        for (table, ok) in [(valid, true), (invalid, false)] {
            for entry in table.split(';') {
                let (prop, value) = entry.split_once('|').expect(entry);
                let id = crate::properties::lookup_property(prop).expect(prop);
                assert_eq!(longhand_accepts(id, value, &limits), ok, "{prop}: {value}");
            }
        }
    }

    #[test]
    fn calc_size_serialization_round_trips() {
        for value in [
            "calc-size(auto, 10px - 20px)",
            "calc-size(auto, size - size * 3)",
            "calc-size(auto, 10px + min(size, 30px))",
        ] {
            let (styles, id, _) = style(&format!("div {{ width: {value} }}"));
            let text = styles
                .pool
                .serialize_property(id, "width")
                .expect("serialize");
            assert!(text.starts_with("calc-size(auto, "), "{value} -> {text}");
            let (styles, id, _) = style(&format!("div {{ width: {text} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, "width").as_deref(),
                Some(text.as_str())
            );
        }
        let forms = "calc-size(min-content, size * 2)=calc-size(min-content, 2 * size);calc-size(max-content, size / 2)=calc-size(max-content, 0.5 * size);calc-size(fit-content, 30px + size / 2)=calc-size(fit-content, 30px + (0.5 * size));calc-size(fit-content, 50% + size / 2)=calc-size(fit-content, 50% + (0.5 * size))";
        for entry in forms.split(';') {
            let (value, expected) = entry.split_once('=').expect(entry);
            let (styles, id, _) = style(&format!("div {{ width: {value} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, "width").as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn webkit_box_line_clamp_and_orient() {
        let flow =
            style("div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2 }")
                .2;
        assert_eq!(flow.display, DisplayMode::FlowRoot);
        let inline = nested_style(
            "div { display:-webkit-inline-box; -webkit-box-orient:vertical; -webkit-line-clamp:2 }",
        )
        .2;
        assert_eq!(inline.display, DisplayMode::InlineBlock);
        for css in [
            "div { display:-webkit-box; -webkit-box-orient:vertical }",
            "div { display:-webkit-box; -webkit-line-clamp:2 }",
            "div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:none }",
            "div { display:flex; -webkit-box-orient:vertical; -webkit-line-clamp:2 }",
        ] {
            assert_eq!(style(css).2.display, DisplayMode::Flex, "{css}");
        }
        let vertical =
            style("div { display:-webkit-box; -webkit-box-orient:vertical; flex-direction:row }");
        assert_eq!(
            vertical
                .0
                .pool
                .rare_layout(vertical.2.rare_layout)
                .flex_direction,
            FlexDirection::Column
        );
        let horizontal = style("div { display:-webkit-box; flex-direction:column }");
        assert_eq!(
            horizontal
                .0
                .pool
                .rare_layout(horizontal.2.rare_layout)
                .flex_direction,
            FlexDirection::Row
        );
        let clamped = style("div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2; flex-direction:column }");
        assert_eq!(
            clamped
                .0
                .pool
                .rare_layout(clamped.2.rare_layout)
                .flex_direction,
            FlexDirection::Column
        );
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "style", "display:flex");
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(
            child,
            "style",
            "display:-webkit-inline-box; -webkit-box-orient:vertical; -webkit-line-clamp:2",
        );
        dom.append_child(parent, child);
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[],
        );
        let b = *styles.pool.get(styles.style_for(child.as_usize()));
        assert_eq!(b.display, DisplayMode::FlowRoot);
    }

    #[test]
    fn white_space_and_text_wrap_longhands() {
        let cases = [
            (
                "div { white-space: pre-wrap; text-wrap: nowrap }",
                WhiteSpaceMode::Pre,
            ),
            (
                "div { text-wrap: nowrap; white-space: pre-wrap }",
                WhiteSpaceMode::PreWrap,
            ),
            (
                "div { white-space: pre; text-wrap: balance }",
                WhiteSpaceMode::PreWrap,
            ),
            ("div { text-wrap: nowrap }", WhiteSpaceMode::Nowrap),
            (
                "div { --x: pre-wrap; white-space: var(--x); text-wrap: nowrap }",
                WhiteSpaceMode::Pre,
            ),
            (
                "div { white-space: initial; text-wrap: nowrap }",
                WhiteSpaceMode::Nowrap,
            ),
        ];
        for (css, expected) in cases {
            assert_eq!(style(css).2.white_space, expected, "{css}");
        }
        let balanced = style("div { white-space: pre; text-wrap: balance }");
        assert_eq!(balanced.2.text_wrap, TextWrapStyle::Balance);
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "style", "white-space: nowrap");
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "style", "text-wrap: wrap");
        dom.append_child(parent, child);
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[],
        );
        let b = *styles.pool.get(styles.style_for(child.as_usize()));
        assert_eq!(b.white_space, WhiteSpaceMode::Normal);
        let (styles, id, _) = style("div { white-space: pre-wrap; text-wrap: balance }");
        assert_eq!(
            styles.pool.serialize_property(id, "white-space").as_deref(),
            Some("pre-wrap")
        );
        assert_eq!(
            styles.pool.serialize_property(id, "text-wrap").as_deref(),
            Some("balance")
        );
    }

    #[test]
    fn color_properties_serialize_current_color() {
        let props = ["outline-color", "text-decoration-color", "border-top-color"];
        let (styles, id, _) = style("div { color: blue }");
        for prop in props {
            let value = styles.pool.serialize_property(id, prop);
            assert_eq!(value.as_deref(), Some("rgb(0, 0, 255)"), "{prop}");
        }
        let css = "div { color: blue; outline-color: red; \
                   border-top-color: red; text-decoration-color: red }";
        let (styles, id, _) = style(css);
        for prop in props {
            let value = styles.pool.serialize_property(id, prop);
            assert_eq!(value.as_deref(), Some("rgb(255, 0, 0)"), "{prop}");
        }
    }

    #[test]
    fn color_scheme_drives_system_colors() {
        let ua = "button { color: ButtonText; background-color: ButtonFace; }";
        let config = crate::limits::SandConfig {
            ua_stylesheet: ua.to_owned(),
            ..Default::default()
        };
        let mut dom = TestDom::new();
        let root = dom.root();
        let dk = dom.create_element("div");
        dom.set_attr(dk, "id", "dk");
        dom.append_child(root, dk);
        let button = dom.create_element("button");
        dom.append_child(dk, button);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &["#dk { color-scheme: dark }"],
        );
        let b = *styles.pool.get(styles.style_for(button.as_usize()));
        let paint = styles.pool.paint(b.paint);
        assert_eq!(
            styles.pool.color_rgba8(paint.color),
            Rgba8::rgba(255, 255, 255, 255)
        );
        assert_eq!(
            styles.pool.color_rgba8(paint.background_color),
            Rgba8::rgba(107, 107, 107, 255)
        );
        let direct = dom.create_element("button");
        dom.set_attr(
            direct,
            "style",
            "color: ButtonText; background-color: ButtonFace; color-scheme: dark",
        );
        dom.append_child(root, direct);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[],
        );
        let b = *styles.pool.get(styles.style_for(direct.as_usize()));
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::rgba(255, 255, 255, 255)
        );
        let media = DefaultMediaEnv {
            dark: true,
            ..Default::default()
        };
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let b = *styles.pool.get(styles.style_for(button.as_usize()));
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::BLACK
        );
    }

    #[test]
    fn place_content_keeps_overflow_safety() {
        let (styles, id, b) = style("div { place-content: space-evenly unsafe end; }");
        let rare = styles.pool.rare_layout(b.rare_layout);
        assert_eq!(rare.align_content, AlignValue::SpaceEvenly);
        assert_eq!(rare.justify_content, AlignValue::UnsafeEnd);
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "justify-content")
                .as_deref(),
            Some("unsafe end")
        );
    }

    #[test]
    fn logical_float_and_clear_follow_direction() {
        let css = "div { float: inline-start; clear: inline-end; }";
        let b = style(css).2;
        assert_eq!(
            (b.float, b.clear),
            (FloatSide::InlineStart, ClearSide::InlineEnd)
        );
        assert_eq!(b.float.resolved(b.direction), FloatSide::Left);
        assert_eq!(b.clear.resolved(b.direction), ClearSide::Right);
        let css = "div { direction: rtl; float: inline-end; clear: inline-start; }";
        let (styles, id, b) = style(css);
        assert_eq!(b.direction, Direction::Rtl);
        assert_eq!(
            (b.float, b.clear),
            (FloatSide::InlineEnd, ClearSide::InlineStart)
        );
        assert_eq!(b.float.resolved(b.direction), FloatSide::Left);
        assert_eq!(b.clear.resolved(b.direction), ClearSide::Right);
        assert_eq!(
            styles.pool.serialize_property(id, "clear").as_deref(),
            Some("inline-start")
        );
        assert_eq!(
            styles.pool.serialize_property(id, "float").as_deref(),
            Some("inline-end")
        );
        let css = "div { direction: rtl; float: left; }";
        assert_eq!(style(css).2.float, FloatSide::Left);
    }

    #[test]
    fn var_shorthand_resolves_and_font_family_cache_matches() {
        let css = "div { --pad: 4px 8px; padding: var(--pad); }";
        let (_, _, b) = style(css);
        assert_eq!(
            b.padding,
            [
                LengthPct::Px(4.0),
                LengthPct::Px(8.0),
                LengthPct::Px(4.0),
                LengthPct::Px(8.0),
            ]
        );
        let mut dom = TestDom::new();
        let root = dom.root();
        let first = dom.create_element("div");
        dom.set_attr(first, "style", "font-family: Arial, sans-serif");
        dom.append_child(root, first);
        let second = dom.create_element("div");
        dom.set_attr(second, "style", "font-family: Arial, sans-serif");
        dom.append_child(root, second);
        let generic = dom.create_element("div");
        dom.set_attr(generic, "style", "font-family: monospace");
        dom.append_child(root, generic);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[],
        );
        let a = *styles.pool.get(styles.style_for(first.as_usize()));
        let b = *styles.pool.get(styles.style_for(second.as_usize()));
        let g = *styles.pool.get(styles.style_for(generic.as_usize()));
        assert_eq!(a.font_family, b.font_family);
        assert_ne!(a.font_family, FontFamilyId(0));
        assert_eq!(a.generic_family, GenericFamily::SansSerif);
        assert_eq!(
            styles.pool.font_families(a.font_family),
            ["Arial".to_owned(), "sans-serif".to_owned()].as_slice()
        );
        assert_eq!(g.font_family, FontFamilyId(0));
        assert_eq!(g.generic_family, GenericFamily::Monospace);
    }

    #[test]
    fn font_family_cache_is_bounded() {
        let mut pool = StylePool::new();
        let mut cold = ColdApplyState::default();
        let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
        for index in 0..40 {
            apply_font_family(&mut state, &format!("Font{index}"), &mut pool);
        }
        assert_eq!(state.cold.font_families.len(), FONT_FAMILY_CACHE_MAX);
        let last = pool.font_families(state.box_style.font_family);
        assert_eq!(last, ["Font39".to_owned()].as_slice());
    }

    #[test]
    fn font_family_cache_keeps_system_font_lists() {
        let list = "AlibabaSans, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, \
                    'Helvetica Neue', Arial, 'Noto Sans', sans-serif, 'Apple Color Emoji', \
                    'Segoe UI Emoji', 'Segoe UI Symbol', 'Noto Color Emoji'";
        let mut pool = StylePool::new();
        let mut cold = ColdApplyState::default();
        let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
        assert!(apply_font_family(&mut state, list, &mut pool));
        assert!(state.cold.font_families.contains_key(list));
        let long = format!("{list}, {}", "x".repeat(FONT_FAMILY_KEY_MAX));
        assert!(apply_font_family(&mut state, &long, &mut pool));
        assert!(!state.cold.font_families.contains_key(long.as_str()));
    }

    #[test]
    fn font_family_serializes_by_canonical_name_form() {
        let cases = [
            ("\"Times New Roman\"", "Times New Roman"),
            ("'Veronica'", "Veronica"),
            ("Twisty Tie", "Twisty Tie"),
            ("'34J'", "\"34J\""),
            ("'1'", "\"1\""),
            ("'21st Century'", "\"21st Century\""),
            ("'A  B'", "\"A  B\""),
            ("\" A\"", "\" A\""),
            ("\"A \"", "\"A \""),
            ("'Red/Black'", "\"Red/Black\""),
            ("\"inherit\"", "\"inherit\""),
            ("\"default\"", "\"default\""),
            ("\"initial\"", "\"initial\""),
            ("\"revert-rule\"", "\"revert-rule\""),
            ("\"serif\"", "\"serif\""),
            ("\"Serif\"", "\"Serif\""),
            ("\"system-ui\"", "\"system-ui\""),
            ("-apple-system", "-apple-system"),
            ("\"-apple-system\"", "-apple-system"),
            ("BlinkMacSystemFont", "BlinkMacSystemFont"),
            ("\"-1a\"", "\"-1a\""),
            ("'\\31 23'", "\"123\""),
            ("納豆嫌い", "納豆嫌い"),
            ("\"a\u{0}b\"", "a\u{FFFD}b"),
            ("serif", "serif"),
            (
                "\"New Century Schoolbook\", serif",
                "New Century Schoolbook, serif",
            ),
            ("'21st Century', fantasy", "\"21st Century\", fantasy"),
            ("\"inherit\", \"serif\"", "\"inherit\", \"serif\""),
            (
                "Twisty Tie, '34J', \"serif\", Veronica, sans-serif",
                "Twisty Tie, \"34J\", \"serif\", Veronica, sans-serif",
            ),
            (
                "Arial, sans-serif, \"Apple Color Emoji\"",
                "Arial, sans-serif, Apple Color Emoji",
            ),
            ("--foo", "\"--foo\""),
            ("emoji monospace", "emoji monospace"),
            ("monospace, monospace", "monospace, monospace"),
            ("\"serif\", serif", "\"serif\", serif"),
            ("'A\"B'", "\"A\\\"B\""),
        ];
        for (value, expected) in cases {
            let css = format!("div {{ font-family: {value} }}");
            let (styles, id, _) = style(&css);
            assert_eq!(
                styles.pool.serialize_property(id, "font-family").as_deref(),
                Some(expected),
                "{value}"
            );
        }
        let (styles, id, _) = style("div { font: 12px/1 Arial, sans-serif, Foo }");
        assert_eq!(
            styles.pool.serialize_property(id, "font-family").as_deref(),
            Some("Arial, sans-serif, Foo")
        );
    }

    #[test]
    fn content_serializes_css_strings_with_double_quotes() {
        let cases = [
            ("''", "\"\""),
            ("'a\"b'", "\"a\\\"b\""),
            ("\"a\\\\b\"", "\"a\\\\b\""),
            ("'\\201C'", "\"\u{201c}\""),
            ("'\\a'", "\"\\a \""),
            (
                "'a' counter(x) url(a.png)",
                "\"a\" counter(x) url(\"a.png\")",
            ),
            (
                "linear-gradient(red, blue)",
                "linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            ("url(a.png)", "url(\"a.png\")"),
            ("'a' / 'alt'", "\"a\" / \"alt\""),
            ("counters(x, '.')", "counters(x, \".\")"),
            ("counter(name, decimal)", "counter(name)"),
            (
                "counter(name, symbols(symbolic \"a\"))",
                "counter(name, symbols(\"a\"))",
            ),
            ("counters(name, \".\", DECIMAL)", "counters(name, \".\")"),
            ("counter(name, lower-roman)", "counter(name, lower-roman)"),
            (
                "open-quote close-quote no-open-quote no-close-quote",
                "open-quote close-quote no-open-quote no-close-quote",
            ),
            ("'a\\'b'", "\"a'b\""),
            ("\"plain\"", "\"plain\""),
            ("none", "normal"),
        ];
        for (value, expected) in cases {
            let css = format!("div {{ content: {value} }}");
            let (styles, _, boxed) = style(&css);
            let rare = styles.pool.rare_layout(boxed.rare_layout);
            assert_eq!(
                styles.pool.content(rare.content).to_css(),
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn display_preserves_webkit_box_keyword() {
        let cases = [
            ("display: -webkit-box", "-webkit-box"),
            ("display: -webkit-inline-box", "-webkit-inline-box"),
            ("display: flex", "flex"),
            ("display: -webkit-flex", "flex"),
            ("display: -webkit-box; display: flex", "flex"),
            (
                "display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2",
                "flow-root",
            ),
        ];
        for (decl, expected) in cases {
            let (styles, id, _) = nested_style(&format!("div {{ {decl} }}"));
            assert_eq!(
                styles.pool.serialize_property(id, "display").as_deref(),
                Some(expected),
                "{decl}"
            );
        }
    }

    fn indexed(arena: &mut String, property: PropertyId, value: &str) -> IndexedDecl {
        IndexedDecl {
            property,
            custom_id: 7,
            value: push_text(arena, value).expect("arena has room"),
            important: false,
            pending_shorthand: None,
            compiled: CompiledValue::Raw,
            border_image_reset: false,
        }
    }

    fn winner(src: u32, property: PropertyId) -> WinnerEntry {
        WinnerEntry {
            key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
            compiled: CompiledValue::Raw,
            src,
            property,
            border_image_reset: false,
        }
    }

    #[test]
    fn winner_entry_stays_compact_and_resolves_every_arena() {
        assert!(std::mem::size_of::<WinnerEntry>() <= 32);
        let (mut eager_arena, mut lazy_arena, mut inline_arena) =
            (String::new(), String::new(), String::new());
        let eager = [indexed(&mut eager_arena, PropertyId::Color, "red")];
        let lazy = [indexed(&mut lazy_arena, PropertyId::Width, "10px")];
        let inline = [indexed(&mut inline_arena, PropertyId::MarginTop, "1px")];
        let hints = [(PropertyId::Width, "50%".to_owned())];
        let sources = WinnerSources {
            eager: &eager,
            lazy: &lazy,
            hints: &hints,
            inline: &inline,
            eager_arena: &eager_arena,
            lazy_arena: &lazy_arena,
            inline_arena: &inline_arena,
            attrs: &NO_ATTRS,
            has_attr: false,
        };
        let cases = [
            (src_handle(SRC_EAGER, 0), PropertyId::Color, "red", 7),
            (src_handle(SRC_LAZY, 0), PropertyId::Width, "10px", 7),
            (src_handle(SRC_HINT, 0), PropertyId::Width, "50%", 0),
            (src_handle(SRC_INLINE, 0), PropertyId::MarginTop, "1px", 7),
        ];
        for (src, property, value, custom_id) in cases {
            let decl = sources
                .decl(winner(src, property))
                .expect("source resolves");
            assert_eq!(decl.property, property);
            assert_eq!(decl.value, value);
            assert_eq!(decl.custom_id, custom_id);
        }
        let out_of_range = [
            src_handle(SRC_EAGER, 1),
            src_handle(SRC_LAZY, 1),
            src_handle(SRC_HINT, 1),
            src_handle(SRC_INLINE, 1),
        ];
        for src in out_of_range {
            assert!(sources.decl(winner(src, PropertyId::Color)).is_none());
        }
        // A span the arena cannot cover resolves to no declaration, not wrong text.
        let short = WinnerSources {
            eager: &eager,
            lazy: &lazy,
            hints: &hints,
            inline: &inline,
            eager_arena: "",
            lazy_arena: "",
            inline_arena: "",
            attrs: &NO_ATTRS,
            has_attr: false,
        };
        for kind in [SRC_EAGER, SRC_LAZY, SRC_INLINE] {
            let entry = winner(src_handle(kind, 0), PropertyId::Color);
            assert!(short.decl(entry).is_none());
        }
    }

    #[test]
    fn custom_values_stay_exact_across_elements_and_registries() {
        let css = "@property --tone { syntax: \"<color>\"; inherits: false; \
                   initial-value: #000000; } \
                   div { --accent: rebeccapurple; --ref: var(--accent); } \
                   .a { --source: #ff0000; --tone: var(--source); } \
                   .b { --source: #0000ff; --tone: var(--source); }";
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut nodes = Vec::new();
        for index in 0..24 {
            let node = dom.create_element("div");
            if index % 3 == 0 {
                dom.set_attr(node, "style", "--accent: teal");
            }
            let class = if index % 2 == 0 { "a" } else { "b" };
            dom.set_attr(node, "class", class);
            dom.append_child(root, node);
            nodes.push(node);
        }
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        let accent = styles.pool.lookup_atom("--accent").expect("accent atom");
        let ref_atom = styles.pool.lookup_atom("--ref").expect("ref atom");
        let tone = styles.pool.lookup_atom("--tone").expect("tone atom");
        let plain = *styles.pool.get(styles.style_for(nodes[1].as_usize()));
        let shared = styles.pool.custom_prop_atom(plain.custom_props, accent);
        for (index, node) in nodes.iter().enumerate() {
            let boxed = *styles.pool.get(styles.style_for(node.as_usize()));
            let inline = index % 3 == 0;
            let text = if inline { "teal" } else { "rebeccapurple" };
            let atom = styles.pool.custom_prop_atom(boxed.custom_props, accent);
            let value = styles.pool.get_custom_prop(boxed.custom_props, accent);
            let reference = styles.pool.get_custom_prop(boxed.custom_props, ref_atom);
            let tone_value = styles.pool.get_custom_prop(boxed.custom_props, tone);
            let got = (atom == shared, value, reference);
            assert_eq!(got, (!inline, Some(text), Some(text)));
            let expected_tone = if index % 2 == 0 { "#ff0000" } else { "#0000ff" };
            assert_eq!(tone_value, Some(expected_tone));
        }
    }

    #[test]
    fn var_missing_iacvt_and_custom_inheritance() {
        let (_, _, b) = style("div { width: 10px; width: 10px var(--missing) }");
        assert_eq!(b.width, LengthPctAuto::Auto);
        let (_, _, b) = style("div { width: 10px; width: var(--missing, 20px) }");
        assert_eq!(b.width, LengthPctAuto::Px(20.0));
        let (styles, _, b) = style("div { color: red; --x: 123px; color: var(--x) }");
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::BLACK
        );
        let (_, _, b) = style("div { --a: var(--missing); width: var(--a, 20px) }");
        assert_eq!(b.width, LengthPctAuto::Px(20.0));
        let (_, _, b) = style("div { --x: 30px; width: var(--x, 20px) }");
        assert_eq!(b.width, LengthPctAuto::Px(30.0));
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "p");
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "c");
        dom.append_child(parent, child);
        let css = ".p { --a: 10px; --b: var(--a) } .c { --a: 20px; width: var(--b) }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[css],
        );
        let b = *styles.pool.get(styles.style_for(child.as_usize()));
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
    }

    #[test]
    fn background_var_expansion_keeps_a_large_data_uri() {
        use crate::computed::bg_filters::BgImage;
        let data = format!("data:image/png;base64,{}", "A".repeat(100_000));
        let image = format!("url({data})");
        let shorthand = format!("div {{ --img: {image}; background: var(--img) no-repeat }}");
        let longhand = format!("div {{ --img: {image}; background-image: var(--img) }}");
        let url_of = |css: &str| {
            let (styles, _, b) = style(css);
            let effects = styles.pool.effects(styles.pool.paint(b.paint).effects);
            match effects.background_images.as_slice() {
                [BgImage::Url(url)] => url.clone(),
                _ => String::new(),
            }
        };
        assert_eq!(url_of(&longhand), data);
        assert_eq!(url_of(&shorthand), data);
        let images_with = |limits: StyleLimits, css: &str| {
            let mut dom = TestDom::new();
            let root = dom.root();
            let node = dom.create_element("div");
            dom.append_child(root, node);
            let config = crate::limits::SandConfig {
                limits,
                ..crate::limits::SandConfig::default()
            };
            let styles = resolve_document(
                &dom,
                &DefaultMediaEnv::default(),
                &DefaultFontMetrics,
                &config,
                &[css],
            );
            let b = *styles.pool.get(styles.style_for(node.as_usize()));
            let effects = styles.pool.effects(styles.pool.paint(b.paint).effects);
            effects.background_images.len()
        };
        let small = StyleLimits {
            max_var_bytes: 64,
            ..StyleLimits::default()
        };
        // The expander path over budget makes the declaration invalid at computed time.
        assert_eq!(images_with(small, &shorthand), 0);
        assert_eq!(images_with(small, &longhand), 1);
        let doubling = "div { --b0: url(a); --b1: var(--b0), var(--b0); \
                        --b2: var(--b1), var(--b1); --b3: var(--b2), var(--b2); \
                        --b4: var(--b3), var(--b3); background-image: var(--b3), url(z) }";
        assert_eq!(images_with(small, doubling), 9);
        let over = doubling.replace("var(--b3), url(z)", "var(--b4), url(z)");
        assert_eq!(images_with(small, &over), 0);
    }

    #[test]
    fn revert_important_and_layer_rollbacks_are_iterative() {
        let (styles, _, b) = style("div { color: red; color: revert !important }");
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::BLACK
        );
        let red = Rgba8::rgba(255, 0, 0, 255);
        let css = "@layer a { div { color: red } } @layer b { div { color: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            red
        );
        let css = "@layer a { div { color: red } } @layer b { div { color: blue } }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::rgba(0, 0, 255, 255)
        );
        let css = "@layer a { div { color: red } } @layer b { div { color: 123bad } } \
                   @layer c { div { color: blue; color: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            red
        );
        let css = "@layer a { div { --x: red } } @layer b { div { --x: revert-layer } } \
                   div { color: var(--x) }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            red
        );
        let mut deep = String::from("@layer l0 { div { color: red } }");
        for i in 1..300 {
            deep.push_str(&format!("@layer l{i} {{ div {{ color: revert-layer }} }}"));
        }
        let (styles, _, b) = style(&deep);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            red
        );
    }

    #[test]
    fn invalid_literals_are_rejected_and_calc_clamps() {
        let (_, _, b) = style("div { font-size: 20px; font-size: -50% }");
        assert_eq!(b.font_size, 20.0);
        let (_, _, b) = style("div { width: 10px; width: none }");
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
        let (_, _, b) = style("div { width: 10px; width: max-content }");
        assert_eq!(b.width, LengthPctAuto::MaxContent);
        let (_, _, b) = style("div { padding-top: 7px; padding-top: -5px }");
        assert_eq!(b.padding[0], LengthPct::Px(7.0));
        let (_, _, b) = style("div { padding-top: calc(4px - 10px) }");
        assert_eq!(b.padding[0], LengthPct::Px(0.0));
        let (styles, _, b) = style("div { outline-offset: -2px }");
        assert_eq!(styles.pool.paint(b.paint).outline_offset, -2.0);
        let (styles, id, _) = style("div { outline-offset: inset }");
        assert_eq!(
            styles.pool.paint(styles.pool.get(id).paint).outline_offset,
            crate::computed::OUTLINE_OFFSET_INSET
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "outline-offset")
                .as_deref(),
            Some("inset")
        );
        let (styles, _, b) = style("div { outline-offset: 3px; outline-offset: 5% }");
        assert_eq!(styles.pool.paint(b.paint).outline_offset, 3.0);
        let (_, _, b) = style("div { margin-left: calc(0 - 10px) }");
        assert_eq!(b.margin[3], LengthPctAuto::Px(0.0));
        let (_, _, b) = style("div { margin-left: calc(0px - 10px) }");
        assert_eq!(b.margin[3], LengthPctAuto::Px(-10.0));
        let (styles, _, b) = style("div { column-width: 100px; column-width: none }");
        assert_eq!(
            styles.pool.rare_layout(b.rare_layout).column_width,
            Some(100.0)
        );
    }

    #[test]
    fn color_calc_channels_use_the_element_sizes() {
        let calc = "rgb(calc(sign(1em - 20px) * 255) 0 0)";
        for (size, expected) in [(10u8, 0u8), (30, 255)] {
            let want = Rgba8::rgba(expected, 0, 0, 255);
            let css = format!("div {{ font-size: {size}px; background-color: {calc} }}");
            let (styles, _, b) = style(&css);
            let paint = styles.pool.paint(b.paint);
            assert_eq!(styles.pool.color_rgba8(paint.background_color), want);
            let css = format!("div {{ font-size: {size}px; box-shadow: 0 0 {calc} }}");
            let (styles, _, b) = style(&css);
            let paint = styles.pool.paint(b.paint);
            let shadows = &styles.pool.effects(paint.effects).box_shadows;
            assert_eq!(styles.pool.color_rgba8(shadows[0].color), want);
            let css = format!("div {{ font-size: {size}px; color: {calc} }}");
            let (styles, _, b) = style(&css);
            assert_eq!(
                styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
                want
            );
        }
        let (styles, _, b) = style("div { color: rgb(1 2 3) }");
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::rgba(1, 2, 3, 255)
        );
        for context in [
            "rgb(calc(sibling-index() * 10) 0 0)",
            "rgb(calc(1em * 0) 0 0)",
        ] {
            assert_eq!(
                compile_value(
                    PropertyId::Color,
                    context,
                    &crate::limits::StyleLimits::default()
                ),
                CompiledValue::RawNoVar
            );
        }
    }

    #[test]
    fn border_inherit_line_height_and_overflow_clip() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "style", "border-top: 0px solid black");
        dom.append_child(root, parent);
        let child = dom.create_element("p");
        dom.set_attr(
            child,
            "style",
            "border-top-style: solid; border-top-width: inherit",
        );
        dom.append_child(parent, child);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[],
        );
        let b = *styles.pool.get(styles.style_for(child.as_usize()));
        assert_eq!(b.border_width[0], 0.0);
        let (styles, id, b) = style("div { width: 2lh; line-height: 40px }");
        assert_eq!(b.width, LengthPctAuto::Px(80.0));
        assert_eq!(b.line_height, LineHeightValue::Px(40.0));
        assert_eq!(
            styles.pool.inherit_from(id).line_height,
            LineHeightValue::Px(40.0)
        );
        let (styles, id, b) = style("div { line-height: 40px; width: 2lh }");
        assert_eq!(b.width, LengthPctAuto::Px(80.0));
        assert_eq!(b.line_height, LineHeightValue::Px(40.0));
        assert_eq!(
            styles.pool.inherit_from(id).line_height,
            LineHeightValue::Px(40.0)
        );
        let (_, _, b) = style("div { overflow-x: clip; overflow-y: visible }");
        assert_eq!(
            (b.overflow_x, b.overflow_y),
            (OverflowMode::Clip, OverflowMode::Visible)
        );
        let (_, _, b) = style("div { overflow-x: clip; overflow-y: auto }");
        assert_eq!(b.overflow_x, OverflowMode::Clip);
        let (_, _, b) = style("div { overflow-x: visible; overflow-y: auto }");
        assert_eq!(b.overflow_x, OverflowMode::Auto);
    }

    #[test]
    fn custom_property_aliases_share_one_element_budget() {
        let base = "x".repeat(1_000);
        let mut css = format!("div {{ --base: {base};");
        for index in 0..66 {
            css.push_str(&format!("--p{index}: var(--base);"));
        }
        css.push('}');
        let (styles, id, _) = style(&css);
        for index in 0..66 {
            let name = format!("--p{index}");
            assert_eq!(
                custom_prop(&styles, id, &name).map(str::len),
                Some(1_000),
                "{name}"
            );
        }
    }

    #[test]
    fn literal_custom_properties_are_not_limited_or_counted() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut nodes = Vec::new();
        for index in 0..1_000 {
            let value = format!("{}{index:04}", "x".repeat(4_996));
            let node = dom.create_element("div");
            dom.set_attr(node, "style", &format!("--lit: {value}"));
            dom.append_child(root, node);
            nodes.push(node);
        }
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[],
        );
        let Some(atom) = styles.pool.lookup_atom("--lit") else {
            panic!("atom");
        };
        for node in nodes {
            let id = styles.style_for(node.as_usize());
            let custom = styles.pool.get(id).custom_props;
            assert_eq!(
                styles.pool.get_custom_prop(custom, atom).map(str::len),
                Some(5_000)
            );
        }
    }

    #[test]
    fn custom_property_doubling_stops_at_the_value_limit() {
        let base = "x".repeat(100);
        let mut css = format!("div {{ --p0: {base};");
        for index in 1..=18 {
            css.push_str(&format!(
                "--p{index}: var(--p{}) var(--p{});",
                index - 1,
                index - 1
            ));
        }
        css.push('}');
        let (styles, id, _) = style(&css);
        let length = |name: &str| custom_prop(&styles, id, name).map(str::len);
        assert_eq!(length("--p14"), Some(1_654_783));
        assert_eq!(length("--p15"), None);
        assert_eq!(length("--p18"), None);
    }

    #[test]
    fn three_member_cycle_marks_late_member_and_self_reference() {
        let css = "div { --a: var(--b) var(--c); --b: var(--a); --c: var(--b); \
                   width: var(--a, 11px); height: var(--b, 22px); \
                   margin-left: var(--c, 33px) }";
        let (styles, id, boxed) = style(css);
        assert_eq!(boxed.width, LengthPctAuto::Px(11.0));
        assert_eq!(boxed.height, LengthPctAuto::Px(22.0));
        assert_eq!(boxed.margin[3], LengthPctAuto::Px(33.0));
        for name in ["--a", "--b", "--c"] {
            assert!(custom_prop(&styles, id, name).is_none(), "{name}");
        }
        let (styles, id, boxed) =
            style("div { --self: var(--self, 10px); width: var(--self, 20px) }");
        assert_eq!(boxed.width, LengthPctAuto::Px(20.0));
        assert!(custom_prop(&styles, id, "--self").is_none());
    }

    #[test]
    fn unused_var_fallback_cycle_is_ignored() {
        let css = "div { --a: var(--b, var(--a)); --b: 1px; width: var(--a, 5px); \
                   --c: var(--missing, var(--c)); height: var(--c, 7px) }";
        let (styles, id, boxed) = style(css);
        assert_eq!(custom_prop(&styles, id, "--a"), Some("1px"));
        assert_eq!(boxed.width, LengthPctAuto::Px(1.0));
        assert_eq!(custom_prop(&styles, id, "--c"), None);
        assert_eq!(boxed.height, LengthPctAuto::Px(7.0));
    }

    #[test]
    fn long_unused_fallback_chain_resolves_in_one_pass() {
        let mut css = String::from("div {");
        for index in 0..2000 {
            css.push_str(&format!(
                "--g{index}: var(--g{}, var(--g{index})); ",
                index + 1
            ));
        }
        css.push_str("--g2000: 1px; }");
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--g0"), Some("1px"));
    }

    #[test]
    fn fallback_cycle_with_cyclic_guard_stays_cyclic() {
        let css = "div { --a: var(--b, var(--a)); --b: var(--b); width: var(--a, 5px) }";
        let (styles, id, boxed) = style(css);
        assert!(custom_prop(&styles, id, "--a").is_none());
        assert_eq!(boxed.width, LengthPctAuto::Px(5.0));
    }

    #[test]
    fn one_value_with_many_var_references_resolves() {
        let mut css = String::from("div {");
        for index in 0..10_000 {
            css.push_str(&format!("--p{index}: x;"));
        }
        css.push_str("--all:");
        for index in 0..10_000 {
            if index > 0 {
                css.push(' ');
            }
            css.push_str(&format!("var(--p{index})"));
        }
        css.push_str(";}");
        let (styles, id, _) = style(&css);
        assert_eq!(
            custom_prop(&styles, id, "--all").map(str::len),
            Some(19_999)
        );
    }

    #[test]
    fn many_custom_names_resolve_without_quadratic_scan() {
        let mut css = String::from("div { --p0: 7px; ");
        for i in 1..20 {
            css.push_str(&format!("--p{i}: var(--p{}); ", i - 1));
        }
        css.push_str("--p0: 9px; width: var(--p19); }");
        let (_, _, b) = style(&css);
        assert_eq!(b.width, LengthPctAuto::Px(9.0));
        let (_, _, b) = style("div { --p0: 7px; width: var(--p0) }");
        assert_eq!(b.width, LengthPctAuto::Px(7.0));
    }

    #[test]
    fn many_revert_ceilings_use_map_without_quadratic_scan() {
        let props = [
            ("color", "red"),
            ("width", "10px"),
            ("height", "20px"),
            ("padding-top", "1px"),
            ("padding-right", "2px"),
            ("padding-bottom", "3px"),
            ("padding-left", "4px"),
            ("margin-top", "5px"),
            ("margin-right", "6px"),
            ("margin-bottom", "7px"),
            ("margin-left", "8px"),
            ("min-width", "9px"),
            ("min-height", "10px"),
            ("max-width", "11px"),
            ("max-height", "12px"),
            ("z-index", "13"),
            ("order", "14"),
            ("opacity", "0.5"),
            ("column-width", "15px"),
            ("flex-grow", "2"),
        ];
        let mut a = String::from("@layer a { div { ");
        let mut b = String::from("@layer b { div { ");
        for (prop, value) in props {
            a.push_str(&format!("{prop}: {value}; "));
            b.push_str(&format!("{prop}: revert-layer; "));
        }
        a.push_str("} }");
        b.push_str("} }");
        let (styles, _, boxed) = style(&format!("{a} {b}"));
        assert_eq!(
            styles
                .pool
                .color_rgba8(styles.pool.paint(boxed.paint).color),
            Rgba8::rgba(255, 0, 0, 255)
        );
        assert_eq!(boxed.width, LengthPctAuto::Px(10.0));
        assert_eq!(boxed.height, LengthPctAuto::Px(20.0));
        let rare = styles.pool.rare_layout(boxed.rare_layout);
        assert_eq!(
            boxed.padding,
            [
                LengthPct::Px(1.0),
                LengthPct::Px(2.0),
                LengthPct::Px(3.0),
                LengthPct::Px(4.0),
            ]
        );
        assert_eq!((rare.z_index, rare.order), (Some(13), 14));
        let mut a = String::from("@layer a { div { ");
        let mut b = String::from("@layer b { div { ");
        for i in 0..20 {
            a.push_str(&format!("--q{i}: 1px; "));
            b.push_str(&format!("--q{i}: revert-layer; "));
        }
        a.push_str("} }");
        b.push_str("} }");
        let css = format!("{a} {b} div {{ width: var(--q19) }}");
        let (_, _, boxed) = style(&css);
        assert_eq!(boxed.width, LengthPctAuto::Px(1.0));
    }

    #[test]
    fn compiled_and_raw_none_values_match() {
        let css = "div { --c: none; clip-path: circle(50%); clip-path: var(--c) }";
        let (styles, _, b) = style(css);
        let paint = styles.pool.paint(b.paint);
        assert!(styles.pool.effects(paint.effects).clip_path.is_none());
        let css = "div { --b: none; background-image: linear-gradient(red, blue); \
                   background-image: var(--b) }";
        let (styles, _, b) = style(css);
        let paint = styles.pool.paint(b.paint);
        assert!(styles
            .pool
            .effects(paint.effects)
            .background_images
            .is_empty());
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.set_attr(
            node,
            "style",
            "color-scheme: dark; color: color-mix(in srgb, light-dark(white, black) 50%, red)",
        );
        dom.append_child(root, node);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[],
        );
        let b = *styles.pool.get(styles.style_for(node.as_usize()));
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::rgba(128, 0, 0, 255)
        );
    }

    #[test]
    fn longhand_accepts_uses_the_real_parsers() {
        let limits = StyleLimits::default();
        assert!(longhand_accepts(PropertyId::Width, "inherit", &limits));
        assert!(longhand_accepts(PropertyId::Width, "var(--w)", &limits));
        assert!(longhand_accepts(
            PropertyId::Width,
            "calc(10px + 5%)",
            &limits
        ));
        assert!(!longhand_accepts(PropertyId::Width, "10nope", &limits));
        assert!(longhand_accepts(
            PropertyId::FontStyle,
            "oblique 10deg",
            &limits
        ));
        assert!(!longhand_accepts(
            PropertyId::FontStyle,
            "oblique 100deg",
            &limits
        ));
        assert!(longhand_accepts(
            PropertyId::JustifyItems,
            "legacy left",
            &limits
        ));
        assert!(!longhand_accepts(PropertyId::JustifyItems, "auto", &limits));
        assert!(longhand_accepts(
            PropertyId::FlexWrap,
            "wrap balance",
            &limits
        ));
        assert!(longhand_accepts(PropertyId::RowGap, "normal", &limits));
        assert!(longhand_accepts(PropertyId::OutlineStyle, "auto", &limits));
        assert!(!longhand_accepts(PropertyId::MaxWidth, "auto", &limits));
        assert!(longhand_accepts(PropertyId::MaxWidth, "none", &limits));
        assert!(!longhand_accepts(
            PropertyId::MaxInlineSize,
            "auto",
            &limits
        ));
        assert!(longhand_accepts(PropertyId::MinWidth, "auto", &limits));
        assert!(!longhand_accepts(
            PropertyId::TextAlign,
            "match-parent",
            &limits
        ));
        assert!(!longhand_accepts(
            PropertyId::TextAlign,
            "justify-all",
            &limits
        ));
        assert!(longhand_accepts(
            PropertyId::TextAlign,
            "-webkit-match-parent",
            &limits
        ));
        assert!(!longhand_accepts(
            PropertyId::TextAlignLast,
            "match-parent",
            &limits
        ));
        assert!(longhand_accepts(
            PropertyId::TabSize,
            "calc(10px + 0.5em)",
            &limits
        ));
    }

    #[test]
    fn longhand_accepts_early_properties_and_survives_scratch_resets() {
        let limits = StyleLimits::default();
        let cases = [
            (PropertyId::FontSize, "calc(1px + 5%)", true),
            (PropertyId::FontSize, "-1px", false),
            (PropertyId::ColorScheme, "only light", true),
            (PropertyId::ColorScheme, "only only", false),
            (PropertyId::FontFamily, "\"Foo\", serif", true),
            (PropertyId::FontFamily, "serif,", false),
        ];
        for _ in 0..=ACCEPT_SCRATCH_USES {
            for (prop, value, expected) in cases {
                assert_eq!(longhand_accepts(prop, value, &limits), expected, "{value}");
            }
        }
    }

    #[test]
    fn longhand_accepts_repeated_raw_calls_stay_isolated() {
        let limits = StyleLimits::default();
        let cases = [
            (PropertyId::Width, "calc(10px + 5%)", true),
            (PropertyId::Width, "10nope", false),
            (PropertyId::ColumnWidth, "min-content", false),
            (PropertyId::ColumnWidth, "12px", true),
        ];
        for _ in 0..3 {
            for (prop, value, expected) in cases {
                assert_eq!(longhand_accepts(prop, value, &limits), expected);
            }
        }
    }

    #[test]
    fn all_attr_shorthand_reads_the_attribute_once_per_element() {
        use std::cell::Cell;
        struct CountingAttrs(Cell<usize>);
        impl ElementAttrs for CountingAttrs {
            fn get(&self, name: &str) -> Option<&str> {
                if name != "data-x" {
                    return None;
                }
                self.0.set(self.0.get() + 1);
                Some("unset")
            }
        }
        let attrs = CountingAttrs(Cell::new(0));
        let sources = WinnerSources {
            eager: &[],
            lazy: &[],
            hints: &[],
            inline: &[],
            eager_arena: "",
            lazy_arena: "",
            inline_arena: "",
            attrs: &attrs,
            has_attr: true,
        };
        let limits = StyleLimits::default();
        let mut pool = StylePool::new();
        let mut cold = ColdApplyState::default();
        let state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
        let decl = WinnerDecl {
            key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
            property: PropertyId::Color,
            custom_id: 0,
            value: "attr(data-x type(*))",
            pending_shorthand: Some(ShorthandId::All),
            compiled: CompiledValue::Raw,
            has_substitution: true,
        };
        let mut scratch = ApplyScratch {
            cache: None,
            buf: String::new(),
        };
        for _ in 0..2 {
            let value =
                resolve_winner_value(&decl, &state, &limits, &mut pool, &mut scratch, &sources);
            assert_eq!(value.as_deref(), Some("unset"));
        }
        assert_eq!(attrs.0.get(), 1);
    }

    #[test]
    fn accept_scratch_is_dropped_after_a_long_value() {
        ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
        let list = vec!["a".repeat(40); 1_000].join(",");
        let limits = StyleLimits::default();
        assert!(longhand_accepts(PropertyId::FontFamily, &list, &limits));
        let kept = ACCEPT_SCRATCH.with(|cell| cell.borrow().is_some());
        assert!(!kept, "scratch retained after a long value");
    }

    #[test]
    fn sort_winners_is_stable_for_small_and_large_slices() {
        for len in [2usize, 24, 25, 40] {
            let mut winners: Vec<WinnerEntry> = (0..len as u32)
                .map(|i| WinnerEntry {
                    key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, i % 3),
                    compiled: CompiledValue::Raw,
                    src: i,
                    property: PropertyId::Color,
                    border_image_reset: false,
                })
                .collect();
            sort_winners(&mut winners);
            assert_eq!(winners.len(), len);
            for pair in winners.windows(2) {
                assert!(pair[0].key <= pair[1].key);
                if pair[0].key == pair[1].key {
                    assert!(pair[0].src < pair[1].src);
                }
            }
        }
    }

    fn resolve_chain(parts: &[&str]) -> (DocumentStyles, StyleId) {
        let mut dom = TestDom::new();
        let mut parent = dom.root();
        for css in parts {
            let node = dom.create_element("div");
            if !css.is_empty() {
                dom.set_attr(node, "style", css);
            }
            dom.append_child(parent, node);
            parent = node;
        }
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let id = styles.style_for(parent.as_usize());
        (styles, id)
    }

    fn serialized(styles: &DocumentStyles, id: StyleId, prop: &str) -> String {
        styles.pool.serialize_property(id, prop).unwrap_or_default()
    }

    #[test]
    fn zoom_scales_absolute_lengths() {
        let (styles, id) = resolve_chain(&[
            "zoom:2;width:100px;padding:10px 20px;border:2px solid;font-size:10px",
        ]);
        let b = *styles.pool.get(id);
        assert_eq!(styles.pool.effective_zoom(id), 2.0);
        assert_eq!(b.width, LengthPctAuto::Px(200.0));
        assert_eq!(
            b.padding,
            [
                LengthPct::Px(20.0),
                LengthPct::Px(40.0),
                LengthPct::Px(20.0),
                LengthPct::Px(40.0)
            ]
        );
        assert_eq!(b.border_width, [4.0; 4]);
        assert_eq!(b.font_size, 20.0);
        let cases = [
            ("width", "100px"),
            ("padding-top", "10px"),
            ("padding-left", "20px"),
            ("border-top-width", "2px"),
            ("font-size", "10px"),
            ("zoom", "2"),
        ];
        for (prop, expected) in cases {
            assert_eq!(serialized(&styles, id, prop), expected, "{prop}");
        }
    }

    #[test]
    fn nested_zoom_multiplies() {
        let (styles, id) =
            resolve_chain(&["zoom:2;width:10px", "zoom:1.5;width:10px;font-size:10px"]);
        let b = *styles.pool.get(id);
        assert_eq!(styles.pool.effective_zoom(id), 3.0);
        assert_eq!(b.width, LengthPctAuto::Px(30.0));
        assert_eq!(b.font_size, 30.0);
        assert_eq!(serialized(&styles, id, "width"), "10px");
        assert_eq!(serialized(&styles, id, "font-size"), "10px");
    }

    #[test]
    fn zoom_identity_values() {
        for css in ["zoom:0", "zoom:normal", "zoom:100%", "zoom:1"] {
            let (styles, id) = resolve_chain(&[&format!("{css};width:10px")]);
            let b = *styles.pool.get(id);
            assert_eq!(styles.pool.effective_zoom(id), 1.0, "{css}");
            assert_eq!(b.flags & FLAG_ZOOMED, 0, "{css}");
            assert_eq!(b.width, LengthPctAuto::Px(10.0), "{css}");
            assert_eq!(serialized(&styles, id, "width"), "10px", "{css}");
            assert_eq!(serialized(&styles, id, "zoom"), "1", "{css}");
        }
    }

    #[test]
    fn zoom_applies_to_length_units() {
        let cases: &[(&str, f32, &str)] = &[
            ("font-size:10px;width:1em", 20.0, "10px"),
            ("width:1rem", 32.0, "16px"),
            ("width:10vw", 256.0, "128px"),
            ("font-size:10px;width:calc(10px + 1em)", 40.0, "20px"),
        ];
        for &(css, expected, out) in cases {
            let (styles, id) = resolve_chain(&[&format!("zoom:2;{css}")]);
            let b = *styles.pool.get(id);
            assert_eq!(b.width, LengthPctAuto::Px(expected), "{css}");
            assert_eq!(serialized(&styles, id, "width"), out, "{css}");
        }
    }

    #[test]
    fn zoom_keeps_container_units_unscaled() {
        let mut dom = TestDom::new();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "style", "container-type: inline-size");
        dom.append_child(dom.root(), parent);
        dom.set_container_size(parent, (400.0, 0.0));
        let child = dom.create_element("div");
        dom.set_attr(child, "style", "zoom:2;width:10cqw");
        dom.append_child(parent, child);
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let id = styles.style_for(child.as_usize());
        assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(80.0));
        assert_eq!(serialized(&styles, id, "width"), "40px");
    }

    #[test]
    fn zoom_rescales_inherited_lengths() {
        let rows: &[(&str, &str, &str, &str, &str)] = &[
            (
                "font-size",
                "font-size:10px",
                "font-size:20px",
                "10px",
                "20px",
            ),
            (
                "line-height",
                "line-height:10px",
                "line-height:20px",
                "10px",
                "20px",
            ),
            (
                "letter-spacing",
                "letter-spacing:10px",
                "letter-spacing:20px",
                "10px",
                "20px",
            ),
            (
                "word-spacing",
                "word-spacing:10px",
                "word-spacing:20px",
                "10px",
                "20px",
            ),
            (
                "text-indent",
                "text-indent:10px",
                "text-indent:20px",
                "10px",
                "20px",
            ),
            ("tab-size", "tab-size:10px", "tab-size:20px", "10px", "20px"),
            (
                "border-spacing",
                "border-spacing:10px",
                "border-spacing:20px",
                "10px",
                "20px",
            ),
            (
                "text-shadow",
                "text-shadow:10px 0 0 red",
                "text-shadow:20px 0 0 red",
                "rgb(255, 0, 0) 10px 0px 0px",
                "rgb(255, 0, 0) 20px 0px 0px",
            ),
            (
                "stroke-width",
                "stroke-width:10px",
                "stroke-width:20px",
                "10px",
                "20px",
            ),
            (
                "stroke-dashoffset",
                "stroke-dashoffset:10px",
                "stroke-dashoffset:20px",
                "10px",
                "20px",
            ),
            (
                "stroke-dasharray",
                "stroke-dasharray:10px 20px",
                "stroke-dasharray:20px 40px",
                "10px, 20px",
                "20px, 40px",
            ),
            (
                "text-underline-offset",
                "text-underline-offset:10px",
                "text-underline-offset:20px",
                "10px",
                "20px",
            ),
        ];
        for &(prop, parent, declared, inherited_out, declared_out) in rows {
            let parent_css = format!("zoom:2;{parent}");
            let (styles, id) = resolve_chain(&[&parent_css, "zoom:1.5"]);
            assert_eq!(serialized(&styles, id, prop), inherited_out, "{prop}");
            let child_css = format!("zoom:1.5;{declared}");
            let (styles, id) = resolve_chain(&[&parent_css, &child_css]);
            assert_eq!(serialized(&styles, id, prop), declared_out, "{prop}");
        }
    }

    #[test]
    fn zoom_rescales_explicit_inherited_lengths() {
        let inherited = [
            ("font-size", "font-size:10px", "10px"),
            ("line-height", "line-height:10px", "10px"),
            ("letter-spacing", "letter-spacing:10px", "10px"),
            ("word-spacing", "word-spacing:10px", "10px"),
            ("text-indent", "text-indent:10px", "10px"),
            ("border-spacing", "border-spacing:10px", "10px"),
            ("tab-size", "tab-size:10px", "10px"),
            (
                "text-shadow",
                "text-shadow:10px 0 0 red",
                "rgb(255, 0, 0) 10px 0px 0px",
            ),
            ("stroke-width", "stroke-width:10px", "10px"),
            ("stroke-dashoffset", "stroke-dashoffset:10px", "10px"),
            (
                "stroke-dasharray",
                "stroke-dasharray:10px 20px",
                "10px, 20px",
            ),
            (
                "text-underline-offset",
                "text-underline-offset:10px",
                "10px",
            ),
        ];
        for (prop, decl, expected) in inherited {
            let parent = format!("zoom:2;{decl}");
            for keyword in ["inherit", "unset"] {
                let child = format!("zoom:1.5;{prop}:{keyword}");
                let (styles, id) = resolve_chain(&[&parent, &child]);
                assert_eq!(serialized(&styles, id, prop), expected, "{prop}: {keyword}");
            }
        }
        let reset = [
            ("width", "width:100px", "100px"),
            ("height", "height:100px", "100px"),
            ("margin-top", "margin-top:10px", "10px"),
            ("padding-left", "padding-left:10px", "10px"),
            (
                "border-top-left-radius",
                "border-top-left-radius:10px",
                "10px",
            ),
            ("left", "left:10px", "10px"),
            ("min-width", "min-width:10px", "10px"),
            ("max-width", "max-width:10px", "10px"),
            ("flex-basis", "flex-basis:10px", "10px"),
            ("row-gap", "row-gap:10px", "10px"),
            ("column-width", "column-width:10px", "10px"),
            ("transform", "transform:translate(10px)", "translate(10px)"),
            ("filter", "filter:blur(10px)", "blur(10px)"),
            (
                "grid-template-columns",
                "grid-template-columns:10px 1fr",
                "10px 1fr",
            ),
        ];
        for (prop, decl, expected) in reset {
            let parent = format!("zoom:2;{decl}");
            let child = format!("zoom:1.5;{prop}:inherit");
            let (styles, id) = resolve_chain(&[&parent, &child]);
            assert_eq!(serialized(&styles, id, prop), expected, "{prop}: inherit");
        }
        let (styles, id) = resolve_chain(&[
            "zoom:2;border-top:1px solid",
            "zoom:1.5;border-top-style:solid;border-top-width:inherit",
        ]);
        assert_eq!(serialized(&styles, id, "border-top-width"), "1px");
        let (styles, id) = resolve_chain(&["zoom:2;width:100px", "zoom:1.5;width:inherit"]);
        assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(300.0));
        let (styles, id) =
            resolve_chain(&["zoom:2;margin-top:10px", "zoom:1.5;margin-top:inherit"]);
        assert_eq!(styles.pool.get(id).margin[0], LengthPctAuto::Px(30.0));
    }

    #[test]
    fn zoom_rescales_inherited_ext_lengths_shapes_and_images() {
        let cases: &[(&str, &str, &str)] = &[
            ("column-rule-width", "column-rule-width:5px", "5px"),
            ("column-height", "column-height:150px", "150px"),
            ("border-image-outset", "border-image-outset:5px", "5px"),
            (
                "shape-outside",
                "shape-outside:circle(10px at 20px 30px)",
                "circle(10px at 20px 30px)",
            ),
            (
                "offset-path",
                "offset-path:circle(10px at 20px 30px)",
                "circle(10px at 20px 30px)",
            ),
            (
                "mask-image",
                "mask-image:linear-gradient(black 10px, white 20px)",
                "linear-gradient(rgb(0, 0, 0) 10px, rgb(255, 255, 255) 20px)",
            ),
        ];
        for &(prop, decl, expected) in cases {
            let parent = format!("zoom:2;{decl}");
            let child = format!("zoom:1.5;{prop}:inherit");
            let (styles, id) = resolve_chain(&[&parent, &child]);
            assert_eq!(serialized(&styles, id, prop), expected, "{prop}: inherit");
        }
        let (styles, id) = resolve_chain(&[
            "zoom:2;column-rule-width:5px",
            "zoom:1.5;column-rule-width:inherit",
        ]);
        let b = *styles.pool.get(id);
        assert_eq!(
            styles.pool.ext_value(b.ext, PropertyId::ColumnRuleWidth),
            Some(&ext::ExtValue::Px(15.0))
        );
        let (styles, id) = resolve_chain(&["zoom:2;border-top-width:thin;border-top-style:solid"]);
        assert_eq!(styles.pool.get(id).border_width[0], 2.0);
        assert_eq!(serialized(&styles, id, "border-top-width"), "1px");
        let (styles, id) = resolve_chain(&["flex-basis:50px", "zoom:2;flex-basis:inherit"]);
        let b = *styles.pool.get(id);
        assert_eq!(
            styles.pool.rare_layout(b.rare_layout).flex_basis,
            LengthPctAuto::Px(100.0)
        );
        assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
        let (styles, id) = resolve_chain(&["flex-basis:50px", "flex-basis:inherit"]);
        assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
    }

    #[test]
    fn zoomed_siblings_do_not_share_cached_styles() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parents = [("zoom:2", 20.0), ("zoom:3", 30.0)];
        let mut children = Vec::new();
        for (css, _) in parents {
            let parent = dom.create_element("div");
            dom.set_attr(parent, "style", css);
            dom.append_child(root, parent);
            let child = dom.create_element("div");
            dom.set_attr(child, "class", "c");
            dom.append_child(parent, child);
            children.push(child);
        }
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let sheet = ".c { width: 10px; font-size: 10px; }";
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[sheet]);
        let ids: Vec<StyleId> = children
            .iter()
            .map(|child| styles.style_for(child.as_usize()))
            .collect();
        assert_ne!(ids[0], ids[1]);
        for (index, &(_, expected)) in parents.iter().enumerate() {
            let id = ids[index];
            let b = *styles.pool.get(id);
            assert_eq!(b.width, LengthPctAuto::Px(expected));
            assert_eq!(b.font_size, expected);
            assert_eq!(serialized(&styles, id, "width"), "10px");
        }
    }

    #[test]
    fn zoom_scales_keyword_font_size_and_floor() {
        let (styles, id) = resolve_chain(&["zoom:2;font-size:medium"]);
        let b = *styles.pool.get(id);
        assert_eq!(b.font_size, 32.0);
        assert_eq!(b.used_font_size(2.0), 32.0);
        assert_eq!(serialized(&styles, id, "font-size"), "16px");
        let (styles, id) = resolve_chain(&["font-size:x-small", "zoom:2;font-size:10%"]);
        let b = *styles.pool.get(id);
        assert!((b.font_size - 2.0).abs() < 1e-4, "{}", b.font_size);
        assert_eq!(b.used_font_size(2.0), 18.0);
        assert_eq!(serialized(&styles, id, "font-size"), "9px");
    }

    #[test]
    fn zoom_keeps_initial_lengths_unscaled() {
        let cases: &[(&[&str], &str, &str)] = &[
            (&["zoom:2"], "stroke-width", "1px"),
            (&["zoom:2;stroke-width:initial"], "stroke-width", "1px"),
            (&["stroke-width:5px", "zoom:2"], "stroke-width", "5px"),
            (&["zoom:2;stroke-width:5px"], "stroke-width", "5px"),
            (&["zoom:2;border-style:solid"], "border-top-width", "3px"),
            (&["zoom:2;border:medium solid"], "border-top-width", "3px"),
            (&["zoom:2;outline-style:solid"], "outline-width", "3px"),
            (&["zoom:2", "zoom:2"], "stroke-width", "1px"),
            (&["stroke-width:5px"], "stroke-width", "5px"),
            (&["border-style:solid"], "border-top-width", "3px"),
            (&["outline-style:solid"], "outline-width", "3px"),
        ];
        for &(chain, prop, expected) in cases {
            let (styles, id) = resolve_chain(chain);
            assert_eq!(serialized(&styles, id, prop), expected, "{chain:?} {prop}");
        }
    }

    #[test]
    fn zoom_scales_used_keyword_widths_and_inherited_gaps() {
        for (value, computed, used) in [
            ("initial", "3px", 6.0),
            ("thin", "1px", 2.0),
            ("medium", "3px", 6.0),
            ("thick", "5px", 10.0),
        ] {
            let css = format!(
                "zoom:2;border-style:solid;border-top-width:{value};\
                 outline-style:solid;outline-width:{value}"
            );
            let (styles, id) = resolve_chain(&[&css]);
            assert_eq!(serialized(&styles, id, "border-top-width"), computed);
            assert_eq!(serialized(&styles, id, "outline-width"), computed);
            let style = styles.pool.get(id);
            assert_eq!(style.border_width[0], used, "border {value}");
            let paint = styles.pool.paint(style.paint);
            assert_eq!(paint.outline_width, used, "outline {value}");
        }
        let (styles, id) = resolve_chain(&[
            "flex-basis:50px;column-gap:10px",
            "zoom:2;flex-basis:inherit;column-gap:inherit",
        ]);
        assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
        assert_eq!(serialized(&styles, id, "column-gap"), "10px");
        let rare = styles.pool.rare_layout(styles.pool.get(id).rare_layout);
        assert_eq!(rare.flex_basis, LengthPctAuto::Px(100.0));
        let used_gap = crate::computed::GapValue::Length(crate::computed::LengthPct::Px(20.0));
        assert_eq!(rare.column_gap, used_gap);
    }

    #[test]
    fn unzoomed_page_sets_no_zoom_flag() {
        let (styles, id) = resolve_chain(&["width:10px"]);
        let b = *styles.pool.get(id);
        assert_eq!(b.flags & FLAG_ZOOMED, 0);
        assert_eq!(styles.pool.effective_zoom(id), 1.0);
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
    }

    #[test]
    fn zoomed_serialization_unzooms_effects_and_tracks() {
        let (styles, id) =
            resolve_chain(&["zoom:2;box-shadow:10px 0 0 red;text-shadow:10px 0 0 red;\
             transform:translate(10px);filter:blur(10px);\
             grid-template-columns:10px 1fr;\
             background-image:-webkit-gradient(radial,10 20,5,30 40,50,from(red),to(blue))"]);
        let cases = [
            ("box-shadow", "rgb(255, 0, 0) 10px 0px 0px 0px"),
            ("text-shadow", "rgb(255, 0, 0) 10px 0px 0px"),
            ("transform", "translate(10px)"),
            ("filter", "blur(10px)"),
            ("grid-template-columns", "10px 1fr"),
            (
                "background-image",
                "-webkit-gradient(radial, 10 20, 5, 30 40, 50, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
        ];
        for (prop, expected) in cases {
            assert_eq!(serialized(&styles, id, prop), expected, "{prop}");
        }
    }
    #[test]
    fn border_shorthand_resets_border_image() {
        let image = |css: &str| {
            let (styles, id, _) = style(css);
            styles
                .pool
                .serialize_property(id, "border-image-source")
                .unwrap_or_default()
        };
        let x = "url(\"x.png\")";
        let cases: &[(&str, &str)] = &[
            (
                "div { border-image-source: url(\"x.png\"); border: 1px solid red }",
                "none",
            ),
            (
                "div { border: 1px solid red; border-image-source: url(\"x.png\") }",
                x,
            ),
            (
                "div { border-image-source: url(\"x.png\") !important; border: 1px solid red }",
                x,
            ),
            (
                "@layer a { div { border: 1px solid red } } @layer b { div { border-image-source: url(\"x.png\") } }",
                x,
            ),
            (
                "div { border: 1px solid red } div { border-top-width: 2px }",
                "none",
            ),
            ("div { --b: 1px solid red; border: var(--b) }", "none"),
            (
                "@layer a { div { border-image-source: url(\"x.png\"); border: 1px solid red } } @layer b { div { border: revert-layer } }",
                "none",
            ),
        ];
        for &(css, expected) in cases {
            assert_eq!(image(css), expected, "{css}");
        }
        let over = |decl: &str| {
            image(&format!(
                "div {{ border-image-source: url(\"x.png\"); {decl} }}"
            ))
        };
        for (decl, expected) in [
            ("--b: 1px solid red; border: var(--b)", "none"),
            ("--b: 1px bogus; border: var(--b)", "none"),
            ("border: var(--b)", "none"),
            ("--b: var(--missing, initial); border: var(--b)", "none"),
        ] {
            assert_eq!(over(decl), expected, "{decl}");
        }
        assert_eq!(
            over("--b:1px solid;border:var(--b);border-image-source:url(\"x.png\")"),
            x
        );
        assert_eq!(
            image(
                "@layer a { div { border-image-source: url(\"x.png\") } } \
                 @layer b { div { --b: var(--missing, revert-layer); border: var(--b) } }"
            ),
            "none"
        );
        assert_eq!(
            image("div { border-image-source: url(\"x.png\"); border-top: 1px solid red }"),
            x
        );
        let inline_image = |style: &str| {
            let mut dom = TestDom::new();
            let root = dom.root();
            let node = dom.create_element("div");
            dom.set_attr(node, "style", style);
            dom.append_child(root, node);
            let config = crate::limits::SandConfig::default();
            let styles = resolve_document(
                &dom,
                &DefaultMediaEnv::default(),
                &DefaultFontMetrics,
                &config,
                &["div { border-image-source: url(\"x.png\") }"],
            );
            let id = styles.style_for(node.as_usize());
            styles
                .pool
                .serialize_property(id, "border-image-source")
                .unwrap_or_default()
        };
        for (style, expected) in [
            ("--b: 1px solid red; border: var(--b)", "none"),
            ("--b: 1px bogus; border: var(--b)", "none"),
            ("border: var(--b)", "none"),
            ("--b: var(--missing, initial); border: var(--b)", "none"),
            ("border:var(--b);border-image-source:url(\"x.png\")", x),
        ] {
            assert_eq!(inline_image(style), expected, "{style}");
        }
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        let css_child = dom.create_element("div");
        let inline_child = dom.create_element("div");
        dom.set_attr(parent, "style", "border-image-source: url(\"x.png\")");
        dom.set_attr(css_child, "class", "c");
        dom.set_attr(
            inline_child,
            "style",
            "--b: var(--missing, inherit); border: var(--b)",
        );
        dom.append_child(parent, css_child);
        dom.append_child(parent, inline_child);
        dom.append_child(root, parent);
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[".c { --b: var(--missing, inherit); border: var(--b) }"],
        );
        for node in [css_child, inline_child] {
            let id = styles.style_for(node.as_usize());
            let got = styles.pool.serialize_property(id, "border-image-source");
            assert_eq!(got.as_deref(), Some("none"));
        }
    }

    #[test]
    fn substituted_css_wide_keyword_applies_to_custom_property() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "p");
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "c");
        dom.append_child(parent, child);
        dom.append_child(root, parent);
        let css = ".p { --bg: rgb(0, 128, 0); color: rgb(255, 0, 0) } \
                   .c { --a: var(--missing, initial); --bg: var(--missing, inherit); \
                        background-color: var(--a, rgb(0, 0, 255)); color: var(--bg) }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[css],
        );
        let id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, id, "--a"), None);
        let boxed = *styles.pool.get(id);
        let paint = styles.pool.paint(boxed.paint);
        assert_eq!(
            styles.pool.color_rgba8(paint.background_color),
            Rgba8::rgba(0, 0, 255, 255)
        );
        assert_eq!(
            styles.pool.color_rgba8(paint.color),
            Rgba8::rgba(0, 128, 0, 255)
        );
    }

    #[test]
    fn border_wide_substitution_skipped_by_seen_keeps_border_image() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        let inherit_child = dom.create_element("div");
        let revert_child = dom.create_element("div");
        let allowed_child = dom.create_element("div");
        dom.set_attr(parent, "style", "border-image-source: url(\"x.png\")");
        dom.set_attr(inherit_child, "class", "inherit");
        dom.set_attr(revert_child, "class", "revert");
        dom.set_attr(allowed_child, "class", "allowed");
        dom.append_child(parent, inherit_child);
        dom.append_child(parent, revert_child);
        dom.append_child(parent, allowed_child);
        dom.append_child(root, parent);
        let css = ".inherit { --b: var(--missing, inherit); border: var(--b); border-top-width: 1px } \
                   @layer a { .revert { border-image-source: url(\"x.png\") } } \
                   @layer b { .revert { --b: var(--missing, revert-layer); border: var(--b); border-top-width: 1px } } \
                   @layer b { .allowed { --b: var(--missing, inherit); border: var(--b); border-top-width: revert-layer } }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[css],
        );
        for node in [inherit_child, revert_child, allowed_child] {
            let id = styles.style_for(node.as_usize());
            let got = styles.pool.serialize_property(id, "border-image-source");
            assert_eq!(got.as_deref(), Some("none"));
        }
    }

    #[test]
    fn page_break_shorthands_map_legacy_values() {
        let css = "div { --pb: always; page-break-before: var(--pb); \
                   page-break-after: right; page-break-inside: avoid }";
        let (styles, id, _) = style(css);
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "break-before")
                .as_deref(),
            Some("page")
        );
        assert_eq!(
            styles.pool.serialize_property(id, "break-after").as_deref(),
            Some("right")
        );
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "break-inside")
                .as_deref(),
            Some("avoid")
        );
        let (styles, id, _) = style("div { page-break-before: column }");
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "break-before")
                .as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn revert_and_revert_layer_use_lazy_ceilings() {
        let (styles, _, b) = style("div { color: red; color: revert }");
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::BLACK
        );
        let red = Rgba8::rgba(255, 0, 0, 255);
        let css = "@layer a { div { color: red; width: 10px } } \
                   @layer b { div { color: revert-layer; width: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            red
        );
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
        for (css, expected) in [
            ("@layer a { div { width: 10px } } div { width: 5px } div { width: revert-layer !important }", 10.0),
            ("@layer a { div { width: 10px } } @layer b { div { width: 7px; height: 1px; width: revert-layer !important } }", 10.0),
        ] {
            assert_eq!(style(css).2.width, LengthPctAuto::Px(expected), "{css}");
        }
        // Rolling back layer `a` never reaches the unlayered rule above it.
        let css = "@layer a { div { width: revert-layer !important } } div { width: 5px }";
        assert_eq!(style(css).2.width, LengthPctAuto::Auto);
        let (styles, _, b) = style("div { color: blue; color: revert }");
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            Rgba8::BLACK
        );
    }

    #[test]
    fn site_vars_inside_functions_resolve() {
        let cases: [(&str, &str, &str, bool); 8] = [
            (
                "div { --fs: 1rem; background-size: calc(var(--fs, 1rem) + 4px) }",
                "background-size",
                "20px auto",
                true,
            ),
            (
                "div { --fs: 1rem; background-size: var(--fs, 1rem) }",
                "background-size",
                "16px auto",
                true,
            ),
            (
                "@property --a { syntax: \"<length>\"; inherits: false; initial-value: 0 } \
                 @property --b { syntax: \"<length>\"; inherits: false; initial-value: 0 } \
                 div { mask-image: linear-gradient(to right, transparent, #000 var(--a), #000 calc(100% - var(--b)), transparent) }",
                "mask-image",
                "linear-gradient(",
                false,
            ),
            (
                "div { --a: 0px; mask-image: linear-gradient(to right, red, blue) }",
                "mask-image",
                "linear-gradient(",
                false,
            ),
            (
                "@property --s { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                 div { scale: min(var(--s), 1) }",
                "scale",
                "1",
                true,
            ),
            (
                "div { --s: 1.5; scale: min(var(--s), 1) }",
                "scale",
                "1",
                true,
            ),
            (
                "div { --t: 100%; translate: 0% var(--t) }",
                "translate",
                "0% 100%",
                true,
            ),
            (
                "@property --o { syntax: \"<number>\"; inherits: false; initial-value: 0 } \
                 div { opacity: var(--o) }",
                "opacity",
                "0",
                true,
            ),
        ];
        for (css, property, expected, exact) in cases {
            let (styles, _, b) = style(css);
            let text = match property {
                "opacity" => styles.pool.paint(b.paint).opacity.to_string(),
                name => {
                    let id = crate::properties::lookup_property(name).expect("property");
                    let value = styles
                        .pool
                        .ext_value(b.ext, id)
                        .unwrap_or_else(|| panic!("{css}: ext value"));
                    let mut out = String::new();
                    value.write(&styles.pool, &mut out);
                    out
                }
            };
            if exact {
                assert_eq!(text, expected, "{css}");
            } else {
                assert!(text.starts_with(expected), "{css}: {text}");
            }
        }
    }

    #[test]
    fn registered_length_zero_spellings_work_in_calc() {
        let spellings = ["0", "0.0", "-0", "+0", "0e3", " 0 "];
        for zero in spellings {
            let css = format!(
                "@property --init {{ syntax: \"<length>\"; inherits: false; initial-value: {zero} }} \
                 @property --initp {{ syntax: \"<length-percentage>\"; inherits: false; initial-value: {zero} }} \
                 @property --lit {{ syntax: \"<length>\"; inherits: false; initial-value: 4px }} \
                 @property --litp {{ syntax: \"<length-percentage>\"; inherits: false; initial-value: 4px }} \
                 @property --sub {{ syntax: \"<length>\"; inherits: false; initial-value: 4px }} \
                 div {{ --raw: {zero}; --lit: {zero}; --litp: {zero}; --sub: var(--raw); \
                        mask-image: linear-gradient(to right, transparent, #000 calc(100% - var(--init)), #000 calc(100% - var(--initp)), #000 calc(100% - var(--lit)), #000 calc(100% - var(--litp)), #000 calc(100% - var(--sub)), transparent) }}"
            );
            let (styles, id, b) = style(&css);
            for name in ["--init", "--initp", "--lit", "--litp", "--sub"] {
                assert_eq!(custom_prop(&styles, id, name), Some("0px"), "{css} {name}");
            }
            let mask = crate::properties::lookup_property("mask-image").expect("property");
            assert!(
                styles.pool.ext_value(b.ext, mask).is_some(),
                "{css}: mask-image"
            );
        }
        let limits = StyleLimits::default();
        let length = PropertySyntax::Simple(SyntaxType::Length);
        let length_pct = PropertySyntax::Simple(SyntaxType::LengthPercentage);
        assert_eq!(
            registered_value(&length, " 0 ", &limits, None).as_str(),
            "0px"
        );
        assert_eq!(
            registered_value(&length_pct, " 0 ", &limits, None).as_str(),
            "0px"
        );
    }

    #[test]
    fn registered_syntax_lists_choices_and_serialization() {
        let cases: [(&str, &str, &str, &str); 11] = [
            ("<length>+", "0", "4em 9px", "64px 9px"),
            ("<length>#", "0", "4em ,9px", "64px, 9px"),
            ("<length>#", "0", "0, 2px", "0px, 2px"),
            ("<length> | auto", "0", "0", "0px"),
            ("<length> | auto", "0", "auto", "auto"),
            ("auto | <length>", "auto", "0", "0px"),
            ("<length>+ | <percentage>", "0", "2px 8px", "2px 8px"),
            ("<percentage> | <length>+", "0", "10%", "10%"),
            ("small | medium", "small", "medium", "medium"),
            ("<length>+", "0", "auto", "0px"),
            ("*", "0", "0 2em", "0 2em"),
        ];
        for (syntax, initial, value, expected) in cases {
            let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }} div {{ --x: {value} }}"
            );
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
        }
    }

    #[test]
    fn registered_syntax_works_in_shorthand_and_calc() {
        let css = "@property --pad { syntax: \"<length>+\"; inherits: false; initial-value: 0 } \
                   div { --pad: 0 8px; padding: var(--pad); }";
        let (_, _, b) = style(css);
        assert_eq!(
            b.padding,
            [
                LengthPct::Px(0.0),
                LengthPct::Px(8.0),
                LengthPct::Px(0.0),
                LengthPct::Px(8.0),
            ]
        );
        let css = "@property --len { syntax: \"<length> | auto\"; inherits: false; initial-value: 0 } \
                   div { --len: 0; mask-image: linear-gradient(to right, transparent, #000 calc(100% - var(--len)), transparent) }";
        let (styles, _, b) = style(css);
        let mask = crate::properties::lookup_property("mask-image").expect("property");
        assert!(styles.pool.ext_value(b.ext, mask).is_some(), "{css}");
    }

    #[test]
    fn invalid_registered_custom_property_uses_unset_value() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "parent");
        dom.append_child(root, parent);
        let cycle = dom.create_element("div");
        dom.set_attr(cycle, "class", "cycle");
        dom.append_child(parent, cycle);
        let bad = dom.create_element("div");
        dom.set_attr(bad, "class", "bad");
        dom.append_child(parent, bad);
        let css = "@property --c { syntax: \"<color>\"; inherits: true; initial-value: rgb(0, 0, 255) } \
                   @property --d { syntax: \"<color>\"; inherits: false; initial-value: rgb(0, 255, 0) } \
                   .parent { --c: rgb(255, 0, 0); --d: rgb(255, 0, 0) } \
                   .cycle { --c: var(--c); --d: var(--d); color: var(--c); background-color: var(--d) } \
                   .bad { --c: 123px; --d: 123px; color: var(--c); background-color: var(--d) }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &crate::limits::SandConfig::default(),
            &[css],
        );
        for node in [cycle, bad] {
            let boxed = *styles.pool.get(styles.style_for(node.as_usize()));
            let paint = styles.pool.paint(boxed.paint);
            assert_eq!(
                styles.pool.color_rgba8(paint.color),
                Rgba8::rgba(255, 0, 0, 255)
            );
            assert_eq!(
                styles.pool.color_rgba8(paint.background_color),
                Rgba8::rgba(0, 255, 0, 255)
            );
        }
    }

    #[test]
    fn registered_syntax_inheritance_and_unregistered_control() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "parent");
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "child");
        dom.append_child(parent, child);
        let css = "@property --inh { syntax: \"<length>+\"; inherits: true; initial-value: 4px } \
                   @property --noinh { syntax: \"<length>+\"; inherits: false; initial-value: 4px } \
                   .parent { --inh: 1em 2em; --noinh: 1em 2em } \
                   .child { --noinh: auto }";
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let parent_id = styles.style_for(parent.as_usize());
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, parent_id, "--inh"), Some("16px 32px"));
        assert_eq!(
            custom_prop(&styles, parent_id, "--noinh"),
            Some("16px 32px")
        );
        assert_eq!(custom_prop(&styles, child_id, "--inh"), Some("16px 32px"));
        assert_eq!(custom_prop(&styles, child_id, "--noinh"), Some("4px"));
        let (styles, id, _) = style("div { --raw: 0 2em; --plain: 0 }");
        assert_eq!(custom_prop(&styles, id, "--raw"), Some("0 2em"));
        assert_eq!(custom_prop(&styles, id, "--plain"), Some("0"));
    }

    #[test]
    fn registered_length_uses_element_font_metrics() {
        let cases: [(&str, &str, &str); 3] = [
            (
                "@property --w { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                 div { font-size: 10px; --w: 2em }",
                "--w",
                "20px",
            ),
            (
                "@property --w { syntax: \"<length>+\"; inherits: false; initial-value: 0 } \
                 div { font-size: 10px; --w: 1em 0 }",
                "--w",
                "10px 0px",
            ),
            ("div { font-size: 10px; --raw: 2em }", "--raw", "2em"),
        ];
        for (css, name, expected) in cases {
            let (styles, id, _) = style(css);
            assert_eq!(custom_prop(&styles, id, name), Some(expected), "{css}");
        }
        let css = "@property --any { syntax: \"*\"; inherits: false } \
                   div { font-size: 10px; --any: 2em }";
        let (styles, id, _) = style(css);
        assert_eq!(custom_prop(&styles, id, "--any"), Some("2em"));
    }

    #[test]
    fn registered_length_context_follows_root_and_inherits_computed_text() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = dom.create_element("html");
        dom.append_child(root, html);
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "parent");
        dom.append_child(html, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "child");
        dom.append_child(parent, child);
        let css = "@property --em { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                   @property --rem { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                   html { font-size: 20px } \
                   .parent { font-size: 10px; --em: 2em; --rem: 2rem } \
                   .child { font-size: 30px }";
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let parent_id = styles.style_for(parent.as_usize());
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, parent_id, "--em"), Some("20px"));
        assert_eq!(custom_prop(&styles, parent_id, "--rem"), Some("40px"));
        assert_eq!(custom_prop(&styles, child_id, "--em"), Some("20px"));
        assert_eq!(custom_prop(&styles, child_id, "--rem"), Some("40px"));
    }

    #[test]
    fn zero_text_is_preserved_outside_registered_lengths() {
        let unregistered = ["0", "0.0", "-0", "+0", "0e3"];
        for value in unregistered {
            let css = format!("div {{ --x: {value} }}");
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), Some(value), "{css}");
        }
        let number_values = ["0", "0.0", "-0", "+0", "0e3"];
        let integer_values = ["0", "-0", "+0"];
        let percentage_values = ["0%", "0.0%", "-0%", "+0%", "0e3%"];
        let registered: [(&str, &[&str]); 4] = [
            ("*", &number_values),
            ("<number>", &number_values),
            ("<integer>", &integer_values),
            ("<percentage>", &percentage_values),
        ];
        for (syntax, values) in registered {
            for value in values {
                let css = format!(
                    "@property --x {{ syntax: \"{syntax}\"; inherits: false }} div {{ --x: {value} }}"
                );
                let (styles, id, _) = style(&css);
                assert_eq!(custom_prop(&styles, id, "--x"), Some(*value), "{css}");
            }
        }
        let initials = [
            ("*", "0", "0"),
            ("<number>", "0.0", "0.0"),
            ("<integer>", "-0", "-0"),
            ("<percentage>", "0.0%", "0.0%"),
        ];
        for (syntax, init, expected) in initials {
            let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {init} }} div {{ color: red }}"
            );
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
        }
        let css = "div { --y: 0e3; --x: var(--y) }";
        let (styles, id, _) = style(css);
        assert_eq!(custom_prop(&styles, id, "--x"), Some("0e3"));
    }

    #[test]
    fn wpt_registered_property_computation_cases() {
        let cases: [(&str, &str, &str, &str); 10] = [
            ("<length>#", "0px", "10px, 3em", "10px, 30px"),
            ("<length>+", "0px", "10px 3em", "10px 30px"),
            ("<length>#", "0px", "8em", "80px"),
            ("tomato | plum | <color>", "plum", "plum", "plum"),
            ("<length>", "0px", "12px", "12px"),
            ("<length-percentage>", "0px", "18%", "18%"),
            ("*", "0", "-50grad", "-50grad"),
            ("<angle>", "0deg", "180deg", "180deg"),
            ("<time>", "1s", "1s", "1s"),
            ("<resolution>", "1dppx", "1dppx", "1dppx"),
        ];
        for (syntax, initial, value, expected) in cases {
            let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }} \
                 div {{ font-size: 10px; --x: {value} }}"
            );
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
        }
    }

    #[test]
    fn registered_resolution_computed_values() {
        let cases = [
            ("1e2dppx", Some("100dppx")),
            ("calc(200dppx / 2)", Some("100dppx")),
            ("min(1dppx, 2dppx)", Some("1dppx")),
            ("100dpi", Some("1.04167dppx")),
            ("1dpcm", Some("0.0264583dppx")),
            ("1x", Some("1dppx")),
            ("calc(-1dppx)", Some("0dppx")),
            ("calc(1dppx + 1)", None),
            ("calc(1dppx * 1dppx)", None),
            ("-1dppx", None),
        ];
        for (initial, expected) in cases {
            let css = format!(
                "@property --x {{ syntax: \"<resolution>\"; inherits: false; initial-value: {initial} }} \
                 div {{ color: red }}"
            );
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), expected, "{initial}");
        }
    }

    #[test]
    fn wpt_universal_without_initial_and_inherited_computed_value() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = dom.create_element("div");
        dom.set_attr(outer, "class", "outer");
        dom.append_child(root, outer);
        let inner = dom.create_element("div");
        dom.set_attr(inner, "class", "inner");
        dom.append_child(outer, inner);
        let css = "@property --u { syntax: \"*\"; inherits: true } \
                   @property --noinh { syntax: \"*\"; inherits: false } \
                   @property --len { syntax: \"<length>\"; inherits: true; initial-value: 0px } \
                   .outer { font-size: 10px; --u: foo; --noinh: foo; --len: 14em } \
                   .inner { font-size: 30px }";
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let outer_id = styles.style_for(outer.as_usize());
        let inner_id = styles.style_for(inner.as_usize());
        assert_eq!(custom_prop(&styles, outer_id, "--u"), Some("foo"));
        assert_eq!(custom_prop(&styles, inner_id, "--u"), Some("foo"));
        assert_eq!(custom_prop(&styles, inner_id, "--noinh"), None);
        assert_eq!(custom_prop(&styles, outer_id, "--len"), Some("140px"));
        assert_eq!(custom_prop(&styles, inner_id, "--len"), Some("140px"));
    }

    #[test]
    fn early_pass_order_without_registered_properties() {
        let cases = [
            "div { --w: 10px; font-size: var(--w); --x: 2em }",
            "div { font-size: 10px; --x: 2em; writing-mode: vertical-rl }",
        ];
        for css in cases {
            let (styles, id, boxed) = style(css);
            assert_eq!(boxed.font_size, 10.0, "{css}");
            assert_eq!(custom_prop(&styles, id, "--x"), Some("2em"), "{css}");
        }
    }

    #[test]
    fn nested_zoom_product_stays_finite() {
        let parts = ["zoom:1000000;width:1px"; 8];
        let (styles, id) = resolve_chain(&parts);
        let zoom = styles.pool.effective_zoom(id);
        let b = *styles.pool.get(id);
        assert!(zoom.is_finite() && zoom <= 1e6, "zoom={zoom}");
        assert!(b.font_size.is_finite(), "font_size={}", b.font_size);
        assert!(
            matches!(b.width, LengthPctAuto::Px(v) if v.is_finite()),
            "width={:?}",
            b.width
        );
        assert_ne!(serialized(&styles, id, "font-size"), "infinitypx");
    }

    #[test]
    fn substituted_custom_value_must_be_one_declaration_value() {
        let limits = StyleLimits::default();
        let sources = Sources {
            custom: &|_| None,
            attr: &|_| None,
            custom_tainted: &|_| false,
        };
        let run = |raw: &str| {
            let (outcome, _) = resolve_custom_value(raw, None, &sources, &limits, None, true);
            matches!(outcome, ResolvedCustom::Value(_))
        };
        for raw in [
            "var(--m, a})",
            "var(--m, a; b)",
            "var(--m, a !important)",
            "var(--m, a))",
        ] {
            assert!(!run(raw), "{raw}");
        }
        for raw in ["var(--m, a {b} c)", "var(--m, \"a{b}\")", "var(--m,)"] {
            assert!(run(raw), "{raw}");
        }
    }

    #[test]
    fn deferred_currentcolor_does_not_reapply_without_settled_color() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(
            node,
            "style",
            "--c: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); background-color: var(--c)",
        );
        dom.append_child(dom.root(), node);
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let index = crate::cascade::build_rule_index("", &[], &media, &config.limits);
        let mut styles = crate::cascade::resolve_document_with_index(
            &dom,
            &index,
            &media,
            &DefaultFontMetrics,
            &config,
        );
        let fonts = DefaultFontMetrics;
        let env = crate::cascade::resolve_env(&media, &fonts);
        styles.restyle_for_attr_change(&dom, &index, node, "style", env, &config.limits);
        let id = styles.style_for(node.as_usize());
        assert_eq!(
            styles
                .pool
                .serialize_property(id, "background-color")
                .as_deref(),
            Some("color(srgb 0.5 0 0)")
        );
    }

    #[test]
    fn larger_font_size_chain_stays_finite() {
        let mut parts = vec!["font-size:larger"; 7];
        parts.insert(0, "font-size:1e38px");
        let (styles, id) = resolve_chain(&parts);
        let b = *styles.pool.get(id);
        assert!(b.font_size.is_finite(), "font_size={}", b.font_size);
        assert_ne!(serialized(&styles, id, "font-size"), "infinitypx");
    }

    #[test]
    fn inherited_lengths_stay_finite_under_zoom() {
        let (styles, id) = resolve_chain(&["letter-spacing:1e38px", "zoom:1000000"]);
        let b = *styles.pool.get(id);
        let rare = styles.pool.rare_layout(b.rare_layout);
        match rare.letter_spacing {
            LengthPct::Px(px) => assert!(px.is_finite(), "letter-spacing={px}"),
            other => panic!("expected Px, got {other:?}"),
        }
        let (styles, id) = resolve_chain(&["letter-spacing:10px", "zoom:2"]);
        let b = *styles.pool.get(id);
        let rare = styles.pool.rare_layout(b.rare_layout);
        assert_eq!(rare.letter_spacing, LengthPct::Px(20.0));
    }

    #[test]
    fn registered_property_resets_stay_linear_across_elements() {
        use crate::cascade::resolve_document_with_index;
        use crate::cascade::rule_index::build_rule_index;
        fn run(n: usize) -> (usize, usize, usize) {
            let mut css = String::new();
            for k in 0..n {
                css.push_str(&format!(
                    "@property --p{k}{{syntax:\"*\";inherits:false;initial-value:0}}\n"
                ));
            }
            css.push_str(".p{");
            for k in 0..n {
                css.push_str(&format!("--p{k}:1;"));
            }
            css.push('}');
            let mut dom = TestDom::new();
            let root = dom.root();
            let body = dom.create_element("body");
            dom.append_child(root, body);
            let mut input = css.len();
            for i in 0..n {
                let style = format!("--x:{i}");
                let parent = dom.create_element("div");
                dom.set_attr(parent, "class", "p");
                dom.set_attr(parent, "style", style.as_str());
                dom.append_child(body, parent);
                let child = dom.create_element("i");
                dom.append_child(parent, child);
                input += style.len() + 39;
            }
            let media = DefaultMediaEnv::default();
            let config = crate::limits::SandConfig::default();
            let index = build_rule_index(
                &config.ua_stylesheet,
                &[css.as_str()],
                &media,
                &config.limits,
            );
            reset_registry_walk_steps();
            let styles =
                resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
            (input, styles.pool.retained_bytes(), registry_walk_steps())
        }
        let (in1, bytes1, walks1) = run(128);
        let (_, bytes2, walks2) = run(256);
        assert!(bytes1 <= 8 * in1, "retained {bytes1} B from {in1} B");
        assert!(bytes2 <= 3 * bytes1, "retained grew {bytes1} -> {bytes2}");
        assert!(walks2 * 2 <= walks1 * 5, "walk grew {walks1} -> {walks2}");
        let css = "@property --q { syntax: \"*\"; inherits: false; initial-value: blue } \
                   @property --r { syntax: \"*\"; inherits: true; initial-value: red } \
                   .p { --q: green; --r: green }";
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "p");
        dom.append_child(root, parent);
        let child = dom.create_element("span");
        dom.append_child(parent, child);
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, child_id, "--q"), Some("blue"));
        assert_eq!(custom_prop(&styles, child_id, "--r"), Some("green"));
    }

    #[test]
    fn inherited_custom_cache_is_dropped_when_the_registry_changes() {
        use crate::cascade::restyle_subtree;
        use crate::cascade::rule_index::build_rule_index;
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = dom.create_element("html");
        dom.append_child(root, html);
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "p");
        dom.append_child(html, parent);
        let child = dom.create_element("span");
        dom.append_child(parent, child);
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let sheets_a = [
            "@property --y { syntax: \"*\"; inherits: false; initial-value: blue; } \
                         .p { --y: green }",
        ];
        let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &sheets_a);
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, child_id, "--y"), Some("blue"));
        let sheets_b = [
            "@property --y { syntax: \"*\"; inherits: true; initial-value: blue; } \
                         .p { --y: green }",
        ];
        let index_b = build_rule_index(&config.ua_stylesheet, &sheets_b, &media, &config.limits);
        restyle_subtree(
            &dom,
            child,
            &mut styles,
            &media,
            &DefaultFontMetrics,
            &index_b,
            &config,
        );
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, child_id, "--y"), Some("green"));
        restyle_subtree(
            &dom,
            root,
            &mut styles,
            &media,
            &DefaultFontMetrics,
            &index_b,
            &config,
        );
        let child_id = styles.style_for(child.as_usize());
        assert_eq!(custom_prop(&styles, child_id, "--y"), Some("green"));
    }

    #[test]
    fn accept_scratch_drops_a_pool_over_its_heap_cap() {
        ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
        let limits = StyleLimits::default();
        for i in 0..200 {
            let list = format!("{}b{i}", "a,".repeat(499));
            assert!(list.len() <= ACCEPT_SCRATCH_VALUE_BYTES);
            assert!(longhand_accepts(PropertyId::FontFamily, &list, &limits));
        }
        let retained = ACCEPT_SCRATCH.with(|cell| {
            cell.borrow()
                .as_ref()
                .map_or(0, |(pool, _, _)| pool.retained_bytes())
        });
        assert!(
            retained <= ACCEPT_SCRATCH_RETAINED_BYTES,
            "retained {retained} B"
        );
        ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
        assert!(longhand_accepts(
            PropertyId::FontFamily,
            "Foo, serif",
            &limits
        ));
        assert!(ACCEPT_SCRATCH.with(|cell| cell.borrow().is_some()));
    }

    #[test]
    fn restyle_reads_the_stored_substitution_bit() {
        use crate::cascade::resolve_document_with_index;
        use crate::cascade::restyle_subtree;
        use crate::cascade::rule_index::{
            build_rule_index, reset_substitution_scan_bytes, substitution_scan_bytes,
        };
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let css = format!("div {{ color: {} var(--x) }}", "x".repeat(1 << 16));
        let mut dom = TestDom::new();
        let root = dom.root();
        for i in 0..100 {
            let node = dom.create_element("div");
            let style = format!("--k{i}: 1");
            dom.set_attr(node, "style", style.as_str());
            dom.append_child(root, node);
        }
        let index = build_rule_index(
            &config.ua_stylesheet,
            &[css.as_str()],
            &media,
            &config.limits,
        );
        let mut styles =
            resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
        reset_substitution_scan_bytes();
        restyle_subtree(
            &dom,
            root,
            &mut styles,
            &media,
            &DefaultFontMetrics,
            &index,
            &config,
        );
        // The lazy rule is expanded once per pass, not once per element.
        assert!(
            substitution_scan_bytes() <= css.len(),
            "declaration text rescanned per element"
        );
        let css = "div { color: var(--c) } .r { --c: red }";
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "r");
        dom.append_child(root, node);
        let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
        let mut styles =
            resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
        reset_substitution_scan_bytes();
        restyle_subtree(
            &dom,
            root,
            &mut styles,
            &media,
            &DefaultFontMetrics,
            &index,
            &config,
        );
        assert!(substitution_scan_bytes() <= css.len());
        let id = styles.style_for(node.as_usize());
        assert_eq!(
            styles.pool.serialize_property(id, "color").as_deref(),
            Some("rgb(255, 0, 0)")
        );
    }

    #[test]
    fn large_content_and_ext_values_keep_their_result() {
        let limits = StyleLimits::default();
        let eval = EvalContext::default();
        let fonts = DefaultFontMetrics;
        let env = crate::cascade::resolve_env(&DefaultMediaEnv::default(), &fonts);
        let ctx = ValueCtx {
            eval,
            env,
            limits: &limits,
        };
        let mut pool = StylePool::new();
        let mut cold = ColdApplyState::default();
        let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
        let big = format!("\"{}\"", "a".repeat(5_000));
        let shape = "shape(from 0px 0px, line to 10px 10px)";
        for (prop, value) in [
            (PropertyId::Content, big.as_str()),
            (PropertyId::ClipPath, shape),
        ] {
            assert!(apply_one(
                &mut state,
                prop,
                value,
                parse::ALIAS_NONE,
                &ctx,
                &mut pool
            ));
        }
    }

    #[test]
    fn escaped_keywords_and_comments_in_values_match_unescaped() {
        let props = [
            "line-height",
            "margin-left",
            "counter-increment",
            "font-size",
            "background-image",
            "letter-spacing",
            "aspect-ratio",
            "clip-path",
        ];
        let cases = [
            ("line-height: normal", "line-height: \\6e ormal"),
            ("margin-left: auto", "margin-left: \\61 uto"),
            (
                "counter-increment: initial",
                "counter-increment: \\69 nitial",
            ),
            ("font-size: larger", "font-size: \\6c arger"),
            (
                "background-image: conic-gradient(red, blue)",
                "background-image: \\63 onic-gradient(red, blue)",
            ),
            (
                "letter-spacing: hypot(3px, 4px)",
                "letter-spacing: \\68 ypot(3px, 4px)",
            ),
            ("aspect-ratio: 1 / 2", "aspect-ratio: 1/**// 2"),
            (
                "aspect-ratio: 1 / calc(1 + 1)",
                "aspect-ratio: 1 /**// calc(1 + 1)",
            ),
            (
                "clip-path: polygon(0 0, 1px 1px)",
                "clip-path: polygon(0 /**/0, 1px 1px)",
            ),
            (
                "clip-path: ellipse(1px 2px)",
                "clip-path: ellipse(/**/1px 2px)",
            ),
        ];
        for (plain, rewritten) in cases {
            let (plain_styles, plain_id, _) = style(&format!("div {{ {plain} }}"));
            let (rewritten_styles, rewritten_id, _) = style(&format!("div {{ {rewritten} }}"));
            for prop in props {
                assert_eq!(
                    serialized(&plain_styles, plain_id, prop),
                    serialized(&rewritten_styles, rewritten_id, prop),
                    "{rewritten}"
                );
            }
        }
        let (styles, id, _) = style("div { --x: \\6e ormal; line-height: var(--x) }");
        assert_eq!(custom_prop(&styles, id, "--x"), Some("\\6e ormal"));
        assert_eq!(serialized(&styles, id, "line-height"), "normal");
        let names = "div { --\\30: 1px; --a\\2e b: var(--\\30 ); --\\61 c: var(--a\\.b); margin-l\\65 ft: var(--ac) }";
        let (styles, id, _) = style(names);
        assert_eq!(custom_prop(&styles, id, "--a.b"), Some("1px"));
        assert_eq!(serialized(&styles, id, "margin-left"), "1px");
        let (styles, id, _) = style("div { margin-left: \\31 0px }");
        assert_eq!(serialized(&styles, id, "margin-left"), "0px");
    }

    #[test]
    fn custom_property_accepts_cdo_and_cdc_tokens() {
        for value in ["<!--", "x <!--", "-->"] {
            let (styles, id, _) = style(&format!("div {{ --t: {value} }}"));
            assert_eq!(custom_prop(&styles, id, "--t"), Some(value), "{value}");
        }
        let (styles, id, _) = style("div { --t: x ! y }");
        assert_eq!(custom_prop(&styles, id, "--t"), None);
    }

    #[test]
    fn computed_lengths_clamp_to_chrome_range() {
        let cases = [
            ("width: 1e30px", "width", "33554400px"),
            ("margin-left: -1e30px", "margin-left", "-33554400px"),
            ("width: 1e30em", "width", "33554400px"),
            ("width: calc(1e30px * 2)", "width", "33554400px"),
            ("width: calc(infinity * 1px)", "width", "33554400px"),
            ("width: calc(1e30px / 1e30)", "width", "1px"),
            ("width: 33554400px", "width", "33554400px"),
            ("width: 1e30%", "width", "1e30%"),
            ("border-top: 1e30px solid", "border-top-width", "33554400px"),
            ("letter-spacing: 1e30px", "letter-spacing", "33554400px"),
            ("font-size: 1e30px", "font-size", "10000px"),
            ("font-size: calc(infinity * 1px)", "font-size", "10000px"),
            ("font-size: 1e30em", "font-size", "10000px"),
            ("font-size: 1e30%", "font-size", "10000px"),
            ("font-size: 10000px", "font-size", "10000px"),
            ("font-size: 9999px", "font-size", "9999px"),
            ("zoom: 2; font-size: 1e30px", "font-size", "5000px"),
            ("zoom: 2; font-size: 4999px", "font-size", "4999px"),
            ("zoom: 0.5; font-size: 1e30px", "font-size", "10000px"),
            ("zoom: 2; font-size: 9000px", "font-size", "5000px"),
        ];
        for (decl, prop, expected) in cases {
            let (styles, id, _) = style(&format!("div {{ {decl} }}"));
            assert_eq!(serialized(&styles, id, prop), expected, "{decl}");
        }
        let (styles, id, _) = style("div { width: 33554400px }");
        assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(33_554_400.0));
        let (styles, id, _) = style("div { --x: 1e30px }");
        assert_eq!(custom_prop(&styles, id, "--x"), Some("1e30px"));
    }

    #[test]
    fn app_region_none_computes_no_drag() {
        let (styles, id, _) = style("div { app-region: none }");
        assert_eq!(serialized(&styles, id, "app-region"), "no-drag");
        let (styles, id, _) = style("div { -webkit-app-region: none }");
        assert_eq!(serialized(&styles, id, "app-region"), "no-drag");
        let (styles, id, _) = style("div { app-region: drag }");
        assert_eq!(serialized(&styles, id, "app-region"), "drag");
        let (styles, id, _) = style("div {}");
        assert_eq!(serialized(&styles, id, "app-region"), "none");
    }

    #[test]
    fn webkit_background_size_duplicates_single_value() {
        let cases = [
            ("-webkit-background-size: 10px", "10px 10px"),
            ("-webkit-background-size: 5%", "5% 5%"),
            (
                "-webkit-background-size: calc(1px + 5%)",
                "calc(5% + 1px) calc(5% + 1px)",
            ),
            ("-webkit-background-size: auto", "auto"),
            ("-webkit-background-size: 10px auto", "10px auto"),
            ("-webkit-background-size: 10px, 5%", "10px auto, 5% 5%"),
            ("background-size: 10px", "10px auto"),
        ];
        for (decl, expected) in cases {
            let (styles, id, _) = style(&format!("div {{ {decl} }}"));
            assert_eq!(
                serialized(&styles, id, "background-size"),
                expected,
                "{decl}"
            );
        }
    }
}

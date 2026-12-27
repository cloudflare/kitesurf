// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-generic cascade declaration application and value resolution.

pub(crate) mod parse;

use std::borrow::Cow;
use std::sync::Mutex;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::AtomId;
use crate::cascade::rule_index::{
    compile_value, contains_substitution, CascadeKey, CompiledValue, CustomNames,
};
use crate::cascade::rule_index::IndexedDecl;
use crate::computed::bg_filters::{parse_background_images, parse_filter_list};
use crate::computed::shapes::{parse_clip_path, ClipPathSpec};
use crate::computed::grid::{self, GridStyle, TrackSize};
use crate::computed::shadows_transforms::{parse_box_shadows, parse_text_shadows, parse_transform_list};
use crate::computed::{
    AlignValue, BorderStyle, ComputedBox, CornerRadius, CustomPropsId, DisplayMode, EffectsStyle,
    EffectsStyleId, ExtStyle, FlexDirection, FloatSide, FontFamilyId, GenericFamily, GapValue,
    GridStyleId, LengthPct, LengthPctAuto, LineHeightValue, OutlineStyle as OutlineStyleValue,
    only_transforms, OverflowMode, PaintStyle, PositionKind, RareLayout, Rgba8, StyleId, StylePool,
    TabSize as TabSizeValue, TextAlign as TextAlignValue, TextWrapMode as TextWrapModeValue,
    WhiteSpaceCollapse as WhiteSpaceCollapseValue, WhiteSpaceMode, COLOR_SCHEME_DARK,
    COLOR_SCHEME_LIGHT, FLAG_COLOR_SCHEME_MASK, FLAG_COLOR_SCHEME_SHIFT, FLAG_FONT_SIZE_DEFAULT,
    FLAG_WEBKIT_BOX, FLAG_WS_COLLAPSE_MASK, FLAG_WS_COLLAPSE_SHIFT, FLAG_WS_NOWRAP,
};
use crate::cssom::{PropertyRegistration, PropertyRegistry};
use crate::limits::{StyleLimits, MAX_CUSTOM_PROP_ELEMENT_VAR_BYTES};
use crate::properties::ext;
use crate::properties::shorthand::{expand_shorthand_property, is_borrowed_shorthand};
use crate::properties::{
    expand_shorthand, parse_css_wide, property_meta, resolve_logical_property, CssWideKeyword,
    ExpandedDecl, PropertyId, ShorthandId, ValueGrammar, PROPERTY_ID_COUNT,
};
use crate::values::var::{
    collect_var_references, substitute_vars_into_with_budget, substitute_vars_with_limit,
    try_borrow_simple_var,
};
use crate::values::calc::{AnchorFunctions, CalcLength};
use crate::values::color::Color as FullColor;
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
macro_rules! set_rare {
    ($s:expr, $pool:expr, $field:ident, $v:expr) => {{
        let v = $v;
        if $s.rare_ref($pool).$field != v {
            $s.rare_mut($pool).$field = v;
        }
        true
    }};
    ($s:expr, $pool:expr, $field:ident[$i:expr], $v:expr) => {{
        let v = $v;
        if $s.rare_ref($pool).$field[$i] != v {
            $s.rare_mut($pool).$field[$i] = v;
        }
        true
    }};
}

macro_rules! set_paint {
    ($s:expr, $pool:expr, $field:ident, $v:expr) => {{
        let v = $v;
        if $s.paint_ref($pool).$field != v {
            $s.paint_mut($pool).$field = v;
        }
        true
    }};
    ($s:expr, $pool:expr, $field:ident[$i:expr], $v:expr) => {{
        let v = $v;
        if $s.paint_ref($pool).$field[$i] != v {
            $s.paint_mut($pool).$field[$i] = v;
        }
        true
    }};
}

/// Concrete media and font metrics extracted once per cascade pass.
#[derive(Clone, Copy, Debug)]
pub struct ResolveEnv {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub container_width: f32,
    pub container_height: f32,
    pub sibling_index: u32,
    pub sibling_count: u32,
    pub dark_mode: bool,
    pub root_font_size: f32,
    pub ch_ratio: f32,
    pub ex_ratio: f32,
    pub ic_ratio: f32,
    pub cap_ratio: f32,
}

/// One candidate declaration with its computed cascade sort key.
#[derive(Clone, Copy, Debug)]
pub struct WinnerDecl<'a> {
    pub key: CascadeKey,
    pub property: PropertyId,
    pub custom_name: Option<&'a str>,
    /// Custom property name id, used when `custom_name` is `None`.
    pub custom_id: u32,
    pub value: &'a str,
    pub pending_shorthand: Option<ShorthandId>,
    pub compiled: CompiledValue,
}

/// One sort entry: cascade key plus a handle to the declaration behind it.
#[derive(Clone, Copy)]
pub struct WinnerEntry {
    pub key: CascadeKey,
    pub compiled: CompiledValue,
    /// Arena tag in the top two bits, index in the rest; see [`src_handle`].
    pub src: u32,
    pub property: PropertyId,
}

/// [`WinnerEntry::src`] arena tags; the low 30 bits hold the declaration index.
pub const SRC_EAGER: u32 = 0;
pub const SRC_LAZY: u32 = 1 << 30;
pub const SRC_HINT: u32 = 2 << 30;
pub const SRC_INLINE: u32 = 3 << 30;
const SRC_INDEX_MASK: u32 = (1 << 30) - 1;

pub const fn src_handle(kind: u32, index: u32) -> u32 {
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
}

impl<'a> WinnerSources<'a> {
    /// Rebuild the declaration view behind a winner entry.
    pub fn decl(&self, entry: WinnerEntry) -> Option<WinnerDecl<'a>> {
        let index = (entry.src & SRC_INDEX_MASK) as usize;
        let (custom_id, value, pending_shorthand) = match entry.src & !SRC_INDEX_MASK {
            SRC_HINT => (0, self.hints.get(index)?.1.as_str(), None),
            kind => {
                let (decl, arena) = match kind {
                    SRC_LAZY => (self.lazy.get(index)?, self.lazy_arena),
                    SRC_INLINE => (self.inline.get(index)?, self.inline_arena),
                    _ => (self.eager.get(index)?, self.eager_arena),
                };
                let value = decl.value.get(arena)?;
                (decl.custom_id, value, decl.pending_shorthand)
            }
        };
        Some(WinnerDecl {
            key: entry.key,
            property: entry.property,
            custom_name: None,
            custom_id,
            value,
            pending_shorthand,
            compiled: entry.compiled,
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
const FONT_FAMILY_KEY_MAX: usize = 128;

#[derive(Default)]
pub(crate) struct ColdApplyState {
    rare: Option<RareLayout>,
    paint: Option<PaintStyle>,
    grid: Option<GridStyle>,
    effects: Option<EffectsStyle>,
    ext: Option<Vec<(PropertyId, ext::ExtValue)>>,
    touched: bool,
    var_buf: String,
    font_families: FxHashMap<String, (FontFamilyId, GenericFamily)>,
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

struct ApplyState<'s> {
    parent: StyleId,
    parent_flex_grid: bool,
    box_style: ComputedBox,
    cold: &'s mut ColdApplyState,
    specified_border_w: [f32; 4],
    specified_outline_w: f32,
    bg_is_current: bool,
    root_line_height: f32,
}

impl<'s> ApplyState<'s> {
    fn new(
        parent: StyleId,
        parent_flex_grid: bool,
        pool: &StylePool,
        cold: &'s mut ColdApplyState,
    ) -> Self {
        let box_style = pool.inherit_from(parent);
        let root_line_height = pool.root_line_height;
        let parent_paint = pool.paint(pool.get(parent).paint);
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
        Self {
            parent,
            parent_flex_grid,
            box_style,
            cold,
            specified_border_w: [3.0; 4],
            specified_outline_w: 3.0,
            bg_is_current: false,
            root_line_height,
        }
    }

    #[inline(always)]
    fn cold_mut(&mut self) -> &mut ColdApplyState {
        self.cold.touched = true;
        self.cold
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

    fn set_ext(&mut self, prop: PropertyId, value: ext::ExtValue, pool: &mut StylePool) {
        let remove = ext::initial_value(pool, prop).is_some_and(|initial| initial == value);
        let rows = self.ext_mut(pool);
        let found = rows.binary_search_by_key(&prop, |(id, _)| *id);
        match (remove, found) {
            (true, Ok(index)) => {
                rows.remove(index);
            }
            (true, Err(_)) => {}
            (false, Ok(index)) => rows[index].1 = value,
            (false, Err(index)) => rows.insert(index, (prop, value)),
        }
    }

    fn copy_ext(&mut self, prop: PropertyId, value: Option<ext::ExtValue>, pool: &StylePool) {
        let rows = self.ext_mut(pool);
        let found = rows.binary_search_by_key(&prop, |(id, _)| *id);
        match (value, found) {
            (Some(value), Ok(index)) => rows[index].1 = value,
            (Some(value), Err(index)) => rows.insert(index, (prop, value)),
            (None, Ok(index)) => {
                rows.remove(index);
            }
            (None, Err(_)) => {}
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

    fn effective_env(&self, mut env: ResolveEnv) -> ResolveEnv {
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

    fn eval_ctx(&self, font_size: f32, env: ResolveEnv) -> EvalContext {
        EvalContext {
            font_size,
            root_font_size: env.root_font_size,
            root_line_height: self.root_line_height,
            viewport_width: env.viewport_width,
            viewport_height: env.viewport_height,
            container_width: env.container_width,
            container_height: env.container_height,
            sibling_index: env.sibling_index,
            sibling_count: env.sibling_count,
            line_height: self.box_style.line_height_px().unwrap_or(font_size * 1.2),
            ch_ratio: env.ch_ratio,
            ex_ratio: env.ex_ratio,
            ic_ratio: env.ic_ratio,
            cap_ratio: env.cap_ratio,
        }
    }

    fn eval_ctx_parent_line(
        &self,
        font_size: f32,
        env: ResolveEnv,
        pool: &StylePool,
    ) -> EvalContext {
        let parent = self.parent_box(pool);
        let line_height = parent.line_height_px().unwrap_or(parent.font_size * 1.2);
        let mut ctx = self.eval_ctx(font_size, env);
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
        let blockified = blockify_display(self.box_style.display);
        if blockified != self.box_style.display && (abs_or_float || self.parent_flex_grid) {
            self.box_style.display = blockified;
        }
        self.adjust_webkit_box(pool);
        if self.box_style.paint.0 != 0 || touched {
            let (border_none, outline_none, outline_width) = {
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
                let outline_none = paint.outline_style.is_none_or_hidden();
                (border_none, outline_none, paint.outline_width)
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
            // Inherited projections carry outline_width = 0.0, so untouched elements skip
            // cloning and interning PaintStyle here.
            let outline_needs_zero = self.cold.paint.is_some() || outline_width != 0.0;
            if outline_needs_zero {
                let new_outline = if outline_none {
                    0.0
                } else {
                    snap_border_width(self.specified_outline_w)
                };
                if (outline_width - new_outline).abs() > f32::EPSILON {
                    self.paint_mut(pool).outline_width = new_outline;
                }
            }
        } else if pool.paint(self.box_style.paint).outline_width != 0.0 {
            // Initial paint still carries outline_width = 3.0, so zero it as the
            // full sync above would; border_width is already [0.0; 4].
            self.paint_mut(pool).outline_width = 0.0;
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
        if self.parent == StyleId::INITIAL {
            pool.root_line_height = crate::cascade::line_height_or_fallback(&self.box_style);
        }
        pool.intern_box_ref(&self.box_style)
    }
}

type ShorthandCache<'a> = FxHashMap<(ShorthandId, &'a str), Option<Vec<ExpandedDecl>>>;

struct ApplyScratch<'a> {
    cache: Option<ShorthandCache<'a>>,
    buf: String,
}

/// Apply declarations reusing one caller-owned cold buffer across elements.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_declarations_with_scratch<'a>(
    parent: StyleId,
    parent_flex_grid: bool,
    winners: &mut [WinnerEntry],
    sources: &WinnerSources<'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
    cold_scratch: &mut ColdApplyState,
    names: CustomNames<'a>,
    atoms: &mut CustomAtoms,
) -> StyleId {
    let mut scratch: ApplyScratch<'a> = ApplyScratch {
        cache: None,
        buf: std::mem::take(&mut cold_scratch.var_buf),
    };
    let style = apply_with_state(
        &mut ApplyState::new(parent, parent_flex_grid, pool, cold_scratch),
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
        && (state.box_style.flags & FLAG_FONT_SIZE_DEFAULT) == 0
    {
        return state.finish(pool);
    }
    let (has_custom_winner, has_early, sorted) = scan_winners(winners);
    if !sorted {
        sort_winners(winners);
    }
    let entries: &[WinnerEntry] = winners;
    let set = WinnerSet { entries, sources };
    let mut early_indices: EarlyIndices = SmallVec::new();
    if has_early {
        collect_early(set.entries, &mut early_indices);
    }
    if !registry.is_empty() || has_custom_winner {
        let reuse = !registry.is_empty() && !has_custom_winner && parent != StyleId::INITIAL;
        let cached = if reuse {
            pool.cached_inherited_custom_props(state.box_style.custom_props)
        } else {
            None
        };
        if let Some(cached) = cached {
            state.box_style.custom_props = cached;
        } else {
            apply_custom_pass(state, set, limits, registry, pool, names, atoms);
        }
    }
    if has_early || (state.box_style.flags & FLAG_FONT_SIZE_DEFAULT) != 0 {
        apply_early_pass(state, set, &early_indices, env, limits, pool, scratch);
    }
    let env = state.effective_env(env);
    apply_main_pass(state, set, env, limits, pool, scratch);
    state.finish(pool)
}

// Power-of-two padding lets the seen-word index mask away slice bounds checks.
const SEEN_WORD_COUNT: usize = PROPERTY_ID_COUNT.div_ceil(64).next_power_of_two();
const SEEN_WORD_MASK: usize = SEEN_WORD_COUNT - 1;
const _: () = assert!(PROPERTY_ID_COUNT <= SEEN_WORD_COUNT * 64);

/// Apply winners that survived the custom and early passes, in priority order.
/// Outlined so the main loop keeps its locals apart from the other passes.
#[inline(never)]
fn apply_main_pass<'a>(
    state: &mut ApplyState<'_>,
    set: WinnerSet<'_, 'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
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
    // Writing mode and direction are settled by the early pass, so hoist them.
    let writing_mode = ctx.state.box_style.writing_mode;
    let direction = ctx.state.box_style.direction;
    for entry in entries.iter().rev() {
        use CompiledValue::{Raw, RawNoVar, Wide};
        let property = entry.property;
        if property == PropertyId::Custom || is_early_prop(property) {
            continue;
        }
        let physical = resolve_logical_property(property, writing_mode, direction);
        let index = physical as usize;
        let slot = (index >> 6) & SEEN_WORD_MASK;
        let bit = 1u64 << (index & 63);
        if seen[slot] & bit != 0 {
            continue;
        }
        let allowed = match ctx.ceilings.as_deref() {
            Some(table) => table.allows(physical, entry.key.origin_band(), entry.key.layer_key()),
            None => true,
        };
        if !allowed {
            continue;
        }
        let compiled = entry.compiled;
        let applied = if matches!(compiled, Raw | RawNoVar | Wide(_)) {
            ctx.apply_cold(entry, physical)
        } else if apply_compiled(
            &mut *ctx.state,
            physical,
            compiled,
            &ctx.env,
            &mut *ctx.pool,
        ) {
            true
        } else {
            ctx.apply_cold(entry, physical)
        };
        if !applied {
            continue;
        }
        seen[slot] |= bit;
    }
}

struct MainPass<'x, 's, 'w, 'a> {
    state: &'x mut ApplyState<'s>,
    set: WinnerSet<'w, 'a>,
    env: ResolveEnv,
    limits: &'x StyleLimits,
    pool: &'x mut StylePool,
    scratch: &'x mut ApplyScratch<'a>,
    ceilings: Option<Box<CeilingTable<PropertyId>>>,
}

impl<'x, 's, 'w, 'a> MainPass<'x, 's, 'w, 'a> {
    #[cold]
    #[inline(never)]
    fn apply_cold(&mut self, entry: &WinnerEntry, physical: PropertyId) -> bool {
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
            self.env,
            self.limits,
            &mut *self.pool,
            &mut *self.scratch,
            &mut self.ceilings,
            self.set,
        )
    }
}

type EarlyIndices = SmallVec<[u32; 4]>;

fn collect_early(winners: &[WinnerEntry], early: &mut EarlyIndices) {
    early.clear();
    for (idx, entry) in winners.iter().enumerate() {
        if is_early_prop(entry.property) {
            early.push(idx as u32);
        }
    }
}

fn scan_winners(winners: &[WinnerEntry]) -> (bool, bool, bool) {
    let mut has_custom = false;
    let mut has_early = false;
    let mut sorted = true;
    let mut iter = winners.iter();
    if let Some(mut prev) = iter.next() {
        has_custom = prev.property == PropertyId::Custom;
        has_early = is_early_prop(prev.property);
        for entry in iter {
            has_custom |= entry.property == PropertyId::Custom;
            has_early |= is_early_prop(entry.property);
            sorted &= prev.key <= entry.key;
            prev = entry;
        }
    }
    (has_custom, has_early, sorted)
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
            let (left, right) = chunk.split_at_mut(width.min(chunk.len()));
            merge_runs(left, right, out);
        }
        winners.copy_from_slice(&buf);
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

fn expand_pending(
    raw: &str,
    shorthand: ShorthandId,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut String,
) -> Option<Vec<ExpandedDecl>> {
    let substituted = resolve_var_or_unset(raw, custom_id, limits, pool, scratch)?;
    expand_shorthand(shorthand, substituted, limits)
}

fn pending_expansion<'a, 'c>(
    decl: &WinnerDecl<'a>,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    cache: &'c mut Option<ShorthandCache<'a>>,
    scratch: &mut String,
) -> Option<&'c ExpandedDecl> {
    let sh_name = decl.pending_shorthand?;
    let value = decl.value;
    let cache = cache.get_or_insert_with(FxHashMap::default);
    let expanded: &'c Option<Vec<ExpandedDecl>> = cache
        .entry((sh_name, value))
        .or_insert_with(|| expand_pending(value, sh_name, custom_id, limits, pool, scratch));
    let list = expanded.as_ref()?;
    list.iter()
        .rev()
        .find(|entry| entry.property == decl.property)
}

#[cold]
#[inline(never)]
fn resolve_winner_value<'v, 'a: 'v>(
    decl: &WinnerDecl<'a>,
    state: &ApplyState,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &'v mut ApplyScratch<'a>,
) -> Option<Cow<'v, str>> {
    if decl.pending_shorthand.is_none()
        && (matches!(decl.compiled, CompiledValue::RawNoVar) || !contains_substitution(decl.value))
    {
        return Some(Cow::Borrowed(decl.value));
    }
    let ApplyScratch { cache, buf } = scratch;
    let custom_id = state.box_style.custom_props;
    if decl.pending_shorthand.is_none() {
        let lookup = |name: &str| {
            let atom = pool.lookup_atom(name)?;
            pool.get_custom_prop(custom_id, atom)
        };
        if let Some(borrowed) = try_borrow_simple_var(decl.value, lookup) {
            if borrowed.trim_ascii().is_empty() {
                return None;
            }
            let len = borrowed.len();
            buf.clear();
            buf.push_str(borrowed);
            if !pool.charge_var_produced(len) {
                return None;
            }
            return Some(Cow::Borrowed(buf.as_str()));
        }
    }
    if let Some(shorthand) = decl.pending_shorthand {
        if is_borrowed_shorthand(shorthand) {
            let raw = resolve_var_or_unset(decl.value, custom_id, limits, pool, buf)?;
            return expand_shorthand_property(shorthand, raw, decl.property, limits).flatten();
        }
        let entry = pending_expansion(decl, custom_id, limits, pool, cache, buf)?;
        let resolved = resolve_var_or_unset(&entry.value, custom_id, limits, pool, buf)?;
        return Some(Cow::Borrowed(resolved));
    }
    let resolved = resolve_var_or_unset(decl.value, custom_id, limits, pool, buf)?;
    Some(Cow::Borrowed(resolved))
}

fn rollback_ceiling(key: CascadeKey, wide: CssWideKeyword) -> (u8, u16) {
    if wide == CssWideKeyword::RevertLayer {
        return (key.origin_band(), key.layer_key());
    }
    match key.origin_band() {
        2..=5 => (1, 0),
        0 | 7 => (0, 0),
        band => (band, 0),
    }
}

const CEILING_MAP_MIN: usize = 16;

struct CeilingTable<K: Copy + Eq + std::hash::Hash> {
    small: SmallVec<[(K, u8, u16); 4]>,
    map: Option<FxHashMap<K, (u8, u16)>>,
}

impl<K: Copy + Eq + std::hash::Hash> CeilingTable<K> {
    fn new() -> Self {
        Self {
            small: SmallVec::new(),
            map: None,
        }
    }

    #[inline(never)]
    fn allows(&self, id: K, band: u8, layer: u16) -> bool {
        let ceiling = match &self.map {
            Some(map) => map.get(&id).copied(),
            None => self
                .small
                .iter()
                .find(|entry| entry.0 == id)
                .map(|&(_, b, l)| (b, l)),
        };
        match ceiling {
            Some((ceil_band, ceil_layer)) => (band, layer) < (ceil_band, ceil_layer),
            None => true,
        }
    }

    fn set(&mut self, id: K, band: u8, layer: u16) {
        if let Some(map) = &mut self.map {
            map.insert(id, (band, layer));
            return;
        }
        if let Some(slot) = self.small.iter_mut().find(|entry| entry.0 == id) {
            slot.1 = band;
            slot.2 = layer;
            return;
        }
        if self.small.len() >= CEILING_MAP_MIN {
            let mut map = FxHashMap::default();
            map.reserve(self.small.len() + 1);
            for &(key, b, l) in &self.small {
                map.insert(key, (b, l));
            }
            map.insert(id, (band, layer));
            self.small.clear();
            self.map = Some(map);
        } else {
            self.small.push((id, band, layer));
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
        CssWideKeyword::RevertRule => false,
        CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
            let (band, layer) = rollback_ceiling(key, wide);
            let table = ceilings.get_or_insert_with(|| Box::new(CeilingTable::new()));
            table.set(physical, band, layer);
            false
        }
        other => {
            apply_wide(state, physical, other, pool);
            true
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn decide_main_raw<'a>(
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
    let Some(decl) = set.sources.decl(*entry) else {
        return false;
    };
    let substituted = contains_substitution(decl.value) || decl.pending_shorthand.is_some();
    let Some(resolved) = resolve_winner_value(&decl, state, limits, pool, scratch) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    };
    let trimmed = resolved.trim_ascii();
    let wide = if css_wide_candidate(trimmed) {
        parse_css_wide(trimmed)
    } else {
        None
    };
    if let Some(wide) = wide {
        drop(resolved);
        return note_wide(state, physical, entry.key, wide, ceilings, pool);
    }
    let ctx = state.eval_ctx(state.box_style.font_size, env);
    if apply_one(state, physical, trimmed, &ctx, env, limits, pool) {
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
    let substituted = contains_substitution(decl.value) || decl.pending_shorthand.is_some();
    let Some(resolved) = resolve_winner_value(&decl, state, limits, pool, scratch) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    };
    let trimmed = resolved.trim_ascii();
    let wide = if css_wide_candidate(trimmed) {
        parse_css_wide(trimmed)
    } else {
        None
    };
    if let Some(wide) = wide {
        drop(resolved);
        return note_wide(state, physical, entry.key, wide, ceilings, pool);
    }
    let ctx = if physical == PropertyId::LineHeight {
        state.eval_ctx_parent_line(state.box_style.font_size, env, pool)
    } else {
        state.eval_ctx(state.parent_font_size(pool), env)
    };
    if apply_early_resolved(state, physical, trimmed, &ctx, limits, pool) {
        return true;
    }
    if substituted {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return true;
    }
    false
}

fn is_early_prop(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::WritingMode
            | PropertyId::Direction
            | PropertyId::FontSize
            | PropertyId::FontFamily
            | PropertyId::ColorScheme
            | PropertyId::LineHeight
    )
}

fn resolve_var_or_unset<'v>(
    raw: &'v str,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &'v mut String,
) -> Option<&'v str> {
    if !contains_substitution(raw) {
        return Some(raw);
    }
    let (produced_len, ok) = {
        let lookup = |name: &str| {
            let atom = pool.lookup_atom(name)?;
            pool.get_custom_prop(custom_id, atom)
        };
        let mut produced = 0usize;
        match substitute_vars_into_with_budget(raw, &lookup, limits, scratch, &mut produced) {
            Ok(_) => (produced, true),
            Err(_) => (produced, false),
        }
    };
    if !pool.charge_var_produced(produced_len) || !ok {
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
        other => other,
    }
}

/// Custom properties an element must set before indexing the inherited ones pays off.
const CUSTOM_VIEW_MIN: usize = 16;

/// Lazily filled translation from custom declaration ids to pool atoms.
#[derive(Default)]
pub(crate) struct CustomAtoms {
    atoms: Vec<AtomId>,
    /// Value atom plus one per custom declaration id; zero is unknown.
    values: Vec<u32>,
}

impl CustomAtoms {
    /// Pool atom for a custom declaration id, interned from `name` on first use.
    #[inline]
    fn get(&mut self, id: u32, name: &str, pool: &mut StylePool) -> AtomId {
        match self.atoms.get(id as usize) {
            Some(&atom) if !atom.is_empty() => atom,
            _ => self.intern_slow(id, name, pool),
        }
    }

    #[cold]
    #[inline(never)]
    fn intern_slow(&mut self, id: u32, name: &str, pool: &mut StylePool) -> AtomId {
        let atom = pool.intern_atom(name);
        let index = id as usize;
        self.atoms
            .resize(self.atoms.len().max(index + 1), AtomId::EMPTY);
        self.atoms[index] = atom;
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
            .and_then(|id| self.values.get(id as usize).copied())
            .unwrap_or(0);
        if stored != 0 {
            return pool.set_custom_prop_id(current, atom, AtomId(stored - 1));
        }
        let next = pool.set_custom_prop(current, atom, raw);
        if let (Some(id), Some(value_id)) = (key, pool.custom_prop_atom(next, atom)) {
            let index = id as usize;
            self.values.resize(self.values.len().max(index + 1), 0);
            self.values[index] = value_id.as_u32().wrapping_add(1);
        }
        next
    }
}

#[derive(Clone, Copy)]
enum CustomChoice<'a, 'r> {
    Value {
        atom: AtomId,
        name: &'a str,
        raw: &'a str,
        memo: Option<u32>,
        reg: Option<&'r PropertyRegistration>,
    },
    Wide {
        atom: AtomId,
        wide: CssWideKeyword,
        reg: Option<&'r PropertyRegistration>,
    },
}

impl CustomChoice<'_, '_> {
    fn atom(&self) -> AtomId {
        match self {
            Self::Value { atom, .. } | Self::Wide { atom, .. } => *atom,
        }
    }
}

enum CustomValue<'a> {
    Borrowed(&'a str),
    Owned(String),
}

impl CustomValue<'_> {
    fn as_str(&self) -> &str {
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
}

fn registered_effective(reg: &PropertyRegistration) -> Option<&str> {
    reg.initial_value.as_deref()
}

fn invalid_custom<'a>(reg: Option<&PropertyRegistration>) -> ResolvedCustom<'a> {
    if reg.is_some() {
        ResolvedCustom::RestoreRegistered
    } else {
        ResolvedCustom::Unset
    }
}

#[inline(never)]
fn resolve_custom_value<'a, 'b, F>(
    raw: &'a str,
    reg: Option<&PropertyRegistration>,
    lookup: &F,
    limits: &StyleLimits,
    produced: &mut usize,
) -> (ResolvedCustom<'a>, usize)
where
    F: Fn(&str) -> Option<&'b str>,
{
    if !contains_substitution(raw) {
        let valid = reg.is_none_or(|reg| PropertyRegistry::validate_value(reg.syntax, raw, limits));
        let outcome = if valid {
            ResolvedCustom::Value(CustomValue::Borrowed(raw))
        } else {
            ResolvedCustom::RestoreRegistered
        };
        return (outcome, 0);
    }
    let before = *produced;
    let result = substitute_vars_with_limit(
        raw,
        lookup,
        limits,
        MAX_CUSTOM_PROP_ELEMENT_VAR_BYTES,
        produced,
    );
    match result {
        Ok(value) => {
            let outcome = match reg {
                Some(reg) if !PropertyRegistry::validate_value(reg.syntax, &value, limits) => {
                    ResolvedCustom::RestoreRegistered
                }
                _ => ResolvedCustom::Value(CustomValue::Owned(value)),
            };
            (outcome, produced.saturating_sub(before))
        }
        Err(_) => (invalid_custom(reg), produced.saturating_sub(before)),
    }
}

#[inline(always)]
fn set_slot<T>(slice: &mut [T], index: usize, value: T) {
    if let Some(slot) = slice.get_mut(index) {
        *slot = value;
    }
}

type GraphEdges = SmallVec<[SmallVec<[usize; 2]>; 8]>;

const LINEAR_LOOKUP_MAX: usize = 16;

enum NameLookup<'c, 'a, 'r> {
    Linear(&'c [CustomChoice<'a, 'r>]),
    Map(FxHashMap<&'a str, usize>),
}

impl NameLookup<'_, '_, '_> {
    fn node(&self, name: &str) -> Option<usize> {
        match self {
            Self::Linear(chosen) => {
                for (index, choice) in chosen.iter().enumerate().rev() {
                    if matches!(*choice, CustomChoice::Value { name: candidate, .. }
                        if candidate == name)
                    {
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
) -> (NameLookup<'c, 'a, 'r>, GraphEdges) {
    let n = chosen.len();
    let name_to_node = if n <= LINEAR_LOOKUP_MAX {
        NameLookup::Linear(chosen)
    } else {
        let mut map: FxHashMap<&'a str, usize> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for (index, choice) in chosen.iter().enumerate() {
            if let CustomChoice::Value { name, .. } = *choice {
                map.insert(name, index);
            }
        }
        NameLookup::Map(map)
    };
    let mut edges: GraphEdges = SmallVec::from_elem(SmallVec::new(), n);
    let mut last_seen = SmallVec::<[usize; 8]>::from_elem(0usize, n);
    let mut refs: Vec<&'a str> = Vec::new();
    for (index, choice) in chosen.iter().enumerate() {
        let CustomChoice::Value { raw, .. } = *choice else {
            continue;
        };
        refs.clear();
        collect_var_references(raw, &mut refs);
        let stamp = index + 1;
        for reference in refs.iter().copied() {
            let Some(dep) = name_to_node.node(reference) else {
                continue;
            };
            let Some(seen) = last_seen.get_mut(dep) else {
                continue;
            };
            if *seen != stamp {
                *seen = stamp;
                if let Some(edge) = edges.get_mut(index) {
                    edge.push(dep);
                }
            }
        }
    }
    (name_to_node, edges)
}

#[cold]
#[inline(never)]
fn mark_component(
    v: usize,
    stack: &mut SmallVec<[usize; 8]>,
    on_stack: &mut [bool],
    cyclic: &mut [bool],
    edges: &[SmallVec<[usize; 2]>],
) {
    let mut members: SmallVec<[usize; 4]> = SmallVec::new();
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
    } else if members.first() == Some(&v) && edges.get(v).is_some_and(|edge| edge.contains(&v)) {
        set_slot(cyclic, v, true);
    }
}

#[inline(never)]
fn find_cyclic_components(edges: &[SmallVec<[usize; 2]>]) -> SmallVec<[bool; 8]> {
    let n = edges.len();
    let mut index = SmallVec::<[usize; 8]>::from_elem(usize::MAX, n);
    let mut low = SmallVec::<[usize; 8]>::from_elem(0usize, n);
    let mut on_stack = SmallVec::<[bool; 8]>::from_elem(false, n);
    let mut stack: SmallVec<[usize; 8]> = SmallVec::new();
    let mut call: SmallVec<[(usize, usize); 8]> = SmallVec::new();
    let mut cyclic = SmallVec::<[bool; 8]>::from_elem(false, n);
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
                let Some(&w) = edges.get(v).and_then(|edge| edge.get(pos)) else {
                    continue;
                };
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
                mark_component(v, &mut stack, &mut on_stack, &mut cyclic, edges);
            }
            if let Some(&(parent, _)) = call.last() {
                let low_parent = low.get(parent).copied().unwrap_or(0);
                set_slot(&mut low, parent, low_parent.min(low_v));
            }
        }
    }
    cyclic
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

fn restore_registered(
    reg: &PropertyRegistration,
    pool: &mut StylePool,
    current: CustomPropsId,
    atom: AtomId,
) -> CustomPropsId {
    registered_initial(Some(reg), current, atom, pool)
}

#[cold]
#[inline(never)]
fn apply_custom_pass<'a>(
    state: &mut ApplyState,
    set: WinnerSet<'_, 'a>,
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
            apply_registered_props(state, registry, is_root, pool);
            if !is_root {
                pool.cache_inherited_custom_props(inherited_custom, state.box_style.custom_props);
            }
        }
    }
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
        let mut map = FxHashMap::default();
        for reg in registry.iter() {
            map.insert(reg.name.as_str(), reg);
        }
        Some(map)
    } else {
        None
    };
    let seen_epoch = if many_custom {
        state.cold.begin_custom_seen()
    } else {
        0
    };
    let mut chosen: SmallVec<[CustomChoice<'a, '_>; 8]> = SmallVec::new();
    let mut ceilings: CeilingTable<AtomId> = CeilingTable::new();
    for entry in set.entries.iter().rev() {
        if entry.property != PropertyId::Custom {
            continue;
        }
        let Some(decl) = set.sources.decl(*entry) else {
            continue;
        };
        let slow_name = decl.custom_name;
        let Some(name) = slow_name.or_else(|| names.get(decl.custom_id)) else {
            continue;
        };
        let atom = match slow_name {
            Some(_) => pool.intern_atom(name),
            None => atoms.get(decl.custom_id, name, pool),
        };
        let already = if many_custom {
            state.cold.custom_seen(atom, seen_epoch)
        } else {
            chosen.iter().any(|choice| choice.atom() == atom)
        };
        if already {
            continue;
        }
        if !ceilings.allows(atom, entry.key.origin_band(), entry.key.layer_key()) {
            continue;
        }
        let wide = match parse_css_wide(decl.value) {
            Some(CssWideKeyword::RevertRule) => continue,
            Some(wide @ (CssWideKeyword::Revert | CssWideKeyword::RevertLayer)) => {
                let (band, layer) = rollback_ceiling(entry.key, wide);
                ceilings.set(atom, band, layer);
                continue;
            }
            other => other,
        };
        let reg = match &reg_map {
            Some(map) => map.get(name).copied(),
            None => registry.get(name),
        };
        let choice = match wide {
            Some(wide) => CustomChoice::Wide { atom, wide, reg },
            None => {
                let kind = entry.src & !SRC_INDEX_MASK;
                let memo = matches!(kind, SRC_EAGER | SRC_LAZY).then_some(decl.custom_id);
                CustomChoice::Value {
                    atom,
                    name,
                    raw: decl.value,
                    memo,
                    reg,
                }
            }
        };
        if many_custom {
            state.cold.mark_custom_seen(atom, seen_epoch);
        }
        chosen.push(choice);
    }
    let mut current = state.box_style.custom_props;
    for choice in chosen.iter().rev() {
        if let CustomChoice::Wide { atom, wide, reg } = *choice {
            current = apply_custom_wide(wide, atom, reg, current, parent_custom, pool);
        }
    }
    state.box_style.custom_props = current;
    let base_custom = current;
    let has_substitution = chosen.iter().any(
        |choice| matches!(*choice, CustomChoice::Value { raw, .. } if contains_substitution(raw)),
    );
    let current = if has_substitution {
        apply_custom_graph(&chosen, base_custom, limits, pool, atoms)
    } else {
        apply_custom_literals(&chosen, base_custom, limits, pool, atoms)
    };
    state.box_style.custom_props = current;
}

#[inline(never)]
fn apply_custom_literals<'a>(
    chosen: &[CustomChoice<'a, '_>],
    mut current: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    atoms: &mut CustomAtoms,
) -> CustomPropsId {
    for choice in chosen.iter().rev() {
        let CustomChoice::Value {
            atom,
            raw,
            memo,
            reg,
            ..
        } = *choice
        else {
            continue;
        };
        current = match reg {
            Some(reg) if !PropertyRegistry::validate_value(reg.syntax, raw, limits) => {
                restore_registered(reg, pool, current, atom)
            }
            Some(_) => pool.set_custom_prop(current, atom, raw),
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
        if !is_cyclic {
            continue;
        }
        if let CustomChoice::Value { reg, .. } = *choice {
            *slot = Some(invalid_custom(reg));
        }
    }
}

#[cold]
#[inline(never)]
fn apply_expanded_custom(
    pool: &mut StylePool,
    current: CustomPropsId,
    atom: AtomId,
    value: &str,
    reg: Option<&PropertyRegistration>,
) -> CustomPropsId {
    match pool.try_set_expanded_custom_prop(current, atom, value) {
        Some(next) => next,
        None => match reg {
            Some(reg) => restore_registered(reg, pool, current, atom),
            None => pool.unset_custom_prop(current, atom),
        },
    }
}

#[cold]
#[inline(never)]
fn apply_custom_graph<'a>(
    chosen: &[CustomChoice<'a, '_>],
    base_custom: CustomPropsId,
    limits: &StyleLimits,
    pool: &mut StylePool,
    atoms: &mut CustomAtoms,
) -> CustomPropsId {
    let (name_to_node, edges) = build_custom_graph(chosen);
    let cyclic = find_cyclic_components(&edges);
    let n = chosen.len();
    let mut resolved: SmallVec<[Option<ResolvedCustom<'a>>; 8]> = SmallVec::new();
    resolved.resize_with(n, || None);
    seed_cyclic(chosen, &cyclic, &mut resolved);
    let mut remaining = SmallVec::<[usize; 8]>::from_elem(0usize, n);
    let mut dependents: GraphEdges = SmallVec::from_elem(SmallVec::new(), n);
    let zipped = chosen.iter().zip(cyclic.iter()).zip(edges.iter());
    for (index, ((choice, &is_cyclic), edge)) in zipped.enumerate() {
        if is_cyclic || !matches!(*choice, CustomChoice::Value { .. }) {
            continue;
        }
        let mut count = 0usize;
        for &dep in edge {
            if cyclic.get(dep).copied().unwrap_or(true) {
                continue;
            }
            if !matches!(chosen.get(dep).copied(), Some(CustomChoice::Value { .. })) {
                continue;
            }
            count += 1;
            if let Some(list) = dependents.get_mut(dep) {
                list.push(index);
            }
        }
        set_slot(&mut remaining, index, count);
    }
    let mut queue: SmallVec<[usize; 8]> = SmallVec::new();
    let zipped = chosen.iter().zip(cyclic.iter()).zip(remaining.iter());
    for (index, ((choice, &is_cyclic), &rem)) in zipped.enumerate() {
        if !is_cyclic && matches!(*choice, CustomChoice::Value { .. }) && rem == 0 {
            queue.push(index);
        }
    }
    let mut element_produced = 0usize;
    let mut head = 0usize;
    while let Some(&index) = queue.get(head) {
        head += 1;
        let Some(&choice) = chosen.get(index) else {
            continue;
        };
        let CustomChoice::Value { raw, reg, .. } = choice else {
            continue;
        };
        let (outcome, produced_text) = {
            let lookup = |lookup_name: &str| -> Option<&str> {
                if let Some(dep) = name_to_node.node(lookup_name) {
                    return match resolved.get(dep)?.as_ref()? {
                        ResolvedCustom::Value(value) => Some(value.as_str()),
                        ResolvedCustom::Unset => None,
                        ResolvedCustom::RestoreRegistered => {
                            let CustomChoice::Value { reg: Some(reg), .. } =
                                chosen.get(dep).copied()?
                            else {
                                return None;
                            };
                            registered_effective(reg)
                        }
                    };
                }
                let lookup_atom = pool.lookup_atom(lookup_name)?;
                pool.get_custom_prop(base_custom, lookup_atom)
            };
            resolve_custom_value(raw, reg, &lookup, limits, &mut element_produced)
        };
        let outcome = if contains_substitution(raw) && !pool.charge_var_produced(produced_text) {
            invalid_custom(reg)
        } else {
            outcome
        };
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
        let CustomChoice::Value {
            atom,
            raw,
            memo,
            reg,
            ..
        } = *choice
        else {
            continue;
        };
        let outcome = match resolved.get_mut(index).and_then(|slot| slot.take()) {
            Some(outcome) => outcome,
            None => invalid_custom(reg),
        };
        current = match outcome {
            ResolvedCustom::Unset => pool.unset_custom_prop(current, atom),
            ResolvedCustom::RestoreRegistered => match reg {
                Some(reg) => restore_registered(reg, pool, current, atom),
                None => pool.unset_custom_prop(current, atom),
            },
            ResolvedCustom::Value(value) => {
                if contains_substitution(raw) {
                    apply_expanded_custom(pool, current, atom, value.as_str(), reg)
                } else if reg.is_some() {
                    pool.set_custom_prop(current, atom, value.as_str())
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
    if pool.get_custom_prop(current, atom) == inherited {
        return current;
    }
    let Some(value) = inherited else {
        return pool.unset_custom_prop(current, atom);
    };
    let copied = value.to_owned();
    pool.set_custom_prop(current, atom, &copied)
}

#[cold]
#[inline(never)]
fn apply_registered_props(
    state: &mut ApplyState,
    registry: &PropertyRegistry,
    is_root: bool,
    pool: &mut StylePool,
) {
    for reg in registry.iter() {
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

fn early_mask(prop: PropertyId) -> u8 {
    match prop {
        PropertyId::WritingMode => 1,
        PropertyId::Direction => 2,
        PropertyId::FontSize => 4,
        PropertyId::FontFamily => 8,
        PropertyId::ColorScheme => 16,
        PropertyId::LineHeight => 32,
        _ => 0,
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
) {
    let mut ceilings: Option<Box<CeilingTable<PropertyId>>> = None;
    for &raw_idx in early_indices.iter().rev() {
        let Some(entry) = set.entries.get(raw_idx as usize) else {
            continue;
        };
        if entry.property != prop
            || ceilings
                .as_deref()
                .is_some_and(|c| !c.allows(prop, entry.key.origin_band(), entry.key.layer_key()))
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
            break;
        }
    }
}

#[inline(never)]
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
            mask |= early_mask(entry.property);
        }
    }
    let stage = [
        PropertyId::WritingMode,
        PropertyId::Direction,
        PropertyId::FontSize,
        PropertyId::FontFamily,
        PropertyId::ColorScheme,
    ];
    for prop in stage {
        if mask & early_mask(prop) != 0 {
            apply_early_property(state, set, early_indices, prop, env, limits, pool, scratch);
        }
    }
    if state.box_style.flags & FLAG_FONT_SIZE_DEFAULT != 0 {
        let pure_monospace = state.box_style.generic_family == GenericFamily::Monospace
            && pool.font_families(state.box_style.font_family).is_empty();
        if pure_monospace {
            state.box_style.font_size = 13.0;
        } else if state.box_style.font_size == 13.0 {
            state.box_style.font_size = 16.0;
        }
    }
    if mask & early_mask(PropertyId::LineHeight) != 0 {
        apply_early_property(
            state,
            set,
            early_indices,
            PropertyId::LineHeight,
            env,
            limits,
            pool,
            scratch,
        );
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
            true
        }
        (PropertyId::LineHeight, compiled) => {
            apply_compiled(state, PropertyId::LineHeight, compiled, &env, pool)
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
    let parent_px = state.parent_font_size(pool);
    let px = match compiled {
        CompiledValue::Px(v) if v >= 0.0 && v.is_finite() => v.max(0.0),
        CompiledValue::Pct(v) if v >= 0.0 && v.is_finite() => parent_px * (v / 100.0),
        CompiledValue::Em(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(parent_px)) as f32).max(0.0)
        }
        CompiledValue::Rem(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.root_font_size)) as f32).max(0.0)
        }
        CompiledValue::Vw(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.viewport_width) / 100.0) as f32).max(0.0)
        }
        CompiledValue::Vh(v) if v >= 0.0 && v.is_finite() => {
            ((f64::from(v) * f64::from(env.viewport_height) / 100.0) as f32).max(0.0)
        }
        _ => return false,
    };
    if !px.is_finite() {
        return false;
    }
    state.box_style.font_size = px;
    state.box_style.flags &= !FLAG_FONT_SIZE_DEFAULT;
    true
}

/// Intern a font family list once per distinct source text.
fn apply_font_family(state: &mut ApplyState, value: &str, pool: &mut StylePool) -> bool {
    if let Some(&(id, generic)) = state.cold.font_families.get(value) {
        state.box_style.font_family = id;
        state.box_style.generic_family = generic;
        return true;
    }
    let Some((names, generic)) = parse::parse_font_family(value) else {
        return false;
    };
    let id = pool.intern_font_families(names);
    if value.len() <= FONT_FAMILY_KEY_MAX && state.cold.font_families.len() < FONT_FAMILY_CACHE_MAX
    {
        state
            .cold
            .font_families
            .insert(value.to_owned(), (id, generic));
    }
    state.box_style.font_family = id;
    state.box_style.generic_family = generic;
    true
}

#[inline(never)]
fn apply_early_resolved(
    state: &mut ApplyState,
    prop: PropertyId,
    resolved: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    match prop {
        PropertyId::WritingMode => match parse::parse_writing_mode(resolved) {
            Some(wm) => {
                state.box_style.writing_mode = wm;
                true
            }
            None => false,
        },
        PropertyId::Direction => match parse::parse_direction(resolved) {
            Some(dir) => {
                state.box_style.direction = dir;
                true
            }
            None => false,
        },
        PropertyId::FontSize => {
            match parse::parse_font_size(resolved, state.parent_font_size(pool), ctx, limits) {
                Some(px) => {
                    state.box_style.font_size = px;
                    let default = crate::ascii::eq_ci(resolved.trim_ascii(), "medium");
                    state.box_style.flags = if default {
                        state.box_style.flags | FLAG_FONT_SIZE_DEFAULT
                    } else {
                        state.box_style.flags & !FLAG_FONT_SIZE_DEFAULT
                    };
                    true
                }
                None => false,
            }
        }
        PropertyId::FontFamily => apply_font_family(state, resolved, pool),
        PropertyId::ColorScheme => match parse::parse_color_scheme(resolved) {
            Some(bits) => {
                let mask = FLAG_COLOR_SCHEME_MASK;
                state.box_style.flags =
                    (state.box_style.flags & !mask) | (u32::from(bits) << FLAG_COLOR_SCHEME_SHIFT);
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

#[inline(always)]
fn scaled(value: f32, factor: f64) -> LengthPct {
    LengthPct::Px((f64::from(value) * factor) as f32)
}

fn compiled_ctx(
    s: &ApplyState,
    prop: PropertyId,
    env: &ResolveEnv,
    pool: &StylePool,
) -> EvalContext {
    let font_size = if prop == PropertyId::FontSize {
        s.parent_font_size(pool)
    } else {
        s.box_style.font_size
    };
    s.eval_ctx(font_size, *env)
}

#[inline(never)]
fn apply_compiled(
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
        EmptyContent => prop == PropertyId::Content && apply_compiled_content(s, "\"\"", pool),
        Color(rgba) => apply_compiled_color(s, prop, Some(rgba), pool),
        CurrentColor => apply_compiled_color(s, prop, Option::None, pool),
        Px(_) | Pct(_) | Em(_) | Rem(_) | Vw(_) | Vh(_) => {
            let ctx = compiled_ctx(s, prop, env, pool);
            let length = match value {
                Px(v) => LengthPct::Px(v),
                Pct(v) => LengthPct::Pct(v),
                Em(v) => scaled(v, f64::from(ctx.font_size)),
                Rem(v) => scaled(v, f64::from(ctx.root_font_size)),
                Vw(v) => scaled(v, f64::from(ctx.viewport_width) / 100.0),
                Vh(v) => scaled(v, f64::from(ctx.viewport_height) / 100.0),
                _ => return false,
            };
            apply_compiled_length(s, prop, length, &ctx, pool)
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
            set(&mut s.box_style.generic_family, x)
        }
    }
}

#[inline(never)]
fn apply_compiled_rare(s: &mut ApplyState, value: CompiledValue, pool: &StylePool) -> bool {
    use CompiledValue::*;
    match value {
        Visibility(x) => set_paint!(s, pool, visibility, x),
        BlendMode(x) => set(&mut s.paint_mut(pool).mix_blend_mode, x),
        FlexDirection(x) => set_rare!(s, pool, flex_direction, x),
        FlexWrap(x) => set(&mut s.rare_mut(pool).flex_wrap, x),
        TableLayout(x) => set(&mut s.rare_mut(pool).table_layout, x),
        BorderCollapse(x) => set(&mut s.rare_mut(pool).border_collapse, x),
        CaptionSide(x) => set(&mut s.rare_mut(pool).caption_side, x),
        ListStyle(x) => set(&mut s.rare_mut(pool).list_style_type, x),
        GridAutoFlow(x) => set(&mut s.grid_mut(pool).auto_flow, x),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_none(s: &mut ApplyState, prop: PropertyId, pool: &mut StylePool) -> bool {
    use PropertyId::*;
    match prop {
        Content => apply_compiled_content(s, "none", pool),
        TextDecorationLine => {
            if s.paint_ref(pool).text_decoration_line == 0 {
                return true;
            }
            set(&mut s.paint_mut(pool).text_decoration_line, 0)
        }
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
fn apply_compiled_content(s: &mut ApplyState, text: &str, pool: &mut StylePool) -> bool {
    let atom = pool.intern_atom(text);
    s.rare_mut(pool).content = atom;
    true
}

/// Generate a compare-then-write setter that clones the cold struct only on change.
macro_rules! set_cold_field {
    ($name:ident, $ty:ty, $value:ident, $ref:ident, $mut:ident, $($pat:pat => $field:ident $( [ $i:tt ] )? ),+ $(,)?) => {
        #[inline(never)]
        fn $name(s: &mut ApplyState, pool: &StylePool, prop: PropertyId, $value: $ty) -> bool {
            let same = match prop {
                $( $pat => s.$ref(pool).$field $( [ $i ] )? == $value, )+
                _ => return false,
            };
            if same {
                return true;
            }
            let r = s.$mut(pool);
            match prop {
                $( $pat => r.$field $( [ $i ] )? = $value, )+
                _ => {}
            }
            true
        }
    };
}

set_cold_field!(set_rare_auto, LengthPctAuto, value, rare_ref, rare_mut,
    PropertyId::Top => inset[0], PropertyId::Right => inset[1],
    PropertyId::Bottom => inset[2], PropertyId::Left => inset[3],
    PropertyId::MinWidth => min_width, PropertyId::MinHeight => min_height,
    PropertyId::MaxWidth => max_width, PropertyId::MaxHeight => max_height,
    PropertyId::FlexBasis => flex_basis);

set_cold_field!(set_rare_pct, LengthPct, length, rare_ref, rare_mut,
    PropertyId::LetterSpacing => letter_spacing, PropertyId::WordSpacing => word_spacing);

/// Compare-then-write one indexed paint field; clones PaintStyle only on change.
#[inline(never)]
fn set_paint_at<T: Copy + PartialEq>(
    s: &mut ApplyState,
    pool: &StylePool,
    get: fn(&PaintStyle) -> &[T; 4],
    get_mut: fn(&mut PaintStyle) -> &mut [T; 4],
    index: usize,
    value: T,
) -> bool {
    if get(s.paint_ref(pool)).get(index) != Some(&value) {
        if let Some(slot) = get_mut(s.paint_mut(pool)).get_mut(index) {
            *slot = value;
        }
    }
    true
}

#[inline(never)]
fn apply_compiled_color(
    s: &mut ApplyState,
    prop: PropertyId,
    rgba: Option<Rgba8>,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        Color => {
            let parent = s.parent_paint(pool);
            let (color, color_full) = match rgba {
                Some(c) => (c, None),
                None => (parent.color, parent.color_full),
            };
            let current = s.paint_ref(pool);
            if current.color == color && current.color_full == color_full {
                return true;
            }
            let paint = s.paint_mut(pool);
            paint.color = color;
            paint.color_full = color_full;
            true
        }
        BackgroundColor => match rgba {
            Some(c) => {
                s.bg_is_current = false;
                set_paint!(s, pool, background_color, c)
            }
            None => {
                s.bg_is_current = true;
                true
            }
        },
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => {
            let get: fn(&PaintStyle) -> &[Option<Rgba8>; 4] = |p| &p.border_color;
            let set: fn(&mut PaintStyle) -> &mut [Option<Rgba8>; 4] = |p| &mut p.border_color;
            set_paint_at(s, pool, get, set, side_idx(prop), rgba)
        }
        OutlineColor => set(&mut s.paint_mut(pool).outline_color, rgba),
        TextDecorationColor => set(&mut s.paint_mut(pool).text_decoration_color, rgba),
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
            let get: fn(&PaintStyle) -> &[BorderStyle; 4] = |p| &p.border_style;
            let set: fn(&mut PaintStyle) -> &mut [BorderStyle; 4] = |p| &mut p.border_style;
            set_paint_at(s, pool, get, set, side_idx(prop), style)
        }
        OutlineStyle => {
            if style == BorderStyle::Hidden {
                false
            } else {
                set(
                    &mut s.paint_mut(pool).outline_style,
                    OutlineStyleValue::Style(style),
                )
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
        AlignContent => set(&mut s.rare_mut(pool).align_content, align),
        AlignItems => set(&mut s.rare_mut(pool).align_items, align),
        AlignSelf => set(&mut s.rare_mut(pool).align_self, align),
        JustifyContent => set(&mut s.rare_mut(pool).justify_content, align),
        JustifyItems => set(&mut s.rare_mut(pool).justify_items, align),
        JustifySelf => set(&mut s.rare_mut(pool).justify_self, align),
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
        TabSize => set(
            &mut s.rare_mut(pool).tab_size,
            TabSizeValue::Number(value.max(0.0)),
        ),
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
        Order => set(&mut s.rare_mut(pool).order, value),
        ColumnCount => {
            let Ok(count) = u16::try_from(value) else {
                return false;
            };
            set(&mut s.rare_mut(pool).column_count, count)
        }
        Orphans | Widows => {
            let Ok(count) = u8::try_from(value) else {
                return false;
            };
            if prop == Orphans {
                set(&mut s.rare_mut(pool).orphans, count)
            } else {
                set(&mut s.rare_mut(pool).widows, count)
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
            LetterSpacing => set(&mut s.rare_mut(pool).letter_spacing, LengthPct::Px(0.0)),
            WordSpacing => set(&mut s.rare_mut(pool).word_spacing, LengthPct::Px(0.0)),
            Content => apply_compiled_content(s, "normal", pool),
            _ => false,
        },
        Auto => match prop {
            ZIndex => set_rare!(s, pool, z_index, Option::None),
            ColumnCount => set(&mut s.rare_mut(pool).column_count, 0),
            ColumnWidth => set(&mut s.rare_mut(pool).column_width, Option::None),
            _ => set_length_auto(s, prop, LengthPctAuto::Auto, pool),
        },
        MinContent => set_length_auto(s, prop, LengthPctAuto::MinContent, pool),
        MaxContent => set_length_auto(s, prop, LengthPctAuto::MaxContent, pool),
        FitContent => set_length_auto(s, prop, LengthPctAuto::FitContent, pool),
        _ => false,
    }
}

#[inline(never)]
fn apply_compiled_length(
    s: &mut ApplyState,
    prop: PropertyId,
    length: LengthPct,
    ctx: &EvalContext,
    pool: &StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        FontSize => {
            let size = match length {
                LengthPct::Px(px) if px >= 0.0 => px,
                LengthPct::Pct(pct) if pct >= 0.0 => ctx.font_size * (pct / 100.0),
                LengthPct::Calc { px, pct } => (px + ctx.font_size * pct / 100.0).max(0.0),
                _ => return false,
            };
            if !size.is_finite() {
                return false;
            }
            s.box_style.font_size = size;
            s.box_style.flags &= !FLAG_FONT_SIZE_DEFAULT;
            return true;
        }
        LineHeight => {
            let px = match length {
                LengthPct::Px(px) => px,
                LengthPct::Pct(pct) => ctx.font_size * pct / 100.0,
                LengthPct::Calc { px, pct } => px + ctx.font_size * pct / 100.0,
                LengthPct::Expr(_) => return false,
            };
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
        VerticalAlign | TextDecorationThickness => true,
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
            let r = s.rare_mut(pool);
            r.text_indent = length;
            r.text_indent_flags = 0;
            true
        }
        BorderTopLeftRadius
        | BorderTopRightRadius
        | BorderBottomRightRadius
        | BorderBottomLeftRadius => {
            let get: fn(&PaintStyle) -> &[CornerRadius; 4] = |p| &p.border_radius;
            let set: fn(&mut PaintStyle) -> &mut [CornerRadius; 4] = |p| &mut p.border_radius;
            set_paint_at(s, pool, get, set, corner_idx(prop), corner(length))
        }
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => {
            set_border_width(&mut s.specified_border_w[side_idx(prop)], length)
        }
        OutlineWidth => set_border_width(&mut s.specified_outline_w, length),
        BorderSpacing => match length {
            LengthPct::Px(px) if px >= 0.0 => set(&mut s.rare_mut(pool).border_spacing, (px, px)),
            _ => false,
        },
        ColumnWidth => match length {
            LengthPct::Px(px) if px >= 0.0 => set(&mut s.rare_mut(pool).column_width, Some(px)),
            _ => false,
        },
        OutlineOffset => match length {
            LengthPct::Px(px) if px.is_finite() => set(&mut s.paint_mut(pool).outline_offset, px),
            _ => false,
        },
        TabSize => match length {
            LengthPct::Px(px) if px.is_finite() => set(
                &mut s.rare_mut(pool).tab_size,
                TabSizeValue::Length(px.max(0.0)),
            ),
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
fn css_wide_candidate(trimmed: &str) -> bool {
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
    if property_meta(prop).grammar == ValueGrammar::Ext {
        let value = pool.ext_value(b.ext, prop).cloned();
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
            s.specified_border_w[i] = if use_parent { b.border_width[i] } else { 3.0 };
        }
        OverflowX => s.box_style.overflow_x = b.overflow_x,
        OverflowY => s.box_style.overflow_y = b.overflow_y,
        FontSize => {
            s.box_style.font_size = b.font_size;
            s.box_style.flags =
                (s.box_style.flags & !FLAG_FONT_SIZE_DEFAULT) | (b.flags & FLAG_FONT_SIZE_DEFAULT);
        }
        LineHeight => s.box_style.line_height = b.line_height,
        FontFamily => {
            s.box_style.font_family = b.font_family;
            s.box_style.generic_family = b.generic_family;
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
        }
        TextWrapStyle => s.box_style.text_wrap = b.text_wrap,
        WordBreak => s.box_style.word_break = b.word_break,
        OverflowWrap => s.box_style.overflow_wrap = b.overflow_wrap,
        LineBreak => s.box_style.line_break = b.line_break,
        _ => copy_rare_or_paint(s, prop, r, p, pool, use_parent),
    }
}

macro_rules! copy_field_kind {
    (
        $prop:ident, $rare:ident, $paint:ident, $r:ident, $p:ident, $s:ident, $use_parent:ident;
        $($rare_prop:path => $rare_field:ident),+ $(,)? ;
        $($paint_prop:path => $paint_field:ident),+ $(,)?
    ) => {
        match $prop {
            PropertyId::Top | PropertyId::Right | PropertyId::Bottom | PropertyId::Left => {
                let i = side_idx($prop);
                $rare.inset[i] = $r.inset[i];
                1
            }
            $( $rare_prop => {
                $rare.$rare_field = $r.$rare_field;
                1
            }, )+
            PropertyId::TextIndent => {
                $rare.text_indent = $r.text_indent;
                $rare.text_indent_flags = $r.text_indent_flags;
                1
            }
            PropertyId::Color => {
                $paint.color = $p.color;
                $paint.color_full = $p.color_full;
                2
            }
            PropertyId::BackgroundColor => {
                $s.bg_is_current = false;
                $paint.background_color = $p.background_color;
                2
            }
            $( $paint_prop => {
                $paint.$paint_field = $p.$paint_field;
                2
            }, )+
            PropertyId::BorderTopColor
            | PropertyId::BorderRightColor
            | PropertyId::BorderBottomColor
            | PropertyId::BorderLeftColor => {
                let i = side_idx($prop);
                $paint.border_color[i] = $p.border_color[i];
                2
            }
            PropertyId::BorderTopStyle
            | PropertyId::BorderRightStyle
            | PropertyId::BorderBottomStyle
            | PropertyId::BorderLeftStyle => {
                let i = side_idx($prop);
                $paint.border_style[i] = $p.border_style[i];
                2
            }
            PropertyId::BorderTopLeftRadius
            | PropertyId::BorderTopRightRadius
            | PropertyId::BorderBottomRightRadius
            | PropertyId::BorderBottomLeftRadius => {
                let i = corner_idx($prop);
                $paint.border_radius[i] = $p.border_radius[i];
                2
            }
            PropertyId::OutlineWidth => {
                $s.specified_outline_w = if $use_parent { $p.outline_width } else { 3.0 };
                3
            }
            _ => 0,
        }
    };
}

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
    let mut rare = match s.cold.rare {
        Some(rare) => rare,
        None => *pool.rare_layout(s.box_style.rare_layout),
    };
    let mut paint = match s.cold.paint {
        Some(paint) => paint,
        None => *pool.paint(s.box_style.paint),
    };
    let kind = copy_field_kind!(
        prop, rare, paint, r, p, s, use_parent;
        PropertyId::MinWidth => min_width,
        PropertyId::MinHeight => min_height,
        PropertyId::MaxWidth => max_width,
        PropertyId::MaxHeight => max_height,
        PropertyId::AspectRatio => aspect_ratio,
        PropertyId::ZIndex => z_index,
        PropertyId::Order => order,
        PropertyId::FlexDirection => flex_direction,
        PropertyId::FlexWrap => flex_wrap,
        PropertyId::BoxOrient => box_orient_vertical,
        PropertyId::LineClamp => line_clamp,
        PropertyId::FlexGrow => flex_grow,
        PropertyId::FlexShrink => flex_shrink,
        PropertyId::FlexBasis => flex_basis,
        PropertyId::AlignItems => align_items,
        PropertyId::AlignSelf => align_self,
        PropertyId::AlignContent => align_content,
        PropertyId::JustifyContent => justify_content,
        PropertyId::JustifyItems => justify_items,
        PropertyId::JustifySelf => justify_self,
        PropertyId::RowGap => row_gap,
        PropertyId::ColumnGap => column_gap,
        PropertyId::TableLayout => table_layout,
        PropertyId::BorderCollapse => border_collapse,
        PropertyId::BorderSpacing => border_spacing,
        PropertyId::CaptionSide => caption_side,
        PropertyId::LetterSpacing => letter_spacing,
        PropertyId::WordSpacing => word_spacing,
        PropertyId::TabSize => tab_size,
        PropertyId::ListStyleType => list_style_type,
        PropertyId::ColumnCount => column_count,
        PropertyId::ColumnWidth => column_width,
        PropertyId::Orphans => orphans,
        PropertyId::Widows => widows,
        PropertyId::ContainerType => container_type,
        PropertyId::ContainerName => container_name,
        PropertyId::Content => content;
        PropertyId::Opacity => opacity,
        PropertyId::Visibility => visibility,
        PropertyId::MixBlendMode => mix_blend_mode,
        PropertyId::OutlineStyle => outline_style,
        PropertyId::OutlineColor => outline_color,
        PropertyId::OutlineOffset => outline_offset,
        PropertyId::TextDecorationLine => text_decoration_line,
        PropertyId::TextDecorationColor => text_decoration_color
    );
    match kind {
        1 => {
            s.cold.rare = Some(rare);
            s.cold.touched = true;
        }
        2 => {
            s.cold.paint = Some(paint);
            s.cold.touched = true;
        }
        3 => {}
        _ => copy_extras(s, prop, r, p, pool),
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
) {
    use PropertyId::*;
    let grid = pool.grid(r.grid);
    let fx = pool.effects(p.effects);
    match prop {
        GridTemplateColumns => s.grid_mut(pool).template_columns = grid.template_columns.clone(),
        GridTemplateRows => s.grid_mut(pool).template_rows = grid.template_rows.clone(),
        GridAutoColumns => s.grid_mut(pool).auto_columns = grid.auto_columns.clone(),
        GridAutoRows => s.grid_mut(pool).auto_rows = grid.auto_rows.clone(),
        GridAutoFlow => s.grid_mut(pool).auto_flow = grid.auto_flow,
        GridTemplateAreas => s.grid_mut(pool).areas = grid.areas.clone(),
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
    let compiled = compile_value(prop, v);
    if matches!(
        compiled,
        CompiledValue::Raw | CompiledValue::RawNoVar | CompiledValue::Wide(_)
    ) {
        return Some(false);
    }
    Some(apply_compiled(s, prop, compiled, env, pool))
}

fn apply_one(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    use PropertyId::*;
    if property_meta(prop).grammar == ValueGrammar::Ext {
        let Some(row) = ext::row(prop) else {
            return false;
        };
        let ext_ctx = ext::ExtCtx {
            eval: ctx,
            dark_mode: env.dark_mode,
            limits,
            writing_mode: s.box_style.writing_mode,
        };
        let Some(value) = ext::parse(row.syntax, v, pool, &ext_ctx) else {
            return false;
        };
        s.set_ext(prop, value, pool);
        return true;
    }
    if let Some(applied) = apply_keyword_via_compiled(s, prop, v, &env, pool) {
        return applied;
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
        Float => assign_some!(
            s.box_style.float,
            parse::parse_float(v, s.box_style.direction)
        ),
        Clear => assign_some!(
            s.box_style.clear,
            parse::parse_clear(v, s.box_style.direction)
        ),
        Width | Height | MarginTop | MarginRight | MarginBottom | MarginLeft | Top | Right
        | Bottom | Left | MinWidth | MinHeight | MaxWidth | MaxHeight | FlexBasis => {
            match parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                Some(value) => set_length_auto(s, prop, value, pool),
                None => false,
            }
        }
        BorderTopWidth | BorderRightWidth | BorderBottomWidth | BorderLeftWidth => {
            match parse::parse_border_width(v, ctx, limits) {
                Some(width) => {
                    s.specified_border_w[side_idx(prop)] = width;
                    true
                }
                None => false,
            }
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
        _ => apply_rare_or_paint(s, prop, v, ctx, env, limits, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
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
                if prop == FlexGrow {
                    rare.flex_grow = x;
                } else {
                    rare.flex_shrink = x;
                }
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
                if prop == RowGap {
                    rare.row_gap = gap;
                } else {
                    rare.column_gap = gap;
                }
                true
            }
            None => false,
        },
        _ => apply_cold_rare_or_paint(s, prop, v, ctx, env, limits, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_cold_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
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
        ListStyleType => assign_some!(
            s.rare_mut(pool).list_style_type,
            parse::parse_list_style_type(v)
        ),
        ColumnCount => apply_column_count(s, v, ctx, limits, pool),
        ColumnWidth => apply_column_width(s, v, ctx, limits, pool),
        Orphans | Widows => match parse_positive_count(v, ctx, limits, u8::MAX) {
            Some(count) => {
                let rare = s.rare_mut(pool);
                if prop == Orphans {
                    rare.orphans = count;
                } else {
                    rare.widows = count;
                }
                true
            }
            None => false,
        },
        _ => apply_paint(s, prop, v, ctx, env, limits, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        Color => {
            let parent = s.parent_paint(pool);
            let parent_color = parent.color;
            let parent_full = parent
                .color_full
                .unwrap_or_else(|| FullColor::from_rgba8(parent_color.0));
            match parse::resolve_full_color(
                v,
                env.dark_mode,
                parent_full,
                parent_color,
                ctx,
                limits,
            ) {
                Some((rgba, full)) => {
                    let paint = s.paint_mut(pool);
                    paint.color = rgba;
                    paint.color_full = full;
                    true
                }
                None => false,
            }
        }
        BackgroundColor => match parse::resolve_color_value(v, env.dark_mode, Rgba8::TRANSPARENT) {
            Some(opt) => {
                match opt {
                    Some(c) => {
                        s.bg_is_current = false;
                        s.paint_mut(pool).background_color = c;
                    }
                    None => s.bg_is_current = true,
                }
                true
            }
            None => false,
        },
        Opacity => assign_some!(s.paint_mut(pool).opacity, parse_opacity(v, ctx, limits)),
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor => {
            let i = side_idx(prop);
            apply_opt_color(&mut s.paint_mut(pool).border_color[i], v, env.dark_mode)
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
        OutlineWidth => assign_some!(
            s.specified_outline_w,
            parse::parse_border_width(v, ctx, limits)
        ),
        OutlineStyle => assign_some!(
            s.paint_mut(pool).outline_style,
            parse::parse_outline_style(v)
        ),
        OutlineColor => apply_opt_color(&mut s.paint_mut(pool).outline_color, v, env.dark_mode),
        OutlineOffset => assign_some!(
            s.paint_mut(pool).outline_offset,
            parse::parse_px(v, ctx, limits)
        ),
        TextDecorationLine => assign_some!(
            s.paint_mut(pool).text_decoration_line,
            parse::parse_text_decoration_line(v)
        ),
        TextDecorationColor => apply_opt_color(
            &mut s.paint_mut(pool).text_decoration_color,
            v,
            env.dark_mode,
        ),

        TextDecorationThickness => {
            crate::ascii::eq_ci(v.trim_ascii(), "from-font")
                || parse::parse_length_pct_auto(v, ctx, limits, pool, prop).is_some()
        }

        _ => apply_extras(s, prop, v, ctx, env, limits, pool),
    }
}

#[cold]
#[inline(never)]
fn apply_extras(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> bool {
    use PropertyId::*;
    match prop {
        Content => {
            if !parse::is_valid_content(v, ctx, limits) {
                return false;
            }
            apply_compiled_content(s, v.trim_ascii(), pool)
        }
        GridTemplateColumns | GridTemplateRows => match grid::parse_track_list(v, ctx, limits) {
            Some(tracks) => {
                let grid = s.grid_mut(pool);
                if prop == GridTemplateColumns {
                    grid.template_columns = tracks;
                } else {
                    grid.template_rows = tracks;
                }
                true
            }
            None => false,
        },
        GridAutoColumns | GridAutoRows => match parse_auto_tracks(v, ctx, limits) {
            Some(tracks) => {
                let grid = s.grid_mut(pool);
                if prop == GridAutoColumns {
                    grid.auto_columns = tracks;
                } else {
                    grid.auto_rows = tracks;
                }
                true
            }
            None => false,
        },
        GridTemplateAreas => {
            assign_some!(s.grid_mut(pool).areas, grid::parse_grid_template_areas(v))
        }
        GridRowStart | GridRowEnd | GridColumnStart | GridColumnEnd => {
            set_grid_line(s, pool, prop, v, ctx, limits)
        }
        BoxShadow => assign_some!(
            s.effects_mut(pool).box_shadows,
            parse_box_shadows(v, ctx, env.dark_mode, limits)
        ),
        TextShadow => assign_some!(
            s.effects_mut(pool).text_shadows,
            parse_text_shadows(v, ctx, env.dark_mode, limits)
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
            s.effects_mut(pool).transforms = ops.into_vec();
            true
        }
        Filter => assign_some!(
            s.effects_mut(pool).filters,
            parse_filter_list(v, ctx, env.dark_mode, limits)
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
                    parse_background_images(v, ctx, env.dark_mode, limits)
                )
            }
        }
        ClipPath => match parse_clip_path(v, ctx, limits, pool) {
            Some(ClipPathSpec::None) => clear_effects(
                s,
                pool,
                |fx| fx.clip_path.is_none(),
                |fx| fx.clip_path = None,
            ),
            Some(x) => {
                s.effects_mut(pool).clip_path = Some(x);
                true
            }
            None => false,
        },
        _ => false,
    }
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

#[inline(never)]
fn apply_opt_color(slot: &mut Option<Rgba8>, v: &str, dark_mode: bool) -> bool {
    match parse::resolve_color_value(v, dark_mode, Rgba8::BLACK) {
        Some(opt) => {
            *slot = opt;
            true
        }
        None => false,
    }
}

/// Side index (0 top, 1 right, 2 bottom, 3 left) for a four-side property group.
/// Callers match the same groups, so the fallback arm is never reached.
fn side_idx(prop: PropertyId) -> usize {
    use PropertyId::*;
    match prop {
        PaddingTop | Top | BorderTopColor | BorderTopStyle | BorderTopWidth | MarginTop => 0,
        PaddingRight | Right | BorderRightColor | BorderRightStyle | BorderRightWidth
        | MarginRight => 1,
        PaddingBottom | Bottom | BorderBottomColor | BorderBottomStyle | BorderBottomWidth
        | MarginBottom => 2,
        PaddingLeft | Left | BorderLeftColor | BorderLeftStyle | BorderLeftWidth | MarginLeft => 3,
        _ => 0,
    }
}

/// Corner index (0 top-left, 1 top-right, 2 bottom-right, 3 bottom-left).
fn corner_idx(prop: PropertyId) -> usize {
    use PropertyId::*;
    match prop {
        BorderTopLeftRadius => 0,
        BorderTopRightRadius => 1,
        BorderBottomRightRadius => 2,
        BorderBottomLeftRadius => 3,
        _ => 0,
    }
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

fn parse_positive_count(v: &str, ctx: &EvalContext, limits: &StyleLimits, max: u8) -> Option<u8> {
    let trimmed = v.trim_ascii();
    if !trimmed.contains('(') {
        let n = trimmed.parse::<u32>().ok()?;
        return (1..=u32::from(max)).contains(&n).then_some(n as u8);
    }
    let num = crate::values::calc::eval_number(trimmed, ctx, limits)?;
    let hi = f64::from(max);
    let clamped = crate::ascii::clamp_f64(num, 1.0, hi);
    Some(crate::ascii::clamp_f64((clamped + 0.5).floor(), 1.0, hi) as u8)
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

fn parse_column_count(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<u16> {
    let t = v.trim_ascii();
    if crate::ascii::eq_ci(t, "auto") {
        return Some(0);
    }
    let max = u16::MAX;
    let n = if !t.contains('(') {
        t.parse::<u32>()
            .ok()
            .filter(|n| (1..=u32::from(max)).contains(n))
    } else {
        crate::values::calc::eval_number(t, ctx, limits).map(|num| {
            let clamped = num.clamp(1.0, f64::from(max));
            (clamped + 0.5).floor().clamp(1.0, f64::from(max)) as u32
        })
    };
    n.and_then(|n| u16::try_from(n).ok())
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

fn rejects_percent(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::BorderTopWidth
            | PropertyId::BorderRightWidth
            | PropertyId::BorderBottomWidth
            | PropertyId::BorderLeftWidth
            | PropertyId::OutlineWidth
            | PropertyId::BorderSpacing
            | PropertyId::ColumnWidth
            | PropertyId::OutlineOffset
    )
}
const LONGHAND_ACCEPT_POOL_REUSE: u32 = 32;

static LONGHAND_ACCEPT_POOL: Mutex<Option<(StylePool, u32)>> = Mutex::new(None);

fn accept_strip_func<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let rest = s.strip_suffix(')')?;
    let (head, body) = rest.split_once('(')?;
    crate::ascii::eq_ci(head, name).then_some(body.trim_ascii())
}

fn accept_length_pct(
    prop: PropertyId,
    trimmed: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> bool {
    let text = trimmed.trim_ascii();
    if text
        .as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"anchor"))
    {
        return accept_with_pool(prop, trimmed, ctx, limits);
    }
    let is_math = text.contains('(');
    let negative_ok = parse::allows_negative_length(prop);
    let Some(calc) = crate::values::calc::parse_length_or_pct_tree_with(
        text,
        ctx,
        limits,
        AnchorFunctions::default(),
    ) else {
        return false;
    };
    match calc {
        CalcLength::Px(px) => px.is_finite() && (px >= 0.0 || negative_ok || is_math),
        CalcLength::Pct(pct) => pct.is_finite() && (pct >= 0.0 || negative_ok || is_math),
        CalcLength::Calc { px, pct } => px.is_finite() && pct.is_finite(),
        CalcLength::Expr(_) => true,
    }
}

fn accept_length_pct_auto(
    prop: PropertyId,
    trimmed: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> bool {
    let text = trimmed.trim_ascii();
    let keyword = crate::ascii::eq_ci_any(
        text,
        &[
            "auto",
            "none",
            "min-content",
            "max-content",
            "fit-content",
            "stretch",
            "content",
        ],
    );
    if keyword || accept_strip_func(text, "fit-content").is_some() {
        return accept_with_pool(prop, trimmed, ctx, limits);
    }
    accept_length_pct(prop, text, ctx, limits)
}

fn accepts_keyword(
    prop: PropertyId,
    trimmed: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> bool {
    use PropertyId::*;
    match prop {
        BoxOrient => parse::parse_box_orient(trimmed).is_some(),
        AlignContent | AlignItems | AlignSelf | JustifyContent | JustifyItems | JustifySelf => {
            parse::parse_align_for(prop, trimmed).is_some()
        }
        Clear => parse::parse_clear(trimmed, crate::computed::Direction::Ltr).is_some(),
        ColorScheme => parse::parse_color_scheme(trimmed).is_some(),
        Display => parse::parse_display(trimmed).is_some(),
        FlexWrap => parse::parse_flex_wrap(trimmed).is_some(),
        Float => parse::parse_float(trimmed, crate::computed::Direction::Ltr).is_some(),
        FontStyle => parse::parse_font_style_ctx(trimmed, ctx, limits).is_some(),
        ListStyleType => parse::parse_list_style_type(trimmed).is_some(),
        OutlineStyle => parse::parse_outline_style(trimmed).is_some(),
        TextAlign => {
            parse::is_internal_center(trimmed) || parse::parse_text_align(trimmed).is_some()
        }
        TextDecorationLine => parse::parse_text_decoration_line(trimmed).is_some(),
        TextWrapMode => parse::parse_text_wrap_mode(trimmed).is_some(),
        WhiteSpaceCollapse => parse::parse_white_space_collapse(trimmed).is_some(),
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn accept_with_pool(
    physical: PropertyId,
    trimmed: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> bool {
    let mut guard = LONGHAND_ACCEPT_POOL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (pool, uses) = guard.get_or_insert_with(|| (StylePool::new(), 0));
    *uses = uses.wrapping_add(1);
    if *uses > LONGHAND_ACCEPT_POOL_REUSE {
        *pool = StylePool::new();
        *uses = 0;
    }
    match physical {
        PropertyId::ClipPath => return parse_clip_path(trimmed, ctx, limits, pool).is_some(),
        PropertyId::BorderTopLeftRadius
        | PropertyId::BorderTopRightRadius
        | PropertyId::BorderBottomRightRadius
        | PropertyId::BorderBottomLeftRadius => {
            return parse::parse_corner_radius(trimmed, ctx, limits, pool, physical).is_some()
        }
        PropertyId::TextIndent => {
            return parse::parse_text_indent(trimmed, ctx, limits, pool).is_some()
        }
        _ => {}
    }
    match property_meta(physical).grammar {
        ValueGrammar::Ext => {
            let Some(row) = ext::row(physical) else {
                return false;
            };
            let ext_ctx = ext::ExtCtx {
                eval: ctx,
                dark_mode: false,
                limits,
                writing_mode: crate::computed::WritingMode::HorizontalTb,
            };
            ext::parse(row.syntax, trimmed, pool, &ext_ctx).is_some()
        }
        ValueGrammar::LengthPct => {
            parse::parse_length_pct(trimmed, ctx, limits, pool, physical).is_some()
        }
        ValueGrammar::LengthPctAuto => {
            parse::parse_length_pct_auto(trimmed, ctx, limits, pool, physical).is_some()
        }
        _ => false,
    }
}

#[inline(never)]
fn longhand_accept_raw(physical: PropertyId, trimmed: &str, limits: &StyleLimits) -> bool {
    use PropertyId::*;
    let ctx = EvalContext::default();
    match property_meta(physical).grammar {
        ValueGrammar::Keyword => accepts_keyword(physical, trimmed, &ctx, limits),
        ValueGrammar::Color => match physical {
            Color => parse::resolve_full_color(
                trimmed,
                false,
                FullColor::from_rgba8(Rgba8::BLACK.0),
                Rgba8::BLACK,
                &ctx,
                limits,
            )
            .is_some(),
            BackgroundColor => {
                parse::resolve_color_value(trimmed, false, Rgba8::TRANSPARENT).is_some()
            }
            BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor
            | OutlineColor | TextDecorationColor => {
                parse::resolve_color_value(trimmed, false, Rgba8::BLACK).is_some()
            }
            _ => false,
        },
        ValueGrammar::LengthPct => match physical {
            BorderTopLeftRadius
            | BorderTopRightRadius
            | BorderBottomRightRadius
            | BorderBottomLeftRadius
            | TextIndent => accept_with_pool(physical, trimmed, &ctx, limits),
            BorderSpacing => parse_border_spacing(trimmed, &ctx, limits).is_some(),
            ColumnWidth => {
                crate::ascii::eq_ci(trimmed, "auto")
                    || parse::parse_px_non_neg(trimmed, &ctx, limits).is_some()
            }
            OutlineOffset => parse::parse_px(trimmed, &ctx, limits).is_some(),
            LetterSpacing | WordSpacing | RowGap | ColumnGap => {
                crate::ascii::eq_ci(trimmed, "normal")
                    || accept_length_pct(physical, trimmed, &ctx, limits)
            }
            _ => accept_length_pct(physical, trimmed, &ctx, limits),
        },
        ValueGrammar::LengthPctAuto => match physical {
            Width | Height | MarginTop | MarginRight | MarginBottom | MarginLeft | Top | Right
            | Bottom | Left | MinWidth | MinHeight | MaxWidth | MaxHeight | FlexBasis => {
                accept_length_pct_auto(physical, trimmed, &ctx, limits)
            }
            _ => false,
        },
        ValueGrammar::Number => match physical {
            FlexGrow | FlexShrink => parse::parse_number(trimmed, &ctx, limits)
                .is_some_and(|value| value >= 0.0 && value.is_finite()),
            Opacity => parse_opacity(trimmed, &ctx, limits).is_some(),
            TabSize => parse::parse_tab_size(trimmed, &ctx, limits).is_some(),
            _ => false,
        },
        ValueGrammar::Integer => match physical {
            LineClamp => parse::parse_line_clamp(trimmed, &ctx, limits).is_some(),
            ColumnCount => parse_column_count(trimmed, &ctx, limits).is_some(),
            Order => parse::parse_integer(trimmed, &ctx, limits).is_some(),
            Orphans | Widows => parse_positive_count(trimmed, &ctx, limits, u8::MAX).is_some(),
            _ => false,
        },
        ValueGrammar::BorderWidth => parse::parse_border_width(trimmed, &ctx, limits).is_some(),
        ValueGrammar::Shadow => match physical {
            BoxShadow => parse_box_shadows(trimmed, &ctx, false, limits).is_some(),
            TextShadow => parse_text_shadows(trimmed, &ctx, false, limits).is_some(),
            _ => false,
        },
        ValueGrammar::AspectRatio => parse::parse_aspect_ratio(trimmed, &ctx, limits).is_some(),
        ValueGrammar::FontSize => parse::parse_font_size(trimmed, 16.0, &ctx, limits).is_some(),
        ValueGrammar::FontWeight => {
            parse::parse_font_weight_ctx(trimmed, 400.0, &ctx, limits).is_some()
        }
        ValueGrammar::LineHeight => parse::parse_line_height(trimmed, 16.0, &ctx, limits).is_some(),
        ValueGrammar::FontFamily => parse::parse_font_family(trimmed).is_some(),
        ValueGrammar::ZIndex => {
            crate::ascii::eq_ci(trimmed, "auto")
                || parse::parse_integer(trimmed, &ctx, limits).is_some()
        }
        ValueGrammar::Raw => match physical {
            ClipPath => accept_with_pool(physical, trimmed, &ctx, limits),
            BackgroundImage => {
                crate::ascii::eq_ci(trimmed, "none")
                    || parse_background_images(trimmed, &ctx, false, limits).is_some()
            }
            ContainerName => parse::parse_container_name(trimmed).is_some(),
            ContainerType => parse::parse_container_type(trimmed).is_some(),
            Content => parse::is_valid_content(trimmed, &ctx, limits),
            Filter => {
                crate::ascii::eq_ci(trimmed, "none")
                    || parse_filter_list(trimmed, &ctx, false, limits).is_some()
            }
            GridAutoColumns | GridAutoRows => parse_auto_tracks(trimmed, &ctx, limits).is_some(),
            GridColumnEnd | GridColumnStart | GridRowEnd | GridRowStart => {
                grid::parse_grid_line_with(trimmed, &ctx, limits).is_some()
            }
            GridTemplateAreas => grid::parse_grid_template_areas(trimmed).is_some(),
            GridTemplateColumns | GridTemplateRows => {
                grid::parse_track_list(trimmed, &ctx, limits).is_some()
            }
            Transform => parse_transform_list(trimmed, &ctx, limits).is_some(),
            _ => false,
        },
        ValueGrammar::Ext => accept_with_pool(physical, trimmed, &ctx, limits),
        ValueGrammar::Pending => false,
    }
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
    let compiled = crate::cascade::rule_index::compile_value(physical, trimmed);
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
    use crate::computed::{ClearSide, Direction, TextWrapStyle};
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    use crate::selectors::Specificity;

    fn style(css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.append_child(root, node);
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        let id = styles.style_for(node.as_usize());
        let boxed = *styles.pool.get(id);
        (styles, id, boxed)
    }

    fn custom_prop<'a>(styles: &'a DocumentStyles, id: StyleId, name: &str) -> Option<&'a str> {
        let atom = styles.pool.lookup_atom(name)?;
        let custom = styles.pool.get(id).custom_props;
        styles.pool.get_custom_prop(custom, atom)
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
        assert!((b.line_height_px().unwrap_or_default() - 20.0).abs() < 1e-3);
        assert_eq!(styles.pool.inherit_from(id).line_height, b.line_height);
        let css = "div { --lh: calc(1.25/.875); line-height: var(--lh); }";
        assert_eq!(style(css).2.line_height, b.line_height);
        let css = "div { font-size: 14px; line-height: calc(10px + 5%); }";
        let px = LineHeightValue::Px(10.0 + 14.0 * 5.0 / 100.0);
        assert_eq!(style(css).2.line_height, px);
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
    fn webkit_box_line_clamp_and_orient() {
        let flow =
            style("div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2 }")
                .2;
        assert_eq!(flow.display, DisplayMode::FlowRoot);
        let inline = style(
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
        assert_eq!(paint.color, Rgba8::rgba(245, 245, 245, 255));
        assert_eq!(paint.background_color, Rgba8::rgba(107, 107, 107, 255));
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
            styles.pool.paint(b.paint).color,
            Rgba8::rgba(245, 245, 245, 255)
        );
        let media = DefaultMediaEnv {
            dark: true,
            ..Default::default()
        };
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let b = *styles.pool.get(styles.style_for(button.as_usize()));
        assert_eq!(styles.pool.paint(b.paint).color, Rgba8::BLACK);
    }

    #[test]
    fn logical_float_and_clear_follow_direction() {
        let css = "div { float: inline-start; clear: inline-end; }";
        let b = style(css).2;
        assert_eq!((b.float, b.clear), (FloatSide::Left, ClearSide::Right));
        let css = "div { direction: rtl; float: inline-end; clear: inline-start; }";
        let b = style(css).2;
        assert_eq!(b.direction, Direction::Rtl);
        assert_eq!((b.float, b.clear), (FloatSide::Left, ClearSide::Right));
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
            ["Arial".to_owned()].as_slice()
        );
        assert_eq!(g.font_family, FontFamilyId(0));
        assert_eq!(g.generic_family, GenericFamily::Monospace);
    }

    #[test]
    fn font_family_cache_is_bounded() {
        let mut pool = StylePool::new();
        let mut cold = ColdApplyState::default();
        let mut state = ApplyState::new(StyleId::INITIAL, false, &pool, &mut cold);
        for index in 0..40 {
            apply_font_family(&mut state, &format!("Font{index}"), &mut pool);
        }
        assert_eq!(state.cold.font_families.len(), FONT_FAMILY_CACHE_MAX);
        let last = pool.font_families(state.box_style.font_family);
        assert_eq!(last, ["Font39".to_owned()].as_slice());
    }

    fn indexed(arena: &mut String, property: PropertyId, value: &str) -> IndexedDecl {
        IndexedDecl {
            property,
            custom_id: 7,
            value: push_text(arena, value).expect("arena has room"),
            important: false,
            pending_shorthand: None,
            compiled: CompiledValue::Raw,
        }
    }

    fn winner(src: u32, property: PropertyId) -> WinnerEntry {
        WinnerEntry {
            key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
            compiled: CompiledValue::Raw,
            src,
            property,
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
        assert_eq!(styles.pool.paint(b.paint).color, Rgba8::BLACK);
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
    fn revert_important_and_layer_rollbacks_are_iterative() {
        let (styles, _, b) = style("div { color: red; color: revert !important }");
        assert_eq!(styles.pool.paint(b.paint).color, Rgba8::BLACK);
        let red = Rgba8::rgba(255, 0, 0, 255);
        let css = "@layer a { div { color: red } } @layer b { div { color: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(styles.pool.paint(b.paint).color, red);
        let css = "@layer a { div { color: red } } @layer b { div { color: blue } }";
        let (styles, _, b) = style(css);
        assert_eq!(
            styles.pool.paint(b.paint).color,
            Rgba8::rgba(0, 0, 255, 255)
        );
        let css = "@layer a { div { color: red } } @layer b { div { color: 123bad } } \
                   @layer c { div { color: blue; color: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(styles.pool.paint(b.paint).color, red);
        let css = "@layer a { div { --x: red } } @layer b { div { --x: revert-layer } } \
                   div { color: var(--x) }";
        let (styles, _, b) = style(css);
        assert_eq!(styles.pool.paint(b.paint).color, red);
        let mut deep = String::from("@layer l0 { div { color: red } }");
        for i in 1..300 {
            deep.push_str(&format!("@layer l{i} {{ div {{ color: revert-layer }} }}"));
        }
        let (styles, _, b) = style(&deep);
        assert_eq!(styles.pool.paint(b.paint).color, red);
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
    fn custom_property_doubling_stops_at_element_budget() {
        let base = "x".repeat(100);
        let mut css = format!("div {{ --p0: {base};");
        for index in 1..=16 {
            css.push_str(&format!(
                "--p{index}: var(--p{}) var(--p{});",
                index - 1,
                index - 1
            ));
        }
        css.push('}');
        let (styles, id, _) = style(&css);
        assert_eq!(
            custom_prop(&styles, id, "--p12").map(str::len),
            Some(413_695)
        );
        assert!(custom_prop(&styles, id, "--p13").is_none());
        assert!(custom_prop(&styles, id, "--p16").is_none());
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
            styles.pool.paint(boxed.paint).color,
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
            styles.pool.paint(b.paint).color,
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
        assert!(longhand_accepts(
            PropertyId::TabSize,
            "calc(10px + 0.5em)",
            &limits
        ));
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
    fn sort_winners_is_stable_for_small_and_large_slices() {
        for len in [2usize, 24, 25, 40] {
            let mut winners: Vec<WinnerEntry> = (0..len as u32)
                .map(|i| WinnerEntry {
                    key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, i % 3),
                    compiled: CompiledValue::Raw,
                    src: i,
                    property: PropertyId::Color,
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

    #[test]
    fn revert_and_revert_layer_use_lazy_ceilings() {
        let (styles, _, b) = style("div { color: red; color: revert }");
        assert_eq!(styles.pool.paint(b.paint).color, Rgba8::BLACK);
        let red = Rgba8::rgba(255, 0, 0, 255);
        let css = "@layer a { div { color: red; width: 10px } } \
                   @layer b { div { color: revert-layer; width: revert-layer } }";
        let (styles, _, b) = style(css);
        assert_eq!(styles.pool.paint(b.paint).color, red);
        assert_eq!(b.width, LengthPctAuto::Px(10.0));
        let (styles, _, b) = style("div { color: blue; color: revert }");
        assert_eq!(styles.pool.paint(b.paint).color, Rgba8::BLACK);
    }
}

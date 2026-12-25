// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-generic cascade declaration application and value resolution.

mod parse;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::AtomId;
use crate::cascade::rule_index::{contains_substitution, CascadeKey, CompiledValue, CustomNames};
use crate::cascade::rule_index::IndexedDecl;
use crate::computed::bg_filters::{
    parse_background_images, parse_clip_path, parse_filter_list, ClipPathSpec,
};
use crate::computed::grid::{self, GridLine, GridStyle, GridTrackList, TrackListItem, TrackSize};
use crate::computed::shadows_transforms::{parse_box_shadows, parse_text_shadows, parse_transform_list};
use crate::computed::{
    AlignValue, BorderStyle, ComputedBox, CssomExtra, CustomPropsId, DisplayMode, EffectsStyle,
    EffectsStyleId, FlexDirection, FloatSide, FontFamilyId, GenericFamily, GridStyleId, LengthPct,
    LengthPctAuto, LineHeightValue, OverflowMode, PaintStyle, PositionKind, RareLayout, Rgba8,
    StyleId, StylePool, TextAlign as TextAlignValue, TextWrapMode as TextWrapModeValue,
    WhiteSpaceCollapse as WhiteSpaceCollapseValue, WhiteSpaceMode, COLOR_SCHEME_DARK,
    COLOR_SCHEME_LIGHT, FLAG_COLOR_SCHEME_MASK, FLAG_COLOR_SCHEME_SHIFT, FLAG_FONT_SIZE_DEFAULT,
    FLAG_WEBKIT_BOX, FLAG_WS_COLLAPSE_MASK, FLAG_WS_COLLAPSE_SHIFT, FLAG_WS_NOWRAP,
};
use crate::cssom::{PropertyRegistration, PropertyRegistry};
use crate::limits::StyleLimits;
use crate::properties::{
    expand_shorthand, parse_css_wide, property_meta, resolve_logical_property, CssWideKeyword,
    ExpandedDecl, PropertyId, ShorthandId,
};
use crate::values::var::{substitute_vars_into, try_borrow_simple_var};
use crate::values::{parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Concrete media and font metrics extracted once per cascade pass.
#[derive(Clone, Copy, Debug)]
pub struct ResolveEnv {
    pub viewport_width: f32,
    pub viewport_height: f32,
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
    cssom_extra: Option<CssomExtra>,
    touched: bool,
    var_buf: String,
    font_families: FxHashMap<String, (FontFamilyId, GenericFamily)>,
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
        self.cssom_extra = None;
        self.touched = false;
    }

    pub(crate) fn is_touched(&self) -> bool {
        self.touched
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
}

impl<'s> ApplyState<'s> {
    fn new(
        parent: StyleId,
        parent_flex_grid: bool,
        pool: &StylePool,
        cold: &'s mut ColdApplyState,
    ) -> Self {
        let box_style = pool.inherit_from(parent);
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
        }
    }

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

    fn effects_ref<'a>(&'a self, pool: &'a StylePool) -> &'a EffectsStyle {
        match self.cold.effects.as_ref() {
            Some(effects) => effects,
            None => pool.effects(self.paint_ref(pool).effects),
        }
    }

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

    fn grid_mut(&mut self, pool: &StylePool) -> &mut GridStyle {
        let id = self.rare_grid_id(pool);
        self.cold_mut()
            .grid
            .get_or_insert_with(|| pool.grid(id).clone())
    }

    fn effects_mut(&mut self, pool: &StylePool) -> &mut EffectsStyle {
        let id = self.paint_effects_id(pool);
        self.cold_mut()
            .effects
            .get_or_insert_with(|| pool.effects(id).clone())
    }

    fn cssom_extra_mut(&mut self, pool: &StylePool) -> &mut CssomExtra {
        let id = self.box_style.cssom_extra;
        self.cold_mut()
            .cssom_extra
            .get_or_insert_with(|| pool.cssom_extra(id).clone())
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

    #[cold]
    #[inline(never)]
    fn rollback_target<'a>(
        &self,
        entry: &WinnerEntry,
        earlier: WinnerSet<'_, 'a>,
        wide: CssWideKeyword,
        limits: &StyleLimits,
        pool: &StylePool,
        scratch: &mut ApplyScratch<'a>,
    ) -> Option<usize> {
        let physical = resolve_logical_property(
            entry.property,
            self.box_style.writing_mode,
            self.box_style.direction,
        );
        let ceiling = rollback_ceiling(entry.key, wide);
        for (candidate_idx, candidate) in earlier.entries.iter().enumerate().rev() {
            let below = (candidate.key.origin_band(), candidate.key.layer_key()) < ceiling;
            if !below {
                continue;
            }
            let target = resolve_logical_property(
                candidate.property,
                self.box_style.writing_mode,
                self.box_style.direction,
            );
            if target != physical {
                continue;
            }
            let Some(decl) = earlier.sources.decl(*candidate) else {
                continue;
            };
            if resolve_winner_value(&decl, self, limits, pool, scratch).is_none() {
                continue;
            }
            return Some(candidate_idx);
        }
        None
    }

    fn eval_ctx(&self, font_size: f32, env: ResolveEnv) -> EvalContext {
        EvalContext {
            font_size,
            root_font_size: env.root_font_size,
            viewport_width: env.viewport_width,
            viewport_height: env.viewport_height,
            line_height: self.box_style.line_height_px().unwrap_or(font_size * 1.2),
            ch_ratio: env.ch_ratio,
            ex_ratio: env.ex_ratio,
            ic_ratio: env.ic_ratio,
            cap_ratio: env.cap_ratio,
        }
    }

    fn pair_overflow_axes(&mut self) {
        let (ox, oy) = (self.box_style.overflow_x, self.box_style.overflow_y);
        let pairs = |m: OverflowMode| {
            matches!(
                m,
                OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
            )
        };
        let ox_pairs = pairs(ox);
        let oy_pairs = pairs(oy);
        if ox == OverflowMode::Visible && oy_pairs {
            self.box_style.overflow_x = OverflowMode::Auto;
        }
        if oy == OverflowMode::Visible && ox_pairs {
            self.box_style.overflow_y = OverflowMode::Auto;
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
        let extra = self.cold.cssom_extra.take();
        if let Some(extra) = extra {
            self.box_style.cssom_extra = pool.intern_cssom_extra(extra);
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
                let outline_none =
                    matches!(paint.outline_style, BorderStyle::None | BorderStyle::Hidden);
                (border_none, outline_none, paint.outline_width)
            };
            for (side, &is_none) in border_none.iter().enumerate() {
                self.box_style.border_width[side] = if is_none {
                    0.0
                } else {
                    snap_border_width(self.specified_border_w[side])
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
            self.paint_mut(pool).background_color = color;
        }
        if self.cold.is_touched() {
            self.intern_cold_tail(pool);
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

#[allow(clippy::too_many_arguments)]
fn apply_with_state<'a>(
    state: &mut ApplyState,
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
        winners.sort_by_key(|w| w.key);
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
    for (idx, entry) in set.entries.iter().enumerate() {
        if entry.property == PropertyId::Custom || is_early_prop(entry.property) {
            continue;
        }
        let cursor = WinnerCursor { set, idx };
        apply_winner(state, entry, cursor, env, limits, pool, scratch);
    }
    state.finish(pool)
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

#[inline(never)]
fn apply_resolved(
    state: &mut ApplyState,
    physical: PropertyId,
    resolved: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) {
    apply_one(state, physical, resolved, ctx, env, limits, pool);
}

fn expand_pending(
    raw: &str,
    shorthand: ShorthandId,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
    scratch: &mut String,
) -> Option<Vec<ExpandedDecl>> {
    let substituted = resolve_var_or_unset(raw, custom_id, limits, pool, scratch)?;
    expand_shorthand(shorthand, substituted, limits)
}

fn pending_expansion<'a, 'c>(
    decl: &WinnerDecl<'a>,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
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

enum ResolvedValue<'a> {
    Borrowed(&'a str),
    Inline([u8; 64], u8),
    Owned(String),
}

impl ResolvedValue<'_> {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Inline(buf, len) => {
                let slice = buf.get(..usize::from(*len)).unwrap_or(&[]);
                std::str::from_utf8(slice).unwrap_or("")
            }
            Self::Owned(s) => s.as_str(),
        }
    }
}

impl std::ops::Deref for ResolvedValue<'_> {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

fn copy_or_own_str<'a>(value: &str) -> ResolvedValue<'a> {
    let bytes = value.as_bytes();
    if bytes.len() <= 64 {
        let mut buf = [0u8; 64];
        buf[..bytes.len()].copy_from_slice(bytes);
        return ResolvedValue::Inline(buf, bytes.len() as u8);
    }
    ResolvedValue::Owned(value.to_owned())
}

fn copy_or_scratch<'v>(value: &str, scratch: &'v mut String) -> ResolvedValue<'v> {
    if value.len() <= 64 {
        return copy_or_own_str(value);
    }
    scratch.clear();
    scratch.push_str(value);
    ResolvedValue::Borrowed(scratch.as_str())
}

fn resolve_winner_value<'v, 'a: 'v>(
    decl: &WinnerDecl<'a>,
    state: &ApplyState,
    limits: &StyleLimits,
    pool: &StylePool,
    scratch: &'v mut ApplyScratch<'a>,
) -> Option<ResolvedValue<'v>> {
    if decl.pending_shorthand.is_none() && matches!(decl.compiled, CompiledValue::RawNoVar) {
        return Some(ResolvedValue::Borrowed(decl.value));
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
            return Some(copy_or_scratch(borrowed, buf));
        }
    }
    if decl.pending_shorthand.is_some() {
        let entry = pending_expansion(decl, custom_id, limits, pool, cache, buf)?;
        let resolved = resolve_var_or_unset(&entry.value, custom_id, limits, pool, buf)?;
        return Some(ResolvedValue::Borrowed(resolved));
    }
    let resolved = resolve_var_or_unset(decl.value, custom_id, limits, pool, buf)?;
    Some(ResolvedValue::Borrowed(resolved))
}

fn rollback_ceiling(key: CascadeKey, wide: CssWideKeyword) -> (u8, u16) {
    if wide == CssWideKeyword::RevertLayer {
        return (key.origin_band(), key.layer_key());
    }
    let band = match key.origin_band() {
        3 => 2,
        5 => 4,
        other => other,
    };
    (band, 0)
}

#[derive(Clone, Copy)]
struct WinnerCursor<'w, 'a> {
    set: WinnerSet<'w, 'a>,
    idx: usize,
}

fn apply_winner<'a>(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    cursor: WinnerCursor<'_, 'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) {
    let compiled = entry.compiled;
    // A pending shorthand always compiles to Raw, so it never takes this path.
    let skip_fast = matches!(compiled, CompiledValue::Raw | CompiledValue::RawNoVar);
    if !skip_fast {
        if let CompiledValue::Wide(wide) = compiled {
            if let Some(target) =
                apply_wide_or_rollback(state, entry, cursor, wide, limits, pool, scratch)
            {
                apply_winner_indexed(state, cursor, target, env, limits, pool, scratch);
            }
            return;
        }
        let physical = resolve_logical_property(
            entry.property,
            state.box_style.writing_mode,
            state.box_style.direction,
        );
        if apply_compiled(state, physical, compiled, env, pool) {
            return;
        }
    }
    apply_winner_slow(state, entry, cursor, env, limits, pool, scratch);
}

fn apply_winner_indexed<'a>(
    state: &mut ApplyState,
    cursor: WinnerCursor<'_, 'a>,
    idx: usize,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) {
    if let Some(entry) = cursor.set.entries.get(idx) {
        let next = WinnerCursor { idx, ..cursor };
        apply_winner(state, entry, next, env, limits, pool, scratch);
    }
}

#[cold]
#[inline(never)]
fn apply_winner_slow<'a>(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    cursor: WinnerCursor<'_, 'a>,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) {
    let Some(decl) = cursor.set.sources.decl(*entry) else {
        return;
    };
    let physical = resolve_logical_property(
        decl.property,
        state.box_style.writing_mode,
        state.box_style.direction,
    );
    let Some(resolved) = resolve_winner_value(&decl, state, limits, pool, scratch) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return;
    };
    let trimmed = resolved.trim_ascii();
    let wide = if css_wide_candidate(trimmed) {
        parse_css_wide(trimmed)
    } else {
        None
    };
    if let Some(wide) = wide {
        drop(resolved);
        if let Some(target) =
            apply_wide_or_rollback(state, entry, cursor, wide, limits, pool, scratch)
        {
            apply_winner_indexed(state, cursor, target, env, limits, pool, scratch);
        }
        return;
    }
    if is_early_prop(decl.property) {
        let ctx = state.eval_ctx(state.parent_font_size(pool), env);
        apply_early_resolved(state, decl.property, &resolved, &ctx, limits, pool);
        return;
    }
    let ctx = state.eval_ctx(state.box_style.font_size, env);
    apply_resolved(state, physical, &resolved, &ctx, env, limits, pool);
}

#[cold]
#[inline(never)]
fn apply_wide_or_rollback<'a>(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    cursor: WinnerCursor<'_, 'a>,
    wide: CssWideKeyword,
    limits: &StyleLimits,
    pool: &mut StylePool,
    scratch: &mut ApplyScratch<'a>,
) -> Option<usize> {
    let physical = resolve_logical_property(
        entry.property,
        state.box_style.writing_mode,
        state.box_style.direction,
    );
    match wide {
        CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
            let earlier = WinnerSet {
                entries: cursor.set.entries.get(..cursor.idx).unwrap_or_default(),
                sources: cursor.set.sources,
            };
            match state.rollback_target(entry, earlier, wide, limits, pool, scratch) {
                Some(target) => Some(target),
                None => {
                    apply_wide(state, physical, CssWideKeyword::Unset, pool);
                    None
                }
            }
        }
        other => {
            apply_wide(state, physical, other, pool);
            None
        }
    }
}

fn is_early_prop(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::WritingMode
            | PropertyId::Direction
            | PropertyId::FontSize
            | PropertyId::FontFamily
            | PropertyId::ColorScheme
    )
}

fn resolve_var_or_unset<'v>(
    raw: &'v str,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
    scratch: &'v mut String,
) -> Option<&'v str> {
    if !contains_substitution(raw) {
        return Some(raw);
    }
    let lookup = |name: &str| {
        let atom = pool.lookup_atom(name)?;
        pool.get_custom_prop(custom_id, atom)
    };
    let resolved = substitute_vars_into(raw, &lookup, limits, scratch).ok()?;
    if resolved.trim_ascii().is_empty() {
        return None;
    }
    Some(resolved)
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
    let parent_custom = state.box_style.custom_props;
    if !registry.is_empty() {
        let cached = if is_root {
            None
        } else {
            pool.cached_inherited_custom_props(parent_custom)
        };
        if let Some(cached) = cached {
            state.box_style.custom_props = cached;
        } else {
            apply_registered_props(state, registry, is_root, pool);
            if !is_root {
                pool.cache_inherited_custom_props(parent_custom, state.box_style.custom_props);
            }
        }
    }
    let is_custom = |entry: &&WinnerEntry| entry.property == PropertyId::Custom;
    if set
        .entries
        .iter()
        .filter(is_custom)
        .nth(CUSTOM_VIEW_MIN)
        .is_some()
    {
        pool.open_custom_prop_view(state.box_style.custom_props);
    }
    for entry in set.entries.iter().filter(is_custom) {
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
        let current = state.box_style.custom_props;
        let next = match parse_css_wide(decl.value) {
            Some(CssWideKeyword::Initial) => pool.unset_custom_prop(current, atom),
            Some(_) => {
                let parent_custom = state.parent_box(pool).custom_props;
                inherit_custom_prop(pool, current, parent_custom, atom)
            }
            None => match registry.get(name) {
                Some(reg) => apply_typed_custom(decl.value, reg, current, atom, limits, pool),
                None => {
                    let kind = entry.src & !SRC_INDEX_MASK;
                    let memo = matches!(kind, SRC_EAGER | SRC_LAZY).then_some(decl.custom_id);
                    atoms.apply_value(memo, decl.value, current, atom, pool)
                }
            },
        };
        state.box_style.custom_props = next;
    }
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
    let copied = copy_or_own_str(value);
    pool.set_custom_prop(current, atom, copied.as_str())
}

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

fn apply_typed_custom(
    raw: &str,
    reg: &PropertyRegistration,
    current: CustomPropsId,
    atom: AtomId,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> CustomPropsId {
    let mut scratch = String::new();
    match resolve_var_or_unset(raw, current, limits, pool, &mut scratch) {
        Some(value) if PropertyRegistry::validate_value(reg.syntax, value, limits) => {
            pool.set_custom_prop(current, atom, value)
        }
        _ => current,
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
    for &raw_idx in early_indices {
        let idx = raw_idx as usize;
        let Some(entry) = set.entries.get(idx) else {
            continue;
        };
        if apply_early_compiled(state, entry, env, pool) {
            continue;
        }
        let cursor = WinnerCursor { set, idx };
        apply_winner(state, entry, cursor, env, limits, pool, scratch);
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
}

fn apply_early_compiled(
    state: &mut ApplyState,
    entry: &WinnerEntry,
    env: ResolveEnv,
    pool: &StylePool,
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
fn apply_font_family(state: &mut ApplyState, value: &str, pool: &mut StylePool) {
    if let Some(&(id, generic)) = state.cold.font_families.get(value) {
        state.box_style.font_family = id;
        state.box_style.generic_family = generic;
        return;
    }
    let (names, generic) = parse::parse_font_family(value);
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
}

#[inline(never)]
fn apply_early_resolved(
    state: &mut ApplyState,
    prop: PropertyId,
    resolved: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) {
    match prop {
        PropertyId::WritingMode => {
            if let Some(wm) = parse::parse_writing_mode(resolved) {
                state.box_style.writing_mode = wm;
            }
        }
        PropertyId::Direction => {
            if let Some(dir) = parse::parse_direction(resolved) {
                state.box_style.direction = dir;
            }
        }
        PropertyId::FontSize => {
            if let Some(px) =
                parse::parse_font_size(resolved, state.parent_font_size(pool), ctx, limits)
            {
                state.box_style.font_size = px;
                let default = resolved.trim_ascii().eq_ignore_ascii_case("medium");
                state.box_style.flags = if default {
                    state.box_style.flags | FLAG_FONT_SIZE_DEFAULT
                } else {
                    state.box_style.flags & !FLAG_FONT_SIZE_DEFAULT
                };
            }
        }
        PropertyId::FontFamily => apply_font_family(state, resolved, pool),
        PropertyId::ColorScheme => {
            if let Some(bits) = parse::parse_color_scheme(resolved) {
                let mask = FLAG_COLOR_SCHEME_MASK;
                state.box_style.flags =
                    (state.box_style.flags & !mask) | (u32::from(bits) << FLAG_COLOR_SCHEME_SHIFT);
            }
        }
        _ => {}
    }
}

fn set<T>(slot: &mut T, value: T) -> bool {
    *slot = value;
    true
}

fn scaled(value: f32, factor: f64) -> LengthPct {
    LengthPct::Px((f64::from(value) * factor) as f32)
}

fn compiled_ctx(
    s: &ApplyState,
    prop: PropertyId,
    env: ResolveEnv,
    pool: &StylePool,
) -> EvalContext {
    let font_size = if is_early_prop(prop) {
        s.parent_font_size(pool)
    } else {
        s.box_style.font_size
    };
    s.eval_ctx(font_size, env)
}

#[inline(never)]
fn apply_compiled(
    s: &mut ApplyState,
    prop: PropertyId,
    value: CompiledValue,
    env: ResolveEnv,
    pool: &StylePool,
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
        Visibility(x) => set(&mut s.paint_mut(pool).visibility, x),
        BlendMode(x) => set(&mut s.paint_mut(pool).mix_blend_mode, x),
        FlexDirection(x) => set(&mut s.rare_mut(pool).flex_direction, x),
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
fn apply_compiled_none(s: &mut ApplyState, prop: PropertyId, pool: &StylePool) -> bool {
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
fn apply_compiled_content(s: &mut ApplyState, text: &str, pool: &StylePool) -> bool {
    s.cssom_extra_mut(pool).content = Some(text.to_owned());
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
            let fallback = s.parent_paint(pool).color;
            set(&mut s.paint_mut(pool).color, rgba.unwrap_or(fallback))
        }
        BackgroundColor => match rgba {
            Some(c) => {
                s.bg_is_current = false;
                set(&mut s.paint_mut(pool).background_color, c)
            }
            None => {
                s.bg_is_current = true;
                true
            }
        },
        BorderTopColor => set(&mut s.paint_mut(pool).border_color[0], rgba),
        BorderRightColor => set(&mut s.paint_mut(pool).border_color[1], rgba),
        BorderBottomColor => set(&mut s.paint_mut(pool).border_color[2], rgba),
        BorderLeftColor => set(&mut s.paint_mut(pool).border_color[3], rgba),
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
        BorderTopStyle => set(&mut s.paint_mut(pool).border_style[0], style),
        BorderRightStyle => set(&mut s.paint_mut(pool).border_style[1], style),
        BorderBottomStyle => set(&mut s.paint_mut(pool).border_style[2], style),
        BorderLeftStyle => set(&mut s.paint_mut(pool).border_style[3], style),
        OutlineStyle => {
            style == BorderStyle::Hidden || set(&mut s.paint_mut(pool).outline_style, style)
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
        Opacity => set(&mut s.paint_mut(pool).opacity, value.clamp(0.0, 1.0)),
        FlexGrow => set(&mut s.rare_mut(pool).flex_grow, value),
        FlexShrink => set(&mut s.rare_mut(pool).flex_shrink, value),
        TabSize => set(&mut s.rare_mut(pool).tab_size, value),
        FontWeight => set(&mut s.box_style.font_weight, value.clamp(1.0, 1000.0)),
        LineHeight => set(&mut s.box_style.line_height, LineHeightValue::Number(value)),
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
        ZIndex => set(&mut s.rare_mut(pool).z_index, Some(value)),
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
    pool: &StylePool,
) -> bool {
    use CompiledValue::*;
    use PropertyId::*;
    match value {
        Normal => match prop {
            LineHeight => set(&mut s.box_style.line_height, LineHeightValue::Normal),
            LetterSpacing => set(&mut s.rare_mut(pool).letter_spacing, 0.0),
            WordSpacing => set(&mut s.rare_mut(pool).word_spacing, 0.0),
            Content => apply_compiled_content(s, "normal", pool),
            _ => false,
        },
        Auto => match prop {
            ZIndex => set(&mut s.rare_mut(pool).z_index, Option::None),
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
                LengthPct::Px(px) => px.max(0.0),
                LengthPct::Pct(pct) => ctx.font_size * (pct / 100.0),
                LengthPct::Calc { px, pct } => (px + ctx.font_size * pct / 100.0).max(0.0),
                LengthPct::Expr(_) => return false,
            };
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
        MarginTop => set(&mut s.box_style.margin[0], value),
        MarginRight => set(&mut s.box_style.margin[1], value),
        MarginBottom => set(&mut s.box_style.margin[2], value),
        MarginLeft => set(&mut s.box_style.margin[3], value),
        Top => set(&mut s.rare_mut(pool).inset[0], value),
        Right => set(&mut s.rare_mut(pool).inset[1], value),
        Bottom => set(&mut s.rare_mut(pool).inset[2], value),
        Left => set(&mut s.rare_mut(pool).inset[3], value),
        MinWidth => set(&mut s.rare_mut(pool).min_width, value),
        MinHeight => set(&mut s.rare_mut(pool).min_height, value),
        MaxWidth => set(&mut s.rare_mut(pool).max_width, value),
        MaxHeight => set(&mut s.rare_mut(pool).max_height, value),
        FlexBasis => set(&mut s.rare_mut(pool).flex_basis, value),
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
        PaddingTop => set(&mut s.rare_mut(pool).padding[0], length),
        PaddingRight => set(&mut s.rare_mut(pool).padding[1], length),
        PaddingBottom => set(&mut s.rare_mut(pool).padding[2], length),
        PaddingLeft => set(&mut s.rare_mut(pool).padding[3], length),
        RowGap => set(&mut s.rare_mut(pool).row_gap, length),
        ColumnGap => set(&mut s.rare_mut(pool).column_gap, length),
        TextIndent => set(&mut s.rare_mut(pool).text_indent, length),
        BorderTopLeftRadius => set(&mut s.paint_mut(pool).border_radius[0], length),
        BorderTopRightRadius => set(&mut s.paint_mut(pool).border_radius[1], length),
        BorderBottomRightRadius => set(&mut s.paint_mut(pool).border_radius[2], length),
        BorderBottomLeftRadius => set(&mut s.paint_mut(pool).border_radius[3], length),
        BorderTopWidth => set_border_width(&mut s.specified_border_w[0], length),
        BorderRightWidth => set_border_width(&mut s.specified_border_w[1], length),
        BorderBottomWidth => set_border_width(&mut s.specified_border_w[2], length),
        BorderLeftWidth => set_border_width(&mut s.specified_border_w[3], length),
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
            LengthPct::Px(px) if px >= 0.0 => set(&mut s.paint_mut(pool).outline_offset, px),
            _ => false,
        },
        LetterSpacing => match length {
            LengthPct::Px(px) => set(&mut s.rare_mut(pool).letter_spacing, px),
            _ => false,
        },
        WordSpacing => match length {
            LengthPct::Px(px) => set(&mut s.rare_mut(pool).word_spacing, px),
            _ => false,
        },
        _ => false,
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
        (b'i', 7) | (b'u', 5) | (b'r', 6) | (b'r', 12)
    )
}

fn apply_wide(state: &mut ApplyState, prop: PropertyId, wide: CssWideKeyword, pool: &StylePool) {
    let use_parent = match wide {
        CssWideKeyword::Initial => false,
        CssWideKeyword::Inherit => true,
        CssWideKeyword::Unset | CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
            property_meta(prop).inherited
        }
    };
    let source = if use_parent {
        state.parent
    } else {
        StyleId::INITIAL
    };
    let b = pool.get(source);
    let r = pool.rare_layout(b.rare_layout);
    let p = pool.paint(b.paint);
    copy_property(state, prop, b, r, p, pool);
}

fn copy_property(
    s: &mut ApplyState,
    prop: PropertyId,
    b: &ComputedBox,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
) {
    use PropertyId::*;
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
        MarginTop => s.box_style.margin[0] = b.margin[0],
        MarginRight => s.box_style.margin[1] = b.margin[1],
        MarginBottom => s.box_style.margin[2] = b.margin[2],
        MarginLeft => s.box_style.margin[3] = b.margin[3],
        BorderTopWidth => {
            s.specified_border_w[0] = if b.border_width[0] > 0.0 {
                b.border_width[0]
            } else {
                3.0
            }
        }
        BorderRightWidth => {
            s.specified_border_w[1] = if b.border_width[1] > 0.0 {
                b.border_width[1]
            } else {
                3.0
            }
        }
        BorderBottomWidth => {
            s.specified_border_w[2] = if b.border_width[2] > 0.0 {
                b.border_width[2]
            } else {
                3.0
            }
        }
        BorderLeftWidth => {
            s.specified_border_w[3] = if b.border_width[3] > 0.0 {
                b.border_width[3]
            } else {
                3.0
            }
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
        _ => copy_rare_or_paint(s, prop, b, r, p, pool),
    }
}

fn copy_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    b: &ComputedBox,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
) {
    use PropertyId::*;
    match prop {
        PaddingTop => {
            s.rare_mut(pool).padding[0] = r.padding[0];
        }
        PaddingRight => {
            s.rare_mut(pool).padding[1] = r.padding[1];
        }
        PaddingBottom => {
            s.rare_mut(pool).padding[2] = r.padding[2];
        }
        PaddingLeft => {
            s.rare_mut(pool).padding[3] = r.padding[3];
        }
        Top => {
            s.rare_mut(pool).inset[0] = r.inset[0];
        }
        Right => {
            s.rare_mut(pool).inset[1] = r.inset[1];
        }
        Bottom => {
            s.rare_mut(pool).inset[2] = r.inset[2];
        }
        Left => {
            s.rare_mut(pool).inset[3] = r.inset[3];
        }
        MinWidth => {
            s.rare_mut(pool).min_width = r.min_width;
        }
        MinHeight => {
            s.rare_mut(pool).min_height = r.min_height;
        }
        MaxWidth => {
            s.rare_mut(pool).max_width = r.max_width;
        }
        MaxHeight => {
            s.rare_mut(pool).max_height = r.max_height;
        }
        AspectRatio => {
            s.rare_mut(pool).aspect_ratio = r.aspect_ratio;
        }
        ZIndex => {
            s.rare_mut(pool).z_index = r.z_index;
        }
        Order => {
            s.rare_mut(pool).order = r.order;
        }
        FlexDirection => {
            s.rare_mut(pool).flex_direction = r.flex_direction;
        }
        FlexWrap => {
            s.rare_mut(pool).flex_wrap = r.flex_wrap;
        }
        BoxOrient => {
            s.rare_mut(pool).box_orient_vertical = r.box_orient_vertical;
        }
        LineClamp => {
            s.rare_mut(pool).line_clamp = r.line_clamp;
        }
        FlexGrow => {
            s.rare_mut(pool).flex_grow = r.flex_grow;
        }
        FlexShrink => {
            s.rare_mut(pool).flex_shrink = r.flex_shrink;
        }
        FlexBasis => {
            s.rare_mut(pool).flex_basis = r.flex_basis;
        }
        AlignItems => {
            s.rare_mut(pool).align_items = r.align_items;
        }
        AlignSelf => {
            s.rare_mut(pool).align_self = r.align_self;
        }
        AlignContent => {
            s.rare_mut(pool).align_content = r.align_content;
        }
        JustifyContent => {
            s.rare_mut(pool).justify_content = r.justify_content;
        }
        JustifyItems => {
            s.rare_mut(pool).justify_items = r.justify_items;
        }
        JustifySelf => {
            s.rare_mut(pool).justify_self = r.justify_self;
        }
        RowGap => {
            s.rare_mut(pool).row_gap = r.row_gap;
        }
        ColumnGap => {
            s.rare_mut(pool).column_gap = r.column_gap;
        }
        TableLayout => {
            s.rare_mut(pool).table_layout = r.table_layout;
        }
        BorderCollapse => {
            s.rare_mut(pool).border_collapse = r.border_collapse;
        }
        BorderSpacing => {
            s.rare_mut(pool).border_spacing = r.border_spacing;
        }
        CaptionSide => {
            s.rare_mut(pool).caption_side = r.caption_side;
        }
        LetterSpacing => {
            s.rare_mut(pool).letter_spacing = r.letter_spacing;
        }
        WordSpacing => {
            s.rare_mut(pool).word_spacing = r.word_spacing;
        }
        TextIndent => {
            s.rare_mut(pool).text_indent = r.text_indent;
        }
        TabSize => {
            s.rare_mut(pool).tab_size = r.tab_size;
        }
        ListStyleType => {
            s.rare_mut(pool).list_style_type = r.list_style_type;
        }
        ColumnCount => {
            s.rare_mut(pool).column_count = r.column_count;
        }
        ColumnWidth => {
            s.rare_mut(pool).column_width = r.column_width;
        }
        Orphans => {
            s.rare_mut(pool).orphans = r.orphans;
        }
        Widows => {
            s.rare_mut(pool).widows = r.widows;
        }
        ContainerType => {
            s.rare_mut(pool).container_type = r.container_type;
        }
        ContainerName => {
            s.rare_mut(pool).container_name = r.container_name;
        }
        Color => {
            s.paint_mut(pool).color = p.color;
        }
        BackgroundColor => {
            s.bg_is_current = false;
            s.paint_mut(pool).background_color = p.background_color;
        }
        Opacity => {
            s.paint_mut(pool).opacity = p.opacity;
        }
        Visibility => {
            s.paint_mut(pool).visibility = p.visibility;
        }
        MixBlendMode => {
            s.paint_mut(pool).mix_blend_mode = p.mix_blend_mode;
        }
        BorderTopColor => {
            s.paint_mut(pool).border_color[0] = p.border_color[0];
        }
        BorderRightColor => {
            s.paint_mut(pool).border_color[1] = p.border_color[1];
        }
        BorderBottomColor => {
            s.paint_mut(pool).border_color[2] = p.border_color[2];
        }
        BorderLeftColor => {
            s.paint_mut(pool).border_color[3] = p.border_color[3];
        }
        BorderTopStyle => {
            s.paint_mut(pool).border_style[0] = p.border_style[0];
        }
        BorderRightStyle => {
            s.paint_mut(pool).border_style[1] = p.border_style[1];
        }
        BorderBottomStyle => {
            s.paint_mut(pool).border_style[2] = p.border_style[2];
        }
        BorderLeftStyle => {
            s.paint_mut(pool).border_style[3] = p.border_style[3];
        }
        BorderTopLeftRadius => {
            s.paint_mut(pool).border_radius[0] = p.border_radius[0];
        }
        BorderTopRightRadius => {
            s.paint_mut(pool).border_radius[1] = p.border_radius[1];
        }
        BorderBottomRightRadius => {
            s.paint_mut(pool).border_radius[2] = p.border_radius[2];
        }
        BorderBottomLeftRadius => {
            s.paint_mut(pool).border_radius[3] = p.border_radius[3];
        }
        OutlineWidth => {
            s.specified_outline_w = if p.outline_width > 0.0 {
                p.outline_width
            } else {
                3.0
            };
        }
        OutlineStyle => {
            s.paint_mut(pool).outline_style = p.outline_style;
        }
        OutlineColor => {
            s.paint_mut(pool).outline_color = p.outline_color;
        }
        OutlineOffset => {
            s.paint_mut(pool).outline_offset = p.outline_offset;
        }
        TextDecorationLine => {
            s.paint_mut(pool).text_decoration_line = p.text_decoration_line;
        }
        TextDecorationColor => {
            s.paint_mut(pool).text_decoration_color = p.text_decoration_color;
        }
        _ => copy_extras(s, prop, b, r, p, pool),
    }
}

fn copy_extras(
    s: &mut ApplyState,
    prop: PropertyId,
    b: &ComputedBox,
    r: &RareLayout,
    p: &PaintStyle,
    pool: &StylePool,
) {
    use PropertyId::*;
    let grid = pool.grid(r.grid);
    let fx = pool.effects(p.effects);
    let extra = pool.cssom_extra(b.cssom_extra);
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
        Content => s.cssom_extra_mut(pool).content = extra.content.clone(),
        _ => {}
    }
}

fn apply_one(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) {
    use PropertyId::*;
    match prop {
        Display => {
            if let Some((x, webkit_box)) = parse::parse_display(v) {
                s.box_style.display = x;
                if webkit_box {
                    s.box_style.flags |= FLAG_WEBKIT_BOX;
                } else {
                    s.box_style.flags &= !FLAG_WEBKIT_BOX;
                }
            }
        }
        Position => {
            if let Some(x) = parse::parse_position(v) {
                s.box_style.position = x;
            }
        }
        Float => {
            if let Some(x) = parse::parse_float(v, s.box_style.direction) {
                s.box_style.float = x;
            }
        }
        Clear => {
            if let Some(x) = parse::parse_clear(v, s.box_style.direction) {
                s.box_style.clear = x;
            }
        }
        BoxSizing => {
            if let Some(x) = parse::parse_box_sizing(v) {
                s.box_style.box_sizing = x;
            }
        }
        TextOrientation => {
            if let Some(x) = parse::parse_text_orientation(v) {
                s.box_style.text_orientation = x;
            }
        }
        Width => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.width = x;
            }
        }
        Height => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.height = x;
            }
        }
        MarginTop => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.margin[0] = x;
            }
        }
        MarginRight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.margin[1] = x;
            }
        }
        MarginBottom => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.margin[2] = x;
            }
        }
        MarginLeft => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.box_style.margin[3] = x;
            }
        }
        BorderTopWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_border_w[0] = x;
            }
        }
        BorderRightWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_border_w[1] = x;
            }
        }
        BorderBottomWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_border_w[2] = x;
            }
        }
        BorderLeftWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_border_w[3] = x;
            }
        }
        OverflowX => {
            if let Some(x) = parse::parse_overflow(v) {
                s.box_style.overflow_x = x;
            }
        }
        OverflowY => {
            if let Some(x) = parse::parse_overflow(v) {
                s.box_style.overflow_y = x;
            }
        }
        LineHeight => {
            if let Some(x) = parse::parse_line_height(v, s.box_style.font_size, ctx, limits) {
                s.box_style.line_height = x;
            }
        }
        FontFamily => apply_font_family(s, v, pool),
        FontWeight => {
            if let Some(x) = parse::parse_font_weight(v, s.parent_box(pool).font_weight) {
                s.box_style.font_weight = x;
            }
        }
        FontStyle => {
            if let Some(x) = parse::parse_font_style(v) {
                s.box_style.font_style = x;
            }
        }
        TextAlign => {
            if parse::is_internal_center(v) {
                let parent = s.parent_box(pool).text_align;
                s.box_style.text_align = if parent == TextAlignValue::Start {
                    TextAlignValue::Center
                } else {
                    parent
                };
            } else if let Some(x) = parse::parse_text_align(v) {
                s.box_style.text_align = x;
            }
        }
        WhiteSpaceCollapse => {
            if let Some(x) = parse::parse_white_space_collapse(v) {
                set_ws_collapse(&mut s.box_style.flags, x);
            }
        }
        TextWrapMode => {
            if let Some(x) = parse::parse_text_wrap_mode(v) {
                set_ws_mode(&mut s.box_style.flags, x);
            }
        }
        TextWrapStyle => {
            if let Some(x) = parse::parse_text_wrap(v) {
                s.box_style.text_wrap = x;
            }
        }
        WordBreak => {
            if let Some(x) = parse::parse_word_break(v) {
                s.box_style.word_break = x;
            }
        }
        OverflowWrap => {
            if let Some(x) = parse::parse_overflow_wrap(v) {
                s.box_style.overflow_wrap = x;
            }
        }
        LineBreak => {
            if let Some(x) = parse::parse_line_break(v) {
                s.box_style.line_break = x;
            }
        }
        ContainerType => {
            if let Some(x) = parse::parse_container_type(v) {
                s.rare_mut(pool).container_type = x;
            }
        }
        ContainerName => {
            if let Some(names) = parse::parse_container_name(v) {
                let id = pool.intern_font_families(names);
                s.rare_mut(pool).container_name = id;
            }
        }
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
) {
    use PropertyId::*;
    match prop {
        PaddingTop => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).padding[0] = x;
            }
        }
        PaddingRight => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).padding[1] = x;
            }
        }
        PaddingBottom => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).padding[2] = x;
            }
        }
        PaddingLeft => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).padding[3] = x;
            }
        }
        Top => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).inset[0] = x;
            }
        }
        Right => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).inset[1] = x;
            }
        }
        Bottom => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).inset[2] = x;
            }
        }
        Left => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).inset[3] = x;
            }
        }
        MinWidth => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).min_width = x;
            }
        }
        MinHeight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).min_height = x;
            }
        }
        MaxWidth => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).max_width = x;
            }
        }
        MaxHeight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).max_height = x;
            }
        }
        AspectRatio => {
            if let Some(x) = parse::parse_aspect_ratio(v) {
                s.rare_mut(pool).aspect_ratio = x;
            }
        }
        ZIndex => {
            if v.trim_ascii().eq_ignore_ascii_case("auto") {
                s.rare_mut(pool).z_index = None;
            } else if let Some(x) = parse::parse_integer(v, ctx, limits) {
                s.rare_mut(pool).z_index = Some(x);
            }
        }
        Order => {
            if let Some(x) = parse::parse_integer(v, ctx, limits) {
                s.rare_mut(pool).order = x;
            }
        }
        FlexDirection => {
            if let Some(x) = parse::parse_flex_direction(v) {
                s.rare_mut(pool).flex_direction = x;
            }
        }
        BoxOrient => {
            if let Some(x) = parse::parse_box_orient(v) {
                s.rare_mut(pool).box_orient_vertical = x;
            }
        }
        LineClamp => {
            if let Some(x) = parse::parse_line_clamp(v, ctx, limits) {
                s.rare_mut(pool).line_clamp = x;
            }
        }
        FlexWrap => {
            if let Some(x) = parse::parse_flex_wrap(v) {
                s.rare_mut(pool).flex_wrap = x;
            }
        }
        FlexGrow => {
            if let Some(x) = parse::parse_number(v, ctx, limits) {
                if x >= 0.0 && x.is_finite() {
                    s.rare_mut(pool).flex_grow = x;
                }
            }
        }
        FlexShrink => {
            if let Some(x) = parse::parse_number(v, ctx, limits) {
                if x >= 0.0 && x.is_finite() {
                    s.rare_mut(pool).flex_shrink = x;
                }
            }
        }
        FlexBasis => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).flex_basis = x;
            }
        }
        AlignItems => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).align_items = x;
            }
        }
        AlignSelf => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).align_self = x;
            }
        }
        AlignContent => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).align_content = x;
            }
        }
        JustifyContent => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).justify_content = x;
            }
        }
        JustifyItems => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).justify_items = x;
            }
        }
        JustifySelf => {
            if let Some(x) = parse::parse_align(v) {
                s.rare_mut(pool).justify_self = x;
            }
        }
        RowGap => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).row_gap = x;
            }
        }
        ColumnGap => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).column_gap = x;
            }
        }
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
) {
    use PropertyId::*;
    match prop {
        TableLayout => {
            if let Some(x) = parse::parse_table_layout(v) {
                s.rare_mut(pool).table_layout = x;
            }
        }
        BorderCollapse => {
            if let Some(x) = parse::parse_border_collapse(v) {
                s.rare_mut(pool).border_collapse = x;
            }
        }
        BorderSpacing => apply_border_spacing(s, v, ctx, limits, pool),
        CaptionSide => {
            if let Some(x) = parse::parse_caption_side(v) {
                s.rare_mut(pool).caption_side = x;
            }
        }
        LetterSpacing => {
            if let Some(x) = parse_spacing(v, ctx, limits) {
                s.rare_mut(pool).letter_spacing = x;
            }
        }
        WordSpacing => {
            if let Some(x) = parse_spacing(v, ctx, limits) {
                s.rare_mut(pool).word_spacing = x;
            }
        }
        TextIndent => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.rare_mut(pool).text_indent = x;
            }
        }
        TabSize => {
            if let Ok(x) = v.trim_ascii().parse::<f32>() {
                if x >= 0.0 && x.is_finite() {
                    s.rare_mut(pool).tab_size = x;
                }
            }
        }
        ListStyleType => {
            if let Some(x) = parse::parse_list_style_type(v) {
                s.rare_mut(pool).list_style_type = x;
            }
        }
        ColumnCount => apply_column_count(s, v, pool),
        ColumnWidth => apply_column_width(s, v, ctx, limits, pool),
        Orphans => {
            if let Ok(x) = v.trim_ascii().parse::<u8>() {
                if x >= 1 {
                    s.rare_mut(pool).orphans = x;
                }
            }
        }
        Widows => {
            if let Ok(x) = v.trim_ascii().parse::<u8>() {
                if x >= 1 {
                    s.rare_mut(pool).widows = x;
                }
            }
        }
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
) {
    use PropertyId::*;
    match prop {
        Color => {
            let parent_color = s.parent_paint(pool).color;
            if let Some(opt) = parse::resolve_color_value(v, env.dark_mode, parent_color) {
                s.paint_mut(pool).color = opt.unwrap_or(parent_color);
            }
        }
        BackgroundColor => {
            if let Some(opt) = parse::resolve_color_value(v, env.dark_mode, Rgba8::TRANSPARENT) {
                match opt {
                    Some(c) => {
                        s.bg_is_current = false;
                        s.paint_mut(pool).background_color = c;
                    }
                    None => {
                        s.bg_is_current = true;
                    }
                }
            }
        }
        Opacity => {
            if let Some(x) = parse_opacity(v, ctx, limits) {
                s.paint_mut(pool).opacity = x;
            }
        }
        Visibility => {
            if let Some(x) = parse::parse_visibility(v) {
                s.paint_mut(pool).visibility = x;
            }
        }
        MixBlendMode => {
            if let Some(x) = parse::parse_blend_mode(v) {
                s.paint_mut(pool).mix_blend_mode = x;
            }
        }
        BorderTopColor => apply_opt_color(&mut s.paint_mut(pool).border_color[0], v, env.dark_mode),
        BorderRightColor => {
            apply_opt_color(&mut s.paint_mut(pool).border_color[1], v, env.dark_mode)
        }
        BorderBottomColor => {
            apply_opt_color(&mut s.paint_mut(pool).border_color[2], v, env.dark_mode)
        }
        BorderLeftColor => {
            apply_opt_color(&mut s.paint_mut(pool).border_color[3], v, env.dark_mode)
        }
        BorderTopStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint_mut(pool).border_style[0] = x;
            }
        }
        BorderRightStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint_mut(pool).border_style[1] = x;
            }
        }
        BorderBottomStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint_mut(pool).border_style[2] = x;
            }
        }
        BorderLeftStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint_mut(pool).border_style[3] = x;
            }
        }
        BorderTopLeftRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.paint_mut(pool).border_radius[0] = x;
            }
        }
        BorderTopRightRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.paint_mut(pool).border_radius[1] = x;
            }
        }
        BorderBottomRightRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.paint_mut(pool).border_radius[2] = x;
            }
        }
        BorderBottomLeftRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits, pool, prop) {
                s.paint_mut(pool).border_radius[3] = x;
            }
        }
        OutlineWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_outline_w = x;
            }
        }
        OutlineStyle => {
            if let Some(x) = parse::parse_border_style(v).filter(|s| *s != BorderStyle::Hidden) {
                s.paint_mut(pool).outline_style = x;
            }
        }
        OutlineColor => apply_opt_color(&mut s.paint_mut(pool).outline_color, v, env.dark_mode),
        OutlineOffset => {
            if let Some(x) = parse::parse_px_non_neg(v, ctx, limits) {
                s.paint_mut(pool).outline_offset = x;
            }
        }
        TextDecorationLine => {
            if let Some(x) = parse::parse_text_decoration_line(v) {
                s.paint_mut(pool).text_decoration_line = x;
            }
        }
        TextDecorationColor => apply_opt_color(
            &mut s.paint_mut(pool).text_decoration_color,
            v,
            env.dark_mode,
        ),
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
) {
    use PropertyId::*;
    match prop {
        Content => s.cssom_extra_mut(pool).content = Some(v.trim_ascii().to_owned()),
        GridTemplateColumns => {
            if let Some(x) = grid::parse_track_list(v, ctx, limits) {
                s.grid_mut(pool).template_columns = x;
            }
        }
        GridTemplateRows => {
            if let Some(x) = grid::parse_track_list(v, ctx, limits) {
                s.grid_mut(pool).template_rows = x;
            }
        }
        GridAutoColumns => {
            if let Some(x) = parse_auto_tracks(v, ctx, limits) {
                s.grid_mut(pool).auto_columns = x;
            }
        }
        GridAutoRows => {
            if let Some(x) = parse_auto_tracks(v, ctx, limits) {
                s.grid_mut(pool).auto_rows = x;
            }
        }
        GridAutoFlow => {
            if let Some(x) = grid::parse_grid_auto_flow(v) {
                s.grid_mut(pool).auto_flow = x;
            }
        }
        GridTemplateAreas => {
            if let Some(x) = grid::parse_grid_template_areas(v) {
                s.grid_mut(pool).areas = x;
            }
        }
        GridRowStart => set_grid_line(s, pool, v, |g| &mut g.row_start),
        GridRowEnd => set_grid_line(s, pool, v, |g| &mut g.row_end),
        GridColumnStart => set_grid_line(s, pool, v, |g| &mut g.col_start),
        GridColumnEnd => set_grid_line(s, pool, v, |g| &mut g.col_end),
        BoxShadow => {
            if let Some(x) = parse_box_shadows(v, ctx, env.dark_mode, limits) {
                s.effects_mut(pool).box_shadows = x;
            }
        }
        TextShadow => {
            if let Some(x) = parse_text_shadows(v, ctx, env.dark_mode, limits) {
                s.effects_mut(pool).text_shadows = x;
            }
        }
        Transform => {
            if let Some(x) = parse_transform_list(v, ctx, limits) {
                s.effects_mut(pool).transforms = x;
            }
        }
        Filter => {
            if let Some(x) = parse_filter_list(v, ctx, env.dark_mode, limits) {
                s.effects_mut(pool).filters = x;
            }
        }
        BackgroundImage => {
            if let Some(x) = parse_background_images(v, ctx, env.dark_mode, limits) {
                s.effects_mut(pool).background_images = x;
            }
        }
        ClipPath => match parse_clip_path(v, ctx, limits, pool) {
            Some(x) if x != ClipPathSpec::None => s.effects_mut(pool).clip_path = Some(x),
            _ => {}
        },
        _ => {}
    }
}

fn parse_auto_tracks(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<Vec<TrackSize>> {
    match grid::parse_track_list(v, ctx, limits)? {
        GridTrackList::Tracks(items) => items
            .into_iter()
            .map(|item| match item {
                TrackListItem::Track(size) => Some(size),
                TrackListItem::Repeat(..) => None,
            })
            .collect(),
        _ => None,
    }
}

fn set_grid_line(
    s: &mut ApplyState,
    pool: &StylePool,
    v: &str,
    slot: fn(&mut GridStyle) -> &mut GridLine,
) {
    if let Some(line) = grid::parse_grid_line(v) {
        *slot(s.grid_mut(pool)) = line;
    }
}

fn apply_opt_color(slot: &mut Option<Rgba8>, v: &str, dark_mode: bool) {
    if let Some(opt) = parse::resolve_color_value(v, dark_mode, Rgba8::BLACK) {
        *slot = opt;
    }
}

fn parse_opacity(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let t = v.trim_ascii();
    let (raw, scale) = match t.strip_suffix('%') {
        Some(pct) => (pct.trim_ascii(), 0.01),
        None => (t, 1.0),
    };
    let n = parse::parse_number(raw, ctx, limits)?;
    if n.is_nan() {
        return None;
    }
    Some((n * scale).clamp(0.0, 1.0))
}

fn parse_spacing(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    if v.trim_ascii().eq_ignore_ascii_case("normal") {
        return Some(0.0);
    }
    match parse_length_or_pct(v, ctx, limits)? {
        ResolvedLengthPct::Px(px) => Some(px),
        _ => None,
    }
}

fn apply_border_spacing(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &StylePool,
) {
    let mut parts = v.split_ascii_whitespace();
    let Some(first) = parts
        .next()
        .and_then(|t| parse::parse_px_non_neg(t, ctx, limits))
    else {
        return;
    };
    let second = parts
        .next()
        .and_then(|t| parse::parse_px_non_neg(t, ctx, limits))
        .unwrap_or(first);
    s.rare_mut(pool).border_spacing = (first, second);
}

fn apply_column_count(s: &mut ApplyState, v: &str, pool: &StylePool) {
    let t = v.trim_ascii();
    if t.eq_ignore_ascii_case("auto") {
        s.rare_mut(pool).column_count = 0;
    } else if let Ok(n) = t.parse::<u16>() {
        if n >= 1 {
            s.rare_mut(pool).column_count = n;
        }
    }
}

fn apply_column_width(
    s: &mut ApplyState,
    v: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &StylePool,
) {
    if v.trim_ascii().eq_ignore_ascii_case("auto") {
        s.rare_mut(pool).column_width = None;
    } else if let Some(px) = parse::parse_px_non_neg(v, ctx, limits) {
        s.rare_mut(pool).column_width = Some(px);
    }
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
        assert!(matches!(rare.padding[0], LengthPct::Expr(_)));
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
        let (styles, _, b) = style(css);
        let rare = styles.pool.rare_layout(b.rare_layout);
        assert_eq!(
            rare.padding,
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
            assert_eq!(got, (!inline, Some(text), Some("var(--accent)")));
            let expected_tone = if index % 2 == 0 { "#ff0000" } else { "#0000ff" };
            assert_eq!(tone_value, Some(expected_tone));
        }
    }
}

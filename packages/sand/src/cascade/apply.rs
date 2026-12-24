// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-generic cascade declaration application and value resolution.

mod parse;

use std::borrow::Cow;

use rustc_hash::FxHashMap;

use crate::atom::AtomId;
use crate::cascade::rule_index::CascadeKey;
use crate::computed::bg_filters::{
    parse_background_images, parse_clip_path, parse_filter_list, ClipPathSpec,
};
use crate::computed::grid::{self, GridLine, GridStyle, GridTrackList, TrackListItem, TrackSize};
use crate::computed::shadows_transforms::{parse_box_shadows, parse_text_shadows, parse_transform_list};
use crate::computed::{
    BorderStyle, ComputedBox, CssomExtra, CustomPropsId, DisplayMode, EffectsStyle, FloatSide,
    GenericFamily, OverflowMode, PaintStyle, PositionKind, RareLayout, Rgba8, StyleId, StylePool,
    FLAG_FONT_SIZE_DEFAULT,
};
use crate::cssom::PropertyRegistry;
use crate::limits::StyleLimits;
use crate::properties::{
    expand_shorthand, lookup_shorthand, parse_css_wide, property_meta, resolve_logical_property,
    CssWideKeyword, ExpandedDecl, PropertyId,
};
use crate::values::{substitute_vars, EvalContext};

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
    pub value: &'a str,
    pub pending_shorthand: Option<&'static str>,
}

struct ApplyState {
    parent_box: ComputedBox,
    parent_rare: RareLayout,
    parent_paint: PaintStyle,
    box_style: ComputedBox,
    rare: RareLayout,
    paint: PaintStyle,
    rare_dirty: bool,
    paint_dirty: bool,
    specified_border_w: [f32; 4],
    specified_outline_w: f32,
    bg_is_current: bool,
    grid: Option<GridStyle>,
    effects: Option<EffectsStyle>,
    cssom_extra: Option<CssomExtra>,
}

impl ApplyState {
    fn new(parent: StyleId, pool: &StylePool) -> Self {
        let parent_box = *pool.get(parent);
        let parent_rare = *pool.rare_layout(parent_box.rare_layout);
        let parent_paint = *pool.paint(parent_box.paint);
        let box_style = pool.inherit_from(parent);
        let rare = *pool.rare_layout(box_style.rare_layout);
        let paint = *pool.paint(box_style.paint);
        let parent_shadows = &pool.effects(parent_paint.effects).text_shadows;
        let effects = (!parent_shadows.is_empty()).then(|| EffectsStyle {
            text_shadows: parent_shadows.clone(),
            ..EffectsStyle::default()
        });
        Self {
            parent_box,
            parent_rare,
            parent_paint,
            box_style,
            rare,
            paint,
            rare_dirty: false,
            paint_dirty: false,
            grid: None,
            effects,
            cssom_extra: None,
            specified_border_w: [3.0; 4],
            specified_outline_w: 3.0,
            bg_is_current: false,
        }
    }

    fn grid_mut(&mut self, pool: &StylePool) -> &mut GridStyle {
        let id = self.rare.grid;
        self.rare_dirty = true;
        self.grid.get_or_insert_with(|| pool.grid(id).clone())
    }

    fn effects_mut(&mut self, pool: &StylePool) -> &mut EffectsStyle {
        let id = self.paint.effects;
        self.paint_dirty = true;
        self.effects.get_or_insert_with(|| pool.effects(id).clone())
    }

    fn cssom_extra_mut(&mut self, pool: &StylePool) -> &mut CssomExtra {
        let id = self.box_style.cssom_extra;
        self.cssom_extra
            .get_or_insert_with(|| pool.cssom_extra(id).clone())
    }

    fn rollback_target<'a>(
        &self,
        winners: &[WinnerDecl<'a>],
        idx: usize,
        wide: CssWideKeyword,
        limits: &StyleLimits,
        pool: &StylePool,
        cache: &mut ShorthandCache<'a>,
    ) -> Option<usize> {
        let decl = winners.get(idx)?;
        let physical = resolve_logical_property(
            decl.property,
            self.box_style.writing_mode,
            self.box_style.direction,
        );
        let ceiling = rollback_ceiling(decl.key, wide);
        let earlier = winners.get(..idx)?;
        for (candidate_idx, candidate) in earlier.iter().enumerate().rev() {
            let below = (candidate.key.origin_band, candidate.key.layer_key) < ceiling;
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
            if resolve_winner_value(candidate, self, limits, pool, cache).is_none() {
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

    fn finish(mut self, pool: &mut StylePool) -> StyleId {
        self.pair_overflow_axes();
        if let Some(grid) = self.grid.take() {
            self.rare.grid = pool.intern_grid(grid);
            self.rare_dirty = true;
        }
        if let Some(effects) = self.effects.take() {
            self.paint.effects = pool.intern_effects(effects);
            self.paint_dirty = true;
        }
        if let Some(extra) = self.cssom_extra.take() {
            self.box_style.cssom_extra = pool.intern_cssom_extra(extra);
        }
        let flex_or_grid_parent = matches!(
            self.parent_box.display,
            DisplayMode::Flex
                | DisplayMode::InlineFlex
                | DisplayMode::Grid
                | DisplayMode::InlineGrid
        );
        let abs_or_float = matches!(
            self.box_style.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) || self.box_style.float != FloatSide::None;
        if flex_or_grid_parent || abs_or_float {
            self.box_style.display = blockify_display(self.box_style.display);
        }
        for side in 0..4 {
            let none = matches!(
                self.paint.border_style[side],
                BorderStyle::None | BorderStyle::Hidden
            );
            self.box_style.border_width[side] = if none {
                0.0
            } else {
                self.specified_border_w[side]
            };
        }
        let outline_none = matches!(
            self.paint.outline_style,
            BorderStyle::None | BorderStyle::Hidden
        );
        let new_outline = if outline_none {
            0.0
        } else {
            self.specified_outline_w
        };
        if (self.paint.outline_width - new_outline).abs() > f32::EPSILON {
            self.paint.outline_width = new_outline;
            self.paint_dirty = true;
        }
        if self.bg_is_current {
            self.paint.background_color = self.paint.color;
            self.paint_dirty = true;
        }
        if self.rare_dirty {
            self.box_style.rare_layout = pool.intern_rare_layout(self.rare);
        }
        if self.paint_dirty {
            self.box_style.paint = pool.intern_paint(self.paint);
        }
        pool.intern_box(self.box_style)
    }
}

type ShorthandCache<'a> = FxHashMap<(&'static str, &'a str), Option<Vec<ExpandedDecl>>>;

/// Apply all winning declarations for one element and intern the result.
pub fn apply_declarations<'a>(
    parent: StyleId,
    winners: &mut [WinnerDecl<'a>],
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) -> StyleId {
    let registry = PropertyRegistry::default();
    apply_declarations_with_registry(parent, winners, env, limits, &registry, pool)
}

/// Apply declarations with `@property` registrations enforced for custom properties.
pub fn apply_declarations_with_registry<'a>(
    parent: StyleId,
    winners: &mut [WinnerDecl<'a>],
    env: ResolveEnv,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
) -> StyleId {
    winners.sort_by_key(|w| w.key);
    let winners: &[WinnerDecl<'a>] = winners;
    let mut state = ApplyState::new(parent, pool);
    apply_custom_pass(&mut state, winners, parent, limits, registry, pool);
    let mut cache: ShorthandCache<'a> = FxHashMap::default();
    apply_early_pass(&mut state, winners, env, limits, pool, &mut cache);
    for idx in 0..winners.len() {
        let prop = winners[idx].property;
        if prop == PropertyId::Custom || is_early_prop(prop) {
            continue;
        }
        apply_winner(&mut state, winners, idx, env, limits, pool, &mut cache);
    }
    state.finish(pool)
}

fn apply_resolved(
    state: &mut ApplyState,
    physical: PropertyId,
    resolved: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
) {
    if let Some(wide) = parse_css_wide(resolved) {
        apply_wide(state, physical, wide, pool);
        return;
    }
    apply_one(state, physical, resolved, ctx, env, limits, pool);
}

fn expand_pending(
    raw: &str,
    sh_name: &'static str,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
) -> Option<Vec<ExpandedDecl>> {
    let substituted = resolve_var_or_unset(raw, custom_id, limits, pool)?;
    let shorthand = lookup_shorthand(sh_name)?;
    expand_shorthand(shorthand, &substituted, limits)
}

fn pending_expansion<'a, 'c>(
    decl: &WinnerDecl<'a>,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
    cache: &'c mut ShorthandCache<'a>,
) -> Option<&'c ExpandedDecl> {
    let sh_name = decl.pending_shorthand?;
    let value = decl.value;
    let expanded: &'c Option<Vec<ExpandedDecl>> = cache
        .entry((sh_name, value))
        .or_insert_with(|| expand_pending(value, sh_name, custom_id, limits, pool));
    let list = expanded.as_ref()?;
    list.iter()
        .rev()
        .find(|entry| entry.property == decl.property)
}

fn resolve_winner_value<'a>(
    decl: &WinnerDecl<'a>,
    state: &ApplyState,
    limits: &StyleLimits,
    pool: &StylePool,
    cache: &mut ShorthandCache<'a>,
) -> Option<Cow<'a, str>> {
    let custom_id = state.box_style.custom_props;
    if decl.pending_shorthand.is_some() {
        let entry = pending_expansion(decl, custom_id, limits, pool, cache)?;
        let raw = entry.value.clone();
        let resolved = resolve_var_or_unset(&raw, custom_id, limits, pool)?;
        return Some(Cow::Owned(resolved.into_owned()));
    }
    resolve_var_or_unset(decl.value, custom_id, limits, pool)
}

fn rollback_ceiling(key: CascadeKey, wide: CssWideKeyword) -> (u8, u16) {
    if wide == CssWideKeyword::RevertLayer {
        return (key.origin_band, key.layer_key);
    }
    let band = match key.origin_band {
        3 => 2,
        5 => 4,
        other => other,
    };
    (band, 0)
}

fn apply_winner<'a>(
    state: &mut ApplyState,
    winners: &[WinnerDecl<'a>],
    idx: usize,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    cache: &mut ShorthandCache<'a>,
) {
    let decl = &winners[idx];
    let physical = resolve_logical_property(
        decl.property,
        state.box_style.writing_mode,
        state.box_style.direction,
    );
    let Some(resolved) = resolve_winner_value(decl, state, limits, pool, cache) else {
        apply_wide(state, physical, CssWideKeyword::Unset, pool);
        return;
    };
    if let Some(wide) = parse_css_wide(&resolved) {
        match wide {
            CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
                if let Some(target) = state.rollback_target(winners, idx, wide, limits, pool, cache)
                {
                    apply_winner(state, winners, target, env, limits, pool, cache);
                } else {
                    apply_wide(state, physical, CssWideKeyword::Unset, pool);
                }
            }
            other => apply_wide(state, physical, other, pool),
        }
        return;
    }
    if is_early_prop(decl.property) {
        let ctx = state.eval_ctx(state.parent_box.font_size, env);
        apply_early_resolved(state, decl.property, &resolved, &ctx, limits, pool);
        return;
    }
    let ctx = state.eval_ctx(state.box_style.font_size, env);
    apply_resolved(state, physical, &resolved, &ctx, env, limits, pool);
}

fn is_early_prop(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::WritingMode
            | PropertyId::Direction
            | PropertyId::FontSize
            | PropertyId::FontFamily
    )
}

fn contains_substitution(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let has = |needle: &[u8; 4]| bytes.windows(4).any(|w| w.eq_ignore_ascii_case(needle));
    has(b"var(") || has(b"env(")
}

fn resolve_var_or_unset<'a>(
    raw: &'a str,
    custom_id: CustomPropsId,
    limits: &StyleLimits,
    pool: &StylePool,
) -> Option<Cow<'a, str>> {
    if !contains_substitution(raw) {
        return Some(Cow::Borrowed(raw));
    }
    let lookup = |name: &str| {
        let atom = pool.lookup_atom(name)?;
        pool.get_custom_prop(custom_id, atom)
    };
    substitute_vars(raw, &lookup, limits).ok().map(Cow::Owned)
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

fn apply_custom_pass(
    state: &mut ApplyState,
    winners: &[WinnerDecl<'_>],
    parent: StyleId,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
) {
    let is_root = parent == StyleId::INITIAL;
    if !registry.is_empty() {
        for reg in registry.iter() {
            let atom = pool.intern_atom(&reg.name);
            let current = state.box_style.custom_props;
            let next = if !reg.inherits {
                match reg.initial_value.as_deref() {
                    Some(init) => pool.set_custom_prop(current, atom, init.to_owned()),
                    None => pool.unset_custom_prop(current, atom),
                }
            } else if is_root && pool.get_custom_prop(current, atom).is_none() {
                match reg.initial_value.as_deref() {
                    Some(init) => pool.set_custom_prop(current, atom, init.to_owned()),
                    None => current,
                }
            } else {
                current
            };
            state.box_style.custom_props = next;
        }
    }
    for decl in winners {
        if decl.property != PropertyId::Custom {
            continue;
        }
        let Some(name) = decl.custom_name else {
            continue;
        };
        let atom = pool.intern_atom(name);
        let current = state.box_style.custom_props;
        let next = match parse_css_wide(decl.value) {
            Some(CssWideKeyword::Initial) => pool.unset_custom_prop(current, atom),
            Some(_) => match pool.get_custom_prop(state.parent_box.custom_props, atom) {
                Some(value) => pool.set_custom_prop(current, atom, value.to_owned()),
                None => pool.unset_custom_prop(current, atom),
            },
            None => apply_typed_custom(decl.value, name, current, atom, limits, registry, pool),
        };
        state.box_style.custom_props = next;
    }
}

fn apply_typed_custom(
    raw: &str,
    name: &str,
    current: CustomPropsId,
    atom: AtomId,
    limits: &StyleLimits,
    registry: &PropertyRegistry,
    pool: &mut StylePool,
) -> CustomPropsId {
    let Some(reg) = registry.get(name) else {
        return pool.set_custom_prop(current, atom, raw.to_owned());
    };
    match resolve_var_or_unset(raw, current, limits, pool) {
        Some(value) if PropertyRegistry::validate_value(reg.syntax, &value, limits) => {
            pool.set_custom_prop(current, atom, value.into_owned())
        }
        _ => current,
    }
}

fn apply_early_pass<'a>(
    state: &mut ApplyState,
    winners: &[WinnerDecl<'a>],
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &mut StylePool,
    cache: &mut ShorthandCache<'a>,
) {
    for idx in 0..winners.len() {
        if !is_early_prop(winners[idx].property) {
            continue;
        }
        apply_winner(state, winners, idx, env, limits, pool, cache);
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

fn apply_early_resolved(
    state: &mut ApplyState,
    prop: PropertyId,
    resolved: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pool: &mut StylePool,
) {
    if let Some(wide) = parse_css_wide(resolved) {
        apply_wide(state, prop, wide, pool);
        return;
    }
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
                parse::parse_font_size(resolved, state.parent_box.font_size, ctx, limits)
            {
                state.box_style.font_size = px;
                let default = resolved.trim().eq_ignore_ascii_case("medium");
                state.box_style.flags = if default {
                    state.box_style.flags | FLAG_FONT_SIZE_DEFAULT
                } else {
                    state.box_style.flags & !FLAG_FONT_SIZE_DEFAULT
                };
            }
        }
        PropertyId::FontFamily => {
            let (names, generic) = parse::parse_font_family(resolved);
            state.box_style.font_family = pool.intern_font_families(names);
            state.box_style.generic_family = generic;
        }
        _ => {}
    }
}

fn apply_wide(state: &mut ApplyState, prop: PropertyId, wide: CssWideKeyword, pool: &StylePool) {
    let use_parent = match wide {
        CssWideKeyword::Initial => false,
        CssWideKeyword::Inherit => true,
        CssWideKeyword::Unset | CssWideKeyword::Revert | CssWideKeyword::RevertLayer => {
            property_meta(prop).inherited
        }
    };
    let src_box = if use_parent {
        state.parent_box
    } else {
        ComputedBox::default()
    };
    let src_rare = if use_parent {
        state.parent_rare
    } else {
        RareLayout::default()
    };
    let src_paint = if use_parent {
        state.parent_paint
    } else {
        PaintStyle::default()
    };
    copy_property(state, prop, &src_box, &src_rare, &src_paint, pool);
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
        Display => s.box_style.display = b.display,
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
        WhiteSpace => s.box_style.white_space = b.white_space,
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
            s.rare.padding[0] = r.padding[0];
            s.rare_dirty = true;
        }
        PaddingRight => {
            s.rare.padding[1] = r.padding[1];
            s.rare_dirty = true;
        }
        PaddingBottom => {
            s.rare.padding[2] = r.padding[2];
            s.rare_dirty = true;
        }
        PaddingLeft => {
            s.rare.padding[3] = r.padding[3];
            s.rare_dirty = true;
        }
        Top => {
            s.rare.inset[0] = r.inset[0];
            s.rare_dirty = true;
        }
        Right => {
            s.rare.inset[1] = r.inset[1];
            s.rare_dirty = true;
        }
        Bottom => {
            s.rare.inset[2] = r.inset[2];
            s.rare_dirty = true;
        }
        Left => {
            s.rare.inset[3] = r.inset[3];
            s.rare_dirty = true;
        }
        MinWidth => {
            s.rare.min_width = r.min_width;
            s.rare_dirty = true;
        }
        MinHeight => {
            s.rare.min_height = r.min_height;
            s.rare_dirty = true;
        }
        MaxWidth => {
            s.rare.max_width = r.max_width;
            s.rare_dirty = true;
        }
        MaxHeight => {
            s.rare.max_height = r.max_height;
            s.rare_dirty = true;
        }
        AspectRatio => {
            s.rare.aspect_ratio = r.aspect_ratio;
            s.rare_dirty = true;
        }
        ZIndex => {
            s.rare.z_index = r.z_index;
            s.rare_dirty = true;
        }
        Order => {
            s.rare.order = r.order;
            s.rare_dirty = true;
        }
        FlexDirection => {
            s.rare.flex_direction = r.flex_direction;
            s.rare_dirty = true;
        }
        FlexWrap => {
            s.rare.flex_wrap = r.flex_wrap;
            s.rare_dirty = true;
        }
        FlexGrow => {
            s.rare.flex_grow = r.flex_grow;
            s.rare_dirty = true;
        }
        FlexShrink => {
            s.rare.flex_shrink = r.flex_shrink;
            s.rare_dirty = true;
        }
        FlexBasis => {
            s.rare.flex_basis = r.flex_basis;
            s.rare_dirty = true;
        }
        AlignItems => {
            s.rare.align_items = r.align_items;
            s.rare_dirty = true;
        }
        AlignSelf => {
            s.rare.align_self = r.align_self;
            s.rare_dirty = true;
        }
        AlignContent => {
            s.rare.align_content = r.align_content;
            s.rare_dirty = true;
        }
        JustifyContent => {
            s.rare.justify_content = r.justify_content;
            s.rare_dirty = true;
        }
        JustifyItems => {
            s.rare.justify_items = r.justify_items;
            s.rare_dirty = true;
        }
        JustifySelf => {
            s.rare.justify_self = r.justify_self;
            s.rare_dirty = true;
        }
        RowGap => {
            s.rare.row_gap = r.row_gap;
            s.rare_dirty = true;
        }
        ColumnGap => {
            s.rare.column_gap = r.column_gap;
            s.rare_dirty = true;
        }
        TableLayout => {
            s.rare.table_layout = r.table_layout;
            s.rare_dirty = true;
        }
        BorderCollapse => {
            s.rare.border_collapse = r.border_collapse;
            s.rare_dirty = true;
        }
        BorderSpacing => {
            s.rare.border_spacing = r.border_spacing;
            s.rare_dirty = true;
        }
        CaptionSide => {
            s.rare.caption_side = r.caption_side;
            s.rare_dirty = true;
        }
        LetterSpacing => {
            s.rare.letter_spacing = r.letter_spacing;
            s.rare_dirty = true;
        }
        WordSpacing => {
            s.rare.word_spacing = r.word_spacing;
            s.rare_dirty = true;
        }
        TextIndent => {
            s.rare.text_indent = r.text_indent;
            s.rare_dirty = true;
        }
        TabSize => {
            s.rare.tab_size = r.tab_size;
            s.rare_dirty = true;
        }
        ListStyleType => {
            s.rare.list_style_type = r.list_style_type;
            s.rare_dirty = true;
        }
        ColumnCount => {
            s.rare.column_count = r.column_count;
            s.rare_dirty = true;
        }
        ColumnWidth => {
            s.rare.column_width = r.column_width;
            s.rare_dirty = true;
        }
        Orphans => {
            s.rare.orphans = r.orphans;
            s.rare_dirty = true;
        }
        Widows => {
            s.rare.widows = r.widows;
            s.rare_dirty = true;
        }
        Color => {
            s.paint.color = p.color;
            s.paint_dirty = true;
        }
        BackgroundColor => {
            s.bg_is_current = false;
            s.paint.background_color = p.background_color;
            s.paint_dirty = true;
        }
        Opacity => {
            s.paint.opacity = p.opacity;
            s.paint_dirty = true;
        }
        Visibility => {
            s.paint.visibility = p.visibility;
            s.paint_dirty = true;
        }
        MixBlendMode => {
            s.paint.mix_blend_mode = p.mix_blend_mode;
            s.paint_dirty = true;
        }
        BorderTopColor => {
            s.paint.border_color[0] = p.border_color[0];
            s.paint_dirty = true;
        }
        BorderRightColor => {
            s.paint.border_color[1] = p.border_color[1];
            s.paint_dirty = true;
        }
        BorderBottomColor => {
            s.paint.border_color[2] = p.border_color[2];
            s.paint_dirty = true;
        }
        BorderLeftColor => {
            s.paint.border_color[3] = p.border_color[3];
            s.paint_dirty = true;
        }
        BorderTopStyle => {
            s.paint.border_style[0] = p.border_style[0];
            s.paint_dirty = true;
        }
        BorderRightStyle => {
            s.paint.border_style[1] = p.border_style[1];
            s.paint_dirty = true;
        }
        BorderBottomStyle => {
            s.paint.border_style[2] = p.border_style[2];
            s.paint_dirty = true;
        }
        BorderLeftStyle => {
            s.paint.border_style[3] = p.border_style[3];
            s.paint_dirty = true;
        }
        BorderTopLeftRadius => {
            s.paint.border_radius[0] = p.border_radius[0];
            s.paint_dirty = true;
        }
        BorderTopRightRadius => {
            s.paint.border_radius[1] = p.border_radius[1];
            s.paint_dirty = true;
        }
        BorderBottomRightRadius => {
            s.paint.border_radius[2] = p.border_radius[2];
            s.paint_dirty = true;
        }
        BorderBottomLeftRadius => {
            s.paint.border_radius[3] = p.border_radius[3];
            s.paint_dirty = true;
        }
        OutlineWidth => {
            s.specified_outline_w = if p.outline_width > 0.0 {
                p.outline_width
            } else {
                3.0
            };
        }
        OutlineStyle => {
            s.paint.outline_style = p.outline_style;
            s.paint_dirty = true;
        }
        OutlineColor => {
            s.paint.outline_color = p.outline_color;
            s.paint_dirty = true;
        }
        OutlineOffset => {
            s.paint.outline_offset = p.outline_offset;
            s.paint_dirty = true;
        }
        TextDecorationLine => {
            s.paint.text_decoration_line = p.text_decoration_line;
            s.paint_dirty = true;
        }
        TextDecorationColor => {
            s.paint.text_decoration_color = p.text_decoration_color;
            s.paint_dirty = true;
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
            if let Some(x) = parse::parse_display(v) {
                s.box_style.display = x;
            }
        }
        Position => {
            if let Some(x) = parse::parse_position(v) {
                s.box_style.position = x;
            }
        }
        Float => {
            if let Some(x) = parse::parse_float(v) {
                s.box_style.float = x;
            }
        }
        Clear => {
            if let Some(x) = parse::parse_clear(v) {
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
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.box_style.width = x;
            }
        }
        Height => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.box_style.height = x;
            }
        }
        MarginTop => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.box_style.margin[0] = x;
            }
        }
        MarginRight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.box_style.margin[1] = x;
            }
        }
        MarginBottom => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.box_style.margin[2] = x;
            }
        }
        MarginLeft => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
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
        FontFamily => {
            let (names, generic) = parse::parse_font_family(v);
            s.box_style.font_family = pool.intern_font_families(names);
            s.box_style.generic_family = generic;
        }
        FontWeight => {
            if let Some(x) = parse::parse_font_weight(v, s.parent_box.font_weight) {
                s.box_style.font_weight = x;
            }
        }
        FontStyle => {
            if let Some(x) = parse::parse_font_style(v) {
                s.box_style.font_style = x;
            }
        }
        TextAlign => {
            if let Some(x) = parse::parse_text_align(v) {
                s.box_style.text_align = x;
            }
        }
        WhiteSpace => {
            if let Some(x) = parse::parse_white_space(v) {
                s.box_style.white_space = x;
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
        _ => apply_rare_or_paint(s, prop, v, ctx, env, limits, pool),
    }
}

fn apply_rare_or_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &StylePool,
) {
    use PropertyId::*;
    match prop {
        PaddingTop => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.padding[0] = x;
                s.rare_dirty = true;
            }
        }
        PaddingRight => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.padding[1] = x;
                s.rare_dirty = true;
            }
        }
        PaddingBottom => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.padding[2] = x;
                s.rare_dirty = true;
            }
        }
        PaddingLeft => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.padding[3] = x;
                s.rare_dirty = true;
            }
        }
        Top => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.inset[0] = x;
                s.rare_dirty = true;
            }
        }
        Right => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.inset[1] = x;
                s.rare_dirty = true;
            }
        }
        Bottom => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.inset[2] = x;
                s.rare_dirty = true;
            }
        }
        Left => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.inset[3] = x;
                s.rare_dirty = true;
            }
        }
        MinWidth => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.min_width = x;
                s.rare_dirty = true;
            }
        }
        MinHeight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.min_height = x;
                s.rare_dirty = true;
            }
        }
        MaxWidth => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.max_width = x;
                s.rare_dirty = true;
            }
        }
        MaxHeight => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.max_height = x;
                s.rare_dirty = true;
            }
        }
        AspectRatio => {
            if let Some(x) = parse::parse_aspect_ratio(v) {
                s.rare.aspect_ratio = x;
                s.rare_dirty = true;
            }
        }
        ZIndex => {
            if v.trim().eq_ignore_ascii_case("auto") {
                s.rare.z_index = None;
                s.rare_dirty = true;
            } else if let Some(x) = parse::parse_integer(v, ctx, limits) {
                s.rare.z_index = Some(x);
                s.rare_dirty = true;
            }
        }
        Order => {
            if let Some(x) = parse::parse_integer(v, ctx, limits) {
                s.rare.order = x;
                s.rare_dirty = true;
            }
        }
        FlexDirection => {
            if let Some(x) = parse::parse_flex_direction(v) {
                s.rare.flex_direction = x;
                s.rare_dirty = true;
            }
        }
        FlexWrap => {
            if let Some(x) = parse::parse_flex_wrap(v) {
                s.rare.flex_wrap = x;
                s.rare_dirty = true;
            }
        }
        FlexGrow => {
            if let Some(x) = parse::parse_number(v, ctx, limits) {
                if x >= 0.0 && x.is_finite() {
                    s.rare.flex_grow = x;
                    s.rare_dirty = true;
                }
            }
        }
        FlexShrink => {
            if let Some(x) = parse::parse_number(v, ctx, limits) {
                if x >= 0.0 && x.is_finite() {
                    s.rare.flex_shrink = x;
                    s.rare_dirty = true;
                }
            }
        }
        FlexBasis => {
            if let Some(x) = parse::parse_length_pct_auto(v, ctx, limits) {
                s.rare.flex_basis = x;
                s.rare_dirty = true;
            }
        }
        AlignItems => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.align_items = x;
                s.rare_dirty = true;
            }
        }
        AlignSelf => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.align_self = x;
                s.rare_dirty = true;
            }
        }
        AlignContent => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.align_content = x;
                s.rare_dirty = true;
            }
        }
        JustifyContent => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.justify_content = x;
                s.rare_dirty = true;
            }
        }
        JustifyItems => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.justify_items = x;
                s.rare_dirty = true;
            }
        }
        JustifySelf => {
            if let Some(x) = parse::parse_align(v) {
                s.rare.justify_self = x;
                s.rare_dirty = true;
            }
        }
        RowGap => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.row_gap = x;
                s.rare_dirty = true;
            }
        }
        ColumnGap => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.column_gap = x;
                s.rare_dirty = true;
            }
        }
        TableLayout => {
            if let Some(x) = parse::parse_table_layout(v) {
                s.rare.table_layout = x;
                s.rare_dirty = true;
            }
        }
        BorderCollapse => {
            if let Some(x) = parse::parse_border_collapse(v) {
                s.rare.border_collapse = x;
                s.rare_dirty = true;
            }
        }
        BorderSpacing => apply_border_spacing(s, v, ctx, limits),
        CaptionSide => {
            if let Some(x) = parse::parse_caption_side(v) {
                s.rare.caption_side = x;
                s.rare_dirty = true;
            }
        }
        LetterSpacing => {
            if let Some(x) = parse_spacing(v, ctx, limits) {
                s.rare.letter_spacing = x;
                s.rare_dirty = true;
            }
        }
        WordSpacing => {
            if let Some(x) = parse_spacing(v, ctx, limits) {
                s.rare.word_spacing = x;
                s.rare_dirty = true;
            }
        }
        TextIndent => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.rare.text_indent = x;
                s.rare_dirty = true;
            }
        }
        TabSize => {
            if let Ok(x) = v.trim().parse::<f32>() {
                if x >= 0.0 && x.is_finite() {
                    s.rare.tab_size = x;
                    s.rare_dirty = true;
                }
            }
        }
        ListStyleType => {
            if let Some(x) = parse::parse_list_style_type(v) {
                s.rare.list_style_type = x;
                s.rare_dirty = true;
            }
        }
        ColumnCount => apply_column_count(s, v),
        ColumnWidth => apply_column_width(s, v, ctx, limits),
        Orphans => {
            if let Ok(x) = v.trim().parse::<u8>() {
                if x >= 1 {
                    s.rare.orphans = x;
                    s.rare_dirty = true;
                }
            }
        }
        Widows => {
            if let Ok(x) = v.trim().parse::<u8>() {
                if x >= 1 {
                    s.rare.widows = x;
                    s.rare_dirty = true;
                }
            }
        }
        _ => apply_paint(s, prop, v, ctx, env, limits, pool),
    }
}

fn apply_paint(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &StylePool,
) {
    use PropertyId::*;
    match prop {
        Color => {
            if let Some(opt) = parse::resolve_color_value(v, env.dark_mode, s.parent_paint.color) {
                s.paint.color = opt.unwrap_or(s.parent_paint.color);
                s.paint_dirty = true;
            }
        }
        BackgroundColor => {
            if let Some(opt) = parse::resolve_color_value(v, env.dark_mode, Rgba8::TRANSPARENT) {
                match opt {
                    Some(c) => {
                        s.bg_is_current = false;
                        s.paint.background_color = c;
                    }
                    None => {
                        s.bg_is_current = true;
                    }
                }
                s.paint_dirty = true;
            }
        }
        Opacity => {
            if let Some(x) = parse_opacity(v, ctx, limits) {
                s.paint.opacity = x;
                s.paint_dirty = true;
            }
        }
        Visibility => {
            if let Some(x) = parse::parse_visibility(v) {
                s.paint.visibility = x;
                s.paint_dirty = true;
            }
        }
        MixBlendMode => {
            if let Some(x) = parse::parse_blend_mode(v) {
                s.paint.mix_blend_mode = x;
                s.paint_dirty = true;
            }
        }
        BorderTopColor => apply_opt_color(
            &mut s.paint.border_color[0],
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        BorderRightColor => apply_opt_color(
            &mut s.paint.border_color[1],
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        BorderBottomColor => apply_opt_color(
            &mut s.paint.border_color[2],
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        BorderLeftColor => apply_opt_color(
            &mut s.paint.border_color[3],
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        BorderTopStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint.border_style[0] = x;
                s.paint_dirty = true;
            }
        }
        BorderRightStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint.border_style[1] = x;
                s.paint_dirty = true;
            }
        }
        BorderBottomStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint.border_style[2] = x;
                s.paint_dirty = true;
            }
        }
        BorderLeftStyle => {
            if let Some(x) = parse::parse_border_style(v) {
                s.paint.border_style[3] = x;
                s.paint_dirty = true;
            }
        }
        BorderTopLeftRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.paint.border_radius[0] = x;
                s.paint_dirty = true;
            }
        }
        BorderTopRightRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.paint.border_radius[1] = x;
                s.paint_dirty = true;
            }
        }
        BorderBottomRightRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.paint.border_radius[2] = x;
                s.paint_dirty = true;
            }
        }
        BorderBottomLeftRadius => {
            if let Some(x) = parse::parse_length_pct(v, ctx, limits) {
                s.paint.border_radius[3] = x;
                s.paint_dirty = true;
            }
        }
        OutlineWidth => {
            if let Some(x) = parse::parse_border_width(v, ctx, limits) {
                s.specified_outline_w = x;
            }
        }
        OutlineStyle => {
            if let Some(x) = parse::parse_border_style(v).filter(|s| *s != BorderStyle::Hidden) {
                s.paint.outline_style = x;
                s.paint_dirty = true;
            }
        }
        OutlineColor => apply_opt_color(
            &mut s.paint.outline_color,
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        OutlineOffset => {
            if let Some(x) = parse::parse_px_non_neg(v, ctx, limits) {
                s.paint.outline_offset = x;
                s.paint_dirty = true;
            }
        }
        TextDecorationLine => {
            if let Some(x) = parse::parse_text_decoration_line(v) {
                s.paint.text_decoration_line = x;
                s.paint_dirty = true;
            }
        }
        TextDecorationColor => apply_opt_color(
            &mut s.paint.text_decoration_color,
            &mut s.paint_dirty,
            v,
            env.dark_mode,
        ),
        _ => apply_extras(s, prop, v, ctx, env, limits, pool),
    }
}

fn apply_extras(
    s: &mut ApplyState,
    prop: PropertyId,
    v: &str,
    ctx: &EvalContext,
    env: ResolveEnv,
    limits: &StyleLimits,
    pool: &StylePool,
) {
    use PropertyId::*;
    match prop {
        Content => s.cssom_extra_mut(pool).content = Some(v.trim().to_owned()),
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
        ClipPath => {
            if let Some(x) = parse_clip_path(v, ctx, limits).filter(|x| *x != ClipPathSpec::None) {
                s.effects_mut(pool).clip_path = Some(x);
            }
        }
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

fn apply_opt_color(slot: &mut Option<Rgba8>, dirty: &mut bool, v: &str, dark_mode: bool) {
    if let Some(opt) = parse::resolve_color_value(v, dark_mode, Rgba8::BLACK) {
        *slot = opt;
        *dirty = true;
    }
}

fn parse_opacity(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let t = v.trim();
    let (raw, scale) = match t.strip_suffix('%') {
        Some(pct) => (pct.trim(), 0.01),
        None => (t, 1.0),
    };
    let n = parse::parse_number(raw, ctx, limits)?;
    if n.is_nan() {
        return None;
    }
    Some((n * scale).clamp(0.0, 1.0))
}

fn parse_spacing(v: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    if v.trim().eq_ignore_ascii_case("normal") {
        return Some(0.0);
    }
    match parse::parse_length_pct(v, ctx, limits)? {
        crate::computed::LengthPct::Px(px) => Some(px),
        _ => None,
    }
}

fn apply_border_spacing(s: &mut ApplyState, v: &str, ctx: &EvalContext, limits: &StyleLimits) {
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
    s.rare.border_spacing = (first, second);
    s.rare_dirty = true;
}

fn apply_column_count(s: &mut ApplyState, v: &str) {
    let t = v.trim();
    if t.eq_ignore_ascii_case("auto") {
        s.rare.column_count = 0;
        s.rare_dirty = true;
    } else if let Ok(n) = t.parse::<u16>() {
        if n >= 1 {
            s.rare.column_count = n;
            s.rare_dirty = true;
        }
    }
}

fn apply_column_width(s: &mut ApplyState, v: &str, ctx: &EvalContext, limits: &StyleLimits) {
    if v.trim().eq_ignore_ascii_case("auto") {
        s.rare.column_width = None;
        s.rare_dirty = true;
    } else if let Some(px) = parse::parse_px_non_neg(v, ctx, limits) {
        s.rare.column_width = Some(px);
        s.rare_dirty = true;
    }
}

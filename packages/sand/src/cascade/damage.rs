// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style damage: what a change between two computed styles needs.

use crate::computed::{
    BlendMode, ComputedBox, ContentId, EffectsStyleId, ExtId, FontFamilyId, PaintStyle,
    PaintStyleId, RareLayout, StyleId, StylePool, FLAG_COLOR_SCHEME_MASK, FLAG_FONT_KEYWORD_MASK,
    FLAG_LONE_GENERIC, FLAG_WEBKIT_BOX, FLAG_WS_COLLAPSE_MASK, FLAG_WS_NOWRAP, FLAG_ZOOMED,
};
use crate::properties::ext::ExtValue;
use crate::properties::PropertyId;

/// What a change between two computed styles needs, from least to most work.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum StyleDamage {
    None,
    Repaint,
    Layout,
    Boxes,
}

/// The damage of changing one computed style into another.
pub fn style_damage(pool: &StylePool, old: StyleId, new: StyleId) -> StyleDamage {
    if old == new {
        return StyleDamage::None;
    }
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let ComputedBox {
        display: _,
        position: _,
        float: _,
        flags: _,
        rare_layout: _,
        paint: _,
        custom_props: _,
        ext: _,
        width,
        height,
        margin,
        padding,
        border_width,
        font_size,
        line_height,
        font_family,
        font_weight,
        font_style,
        clear,
        box_sizing,
        writing_mode,
        text_orientation,
        direction,
        overflow_x,
        overflow_y,
        generic_family,
        text_align,
        white_space,
        text_wrap,
        word_break,
        overflow_wrap,
        line_break,
    } = old_box;
    if old_box.display != new_box.display
        || old_box.position != new_box.position
        || old_box.float != new_box.float
    {
        return StyleDamage::Boxes;
    }
    let mut damage = flags_damage(old_box.flags, new_box.flags);
    if *width != new_box.width
        || *height != new_box.height
        || *margin != new_box.margin
        || *padding != new_box.padding
        || *border_width != new_box.border_width
        || *font_size != new_box.font_size
        || *line_height != new_box.line_height
        || *font_family != new_box.font_family
        || *font_weight != new_box.font_weight
        || *font_style != new_box.font_style
        || *clear != new_box.clear
        || *box_sizing != new_box.box_sizing
        || *writing_mode != new_box.writing_mode
        || *text_orientation != new_box.text_orientation
        || *direction != new_box.direction
        || *overflow_x != new_box.overflow_x
        || *overflow_y != new_box.overflow_y
        || *generic_family != new_box.generic_family
        || *text_align != new_box.text_align
        || *white_space != new_box.white_space
        || *text_wrap != new_box.text_wrap
        || *word_break != new_box.word_break
        || *overflow_wrap != new_box.overflow_wrap
        || *line_break != new_box.line_break
    {
        damage = damage.max(StyleDamage::Layout);
    }
    if old_box.custom_props != new_box.custom_props {
        damage = damage.max(StyleDamage::Repaint);
    }
    if old_box.rare_layout != new_box.rare_layout {
        damage = damage.max(rare_damage(
            pool.rare_layout(old_box.rare_layout),
            pool.rare_layout(new_box.rare_layout),
        ));
    }
    if old_box.paint != new_box.paint {
        damage = damage.max(paint_damage(pool, old_box.paint, new_box.paint));
    }
    if old_box.ext != new_box.ext {
        damage = damage.max(ext_damage(pool, old_box.ext, new_box.ext));
    }
    damage
}

fn flags_damage(old: u32, new: u32) -> StyleDamage {
    let diff = old ^ new;
    if diff == 0 {
        return StyleDamage::None;
    }
    let layout = FLAG_WS_COLLAPSE_MASK
        | FLAG_WS_NOWRAP
        | FLAG_FONT_KEYWORD_MASK
        | FLAG_LONE_GENERIC
        | FLAG_ZOOMED
        | FLAG_WEBKIT_BOX;
    let known = layout | FLAG_COLOR_SCHEME_MASK;
    let mut damage = StyleDamage::None;
    if diff & FLAG_COLOR_SCHEME_MASK != 0 {
        damage = StyleDamage::Repaint;
    }
    if diff & layout != 0 {
        damage = damage.max(StyleDamage::Layout);
    }
    if diff & !known != 0 {
        damage = StyleDamage::Boxes;
    }
    damage
}

fn rare_damage(old: &RareLayout, new: &RareLayout) -> StyleDamage {
    let mut damage = StyleDamage::None;
    if old.content != new.content {
        damage = StyleDamage::Boxes;
    }
    if old.color_scheme != new.color_scheme {
        damage = damage.max(StyleDamage::Repaint);
    }
    let old_rest = RareLayout {
        content: ContentId(0),
        color_scheme: FontFamilyId(0),
        ..*old
    };
    let new_rest = RareLayout {
        content: ContentId(0),
        color_scheme: FontFamilyId(0),
        ..*new
    };
    if old_rest != new_rest {
        damage = damage.max(StyleDamage::Layout);
    }
    damage
}

fn paint_damage(pool: &StylePool, old_id: PaintStyleId, new_id: PaintStyleId) -> StyleDamage {
    let (old, new) = (pool.paint(old_id), pool.paint(new_id));
    let PaintStyle {
        border_style: _,
        visibility: _,
        mix_blend_mode: _,
        effects: _,
        border_radius,
        opacity,
        outline_width,
        outline_offset,
        color,
        background_color,
        border_color,
        outline_style,
        outline_color,
        text_decoration_line,
        text_decoration_color,
    } = old;
    let layout = old.border_style != new.border_style
        || old.visibility != new.visibility
        || (old.mix_blend_mode == BlendMode::Normal) != (new.mix_blend_mode == BlendMode::Normal);
    let mut damage = if layout {
        StyleDamage::Layout
    } else {
        StyleDamage::None
    };
    if old.effects != new.effects {
        damage = damage.max(effects_damage(pool, old.effects, new.effects));
    }
    if *border_radius != new.border_radius
        || *opacity != new.opacity
        || *outline_width != new.outline_width
        || *outline_offset != new.outline_offset
        || *color != new.color
        || *background_color != new.background_color
        || *border_color != new.border_color
        || *outline_style != new.outline_style
        || *outline_color != new.outline_color
        || *text_decoration_line != new.text_decoration_line
        || *text_decoration_color != new.text_decoration_color
    {
        damage = damage.max(StyleDamage::Repaint);
    }
    damage
}

fn effects_damage(pool: &StylePool, old_id: EffectsStyleId, new_id: EffectsStyleId) -> StyleDamage {
    if old_id == new_id {
        return StyleDamage::None;
    }
    let (old, new) = (pool.effects(old_id), pool.effects(new_id));
    let mut damage = StyleDamage::None;
    if old.transforms != new.transforms {
        damage = StyleDamage::Layout;
    }
    if old.clip_path.is_none() != new.clip_path.is_none()
        || old.filters.is_empty() != new.filters.is_empty()
    {
        damage = damage.max(StyleDamage::Layout);
    }
    if old.box_shadows != new.box_shadows
        || old.text_shadows != new.text_shadows
        || old.background_images != new.background_images
        || old.clip_path != new.clip_path
        || old.filters != new.filters
    {
        damage = damage.max(StyleDamage::Repaint);
    }
    damage
}

fn ext_damage(pool: &StylePool, old_id: ExtId, new_id: ExtId) -> StyleDamage {
    let old_rows = &pool.ext_style(old_id).0;
    let new_rows = &pool.ext_style(new_id).0;
    let (mut i, mut j) = (0, 0);
    let mut damage = StyleDamage::None;
    while i < old_rows.len() || j < new_rows.len() {
        let (prop, old_value, new_value) = match (old_rows.get(i), new_rows.get(j)) {
            (Some(old), Some(new)) if old.0 == new.0 => {
                i += 1;
                j += 1;
                if old.1 == new.1 {
                    continue;
                }
                (old.0, Some(&old.1), Some(&new.1))
            }
            (Some(old), Some(new)) if old.0 < new.0 => {
                i += 1;
                (old.0, Some(&old.1), None)
            }
            (Some(old), None) => {
                i += 1;
                (old.0, Some(&old.1), None)
            }
            (Some(_), Some(new)) => {
                j += 1;
                (new.0, None, Some(&new.1))
            }
            (None, Some(new)) => {
                j += 1;
                (new.0, None, Some(&new.1))
            }
            (None, None) => break,
        };
        damage = damage.max(ext_property_damage(prop, old_value, new_value));
    }
    damage
}

fn ext_property_damage(
    prop: PropertyId,
    old: Option<&ExtValue>,
    new: Option<&ExtValue>,
) -> StyleDamage {
    use PropertyId::*;
    use self::StyleDamage::{Boxes, Layout, Repaint};
    let id = prop as u16;
    match prop {
        // PropertyId is in name order, so each prefix group is a contiguous range.
        CounterIncrement | CounterReset | CounterSet => Boxes,
        BackdropFilter | ClipPath | Filter | Isolation | MaskImage => {
            if is_none_value(old) == is_none_value(new) {
                Repaint
            } else {
                Layout
            }
        }
        _ if matches!(
            prop,
            WebkitTapHighlightColor
                | WebkitTextFillColor
                | WebkitTextStrokeColor
                | WebkitUserDrag
                | WebkitUserModify
                | AccentColor
                | BoxShadow
                | CaretColor
                | CaretShape
                | Color
                | ColorInterpolation
                | ColorInterpolationFilters
                | ColorRendering
                | ColumnRuleColor
                | Cursor
                | Fill
                | FillOpacity
                | FillRule
                | FloodColor
                | FloodOpacity
                | ImageRendering
                | Interactivity
                | LightingColor
                | Opacity
                | PaintOrder
                | PointerEvents
                | ScrollbarColor
                | ShapeRendering
                | StopColor
                | StopOpacity
                | StrokeOpacity
                | PrintColorAdjust
                | TextEmphasisColor
                | TextShadow
                | TouchAction
                | UserSelect
        ) || (AnimationComposition as u16..=AnimationTrigger as u16).contains(&id)
            || (BackgroundAttachment as u16..=BackgroundSize as u16).contains(&id)
            || (MaskClip as u16..=MaskType as u16).contains(&id)
            || (OverscrollBehaviorBlock as u16..=OverscrollBehaviorY as u16).contains(&id)
            || (ScrollAxisLock as u16..=ScrollTimelineName as u16).contains(&id)
            || (TransitionBehavior as u16..=TransitionTimingFunction as u16).contains(&id) =>
        {
            Repaint
        }
        _ => Layout,
    }
}

fn is_none_value(value: Option<&ExtValue>) -> bool {
    match value {
        None => true,
        Some(ExtValue::Keyword(word)) => matches!(*word, "none" | "auto"),
        Some(ExtValue::Ident(word)) => matches!(&**word, "none" | "auto"),
        Some(ExtValue::List { items, .. }) => items.is_empty(),
        _ => false,
    }
}

/// Properties that only painting or scripts read. Any other property needs a new layout, so that
/// one missing here costs time and never leaves an old layout on screen.
const PAINT_EXT: &[&str] = &[
    "-webkit-tap-highlight-color",
    "-webkit-text-fill-color",
    "-webkit-text-stroke-color",
    "-webkit-user-drag",
    "-webkit-user-modify",
    "accent-color",
    "box-shadow",
    "caret-color",
    "caret-shape",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-rendering",
    "column-rule-color",
    "cursor",
    "fill",
    "fill-opacity",
    "fill-rule",
    "flood-color",
    "flood-opacity",
    "image-rendering",
    "interactivity",
    "lighting-color",
    "opacity",
    "paint-order",
    "pointer-events",
    "print-color-adjust",
    "scrollbar-color",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke-opacity",
    "text-emphasis-color",
    "text-shadow",
    "touch-action",
    "user-select",
];

const PAINT_EXT_GROUPS: &[&str] = &[
    "animation-",
    "background-",
    "mask-",
    "overscroll-",
    "scroll-",
    "transition-",
];

/// Whether `name` only repaints; any other property may need layout.
pub fn is_paint_only(name: &str) -> bool {
    PAINT_EXT.contains(&name) || PAINT_EXT_GROUPS.iter().any(|group| name.starts_with(group))
}

#[cfg(test)]
mod tests;

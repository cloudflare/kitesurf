// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style damage: what a change between two computed styles needs.

use crate::atom::AtomId;
use crate::computed::{
    BlendMode, BorderStyle, ComputedBox, CustomPropsId, DisplayMode, EffectsStyleId, ExtId,
    FloatSide, FontFamilyId, PaintStyle, PaintStyleId, PositionKind, RareLayout, RareLayoutId,
    StyleId, StylePool, Visibility, FLAG_COLOR_SCHEME_MASK, FLAG_FONT_KEYWORD_MASK,
    FLAG_LONE_GENERIC, FLAG_WEBKIT_BOX, FLAG_WS_COLLAPSE_MASK, FLAG_WS_NOWRAP, FLAG_ZOOMED,
};
use crate::properties::ext::ExtValue;
use crate::properties::{property_meta, PropertyId};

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
    let (old_box, new_box) = (*pool.get(old), *pool.get(new));
    if old_box.display != new_box.display
        || old_box.position != new_box.position
        || old_box.float != new_box.float
    {
        return StyleDamage::Boxes;
    }
    let mut damage = flags_damage(old_box.flags, new_box.flags);
    if rest_box(old_box) != rest_box(new_box) {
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

fn rest_box(style: ComputedBox) -> ComputedBox {
    ComputedBox {
        display: DisplayMode::Inline,
        position: PositionKind::Static,
        float: FloatSide::None,
        flags: 0,
        rare_layout: RareLayoutId(0),
        paint: PaintStyleId(0),
        custom_props: CustomPropsId(0),
        ext: ExtId(0),
        ..style
    }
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
        content: AtomId::EMPTY,
        color_scheme: FontFamilyId(0),
        ..*old
    };
    let new_rest = RareLayout {
        content: AtomId::EMPTY,
        color_scheme: FontFamilyId(0),
        ..*new
    };
    if old_rest != new_rest {
        damage = damage.max(StyleDamage::Layout);
    }
    damage
}

fn paint_damage(pool: &StylePool, old_id: PaintStyleId, new_id: PaintStyleId) -> StyleDamage {
    let (old, new) = (*pool.paint(old_id), *pool.paint(new_id));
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
    let old_rest = PaintStyle {
        border_style: [BorderStyle::None; 4],
        visibility: Visibility::Visible,
        mix_blend_mode: BlendMode::Normal,
        effects: EffectsStyleId(0),
        ..old
    };
    let new_rest = PaintStyle {
        border_style: [BorderStyle::None; 4],
        visibility: Visibility::Visible,
        mix_blend_mode: BlendMode::Normal,
        effects: EffectsStyleId(0),
        ..new
    };
    if old_rest != new_rest {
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
    let name = property_meta(prop).name();
    if matches!(name, "counter-increment" | "counter-reset" | "counter-set") {
        return StyleDamage::Boxes;
    }
    if matches!(
        name,
        "backdrop-filter" | "clip-path" | "filter" | "isolation" | "mask-image"
    ) {
        return if is_none_value(old) == is_none_value(new) {
            StyleDamage::Repaint
        } else {
            StyleDamage::Layout
        };
    }
    let paint_only =
        PAINT_EXT.contains(&name) || PAINT_EXT_GROUPS.iter().any(|group| name.starts_with(group));
    if paint_only {
        StyleDamage::Repaint
    } else {
        StyleDamage::Layout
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
    "caret-color",
    "caret-shape",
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
    "paint-order",
    "pointer-events",
    "print-color-adjust",
    "scrollbar-color",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke-opacity",
    "text-emphasis-color",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::{resolve_document, DocumentStyles};
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    use crate::limits::SandConfig;

    fn pair(css: &str) -> (DocumentStyles, StyleId, StyleId) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let old = dom.create_element("div");
        dom.set_attr(old, "class", "old");
        dom.append_child(root, old);
        let new = dom.create_element("div");
        dom.set_attr(new, "class", "new");
        dom.append_child(root, new);
        let config = SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let old_style = styles.style_for(old.as_usize());
        let new_style = styles.style_for(new.as_usize());
        (styles, old_style, new_style)
    }

    #[test]
    fn classifies_style_changes() {
        let cases: &[(&str, StyleDamage)] = &[
            (".old, .new { color: red }", StyleDamage::None),
            (
                ".old { color: red } .new { color: blue }",
                StyleDamage::Repaint,
            ),
            (
                ".old { background-color: red } .new { background-color: blue }",
                StyleDamage::Repaint,
            ),
            (
                ".old { width: 10px } .new { width: 20px }",
                StyleDamage::Layout,
            ),
            (
                ".old { font-size: 10px } .new { font-size: 20px }",
                StyleDamage::Layout,
            ),
            (
                ".old { display: block } .new { display: none }",
                StyleDamage::Boxes,
            ),
            (
                ".old { position: static } .new { position: absolute }",
                StyleDamage::Boxes,
            ),
            (
                ".old { float: none } .new { float: left }",
                StyleDamage::Boxes,
            ),
            (".old { --x: 1 } .new { --x: 2 }", StyleDamage::Repaint),
            (
                ".old { background-size: 1px } .new { background-size: 2px }",
                StyleDamage::Repaint,
            ),
            (
                ".old { border-spacing: 1px } .new { border-spacing: 2px }",
                StyleDamage::Layout,
            ),
            (
                ".old { transform-origin: 1px 1px } .new { transform-origin: 2px 2px }",
                StyleDamage::Layout,
            ),
            (
                ".old { offset-distance: 1px } .new { offset-distance: 2px }",
                StyleDamage::Layout,
            ),
        ];
        for &(css, expected) in cases {
            let (styles, old, new) = pair(css);
            assert_eq!(style_damage(&styles.pool, old, new), expected, "{css}");
        }
    }
}

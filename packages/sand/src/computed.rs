// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena-backed computed style pool with structural dedup and copy-on-write chains.

use std::hash::Hash;

use rustc_hash::FxHashMap;

use crate::atom::{AtomId, AtomTable};

mod serialize;
mod types;

pub use types::*;

/// Maximum number of chain links walked when resolving a custom property.
const MAX_CUSTOM_PROP_WALK: usize = 4096;

trait PoolIndex: Copy {
    fn from_index(index: usize) -> Self;
    fn index(self) -> usize;
}

macro_rules! pool_index {
    ($($name:ident),* $(,)?) => {
        $(
            impl PoolIndex for $name {
                fn from_index(index: usize) -> Self {
                    Self(index as u32)
                }
                fn index(self) -> usize {
                    self.0 as usize
                }
            }
        )*
    };
}

pool_index!(
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    CssomExtraId,
    FontFamilyId
);

#[derive(Clone, Debug)]
struct Interner<T, Id> {
    items: Vec<T>,
    lookup: FxHashMap<T, Id>,
}

impl<T: Clone + Eq + Hash, Id: PoolIndex> Interner<T, Id> {
    fn with_initial(initial: T) -> Self {
        let mut lookup = FxHashMap::default();
        lookup.insert(initial.clone(), Id::from_index(0));
        Self {
            items: vec![initial],
            lookup,
        }
    }

    fn intern(&mut self, value: T) -> Id {
        if let Some(&id) = self.lookup.get(&value) {
            return id;
        }
        let id = Id::from_index(self.items.len());
        self.lookup.insert(value.clone(), id);
        self.items.push(value);
        id
    }

    fn get(&self, id: Id) -> &T {
        self.items.get(id.index()).unwrap_or(&self.items[0])
    }
}

#[derive(Clone, Debug)]
struct InheritedInterner<T, Id> {
    inner: Interner<T, Id>,
    inherited: Vec<Id>,
}

impl<T: Clone + Eq + Hash, Id: PoolIndex> InheritedInterner<T, Id> {
    fn with_initial(initial: T) -> Self {
        Self {
            inner: Interner::with_initial(initial),
            inherited: vec![Id::from_index(0)],
        }
    }

    fn intern<F: Fn(T) -> T>(&mut self, value: T, project: F) -> Id {
        if let Some(&id) = self.inner.lookup.get(&value) {
            return id;
        }
        let projection = project(value.clone());
        let inherited = if projection == value {
            None
        } else {
            Some(self.intern(projection, project))
        };
        let id = Id::from_index(self.inner.items.len());
        self.inner.lookup.insert(value.clone(), id);
        self.inner.items.push(value);
        self.inherited.push(inherited.unwrap_or(id));
        id
    }

    fn get(&self, id: Id) -> &T {
        self.inner.get(id)
    }

    fn inherited_id(&self, id: Id) -> Id {
        self.inherited
            .get(id.index())
            .copied()
            .unwrap_or(Id::from_index(0))
    }
}

/// Per-document style pool; every interned index 0 is the CSS initial value.
#[derive(Clone, Debug)]
pub struct StylePool {
    boxes: Interner<ComputedBox, StyleId>,
    rares: InheritedInterner<RareLayout, RareLayoutId>,
    paints: InheritedInterner<PaintStyle, PaintStyleId>,
    custom_props: Interner<CustomPropsEntry, CustomPropsId>,
    cssom_extras: Interner<CssomExtra, CssomExtraId>,
    font_families: Interner<Vec<String>, FontFamilyId>,
    atoms: AtomTable,
}

impl Default for StylePool {
    fn default() -> Self {
        Self::new()
    }
}

impl StylePool {
    pub fn new() -> Self {
        Self {
            boxes: Interner::with_initial(ComputedBox::default()),
            rares: InheritedInterner::with_initial(RareLayout::default()),
            paints: InheritedInterner::with_initial(PaintStyle::default()),
            custom_props: Interner::with_initial(CustomPropsEntry {
                parent: CustomPropsId(0),
                name: AtomId::EMPTY,
                value: String::new(),
            }),
            cssom_extras: Interner::with_initial(CssomExtra::default()),
            font_families: Interner::with_initial(Vec::new()),
            atoms: AtomTable::new(),
        }
    }

    #[inline]
    pub fn initial_id(&self) -> StyleId {
        StyleId::INITIAL
    }

    pub fn get(&self, id: StyleId) -> &ComputedBox {
        self.boxes.get(id)
    }

    pub fn rare_layout(&self, id: RareLayoutId) -> &RareLayout {
        self.rares.get(id)
    }

    pub fn paint(&self, id: PaintStyleId) -> &PaintStyle {
        self.paints.get(id)
    }

    pub fn cssom_extra(&self, id: CssomExtraId) -> &CssomExtra {
        self.cssom_extras.get(id)
    }

    pub fn font_families(&self, id: FontFamilyId) -> &[String] {
        self.font_families.get(id).as_slice()
    }

    pub fn intern_box(&mut self, style: ComputedBox) -> StyleId {
        self.boxes.intern(style.canonical())
    }

    pub fn intern_rare_layout(&mut self, rare: RareLayout) -> RareLayoutId {
        self.rares
            .intern(rare.canonical(), RareLayout::inherited_projection)
    }

    pub fn intern_paint(&mut self, paint: PaintStyle) -> PaintStyleId {
        self.paints
            .intern(paint.canonical(), PaintStyle::inherited_projection)
    }

    pub fn intern_cssom_extra(&mut self, extra: CssomExtra) -> CssomExtraId {
        self.cssom_extras.intern(extra)
    }

    pub fn intern_font_families(&mut self, names: Vec<String>) -> FontFamilyId {
        self.font_families.intern(names)
    }

    /// Intern a custom property name so serialization can resolve it by string.
    pub fn lookup_atom(&self, name: &str) -> Option<AtomId> {
        self.atoms.get(name)
    }

    pub fn intern_atom(&mut self, name: &str) -> AtomId {
        self.atoms.intern(name)
    }

    pub fn set_custom_prop(
        &mut self,
        parent: CustomPropsId,
        name: AtomId,
        value: String,
    ) -> CustomPropsId {
        if self.get_custom_prop(parent, name) == Some(value.as_str()) {
            return parent;
        }
        self.custom_props.intern(CustomPropsEntry {
            parent,
            name,
            value,
        })
    }

    pub fn get_custom_prop(&self, id: CustomPropsId, name: AtomId) -> Option<&str> {
        let mut current = id;
        let mut steps = 0usize;
        while current.0 != 0 && steps < MAX_CUSTOM_PROP_WALK {
            let entry = self.custom_props.items.get(current.index())?;
            if entry.name == name {
                return Some(entry.value.as_str());
            }
            current = entry.parent;
            steps += 1;
        }
        None
    }

    pub fn inherit_from(&self, parent: StyleId) -> ComputedBox {
        let parent = self.get(parent);
        let defaults = ComputedBox::default();
        ComputedBox {
            display: defaults.display,
            position: defaults.position,
            float: defaults.float,
            clear: defaults.clear,
            box_sizing: defaults.box_sizing,
            width: defaults.width,
            height: defaults.height,
            margin: defaults.margin,
            border_width: defaults.border_width,
            overflow_x: defaults.overflow_x,
            overflow_y: defaults.overflow_y,
            flags: (parent.flags & types::INHERITED_FLAGS)
                | (defaults.flags & !types::INHERITED_FLAGS),
            rare_layout: self.rares.inherited_id(parent.rare_layout),
            paint: self.paints.inherited_id(parent.paint),
            cssom_extra: defaults.cssom_extra,
            ..*parent
        }
    }
}

#[cfg(test)]
mod tests {
    use super::types::INITIAL_FLAGS;
    use super::*;

    #[test]
    fn initial_values_match_css_defaults() {
        let pool = StylePool::new();
        let initial = pool.get(StyleId::INITIAL);
        assert_eq!(initial.display, DisplayMode::Inline);
        assert_eq!(initial.position, PositionKind::Static);
        assert_eq!(initial.width, LengthPctAuto::Auto);
        assert_eq!(initial.margin, [LengthPctAuto::Px(0.0); 4]);
        assert_eq!(initial.font_size, 16.0);
        assert_eq!(initial.font_weight, 400.0);
        assert_eq!(initial.flags, INITIAL_FLAGS);
        let rare = pool.rare_layout(RareLayoutId(0));
        assert_eq!(rare.tab_size, 8.0);
        assert_eq!(rare.flex_shrink, 1.0);
        assert_eq!(rare.orphans, 2);
        assert_eq!(rare.list_style_type, ListStyleType::Disc);
        let paint = pool.paint(PaintStyleId(0));
        assert_eq!(paint.color, Rgba8::BLACK);
        assert_eq!(paint.background_color, Rgba8::TRANSPARENT);
        assert_eq!(paint.opacity, 1.0);
        assert_eq!(paint.visibility, Visibility::Visible);
        assert_eq!(pool.cssom_extra(CssomExtraId(0)), &CssomExtra::default());
        assert!(pool.font_families(FontFamilyId(0)).is_empty());
    }

    #[test]
    fn computed_box_stays_compact() {
        assert!(std::mem::size_of::<ComputedBox>() <= 192);
    }

    #[test]
    fn pool_dedups_structurally() {
        let mut pool = StylePool::new();
        let mut boxed = pool.inherit_from(StyleId::INITIAL);
        boxed.display = DisplayMode::Block;
        boxed.width = LengthPctAuto::Px(10.0);
        let id = pool.intern_box(boxed);
        assert_eq!(id, pool.intern_box(boxed));
        assert_ne!(id, StyleId::INITIAL);
        boxed.width = LengthPctAuto::Px(0.0);
        let zero = pool.intern_box(boxed);
        boxed.width = LengthPctAuto::Px(-0.0);
        assert_eq!(pool.intern_box(boxed), zero);
        boxed.width = LengthPctAuto::Px(f32::NAN);
        assert_eq!(pool.intern_box(boxed), zero);
        let rare = RareLayout {
            padding: [LengthPct::Px(4.0); 4],
            ..RareLayout::default()
        };
        let rare_id = pool.intern_rare_layout(rare);
        assert_eq!(rare_id, pool.intern_rare_layout(rare));
        assert_ne!(rare_id, RareLayoutId(0));
        let paint = PaintStyle {
            color: Rgba8::rgba(1, 2, 3, 255),
            ..PaintStyle::default()
        };
        assert_eq!(pool.intern_paint(paint), pool.intern_paint(paint));
        let fonts = vec!["Arial".to_owned()];
        assert_eq!(
            pool.intern_font_families(fonts.clone()),
            pool.intern_font_families(fonts)
        );
        let extra = CssomExtra {
            cursor: Some("pointer".to_owned()),
            ..CssomExtra::default()
        };
        assert_eq!(
            pool.intern_cssom_extra(extra.clone()),
            pool.intern_cssom_extra(extra)
        );
    }

    #[test]
    fn inheritance_copies_inherited_and_resets_others() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let mut parent = pool.inherit_from(StyleId::INITIAL);
        parent.display = DisplayMode::Block;
        parent.width = LengthPctAuto::Px(200.0);
        parent.margin[0] = LengthPctAuto::Px(8.0);
        parent.border_width[1] = 2.0;
        parent.font_size = 20.0;
        parent.font_weight = 700.0;
        parent.custom_props = pool.set_custom_prop(CustomPropsId(0), accent, "red".to_owned());
        parent.rare_layout = pool.intern_rare_layout(RareLayout {
            padding: [LengthPct::Px(5.0); 4],
            letter_spacing: 1.5,
            tab_size: 4.0,
            ..RareLayout::default()
        });
        parent.paint = pool.intern_paint(PaintStyle {
            background_color: Rgba8::WHITE,
            color: Rgba8::rgba(10, 20, 30, 255),
            opacity: 0.5,
            ..PaintStyle::default()
        });
        let parent_id = pool.intern_box(parent);
        let child = pool.inherit_from(parent_id);
        assert_eq!(child.display, DisplayMode::Inline);
        assert_eq!(child.width, LengthPctAuto::Auto);
        assert_eq!(child.margin[0], LengthPctAuto::Px(0.0));
        assert_eq!(child.border_width[1], 0.0);
        assert_eq!(child.font_size, 20.0);
        assert_eq!(child.font_weight, 700.0);
        assert_eq!(child.custom_props, pool.get(parent_id).custom_props);
        let rare = pool.rare_layout(child.rare_layout);
        assert_eq!(rare.padding, [LengthPct::Px(0.0); 4]);
        assert_eq!(rare.letter_spacing, 1.5);
        assert_eq!(rare.tab_size, 4.0);
        let paint = pool.paint(child.paint);
        assert_eq!(paint.background_color, Rgba8::TRANSPARENT);
        assert_eq!(paint.color, Rgba8::rgba(10, 20, 30, 255));
        assert_eq!(paint.opacity, 1.0);
    }

    #[test]
    fn custom_props_cow_chain_shadows_and_dedups() {
        let mut pool = StylePool::new();
        let accent = pool.intern_atom("--accent");
        let bg = pool.intern_atom("--bg");
        let p1 = pool.set_custom_prop(CustomPropsId(0), accent, "red".to_owned());
        assert_eq!(pool.get_custom_prop(p1, accent), Some("red"));
        assert_eq!(pool.get_custom_prop(p1, bg), None);
        let p2 = pool.set_custom_prop(p1, bg, "blue".to_owned());
        let p3 = pool.set_custom_prop(p2, accent, "green".to_owned());
        assert_eq!(pool.get_custom_prop(p3, accent), Some("green"));
        assert_eq!(pool.get_custom_prop(p3, bg), Some("blue"));
        assert_eq!(pool.get_custom_prop(p2, accent), Some("red"));
        assert_eq!(pool.set_custom_prop(p2, accent, "green".to_owned()), p3);
        assert_eq!(pool.set_custom_prop(p3, accent, "green".to_owned()), p3);
    }

    #[test]
    fn serializes_standard_and_custom_properties() {
        let mut pool = StylePool::new();
        let initial = StyleId::INITIAL;
        assert_eq!(
            pool.serialize_property(initial, "display").as_deref(),
            Some("inline")
        );
        assert_eq!(
            pool.serialize_property(initial, "width").as_deref(),
            Some("auto")
        );
        assert_eq!(
            pool.serialize_property(initial, "font-size").as_deref(),
            Some("16px")
        );
        assert_eq!(
            pool.serialize_property(initial, "line-height").as_deref(),
            Some("normal")
        );
        assert_eq!(
            pool.serialize_property(initial, "z-index").as_deref(),
            Some("auto")
        );
        assert_eq!(
            pool.serialize_property(initial, "color").as_deref(),
            Some("rgb(0, 0, 0)")
        );
        assert_eq!(
            pool.serialize_property(initial, "background-color")
                .as_deref(),
            Some("rgba(0, 0, 0, 0)")
        );
        assert_eq!(
            pool.serialize_property(initial, "opacity").as_deref(),
            Some("1")
        );
        assert_eq!(
            pool.serialize_property(initial, "visibility").as_deref(),
            Some("visible")
        );
        assert_eq!(
            pool.serialize_property(initial, "flex-direction")
                .as_deref(),
            Some("row")
        );
        assert_eq!(
            pool.serialize_property(initial, "overflow-x").as_deref(),
            Some("visible")
        );
        assert_eq!(
            pool.serialize_property(initial, "margin-top").as_deref(),
            Some("0px")
        );
        assert_eq!(
            pool.serialize_property(initial, "border-top-style")
                .as_deref(),
            Some("none")
        );
        assert_eq!(
            pool.serialize_property(initial, "outline-color").as_deref(),
            Some("currentcolor")
        );
        assert_eq!(pool.serialize_property(initial, "unknown-prop"), None);

        let mut style = pool.inherit_from(initial);
        style.display = DisplayMode::Flex;
        style.width = LengthPctAuto::Calc {
            px: 10.0,
            pct: 50.0,
        };
        let accent = pool.intern_atom("--accent");
        style.custom_props =
            pool.set_custom_prop(CustomPropsId(0), accent, "rebeccapurple".to_owned());
        style.paint = pool.intern_paint(PaintStyle {
            color: Rgba8::rgba(255, 0, 0, 128),
            ..PaintStyle::default()
        });
        let id = pool.intern_box(style);
        assert_eq!(
            pool.serialize_property(id, "display").as_deref(),
            Some("flex")
        );
        assert_eq!(
            pool.serialize_property(id, "width").as_deref(),
            Some("calc(10px + 50%)")
        );
        assert_eq!(
            pool.serialize_property(id, "color").as_deref(),
            Some("rgba(255, 0, 0, 0.502)")
        );
        assert_eq!(
            pool.serialize_property(id, "--accent").as_deref(),
            Some("rebeccapurple")
        );
        assert_eq!(
            pool.serialize_property(id, "DISPLAY").as_deref(),
            Some("flex")
        );
    }
}

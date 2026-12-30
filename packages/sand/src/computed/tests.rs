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
    assert_eq!(initial.line_height, LineHeightValue::Normal);
    assert_eq!(initial.line_height_px(1.0), None);
    assert_eq!(initial.flags, INITIAL_FLAGS);
    let rare = pool.rare_layout(RareLayoutId(0));
    assert_eq!(rare.tab_size, crate::computed::TabSize::Number(8.0));
    assert_eq!(rare.flex_shrink, 1.0);
    assert_eq!(rare.orphans, 2);
    assert_eq!(rare.list_style_type, ListStyleType::Disc);
    let paint = pool.paint(PaintStyleId(0));
    assert_eq!(paint.color, ColorRef::BLACK);
    assert_eq!(paint.background_color, ColorRef::TRANSPARENT);
    assert_eq!(paint.opacity, 1.0);
    assert_eq!(paint.visibility, Visibility::Visible);
    assert_eq!(pool.ext_style(ExtId(0)), &ExtStyle::default());
    assert!(pool.font_families(FontFamilyId(0)).is_empty());
}

#[test]
fn inherit_from_initial_matches_default() {
    let pool = StylePool::new();
    assert_eq!(pool.inherit_from(StyleId::INITIAL), ComputedBox::default());
}

#[test]
fn line_height_value_resolves_against_font_size() {
    assert_eq!(LineHeightValue::Number(1.5).resolve_px(20.0), Some(30.0));
    assert_eq!(LineHeightValue::Px(24.0).resolve_px(20.0), Some(24.0));
    assert_eq!(LineHeightValue::Normal.resolve_px(20.0), None);
    assert_eq!(LineHeightValue::Px(-0.0), LineHeightValue::Px(0.0));
}

#[test]
fn computed_box_stays_compact() {
    assert!(std::mem::size_of::<ComputedBox>() <= 200);
}

#[test]
fn large_values_intern_and_long_chains_walk_to_the_root() {
    let mut fonts: Interner<Vec<String>, FontFamilyId> =
        Interner::with_initial_lazy(&INITIAL_FONT_FAMILY_NAMES);
    let big = vec!["x".repeat(5_000)];
    let id = fonts.intern_ref(&big);
    assert_ne!(id, FontFamilyId(0));
    assert_eq!(fonts.intern_ref(&big), id);
    let mut pool = StylePool::new();
    let accent = pool.intern_atom("--a");
    let mut head = CustomPropsId(0);
    for i in 0..4_100 {
        let value = if i % 2 == 0 { "red" } else { "blue" };
        head = pool.set_custom_prop(head, accent, value);
    }
    assert_eq!(pool.get_custom_prop(head, accent), Some("blue"));
}

#[test]
fn retained_growth_threshold_is_capped_above_the_base() {
    let mut pool = StylePool::new();
    pool.retained_base = 32 * 1024 * 1024;
    assert_eq!(pool.retained_growth_threshold(), 48 * 1024 * 1024);
    pool.retained_base = 1024;
    assert_eq!(pool.retained_growth_threshold(), 4096);
    pool.retained_base = usize::MAX;
    assert_eq!(pool.retained_growth_threshold(), usize::MAX);
}

#[test]
fn calc_exprs_dedup_and_resolve() {
    let mut pool = StylePool::new();
    let min = CalcNode::Min(vec![
        CalcNode::Linear { px: 10.0, pct: 0.0 },
        CalcNode::Linear { px: 0.0, pct: 50.0 },
    ]);
    let id = pool.intern_calc_expr(min.clone());
    assert_eq!(pool.intern_calc_expr(min), id);
    let max = CalcNode::Max(vec![
        CalcNode::Linear { px: 10.0, pct: 0.0 },
        CalcNode::Linear { px: 0.0, pct: 50.0 },
    ]);
    assert_ne!(pool.intern_calc_expr(max), id);
    assert_eq!(pool.resolve_calc_expr(id, 0.0), 0.0);
    assert_eq!(pool.resolve_calc_expr(id, 10.0), 5.0);
    assert_eq!(pool.resolve_calc_expr(id, 100.0), 10.0);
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
        inset: [LengthPctAuto::Px(4.0); 4],
        ..RareLayout::default()
    };
    let rare_id = pool.intern_rare_layout(rare);
    assert_eq!(rare_id, pool.intern_rare_layout(rare));
    assert_ne!(rare_id, RareLayoutId(0));
    let paint = PaintStyle {
        color: ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255)),
        ..PaintStyle::default()
    };
    assert_eq!(pool.intern_paint(paint), pool.intern_paint(paint));
    let fonts = vec!["Arial".to_owned()];
    assert_eq!(
        pool.intern_font_families(fonts.clone()),
        pool.intern_font_families(fonts)
    );
    let ext = ExtStyle(Box::new([(
        PropertyId::Isolation,
        ExtValue::Keyword("isolate"),
    )]));
    assert_eq!(pool.intern_ext(ext.clone()), pool.intern_ext(ext));
    let grid = grid::GridStyle::default();
    assert_eq!(pool.intern_grid(grid.clone()), pool.intern_grid(grid));
    let effects_id = pool.intern_effects(effects_with_blur(-0.0));
    assert_eq!(effects_id, pool.intern_effects(effects_with_blur(0.0)));
}

fn effects_with_blur(blur: f32) -> EffectsStyle {
    EffectsStyle {
        filters: vec![bg_filters::FilterOp::Blur(blur)],
        ..EffectsStyle::default()
    }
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
    parent.custom_props = pool.set_custom_prop(CustomPropsId(0), accent, "red");
    parent.padding = [LengthPct::Px(5.0); 4];
    parent.rare_layout = pool.intern_rare_layout(RareLayout {
        letter_spacing: crate::computed::LengthPct::Px(1.5),
        tab_size: crate::computed::TabSize::Number(4.0),
        ..RareLayout::default()
    });
    parent.paint = pool.intern_paint(PaintStyle {
        background_color: ColorRef::WHITE,
        color: ColorRef::from_rgba8(Rgba8::rgba(10, 20, 30, 255)),
        opacity: 0.5,
        ..PaintStyle::default()
    });
    let parent_id = pool.intern_box(parent);
    let child = pool.inherit_from(parent_id);
    assert_eq!(child.display, DisplayMode::Inline);
    assert_eq!(child.width, LengthPctAuto::Auto);
    assert_eq!(child.margin[0], LengthPctAuto::Px(0.0));
    assert_eq!(child.padding, [LengthPct::Px(0.0); 4]);
    assert_eq!(child.border_width[1], 0.0);
    assert_eq!(child.font_size, 20.0);
    assert_eq!(child.font_weight, 700.0);
    assert_eq!(child.custom_props, pool.get(parent_id).custom_props);
    let rare = pool.rare_layout(child.rare_layout);
    assert_eq!(rare.letter_spacing, crate::computed::LengthPct::Px(1.5));
    assert_eq!(rare.tab_size, crate::computed::TabSize::Number(4.0));
    let paint = pool.paint(child.paint);
    assert_eq!(paint.background_color, ColorRef::TRANSPARENT);
    assert_eq!(
        paint.color,
        ColorRef::from_rgba8(Rgba8::rgba(10, 20, 30, 255))
    );
    assert_eq!(paint.opacity, 1.0);
}

#[test]
fn custom_props_cow_chain_shadows_and_dedups() {
    let mut pool = StylePool::new();
    let accent = pool.intern_atom("--accent");
    let bg = pool.intern_atom("--bg");
    let p1 = pool.set_custom_prop(CustomPropsId(0), accent, "red");
    assert_eq!(pool.get_custom_prop(p1, accent), Some("red"));
    assert_eq!(pool.get_custom_prop(p1, bg), None);
    let p2 = pool.set_custom_prop(p1, bg, "blue");
    let p3 = pool.set_custom_prop(p2, accent, "green");
    assert_eq!(pool.get_custom_prop(p3, accent), Some("green"));
    assert_eq!(pool.get_custom_prop(p3, bg), Some("blue"));
    assert_eq!(pool.get_custom_prop(p2, accent), Some("red"));
    assert_eq!(pool.set_custom_prop(p2, accent, "green"), p3);
    assert_eq!(pool.set_custom_prop(p3, accent, "green"), p3);
}

#[test]
fn inherited_custom_cache_roundtrips_and_clears() {
    let mut pool = StylePool::new();
    assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(3)), None);
    pool.cache_inherited_custom_props(CustomPropsId(3), CustomPropsId(7));
    assert_eq!(
        pool.cached_inherited_custom_props(CustomPropsId(3)),
        Some(CustomPropsId(7))
    );
    pool.defer_custom_reset(CustomPropsId(3), CustomPropsId(1));
    assert_eq!(pool.deferred_custom_reset(CustomPropsId(3)), None);
    pool.defer_custom_reset(CustomPropsId(5), CustomPropsId(1));
    assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(5)), None);
    assert_eq!(
        pool.deferred_custom_reset(CustomPropsId(5)),
        Some(CustomPropsId(1))
    );
    pool.release_lookup_tables();
    assert_eq!(pool.cached_inherited_custom_props(CustomPropsId(3)), None);
    assert_eq!(pool.deferred_custom_reset(CustomPropsId(5)), None);
}

#[test]
fn custom_prop_parent_outside_the_pool_is_ignored() {
    let mut a = StylePool::new();
    let mut b = StylePool::new();
    let (x, y) = (b.intern_atom("--x"), b.intern_atom("--y"));
    let bad = a.set_custom_prop(CustomPropsId(0), x, "1");
    let head = b.set_custom_prop(bad, y, "2");
    assert_eq!(b.get_custom_prop(head, y), Some("2"));
    assert_eq!(b.get_custom_prop(head, x), None);
}

#[test]
fn custom_prop_tombstones_shadow_and_allow_empty() {
    let mut pool = StylePool::new();
    let a = pool.intern_atom("--a");
    let b = pool.intern_atom("--b");
    let parent = pool.set_custom_prop(CustomPropsId(0), a, "red");
    let parent = pool.set_custom_prop(parent, b, "");
    let unset = pool.unset_custom_prop(parent, a);
    assert_eq!(pool.get_custom_prop(unset, a), None);
    assert_eq!(pool.get_custom_prop(unset, b), Some(""));
    assert_eq!(pool.unset_custom_prop(unset, a), unset);
}

#[test]
fn custom_prop_atom_matches_the_text_path() {
    let mut pool = StylePool::new();
    let (a, b) = (pool.intern_atom("--a"), pool.intern_atom("--b"));
    let red = pool.custom_prop_values.intern("red");
    let blue = pool.custom_prop_values.intern("blue");
    let base = pool.set_custom_prop_id(CustomPropsId(0), a, red);
    assert_eq!(pool.custom_prop_atom(base, a), Some(red));
    assert_eq!(pool.set_custom_prop_id(base, a, red), base);
    assert_eq!(pool.set_custom_prop_id(CustomPropsId(0), a, red), base);
    assert_eq!(pool.set_custom_prop(CustomPropsId(0), a, "red"), base);
    let head = pool.set_custom_prop_id(base, b, red);
    let shadow = pool.set_custom_prop_id(head, a, blue);
    let tomb = pool.unset_custom_prop(head, b);
    let empty = pool.custom_prop_values.intern("");
    let set = pool.set_custom_prop_id(base, a, empty);
    assert_eq!(pool.custom_prop_atom(set, a), Some(AtomId::EMPTY));
    assert_eq!(pool.set_custom_prop(base, a, ""), set);
    for view in [false, true] {
        if view {
            pool.open_custom_prop_view(tomb);
        }
        for id in [CustomPropsId(0), head, shadow, tomb] {
            for name in [a, b] {
                let atom = pool.custom_prop_atom(id, name);
                let text = atom.map(|value| pool.custom_prop_values.resolve(value));
                assert_eq!(pool.get_custom_prop(id, name), text);
            }
        }
    }
}

#[test]
fn custom_prop_tainted_matches_the_value_lookup() {
    let mut pool = StylePool::new();
    let (a, b) = (pool.intern_atom("--a"), pool.intern_atom("--b"));
    let base = pool.set_custom_prop_tainted(CustomPropsId(0), a, "red", true);
    let head = pool.set_custom_prop(base, b, "blue");
    assert!(pool.custom_prop_tainted(base, a));
    assert!(!pool.custom_prop_tainted(head, b));
    let shadow = pool.set_custom_prop(head, a, "green");
    assert!(!pool.custom_prop_tainted(shadow, a));
    pool.open_custom_prop_view(head);
    assert!(pool.custom_prop_tainted(head, a));
    assert!(!pool.custom_prop_tainted(head, b));
    let mut deep = head;
    for _ in 0..80 {
        deep = pool.set_custom_prop(deep, b, "blue");
    }
    pool.open_custom_prop_view(CustomPropsId(0));
    assert!(pool.custom_prop_atom(deep, a).is_some());
    assert!(pool.custom_prop_atom(deep, a).is_some());
    assert!(pool.custom_prop_tainted(deep, a));
}

#[test]
fn set_custom_prop_noop_preserves_id_and_table_size() {
    let mut pool = StylePool::new();
    let accent = pool.intern_atom("--accent");
    let base = pool.set_custom_prop(CustomPropsId(0), accent, "red");
    let before = pool.custom_props.items.len();
    assert_eq!(pool.set_custom_prop(base, accent, "red"), base);
    assert_eq!(pool.custom_props.items.len(), before);
}

#[test]
fn custom_prop_cache_shares_sibling_entries() {
    let mut pool = StylePool::new();
    let accent = pool.intern_atom("--accent");
    let base = pool.set_custom_prop(CustomPropsId(0), accent, "red");
    let before = pool.custom_props.items.len();
    let blue = pool.set_custom_prop(base, accent, "blue");
    assert_eq!(pool.set_custom_prop(base, accent, "blue"), blue);
    assert_eq!(pool.custom_props.items.len(), before + 1);
    let tomb = pool.unset_custom_prop(base, accent);
    assert_eq!(pool.unset_custom_prop(base, accent), tomb);
    assert_eq!(pool.get_custom_prop(tomb, accent), None);
    assert_eq!(pool.custom_props.items.len(), before + 2);
}

#[test]
fn open_custom_prop_view_gives_the_same_ids_and_values() {
    let (mut plain, mut viewed) = (StylePool::new(), StylePool::new());
    let names: Vec<AtomId> = (0..60)
        .map(|i| {
            let name = format!("--p{i}");
            assert_eq!(plain.intern_atom(&name), viewed.intern_atom(&name));
            viewed.intern_atom(&name)
        })
        .collect();
    let mut heads = vec![CustomPropsId(0)];
    let mut seed = 3u32;
    for step in 0..3000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let pick = (seed >> 8) as usize;
        let mut head = *heads.last().expect("head");
        if step % 100 == 0 {
            head = heads[pick % heads.len()];
            viewed.open_custom_prop_view(head);
        }
        let name = names[pick % names.len()];
        let value = ["red", "blue", "", "4px", "unset"][(seed >> 24) as usize % 5];
        let next = if value == "unset" {
            assert_eq!(
                plain.unset_custom_prop(head, name),
                viewed.unset_custom_prop(head, name)
            );
            plain.unset_custom_prop(head, name)
        } else {
            assert_eq!(
                plain.set_custom_prop(head, name, value),
                viewed.set_custom_prop(head, name, value)
            );
            plain.set_custom_prop(head, name, value)
        };
        heads.push(next);
        let old = heads[pick % heads.len()];
        for id in [next, head, old] {
            assert_eq!(
                plain.get_custom_prop(id, name),
                viewed.get_custom_prop(id, name)
            );
        }
    }
    assert_eq!(
        plain.custom_props.items.len(),
        viewed.custom_props.items.len()
    );
}

#[test]
fn custom_prop_override_then_unset_restores_parent_view() {
    let mut pool = StylePool::new();
    let a = pool.intern_atom("--a");
    let base = pool.set_custom_prop(CustomPropsId(0), a, "red");
    let override_id = pool.set_custom_prop(base, a, "green");
    assert_eq!(pool.get_custom_prop(override_id, a), Some("green"));
    let unset = pool.unset_custom_prop(override_id, a);
    assert_eq!(pool.get_custom_prop(unset, a), None);
    assert_eq!(pool.get_custom_prop(override_id, a), Some("green"));
    assert_eq!(pool.get_custom_prop(base, a), Some("red"));
    assert_eq!(pool.unset_custom_prop(unset, a), unset);
}

#[test]
fn custom_prop_entries_share_value_atoms() {
    let mut pool = StylePool::new();
    let a = pool.intern_atom("--a");
    let b = pool.intern_atom("--b");
    assert!(std::mem::size_of::<CustomPropsEntry>() <= 16);
    let head = pool.set_custom_prop(CustomPropsId(0), a, "red");
    let head = pool.set_custom_prop(head, b, "red");
    assert_eq!(pool.get_custom_prop(head, a), Some("red"));
    assert_eq!(pool.get_custom_prop(head, b), Some("red"));
    assert_eq!(pool.custom_prop_values.len(), 2);
    let empty = pool.set_custom_prop(head, b, "");
    assert_eq!(pool.get_custom_prop(empty, b), Some(""));
    assert_eq!(pool.get_custom_prop(empty, a), Some("red"));
}

#[test]
fn fresh_pool_matches_an_empty_atom_table() {
    let mut pool = StylePool::new();
    assert_eq!(pool.lookup_atom(""), Some(AtomId::EMPTY));
    assert_eq!(pool.lookup_atom("--a"), None);
    assert_eq!(pool.atom_text(AtomId::EMPTY), "");
    assert_eq!(pool.atom_text(AtomId(9)), "");
    assert_eq!(pool.custom_prop_text_bytes(), 0);
    assert_eq!(pool.custom_prop_values.len(), 1);
    assert_eq!(pool.intern_atom(""), AtomId::EMPTY);
    assert_eq!(pool.intern_atom("--a"), AtomId(1));
    assert_eq!(pool.lookup_atom("--a"), Some(AtomId(1)));
}

fn checkpoint_heads(index: &CustomPropIndex) -> usize {
    index
        .checkpoints
        .keys()
        .filter(|(_, name)| *name == AtomId::EMPTY)
        .count()
}

#[test]
fn checkpoints_build_lazily_for_hot_deep_chains() {
    let mut pool = StylePool::new();
    let mut head = CustomPropsId(0);
    let mut names = Vec::new();
    for index in 0..64u32 {
        let name = pool.intern_atom(&format!("--var-{index}"));
        names.push(name);
        head = pool.set_custom_prop(head, name, format!("value-{index}"));
    }
    assert!(pool.custom_prop_index.borrow().checkpoints.is_empty());
    let oldest = names[0];
    assert_eq!(pool.get_custom_prop(head, oldest), Some("value-0"));
    assert!(pool.custom_prop_index.borrow().checkpoints.is_empty());
    assert_eq!(pool.get_custom_prop(head, oldest), Some("value-0"));
    assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
    let missing = pool.intern_atom("--missing");
    assert_eq!(pool.get_custom_prop(head, missing), None);
    assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
    let child = pool.set_custom_prop(head, missing, "child");
    assert_eq!(pool.get_custom_prop(child, oldest), Some("value-0"));
    assert_eq!(pool.get_custom_prop(child, missing), Some("child"));
    assert_eq!(checkpoint_heads(&pool.custom_prop_index.borrow()), 1);
}

#[test]
fn serializes_standard_and_custom_properties() {
    let mut pool = StylePool::new();
    let initial = StyleId::INITIAL;
    let cases = [
        ("display", "inline"),
        ("width", "auto"),
        ("font-size", "16px"),
        ("line-height", "normal"),
        ("z-index", "auto"),
        ("color", "rgb(0, 0, 0)"),
        ("background-color", "rgba(0, 0, 0, 0)"),
        ("opacity", "1"),
        ("visibility", "visible"),
        ("flex-direction", "row"),
        ("overflow-x", "visible"),
        ("margin-top", "0px"),
        ("border-top-style", "none"),
        ("outline-color", "rgb(0, 0, 0)"),
    ];
    for (name, expected) in cases {
        assert_eq!(
            pool.serialize_property(initial, name).as_deref(),
            Some(expected),
            "{name}"
        );
    }
    assert_eq!(pool.serialize_property(initial, "unknown-prop"), None);

    let mut style = pool.inherit_from(initial);
    style.display = DisplayMode::Flex;
    style.width = LengthPctAuto::Calc {
        px: 10.0,
        pct: 50.0,
    };
    let accent = pool.intern_atom("--accent");
    style.custom_props = pool.set_custom_prop(CustomPropsId(0), accent, "rebeccapurple");
    style.paint = pool.intern_paint(PaintStyle {
        color: ColorRef::from_rgba8(Rgba8::rgba(255, 0, 0, 128)),
        ..PaintStyle::default()
    });
    let id = pool.intern_box(style);
    let cases = [
        ("display", "flex"),
        ("width", "calc(50% + 10px)"),
        ("color", "rgba(255, 0, 0, 0.5)"),
        ("--accent", "rebeccapurple"),
        ("DISPLAY", "flex"),
    ];
    for (name, expected) in cases {
        assert_eq!(
            pool.serialize_property(id, name).as_deref(),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn cold_pools_defer_hash_tables_until_non_initial_values() {
    let mut pool = StylePool::new();
    assert_eq!(pool.intern_ext(ExtStyle::default()), ExtId(0));
    assert!(pool.cold.is_none());
    let fonts = pool.intern_font_families(vec!["Arial".to_owned()]);
    assert_ne!(fonts, FontFamilyId(0));
    let Some(cold) = pool.cold.as_ref() else {
        panic!("font family interning must allocate cold pools");
    };
    assert!(cold.grids.slots.is_empty());
    assert!(cold.effects.slots.is_empty());
    assert!(cold.exts.inner.slots.is_empty());
    assert!(!cold.font_families.slots.is_empty());
    assert_eq!(pool.font_families(fonts), ["Arial".to_owned()].as_slice());
}

#[test]
fn pool_atom_tables_skip_ci_hashes_and_keep_ext_initials() {
    let mut pool = StylePool::new();
    let name = pool.intern_atom("--accent");
    let head = pool.set_custom_prop(CustomPropsId(0), name, "red");
    let atoms = pool.atoms.0.as_ref().expect("atom table");
    assert!(atoms.ci_hashes().is_empty());
    let values = pool.custom_prop_values.0.as_ref().expect("value table");
    assert!(values.ci_hashes().is_empty());
    pool.cache_ext_initial(PropertyId::Isolation, ExtValue::Keyword("isolate"));
    pool.release_lookup_tables();
    assert_eq!(pool.get_custom_prop(head, name), Some("red"));
    assert_eq!(pool.lookup_atom("--accent"), Some(name));
    assert_eq!(pool.set_custom_prop(CustomPropsId(0), name, "red"), head);
    assert_eq!(
        pool.ext_initial_cached(PropertyId::Isolation),
        Some(ExtValue::Keyword("isolate"))
    );
}

#[test]
fn release_lookup_tables_preserves_and_reinterns() {
    let mut pool = StylePool::new();
    let accent = pool.intern_atom("--accent");
    let custom = pool.set_custom_prop(CustomPropsId(0), accent, "red");
    let rare = RareLayout {
        inset: [LengthPctAuto::Px(3.0); 4],
        ..RareLayout::default()
    };
    let rare_id = pool.intern_rare_layout(rare);
    let paint = PaintStyle {
        color: ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255)),
        ..PaintStyle::default()
    };
    let paint_id = pool.intern_paint(paint);
    let ext = ExtStyle(Box::new([(
        PropertyId::Isolation,
        ExtValue::Keyword("isolate"),
    )]));
    let ext_id = pool.intern_ext(ext.clone());
    let fonts = vec!["Arial".to_owned()];
    let fonts_id = pool.intern_font_families(fonts.clone());
    let grid = grid::GridStyle::default();
    let grid_id = pool.intern_grid(grid.clone());
    let effects = effects_with_blur(2.0);
    let effects_id = pool.intern_effects(effects.clone());
    let mut boxed = pool.inherit_from(StyleId::INITIAL);
    boxed.display = DisplayMode::Block;
    boxed.custom_props = custom;
    boxed.rare_layout = rare_id;
    boxed.padding = [LengthPct::Px(3.0); 4];
    boxed.paint = paint_id;
    boxed.ext = ext_id;
    let box_id = pool.intern_box(boxed);
    pool.release_lookup_tables();
    assert!(pool.custom_props.slots.is_empty());
    assert_eq!(pool.get(box_id).display, DisplayMode::Block);
    assert_eq!(pool.get(box_id).padding, [LengthPct::Px(3.0); 4]);
    assert_eq!(
        pool.paint(paint_id).color,
        ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255))
    );
    assert_eq!(pool.ext_style(ext_id), &ext);
    assert_eq!(pool.font_families(fonts_id), &fonts[..]);
    assert_eq!(pool.grid(grid_id), &grid);
    assert_eq!(pool.effects(effects_id), &effects);
    assert_eq!(pool.get_custom_prop(custom, accent), Some("red"));
    assert_eq!(
        pool.serialize_property(box_id, "--accent").as_deref(),
        Some("red")
    );
    assert_eq!(pool.lookup_atom("--accent"), Some(accent));
    assert_eq!(pool.intern_atom("--accent"), accent);
    assert_eq!(pool.intern_box(boxed), box_id);
    assert_eq!(pool.intern_rare_layout(rare), rare_id);
    assert_eq!(pool.intern_paint(paint), paint_id);
    assert_eq!(pool.intern_ext(ext), ext_id);
    assert_eq!(pool.intern_font_families(fonts), fonts_id);
    assert_eq!(pool.intern_grid(grid.clone()), grid_id);
    assert_eq!(pool.intern_effects(effects.clone()), effects_id);
    assert_eq!(
        pool.set_custom_prop(CustomPropsId(0), accent, "red"),
        custom
    );
    let custom2 = pool.set_custom_prop(CustomPropsId(0), accent, "blue");
    assert_ne!(custom2, custom);
    assert_eq!(pool.get_custom_prop(custom2, accent), Some("blue"));
}

#[test]
fn full_color_table_survives_release() {
    let mut pool = StylePool::new();
    let color = Color::from_options(
        crate::values::color::ColorSpace::Oklch,
        [Some(0.6), Some(0.2), Some(120.0)],
        Some(1.0),
    );
    let id = pool.intern_color(color);
    assert!(id.is_full());
    assert_eq!(pool.color_table_len(), 1);
    assert_eq!(pool.intern_color(color), id);
    assert_eq!(pool.color(id), color);
    pool.release_lookup_tables();
    assert_eq!(pool.color(id), color);
    assert_eq!(pool.color_table_len(), 1);
    assert_eq!(pool.intern_color(color), id);
}

#[test]
fn color_refs_never_collide_with_current_or_indices() {
    let mut pool = StylePool::new();
    let inputs = [
        [255, 255, 0, 0],
        [0, 0, 255, 255],
        [0, 255, 255, 0],
        [0, 255, 255, 0],
        [0, 0, 5, 0],
        [0, 5, 0, 0],
    ];
    let mut refs = Vec::new();
    for rgba in inputs {
        let color = Color::from_rgba8(rgba);
        let color_ref = pool.intern_color(color);
        assert!(!color_ref.is_current(), "{rgba:?}");
        assert_eq!(pool.color_rgba8(color_ref), Rgba8(rgba), "{rgba:?}");
        let mut out = String::new();
        pool.write_color(color_ref, &mut out);
        let mut expected = String::new();
        color.write(&mut expected);
        assert_eq!(out, expected, "{rgba:?}");
        refs.push(color_ref);
    }
    assert_eq!(refs[2], refs[3]);
    for (index, left) in refs.iter().enumerate() {
        for right in &refs[index + 1..] {
            if left != right {
                assert_ne!(pool.color_rgba8(*left), pool.color_rgba8(*right));
            }
        }
    }
    assert_eq!(pool.color_table_len(), 4);
}

#[test]
fn equal_colors_share_refs_and_full_table_falls_back() {
    let mut pool = StylePool::new();
    let color = Color::from_options(
        crate::values::color::ColorSpace::Oklch,
        [Some(0.6), Some(0.2), Some(120.0)],
        Some(1.0),
    );
    let first = pool.intern_color(color);
    assert!(first.is_full());
    assert_eq!(pool.intern_color(color), first);
    let other = Color::from_options(
        crate::values::color::ColorSpace::Oklch,
        [Some(0.5), Some(0.2), Some(120.0)],
        Some(1.0),
    );
    assert_ne!(pool.intern_color(other), first);
    let filled = Color::from_rgba8([0, 1, 1, 0]);
    let limit = pool.color_table_len() + 1;
    let stored = pool.intern_full_color_with_limit(filled, limit);
    assert!(stored.is_full());
    assert_eq!(pool.color_table_len(), limit);
    assert_eq!(pool.intern_full_color_with_limit(filled, limit), stored);
    assert_eq!(pool.intern_full_color_with_limit(color, limit), first);
    let overflow = Color::from_options(
        crate::values::color::ColorSpace::Oklch,
        [Some(0.4), Some(0.1), Some(60.0)],
        Some(1.0),
    );
    let expected = Rgba8(overflow.to_rgba8());
    let fallback = pool.intern_full_color_with_limit(overflow, limit);
    assert!(!fallback.is_full());
    assert!(!fallback.is_current());
    assert_eq!(fallback, ColorRef::from_rgba8(expected));
    assert_eq!(pool.color_rgba8(fallback), expected);
    assert_eq!(pool.color(fallback), Color::from_rgba8(expected.0));
}

#[test]
fn full_table_fallback_avoids_reserved_patterns() {
    let mut pool = StylePool::new();
    let limit = 1;
    let filled = Color::from_rgba8([0, 1, 1, 0]);
    assert!(pool.intern_full_color_with_limit(filled, limit).is_full());
    assert_eq!(pool.color_table_len(), 1);
    let reserved = Color::srgb_legacy(0, 255, 255, 0.001);
    assert_eq!(reserved.to_rgba8(), [0, 255, 255, 0]);
    assert!(!ColorRef::can_inline(Rgba8(reserved.to_rgba8())));
    assert_eq!(
        pool.intern_full_color_with_limit(reserved, limit),
        ColorRef::TRANSPARENT
    );
    let ordinary = Color::srgb_legacy(0, 0, 0, 0.293);
    let fallback = pool.intern_full_color_with_limit(ordinary, limit);
    assert_eq!(fallback, ColorRef::from_rgba8(Rgba8(ordinary.to_rgba8())));
    assert!(!fallback.is_full());
    assert!(!fallback.is_current());
    assert_eq!(pool.color_table_len(), 1);
}

fn deep_chain(pool: &mut StylePool, len: usize) -> (CustomPropsId, Vec<AtomId>) {
    let names: Vec<AtomId> = (0..len)
        .map(|i| pool.intern_atom(&format!("--chain-{i}")))
        .collect();
    let mut head = CustomPropsId(0);
    for (i, &name) in names.iter().enumerate() {
        head = pool.set_custom_prop(head, name, format!("v{i}"));
    }
    (head, names)
}

#[test]
fn checkpoints_stop_growing_at_the_entry_cap() {
    let mut pool = StylePool::new();
    let (base, chain) = deep_chain(&mut pool, 64);
    let probe = pool.intern_atom("--absent");
    let mut heads = Vec::new();
    for i in 0..1200 {
        let mut head = base;
        let val = format!("b{i}");
        for &cname in &chain[1..] {
            head = pool.set_custom_prop(head, cname, &val);
        }
        let name = pool.intern_atom(&format!("--head-{i}"));
        head = pool.set_custom_prop(head, name, format!("h{i}"));
        assert_eq!(pool.get_custom_prop(head, probe), None);
        assert_eq!(pool.get_custom_prop(head, probe), None);
        heads.push((head, name, i));
    }
    let (capped_len, capped_entries) = {
        let index = pool.custom_prop_index.borrow();
        assert!(!index.checkpoints.is_empty());
        assert!(index.checkpoint_entries <= MAX_CHECKPOINT_ENTRIES);
        (checkpoint_heads(&index), index.checkpoint_entries)
    };
    assert!(capped_len < heads.len());
    for i in 1200..1264 {
        let mut head = base;
        let val = format!("b{i}");
        for &cname in &chain[1..] {
            head = pool.set_custom_prop(head, cname, &val);
        }
        let name = pool.intern_atom(&format!("--head-{i}"));
        head = pool.set_custom_prop(head, name, format!("h{i}"));
        assert_eq!(pool.get_custom_prop(head, probe), None);
        assert_eq!(pool.get_custom_prop(head, probe), None);
    }
    {
        let index = pool.custom_prop_index.borrow();
        assert_eq!(checkpoint_heads(&index), capped_len);
        assert_eq!(index.checkpoint_entries, capped_entries);
    }
    for &(head, name, i) in &heads {
        assert_eq!(pool.get_custom_prop(head, chain[0]), Some("v0"));
        assert_eq!(
            pool.get_custom_prop(head, name),
            Some(format!("h{i}").as_str())
        );
    }
}

#[test]
fn release_lookup_tables_freezes_checkpoint_growth() {
    let mut pool = StylePool::new();
    let (base, chain) = deep_chain(&mut pool, 64);
    let probe = pool.intern_atom("--absent");
    let head_name = pool.intern_atom("--head");
    let head = pool.set_custom_prop(base, head_name, "hv");
    assert_eq!(pool.get_custom_prop(head, probe), None);
    assert_eq!(pool.get_custom_prop(head, probe), None);
    assert!(!pool.custom_prop_index.borrow().checkpoints.is_empty());
    pool.release_lookup_tables();
    {
        let index = pool.custom_prop_index.borrow();
        assert!(index.checkpoints_frozen);
        assert!(index.checkpoints.is_empty());
        assert!(index.deep_walks.is_empty());
        assert_eq!(index.checkpoint_entries, 0);
        assert_eq!(index.checkpoints.capacity(), 0);
        assert_eq!(index.deep_walks.capacity(), 0);
    }
    assert_eq!(pool.inherited_custom_cache.capacity(), 0);
    for _ in 0..4 {
        assert_eq!(pool.get_custom_prop(head, chain[0]), Some("v0"));
        assert_eq!(pool.get_custom_prop(head, probe), None);
    }
    let index = pool.custom_prop_index.borrow();
    assert!(index.checkpoints.is_empty());
    assert_eq!(index.checkpoints.capacity(), 0);
    assert!(index.deep_walks.is_empty());
    assert_eq!(index.deep_walks.capacity(), 0);
    assert_eq!(index.checkpoint_entries, 0);
}

#[test]
fn styles_keep_ids_across_table_growths() {
    let mut pool = StylePool::new();
    let mut ids = Vec::new();
    for i in 0..40 {
        let mut style = pool.inherit_from(StyleId::INITIAL);
        style.width = LengthPctAuto::Px(i as f32 + 1.0);
        ids.push(pool.intern_box(style));
    }
    for (i, &id) in ids.iter().enumerate() {
        let mut style = pool.inherit_from(StyleId::INITIAL);
        style.width = LengthPctAuto::Px(i as f32 + 1.0);
        assert_eq!(pool.intern_box(style), id);
    }
}

#[test]
fn table_growth_does_not_hash_items_again() {
    let mut fonts: Interner<Vec<String>, FontFamilyId> =
        Interner::with_initial_lazy(&INITIAL_FONT_FAMILY_NAMES);
    for i in 0..10 {
        fonts.intern_ref(&vec![format!("font-{i}")]);
    }
    crate::test_support::reset_work();
    for i in 10..20 {
        fonts.intern_ref(&vec![format!("font-{i}")]);
    }
    assert_eq!(crate::test_support::work(), 0);
}

#[test]
fn sibling_custom_prop_view_reuses_the_parent() {
    let mut pool = StylePool::new();
    let (a, b) = (pool.intern_atom("--a"), pool.intern_atom("--b"));
    let mut parent = CustomPropsId(0);
    for i in 0..40 {
        let value = if i % 2 == 0 { "red" } else { "blue" };
        parent = pool.set_custom_prop(parent, a, value);
    }
    pool.open_custom_prop_view(parent);
    crate::test_support::reset_work();
    let first = pool.set_custom_prop(parent, b, "blue");
    let second = pool.set_custom_prop(parent, b, "green");
    assert_eq!(crate::test_support::work(), 0);
    assert_eq!(pool.get_custom_prop(first, b), Some("blue"));
    assert_eq!(pool.get_custom_prop(second, b), Some("green"));
    assert_eq!(pool.get_custom_prop(parent, b), None);
}

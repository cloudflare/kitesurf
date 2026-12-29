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
        let name =
            packed_get(SHORTHAND_NAMES, &SHORTHAND_OFFSETS, &SHORTHAND_LENS, index).unwrap_or("");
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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Basic family: easy keyword and color longhands.

use super::syntax::rows;
use super::{ExtRow, Syntax, AUTO, IMAGE, LENGTH_NON_NEGATIVE, NONE, NONE_ALL};

pub static ROWS: &[ExtRow] = rows! {
    BackfaceVisibility => "visible", Syntax::Keywords(&["visible", "hidden"]);
    TransformBox => "view-box", Syntax::Keywords(&[
        "content-box",
        "border-box",
        "fill-box",
        "stroke-box",
        "view-box",
    ]);
    ColumnFill => "balance", Syntax::Keywords(&["balance", "auto", "balance-all"]);
    ColumnHeight => "auto", Syntax::OneOf(&[AUTO, LENGTH_NON_NEGATIVE]);
    ColumnWrap => "auto", Syntax::Keywords(&["auto", "nowrap", "wrap"]);
    ListStyleImage => "none", Syntax::OneOf(&[NONE, IMAGE]);
    ColumnSpan => "none", NONE_ALL;
    EmptyCells => "show", Syntax::Keywords(&["show", "hide"]);
    Hyphens => "manual", Syntax::Keywords(&["manual", "none", "auto"]);
    ImageRendering => "auto", Syntax::Keywords(&[
        "auto",
        "smooth",
        "high-quality",
        "crisp-edges",
        "pixelated",
        "-webkit-optimize-contrast",
    ]);
    Isolation => "auto", Syntax::Keywords(&["auto", "isolate"]);
    Resize => "none", Syntax::OneOf(&[
        Syntax::Alias(&[("auto", "both")]),
        Syntax::Keywords(&["none", "both", "horizontal", "vertical", "block", "inline"]),
    ]);
    ScrollBehavior => "auto", Syntax::Keywords(&["auto", "smooth"]);
    TextAlignLast => "auto", Syntax::Keywords(&[
        "auto", "start", "end", "left", "right", "center", "justify",
    ]);
    TransformStyle => "flat", Syntax::Keywords(&["flat", "preserve-3d"]);
    UserSelect => "auto", Syntax::Keywords(&["auto", "text", "none", "contain", "all"]);
};

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::cascade::{resolve_document, DocumentStyles};
    use crate::computed::{ColorRef, ComputedBox, ExtId, ExtStyle, PaintStyle, Rgba8, StylePool};
    use crate::conditional::eval_supports_condition;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, NodeId, TestDom};
    use crate::limits::{SandConfig, StyleLimits};
    use crate::properties::ext::ExtValue;
    use crate::properties::PropertyId;

    fn resolve_two(css: &str) -> (DocumentStyles, NodeId, NodeId) {
        let mut dom = TestDom::new();
        let root = NodeId(0);
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "parent");
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "child");
        dom.append_child(parent, child);
        let config = SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        (styles, parent, child)
    }

    fn ext_value(styles: &DocumentStyles, node: NodeId, prop: PropertyId) -> Option<&ExtValue> {
        let id = styles.style_for(node.as_usize());
        let boxed = styles.pool.get(id);
        styles.pool.ext_value(boxed.ext, prop)
    }

    fn serialized(styles: &DocumentStyles, node: NodeId, prop: &str) -> Option<String> {
        let id = styles.style_for(node.as_usize());
        styles.pool.serialize_property(id, prop)
    }

    fn paint_of(styles: &DocumentStyles, node: NodeId) -> PaintStyle {
        let id = styles.style_for(node.as_usize());
        *styles.pool.paint(styles.pool.get(id).paint)
    }

    #[test]
    fn full_colors_keep_their_precision() {
        for (decl, expected) in [
            ("color: rgba(0, 0, 0, 0.293)", "rgba(0, 0, 0, 0.293)"),
            ("color: rgba(0, 0, 0, 0.5)", "rgba(0, 0, 0, 0.5)"),
            ("color: rgba(0, 0, 0, 0.294)", "rgba(0, 0, 0, 0.294)"),
            (
                "background-color: color(display-p3 1 0 0)",
                "color(display-p3 1 0 0)",
            ),
            ("color: oklch(0.6 0.2 120)", "oklch(0.6 0.2 120)"),
            ("color: alpha(from red / none)", "color(srgb 1 0 0 / none)"),
        ] {
            let prop = decl.split(':').next().unwrap_or_default();
            let (styles, parent, _) = resolve_two(&format!(".parent {{ {decl} }}"));
            assert_eq!(
                serialized(&styles, parent, prop).as_deref(),
                Some(expected),
                "{decl}"
            );
        }
    }

    #[test]
    fn full_colors_inherit_and_reach_currentcolor() {
        let (styles, parent, child) =
            resolve_two(".parent { color: rgba(0, 0, 0, 0.293); caret-color: currentcolor; }");
        let expected = Some("rgba(0, 0, 0, 0.293)");
        assert_eq!(serialized(&styles, parent, "color").as_deref(), expected);
        assert_eq!(serialized(&styles, child, "color").as_deref(), expected);
        assert_eq!(
            serialized(&styles, child, "caret-color").as_deref(),
            expected
        );
        let child_paint = paint_of(&styles, child);
        assert!(child_paint.color.is_full());
        assert_eq!(
            styles.pool.color_rgba8(child_paint.color),
            Rgba8::rgba(0, 0, 0, 75)
        );
    }

    #[test]
    fn full_color_box_shadow_keeps_alpha() {
        let (styles, parent, _) =
            resolve_two(".parent { box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.293); }");
        assert_eq!(
            serialized(&styles, parent, "box-shadow").as_deref(),
            Some("rgba(0, 0, 0, 0.293) 0px 0px 0px 1px")
        );
    }

    #[test]
    fn ordinary_colors_need_no_table() {
        let (styles, parent, child) = resolve_two(
            ".parent { color: red; background-color: transparent; \
                       border-top-color: rgba(0, 0, 0, 0.5); \
                       border-right-color: rgb(1, 2, 3); } \
             .child { color: rgba(0, 0, 0, 0.5); }",
        );
        assert_eq!(styles.pool.color_table_len(), 0);
        let parent_paint = paint_of(&styles, parent);
        assert!(!parent_paint.color.is_full());
        assert_eq!(
            parent_paint.color,
            ColorRef::from_rgba8(Rgba8::rgba(255, 0, 0, 255))
        );
        assert_eq!(parent_paint.background_color, ColorRef::TRANSPARENT);
        assert_eq!(
            parent_paint.border_color[0],
            ColorRef::from_rgba8(Rgba8::rgba(0, 0, 0, 128))
        );
        assert_eq!(
            parent_paint.border_color[1],
            ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255))
        );
        assert_eq!(
            paint_of(&styles, child).color,
            ColorRef::from_rgba8(Rgba8::rgba(0, 0, 0, 128))
        );
    }

    #[test]
    fn full_color_serializes_across_properties() {
        let (styles, parent, child) = resolve_two(
            ".parent { color: rgba(0, 0, 0, 0.293); \
                       background-color: rgba(0, 0, 0, 0.293); \
                       border-color: rgba(0, 0, 0, 0.293); \
                       box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.293); \
                       caret-color: currentcolor; }",
        );
        let expected = Some("rgba(0, 0, 0, 0.293)");
        for prop in [
            "color",
            "background-color",
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
            "box-shadow",
            "caret-color",
        ] {
            let want = if prop == "box-shadow" {
                Some("rgba(0, 0, 0, 0.293) 0px 0px 0px 1px")
            } else {
                expected
            };
            assert_eq!(
                serialized(&styles, parent, prop).as_deref(),
                want,
                "parent {prop}"
            );
        }
        for prop in ["color", "border-top-color", "caret-color"] {
            assert_eq!(
                serialized(&styles, child, prop).as_deref(),
                expected,
                "child {prop}"
            );
        }
    }

    #[test]
    fn cascade_and_serialization() {
        let (styles, parent, child) = resolve_two(
            ".parent { isolation: isolate; image-rendering: pixelated; transform-box: border-box; }",
        );
        assert_eq!(
            ext_value(&styles, parent, PropertyId::Isolation),
            Some(&ExtValue::Keyword("isolate"))
        );
        assert_eq!(
            serialized(&styles, parent, "isolation").as_deref(),
            Some("isolate")
        );
        assert_eq!(
            serialized(&styles, parent, "image-rendering").as_deref(),
            Some("pixelated")
        );
        assert_eq!(
            serialized(&styles, parent, "transform-box").as_deref(),
            Some("border-box")
        );
        assert_eq!(
            serialized(&styles, child, "isolation").as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn inheritance_on_and_off() {
        let (styles, parent, child) = resolve_two(".parent { hyphens: auto; isolation: isolate; }");
        assert_eq!(
            ext_value(&styles, parent, PropertyId::Hyphens),
            Some(&ExtValue::Keyword("auto"))
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::Hyphens),
            Some(&ExtValue::Keyword("auto"))
        );
        assert_eq!(ext_value(&styles, child, PropertyId::Isolation), None);
    }

    #[test]
    fn wide_keywords_and_var() {
        let (styles, _, child) = resolve_two(
            ".parent { hyphens: auto; isolation: isolate; } \
             .child { hyphens: initial; isolation: inherit; }",
        );
        assert_eq!(ext_value(&styles, child, PropertyId::Hyphens), None);
        assert_eq!(
            serialized(&styles, child, "hyphens").as_deref(),
            Some("manual")
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::Isolation),
            Some(&ExtValue::Keyword("isolate"))
        );
        let (styles, _, child) = resolve_two(
            ".parent { hyphens: auto; isolation: isolate; } \
             .child { hyphens: unset; isolation: unset; }",
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::Hyphens),
            Some(&ExtValue::Keyword("auto"))
        );
        assert_eq!(ext_value(&styles, child, PropertyId::Isolation), None);
        let (styles, _, child) = resolve_two(
            ".parent { hyphens: auto; isolation: isolate; } \
             .child { hyphens: revert; isolation: revert; }",
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::Hyphens),
            Some(&ExtValue::Keyword("auto"))
        );
        assert_eq!(ext_value(&styles, child, PropertyId::Isolation), None);
        let (styles, parent, _) = resolve_two(".parent { --iso: isolate; isolation: var(--iso); }");
        assert_eq!(
            ext_value(&styles, parent, PropertyId::Isolation),
            Some(&ExtValue::Keyword("isolate"))
        );
    }

    #[test]
    fn currentcolor_serializes_as_own_color_and_inherits() {
        let (styles, parent, child) = resolve_two(
            ".parent { color: rgb(255, 0, 0); caret-color: currentcolor; } \
             .child { color: rgb(0, 0, 255); }",
        );
        assert_eq!(
            ext_value(&styles, parent, PropertyId::CaretColor),
            Some(&ExtValue::Color(ColorRef::CURRENT))
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::CaretColor),
            Some(&ExtValue::Color(ColorRef::CURRENT))
        );
        assert_eq!(
            serialized(&styles, parent, "caret-color").as_deref(),
            Some("rgb(255, 0, 0)")
        );
        assert_eq!(
            serialized(&styles, child, "caret-color").as_deref(),
            Some("rgb(0, 0, 255)")
        );
        let (styles, parent, _) =
            resolve_two(".parent { color: rgb(0, 255, 0); caret-color: auto; }");
        assert_eq!(
            serialized(&styles, parent, "caret-color").as_deref(),
            Some("rgb(0, 255, 0)")
        );
    }

    #[test]
    fn wide_gamut_color_serializes_and_inherits() {
        let (styles, parent, child) = resolve_two(".parent { color: color(srgb 0.1 0.1 0.1); }");
        assert_eq!(
            serialized(&styles, parent, "color").as_deref(),
            Some("color(srgb 0.1 0.1 0.1)")
        );
        assert_eq!(
            serialized(&styles, parent, "caret-color").as_deref(),
            Some("color(srgb 0.1 0.1 0.1)")
        );
        assert_eq!(
            serialized(&styles, parent, "column-rule-color").as_deref(),
            Some("color(srgb 0.1 0.1 0.1)")
        );
        assert_eq!(
            serialized(&styles, child, "color").as_deref(),
            Some("color(srgb 0.1 0.1 0.1)")
        );
        let (styles, parent, _) = resolve_two(".parent { color: alpha(from red / 0.5); }");
        assert_eq!(
            serialized(&styles, parent, "color").as_deref(),
            Some("color(srgb 1 0 0 / 0.5)")
        );
        let (styles, parent, child) =
            resolve_two(".parent { color: color(srgb 1 0 0 / 0.5); } .child { color: blue; }");
        let parent_paint = styles
            .pool
            .paint(styles.pool.get(styles.style_for(parent.as_usize())).paint);
        let child_paint = styles
            .pool
            .paint(styles.pool.get(styles.style_for(child.as_usize())).paint);
        assert!(parent_paint.color.is_full());
        assert!(!child_paint.color.is_full());
        assert_eq!(
            serialized(&styles, parent, "color").as_deref(),
            Some("color(srgb 1 0 0 / 0.5)")
        );
        assert_eq!(
            serialized(&styles, child, "color").as_deref(),
            Some("rgb(0, 0, 255)")
        );
    }

    #[test]
    fn no_ext_value_has_no_entry_and_box_stays_small() {
        let (styles, parent, _) = resolve_two(".parent { color: red; }");
        let id = styles.style_for(parent.as_usize());
        let boxed = styles.pool.get(id);
        assert_eq!(boxed.ext, ExtId(0));
        assert!(styles.pool.ext_style(boxed.ext).0.is_empty());
        let mut pool = StylePool::new();
        assert_eq!(pool.intern_ext(ExtStyle::default()), ExtId(0));
        assert_eq!(std::mem::size_of::<ExtId>(), std::mem::size_of::<u32>());
        assert!(std::mem::size_of::<ComputedBox>() <= 200);
        assert!(std::mem::size_of::<PaintStyle>() <= 180);
        assert!(!ROWS.is_empty());
    }

    #[test]
    fn compat_basic_keywords() {
        let (styles, parent, _) =
            resolve_two(".parent { image-rendering: -webkit-optimize-contrast; resize: auto; }");
        assert_eq!(
            serialized(&styles, parent, "image-rendering").as_deref(),
            Some("-webkit-optimize-contrast")
        );
        assert_eq!(
            serialized(&styles, parent, "resize").as_deref(),
            Some("both")
        );
    }

    #[test]
    fn border_spacing_components_inherit_from_the_parent() {
        let (styles, _, child) = resolve_two(
            ".parent { border-spacing: 4px 6px; } \
             .child { border-spacing: 9px; -webkit-border-horizontal-spacing: inherit; }",
        );
        assert_eq!(
            serialized(&styles, child, "-webkit-border-horizontal-spacing").as_deref(),
            Some("4px")
        );
        assert_eq!(
            serialized(&styles, child, "-webkit-border-vertical-spacing").as_deref(),
            Some("9px")
        );
    }

    #[test]
    fn resize_keeps_logical_keywords() {
        for (decl, expected) in [
            ("resize: block", "block"),
            ("resize: inline", "inline"),
            ("resize: horizontal", "horizontal"),
        ] {
            let (styles, parent, _) = resolve_two(&format!(".parent {{ {decl} }}"));
            let prop = "resize";
            assert_eq!(serialized(&styles, parent, prop).as_deref(), Some(expected));
        }
    }
    #[test]
    fn supports_checks_ext_values() {
        let limits = StyleLimits::default();
        assert!(eval_supports_condition("(isolation: isolate)", &limits));
        assert!(!eval_supports_condition("(isolation: bogus)", &limits));
        assert!(eval_supports_condition("(isolation: var(--x))", &limits));
    }

    #[test]
    fn webkit_hyphens_is_unknown_as_in_chrome() {
        let limits = StyleLimits::default();
        assert!(!eval_supports_condition("(-webkit-hyphens: none)", &limits));
        assert!(eval_supports_condition("(hyphens: none)", &limits));
        let tailwind = "((-webkit-hyphens: none) and (not (margin-trim: inline))) \
            or ((-moz-orient: inline) and (not (color: rgb(from red r g b))))";
        assert!(!eval_supports_condition(tailwind, &limits));
        let (styles, parent, _) = resolve_two(".parent { -webkit-hyphens: none }");
        assert_eq!(ext_value(&styles, parent, PropertyId::Hyphens), None);
        let (styles, parent, _) = resolve_two(".parent { hyphens: none }");
        assert_eq!(
            ext_value(&styles, parent, PropertyId::Hyphens),
            Some(&ExtValue::Keyword("none"))
        );
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Basic family: easy keyword and color longhands.

use super::{ExtRow, Syntax};
use crate::properties::PropertyId;

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::BackfaceVisibility,
        initial: "visible",
        syntax: &Syntax::Keywords(&["visible", "hidden"]),
    },
    ExtRow {
        id: PropertyId::TransformBox,
        initial: "view-box",
        syntax: &Syntax::Keywords(&[
            "content-box",
            "border-box",
            "fill-box",
            "stroke-box",
            "view-box",
        ]),
    },
    ExtRow {
        id: PropertyId::ColumnFill,
        initial: "balance",
        syntax: &Syntax::Keywords(&["balance", "auto", "balance-all"]),
    },
    ExtRow {
        id: PropertyId::ColumnHeight,
        initial: "auto",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::Length { min: 0.0 }]),
    },
    ExtRow {
        id: PropertyId::ColumnWrap,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "nowrap", "wrap"]),
    },
    ExtRow {
        id: PropertyId::ListStyleImage,
        initial: "none",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["none"]), Syntax::Image]),
    },
    ExtRow {
        id: PropertyId::ColumnSpan,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "all"]),
    },
    ExtRow {
        id: PropertyId::EmptyCells,
        initial: "show",
        syntax: &Syntax::Keywords(&["show", "hide"]),
    },
    ExtRow {
        id: PropertyId::Hyphens,
        initial: "manual",
        syntax: &Syntax::Keywords(&["manual", "none", "auto"]),
    },
    ExtRow {
        id: PropertyId::ImageRendering,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Alias(&[("-moz-crisp-edges", "crisp-edges")]),
            Syntax::Keywords(&["auto", "smooth", "high-quality", "crisp-edges", "pixelated"]),
        ]),
    },
    ExtRow {
        id: PropertyId::Isolation,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "isolate"]),
    },
    ExtRow {
        id: PropertyId::Resize,
        initial: "none",
        syntax: &Syntax::AxisAliases {
            horizontal: &[
                ("none", "none"),
                ("both", "both"),
                ("horizontal", "horizontal"),
                ("vertical", "vertical"),
                ("inline", "horizontal"),
                ("block", "vertical"),
            ],
            vertical: &[
                ("none", "none"),
                ("both", "both"),
                ("horizontal", "horizontal"),
                ("vertical", "vertical"),
                ("inline", "vertical"),
                ("block", "horizontal"),
            ],
        },
    },
    ExtRow {
        id: PropertyId::ScrollBehavior,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "smooth"]),
    },
    ExtRow {
        id: PropertyId::TextAlignLast,
        initial: "auto",
        syntax: &Syntax::Keywords(&[
            "auto",
            "start",
            "end",
            "left",
            "right",
            "center",
            "justify",
            "match-parent",
        ]),
    },
    ExtRow {
        id: PropertyId::TransformStyle,
        initial: "flat",
        syntax: &Syntax::Keywords(&["flat", "preserve-3d"]),
    },
    ExtRow {
        id: PropertyId::UserSelect,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "text", "none", "contain", "all"]),
    },
];

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::cascade::{resolve_document, DocumentStyles};
    use crate::computed::{ComputedBox, ExtId, ExtStyle, StylePool};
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
            Some(&ExtValue::Color(None))
        );
        assert_eq!(
            ext_value(&styles, child, PropertyId::CaretColor),
            Some(&ExtValue::Color(None))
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
        assert!(parent_paint.color_full.is_some());
        assert!(child_paint.color_full.is_none());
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
        assert!(!ROWS.is_empty());
    }

    #[test]
    fn supports_checks_ext_values() {
        let limits = StyleLimits::default();
        assert!(eval_supports_condition("(isolation: isolate)", &limits));
        assert!(!eval_supports_condition("(isolation: bogus)", &limits));
        assert!(eval_supports_condition("(isolation: var(--x))", &limits));
    }
}

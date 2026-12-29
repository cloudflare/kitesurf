// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Image URLs, font-family names, pseudo changes and image equality from a Sand style.

use rustc_hash::FxHashSet;
use sand::cascade::apply::parse;
use sand::cascade::damage::{style_damage, StyleDamage};
use sand::computed::bg_filters::BgImage;
use sand::computed::{ComputedBox, Content, ContentItem, DisplayMode, PositionKind, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use super::box_style;

fn is_list_item(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::ListItem
            | DisplayMode::FlowRootListItem
            | DisplayMode::InlineListItem
            | DisplayMode::InlineFlowRootListItem
    )
}

/// The `url()` images of `content` before the alternative text.
pub(crate) fn collect_content_urls(pool: &StylePool, style: StyleId, urls: &mut Vec<String>) {
    let box_ = pool.get(style);
    let rare = pool.rare_layout(box_.rare_layout);
    let Content::Items { items, .. } = pool.content(rare.content) else {
        return;
    };
    for item in items {
        if let ContentItem::Url(url) = item {
            urls.push(url.clone());
        }
    }
}

fn collect_image_urls(images: &[BgImage], urls: &mut Vec<String>) {
    for image in images {
        if let BgImage::Url(url) = image {
            urls.push(url.clone());
        }
    }
}

fn collect_ext_image_urls(value: Option<&ExtValue>, urls: &mut Vec<String>) {
    match value {
        Some(ExtValue::Image(image)) => {
            collect_image_urls(std::slice::from_ref(image.as_ref()), urls);
        }
        Some(ExtValue::List { items, .. }) => {
            for item in items.iter() {
                if let ExtValue::Image(image) = item {
                    collect_image_urls(std::slice::from_ref(image.as_ref()), urls);
                }
            }
        }
        _ => {}
    }
}

/// The `url()` images of `background-image`, `border-image-source` and `mask-image`.
pub(crate) fn collect_background_urls(pool: &StylePool, style: StyleId, urls: &mut Vec<String>) {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    collect_image_urls(&pool.effects(paint.effects).background_images, urls);
    collect_ext_image_urls(
        pool.ext_value(box_.ext, PropertyId::BorderImageSource),
        urls,
    );
    collect_ext_image_urls(pool.ext_value(box_.ext, PropertyId::MaskImage), urls);
}

/// The `list-style-image` URL of a list item. The property inherits, so every descendant has the
/// value too, but only a list item has a marker to draw it in.
pub(crate) fn marker_image_url(pool: &StylePool, style: StyleId) -> Option<&str> {
    let box_ = pool.get(style);
    if !is_list_item(box_.display) {
        return None;
    }
    let ExtValue::Image(image) = pool.ext_value(box_.ext, PropertyId::ListStyleImage)? else {
        return None;
    };
    match image.as_ref() {
        BgImage::Url(url) => Some(url),
        _ => None,
    }
}

/// Adds the style's marker image URL to `urls` and remembers it as a marker image.
pub(crate) fn push_marker_image_url(
    pool: &StylePool,
    style: StyleId,
    urls: &mut Vec<String>,
    marker_image_urls: &mut FxHashSet<String>,
) {
    let Some(url) = marker_image_url(pool, style) else {
        return;
    };
    if !marker_image_urls.contains(url) {
        marker_image_urls.insert(url.to_string());
    }
    urls.push(url.to_string());
}

/// Whether the style names one of `names` as a font family, ignoring generic families.
pub(crate) fn computed_names_family(pool: &StylePool, style: StyleId, names: &[String]) -> bool {
    let box_ = pool.get(style);
    pool.font_families(box_.font_family)
        .iter()
        .filter(|entry| parse::generic_family(entry).is_none())
        .any(|entry| {
            let name = parse::family_name(entry);
            names
                .iter()
                .any(|family| family.eq_ignore_ascii_case(&name))
        })
}

/// Whether two Sand styles name the same images, as the primary style comparison does.
pub(crate) fn same_images(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    if old == new {
        return true;
    }
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let same_ext = |prop| pool.ext_value(old_box.ext, prop) == pool.ext_value(new_box.ext, prop);
    let old_effects = pool.effects(pool.paint(old_box.paint).effects);
    let new_effects = pool.effects(pool.paint(new_box.paint).effects);
    let old_content = pool.rare_layout(old_box.rare_layout).content;
    let new_content = pool.rare_layout(new_box.rare_layout).content;
    old_effects.background_images == new_effects.background_images
        && old_content == new_content
        && same_ext(PropertyId::BorderImageSource)
        && same_ext(PropertyId::MaskImage)
        && same_ext(PropertyId::ListStyleImage)
        && same_ext(PropertyId::CounterIncrement)
        && same_ext(PropertyId::CounterReset)
        && same_ext(PropertyId::CounterSet)
        && !is_list_item(new_box.display)
}

/// What a restyled pseudo-element asks for, from least to most. The ink of its element covers a
/// `Near` box, but may not cover a `Far` one, whose containing block can be further out.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PseudoChange {
    None,
    Near,
    Far,
    Layout,
}

/// Whether the restyle changes what layout reads from the box, besides paint.
fn layout_reads_box(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let appearance = |box_: &ComputedBox| pool.ext_value(box_.ext, PropertyId::Appearance);
    if appearance(old_box) != appearance(new_box) {
        return true;
    }
    box_style(pool, old) != box_style(pool, new)
}

pub(crate) fn pseudo_change(
    pool: &StylePool,
    origin: StyleId,
    old: Option<StyleId>,
    new: Option<StyleId>,
) -> PseudoChange {
    let (old, new) = match (old, new) {
        (None, None) => return PseudoChange::None,
        (Some(old), Some(new)) => (old, new),
        _ => return PseudoChange::Layout,
    };
    match style_damage(pool, old, new) {
        StyleDamage::None => PseudoChange::None,
        StyleDamage::Repaint if !layout_reads_box(pool, old, new) => {
            if is_near_pseudo(pool, origin, new) {
                PseudoChange::Near
            } else {
                PseudoChange::Far
            }
        }
        _ => PseudoChange::Layout,
    }
}

/// Whether the box of a pseudo-element is in that of its element. One that is placed can be in any
/// box further out.
pub fn is_near_pseudo(pool: &StylePool, origin: StyleId, pseudo: StyleId) -> bool {
    match pool.get(pseudo).position {
        PositionKind::Absolute => pool.get(origin).position != PositionKind::Static,
        PositionKind::Fixed => false,
        _ => pool.get(origin).display != DisplayMode::Contents,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sand::cascade::DocumentStyles;
    use super::PseudoChange::{Far, Layout, Near, None as Unchanged};
    use sand::selectors::PseudoElement as SandPseudo;
    use wave_dom::{Document, NodeId};

    fn find(doc: &Document, selector: &str) -> NodeId {
        doc.query_selector(doc.root(), selector)
            .expect("sel")
            .expect("node")
    }

    #[test]
    fn urls_match_stylo() {
        let set = "background-image:image-set(url(https://a/h) 1x)";
        let cases = [
            ("", &[][..], &[][..], None),
            ("content:url(https://a/a)", &["https://a/a"], &[], None),
            (
                "background-image:url(https://a/c), url(https://a/d)",
                &[],
                &["https://a/c", "https://a/d"],
                None,
            ),
            (
                "border-image-source:url(https://a/e)",
                &[],
                &["https://a/e"],
                None,
            ),
            (
                "mask-image:url(https://a/f), url(https://a/g)",
                &[],
                &["https://a/f", "https://a/g"],
                None,
            ),
            (set, &[], &[], None),
            (
                "display:list-item;list-style-image:url(https://a/j)",
                &[],
                &[],
                Some("https://a/j"),
            ),
        ];
        for (decl, content_exp, bg_exp, marker_exp) in cases {
            let html = format!("<div style=\"{decl}\"></div>");
            let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
            let style = styles.style_for(find(&doc, "div").index() as usize);
            let pool = &styles.pool;
            let (mut content, mut background) = (Vec::new(), Vec::new());
            collect_content_urls(pool, style, &mut content);
            collect_background_urls(pool, style, &mut background);
            assert_eq!(content, content_exp, "{html}");
            assert_eq!(background, bg_exp, "{html}");
            assert_eq!(marker_image_url(pool, style), marker_exp, "{html}");
            let (mut urls, mut markers) = (Vec::new(), FxHashSet::default());
            push_marker_image_url(pool, style, &mut urls, &mut markers);
            let expected: Vec<String> = marker_exp.iter().map(|url| url.to_string()).collect();
            assert_eq!(urls, expected, "{html}");
            assert_eq!(markers.len(), marker_exp.map_or(0, |_| 1), "{html}");
        }
    }

    #[test]
    fn family_names_match_stylo() {
        let cases: [(&str, &[&str], bool); 4] = [
            ("", &["serif"], false),
            ("font-family:Foo, Bar", &["BAR"], true),
            ("font-family:serif", &["serif"], false),
            ("font-family:'My Font', sans-serif", &["My Font"], true),
        ];
        for (decl, names, expected) in cases {
            let html = format!("<div style=\"{decl}\"></div>");
            let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
            let style = styles.style_for(find(&doc, "div").index() as usize);
            let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
            let got = computed_names_family(&styles.pool, style, &names);
            assert_eq!(got, expected, "{html}");
        }
    }

    #[test]
    fn same_images_matches_stylo() {
        let bg_a = "background:url(data:,a)";
        let bg_b = "background:url(data:,b)";
        let border_a = "border-image-source:url(data:,a)";
        let border_b = "border-image-source:url(data:,b)";
        let mask_a = "mask-image:url(data:,a)";
        let mask_b = "mask-image:url(data:,b)";
        let list_a = "list-style-image:url(data:,a)";
        let list_b = "list-style-image:url(data:,b)";
        let cases = [
            (bg_a, bg_a, true),
            (bg_a, bg_b, false),
            (border_a, border_b, false),
            (mask_a, mask_b, false),
            (list_a, list_b, false),
            ("color:red", "color:blue", true),
            ("display:list-item", "display:block", true),
            ("display:block", "display:list-item", false),
        ];
        for (old_decl, new_decl, expected) in cases {
            let html = format!(
                "<style>.old {{{old_decl}}} .new {{{new_decl}}}</style><div class=\"old\"></div><div class=\"new\"></div>"
            );
            let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
            let old_style = styles.style_for(find(&doc, ".old").index() as usize);
            let new_style = styles.style_for(find(&doc, ".new").index() as usize);
            let got = same_images(&styles.pool, old_style, new_style);
            assert_eq!(got, expected, "{old_decl} -> {new_decl}");
        }
    }

    fn pseudo_pair(
        origin: &str,
        old_decl: &str,
        new_decl: &str,
    ) -> (Document, DocumentStyles, NodeId, NodeId, StyleId, StyleId) {
        let html = format!(
            "<style>.old, .new {{{origin}}} .old::before {{content:\"x\";{old_decl}}} \
             .new::before {{content:\"x\";{new_decl}}}</style>\
             <div class=\"old\"></div><div class=\"new\"></div>"
        );
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
        let old_node = find(&doc, ".old");
        let new_node = find(&doc, ".new");
        let old_style = styles
            .pseudo_style_for(old_node.index() as usize, SandPseudo::Before)
            .expect("old");
        let new_style = styles
            .pseudo_style_for(new_node.index() as usize, SandPseudo::Before)
            .expect("new");
        (doc, styles, old_node, new_node, old_style, new_style)
    }

    #[test]
    fn pseudo_changes_match_stylo() {
        let pos_static = "position:static";
        let pos_fixed = "position:fixed";
        let abs_a = "position:absolute;color:red";
        let abs_b = "position:absolute;color:blue";
        let cases = [
            ("", "", "", Unchanged, true),
            ("", "color:red", "color:blue", Near, true),
            ("", abs_a, abs_b, Far, false),
            ("position:relative", abs_a, abs_b, Near, true),
            ("", "width:10px", "width:20px", Layout, true),
            ("", "opacity:0.5", "opacity:1", Layout, true),
            ("", pos_static, pos_fixed, Layout, false),
        ];
        for (origin, old_decl, new_decl, expected, near_exp) in cases {
            let (_, styles, _, new_node, old_style, new_style) =
                pseudo_pair(origin, old_decl, new_decl);
            let origin_style = styles.style_for(new_node.index() as usize);
            let got = pseudo_change(&styles.pool, origin_style, Some(old_style), Some(new_style));
            assert_eq!(got, expected, "{old_decl} -> {new_decl}");
            let near = is_near_pseudo(&styles.pool, origin_style, new_style);
            assert_eq!(near, near_exp, "{old_decl} -> {new_decl}");
        }
    }

    #[test]
    fn pseudo_change_handles_presence_and_contents() {
        let html = "<style>.a::before { content: \"x\"; color: red } .b { display: contents }</style><div class=\"a\"></div><div class=\"b\"></div>";
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
        let (a, b) = (find(&doc, ".a"), find(&doc, ".b"));
        let a_style = styles.style_for(a.index() as usize);
        let b_style = styles.style_for(b.index() as usize);
        let a_pseudo = styles
            .pseudo_style_for(a.index() as usize, SandPseudo::Before)
            .expect("a");
        let pool = &styles.pool;
        let changes = (
            pseudo_change(pool, a_style, None, None),
            pseudo_change(pool, a_style, None, Some(a_pseudo)),
            pseudo_change(pool, a_style, Some(a_pseudo), None),
        );
        assert_eq!(changes, (Unchanged, Layout, Layout));
        assert!(is_near_pseudo(pool, a_style, a_pseudo));
        assert!(!is_near_pseudo(pool, b_style, a_pseudo));
    }
}

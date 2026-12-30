// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG images whose content follows the size at which they are drawn. Without a viewBox, the
//! image is the viewport that percentages refer to, so no single tree can serve every size.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::{
    parse_usvg, rewrite_root_tag, root_tag_bounds, svg_image_href_resolver, SvgFontResolver,
    SvgViewport,
};
use crate::resources::fonts::with_wave_font_registry;

const MAX_SIZES: usize = 32;

/// The source of such an image, with a tree for each size that was drawn. Tiles of a background
/// and repaints of a page ask for the same few sizes again and again.
pub(crate) struct RelativeSvg {
    source: String,
    root_style: String,
    options: usvg::Options,
    trees: RefCell<HashMap<[u32; 2], Arc<usvg::Tree>>>,
}

impl RelativeSvg {
    pub(super) fn new(source: String, root_style: &str, options: usvg::Options) -> Self {
        Self {
            source,
            root_style: root_style.to_string(),
            options,
            trees: RefCell::default(),
        }
    }

    /// The tree for an image of `width` by `height`. The size of the root goes into its style,
    /// ahead of what the author wrote there, because usvg lets a style win over an attribute.
    pub(crate) fn tree(
        &self,
        viewport: &SvgViewport,
        width: f64,
        height: f64,
    ) -> Option<Arc<usvg::Tree>> {
        let [width, height] = viewport.user_size(width, height);
        let size = usvg::Size::from_wh(width as f32, height as f32)?;
        let key = [size.width().to_bits(), size.height().to_bits()];
        let cached = self.trees.borrow().get(&key).cloned();
        if cached.is_some() {
            return cached;
        }
        let style = format!(
            "width:{}px!important;height:{}px!important;{}",
            size.width(),
            size.height(),
            self.root_style
        );
        let source = rewrite_root_tag(&self.source, &[], &[("style", style)]);
        let parsed = with_wave_font_registry(|registry| {
            let font_resolver = SvgFontResolver { registry };
            let resolvers = usvg::Resolvers {
                image_href: svg_image_href_resolver(None),
                font: &font_resolver,
            };
            parse_usvg(&source, &self.options, &resolvers)
        });
        let tree = Arc::new(parsed.ok()?);
        let mut trees = self.trees.borrow_mut();
        if trees.len() >= MAX_SIZES {
            trees.clear();
        }
        trees.insert(key, tree.clone());
        drop(trees);
        Some(tree)
    }
}

/// Whether the content of `source` has a percentage. Those of the root do not count, because
/// `image_transform` resolves them, and many images have no others.
pub(super) fn has_relative_content(source: &str) -> bool {
    let content = root_tag_bounds(source).map_or(source, |(_, end)| &source[end..]);
    content.contains('%')
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use super::super::{parse_svg_image_data, ParsedSvg};
    use super::{RelativeSvg, MAX_SIZES};

    const RELATIVE: &str = "<rect width='100%' height='1'/>";

    fn parse(attributes: &str, content: &str) -> ParsedSvg {
        let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' {attributes}>{content}</svg>");
        parse_svg_image_data(svg.as_bytes(), None).expect("parse")
    }

    fn relative(attributes: &str, content: &str) -> Option<Rc<RelativeSvg>> {
        parse(attributes, content).relative
    }

    #[test]
    fn only_percentages_without_a_fixed_viewport_need_a_tree_per_size() {
        for attributes in ["", "width='10'", "height='10'", "width='9%' height='9%'"] {
            assert!(relative(attributes, RELATIVE).is_some(), "{attributes}");
        }
        for attributes in ["width='10' height='10'", "viewBox='0 0 10 10'"] {
            assert!(relative(attributes, RELATIVE).is_none(), "{attributes}");
        }
        let fixed = "<rect width='1' height='1'/>";
        assert!(relative("width='100%' height='100%'", fixed).is_none());
    }

    #[test]
    fn a_size_is_parsed_once_and_the_number_of_kept_sizes_is_bounded() {
        let image = parse("", RELATIVE);
        let viewport = image.viewport();
        let svg = image.relative.expect("relative");
        let tree = |width: f64| svg.tree(&viewport, width, 20.0).expect("tree");
        let first = tree(10.0);
        assert_eq!(first.size().width(), 10.0);
        assert!(Arc::ptr_eq(&first, &tree(10.0)));
        assert!(svg.tree(&viewport, 0.0, 20.0).is_none());
        for width in 0..3 * MAX_SIZES {
            tree(width as f64 + 11.0);
            assert!(svg.trees.borrow().len() <= MAX_SIZES);
        }
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One `<text>` of an inline SVG, laid out by itself. A chart adds and measures its labels one by
//! one, so a measured label must not cost a snapshot of all the others.

use std::iter::successors;

use rustc_hash::FxHashMap;
use wave_dom::{Document, NodeId};

use super::{
    inline_svg_root, no_image_href_resolver, parse_usvg, rewrite_root_tag, synthetic_id,
    written_elements, SvgFontResolver, SvgWriter, SYNTHETIC_ID_PREFIX,
};
use crate::resources::fonts::with_wave_font_registry;

/// What must not keep a text that is measured from its layout, such as a filter that is not in
/// its source. The root gets any valid size, since its viewBox says what percentages refer to.
const MEASURING_SHEET: &str = "*{filter:none!important;clip-path:none!important;\
    mask:none!important}g{transform:none!important}\
    svg{width:100px!important;height:100px!important}";

/// The source of a `<text>` alone. Its layout can also depend on elements that it refers to, and
/// then `has_references` says that it is only good until any of them changes.
pub(crate) struct TextSource {
    pub(crate) source: String,
    pub(crate) owners: FxHashMap<String, NodeId>,
    pub(crate) has_references: bool,
}

/// The SVG element around `node`, and none for the root of an SVG.
/// HTML in a `foreignObject` ends the search too, as it starts another tree.
pub(crate) fn svg_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    let parent = doc.links(node)?.parent?;
    doc.element(parent)
        .is_some_and(|element| element.ns().is_svg())
        .then_some(parent)
}

fn is_svg_element(doc: &Document, node: NodeId, name: &str) -> bool {
    doc.element(node)
        .is_some_and(|element| element.ns().is_svg() && &**doc.tag_name(element) == name)
}

fn elements_named(doc: &Document, root: NodeId, name: &str) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if is_svg_element(doc, node, name) {
            found.push(node);
        }
        pending.extend(doc.children(node).into_iter().rev());
    }
    found
}

/// The `<style>` elements of the SVG at `root`. Their rules reach only this SVG, and nothing but
/// usvg applies them.
pub(crate) fn serialize_style_elements(doc: &Document, root: NodeId) -> String {
    let mut writer = SvgWriter::new(doc, root, SYNTHETIC_ID_PREFIX);
    for style in elements_named(doc, root, "style") {
        writer.write_element(style, 1);
    }
    writer.out
}

fn text_path_targets(doc: &Document, text: NodeId) -> Vec<NodeId> {
    let paths = elements_named(doc, text, "textPath");
    let target = |path: NodeId| {
        let element = doc.element(path)?;
        let pool = doc.attr_pool();
        let mut attrs = element.attrs(pool).iter();
        let href = attrs.find(|attr| &**pool.names.name(attr.name) == "href")?;
        doc.get_element_by_id(doc.strings().get(href.value).trim().strip_prefix('#')?)
    };
    paths.into_iter().filter_map(target).collect()
}

/// The elements in a `<text>` by the ids that they have in its source, because its layout names
/// the element of a character by that. The text itself is written after `written` others.
fn owners_in(doc: &Document, text: NodeId, written: usize) -> FxHashMap<String, NodeId> {
    let mut owners = FxHashMap::default();
    for (index, node) in written_elements(doc, text).enumerate() {
        let element = doc.element(node);
        let id = element.and_then(|element| element.id_str(doc.attr_pool(), doc.strings()));
        let id = id.filter(|id| !id.is_empty()).map(str::to_string);
        let id = id.unwrap_or_else(|| synthetic_id(SYNTHETIC_ID_PREFIX, written + index));
        owners.entry(id).or_insert(node);
    }
    owners
}

/// Serialize `text` with the elements around it, which it inherits from and which selectors name.
/// They become groups, because usvg shows nothing of a text in `defs` or a symbol.
pub(crate) fn serialize_text(
    doc: &Document,
    text: NodeId,
    styles: &str,
    [width, height]: [f64; 2],
) -> TextSource {
    let mut around: Vec<NodeId> =
        successors(svg_parent(doc, text), |&node| svg_parent(doc, node)).collect();
    around.reverse();
    let root = inline_svg_root(doc, text).unwrap_or(text);
    let targets = text_path_targets(doc, text);
    let mut writer = SvgWriter::new(doc, root, SYNTHETIC_ID_PREFIX);
    for (nesting, &node) in around.iter().enumerate() {
        let Some(element) = doc.element(node) else {
            continue;
        };
        let name = if nesting == 0 { "svg" } else { "g" };
        writer.write_tag(node, element, nesting, name);
        writer.out.push('>');
        if nesting == 0 {
            writer.out.push_str(styles);
            writer.out.push_str("<defs>");
            for &target in &targets {
                writer.write_element(target, 1);
            }
            writer.out.push_str("</defs>");
        }
    }
    let owners = owners_in(doc, text, writer.written);
    writer.write_element(text, around.len());
    for nesting in (0..around.len()).rev() {
        writer
            .out
            .push_str(if nesting == 0 { "</svg>" } else { "</g>" });
    }
    let side = |side: f64| if side > 0.0 { side } else { 100.0 };
    let view_box = format!("0 0 {} {}", side(width), side(height));
    TextSource {
        source: rewrite_root_tag(&writer.out, &[], &[("viewBox", view_box)]),
        owners,
        has_references: !targets.is_empty(),
    }
}

fn first_text(group: &usvg::Group) -> Option<&usvg::Text> {
    group.children().iter().find_map(|node| match node {
        usvg::Node::Group(group) => first_text(group),
        usvg::Node::Text(text) => Some(&**text),
        _ => None,
    })
}

/// Lay out the text in the source that `serialize_text` made, with the fonts of the page.
/// Drawing does the same, so a measured text has the size of the drawn one.
pub(crate) fn lay_out_text<T>(source: &str, read: impl FnOnce(&usvg::Text) -> T) -> Option<T> {
    let options = usvg::Options {
        font_size: 16.0,
        style_sheet: Some(MEASURING_SHEET.to_string()),
        ..Default::default()
    };
    let tree = with_wave_font_registry(|registry| {
        let font_resolver = SvgFontResolver { registry };
        let resolvers = usvg::Resolvers {
            image_href: no_image_href_resolver(),
            font: &font_resolver,
        };
        parse_usvg(source, &options, &resolvers)
    });
    first_text(tree.ok()?.root()).map(read)
}

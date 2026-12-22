// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG `<filter>` references from `filter: url(...)`, lowered onto [`FilterOp`]s.
//! Supports isotropic `feGaussianBlur` chains, `feColorMatrix`, and
//! `feComponentTransfer` table filters on the default input.

use data_url::DataUrl;
use roxmltree::ParsingOptions;
use style::values::computed::url::ComputedUrl;
use wave_dom::{Document, NamespaceId, NodeId};

use crate::FilterOp;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const DESCRIPTIVE_ELEMENTS: [&str; 3] = ["desc", "metadata", "title"];
const SUBREGION_ATTRS: [&str; 4] = ["x", "y", "width", "height"];
// Data URLs are decoded and parsed again on every paint of the element,
// so cap the input before decoding it and the node count while parsing.
const MAX_DATA_URL_BYTES: usize = 32 * 1024;
const MAX_DATA_URL_NODES: u32 = 1024;

/// Append the ops of the SVG filter `url` names, from the document or an SVG data URL.
/// A missing or unsupported filter appends nothing, matching an ignored `url()`.
pub(crate) fn push_reference_filter(url: &ComputedUrl, doc: &Document, ops: &mut Vec<FilterOp>) {
    let start = ops.len();
    let pushed = match url {
        ComputedUrl::Fragment(_, original) => push_document_filter(doc, original, ops),
        ComputedUrl::Valid(url) => push_data_url_filter(url.as_str(), url.fragment(), ops),
        _ => None,
    };
    if pushed.is_none() {
        ops.truncate(start);
    }
}

fn push_document_filter(doc: &Document, reference: &str, ops: &mut Vec<FilterOp>) -> Option<()> {
    let node = doc.get_element_by_id(reference.strip_prefix('#')?)?;
    push_filter_chain(DomNode { doc, node }, ops)
}

fn push_data_url_filter(url: &str, id: Option<&str>, ops: &mut Vec<FilterOp>) -> Option<()> {
    let id = id?;
    if url.len() > MAX_DATA_URL_BYTES {
        return None;
    }
    let data = DataUrl::process(url).ok()?;
    if !data.mime_type().matches("image", "svg+xml") {
        return None;
    }
    let text = String::from_utf8(data.decode_to_vec().ok()?.0).ok()?;
    let options = ParsingOptions {
        nodes_limit: MAX_DATA_URL_NODES,
        ..ParsingOptions::default()
    };
    let svg = roxmltree::Document::parse_with_options(&text, options).ok()?;
    let filter = svg
        .descendants()
        .find(|node| node.has_tag_name((SVG_NS, "filter")) && node.attr("id") == Some(id))?;
    push_filter_chain(filter, ops)
}

fn push_filter_chain<'a>(filter: impl SvgNode<'a>, ops: &mut Vec<FilterOp>) -> Option<()> {
    let bounding_box_units = filter.attr("primitiveUnits") == Some("objectBoundingBox");
    if filter.svg_name() != Some("filter") || bounding_box_units {
        return None;
    }
    let mut primitives = 0;
    for (index, primitive) in filter.child_elements().enumerate() {
        if index >= 64 || primitives >= 64 {
            return None;
        }
        let name = primitive.svg_name()?;
        if DESCRIPTIVE_ELEMENTS.contains(&name) {
            continue;
        }
        let default_input = primitive
            .attr("in")
            .is_none_or(|input| primitives == 0 && input == "SourceGraphic");
        let subregion = SUBREGION_ATTRS
            .iter()
            .any(|attr| primitive.attr(attr).is_some());
        if !default_input || subregion {
            return None;
        }
        match name {
            "feGaussianBlur" => push_gaussian_blur(primitive.attr("stdDeviation"), ops)?,
            "feColorMatrix" => push_color_matrix(primitive, ops)?,
            "feComponentTransfer" => push_component_transfer(primitive, ops)?,
            _ => return None,
        }
        primitives += 1;
    }
    (primitives > 0).then_some(())
}

/// Blur in sRGB rather than SVG's linearRGB default, and leave the filter region unclipped.
/// Zero or negative deviations pass the input through; one-axis blurs are unsupported.
fn push_gaussian_blur(std_deviation: Option<&str>, ops: &mut Vec<FilterOp>) -> Option<()> {
    let (x, y) = std_deviation
        .and_then(parse_number_pair)
        .unwrap_or((0.0, 0.0));
    if x < 0.0 || y < 0.0 || (x == 0.0 && y == 0.0) {
        return Some(());
    }
    if x != y {
        return None;
    }
    ops.push(FilterOp::GaussianBlur(x));
    Some(())
}

/// Lower `feColorMatrix type="matrix"` to one 5x4 color matrix.
fn push_color_matrix<'a>(primitive: impl SvgNode<'a>, ops: &mut Vec<FilterOp>) -> Option<()> {
    if primitive.attr("type").is_some_and(|kind| kind != "matrix") {
        return None;
    }
    let values: Vec<f32> = primitive
        .attr("values")?
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f32>().ok().filter(|value| value.is_finite()))
        .collect::<Option<_>>()?;
    let matrix: [f32; 20] = values.try_into().ok()?;
    ops.push(FilterOp::ColorMatrix(matrix));
    Some(())
}

/// Lower `feComponentTransfer` with `feFunc* type="table"` two-value tables to a matrix.
fn push_component_transfer<'a>(primitive: impl SvgNode<'a>, ops: &mut Vec<FilterOp>) -> Option<()> {
    let mut matrix = [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0,
    ];
    for child in primitive.child_elements() {
        let (row, index) = match child.svg_name()? {
            "feFuncR" => (0, 0),
            "feFuncG" => (1, 5),
            "feFuncB" => (2, 10),
            "feFuncA" => (3, 15),
            _ => return None,
        };
        let table: Vec<f32> = child
            .attr("tableValues")?
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
            .map(|part| part.parse::<f32>().ok().filter(|value| value.is_finite()))
            .collect::<Option<_>>()?;
        let (start, end) = match table.as_slice() {
            [start, end] => (*start, *end),
            _ => return None,
        };
        for column in 0..5 {
            matrix[row * 5 + column] = 0.0;
        }
        matrix[index + row] = end - start;
        matrix[index + 4] = start;
    }
    ops.push(FilterOp::ColorMatrix(matrix));
    Some(())
}

fn parse_number_pair(value: &str) -> Option<(f32, f32)> {
    let mut numbers = value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f32>().ok());
    let x = numbers.next()??;
    let y = numbers.next().unwrap_or(Some(x))?;
    let finite = x.is_finite() && y.is_finite();
    (finite && numbers.next().is_none()).then_some((x, y))
}

trait SvgNode<'a>: Copy {
    fn svg_name(self) -> Option<&'a str>;
    fn attr(self, name: &str) -> Option<&'a str>;
    fn child_elements(self) -> impl Iterator<Item = Self>;
}

#[derive(Clone, Copy)]
struct DomNode<'a> {
    doc: &'a Document,
    node: NodeId,
}

impl<'a> SvgNode<'a> for DomNode<'a> {
    fn svg_name(self) -> Option<&'a str> {
        let element = self.doc.element(self.node)?;
        element.ns.is_svg().then_some(&*element.local_name)
    }

    fn attr(self, name: &str) -> Option<&'a str> {
        let element = self.doc.element(self.node)?;
        let attr = element
            .attrs(self.doc.attr_pool())
            .iter()
            .find(|attr| attr.ns == NamespaceId::None && &*attr.local == name)?;
        Some(self.doc.strings().get(attr.value))
    }

    fn child_elements(self) -> impl Iterator<Item = Self> {
        let Self { doc, node } = self;
        wave_dom::flat_tree::light_children(doc, node)
            .filter(move |&child| doc.element(child).is_some())
            .map(move |node| Self { doc, node })
    }
}

impl<'a> SvgNode<'a> for roxmltree::Node<'a, '_> {
    fn svg_name(self) -> Option<&'a str> {
        let name = self.tag_name();
        (self.is_element() && name.namespace() == Some(SVG_NS)).then_some(name.name())
    }

    fn attr(self, name: &str) -> Option<&'a str> {
        self.attributes()
            .find(|attr| attr.namespace().is_none() && attr.name() == name)
            .map(|attr| attr.value())
    }

    fn child_elements(self) -> impl Iterator<Item = Self> {
        self.children().filter(roxmltree::Node::is_element)
    }
}

#[cfg(test)]
mod tests {
    use super::{push_data_url_filter, MAX_DATA_URL_BYTES};
    use crate::FilterOp;
    use crate::FilterOp::GaussianBlur;

    fn lower(url: &str, id: &str) -> Option<Vec<FilterOp>> {
        let mut ops = Vec::new();
        push_data_url_filter(url, Some(id), &mut ops)?;
        Some(ops)
    }

    fn svg_url(filter: &str) -> String {
        format!("data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg'>{filter}</svg>#f")
    }

    #[test]
    fn gaussian_blur_chains_lower_to_blur_ops() {
        let url = svg_url(
            "<filter id='g'/><filter id='f'><title>blur</title>\
             <feGaussianBlur in='SourceGraphic' stdDeviation='4'/>\
             <feGaussianBlur xmlns:x='urn:x' x:in='SourceAlpha' stdDeviation='2,2'/></filter>",
        );
        assert_eq!(
            lower(&url, "f"),
            Some(vec![GaussianBlur(4.0), GaussianBlur(2.0)])
        );
        let percent = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%3E\
                       %3Cfilter%20id='f'%3E%3CfeGaussianBlur%20stdDeviation='1'/%3E\
                       %3C/filter%3E%3C/svg%3E#f";
        assert_eq!(lower(percent, "f"), Some(vec![GaussianBlur(1.0)]));
        let base64 = "data:image/svg+xml;base64,\
                      PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnPjxmaWx0ZXIg\
                      aWQ9J2YnPjxmZUdhdXNzaWFuQmx1ciBzdGREZXZpYXRpb249JzMnLz48L2ZpbHRl\
                      cj48L3N2Zz4=";
        assert_eq!(lower(base64, "f"), Some(vec![GaussianBlur(3.0)]));
    }

    #[test]
    fn disabled_blurs_pass_their_input_through() {
        let url = svg_url(
            "<filter id='f'><feGaussianBlur stdDeviation='0,0'/>\
             <feGaussianBlur stdDeviation='-3'/><feGaussianBlur/></filter>",
        );
        assert_eq!(lower(&url, "f"), Some(Vec::new()));
    }

    #[test]
    fn unsupported_filters_are_not_lowered() {
        let filters = [
            "<filter id='f'><feGaussianBlur stdDeviation='0 5'/></filter>",
            "<filter id='f'><feGaussianBlur in='SourceAlpha' stdDeviation='4'/></filter>",
            "<filter id='f'><feGaussianBlur stdDeviation='4' x='0'/></filter>",
            "<filter id='f'><feColorMatrix type='saturate' values='0'/></filter>",
            "<filter id='f' primitiveUnits='objectBoundingBox'>\
             <feGaussianBlur stdDeviation='0.1'/></filter>",
            "<filter id='f'><feGaussianBlur stdDeviation='1'/>\
             <feGaussianBlur in='SourceGraphic' stdDeviation='1'/></filter>",
            "<filter id='f'><x:feGaussianBlur xmlns:x='urn:x' stdDeviation='1'/></filter>",
            "<filter id='f'></filter>",
            "<filter id='g'><feGaussianBlur stdDeviation='1'/></filter>",
            "<filter id='f'><feGaussianBlur stdDeviation='1'></filter>",
        ];
        for filter in filters {
            assert_eq!(lower(&svg_url(filter), "f"), None, "{filter}");
        }
        let blur = "<filter id='f'><feGaussianBlur stdDeviation='1'/></filter>";
        let foreign = format!("data:image/svg+xml,<svg xmlns='urn:x'>{blur}</svg>");
        assert_eq!(lower(&foreign, "f"), None);
        assert_eq!(lower(&svg_url(blur).replace("svg+xml", "png"), "f"), None);
        let padded = svg_url(&format!("{blur}{}", " ".repeat(MAX_DATA_URL_BYTES)));
        assert_eq!(lower(&padded, "f"), None);
    }
}

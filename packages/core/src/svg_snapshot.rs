// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline SVG serialization, CSS stamping, sprite hoisting, and intrinsic dimensions.

use std::io::{Cursor, Read};
use std::rc::Rc;
use std::sync::Arc;

use html5ever::LocalName;
use rustc_hash::{FxHashMap, FxHashSet};
use kurbo::{Affine, Vec2};
use wave_text::fonts::{FontFamilyRef, FontId, FontRegistry, FontStyle as WaveFontStyle, GenericFamily};
use style::color::ColorSpace;
use style::computed_values::visibility::T as Visibility;
use style::properties::ComputedValues;
use style::values::computed::url::ComputedUrl;
use style::values::computed::{Blend, CSSPixelLength, Rotate, Scale, Translate};
use style::values::generics::color::GenericColor;
use style::values::generics::svg::{SVGPaintKind, SVGOpacity};
use style_traits::ToCss as _;
use usvg::roxmltree;
use wave_dom::element::{ElementData, NamespaceId, SvgSnapshot};
use wave_dom::{Document, NodeId, NodeKind, Viewport};
use wave_paint::style_extract::{current_color, resolve_color};
use wave_paint::Rgba8;

use crate::style::values::{parse_computed_color, parse_length_token};

mod relative;
mod shared;
mod text_alone;
mod viewport;
use relative::has_relative_content;
pub(crate) use relative::RelativeSvg;
pub(crate) use shared::InlineSvgs;
#[cfg(test)]
pub(crate) use shared::TREES;
pub(crate) use text_alone::{lay_out_text, serialize_style_elements, serialize_text, svg_parent};
pub(crate) use viewport::{
    image_transform, parse_preserve_aspect, parse_view_box, PreserveAspect, SvgLength, SvgViewport,
};

/// Default prefix for synthetic SVG descendant ids used by geometry lookups.
pub(crate) const SYNTHETIC_ID_PREFIX: &str = "__ks_n_";

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const SVG_SNAPSHOT_SEED: &str = "__ks_n_";
const MAX_NESTED_SVG_DEPTH: u8 = 4;
const MAX_SVG_RASTER_RGBA_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SVG_RASTER_DECODE_BYTES: u64 = MAX_SVG_RASTER_RGBA_BYTES * 2;
const SVG_RASTER_MAX_DIM: u32 = 600;
const DEFAULT_OBJECT_SIZE: (f32, f32) = (300.0, 150.0);
const BACKGROUND: &str = "background";
/// usvg fills only the viewBox with a root `background-color`. This sheet turns that off: usvg
/// reads it before the sheets of the SVG and keeps the first important value that it finds.
const NO_VIEWBOX_BACKGROUND: &str = "*{background-color:initial!important}";

const SVG_COLOR_ATTRS: [&str; 6] = [
    "fill",
    "stroke",
    "stop-color",
    "flood-color",
    "lighting-color",
    "color",
];

const SVG_GEOMETRY_ATTRS: [&str; 12] = [
    "x",
    "y",
    "width",
    "height",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "dx",
    "dy",
    "stroke-width",
];

const FRAGMENT_REF_ELEMENTS: [&str; 4] = ["<use", "<image", "<feImage", "<feimage"];

/// The images that an inline SVG names, by the `href` that it has for each. The document has the
/// bytes, and pictures share them.
pub(crate) type SvgImages = FxHashMap<String, Arc<Vec<u8>>>;

type SvgPaintKind = SVGPaintKind<style::values::computed::Color, ComputedUrl>;

#[cfg(test)]
thread_local! {
    pub(crate) static RASTER_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a raster in an SVG has a format that is known, and pixels that fit into memory.
/// Its header tells both.
fn is_svg_raster(bytes: &[u8]) -> bool {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format();
    let dimensions = reader.ok().and_then(|reader| reader.into_dimensions().ok());
    dimensions.is_some_and(|(width, height)| {
        u128::from(width) * u128::from(height) * 4 <= u128::from(MAX_SVG_RASTER_RGBA_BYTES)
    })
}

/// Decode a raster with bounded dimensions and memory, downscaling large inputs.
pub(crate) fn decode_svg_raster(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    #[cfg(test)]
    RASTER_DECODES.set(RASTER_DECODES.get() + 1);
    if !is_svg_raster(bytes) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_SVG_RASTER_DECODE_BYTES);
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    let scaled = if width > SVG_RASTER_MAX_DIM || height > SVG_RASTER_MAX_DIM {
        decoded.resize(
            SVG_RASTER_MAX_DIM,
            SVG_RASTER_MAX_DIM,
            image::imageops::FilterType::Triangle,
        )
    } else {
        decoded
    };
    Some((
        scaled.width(),
        scaled.height(),
        scaled.into_rgba8().into_raw(),
    ))
}

fn svg_font_families(families: &[usvg::FontFamily]) -> Vec<FontFamilyRef<'_>> {
    families
        .iter()
        .map(|family| match family {
            usvg::FontFamily::Serif => FontFamilyRef::Generic(GenericFamily::Serif),
            usvg::FontFamily::SansSerif => FontFamilyRef::Generic(GenericFamily::SansSerif),
            usvg::FontFamily::Cursive => FontFamilyRef::Generic(GenericFamily::Cursive),
            usvg::FontFamily::Fantasy => FontFamilyRef::Generic(GenericFamily::Fantasy),
            usvg::FontFamily::Monospace => FontFamilyRef::Generic(GenericFamily::Monospace),
            usvg::FontFamily::Named(name) => FontFamilyRef::Named(name.as_str()),
        })
        .collect()
}

fn wave_font_style(style: usvg::FontStyle) -> WaveFontStyle {
    match style {
        usvg::FontStyle::Normal => WaveFontStyle::Normal,
        usvg::FontStyle::Italic => WaveFontStyle::Italic,
        usvg::FontStyle::Oblique => WaveFontStyle::Oblique(14.0),
    }
}

fn wave_font_stretch(stretch: usvg::FontStretch) -> f32 {
    match stretch {
        usvg::FontStretch::UltraCondensed => 50.0,
        usvg::FontStretch::ExtraCondensed => 62.5,
        usvg::FontStretch::Condensed => 75.0,
        usvg::FontStretch::SemiCondensed => 87.5,
        usvg::FontStretch::Normal => 100.0,
        usvg::FontStretch::SemiExpanded => 112.5,
        usvg::FontStretch::Expanded => 125.0,
        usvg::FontStretch::ExtraExpanded => 150.0,
        usvg::FontStretch::UltraExpanded => 200.0,
    }
}

struct SvgFontResolver<'a> {
    registry: &'a FontRegistry,
}

impl SvgFontResolver<'_> {
    fn resolve_font(&self, font: &usvg::Font, ch: Option<char>) -> Option<usvg::FontKey> {
        let families = svg_font_families(font.families());
        let resolved = self.registry.resolve_ordered_detailed(
            &families,
            f32::from(font.weight()),
            wave_font_style(font.style()),
            wave_font_stretch(font.stretch()),
            ch,
        )?;
        Some(usvg::FontKey(u64::from(resolved.id.index())))
    }
}

impl usvg::FontResolver for SvgFontResolver<'_> {
    fn select_font(&self, font: &usvg::Font) -> Option<usvg::FontKey> {
        self.resolve_font(font, None)
    }

    fn select_fallback(
        &self,
        ch: char,
        font: &usvg::Font,
        used: &[usvg::FontKey],
    ) -> Option<usvg::FontKey> {
        let key = self.resolve_font(font, Some(ch))?;
        (!used.contains(&key)).then_some(key)
    }

    fn load(&self, key: usvg::FontKey) -> Option<usvg::FontData> {
        let index = u32::try_from(key.0).ok()?;
        let id = FontId::from_index(index)?;
        let (blob, face_index) = self.registry.font_blob(id)?;
        Some(usvg::FontData::new(blob.clone(), face_index))
    }
}

fn validate_svg_image_kind(kind: usvg::ImageKind) -> Option<usvg::ImageKind> {
    let valid = match &kind {
        usvg::ImageKind::PNG(bytes)
        | usvg::ImageKind::JPEG(bytes)
        | usvg::ImageKind::GIF(bytes)
        | usvg::ImageKind::WEBP(bytes) => is_svg_raster(bytes),
        usvg::ImageKind::SVG(_) => true,
    };
    valid.then_some(kind)
}

fn svg_image_kind_from_bytes(bytes: &Arc<Vec<u8>>) -> Option<usvg::ImageKind> {
    if bytes.is_empty() {
        return None;
    }
    let trimmed = bytes.trim_ascii_start();
    let is_svg = trimmed.starts_with(b"<svg")
        || trimmed.starts_with(b"<?xml")
        || bytes.starts_with(&[0x1f, 0x8b]);
    if is_svg {
        return nested_svg_kind(bytes);
    }
    let format = image::guess_format(bytes).ok()?;
    let data = bytes.clone();
    let kind = match format {
        image::ImageFormat::Png => usvg::ImageKind::PNG(data),
        image::ImageFormat::Jpeg => usvg::ImageKind::JPEG(data),
        image::ImageFormat::Gif => usvg::ImageKind::GIF(data),
        image::ImageFormat::WebP => usvg::ImageKind::WEBP(data),
        _ => return None,
    };
    validate_svg_image_kind(kind)
}

fn mentions_background(svg: &[u8]) -> bool {
    std::str::from_utf8(svg).is_ok_and(|text| text.contains(BACKGROUND))
}

thread_local! {
    /// Live nested-SVG depth for the current top-level parse.
    static NESTED_SVG_BUDGET: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Holds one level of nested-SVG depth; dropping it, including on a panic, frees the level.
struct NestedSvgGuard;

impl NestedSvgGuard {
    fn enter() -> Option<Self> {
        NESTED_SVG_BUDGET.with(|budget| {
            let depth = budget.get();
            if depth >= MAX_NESTED_SVG_DEPTH {
                return None;
            }
            budget.set(depth + 1);
            Some(Self)
        })
    }
}

impl Drop for NestedSvgGuard {
    fn drop(&mut self) {
        NESTED_SVG_BUDGET.with(|budget| budget.set(budget.get().saturating_sub(1)));
    }
}

/// The SVG that an SVG `<image>` draws. usvg keeps nothing but its tree, so a background is added
/// by wrapping it in an SVG of the same size that fills itself first.
fn nested_svg_kind(bytes: &[u8]) -> Option<usvg::ImageKind> {
    let _budget = NestedSvgGuard::enter()?;
    let parsed = parse_svg_bytes(bytes, None, SvgRole::NestedImage).ok()?;
    let tree = parsed.tree;
    let Some(Rgba8([red, green, blue, alpha])) = parsed.background else {
        return Some(usvg::ImageKind::SVG((*tree).clone()));
    };
    let (tree_width, tree_height) = (tree.size().width(), tree.size().height());
    // The tree of an SVG without a size is only as large as its content, which can be nothing.
    // Its background covers the size that CSS gives to such an image instead.
    let has_size = parsed.natural_width.is_some()
        || parsed.natural_height.is_some()
        || parsed.aspect_ratio.is_some();
    let (width, height) = if has_size {
        (tree_width, tree_height)
    } else {
        DEFAULT_OBJECT_SIZE
    };
    let opacity = f32::from(alpha) / 255.0;
    let source = format!(
        "<svg xmlns='{SVG_NS}' width='{width}' height='{height}'>\
         <rect width='{width}' height='{height}' fill='rgb({red},{green},{blue})' \
         fill-opacity='{opacity}'/>\
         <image width='{tree_width}' height='{tree_height}' href='nested'/></svg>"
    );
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(move |_, _, _| Some(usvg::ImageKind::SVG((*tree).clone()))),
        },
        ..Default::default()
    };
    let wrapper = usvg::Tree::from_str(&source, &usvg::Options::default(), &resolvers).ok()?;
    Some(usvg::ImageKind::SVG(wrapper))
}

/// What the `<image>`s in an SVG show. An SVG that is an image itself has no `images`, because it
/// must not load any other.
fn svg_image_href_resolver(images: Option<&SvgImages>) -> usvg::ImageHrefResolver<'_> {
    usvg::ImageHrefResolver {
        resolve_data: Box::new(|mime, data, opts, resolvers| {
            if mime == "image/svg+xml" && mentions_background(&data) {
                return nested_svg_kind(&data);
            }
            // usvg parses nested SVGs for both mimes, so the budget covers them.
            let _budget = if matches!(mime, "image/svg+xml" | "text/plain") {
                let guard = NestedSvgGuard::enter()?;
                Some(guard)
            } else {
                None
            };
            let kind =
                usvg::ImageHrefResolver::default_data_resolver()(mime, data, opts, resolvers)?;
            validate_svg_image_kind(kind)
        }),
        resolve_string: Box::new(move |href, _, _| svg_image_kind_from_bytes(images?.get(href)?)),
    }
}

/// An image href resolver that resolves nothing, so a parse never reads local files or loads
/// images through a string href.
pub(crate) fn no_image_href_resolver<'a>() -> usvg::ImageHrefResolver<'a> {
    usvg::ImageHrefResolver {
        resolve_data: Box::new(|_, _, _, _| None),
        resolve_string: Box::new(|_, _, _| None),
    }
}

fn custom_property_value(style: &ComputedValues, name: &str) -> Option<String> {
    let name = name.strip_prefix("--")?;
    let atom = style::Atom::from(name);
    let value = style.custom_properties().get_for_cssom(&atom)?;
    if let Some(universal) = value.as_universal() {
        return Some(universal.css.clone());
    }
    Some(value.to_css_string())
}

fn find_closing_paren(input: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_var_arguments(input: &str) -> (&str, Option<&str>) {
    let mut depth = 0usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return (&input[..index], Some(&input[index + 1..])),
            _ => {}
        }
    }
    (input, None)
}

const MAX_VAR_DEPTH: usize = 32;
// Chrome caps var() expansion at 2 MiB.
const MAX_VAR_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SVG_WRITE_NESTING: usize = 256;

fn substitute_css_vars(input: &str, style: &ComputedValues) -> Option<String> {
    substitute_css_vars_bounded(input, style, 0)
}

fn substitute_css_vars_bounded(
    input: &str,
    style: &ComputedValues,
    depth: usize,
) -> Option<String> {
    if depth >= MAX_VAR_DEPTH || input.len() > MAX_VAR_OUTPUT_BYTES {
        return None;
    }
    if !input.contains("var(") {
        return Some(input.to_string());
    }
    let mut out = String::new();
    let mut rest = input;
    while let Some(position) = rest.find("var(") {
        out.push_str(&rest[..position]);
        if out.len() > MAX_VAR_OUTPUT_BYTES {
            return None;
        }
        let after = &rest[position + 4..];
        let end = find_closing_paren(after)?;
        let inner = &after[..end];
        let (name, fallback) = split_var_arguments(inner);
        let resolved = custom_property_value(style, name.trim()).or_else(|| {
            let fallback = fallback?.trim();
            substitute_css_vars_bounded(fallback, style, depth + 1)
        })?;
        if out.len().saturating_add(resolved.len()) > MAX_VAR_OUTPUT_BYTES {
            return None;
        }
        out.push_str(&resolved);
        rest = &after[end + 1..];
    }
    if out.len().saturating_add(rest.len()) > MAX_VAR_OUTPUT_BYTES {
        return None;
    }
    out.push_str(rest);
    Some(out)
}

fn resolve_font_size_attr(value: &str, root_font_px: f32) -> Option<f32> {
    let trimmed = value.trim();
    let number = trimmed.strip_suffix("rem")?;
    let number: f32 = number.trim().parse().ok()?;
    let px = number * root_font_px;
    px.is_finite().then_some(px)
}

/// Parsed SVG tree plus the CSS intrinsic dimensions of its root.
pub(crate) struct ParsedSvg {
    pub tree: Arc<usvg::Tree>,
    pub natural_width: Option<f32>,
    pub natural_height: Option<f32>,
    pub aspect_ratio: Option<f32>,
    pub view_box: Option<[f32; 4]>,
    pub preserve_aspect: PreserveAspect,
    pub declared_width: Option<SvgLength>,
    pub declared_height: Option<SvgLength>,
    /// The colour that an image paints over its whole area, behind the tree. It is not in the
    /// tree because `image_transform` can leave parts of the image outside of the viewBox.
    pub background: Option<Rgba8>,
    pub relative: Option<Rc<RelativeSvg>>,
}

impl ParsedSvg {
    pub(crate) fn viewport(&self) -> SvgViewport {
        SvgViewport {
            view_box: self.view_box,
            preserve_aspect: self.preserve_aspect,
            declared_width: self.declared_width,
            declared_height: self.declared_height,
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static PREFIX_CHOICES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static SERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Choose a synthetic id prefix that no author id in `doc` starts with.
pub(crate) fn choose_id_prefix(doc: &Document) -> String {
    #[cfg(test)]
    PREFIX_CHOICES.set(PREFIX_CHOICES.get() + 1);
    let pool = doc.attr_pool();
    let strings = doc.strings();
    let mut used = FxHashSet::default();
    let mut seed_taken = false;
    for (node, links) in doc.iter_nodes() {
        if links.kind != NodeKind::Element {
            continue;
        }
        let Some(element) = doc.element(node) else {
            continue;
        };
        for attr in element.attrs(pool) {
            if attr.name.ns() != NamespaceId::None || &**pool.names.name(attr.name) != "id" {
                continue;
            }
            let id = strings.get(attr.value);
            seed_taken |= id.starts_with(SVG_SNAPSHOT_SEED);
            if let Some(suffix) = id
                .strip_prefix("__ks_n")
                .and_then(|rest| rest.split('_').next())
                .and_then(|n| n.parse::<u32>().ok())
            {
                used.insert(suffix);
            }
        }
    }
    if !seed_taken && used.is_empty() {
        return SYNTHETIC_ID_PREFIX.to_string();
    }
    let suffix = (1u32..).find(|n| !used.contains(n)).unwrap_or(1);
    format!("__ks_n{suffix}_")
}

/// The synthetic id stamped on an SVG descendant that has no author id, which is the one at
/// `index` among the elements that are written.
fn synthetic_id(prefix: &str, index: usize) -> String {
    format!("{prefix}{index}")
}

/// Whether an element gets into the source. One with a colon in its name, which the HTML parser
/// leaves in foreign content, would need a namespace declaration, and usvg skips other namespaces.
fn is_written(doc: &Document, element: &ElementData, is_root: bool) -> bool {
    !doc.tag_name(element).contains(':') && (is_root || element.ns().is_svg())
}

/// What only says something about an SVG.
/// Titles differ between icons that look the same.
fn is_description(doc: &Document, element: &ElementData) -> bool {
    matches!(&**doc.tag_name(element), "title" | "desc" | "metadata")
}

/// The elements of an SVG that get into its source, in the order in which they are written there.
/// Synthetic ids count them.
pub(crate) fn written_elements(doc: &Document, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let mut pending = vec![root];
    std::iter::from_fn(move || loop {
        let node = pending.pop()?;
        let is_root = node == root;
        let written = doc
            .element(node)
            .filter(|element| is_written(doc, element, is_root));
        let Some(element) = written else {
            continue;
        };
        if is_root || !is_description(doc, element) {
            pending.extend(doc.children(node).into_iter().rev());
        }
        return Some(node);
    })
}

/// Attributes that only name an element. They show through the selectors of a `<style>` in the
/// SVG alone, and lists give every icon others.
fn is_name(attribute: &str) -> bool {
    matches!(attribute, "class" | "role")
        || attribute.starts_with("aria-")
        || attribute.starts_with("data-")
}

/// Whether `node` is an `<svg>` root rather than a nested SVG element.
pub(crate) fn is_inline_svg_root(doc: &Document, node: NodeId) -> bool {
    let Some(element) = doc.element(node) else {
        return false;
    };
    if !element.ns().is_svg() || &**doc.tag_name(element) != "svg" {
        return false;
    }
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        if let Some(ancestor) = doc.element(id) {
            if ancestor.ns().is_svg() {
                return false;
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    true
}

/// A serialized inline `<svg>`. `borrowed` has the ids that it takes from elsewhere in the
/// document, with what each finds, since its text also changes when one of those does.
pub(crate) struct SvgSource {
    pub(crate) text: String,
    pub(crate) borrowed: Vec<(String, Option<NodeId>)>,
    pub(crate) has_reserved_id: bool,
    has_styles: bool,
}

/// Serialize an inline `<svg>` subtree for usvg, with CSS baked in and ids stamped. If an author
/// id could be a stamped one, `has_reserved_id` asks for another prefix from `choose_id_prefix`.
pub(crate) fn serialize_inline_svg(doc: &Document, host: NodeId, prefix: &str) -> SvgSource {
    #[cfg(test)]
    SERIALIZATIONS.set(SERIALIZATIONS.get() + 1);
    let source = write_inline_svg(doc, host, prefix, false);
    match source.has_styles {
        true => write_inline_svg(doc, host, prefix, true),
        false => source,
    }
}

fn write_inline_svg(doc: &Document, host: NodeId, prefix: &str, keeps_names: bool) -> SvgSource {
    let mut writer = SvgWriter::new(doc, host, prefix);
    writer.keeps_names = keeps_names;
    writer.write_element(host, 0);
    let mut source = SvgSource {
        text: writer.out,
        borrowed: Vec::new(),
        has_reserved_id: writer.has_reserved_id,
        has_styles: writer.has_styles,
    };
    hoist_external_refs(doc, &mut source, keeps_names);
    source
}

/// The source of an inline SVG up to the attributes of its root.
/// This is all that `natural_size` reads.
pub(crate) fn serialize_root(doc: &Document, host: NodeId) -> Option<String> {
    let mut writer = SvgWriter::new(doc, host, SYNTHETIC_ID_PREFIX);
    writer.write_tag(host, doc.element(host)?, 0, "svg");
    Some(writer.out)
}

/// The natural size of an inline SVG. Its root alone decides that, so the box of a chart that a
/// script changes needs no picture of the chart.
pub(crate) fn natural_size(source: &str) -> Option<SvgSnapshot> {
    let end = root_tag_bounds(source).map_or(source.len(), |(_, end)| end);
    let root = format!("{}></svg>", &source[..end]);
    let parsed = parse_svg_data(root.as_bytes(), None).ok()?;
    Some(SvgSnapshot {
        natural_width: parsed.natural_width,
        natural_height: parsed.natural_height,
        aspect_ratio: parsed.aspect_ratio,
    })
}

/// The inline `<svg>` that draws `node`, which can be a text in it. Nothing in it has a box, and
/// what its elements look like only reaches the page through the snapshot of this root.
pub(crate) fn inline_svg_root(doc: &Document, node: NodeId) -> Option<NodeId> {
    let is_svg = |id: NodeId| doc.element(id).is_some_and(|el| el.ns().is_svg());
    let parent = |id: NodeId| doc.links(id)?.parent;
    let is_element = doc.element(node).is_some();
    let start = if is_element { node } else { parent(node)? };
    if !is_svg(start) {
        return None;
    }
    let ancestors = std::iter::successors(Some(start), |&id| parent(id));
    let root = ancestors.filter(|&id| is_svg(id)).last()?;
    (&**doc.tag_name(doc.element(root)?) == "svg").then_some(root)
}

/// What draws the tree. The page paints the CSS box of an inline `<svg>`, but nothing else paints
/// the root of an image, so only the two kinds of image get a background.
#[derive(Clone, Copy)]
enum SvgRole<'a> {
    Inline(&'a SvgImages),
    Image,
    NestedImage,
}

/// Parse a serialized inline `<svg>` subtree, normalizing its root size. The result has no
/// background, because the CSS box of the element in the page already paints it.
pub(crate) fn parse_svg_data(
    data: &[u8],
    fragment: Option<&str>,
) -> Result<ParsedSvg, usvg::Error> {
    parse_svg_bytes(data, fragment, SvgRole::Inline(&SvgImages::default()))
}

/// Like `parse_svg_data`, for an inline SVG that shows other images.
/// Only these can load any.
pub(crate) fn parse_svg_with_images(
    source: &str,
    images: &SvgImages,
) -> Result<ParsedSvg, usvg::Error> {
    parse_svg_text(source, None, SvgRole::Inline(images))
}

/// Parse an SVG image resource; its tree is kept in user coordinates for `image_transform`.
pub(crate) fn parse_svg_image_data(
    data: &[u8],
    fragment: Option<&str>,
) -> Result<ParsedSvg, usvg::Error> {
    parse_svg_bytes(data, fragment, SvgRole::Image)
}

/// Inflates a gzip payload.
fn decode_gzip(data: &[u8]) -> Result<Vec<u8>, usvg::Error> {
    let mut decoder = flate2::read::GzDecoder::new(data);
    let mut decoded = Vec::new();
    decoder
        .read_to_end(&mut decoded)
        .map_err(|_| usvg::Error::MalformedGZip)?;
    Ok(decoded)
}

fn parse_svg_bytes(
    data: &[u8],
    fragment: Option<&str>,
    role: SvgRole<'_>,
) -> Result<ParsedSvg, usvg::Error> {
    let decompressed = if data.starts_with(&[0x1f, 0x8b]) {
        Some(decode_gzip(data)?)
    } else {
        None
    };
    let bytes = decompressed.as_deref().unwrap_or(data);
    let text = std::str::from_utf8(bytes).map_err(|_| usvg::Error::NotAnUtf8Str)?;
    parse_svg_text(text, fragment, role)
}

struct SvgWriter<'a> {
    doc: &'a Document,
    out: String,
    prefix: &'a str,
    verbatim: bool,
    root_font_px: f32,
    has_reserved_id: bool,
    keeps_names: bool,
    has_styles: bool,
    written: usize,
}

/// The computed font size of `node`, which `em` and, on the root, `rem` lengths refer to.
/// Font sizes that only usvg reads, such as those of the attribute, do not count here.
pub(crate) fn computed_font_size(doc: &Document, node: NodeId) -> f32 {
    doc.primary_styles(node)
        .map(|style| style.get_font().font_size.computed_size().px())
        .filter(|size| size.is_finite() && *size > 0.0)
        .unwrap_or(16.0)
}

impl<'a> SvgWriter<'a> {
    fn new(doc: &'a Document, host: NodeId, prefix: &'a str) -> Self {
        Self {
            doc,
            out: String::new(),
            prefix,
            verbatim: false,
            root_font_px: computed_font_size(doc, host),
            has_reserved_id: false,
            keeps_names: true,
            has_styles: false,
            written: 0,
        }
    }

    fn verbatim(doc: &'a Document, prefix: &'a str, keeps_names: bool) -> Self {
        Self {
            doc,
            out: String::new(),
            prefix,
            verbatim: true,
            root_font_px: 16.0,
            has_reserved_id: false,
            keeps_names,
            has_styles: false,
            written: 0,
        }
    }

    /// Write the start tag of `element` up to its last attribute, under another `name` if the
    /// caller wants it to be read as another kind of element.
    fn write_tag(&mut self, node: NodeId, element: &ElementData, nesting: usize, name: &str) {
        let styles = if self.verbatim {
            None
        } else {
            self.doc.primary_styles(node)
        };
        let mut stamps: Vec<(&'static str, String)> = Vec::new();
        let mut style_stamp: Option<String> = None;
        let mut transform_stamped = false;
        if let Some(style) = styles.as_deref() {
            collect_stamps(
                self.doc,
                node,
                element,
                nesting,
                style,
                &mut stamps,
                &mut style_stamp,
                &mut transform_stamped,
            );
        }
        let stamp_id = if !self.verbatim && nesting > 0 {
            let pool = self.doc.attr_pool();
            let has_id = element.attrs(pool).iter().any(|attr| {
                attr.name.ns() == NamespaceId::None
                    && &**pool.names.name(attr.name) == "id"
                    && !self.doc.strings().get(attr.value).is_empty()
            });
            (!has_id).then(|| synthetic_id(self.prefix, self.written))
        } else {
            None
        };
        self.written += 1;
        self.has_styles |= name == "style";
        self.out.push('<');
        self.out.push_str(name);
        if nesting == 0 && !self.verbatim {
            self.out.push_str(" xmlns=\"");
            self.out.push_str(SVG_NS);
            self.out.push_str("\" xmlns:xlink=\"");
            self.out.push_str(XLINK_NS);
            self.out.push('"');
        }
        self.write_attrs(
            element,
            nesting,
            styles.as_deref(),
            &stamps,
            style_stamp,
            transform_stamped,
            stamp_id.as_deref(),
        );
    }

    fn write_element(&mut self, node: NodeId, nesting: usize) {
        if nesting >= MAX_SVG_WRITE_NESTING {
            return;
        }
        let Some(element) = self.doc.element(node) else {
            return;
        };
        let doc = self.doc;
        if !is_written(doc, element, nesting == 0) {
            return;
        }
        if nesting > 0 && is_description(doc, element) {
            // Selectors such as `:first-child` can tell that it is there.
            // Nothing else about it shows.
            self.written += 1;
            self.out.push_str("<title />");
            return;
        }
        self.write_tag(node, element, nesting, doc.tag_name(element));
        let mut children = doc.children(node);
        children.retain(|id| {
            doc.links(*id)
                .is_some_and(|links| matches!(links.kind, NodeKind::Element | NodeKind::Text))
        });
        if children.is_empty() && nesting > 0 {
            self.out.push_str(" />");
            return;
        }
        self.out.push('>');
        for child in children {
            match self.doc.links(child).map(|links| links.kind) {
                Some(NodeKind::Element) => self.write_element(child, nesting + 1),
                Some(NodeKind::Text) => {
                    if let Some(text) = self.doc.text(child) {
                        escape_text(text, &mut self.out);
                    }
                }
                _ => {}
            }
        }
        self.out.push_str("</");
        self.out.push_str(doc.tag_name(element));
        self.out.push('>');
    }

    #[allow(clippy::too_many_arguments)]
    fn write_attrs(
        &mut self,
        element: &ElementData,
        nesting: usize,
        styles: Option<&ComputedValues>,
        stamps: &[(&'static str, String)],
        mut style_stamp: Option<String>,
        transform_stamped: bool,
        stamp_id: Option<&str>,
    ) {
        let viewport = self.doc.viewport();
        let viewport = (viewport.width, viewport.height);
        let mut has_style_attr = false;
        let pool = self.doc.attr_pool();
        for attr in element.attrs(pool) {
            let local = &**pool.names.name(attr.name);
            let attr_ns = attr.name.ns();
            if attr_ns == NamespaceId::Xmlns || local == "xmlns" || local.starts_with("xmlns:") {
                continue;
            }
            if stamps.iter().any(|(name, _)| *name == local) {
                continue;
            }
            if stamp_id.is_some() && local == "id" {
                continue;
            }
            if !self.keeps_names && is_name(local) {
                continue;
            }
            if attr_ns == NamespaceId::Custom {
                continue;
            }
            if local.contains(':') && !local.starts_with("xlink:") && !local.starts_with("xml:") {
                continue;
            }
            let prefix = match attr_ns {
                NamespaceId::XLink => "xlink:",
                NamespaceId::Xml => "xml:",
                _ => "",
            };
            let mut value = self.doc.strings().get(attr.value).to_string();
            if value.contains("var(") {
                if let Some(style) = styles {
                    if let Some(resolved) = substitute_css_vars(&value, style) {
                        value = resolved;
                    }
                }
            }
            if local == "style" {
                has_style_attr = true;
                // Declarations that a script changed are written as CSS serializes them, in lower
                // case, and usvg only knows this keyword with the capital that authors use.
                if value.contains("currentcolor") {
                    value = value.replace("currentcolor", "currentColor");
                }
                if transform_stamped {
                    value = strip_transform_declarations(&value);
                }
                if let Some(stamp) = style_stamp.take() {
                    if !value.is_empty() {
                        value.push(';');
                    }
                    value.push_str(&stamp);
                }
                if nesting == 0 && !self.verbatim {
                    if !value.is_empty() {
                        value.push(';');
                    }
                    value.push_str("background-color:initial!important");
                }
            } else if local == "id" {
                // Hoisted targets keep the ids that authors gave them, so theirs can collide with
                // a synthetic one as well.
                self.has_reserved_id |= value.starts_with(SVG_SNAPSHOT_SEED);
            }
            if SVG_COLOR_ATTRS.contains(&local) {
                value = normalize_color_attr(&value);
            } else if local == "font-size" {
                if let Some(px) = resolve_font_size_attr(&value, self.root_font_px) {
                    value = format!("{px}");
                }
            } else if SVG_GEOMETRY_ATTRS.contains(&local) {
                if let Some(px) = resolve_viewport_unit(&value, viewport, self.root_font_px) {
                    value = format!("{px}");
                }
            }
            self.out.push(' ');
            self.out.push_str(prefix);
            self.out.push_str(local);
            self.out.push_str("=\"");
            escape_attr(&value, &mut self.out);
            self.out.push('"');
        }
        if nesting == 0 && !self.verbatim && !has_style_attr {
            self.out
                .push_str(" style=\"background-color:initial!important\"");
        }
        if let Some(stamp) = style_stamp.take() {
            self.out.push_str(" style=\"");
            escape_attr(&stamp, &mut self.out);
            self.out.push('"');
        }
        for (name, value) in stamps {
            self.out.push(' ');
            self.out.push_str(name);
            self.out.push_str("=\"");
            escape_attr(value, &mut self.out);
            self.out.push('"');
        }
        if let Some(id) = stamp_id {
            self.out.push_str(" id=\"");
            escape_attr(id, &mut self.out);
            self.out.push('"');
        }
    }
}

fn collect_stamps(
    doc: &Document,
    node: NodeId,
    element: &ElementData,
    nesting: usize,
    style: &ComputedValues,
    stamps: &mut Vec<(&'static str, String)>,
    style_stamp: &mut Option<String>,
    transform_stamped: &mut bool,
) {
    let local: &str = doc.tag_name(element);
    let parent_style = doc
        .links(node)
        .and_then(|links| links.parent)
        .and_then(|parent| doc.primary_styles(parent));
    let parent = parent_style.as_deref();
    let font_size = style.get_font().font_size.computed_size().px();
    let mut own = 0u8;
    let pool = doc.attr_pool();
    for attr in element.attrs(pool) {
        if attr.name.ns() != NamespaceId::None {
            continue;
        }
        own |= match &**pool.names.name(attr.name) {
            "font-size" => 1,
            "fill" => 2,
            "stroke" => 4,
            "color" => 8,
            "fill-opacity" => 16,
            "stroke-opacity" => 32,
            _ => 0,
        };
    }
    let has_font_size_attr = own & 1 != 0;
    let parent_font_size = parent.map(|parent| parent.get_font().font_size.computed_size().px());
    let differs_from_parent = parent_font_size
        .map_or((font_size - 16.0).abs() > f32::EPSILON, |parent| {
            (font_size - parent).abs() > f32::EPSILON
        });
    let should_stamp_font_size = if has_font_size_attr {
        differs_from_parent
    } else if nesting == 0 {
        (font_size - 16.0).abs() > f32::EPSILON
    } else {
        differs_from_parent
    };
    if should_stamp_font_size {
        stamps.push(("font-size", format!("{font_size}")));
    }
    if nesting > 0 {
        let effects = style.get_effects();
        if effects.opacity != 1.0 {
            stamps.push(("opacity", format!("{}", effects.opacity)));
        }
        if effects.mix_blend_mode != Blend::Normal {
            *style_stamp = Some(format!(
                "mix-blend-mode:{}",
                effects.mix_blend_mode.to_css_string()
            ));
        }
    }
    let display_none = style.get_box().get_display().is_none();
    if display_none {
        stamps.push(("display", "none".to_string()));
    }
    let visibility = *style.get_visibility();
    if nesting == 0 && visibility != Visibility::Visible {
        stamps.push(("visibility", "hidden".to_string()));
    } else if nesting > 0 {
        let parent_visibility = parent.map(|parent| *parent.get_visibility());
        if parent_visibility != Some(visibility) {
            let value = if visibility == Visibility::Visible {
                "visible"
            } else {
                "hidden"
            };
            stamps.push(("visibility", value.to_string()));
        }
    }
    if nesting > 0 && element.ns().is_svg() {
        if let Some(matrix) = svg_transform_attr(style) {
            stamps.push(("transform", matrix));
            *transform_stamped = true;
        }
    }
    if !is_paint_element(local) {
        return;
    }
    let has_own_fill = own & 2 != 0;
    let has_own_stroke = own & 4 != 0;
    let has_own_color = own & 8 != 0;
    let fill_kind = &style.get_fill().kind;
    let stroke_kind = &style.get_stroke().kind;
    let fill_is_initial = is_initial_fill(fill_kind);
    let stroke_is_none = matches!(stroke_kind, SVGPaintKind::None);
    let parent_fill_kind = parent.map(|parent| &parent.get_fill().kind);
    if should_stamp_paint(
        fill_kind,
        parent_fill_kind,
        style,
        parent,
        nesting,
        has_own_fill,
        fill_is_initial,
    ) {
        if let Some(fill) = paint_attr_for(fill_kind, style, nesting) {
            stamps.push(("fill", fill));
        }
    }
    let parent_stroke_kind = parent.map(|parent| &parent.get_stroke().kind);
    if should_stamp_paint(
        stroke_kind,
        parent_stroke_kind,
        style,
        parent,
        nesting,
        has_own_stroke,
        stroke_is_none,
    ) {
        if let Some(stroke) = paint_attr_for(stroke_kind, style, nesting) {
            stamps.push(("stroke", stroke));
        }
    }
    if nesting == 0 && !has_own_color {
        let color = srgb_color_attr(style.get_color());
        stamps.push(("color", color));
    } else if nesting > 0 {
        let parent_color = parent.map(|parent| *parent.get_color());
        if parent_color != Some(*style.get_color()) {
            stamps.push(("color", srgb_color_attr(style.get_color())));
        }
    }
    let fill_opacity = svg_opacity_value(style.get_fill_opacity());
    let parent_fill_opacity = parent.map(|parent| svg_opacity_value(parent.get_fill_opacity()));
    stamp_opacity(
        stamps,
        "fill-opacity",
        fill_opacity,
        parent_fill_opacity,
        nesting,
        own & 16 != 0,
    );
    let stroke_opacity = svg_opacity_value(style.get_stroke_opacity());
    let parent_stroke_opacity = parent.map(|parent| svg_opacity_value(parent.get_stroke_opacity()));
    stamp_opacity(
        stamps,
        "stroke-opacity",
        stroke_opacity,
        parent_stroke_opacity,
        nesting,
        own & 32 != 0,
    );
}

fn should_stamp_paint(
    kind: &SvgPaintKind,
    parent_kind: Option<&SvgPaintKind>,
    style: &ComputedValues,
    parent: Option<&ComputedValues>,
    nesting: usize,
    has_own: bool,
    is_default: bool,
) -> bool {
    if nesting == 0 {
        let inherits = parent_kind
            .zip(parent)
            .is_some_and(|(parent_kind, parent)| {
                same_paint_as_parent(kind, parent_kind, style, parent)
            });
        if inherits {
            !has_own && !is_default
        } else {
            !is_default || has_own
        }
    } else {
        match (parent_kind, parent) {
            (Some(parent_kind), Some(parent)) => {
                !same_paint_as_parent(kind, parent_kind, style, parent)
            }
            _ => !is_default,
        }
    }
}

fn stamp_opacity(
    stamps: &mut Vec<(&'static str, String)>,
    name: &'static str,
    opacity: f32,
    parent_opacity: Option<f32>,
    nesting: usize,
    has_own: bool,
) {
    let differs = parent_opacity != Some(opacity);
    if (differs || (nesting == 0 && opacity != 1.0)) && (opacity != 1.0 || has_own) {
        stamps.push((name, format!("{opacity}")));
    }
}

fn is_paint_element(local: &str) -> bool {
    matches!(
        local,
        "svg"
            | "g"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "tspan"
            | "textPath"
            | "use"
    )
}

fn same_paint_as_parent(
    kind: &SvgPaintKind,
    parent_kind: &SvgPaintKind,
    style: &ComputedValues,
    parent: &ComputedValues,
) -> bool {
    parent_kind == kind
        && (!matches!(kind, SVGPaintKind::Color(GenericColor::CurrentColor))
            || style.get_color() == parent.get_color())
}

fn is_initial_fill(kind: &SvgPaintKind) -> bool {
    matches!(
        kind,
        SVGPaintKind::Color(GenericColor::Absolute(abs))
            if *abs.to_color_space(ColorSpace::Srgb).raw_components() == [0.0, 0.0, 0.0, 1.0]
    )
}

fn paint_attr_for(
    kind: &SvgPaintKind,
    computed: &ComputedValues,
    nesting: usize,
) -> Option<String> {
    if nesting == 0 && matches!(kind, SVGPaintKind::Color(GenericColor::CurrentColor)) {
        return Some("currentColor".to_string());
    }
    paint_attr(kind, computed)
}

fn paint_attr(kind: &SvgPaintKind, computed: &ComputedValues) -> Option<String> {
    match kind {
        SVGPaintKind::None => Some("none".to_string()),
        SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke => None,
        SVGPaintKind::PaintServer(url) => {
            let css = url.to_css_string();
            let inner = css
                .trim_start_matches("url(")
                .trim_end_matches(')')
                .trim_matches('"')
                .trim_matches('\'');
            inner.rfind('#').map(|at| format!("url({})", &inner[at..]))
        }
        SVGPaintKind::Color(GenericColor::CurrentColor) => {
            Some(srgb_color_attr(computed.get_color()))
        }
        SVGPaintKind::Color(color) => {
            let absolute = color.resolve_to_absolute(computed.get_color());
            Some(srgb_color_attr(&absolute))
        }
    }
}

fn srgb_color_attr(color: &style::color::AbsoluteColor) -> String {
    let srgb = color.to_color_space(ColorSpace::Srgb);
    let to_u8 = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = (
        to_u8(srgb.components.0),
        to_u8(srgb.components.1),
        to_u8(srgb.components.2),
    );
    let alpha = if srgb.alpha.is_nan() {
        1.0
    } else {
        srgb.alpha.clamp(0.0, 1.0)
    };
    if alpha >= 1.0 {
        format!("rgb({r},{g},{b})")
    } else {
        format!("rgba({r},{g},{b},{alpha})")
    }
}

fn svg_opacity_value(opacity: &style::values::computed::SVGOpacity) -> f32 {
    match opacity {
        SVGOpacity::Opacity(value) => *value,
        _ => 1.0,
    }
}

fn svg_transform_attr(style: &ComputedValues) -> Option<String> {
    let [a, b, c, d, e, f] = css_transform(style)?.as_coeffs();
    Some(format!("matrix({a} {b} {c} {d} {e} {f})"))
}

/// The transform that CSS gives an element, which replaces the one of its attribute.
/// It is `None` without one or if it changes nothing.
pub(crate) fn css_transform(style: &ComputedValues) -> Option<Affine> {
    let box_style = style.get_box();
    let reference_box = euclid::default::Rect::new(
        euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
        euclid::default::Size2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
    );
    let translate = match &box_style.translate {
        Translate::None => None,
        Translate::Translate(x, y, _z) => Some(Vec2::new(
            x.resolve(reference_box.width()).px() as f64,
            y.resolve(reference_box.height()).px() as f64,
        )),
    };
    let rotate = match &box_style.rotate {
        Rotate::None => None,
        Rotate::Rotate(angle) => Some(angle.radians64()),
        Rotate::Rotate3D(x, y, z, angle) if *x == 0.0 && *y == 0.0 && *z != 0.0 => {
            Some(angle.radians64() * z.signum() as f64)
        }
        Rotate::Rotate3D(..) => None,
    };
    let scale = match &box_style.scale {
        Scale::None => None,
        Scale::Scale(x, y, _z) => Some(Vec2::new(*x as f64, *y as f64)),
    };
    let transform = if box_style.transform.0.is_empty() {
        None
    } else {
        box_style
            .transform
            .to_transform_3d_matrix(Some(&reference_box))
            .ok()
            .and_then(|(matrix, _)| {
                if matrix.m14 == 0.0 && matrix.m24 == 0.0 && matrix.m44 == 1.0 {
                    Some(Affine::new(
                        [
                            matrix.m11, matrix.m12, matrix.m21, matrix.m22, matrix.m41, matrix.m42,
                        ]
                        .map(|value| value as f64),
                    ))
                } else {
                    None
                }
            })
    };
    if translate.is_none() && rotate.is_none() && scale.is_none() && transform.is_none() {
        return None;
    }
    let origin = &box_style.transform_origin;
    let origin_translation = Affine::translate(Vec2::new(
        origin.horizontal.resolve(reference_box.width()).px() as f64,
        origin.vertical.resolve(reference_box.height()).px() as f64,
    ));
    let mut resolved = Affine::IDENTITY;
    if let Some(translation) = translate {
        resolved *= Affine::translate(translation);
    }
    if let Some(rotation) = rotate {
        resolved *= Affine::rotate(rotation);
    }
    if let Some(scale) = scale {
        resolved *= Affine::scale_non_uniform(scale.x, scale.y);
    }
    if let Some(transform) = transform {
        resolved *= transform;
    }
    resolved = origin_translation * resolved * origin_translation.inverse();
    (resolved != Affine::IDENTITY).then_some(resolved)
}

fn strip_transform_declarations(style: &str) -> String {
    style
        .split(';')
        .filter(|declaration| {
            let property = declaration
                .split_once(':')
                .map_or("", |(name, _)| name)
                .trim();
            !property.eq_ignore_ascii_case("transform")
                && !property.eq_ignore_ascii_case("transform-origin")
        })
        .collect::<Vec<_>>()
        .join(";")
}

pub(crate) fn resolve_viewport_unit(
    value: &str,
    viewport: (f32, f32),
    root_font_px: f32,
) -> Option<f32> {
    let value = value.trim();
    let number_len = value
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .len();
    let (number, unit) = value.split_at(number_len);
    let number: f32 = number.trim().parse().ok()?;
    if unit == "rem" {
        return Some(number * root_font_px);
    }
    let (width, height) = viewport;
    let basis = match unit {
        "vh" => height,
        "vw" => width,
        "vmin" => width.min(height),
        "vmax" => width.max(height),
        _ => return None,
    };
    Some(number * basis / 100.0)
}

const CSS_COLOR_FUNCTIONS: [&str; 8] = [
    "var(",
    "color-mix(",
    "light-dark(",
    "oklch(",
    "oklab(",
    "lch(",
    "lab(",
    "color(",
];

fn needs_css_resolution(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value == "none" || value.eq_ignore_ascii_case("currentcolor") {
        return false;
    }
    if value.starts_with("url(") {
        return false;
    }
    CSS_COLOR_FUNCTIONS
        .iter()
        .any(|function| value.contains(function))
}

fn normalize_color_attr(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return "currentColor".to_string();
    }
    if !needs_css_resolution(trimmed) {
        return value.to_string();
    }
    parse_css_color(trimmed).unwrap_or_else(|| value.to_string())
}

fn parse_css_color(value: &str) -> Option<String> {
    match parse_computed_color(value)? {
        GenericColor::Absolute(abs) => Some(srgb_color_attr(&abs)),
        _ => None,
    }
}

#[inline(never)]
fn escape_into(value: &str, out: &mut String, escape_quotes: bool) {
    let mut start = 0;
    for (index, ch) in value.char_indices() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if escape_quotes => "&quot;",
            _ => continue,
        };
        out.push_str(&value[start..index]);
        out.push_str(entity);
        start = index + ch.len_utf8();
    }
    out.push_str(&value[start..]);
}

fn escape_attr(value: &str, out: &mut String) {
    escape_into(value, out, true);
}

fn escape_text(value: &str, out: &mut String) {
    escape_into(value, out, false);
}

fn collect_fragment_refs(html: &str, out: &mut Vec<String>) {
    for tag in FRAGMENT_REF_ELEMENTS {
        let mut rest = html;
        while let Some(position) = rest.find(tag) {
            rest = &rest[position + tag.len()..];
            let at_boundary = match rest.chars().next() {
                Some(ch) => ch.is_whitespace() || ch == '>' || ch == '/',
                None => false,
            };
            let Some(tag_end) = rest.find('>') else {
                break;
            };
            if at_boundary {
                if let Some(id) = fragment_href_id(&rest[..tag_end]) {
                    out.push(id);
                }
            }
            rest = &rest[tag_end..];
        }
    }
}

fn fragment_href_id(tag: &str) -> Option<String> {
    let after = &tag[tag.find("href=\"#")? + 7..];
    let end = after.find('"')?;
    (end > 0 && end <= 256).then(|| after[..end].to_string())
}

fn collect_ids(html: &str, out: &mut std::collections::HashSet<String>) {
    let mut rest = html;
    while let Some(position) = rest.find(" id=\"") {
        rest = &rest[position + 5..];
        let Some(end) = rest.find('"') else {
            break;
        };
        out.insert(rest[..end].to_string());
        rest = &rest[end..];
    }
}

fn hoisted_depth(doc: &Document, node: NodeId, cache: &mut FxHashMap<NodeId, usize>) -> usize {
    let mut path = Vec::new();
    let mut current = Some(node);
    let mut depth = 0;
    while let Some(id) = current {
        if let Some(&known) = cache.get(&id) {
            depth = known;
            break;
        }
        path.push(id);
        current = doc.links(id).and_then(|links| links.parent);
    }
    for id in path.into_iter().rev() {
        depth += 1;
        cache.insert(id, depth);
    }
    cache.get(&node).copied().unwrap_or(depth)
}

fn hoist_external_refs(doc: &Document, source: &mut SvgSource, keeps_names: bool) {
    let outer_html = &mut source.text;
    if !outer_html.contains("href=\"#") {
        return;
    }
    let mut queue = Vec::new();
    collect_fragment_refs(outer_html, &mut queue);
    if queue.is_empty() {
        return;
    }
    let mut present = std::collections::HashSet::new();
    collect_ids(outer_html, &mut present);
    let mut seen = std::collections::HashSet::new();
    let mut depths = FxHashMap::default();
    queue.sort_by_key(|id| {
        doc.get_element_by_id(id)
            .map_or(0, |node| hoisted_depth(doc, node, &mut depths))
    });
    let mut defs = String::new();
    let mut cursor = 0;
    while cursor < queue.len() {
        let id = queue[cursor].clone();
        cursor += 1;
        if !seen.insert(id.clone()) || present.contains(&id) {
            continue;
        }
        let target = doc.get_element_by_id(&id);
        source.borrowed.push((id, target));
        let Some(target_id) = target else {
            continue;
        };
        let before = defs.len();
        let mut writer = SvgWriter::verbatim(doc, SYNTHETIC_ID_PREFIX, keeps_names);
        writer.write_element(target_id, 0);
        source.has_reserved_id |= writer.has_reserved_id;
        source.has_styles |= writer.has_styles;
        defs.push_str(&writer.out);
        collect_fragment_refs(&defs[before..], &mut queue);
        collect_ids(&defs[before..], &mut present);
    }
    if defs.is_empty() {
        return;
    }
    if let Some(open_end) = outer_html.find('>') {
        outer_html.insert_str(open_end + 1, &format!("<defs>{defs}</defs>"));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LengthUnit {
    Px,
    In,
    Cm,
    Mm,
    Pt,
    Pc,
    Em,
    Ex,
    Percent,
}

#[derive(Clone, Copy)]
struct DeclaredLength {
    number: f32,
    unit: LengthUnit,
}

impl DeclaredLength {
    fn px(self, resolved: f32) -> Option<f32> {
        Some(match self.unit {
            LengthUnit::Px => self.number,
            LengthUnit::In => self.number * 96.0,
            LengthUnit::Cm => self.number * 96.0 / 2.54,
            LengthUnit::Mm => self.number * 96.0 / 25.4,
            LengthUnit::Pt => self.number * 96.0 / 72.0,
            LengthUnit::Pc => self.number * 16.0,
            LengthUnit::Em | LengthUnit::Ex => resolved,
            LengthUnit::Percent => return None,
        })
    }

    fn intrinsic(self, resolved: f32) -> Option<f32> {
        if !self.number.is_finite() || self.number < 0.0 {
            return None;
        }
        self.px(resolved)
    }

    fn strips_for_invalid_size(self) -> bool {
        self.number <= 0.0
    }

    fn viewport_length(self) -> Option<SvgLength> {
        if !self.number.is_finite() {
            return None;
        }
        if self.unit == LengthUnit::Percent {
            return Some(SvgLength::Percent(self.number));
        }
        self.px(0.0).map(SvgLength::Px)
    }
}

fn parse_length(raw: &str) -> Option<DeclaredLength> {
    let lower = raw.to_ascii_lowercase();
    let (number, unit) = parse_length_token(&lower)?;
    let unit = match unit {
        "" | "px" => LengthUnit::Px,
        "in" => LengthUnit::In,
        "cm" => LengthUnit::Cm,
        "mm" => LengthUnit::Mm,
        "pt" => LengthUnit::Pt,
        "pc" => LengthUnit::Pc,
        "em" => LengthUnit::Em,
        "ex" => LengthUnit::Ex,
        "%" => LengthUnit::Percent,
        _ => return None,
    };
    Some(DeclaredLength { number, unit })
}

fn root_declared_length(root: &roxmltree::Node, name: &str) -> Option<DeclaredLength> {
    let from_style = root.attribute("style").and_then(|style| {
        style.split(';').rev().find_map(|declaration| {
            let (property, value) = declaration.split_once(':')?;
            property
                .trim()
                .eq_ignore_ascii_case(name)
                .then(|| parse_length(value.trim()))
                .flatten()
        })
    });
    from_style.or_else(|| root.attribute(name).and_then(parse_length))
}

fn root_tag_bounds(source: &str) -> Option<(usize, usize)> {
    let start = source.find("<svg")?;
    let after = start + 4;
    let next = source[after..].chars().next()?;
    if !(next.is_whitespace() || next == '>' || next == '/') {
        return None;
    }
    let bytes = source.as_bytes();
    let mut index = after;
    let mut quote = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(active) => {
                if byte == active {
                    quote = None;
                }
            }
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some((start, index)),
                _ => {}
            },
        }
        index += 1;
    }
    None
}

fn rewrite_root_tag(source: &str, remove: &[&str], add: &[(&str, String)]) -> String {
    let Some((start, end)) = root_tag_bounds(source) else {
        return source.to_string();
    };
    let inner = &source[start + 4..end];
    let self_closing = inner.trim_end().ends_with('/');
    let body = inner.trim_end().trim_end_matches('/');
    let mut attrs: Vec<&str> = Vec::new();
    let bytes = body.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let attr_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'=' {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index < bytes.len() && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let active = bytes[index];
                index += 1;
                while index < bytes.len() && bytes[index] != active {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            } else {
                while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                    index += 1;
                }
            }
        }
        let attr = &body[attr_start..index];
        let name = attr
            .split(|ch: char| ch.is_whitespace() || ch == '=')
            .next()
            .unwrap_or("");
        let removed = remove.iter().any(|item| item.eq_ignore_ascii_case(name))
            || add.iter().any(|(item, _)| item.eq_ignore_ascii_case(name));
        if !removed {
            attrs.push(attr);
        }
    }
    let mut out = String::with_capacity(source.len() + 64);
    out.push_str(&source[..start]);
    out.push_str("<svg");
    for attr in attrs {
        out.push(' ');
        out.push_str(attr);
    }
    for (name, value) in add {
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        escape_attr(value, &mut out);
        out.push('"');
    }
    out.push_str(if self_closing { " />" } else { ">" });
    out.push_str(&source[end + 1..]);
    out
}

fn parse_usvg(
    source: &str,
    options: &usvg::Options,
    resolvers: &usvg::Resolvers,
) -> Result<usvg::Tree, usvg::Error> {
    usvg::Tree::from_str(source, options, resolvers)
}

/// The colour that the root paints like a page's canvas: over the whole image, whatever opacity
/// or `display` it has. Only the root is styled, so its rules cannot depend on its content.
fn root_background(svg: &roxmltree::Document, width: f32, height: f32) -> Option<Rgba8> {
    let root = svg.root_element();
    let is_css = |style: &roxmltree::Node| {
        let kind = style.attribute("type").unwrap_or_default().trim();
        kind.is_empty() || kind.eq_ignore_ascii_case("text/css")
    };
    let sheets: Vec<(String, Option<&str>)> = svg
        .descendants()
        .filter(|node| node.has_tag_name("style") && is_css(node))
        .map(|style| {
            let text = style.children().filter(|child| child.is_text());
            let css = text.filter_map(|child| child.text()).collect();
            (css, style.attribute("media"))
        })
        .collect();
    let inline = root.attribute("style").unwrap_or_default();
    if !inline.contains(BACKGROUND) && !sheets.iter().any(|(css, _)| css.contains(BACKGROUND)) {
        return None;
    }
    let base_url = url::Url::parse("about:kitesurf-svg").ok()?;
    let viewport = Viewport {
        width,
        height,
        hidpi_scale: 1.0,
    };
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_xml(true);
    let host = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    for attr in root.attributes().filter(|attr| attr.namespace().is_none()) {
        let name = LocalName::from(attr.name());
        doc.set_attr(host, name, NamespaceId::None, None, attr.value());
    }
    doc.append_child(doc.root(), host);
    for (css, media) in &sheets {
        let style = doc.create_element(LocalName::from("style"), NamespaceId::Svg, None);
        doc.append_child(host, style);
        doc.add_linked_stylesheet(style, css, *media);
    }
    doc.resolve_styles();
    let color = doc.with_computed_style(host, |style| {
        let color = &style.get_background().background_color;
        resolve_color(color, &current_color(style))
    })?;
    (!color.is_transparent()).then_some(color)
}

fn parse_svg_text(
    text: &str,
    fragment: Option<&str>,
    role: SvgRole<'_>,
) -> Result<ParsedSvg, usvg::Error> {
    crate::resources::fonts::with_wave_font_registry(|registry| {
        parse_svg_text_with_fonts(text, registry, fragment, role)
    })
}

fn parse_svg_text_with_fonts(
    text: &str,
    registry: &FontRegistry,
    fragment: Option<&str>,
    role: SvgRole<'_>,
) -> Result<ParsedSvg, usvg::Error> {
    if !matches!(role, SvgRole::NestedImage) {
        NESTED_SVG_BUDGET.with(|budget| budget.set(0));
    }
    if crate::dom::xml_document::check_entity_declarations(text).is_err()
        || crate::dom::xml_document::nesting_bound(text) > crate::dom::xml_document::MAX_NESTING
    {
        return Err(usvg::Error::ElementsLimitReached);
    }
    let xml_options = roxmltree::ParsingOptions {
        allow_dtd: true,
        nodes_limit: 200_000,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(text, xml_options)
        .map_err(usvg::Error::ParsingFailed)?;
    let root = doc.root_element();
    let declared_width = root_declared_length(&root, "width");
    let declared_height = root_declared_length(&root, "height");
    let root_viewbox = root.attribute("viewBox").and_then(parse_view_box);
    let view_viewbox = fragment
        .and_then(|id| {
            doc.descendants().find_map(|node| {
                (node.is_element()
                    && node.tag_name().name() == "view"
                    && node.attribute("id") == Some(id))
                .then(|| node.attribute("viewBox").and_then(parse_view_box))
                .flatten()
            })
        })
        .filter(|[_, _, width, height]| *width > 0.0 && *height > 0.0);
    let viewbox = view_viewbox.or(root_viewbox);
    let viewbox_ratio = viewbox
        .and_then(|[_, _, width, height]| (width > 0.0 && height > 0.0).then_some(width / height));
    let degenerate_view_box = viewbox.is_some_and(|[_, _, width, height]| {
        width >= 0.0 && height >= 0.0 && (width == 0.0 || height == 0.0)
    });
    let preserve_aspect = parse_preserve_aspect(root.attribute("preserveAspectRatio"));
    let viewport = SvgViewport {
        view_box: viewbox,
        preserve_aspect,
        declared_width: declared_width.and_then(DeclaredLength::viewport_length),
        declared_height: declared_height.and_then(DeclaredLength::viewport_length),
    };
    let mut source = text.to_string();
    if let Some([x, y, width, height]) = view_viewbox {
        source = rewrite_root_tag(
            &source,
            &["viewBox"],
            &[("viewBox", format!("{x} {y} {width} {height}"))],
        );
    }
    if degenerate_view_box {
        source = rewrite_root_tag(&source, &["display"], &[("display", "none".to_string())]);
    }
    let is_image = matches!(role, SvgRole::Image);
    let image_viewbox = if is_image && !degenerate_view_box {
        viewbox.filter(|[_, _, width, height]| *width > 0.0 && *height > 0.0)
    } else {
        None
    };
    if let Some([_, _, width, height]) = image_viewbox {
        source = rewrite_root_tag(
            &source,
            &["viewBox", "width", "height"],
            &[
                ("width", format!("{width}")),
                ("height", format!("{height}")),
            ],
        );
    }
    let mut options = usvg::Options::default();
    options.font_size = 16.0;
    let images = match role {
        SvgRole::Inline(images) => Some(images),
        SvgRole::Image | SvgRole::NestedImage => None,
    };
    let may_have_background = images.is_none() && text.contains(BACKGROUND);
    options.style_sheet = may_have_background.then(|| NO_VIEWBOX_BACKGROUND.to_string());
    let font_resolver = SvgFontResolver { registry };
    let resolvers = usvg::Resolvers {
        image_href: svg_image_href_resolver(images),
        font: &font_resolver,
    };
    let tree = match parse_usvg(&source, &options, &resolvers) {
        Ok(tree) => tree,
        Err(usvg::Error::InvalidSize) => {
            let mut remove = Vec::new();
            if declared_width.is_some_and(DeclaredLength::strips_for_invalid_size) {
                remove.push("width");
            }
            if declared_height.is_some_and(DeclaredLength::strips_for_invalid_size) {
                remove.push("height");
            }
            source = rewrite_root_tag(&source, &remove, &[]);
            parse_usvg(&source, &options, &resolvers)?
        }
        Err(error) => return Err(error),
    };
    let tree_size = tree.size();
    let intrinsic_width = declared_width.and_then(|len| len.intrinsic(tree_size.width()));
    let intrinsic_height = declared_height.and_then(|len| len.intrinsic(tree_size.height()));
    // An inline <svg> with no width/height attributes uses its CSS box as the viewport:
    // keep usvg's default 100x100 tree and do not synthesize the 300x150 image size.
    let inline_sized_by_css =
        fragment.is_none() && declared_width.is_none() && declared_height.is_none();
    let normalized = if inline_sized_by_css || viewbox.is_some() {
        None
    } else {
        match (intrinsic_width, intrinsic_height, viewbox_ratio) {
            (Some(width), None, None) if width > 0.0 => Some((width, 150.0)),
            (None, Some(height), None) if height > 0.0 => Some((300.0, height)),
            (Some(width), None, Some(ratio)) if width > 0.0 => Some((width, width / ratio)),
            (None, Some(height), Some(ratio)) if height > 0.0 => Some((height * ratio, height)),
            (None, None, None) => Some((300.0, 150.0)),
            _ => None,
        }
    };
    let tree = if let Some((width, height)) = normalized {
        let normalized_source = rewrite_root_tag(
            &source,
            &["width", "height"],
            &[
                ("width", format!("{width}")),
                ("height", format!("{height}")),
            ],
        );
        parse_usvg(&normalized_source, &options, &resolvers)?
    } else {
        tree
    };
    let natural_width = intrinsic_width;
    let natural_height = intrinsic_height;
    let aspect_ratio = natural_width
        .zip(natural_height)
        .map(|(width, height)| width / height)
        .filter(|ratio| ratio.is_finite() && *ratio > 0.0)
        .or(viewbox_ratio);
    let background = if may_have_background {
        let (width, height) = DEFAULT_OBJECT_SIZE;
        let width = natural_width.filter(|size| *size > 0.0).unwrap_or(width);
        let height = natural_height.filter(|size| *size > 0.0).unwrap_or(height);
        root_background(&doc, width, height)
    } else {
        None
    };
    let has_own_size = natural_width.is_some() && natural_height.is_some();
    let is_relative =
        is_image && image_viewbox.is_none() && !has_own_size && has_relative_content(&source);
    let relative = is_relative.then(|| {
        let root_style = root.attribute("style").unwrap_or_default();
        Rc::new(RelativeSvg::new(source, root_style, options))
    });
    Ok(ParsedSvg {
        tree: Arc::new(tree),
        natural_width,
        natural_height,
        aspect_ratio,
        view_box: viewport.view_box,
        preserve_aspect: viewport.preserve_aspect,
        declared_width: viewport.declared_width,
        declared_height: viewport.declared_height,
        background,
        relative,
    })
}

#[cfg(test)]
mod tests {
    use wave_paint::Rgba8;

    use super::{parse_svg_data, parse_svg_image_data};

    const SOURCE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"
        viewBox="0 0 100 100"><view id="t" viewBox="-100 -100 200 200"/>
        <rect width="100" height="100" fill="green"/></svg>"##;

    fn root_view_box(tree: &usvg::Tree) -> [f32; 4] {
        let transform = match tree.root().children() {
            [usvg::Node::Group(group)] => group.abs_transform(),
            _ => usvg::Transform::default(),
        };
        let (sx, sy) = transform.get_scale();
        let size = tree.size();
        [
            -transform.tx / sx,
            -transform.ty / sy,
            size.width() / sx,
            size.height() / sy,
        ]
    }

    fn close(got: [f32; 4], want: [f32; 4]) -> bool {
        got.iter().zip(want).all(|(a, b)| (*a - b).abs() < 0.6)
    }

    #[test]
    fn view_fragment_overrides_the_root_view_box() {
        let parsed = parse_svg_data(SOURCE.as_bytes(), Some("t")).expect("parse");
        let got = root_view_box(&parsed.tree);
        assert!(
            close(got, [-100.0, -100.0, 200.0, 200.0]),
            "root view box {got:?}"
        );
    }

    #[test]
    fn unknown_view_fragment_keeps_the_root_view_box() {
        let parsed = parse_svg_data(SOURCE.as_bytes(), Some("missing")).expect("parse");
        let got = root_view_box(&parsed.tree);
        assert!(
            close(got, [0.0, 0.0, 100.0, 100.0]),
            "root view box {got:?}"
        );
    }

    #[test]
    fn only_an_image_has_a_background_and_a_view_fragment_keeps_it() {
        let source = SOURCE.replacen("<svg", "<svg style='background:blue'", 1);
        let image = parse_svg_image_data(source.as_bytes(), Some("t")).expect("parse");
        assert_eq!(image.view_box, Some([-100.0, -100.0, 200.0, 200.0]));
        assert_eq!(image.background, Some(Rgba8([0, 0, 255, 255])));
        let inline = parse_svg_data(source.as_bytes(), Some("t")).expect("parse");
        assert_eq!(inline.background, None);
    }

    /// An SVG that embeds the next one as an `image/svg+xml` data URI, `levels` deep.
    fn nested_svg(levels: usize) -> Vec<u8> {
        let mut svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
            <rect width='10' height='10' fill='blue'/></svg>"
            .to_vec();
        for _ in 0..levels {
            let encoded: String = svg.iter().map(|b| format!("%{b:02x}")).collect();
            svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10' \
                 style='background:red'><image width='10' height='10' \
                 href='data:image/svg+xml,{encoded}'/></svg>"
            )
            .into_bytes();
        }
        svg
    }

    #[test]
    fn nested_svg_data_uris_stop_at_the_parse_budget() {
        let depth = usize::from(super::MAX_NESTED_SVG_DEPTH);
        let deep = nested_svg(depth + 4);
        let parsed = parse_svg_data(&deep, None).expect("parse");
        assert_eq!(parsed.background, None);
        let live_depth = super::NESTED_SVG_BUDGET.with(|budget| budget.get());
        assert_eq!(live_depth, 0);
    }

    /// An SVG without a background that embeds the next one as a data URI, `levels` deep.
    fn nested_svg_without_background(levels: usize) -> Vec<u8> {
        let mut svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
            <rect width='10' height='10' fill='blue'/></svg>"
            .to_vec();
        for _ in 0..levels {
            let encoded: String = svg.iter().map(|b| format!("%{b:02x}")).collect();
            svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
                 <image width='10' height='10' href='data:image/svg+xml,{encoded}'/></svg>"
            )
            .into_bytes();
        }
        svg
    }

    #[test]
    fn nested_data_svgs_without_a_background_stop_at_the_parse_budget() {
        let depth = usize::from(super::MAX_NESTED_SVG_DEPTH);
        let deep = nested_svg_without_background(depth + 4);
        let parsed = parse_svg_data(&deep, None).expect("parse");
        assert_eq!(parsed.background, None);
        let live_depth = super::NESTED_SVG_BUDGET.with(|budget| budget.get());
        assert_eq!(live_depth, 0);
    }

    fn count_images(group: &usvg::Group) -> usize {
        group
            .children()
            .iter()
            .map(|node| match node {
                usvg::Node::Image(_) => 1,
                usvg::Node::Group(group) => count_images(group),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn many_png_data_images_all_resolve() {
        let png = crate::paint::png_fast::encode_png_rgba(&[255u8; 8 * 8 * 4], 8, 8)
            .expect("png encodes");
        let encoded: String = png.iter().map(|b| format!("%{b:02x}")).collect();
        let images: String = (0..20)
            .map(|i| {
                format!("<image x='{i}' width='8' height='8' href='data:image/png,{encoded}'/>")
            })
            .collect();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='10'>{images}</svg>"
        );
        let parsed = parse_svg_data(svg.as_bytes(), None).expect("parse");
        assert_eq!(count_images(parsed.tree.root()), 20);
        let live_depth = super::NESTED_SVG_BUDGET.with(|budget| budget.get());
        assert_eq!(live_depth, 0);
    }

    #[test]
    fn nesting_past_the_xml_bound_is_rejected() {
        let depth = crate::dom::xml_document::MAX_NESTING + 1;
        let deep = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>{}{}</svg>",
            "<g>".repeat(depth),
            "</g>".repeat(depth),
        );
        assert!(parse_svg_data(deep.as_bytes(), None).is_err());
    }

    #[test]
    fn nested_group_refs_are_hoisted_once() {
        let n = 500;
        let groups: String = (1..=n).fold(String::new(), |mut out, i| {
            out.push_str(&format!("<g id=\"g{i}\">"));
            out
        }) + &"</g>".repeat(n);
        let refs: String = (1..=n)
            .rev()
            .map(|i| format!("<image href=\"#g{i}\"/>"))
            .collect();
        let html = format!(
            "<svg style=\"display:none\">{groups}</svg>\
             <svg id=\"host\" width=\"10\" height=\"10\">{refs}</svg>"
        );
        let doc = wave_dom::Document::from_html(&html);
        let host = doc
            .query_selector(doc.root(), "#host")
            .ok()
            .flatten()
            .expect("host svg");
        let source = super::serialize_inline_svg(&doc, host, super::SYNTHETIC_ID_PREFIX);
        assert_eq!(
            source.text.matches("<g").count(),
            n,
            "each target written once"
        );
        let sibling = wave_dom::Document::from_html(
            "<svg style=\"display:none\">\
             <symbol id=\"a\"/><symbol id=\"b\"/></svg>\
             <svg id=\"host\" width=\"10\" height=\"10\">\
             <use href=\"#a\"/><use href=\"#b\"/></svg>",
        );
        let host = sibling
            .query_selector(sibling.root(), "#host")
            .ok()
            .flatten()
            .expect("host svg");
        let source = super::serialize_inline_svg(&sibling, host, super::SYNTHETIC_ID_PREFIX);
        assert!(source.text.contains("id=\"a\"") && source.text.contains("id=\"b\""));
    }

    #[test]
    fn synthetic_id_prefix_skips_ids_an_author_already_used() {
        let used = wave_dom::Document::from_html(
            "<svg><g id='__ks_n_0'/><g id='__ks_n1_'/><g id='__ks_n2_'/></svg>",
        );
        assert_eq!(super::choose_id_prefix(&used), "__ks_n3_");
        let numbered = wave_dom::Document::from_html("<svg><g id='__ks_n1_'/></svg>");
        assert_eq!(super::choose_id_prefix(&numbered), "__ks_n2_");
        let plain = wave_dom::Document::from_html("<p>x</p>");
        assert_eq!(super::choose_id_prefix(&plain), super::SYNTHETIC_ID_PREFIX);
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the SVG DOM measures: boxes, matrices, outlines and characters. It reads the elements and
//! not the snapshot that is drawn, which scripts outdate with every label that they add.

use std::cell::Cell;
use std::iter::successors;
use std::ops::Range;
use std::panic;
use std::rc::Rc;

use kurbo::{Affine, Point, Rect, Shape as _, Size, Vec2};
use rustc_hash::FxHashMap;
use usvg::svgtypes::{Length, LengthUnit, Transform};
use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId};
use wave_layout::view::Rounded;

use crate::layout::geometry::{attr_value, ensure_node_inline_shaped, has_rendered_box_chain};
use crate::layout::scroll::page_scroll;
use crate::svg_snapshot::{
    computed_font_size, css_transform, image_transform, inline_svg_root, lay_out_text,
    parse_preserve_aspect, parse_view_box, resolve_viewport_unit, serialize_style_elements,
    serialize_text, svg_parent, written_elements, SvgViewport,
};
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

mod shape;
mod text;

use shape::MeasuredPath;
use text::{bounds_of, length_of, unit_at, TextLayout, Unit};
#[cfg(test)]
pub(crate) fn ellipse_outline(center: Point, radii: Vec2) -> kurbo::BezPath {
    shape::ellipse_outline(center, radii)
}

/// Groups nest, and a `<use>` can lead back to an element around it.
/// Drawing gives up on both long before this.
const MAX_DEPTH: usize = 128;

#[cfg(test)]
thread_local! {
    pub(crate) static TEXT_LAYOUTS: Cell<usize> = const { Cell::new(0) };
}

/// Where the root of an inline SVG is on the page: the size of its content box, and the matrix
/// from there to the document.
#[derive(Clone, Copy, PartialEq)]
struct Placement {
    size: Size,
    matrix: Affine,
}

impl Placement {
    fn of(doc: &WaveDoc, root: NodeId) -> Option<Self> {
        let view = doc.layout.view();
        let piece = view.first_piece(root)?;
        let Rounded(content) = view.content_box(piece)?;
        let edges = view.edges(piece)?;
        let (border, padding) = (edges.border, edges.padding);
        let inset = Vec2::new(
            f64::from(border.left + padding.left),
            f64::from(border.top + padding.top),
        );
        let page = page_scroll(doc);
        let matrix = view.viewport_transform(piece, doc.layout.scroll());
        Some(Self {
            size: Size::new(f64::from(content.width), f64::from(content.height)),
            matrix: Affine::translate((f64::from(page.x), f64::from(page.y)))
                * Affine::new(matrix.map(f64::from))
                * Affine::translate(inset),
        })
    }
}

/// What was measured in one inline SVG. Percentages and the height of fonts follow the size at
/// which it shows, so another `scale` or `size` outdates all of it.
#[derive(Default)]
struct Measured {
    size: Size,
    scale: f64,
    boxes: FxHashMap<NodeId, Option<Rect>>,
    text: Option<(NodeId, Rc<TextLayout>)>,
    styles: Option<Rc<str>>,
}

/// The measurements that are still good. Every change of an element reports it to `forget`, so
/// that a page can measure hundreds of labels while it adds them.
#[derive(Default)]
pub(crate) struct SvgMeasurements {
    svgs: FxHashMap<NodeId, Measured>,
    path: Rc<MeasuredPath>,
}

impl SvgMeasurements {
    pub(crate) fn keys(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.svgs.keys().copied()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.svgs.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.svgs.clear();
    }

    pub(crate) fn drop_svg(&mut self, root: NodeId) {
        self.svgs.remove(&root);
    }

    /// Forget `node` and the elements around it, whose boxes include its own.
    /// This is enough for a new style, because what inherits it is restyled too.
    pub(crate) fn forget_around(&mut self, doc: &Document, root: NodeId, node: NodeId) {
        let Some(measured) = self.svgs.get_mut(&root) else {
            return;
        };
        let parent = |&node: &NodeId| doc.links(node)?.parent;
        for around in successors(Some(node), parent) {
            measured.boxes.remove(&around);
            measured.text.take_if(|(text, _)| *text == around);
        }
    }

    /// Forget all that a change of `node` in the SVG at `root` can move. Attributes such as
    /// `font-size` reach everything in it, and the rules of a `<style>` the whole SVG.
    pub(crate) fn forget(&mut self, doc: &Document, root: NodeId, node: NodeId) {
        self.forget_around(doc, root, node);
        let Some(measured) = self.svgs.get_mut(&root) else {
            return;
        };
        let is_style = |node| svg_tag(doc, node) == "style";
        let mut has_style = svg_parent(doc, node).is_some_and(is_style);
        let mut pending = vec![node];
        while let Some(inside) = pending.pop() {
            has_style |= is_style(inside);
            measured.boxes.remove(&inside);
            measured.text.take_if(|(text, _)| *text == inside);
            pending.extend(doc.children(inside));
        }
        if has_style {
            self.svgs.remove(&root);
        }
    }
}

/// The name of an SVG element, and an empty one for any other node, so that an HTML element with
/// the name of a shape is not taken for one.
fn svg_tag(doc: &Document, node: NodeId) -> &str {
    let element = doc.element(node).filter(|element| element.ns().is_svg());
    element.map_or("", |element| doc.tag_name(element))
}

/// Reads elements of the inline SVG at `root`, which is `None` for one that is in no SVG.
/// `is_stale` says that the layout is older than the last change of the page.
struct Reader<'a> {
    doc: &'a WaveDoc,
    root: Option<NodeId>,
    placement: Option<Placement>,
    is_stale: bool,
    wants_layout: Cell<bool>,
    has_references: bool,
    depth: usize,
    measured: Measured,
    path: Rc<MeasuredPath>,
}

impl<'a> Reader<'a> {
    fn tag(&self, node: NodeId) -> &'a str {
        svg_tag(&self.doc.dom, node)
    }

    fn attr(&self, node: NodeId, name: &str) -> Option<&'a str> {
        attr_value(&self.doc.dom, node, name)
    }

    /// `node` and the elements around it, up to the root of the SVG or, in a `foreignObject`, to
    /// the HTML that it is in.
    fn around(&self, node: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        let doc = &self.doc.dom;
        successors(Some(node), move |&node| svg_parent(doc, node))
    }

    fn inherited_attr(&self, node: NodeId, name: &str) -> Option<&'a str> {
        self.around(node).find_map(|node| self.attr(node, name))
    }

    fn viewport_element(&self, node: NodeId) -> Option<NodeId> {
        let mut around = self.around(node).skip(1);
        around.find(|&node| self.tag(node) == "svg")
    }

    fn view_box(&self, svg: NodeId) -> Option<[f32; 4]> {
        let view_box = parse_view_box(self.attr(svg, "viewBox")?)?;
        (view_box[2] > 0.0 && view_box[3] > 0.0).then_some(view_box)
    }

    /// The size of the root on the page. A length that needs it asks for a new layout if the last
    /// one is stale, which most lengths in a chart do not.
    fn root_size(&self) -> Size {
        self.wants_layout.set(self.is_stale);
        self.placement
            .map_or(Size::ZERO, |placement| placement.size)
    }

    /// The size of `svg` in the user space around it, which its viewBox can divide into other
    /// units for its content.
    fn outer_size(&self, svg: NodeId) -> Size {
        let mut inside = Vec::new();
        let mut node = svg;
        let mut size = loop {
            if self.root == Some(node) {
                break self.root_size();
            }
            inside.push(node);
            let Some(parent) = self.viewport_element(node) else {
                break self.root_size();
            };
            if let Some([_, _, width, height]) = self.view_box(parent) {
                break Size::new(f64::from(width), f64::from(height));
            }
            node = parent;
        };
        while let Some(svg) = inside.pop() {
            let side = |name: &str, basis: f64| {
                let text = self.attr(svg, name);
                let length = text.and_then(|text| self.parse_length(svg, text, || basis));
                length.unwrap_or(basis)
            };
            size = Size::new(side("width", size.width), side("height", size.height));
        }
        size
    }

    /// The size that the percentages of `node` refer to: that of the nearest SVG around it, or
    /// for the root, that of its box.
    fn viewport_size(&self, node: NodeId) -> Size {
        let Some(svg) = self.viewport_element(node) else {
            return self.root_size();
        };
        match self.view_box(svg) {
            Some([_, _, width, height]) => Size::new(f64::from(width), f64::from(height)),
            None => self.outer_size(svg),
        }
    }

    fn percent_basis(&self, node: NodeId, name: &str) -> f64 {
        let size = self.viewport_size(node);
        match name {
            "x" | "x1" | "x2" | "cx" | "rx" | "width" => size.width,
            "y" | "y1" | "y2" | "cy" | "ry" | "height" => size.height,
            _ => size.to_vec2().hypot() / std::f64::consts::SQRT_2,
        }
    }

    fn parse_length(&self, node: NodeId, text: &str, basis: impl FnOnce() -> f64) -> Option<f64> {
        let doc = &self.doc.dom;
        let font_size = |node| f64::from(computed_font_size(doc, node));
        let Ok(length) = text.trim().parse::<Length>() else {
            let root_font_size = computed_font_size(doc, self.root.unwrap_or(node));
            let viewport = (doc.viewport().width, doc.viewport().height);
            return resolve_viewport_unit(text, viewport, root_font_size).map(f64::from);
        };
        let unit = match length.unit {
            LengthUnit::None | LengthUnit::Px => 1.0,
            LengthUnit::Em => font_size(node),
            LengthUnit::Ex => font_size(node) / 2.0,
            LengthUnit::In => 96.0,
            LengthUnit::Cm => 96.0 / 2.54,
            LengthUnit::Mm => 96.0 / 25.4,
            LengthUnit::Pt => 96.0 / 72.0,
            LengthUnit::Pc => 16.0,
            LengthUnit::Percent => basis() / 100.0,
        };
        let length = length.number * unit;
        length.is_finite().then_some(length)
    }

    fn length(&self, node: NodeId, name: &str) -> Option<f64> {
        let text = self.attr(node, name)?;
        self.parse_length(node, text, || self.percent_basis(node, name))
    }

    fn origin(&self, node: NodeId) -> Vec2 {
        let side = |name| self.length(node, name).unwrap_or(0.0);
        Vec2::new(side("x"), side("y"))
    }

    /// The box that the attributes of a rect or an image give it. A negative side is an error, and
    /// without any size there is nothing to bound.
    fn frame(&self, node: NodeId) -> Option<Rect> {
        let side = |name| self.length(node, name).unwrap_or(0.0);
        let size = Size::new(side("width"), side("height"));
        let is_valid = size.width >= 0.0 && size.height >= 0.0 && size != Size::ZERO;
        is_valid.then(|| Rect::from_origin_size(self.origin(node).to_point(), size))
    }

    fn view_box_matrix(&self, node: NodeId, size: Size) -> Affine {
        let view_box = self.view_box(node);
        if view_box.is_none() || size.width <= 0.0 || size.height <= 0.0 {
            return Affine::IDENTITY;
        }
        let viewport = SvgViewport {
            view_box,
            preserve_aspect: parse_preserve_aspect(self.attr(node, "preserveAspectRatio")),
            ..SvgViewport::default()
        };
        image_transform(&viewport, size.width, size.height)
    }

    fn own_transform(&self, node: NodeId) -> Affine {
        let style = self.doc.primary_styles(node);
        if let Some(matrix) = style.as_deref().and_then(css_transform) {
            return matrix;
        }
        let list = self.attr(node, "transform").unwrap_or_default();
        let transform = list.parse::<Transform>().unwrap_or_default();
        let Transform { a, b, c, d, e, f } = transform;
        Affine::new([a, b, c, d, e, f])
    }

    /// From the user space of the content of `node` to the one around it. The page places the
    /// root, and layout already applies the transform that it has.
    fn local_matrix(&self, node: NodeId) -> Affine {
        if self.tag(node) != "svg" {
            return self.own_transform(node);
        }
        let wanted = self.root == Some(node) || self.view_box(node).is_some();
        let size = if wanted {
            self.outer_size(node)
        } else {
            Size::ZERO
        };
        let content = self.view_box_matrix(node, size);
        if self.root == Some(node) {
            return content;
        }
        self.own_transform(node) * Affine::translate(self.origin(node)) * content
    }

    /// The matrix of `getCTM`, which ends at the nearest viewport, or of `getScreenCTM`, which
    /// goes on to the document.
    fn matrix(&self, node: NodeId, to_document: bool) -> Affine {
        let mut matrix = Affine::IDENTITY;
        for around in self.around(node) {
            matrix = self.local_matrix(around) * matrix;
            if !to_document && around != node && self.tag(around) == "svg" {
                return matrix;
            }
        }
        match self.placement {
            Some(placement) if to_document => placement.matrix * matrix,
            _ => matrix,
        }
    }

    /// Read what a stale layout is good enough for. A label that is added to an SVG that shows
    /// already is measured without a new one.
    fn with_any_layout<T>(&self, read: impl FnOnce(&Self) -> T) -> T {
        let wanted_layout = self.wants_layout.get();
        let value = read(self);
        let is_unplaced = self.placement.is_none() && self.is_stale;
        self.wants_layout.set(wanted_layout || is_unplaced);
        value
    }

    /// How large a user unit of `node` shows.
    /// It only rounds the height of fonts, so any layout will do.
    fn scale(&self, node: NodeId) -> f64 {
        let matrix = self.with_any_layout(|reader| reader.matrix(node, true));
        let [a, b, c, d, ..] = matrix.as_coeffs();
        ((a * a + b * b + c * c + d * d) / 2.0).sqrt()
    }

    fn is_hidden(&self, node: NodeId) -> bool {
        let style = self.doc.primary_styles(node);
        style.is_some_and(|style| style.get_box().get_display().is_none())
    }

    /// The bounding box of `node` in its own user space, or `None` if it does not have any. A box
    /// of referenced content is not kept, as nothing here learns when that changes.
    fn bounds(&mut self, node: NodeId) -> Option<Rect> {
        if let Some(&known) = self.measured.boxes.get(&node) {
            return known;
        }
        if self.depth == MAX_DEPTH {
            return None;
        }
        let had_references = std::mem::take(&mut self.has_references);
        self.depth += 1;
        let bounds = self.measure(node);
        self.depth -= 1;
        if !self.has_references {
            self.measured.boxes.insert(node, bounds);
        }
        self.has_references |= had_references;
        bounds
    }

    fn measure(&mut self, node: NodeId) -> Option<Rect> {
        match self.tag(node) {
            "text" | "tspan" | "textPath" => self.text_bounds(node),
            "a" if self.text_around(node).is_some() => self.text_bounds(node),
            "image" | "foreignObject" => self.frame(node),
            "use" => self.used_bounds(node),
            "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" => {
                Some(self.outline(node)?.bounding_box())
            }
            _ => self.content_bounds(node),
        }
    }

    fn content_bounds(&mut self, node: NodeId) -> Option<Rect> {
        let is_drawn = |tag: &str| {
            matches!(tag, "a" | "g" | "svg" | "switch" | "use" | "text")
                || matches!(tag, "image" | "foreignObject" | "rect" | "circle")
                || matches!(tag, "ellipse" | "line" | "polyline" | "polygon" | "path")
        };
        // A switch shows the first of its children that suits the renderer. The others are there
        // for renderers without support for it.
        let limit = if self.tag(node) == "switch" {
            1
        } else {
            usize::MAX
        };
        let mut content = self.doc.children(node);
        content.retain(|&child| is_drawn(self.tag(child)) && !self.is_hidden(child));
        let mut union: Option<Rect> = None;
        for child in content.into_iter().take(limit) {
            let Some(bounds) = self.bounds(child) else {
                continue;
            };
            let bounds = self.local_matrix(child).transform_rect_bbox(bounds);
            union = Some(union.map_or(bounds, |union| union.union(bounds)));
        }
        union
    }

    /// The box of what a `<use>` shows. A symbol or an SVG gets the size of the `<use>`, and its
    /// viewBox is fitted into that.
    fn used_bounds(&mut self, node: NodeId) -> Option<Rect> {
        self.has_references = true;
        let href = self.attr(node, "href")?.trim().strip_prefix('#')?;
        let target = self.doc.get_element_by_id(href)?;
        let content = match self.tag(target) {
            "symbol" | "svg" => {
                let around = self.viewport_size(node);
                let side = |name| {
                    let own = self.length(node, name);
                    own.or_else(|| self.length(target, name))
                };
                let width = side("width").unwrap_or(around.width);
                let height = side("height").unwrap_or(around.height);
                self.view_box_matrix(target, Size::new(width, height))
            }
            _ => self.local_matrix(target),
        };
        let matrix = Affine::translate(self.origin(node)) * content;
        Some(matrix.transform_rect_bbox(self.bounds(target)?))
    }

    fn text_around(&self, node: NodeId) -> Option<NodeId> {
        self.around(node).find(|&node| self.tag(node) == "text")
    }

    fn text_bounds(&mut self, node: NodeId) -> Option<Rect> {
        let (layout, range) = self.characters(node)?;
        bounds_of(layout.units(range))
    }

    /// The layout of the `<text>` around `node`, and which of its characters are in `node`. Pages
    /// wrap labels into `<tspan>`s and measure those.
    fn characters(&mut self, node: NodeId) -> Option<(Rc<TextLayout>, Range<usize>)> {
        let text = self.text_around(node)?;
        let layout = self.text_layout(text);
        let is_inside = |owner| self.around(owner).any(|around| around == node);
        let range = match node == text {
            true => layout.all(),
            false => layout.range_in(is_inside),
        };
        Some((layout, range))
    }

    /// Whether a text element is placed by percentages. Those in what it says do not count, and
    /// many labels say one.
    fn has_relative_place(&self, node: NodeId) -> bool {
        let names = ["x", "y", "dx", "dy", "textLength"];
        let mut values = names.iter().filter_map(|name| self.attr(node, name));
        values.any(|value| value.contains('%'))
    }

    fn text_layout(&mut self, text: NodeId) -> Rc<TextLayout> {
        let last = self.measured.text.as_ref();
        if let Some((_, layout)) = last.filter(|(last, _)| *last == text) {
            return layout.clone();
        }
        #[cfg(test)]
        TEXT_LAYOUTS.set(TEXT_LAYOUTS.get() + 1);
        let doc = &self.doc.dom;
        let root = self.root.unwrap_or(text);
        let styles = self
            .measured
            .styles
            .get_or_insert_with(|| serialize_style_elements(doc, root).into())
            .clone();
        let size = if written_elements(doc, text).any(|node| self.has_relative_place(node)) {
            self.viewport_size(text)
        } else {
            self.with_any_layout(|reader| reader.viewport_size(text))
        };
        let source = serialize_text(doc, text, &styles, [size.width, size.height]);
        let scale = self.scale(text);
        let layout = lay_out_text(&source.source, |laid_out| {
            TextLayout::new(laid_out, text, &source.owners, scale)
        });
        let layout = Rc::new(layout.unwrap_or_default());
        if source.has_references {
            self.has_references = true;
        } else {
            self.measured.text = Some((text, layout.clone()));
        }
        layout
    }
}

/// The document-space box of `node` inside an inline SVG, read from the elements themselves.
/// It is the fallback for a shape whose snapshot has no box, such as one in a zero-sized viewport.
pub(crate) fn document_rect(doc: &WaveDoc, node: NodeId) -> Option<Rect> {
    let element = doc.element(node)?;
    if !element.ns().is_svg() || !has_rendered_box_chain(&doc.dom, node) {
        return None;
    }
    let root = inline_svg_root(&doc.dom, node)?;
    if root == node {
        return None;
    }
    let placement = Placement::of(doc, root)?;
    if placement.size.width > 0.0 && placement.size.height > 0.0 {
        return None;
    }
    let mut reader = Reader {
        doc,
        root: Some(root),
        placement: Some(placement),
        is_stale: false,
        wants_layout: Cell::new(false),
        has_references: false,
        depth: 0,
        measured: Measured {
            size: placement.size,
            scale: 1.0,
            ..Measured::default()
        },
        path: Rc::default(),
    };
    reader.measured.scale = reader.scale(root);
    let bounds = reader.bounds(node).unwrap_or(Rect::ZERO);
    let matrix = reader.matrix(node, true);
    Some(matrix.transform_rect_bbox(bounds))
}

/// Read `node` with what is known of its SVG, and keep what the read adds to that. The result
/// asks for a layout, after which the caller has to read again.
#[inline(never)]
fn read_with(
    doc: &mut WaveDoc,
    node: NodeId,
    is_stale: bool,
    read: &mut dyn FnMut(&mut Reader<'_>, NodeId),
) -> bool {
    if !is_stale {
        ensure_node_inline_shaped(doc, node);
    }
    let SvgMeasurements { mut svgs, path } = std::mem::take(&mut doc.svg_measurements);
    let root = inline_svg_root(&doc.dom, node);
    let placement = root.and_then(|root| Placement::of(doc, root));
    let mut reader = Reader {
        doc,
        root,
        placement,
        is_stale,
        wants_layout: Cell::new(false),
        has_references: false,
        depth: 0,
        measured: Measured::default(),
        path,
    };
    let size = placement.map_or(Size::ZERO, |placement| placement.size);
    let scale = root.map_or(1.0, |root| reader.scale(root));
    reader.wants_layout.set(false);
    let known = root.and_then(|root| svgs.remove(&root));
    let known = known.filter(|known| known.size == size && known.scale == scale);
    reader.measured = known.unwrap_or_else(|| Measured {
        size,
        scale,
        ..Measured::default()
    });
    read(&mut reader, node);
    let wants_layout = reader.wants_layout.get();
    let Reader { measured, path, .. } = reader;
    if let Some(root) = root {
        svgs.insert(root, measured);
    }
    doc.svg_measurements = SvgMeasurements { svgs, path };
    wants_layout
}

impl DomHandle {
    #[inline(never)]
    fn read_svg_once<T>(
        &self,
        node_id: u32,
        read: &impl Fn(&mut Reader<'_>, NodeId) -> T,
    ) -> Option<(T, bool)> {
        let node = self.resolve_node_id(node_id)?;
        let is_stale = self.layout_dirty.boxes();
        let mut doc = self.doc.try_borrow_mut().ok()?;
        let mut slot: Option<T> = None;
        let wants_layout = {
            let mut fill = |reader: &mut Reader<'_>, node: NodeId| {
                slot = Some(read(reader, node));
            };
            let run = || read_with(&mut doc, node, is_stale, &mut fill);
            panic::catch_unwind(panic::AssertUnwindSafe(run)).ok()?
        };
        slot.map(|value| (value, wants_layout))
    }

    /// Most reads need new styles but no layout, and none needs the picture of the SVG, which would
    /// cost more than the read.
    fn read_svg<T>(&self, node_id: u32, read: impl Fn(&mut Reader<'_>, NodeId) -> T) -> Option<T> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_style();
        let (value, wants_layout) = self.read_svg_once(node_id, &read)?;
        if !wants_layout {
            return Some(value);
        }
        self.ensure_boxes();
        let (value, _) = self.read_svg_once(node_id, &read)?;
        Some(value)
    }

    fn read_characters<T>(&self, node_id: u32, read: impl Fn(&[Unit]) -> Option<T>) -> Option<T> {
        let value = self.read_svg(node_id, |reader, node| {
            let is_rendered = has_rendered_box_chain(&reader.doc.dom, node);
            let (layout, range) = is_rendered.then(|| reader.characters(node)).flatten()?;
            read(layout.units(range))
        });
        value.flatten()
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// `x, y, width, height` of `getBBox`, which are zero for an element that is not rendered.
    /// Elements in `<defs>` count as rendered here.
    #[wasm_bindgen(js_name = "svgBox")]
    pub fn svg_box(&self, node_id: u32) -> Vec<f32> {
        let bounds = self.read_svg(node_id, |reader, node| {
            let is_rendered = has_rendered_box_chain(&reader.doc.dom, node);
            is_rendered.then(|| reader.bounds(node)).flatten()
        });
        let Rect { x0, y0, x1, y1 } = bounds.flatten().unwrap_or_default();
        [x0, y0, x1 - x0, y1 - y0].map(|side| side as f32).to_vec()
    }

    /// The six numbers of `getCTM`, or of `getScreenCTM` in document coordinates.
    /// The caller knows how far the page is scrolled.
    #[wasm_bindgen(js_name = "svgMatrix")]
    pub fn svg_matrix(&self, node_id: u32, to_document: bool) -> Vec<f64> {
        self.ensure_boxes();
        let matrix = self.read_svg(node_id, |reader, node| reader.matrix(node, to_document));
        matrix.unwrap_or_default().as_coeffs().to_vec()
    }

    /// How many user units `length` stands for in the attribute `name`, which decides what its
    /// percentages refer to. It is `undefined` if that is no length.
    #[wasm_bindgen(js_name = "svgLength")]
    pub fn svg_length(&self, node_id: u32, name: &str, length: &str) -> Option<f64> {
        self.read_svg(node_id, |reader, node| {
            reader.parse_length(node, length, || reader.percent_basis(node, name))
        })
        .flatten()
    }

    /// The number of characters in a text element, and the length of `count` of them from `first`
    /// on. `getComputedTextLength` asks for all.
    #[wasm_bindgen(js_name = "svgTextLength")]
    pub fn svg_text_length(&self, node_id: u32, first: u32, count: u32) -> Vec<f32> {
        let (first, count) = (first as usize, count as usize);
        let lengths = self.read_characters(node_id, |units| {
            let measured = units.get(first..).unwrap_or_default();
            let measured = &measured[..count.min(measured.len())];
            Some(vec![units.len() as f32, length_of(measured) as f32])
        });
        lengths.unwrap_or_else(|| vec![0.0; 2])
    }

    /// The start, the end, the extent and the rotation of a character, as nine numbers.
    /// There are none if the text has no such character.
    #[wasm_bindgen(js_name = "svgCharacter")]
    pub fn svg_character(&self, node_id: u32, index: u32) -> Vec<f32> {
        let numbers = self.read_characters(node_id, |units| {
            let unit = units.get(index as usize)?;
            let (start, end, extent) = (unit.start(), unit.end(), unit.extent());
            let places = [start.x, start.y, end.x, end.y, extent.x0, extent.y0];
            let sizes = [extent.width(), extent.height(), unit.rotation()];
            Some(places.iter().chain(&sizes).map(|&n| n as f32).collect())
        });
        numbers.unwrap_or_default()
    }

    /// The index of the character at a point in user space, or -1.
    /// It is `getCharNumAtPosition`.
    #[wasm_bindgen(js_name = "svgCharacterAt")]
    pub fn svg_character_at(&self, node_id: u32, x: f64, y: f64) -> i32 {
        let index = self.read_characters(node_id, |units| unit_at(units, Point::new(x, y)));
        index.map_or(-1, |index| index as i32)
    }

    #[wasm_bindgen(js_name = "svgOutlineLength")]
    pub fn svg_outline_length(&self, node_id: u32) -> f64 {
        self.read_svg(node_id, |reader, node| reader.outline_length(node))
            .unwrap_or(0.0)
    }

    /// The point of `getPointAtLength`, and no numbers for an empty outline.
    /// A distance outside of the outline stands for the nearer end.
    #[wasm_bindgen(js_name = "svgPointAtLength")]
    pub fn svg_point_at_length(&self, node_id: u32, distance: f64) -> Vec<f64> {
        let point = self.read_svg(node_id, |reader, node| {
            reader.measured_path(node).point_at(distance)
        });
        point.flatten().map_or_else(Vec::new, |p| vec![p.x, p.y])
    }

    /// Whether a point in user space is in the fill of a shape, or else in its stroke.
    /// The stroke has neither dashes nor caps here.
    #[wasm_bindgen(js_name = "svgShapeContains")]
    pub fn svg_shape_contains(&self, node_id: u32, x: f64, y: f64, in_stroke: bool) -> bool {
        let point = Point::new(x, y);
        let contains = self.read_svg(node_id, |reader, node| match in_stroke {
            true => reader.stroke_contains(node, point),
            false => reader.fill_contains(node, point),
        });
        contains.unwrap_or(false)
    }
}

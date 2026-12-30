// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-container owner for the wave DOM, text, layout, and paint state.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::Cursor;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod font_demand;
mod font_needs;
mod paint_blocking;

use html5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};
use style::data::ElementStyles;
use style::font_face::{
    Descriptors as FontFaceDescriptorsRule, FontFaceSourceFormat, FontFaceSourceFormatKeyword,
    FontStyleRange, Source, SourceList,
};
use style::properties::generated::longhands::position::computed_value::T as Position;
use style::properties::ComputedValues;
use style::values::computed::font::SingleFontFamily;
use crate::style_change::{classify_style_change, compare_styles, StyleChange};
use style::selector_parser::PseudoElement;
use url::Url;
use wave_dom::element::{ImageResourceState, NamespaceId, ReplacedData, SvgSnapshot};
use wave_dom::{Damage, Document, NaturalSize, NodeId, NodeKind, Viewport, BOX_PSEUDOS};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::restyle::RestyleEffect;
use wave_layout::style_extract::{extract_box_style, BoxStyle, FontFamilyEntry};
use wave_layout::view::{LayoutView, Rounded};
use wave_layout::LayoutEngine;
use wave_paint::{DisplayListBuilder, Rgba8};
use wave_text::fonts::{FontFaceDescriptors, FontRegistry, FontStyle, GenericFamily, UnicodeRange};
use wave_text::TextContext;

use font_needs::FontNeeds;
use crate::paint::damage::{
    damage_area, fills_screen, filter_reach, placed_outside, DamageArea, GlyphExtents,
};
use crate::paint::scene_record::RecordingScene;
use crate::layout::svg_geometry::SvgMeasurements;
use crate::svg_snapshot::{
    choose_id_prefix, inline_svg_root, is_inline_svg_root, natural_size, serialize_inline_svg,
    serialize_root, InlineSvgs, SvgImages, SYNTHETIC_ID_PREFIX,
};
use crate::paint::wave_sink::{WaveRecordingSink, WaveResourceProvider};
use crate::resources::net::{
    Bytes, Delivery, KitesurfNetProvider, NetHandler, Request, take_pending_image,
};

const DEFAULT_BASE_URL: &str = "https://kitesurf.local/";
const MAX_IMAGE_RGBA_BYTES: u64 = 128 * 1024 * 1024;
#[cfg(test)]
thread_local! {
    static FETCH_LOG: std::cell::RefCell<Vec<(String, &'static str)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn record_fetch(url: &str, kind: &'static str) {
    FETCH_LOG.with(|log| log.borrow_mut().push((url.to_owned(), kind)));
}
const MAX_IMAGE_DECODE_BYTES: u64 = MAX_IMAGE_RGBA_BYTES * 2;
const DEFAULT_DECODE_MAX_DIM: u32 = 600;
/// Margin beyond each viewport edge (in CSS pixels) within which `loading="lazy"` images load.
pub(crate) const LAZY_IMAGE_MARGIN_PX: f32 = 1250.0;

/// Whether a box in viewport coordinates lies within the lazy-loading margin of the viewport.
pub(crate) fn rect_within_lazy_viewport(
    rect: PhysicalRect,
    viewport_width: f32,
    viewport_height: f32,
) -> bool {
    let left = rect.x;
    let top = rect.y;
    let right = rect.x + rect.width.max(0.0);
    let bottom = rect.y + rect.height.max(0.0);
    right >= -LAZY_IMAGE_MARGIN_PX
        && left <= viewport_width + LAZY_IMAGE_MARGIN_PX
        && bottom >= -LAZY_IMAGE_MARGIN_PX
        && top <= viewport_height + LAZY_IMAGE_MARGIN_PX
}

/// Decoded image resource attached to an image node or background URL.
#[derive(Clone)]
pub enum CoreImageData {
    Raster {
        hash: u64,
        width: u32,
        height: u32,
        natural_width: u32,
        natural_height: u32,
        rgba: Arc<Vec<u8>>,
    },
    Svg {
        hash: u64,
        tree: Arc<usvg::Tree>,
        width: f32,
        height: f32,
        natural_width: Option<f32>,
        natural_height: Option<f32>,
        aspect_ratio: Option<f32>,
        viewport: crate::svg_snapshot::SvgViewport,
        background: Option<Rgba8>,
        relative: Option<Rc<crate::svg_snapshot::RelativeSvg>>,
    },
}

impl CoreImageData {
    pub(crate) fn natural_size(&self) -> NaturalSize {
        match self {
            Self::Raster {
                natural_width,
                natural_height,
                ..
            } => NaturalSize {
                width: Some(*natural_width as f32),
                height: Some(*natural_height as f32),
                aspect_ratio: None,
            },
            Self::Svg {
                natural_width,
                natural_height,
                aspect_ratio,
                ..
            } => NaturalSize {
                width: *natural_width,
                height: *natural_height,
                aspect_ratio: *aspect_ratio,
            },
        }
    }
}

/// Decoded bitmap used for canvas and iframe content.
#[derive(Clone)]
pub struct CoreRasterImage {
    pub hash: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// One declared `@font-face` source waiting for demand.
#[derive(Clone, Debug)]
pub struct PendingFontFace {
    pub family: String,
    pub family_lc: String,
    pub url: String,
    pub weight_min: u16,
    pub weight_max: u16,
    pub italic: bool,
    pub style: FontStyle,
    pub style_tag: u8,
    pub unicode_ranges: Option<Vec<(u32, u32)>>,
    pub node_id: Option<NodeId>,
}

impl PendingFontFace {
    fn key(&self) -> (String, String, u16, u16, u8) {
        (
            self.family_lc.clone(),
            self.url.clone(),
            self.weight_min,
            self.weight_max,
            self.style_tag,
        )
    }

    fn descriptors(&self) -> FontFaceDescriptors {
        let unicode_ranges = self
            .unicode_ranges
            .as_ref()
            .map(|ranges| {
                ranges
                    .iter()
                    .map(|&(start, end)| UnicodeRange { start, end })
                    .collect()
            })
            .unwrap_or_default();
        FontFaceDescriptors {
            family: Some(self.family.clone()),
            weight_min: Some(f32::from(self.weight_min)),
            weight_max: Some(f32::from(self.weight_max)),
            style: Some(self.style),
            stretch: Some(100.0),
            unicode_ranges,
        }
    }
}

/// Distinct node ids: a bitset over arena slots for generation 1, which every first allocation
/// has, and a small hash set for the other generations a reused slot carries.
#[derive(Default)]
struct NodeBits {
    slots: Vec<u64>,
    reused: FxHashSet<NodeId>,
}

impl NodeBits {
    fn insert(&mut self, id: NodeId) -> bool {
        if id.generation() != 1 {
            return self.reused.insert(id);
        }
        let slot = id.index() as usize;
        if self.slots.len() <= slot / 64 {
            self.slots.resize(slot / 64 + 1, 0);
        }
        let mask = 1u64 << (slot % 64);
        let word = &mut self.slots[slot / 64];
        let is_new = *word & mask == 0;
        *word |= mask;
        is_new
    }

    fn contains(&self, id: NodeId) -> bool {
        if id.generation() != 1 {
            return self.reused.contains(&id);
        }
        let slot = id.index() as usize;
        self.slots
            .get(slot / 64)
            .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
    }

    fn extend(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        for node in nodes {
            self.insert(node);
        }
    }

    /// Drop every id and its storage, so an idle document holds nothing for it.
    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Distinct nodes in the order they were added. Damage piles up until a frame reads it, and a
/// theme switch adds every element, so a membership test must not search the list.
#[derive(Default)]
pub struct NodeLog {
    order: Vec<NodeId>,
    seen: NodeBits,
}

impl NodeLog {
    fn extend(&mut self, nodes: Vec<NodeId>) {
        for node in nodes {
            if self.seen.insert(node) {
                self.order.push(node);
            }
        }
    }

    fn has(&self, node: NodeId) -> bool {
        self.seen.contains(node)
    }

    /// Drop every id and its storage, which a theme switch of a large page makes megabytes.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Deref for NodeLog {
    type Target = [NodeId];

    fn deref(&self) -> &Self::Target {
        &self.order
    }
}

/// The URL a document resolves its relative resources against, or the stand-in when `base_url`
/// cannot serve as one.
fn resolve_document_url(base_url: &str) -> Url {
    Url::parse(base_url)
        .ok()
        .filter(|url| !url.cannot_be_a_base())
        .unwrap_or_else(|| Url::parse(DEFAULT_BASE_URL).expect("static URL must parse"))
}

/// A document parse fed in UTF-8 pieces whose live [`WaveDoc`] requests resources as they arrive.
pub struct DocumentStream {
    doc: Rc<RefCell<WaveDoc>>,
    stream: wave_dom::parse::ParseStream,
    spare: Option<Document>,
    default_style: Option<String>,
    open_styles: Vec<NodeId>,
    pending: Vec<NodeId>,
}

impl DocumentStream {
    /// Open a parse of a document served from `base_url`, in the given viewport and color scheme.
    pub fn open(
        base_url: &str,
        scripting: bool,
        xml: bool,
        width: u32,
        height: u32,
        dark: bool,
        fonts: FontRegistry,
        net_provider: Arc<KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        dims_only_images: bool,
    ) -> Self {
        let viewport = Viewport {
            width: width.max(1) as f32,
            height: height.max(1) as f32,
            hidpi_scale: 1.0,
        };
        let mut stream = wave_dom::parse::ParseStream::new(
            resolve_document_url(base_url),
            viewport,
            scripting,
            xml,
        );
        let dom = stream.take_document();
        let mut doc =
            WaveDoc::from_document_with(dom, fonts, net_provider, pending_redraw, dims_only_images);
        doc.dom.set_color_scheme(dark);
        Self {
            doc: Rc::new(RefCell::new(doc)),
            stream,
            spare: None,
            default_style: None,
            open_styles: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// The shared document that a [`crate::DomHandle`] can be built on.
    pub fn shared_doc(&self) -> Rc<RefCell<WaveDoc>> {
        Rc::clone(&self.doc)
    }

    /// Record the HTTP `Default-Style` response header for this document.
    pub fn set_default_style(&mut self, value: &str) {
        self.default_style = (!value.is_empty()).then(|| value.to_owned());
    }

    /// Feed the next bytes of the source, which may end inside a character.
    pub fn feed(&mut self, bytes: &[u8]) {
        let Self {
            doc,
            stream,
            spare,
            open_styles,
            pending,
            ..
        } = self;
        let mut doc = doc.borrow_mut();
        let mut spare_doc = spare.take().unwrap_or_else(Document::new);
        std::mem::swap(&mut doc.dom, &mut spare_doc);
        stream.put_document(spare_doc);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            stream.feed(bytes);
        }));
        let live = stream.take_document();
        *spare = Some(std::mem::replace(&mut doc.dom, live));
        if let Err(payload) = result {
            drop(doc);
            std::panic::resume_unwind(payload);
        }
        let events = stream.take_events();
        Self::apply_events(&mut doc, open_styles, pending, events);
        Self::retry_pending(&mut doc, pending);
    }

    /// Resolve styles and lay out what the parse has built so far, keeping an open style inert.
    /// Returns whether the layout changed.
    pub fn layout_partial(&mut self, now: f64) -> bool {
        self.stream.mark_mutations();
        let Self {
            doc,
            open_styles,
            pending,
            ..
        } = self;
        let mut doc = doc.borrow_mut();
        Self::retry_pending(&mut doc, pending);
        let held = doc.dom.hold_pending_styles(open_styles);
        let changed = doc.resolve_layout_changed(now);
        doc.dom.restore_pending_styles(held);
        changed
    }

    /// Finish the parse into the shared document and request what the last feed added.
    pub fn finish(self) -> Rc<RefCell<WaveDoc>> {
        let Self {
            doc,
            mut stream,
            mut spare,
            default_style,
            mut pending,
            ..
        } = self;
        let mut doc_ref = doc.borrow_mut();
        let mut spare_doc = spare.take().unwrap_or_else(Document::new);
        std::mem::swap(&mut doc_ref.dom, &mut spare_doc);
        stream.put_document(spare_doc);
        let live = stream.finish();
        doc_ref.dom = live;
        Self::retry_pending(&mut doc_ref, &mut pending);
        doc_ref.dom.refresh_base_url();
        doc_ref
            .dom
            .apply_initial_default_style(default_style.as_deref());
        doc_ref.queue_font_faces_from_document();
        doc_ref.last_font_face_style_epoch = doc_ref.dom.style_text_epoch();
        doc_ref.handle_messages();
        drop(doc_ref);
        doc
    }

    fn apply_events(
        doc: &mut WaveDoc,
        open_styles: &mut Vec<NodeId>,
        pending: &mut Vec<NodeId>,
        events: Vec<wave_dom::parse::ParseEvent>,
    ) {
        for event in events {
            match event {
                wave_dom::parse::ParseEvent::Element(id) => {
                    if is_html_style(&doc.dom, id) {
                        open_styles.push(id);
                    }
                    if !is_parse_candidate(&doc.dom, id) {
                        continue;
                    }
                    if doc.dom.is_in_document(id) {
                        doc.scan_parsed_element(id);
                    } else {
                        pending.push(id);
                    }
                }
                wave_dom::parse::ParseEvent::StyleClosed(id) => {
                    open_styles.retain(|&style| style != id);
                    doc.queue_owner_font_faces(id);
                }
            }
        }
    }

    fn retry_pending(doc: &mut WaveDoc, pending: &mut Vec<NodeId>) {
        if pending.is_empty() {
            return;
        }
        let retry = std::mem::take(pending);
        for id in retry {
            if doc.dom.links(id).is_none() {
                continue;
            }
            if doc.dom.is_in_document(id) {
                doc.scan_parsed_element(id);
            } else {
                pending.push(id);
            }
        }
    }
}

fn is_html_style(dom: &Document, node: NodeId) -> bool {
    dom.html_tag(node).is_some_and(|tag| &**tag == "style")
}

/// Whether the parser has to act on the element at once. A `<source>` only counts for the `<img>`
/// after it, which looks for it.
fn is_parse_candidate(dom: &Document, node: NodeId) -> bool {
    let Some(tag) = dom.html_tag(node) else {
        return dom
            .element(node)
            .is_some_and(|el| el.ns().is_svg() && &**dom.tag_name(el) == "image");
    };
    matches!(&**tag, "link" | "img" | "base" | "meta")
}

/// Engine container bridging the wave crates to the recording paint scene.
pub struct WaveDoc {
    pub dom: Document,
    pub text: TextContext,
    pub layout: LayoutEngine,
    pub paint: DisplayListBuilder,
    /// Paint style facts and child bounds reused across frames until styles or layout change.
    pub(crate) plan_style_cache: Option<wave_paint::stacking::PlanStyleCache>,
    pub images: FxHashMap<NodeId, CoreImageData>,
    /// Every delivered image by resolved URL. Backgrounds and masks paint from here, so it
    /// must not matter whether an `<img>` or a CSS image asked for the URL first.
    pub image_cache: FxHashMap<Arc<str>, CoreImageData>,
    /// Image URLs fetched cross-origin. Drawing one of them taints a canvas.
    pub opaque_image_urls: FxHashSet<Arc<str>>,
    pub(crate) image_costs: ImageCosts,
    pub canvas_images: FxHashMap<NodeId, CoreRasterImage>,
    pub iframe_images: FxHashMap<NodeId, CoreRasterImage>,
    pub(crate) svgs: InlineSvgs,
    /// The nodes that wait for each URL. `image_node_urls` has the URL of a node, so that none of
    /// the others is looked at when it goes.
    pub pending_images: FxHashMap<String, FxHashSet<NodeId>>,
    /// `<img>` nodes with `loading="lazy"` waiting to come within the viewport margin.
    deferred_lazy_images: FxHashSet<NodeId>,
    /// A full-document pass loads deferred lazy images wherever they are.
    force_lazy_images: bool,
    pub image_node_urls: FxHashMap<NodeId, Arc<str>>,
    /// How many image pixels make one CSS pixel; only nodes where it is not 1 are listed.
    image_densities: FxHashMap<NodeId, f64>,
    pub pending_background_images: FxHashSet<String>,
    pub pending_svg_images: FxHashSet<String>,
    pub(crate) svg_images: FxHashMap<String, SvgImage>,
    svg_viewport: Option<(f32, f32)>,
    /// Nodes in inline SVGs that changed after the snapshots of those were made. Scripts change
    /// hundreds in a row, and a snapshot costs as much as the whole SVG.
    svg_changes: FxHashSet<NodeId>,
    pub(crate) svg_measurements: SvgMeasurements,
    marker_image_urls: FxHashSet<String>,
    content_image_urls: FxHashSet<String>,
    pub requested_stylesheets: FxHashSet<String>,
    // The shadow roots whose sheets asked for the imports still in flight, by URL.
    import_shadow_roots: FxHashMap<String, NodeId>,
    pub pending_redraw: Arc<AtomicBool>,
    pub last_resolve_layout_changed: bool,
    pub last_resolve_had_construct_damage: bool,
    pub dims_only_images: bool,
    pub round_grid: Option<(f32, f32)>,
    pub last_resolve_damage: Damage,
    pub pending_summary_damage: Damage,
    pub last_resolve_changed_nodes: NodeLog,
    pub last_resolve_paint_nodes: NodeLog,
    pub last_resolve_ink_nodes: NodeLog,
    pub last_resolve_now: f64,
    pub replaced_layout_dirty: bool,
    /// Nodes that look different without a new style, because what is in them scrolled or is
    /// another picture.
    pub repainted_nodes: Vec<NodeId>,
    /// What was drawn before it changed, of the nodes in `last_resolve_ink_nodes` and of a text
    /// selection. New ink does not cover the old if something moves or loses a shadow.
    pub(crate) moved_ink: DamageArea,
    /// Glyph ink extents read by the last damage walks, so the next one reads no font again.
    pub(crate) glyph_extents: GlyphExtents,
    /// Elements with a filter that carries a change of what is under or in them to pixels around
    /// it, and how far.
    filter_reaches: FxHashMap<NodeId, f64>,
    /// Nodes that own an entry in one of the node-keyed resource tables. Detaching a subtree
    /// checks this set instead of probing every table for every node.
    resource_nodes: FxHashSet<NodeId>,
    seen_scroll: ScrollState,
    /// Scroll state and layout pass count when deferred lazy images were last checked.
    lazy_image_check: Option<(ScrollState, u32)>,
    /// Counts layout passes that rebuild fragments, so cached geometry can be reused.
    layout_passes: u32,
    /// Counts the restyles that cut or move something without a layout, as a new `clip-path` does.
    /// Together with the layouts and the scroll offsets they tell whether a rect can be another.
    pub(crate) moves_without_layout: u32,
    /// The text field that has to scroll to its caret. A caret that just moved has no place until
    /// the next layout, so that one does it.
    pub field_to_reveal: Option<NodeId>,
    pub background_attachment_changed: bool,
    restyled: Restyled,
    pub net_provider: Option<Arc<KitesurfNetProvider>>,
    pub pending_critical_resources: usize,
    pub pending_font_faces: Vec<PendingFontFace>,
    pub declared_font_faces: Vec<PendingFontFace>,
    pub seen_font_faces: FxHashSet<(String, String, u16, u16, u8)>,
    /// `None` until a flush with faces on hold reads the page, and after a change that no restyle
    /// told about.
    font_needs: Option<FontNeeds>,
    pub loaded_stylesheets: FxHashMap<NodeId, usize>,
    pub loaded_stylesheet_media: FxHashMap<NodeId, Option<String>>,
    pub pending_link_stylesheets: FxHashMap<NodeId, (String, bool)>,
    pub last_font_face_style_epoch: u32,
    pub pending_font_invalidation: bool,
    pub stylo_font_metrics_generation: u32,
    pub stylo_font_metrics_used: bool,
    pub non_latin_text_writes: u32,
    pub svg_non_latin_text_writes: u32,
    generated_text_faces: u32,
}

impl Deref for WaveDoc {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.dom
    }
}

impl DerefMut for WaveDoc {
    fn deref_mut(&mut self) -> &mut Document {
        &mut self.dom
    }
}

/// What style resolution found since the last layout. The nodes in `faded` only have another
/// opacity, which `LayoutEngine::restyle` can update in place unless `needs_layout` is set.
#[derive(Default)]
struct Restyled {
    is_resolved: bool,
    needs_layout: bool,
    faded: Vec<NodeId>,
}

/// An image that inline SVGs show, by the root of each with the `href` that it has there.
/// Its bytes go with the last of them.
#[derive(Default)]
pub(crate) struct SvgImage {
    refs: Vec<(NodeId, String)>,
    pub(crate) bytes: Option<Arc<Vec<u8>>>,
}

/// Images that nothing names any more stay up to this many bytes. Carousels and galleries take
/// one out and soon want it back.
const UNUSED_IMAGE_BYTES: usize = 8 * 1024 * 1024;

const MIN_IMAGE_SWEEP_BYTES: usize = 2 * UNUSED_IMAGE_BYTES;

/// What an entry costs besides its bytes and its URL.
/// Of an image from another origin, the page only has the size.
const IMAGE_ENTRY_BYTES: usize = 256;

/// A parsed SVG takes about this many times the room of its source.
/// Its numbers are short as text.
const SVG_TREE_FACTOR: usize = 4;

/// What the images in `image_cache` cost, oldest first. Looking for those that nobody names reads
/// all styles, so it waits until the cache has twice what the last search left.
pub(crate) struct ImageCosts {
    entries: Vec<(Arc<str>, usize)>,
    pub(crate) total: usize,
    sweep_at: usize,
}

impl Default for ImageCosts {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            total: 0,
            sweep_at: MIN_IMAGE_SWEEP_BYTES,
        }
    }
}

impl ImageCosts {
    fn add(&mut self, url: Arc<str>, cost: usize) {
        self.total += cost;
        self.entries.push((url, cost));
    }

    fn remove(&mut self, url: &str) {
        let Some(index) = self.entries.iter().position(|(known, _)| **known == *url) else {
            return;
        };
        let (_, cost) = self.entries.remove(index);
        self.total -= cost;
    }

    /// Drop the oldest entries that are not `used`, and return them. The rest of those fits into
    /// `UNUSED_IMAGE_BYTES`.
    fn sweep(&mut self, used: &FxHashSet<&str>) -> Vec<Arc<str>> {
        let mut room = UNUSED_IMAGE_BYTES;
        let mut dropped = Vec::new();
        for (url, cost) in std::mem::take(&mut self.entries).into_iter().rev() {
            if used.contains(&*url) {
                self.entries.push((url, cost));
            } else if cost <= room {
                room -= cost;
                self.entries.push((url, cost));
            } else {
                self.total -= cost;
                dropped.push(url);
            }
        }
        self.entries.reverse();
        self.sweep_at = (2 * self.total).max(MIN_IMAGE_SWEEP_BYTES);
        dropped
    }
}

/// What a flush does about inline SVGs that changed. A picture costs as much as the whole SVG, so
/// a script that changes a chart in small steps must not have it made for each of them.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SvgUpdate {
    /// Nothing, as only styles are read.
    /// The next flush of another kind makes up for it.
    None,
    /// Only the natural sizes, which are all that boxes need. The pictures stay outdated until a
    /// flush draws them.
    Size,
    Draw,
}

enum SvgChange {
    None,
    Paint,
    Layout,
}

/// What new snapshots ask for. The box of an SVG only depends on its natural size, so those that
/// kept it are in `repainted` and need no layout.
#[derive(Default)]
struct SvgChanges {
    needs_layout: bool,
    repainted: Vec<NodeId>,
}

fn is_form_control(dom: &Document, node: NodeId) -> bool {
    dom.element(node)
        .is_some_and(|el| matches!(&**dom.tag_name(el), "input" | "textarea" | "select"))
}

struct DeliveryHandler {
    provider: Arc<KitesurfNetProvider>,
    pending_redraw: Arc<AtomicBool>,
    kind: &'static str,
    node_id: Option<NodeId>,
    font_family: Option<String>,
    font_descriptors: Option<FontFaceDescriptors>,
}

impl NetHandler for DeliveryHandler {
    fn bytes(self: Box<Self>, url: String, bytes: Bytes) {
        let (resource_key, width, height) = take_pending_image();
        let dims = (width > 0 && height > 0).then_some((width, height));
        self.pending_redraw.store(true, Ordering::Relaxed);
        self.provider.push_delivery(Delivery {
            url,
            bytes: bytes.into_vec(),
            kind: self.kind,
            node_id: self.node_id,
            font_family: self.font_family,
            font_descriptors: self.font_descriptors,
            resource_key,
            dims,
            failed: false,
        });
    }

    fn error(self: Box<Self>, url: String, _error: String) {
        self.pending_redraw.store(true, Ordering::Relaxed);
        self.provider.push_delivery(Delivery {
            url,
            bytes: Vec::new(),
            kind: self.kind,
            node_id: self.node_id,
            font_family: self.font_family,
            font_descriptors: self.font_descriptors,
            resource_key: 0,
            dims: None,
            failed: true,
        });
    }
}

impl WaveDoc {
    /// Wrap an existing document and font registry.
    pub fn from_document(mut dom: Document, fonts: FontRegistry) -> Self {
        dom.keep_replaced_styles();
        let mut text = TextContext::new();
        text.fonts = fonts;
        let style_epoch = dom.style_text_epoch();
        Self {
            dom,
            text,
            layout: LayoutEngine::new(),
            paint: DisplayListBuilder::new(),
            plan_style_cache: None,
            images: FxHashMap::default(),
            image_cache: FxHashMap::default(),
            opaque_image_urls: FxHashSet::default(),
            image_costs: ImageCosts::default(),
            canvas_images: FxHashMap::default(),
            iframe_images: FxHashMap::default(),
            svgs: InlineSvgs::default(),
            pending_images: FxHashMap::default(),
            deferred_lazy_images: FxHashSet::default(),
            force_lazy_images: false,
            image_node_urls: FxHashMap::default(),
            image_densities: FxHashMap::default(),
            pending_background_images: FxHashSet::default(),
            pending_svg_images: FxHashSet::default(),
            svg_images: FxHashMap::default(),
            svg_viewport: None,
            svg_changes: FxHashSet::default(),
            svg_measurements: SvgMeasurements::default(),
            marker_image_urls: FxHashSet::default(),
            content_image_urls: FxHashSet::default(),
            requested_stylesheets: FxHashSet::default(),
            import_shadow_roots: FxHashMap::default(),
            pending_redraw: Arc::new(AtomicBool::new(false)),
            last_resolve_layout_changed: false,
            last_resolve_had_construct_damage: false,
            dims_only_images: false,
            round_grid: None,
            last_resolve_damage: Damage::NONE,
            pending_summary_damage: Damage::NONE,
            last_resolve_changed_nodes: NodeLog::default(),
            last_resolve_paint_nodes: NodeLog::default(),
            last_resolve_ink_nodes: NodeLog::default(),
            last_resolve_now: 0.0,
            replaced_layout_dirty: false,
            repainted_nodes: Vec::new(),
            moved_ink: DamageArea::Nothing,
            glyph_extents: GlyphExtents::default(),
            filter_reaches: FxHashMap::default(),
            resource_nodes: FxHashSet::default(),
            seen_scroll: ScrollState::default(),
            lazy_image_check: None,
            layout_passes: 0,
            moves_without_layout: 0,
            field_to_reveal: None,
            background_attachment_changed: false,
            restyled: Restyled::default(),
            net_provider: None,
            pending_critical_resources: 0,
            pending_font_faces: Vec::new(),
            declared_font_faces: Vec::new(),
            seen_font_faces: FxHashSet::default(),
            font_needs: None,
            loaded_stylesheets: FxHashMap::default(),
            loaded_stylesheet_media: FxHashMap::default(),
            pending_link_stylesheets: FxHashMap::default(),
            last_font_face_style_epoch: style_epoch,
            pending_font_invalidation: false,
            stylo_font_metrics_generation: 0,
            stylo_font_metrics_used: false,
            non_latin_text_writes: 0,
            svg_non_latin_text_writes: 0,
            generated_text_faces: 0,
        }
    }

    /// Wrap a parsed document with the resource bridge and initial viewport.
    pub fn from_document_with(
        dom: Document,
        fonts: FontRegistry,
        net_provider: Arc<KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        dims_only_images: bool,
    ) -> Self {
        let mut doc = Self::from_document(dom, fonts);
        doc.net_provider = Some(net_provider);
        doc.pending_redraw = pending_redraw;
        doc.dims_only_images = dims_only_images;
        doc
    }

    /// Update the label that a closed select paints.
    pub fn set_select_label(&mut self, node: NodeId, text: Option<&str>) {
        self.dom.set_select_label(node, text);
    }

    /// Append `child` and scan any resources that became connected.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self
            .dom
            .links(child)
            .and_then(|links| links.parent)
            .is_some()
        {
            self.on_subtree_detached(child);
        }
        let ok = self.dom.append_child(parent, child);
        if ok {
            self.scan_inserted_subtree(child);
        }
        ok
    }

    /// Insert `child` before `reference` and scan any resources that became connected.
    pub fn insert_before(&mut self, reference: NodeId, child: NodeId) -> bool {
        if self
            .dom
            .links(child)
            .and_then(|links| links.parent)
            .is_some()
        {
            self.on_subtree_detached(child);
        }
        let ok = self.dom.insert_before(reference, child);
        if ok {
            self.scan_inserted_subtree(child);
        }
        ok
    }

    /// Replace a node's text and record non-Latin writes for on-demand faces.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        self.note_svg_change(node);
        let detached = !self.dom.is_in_document(node);
        let changes = self.dom.hold_child_changes();
        let prior = if detached {
            self.dom.take_damage()
        } else {
            Damage::NONE
        };
        let ok = self.dom.set_text(node, text);
        if ok && detached {
            let _ = self.dom.take_damage();
            self.dom.restore_damage(prior);
        }
        self.dom.put_back_child_changes(changes);
        if ok {
            self.note_non_latin_text_if_needed(node, text);
        }
        ok
    }

    /// Append text to a text node and record non-Latin writes.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        self.note_svg_change(node);
        let detached = !self.dom.is_in_document(node);
        let changes = self.dom.hold_child_changes();
        let prior = if detached {
            self.dom.take_damage()
        } else {
            Damage::NONE
        };
        let ok = self.dom.append_text_in_place(node, extra);
        if ok && detached {
            let _ = self.dom.take_damage();
            self.dom.restore_damage(prior);
        }
        self.dom.put_back_child_changes(changes);
        if ok {
            self.note_non_latin_text_if_needed(node, extra);
        }
        ok
    }

    /// Detach `node` and drop resource state for its subtree.
    pub fn detach_node(&mut self, node: NodeId) {
        self.on_subtree_detached(node);
        self.dom.detach_node(node);
    }

    /// Detach every child of `parent`, dropping their resource state first.
    pub fn detach_all_children(&mut self, parent: NodeId) -> Vec<NodeId> {
        self.cleanup_detached_resources(parent, false);
        self.dom.detach_all_children(parent)
    }

    /// Remove and free `node`'s subtree, dropping its resource state first.
    pub fn remove_node(&mut self, node: NodeId) {
        self.on_subtree_detached(node);
        self.dom.remove_node(node);
        self.dom.release_scratch();
    }

    /// Parse HTML parts, set the viewport, and enqueue initial subresources.
    #[allow(clippy::too_many_arguments)]
    pub fn parse_html_parts(
        parts: &[&str],
        base_url: &str,
        scripting: bool,
        width: u32,
        height: u32,
        dark: bool,
        fonts: FontRegistry,
        net_provider: Arc<KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        dims_only_images: bool,
    ) -> Self {
        let resolved = resolve_document_url(base_url);
        let viewport = Viewport {
            width: width.max(1) as f32,
            height: height.max(1) as f32,
            hidpi_scale: 1.0,
        };
        let dom = Document::parse_html_parts_deferred(parts, resolved, viewport, scripting);
        Self::finish_parsed_document(
            dom,
            dark,
            fonts,
            net_provider,
            pending_redraw,
            dims_only_images,
        )
    }

    /// Parse one owned HTML source, releasing its buffer before styles settle.
    #[allow(clippy::too_many_arguments)]
    pub fn parse_html_owned(
        html: String,
        base_url: &str,
        scripting: bool,
        width: u32,
        height: u32,
        dark: bool,
        fonts: FontRegistry,
        net_provider: Arc<KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        dims_only_images: bool,
    ) -> Self {
        let resolved = resolve_document_url(base_url);
        let viewport = Viewport {
            width: width.max(1) as f32,
            height: height.max(1) as f32,
            hidpi_scale: 1.0,
        };
        let dom = Document::parse_html_owned_deferred(html, resolved, viewport, scripting);
        Self::finish_parsed_document(
            dom,
            dark,
            fonts,
            net_provider,
            pending_redraw,
            dims_only_images,
        )
    }

    fn finish_parsed_document(
        dom: Document,
        dark: bool,
        fonts: FontRegistry,
        net_provider: Arc<KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        dims_only_images: bool,
    ) -> Self {
        let mut doc =
            Self::from_document_with(dom, fonts, net_provider, pending_redraw, dims_only_images);
        doc.dom.set_color_scheme(dark);
        doc.scan_initial_resources();
        doc.handle_messages();
        doc
    }

    /// Append a user-agent stylesheet to the document cascade.
    pub fn add_ua_stylesheet(&mut self, css: &str) {
        self.clear_plan_style_cache();
        self.dom.add_ua_stylesheet(css);
    }

    /// Set viewport dimensions, device scale, and color scheme preference.
    pub fn set_viewport_with_scale(&mut self, width: f32, height: f32, scale: f32, dark: bool) {
        self.clear_plan_style_cache();
        let old = self.dom.viewport();
        let old_dark = self.dom.is_dark_color_scheme();
        self.dom.set_viewport(Viewport {
            width,
            height,
            hidpi_scale: scale,
        });
        self.dom.set_color_scheme(dark);
        if old.width != width || old.height != height || old_dark != dark {
            self.refresh_responsive_images();
        }
        if old.width != width || old.height != height {
            self.lazy_image_check = None;
            self.enqueue_visible_lazy_images();
        }
    }

    /// Store the terminal cell rounding grid.
    pub fn set_round_grid(&mut self, cw: f32, ch: f32) {
        self.clear_plan_style_cache();
        let ok = |v: f32| v.is_finite() && v >= 1.0;
        let grid = (ok(cw) && ok(ch)).then_some((cw, ch));
        self.round_grid = grid;
        self.layout.set_round_grid(grid);
    }

    /// Drain settled resource deliveries into the document.
    pub fn handle_messages(&mut self) -> usize {
        self.pending_redraw.store(false, Ordering::Relaxed);
        let deliveries = self
            .net_provider
            .as_ref()
            .map(|provider| provider.take_deliveries())
            .unwrap_or_default();
        let count = deliveries.len();
        if count > 0 {
            self.clear_plan_style_cache();
        }
        for delivery in deliveries {
            self.apply_delivery(delivery);
        }
        count
    }

    /// Whether render-blocking stylesheets are still in flight.
    pub fn has_pending_critical_resources(&self) -> bool {
        self.pending_critical_resources > 0
    }

    /// Nodes waiting on an image URL.
    pub fn pending_image_nodes(&self, url: &str) -> Vec<NodeId> {
        let waiting = self.pending_images.get(url);
        in_id_order(waiting.into_iter().flatten().copied())
    }

    /// Number of image URLs currently pending.
    pub fn pending_images_count(&self) -> usize {
        let mut count = self.pending_images.len();
        for url in &self.pending_background_images {
            if !self.pending_images.contains_key(url) {
                count += 1;
            }
        }
        for url in &self.pending_svg_images {
            if !self.pending_images.contains_key(url)
                && !self.pending_background_images.contains(url)
            {
                count += 1;
            }
        }
        count
    }

    /// Whether `url` already has a decoded image cached.
    pub fn image_cache_has(&self, url: &str) -> bool {
        self.image_cache.contains_key(url)
    }

    /// Whether `node` is waiting on an in-flight image.
    pub fn node_has_pending_image(&self, node: NodeId) -> bool {
        let url = self.image_node_urls.get(&node);
        let waiting = url.and_then(|url| self.pending_images.get(&**url));
        waiting.is_some_and(|waiting| waiting.contains(&node))
    }

    /// Natural dimensions for a loaded image node.
    pub fn image_natural_size(&self, node: NodeId) -> Option<(u32, u32)> {
        let density = self.image_density(node);
        match self.images.get(&node)? {
            CoreImageData::Raster {
                natural_width,
                natural_height,
                ..
            } => Some((
                (f64::from(*natural_width) / density) as u32,
                (f64::from(*natural_height) / density) as u32,
            )),
            CoreImageData::Svg {
                natural_width,
                natural_height,
                aspect_ratio,
                ..
            } => {
                let (w, h) = crate::layout::geometry::svg_natural_dimensions(
                    *natural_width,
                    *natural_height,
                    *aspect_ratio,
                );
                let scale_w =
                    natural_width.is_some() || (natural_height.is_some() && aspect_ratio.is_some());
                let scale_h =
                    natural_height.is_some() || (natural_width.is_some() && aspect_ratio.is_some());
                Some((
                    to_u32(if scale_w { per_css_px(w, density) } else { w }),
                    to_u32(if scale_h { per_css_px(h, density) } else { h }),
                ))
            }
        }
    }

    /// Restyle the whole tree after a cascade panic.
    pub fn recover_from_layout_panic(&mut self) {
        self.clear_plan_style_cache();
        self.font_needs = None;
        self.dom.recover_from_style_panic();
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Record damage, attributing changed inner scroll offsets to their containers.
    pub(crate) fn mark_damage(&mut self, damage: Damage) {
        if damage != Damage::PAINT {
            self.clear_plan_style_cache();
        }
        if damage == Damage::PAINT {
            self.record_changed_scrolls();
        }
        self.dom.mark_damage(damage);
    }

    /// Drop the paint cache after any change to styles, boxes, or the viewport.
    pub(crate) fn clear_plan_style_cache(&mut self) {
        self.plan_style_cache = None;
    }

    /// Record that `node` shows other pixels in the same box, such as a canvas that a script drew
    /// on.
    pub(crate) fn mark_repainted(&mut self, node: NodeId) {
        if !self.repainted_nodes.contains(&node) {
            self.repainted_nodes.push(node);
        }
        self.mark_damage(Damage::PAINT);
    }

    pub(crate) fn filters(&self) -> impl Iterator<Item = (NodeId, f64)> + '_ {
        let reaches = self.filter_reaches.iter();
        reaches.map(|(&node, &reach)| (node, reach))
    }

    /// Whether something can reach further out than in the last frame. A new color cannot, but
    /// damage that names no element can be anything, and a list that scrolled moves its rows.
    pub(crate) fn may_reach_further(&self) -> bool {
        let is_unnamed =
            !self.last_resolve_damage.is_empty() && self.last_resolve_paint_nodes.is_empty();
        is_unnamed || !self.last_resolve_ink_nodes.is_empty() || !self.repainted_nodes.is_empty()
    }

    /// Add what `nodes` drew before the restyle that replaced the styles in `restyled`. Those that
    /// are listed already were added when they first changed after the frame on screen.
    fn note_moved_ink(&mut self, nodes: &[NodeId], restyled: &[(NodeId, ElementStyles)]) {
        let is_new = |node: &NodeId| !self.last_resolve_ink_nodes.has(*node);
        let nodes: Vec<NodeId> = nodes.iter().copied().filter(is_new).collect();
        if !nodes.is_empty() {
            let area = damage_area(self, &nodes, restyled);
            self.moved_ink.add(area);
        }
    }

    fn record_changed_scrolls(&mut self) {
        let scroll = self.layout.scroll();
        let mut moved = self
            .layout
            .view()
            .changed_scroll_pieces(&self.seen_scroll)
            .peekable();
        if moved.peek().is_none() {
            return;
        }
        self.seen_scroll = scroll.clone();
        let view = self.layout.view();
        let root = view.root_piece();
        for piece in moved {
            if !view.clips_overflow(piece) {
                continue;
            }
            let Some(node) = view.node(piece) else {
                continue;
            };
            if root != Some(piece) && !self.repainted_nodes.contains(&node) {
                self.repainted_nodes.push(node);
            }
        }
    }

    /// Resolve styles at timeline time `now` and record layout damage flags.
    pub fn resolve_style(&mut self, now: f64) -> bool {
        self.resolve_style_and_svgs(now, SvgUpdate::Draw)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    #[allow(clippy::drop_non_drop)]
    fn resolve_style_and_svgs(&mut self, now: f64, update: SvgUpdate) -> bool {
        self.clear_plan_style_cache();
        self.last_resolve_now = now;
        self.dom.settle_child_lists();
        let had_font_invalidation = self.pending_font_invalidation;
        let replaced_dirty = self.replaced_layout_dirty;
        let (style_dirty, layout_dirty_nodes) =
            collect_dirty_nodes(&self.dom, STYLE_DIRTY_BITS | LAYOUT_DIRTY_BITS);
        self.reconcile_link_stylesheets();
        let font_generation = crate::resources::fonts::stylo_font_metrics_generation();
        self.stylo_font_metrics_used |= crate::resources::fonts::take_stylo_font_metrics_used();
        if self.stylo_font_metrics_used && self.stylo_font_metrics_generation != font_generation {
            self.dom.request_full_restyle();
        }
        self.dom.resolve_styles_at(now);
        let (restyled, all_new) = self.dom.take_replaced_styles();
        count_visits(if all_new {
            self.dom.node_count()
        } else {
            restyled.len()
        });
        self.stylo_font_metrics_used |= crate::resources::fonts::take_stylo_font_metrics_used();
        self.stylo_font_metrics_generation = font_generation;
        if replaced_dirty {
            self.dom
                .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        self.pending_font_invalidation = false;
        let epoch = self.dom.style_text_epoch();
        if epoch != self.last_font_face_style_epoch {
            self.last_font_face_style_epoch = epoch;
            self.queue_font_faces_from_document();
        }
        let needs = self.font_needs.take();
        self.font_needs = needs.filter(|needs| !needs.has_outdated_markers(&self.dom));
        if let Some(needs) = &mut self.font_needs {
            let pending = &self.pending_font_faces;
            needs.read_changes(&self.dom, pending, &restyled, all_new, &layout_dirty_nodes);
        }
        let mut has_untracked_mutation = false;
        let mut has_new_highlight = false;
        let shows_selection =
            self.dom.text_selection().is_some() || self.dom.get_focussed_node_id().is_some();
        let mut all_new_svg_roots = None;
        if all_new {
            // Every element got its first style in this pass, and the list holds none of them.
            has_untracked_mutation = true;
            let mut roots = Vec::new();
            for (id, links) in self.dom.iter_nodes() {
                if links.kind != NodeKind::Element {
                    continue;
                }
                let Some(el) = self.dom.element(id) else {
                    continue;
                };
                if el.ns().is_svg() {
                    let root = inline_svg_root(&self.dom, id);
                    if root.is_some_and(|root| root != id) {
                        continue;
                    }
                    if let Some(root) = root {
                        roots.push(root);
                    }
                }
                let Some(wrapper) = self.dom.stylo_data(id) else {
                    continue;
                };
                let data = wrapper.borrow();
                let new_all = &data.styles;
                if new_all.get_primary().is_none() {
                    continue;
                }
                if shows_selection && !new_all.pseudos.is_empty() {
                    has_new_highlight |= highlight_changed(&ElementStyles::default(), new_all);
                }
                let reach = styles_filter_reach(new_all);
                if reach > 0.0 {
                    self.filter_reaches.insert(id, reach);
                    self.resource_nodes.insert(id);
                } else if !self.filter_reaches.is_empty() {
                    self.filter_reaches.remove(&id);
                }
            }
            all_new_svg_roots = Some(roots);
        }
        let redrawn = match had_font_invalidation {
            true => self.redrawn_in_svgs(&restyled).into(),
            false => Cow::Borrowed(&*restyled),
        };
        let svgs = self.refresh_changed_svgs(
            &redrawn,
            &layout_dirty_nodes,
            &style_dirty,
            update,
            all_new_svg_roots,
        );
        let marker_images_changed = self.discover_css_images(&restyled, all_new);
        let mut damage = self.dom.damage();
        if replaced_dirty {
            damage.insert(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        let mut changed_nodes = Vec::new();
        let mut paint_nodes = Vec::new();
        let mut ink_nodes = Vec::new();
        let mut layout_style_changed = svgs.needs_layout || marker_images_changed;
        let mut effects_need_layout = false;
        let mut paints_outside_boxes = false;
        let mut moves = !svgs.repainted.is_empty();
        // Only the changed element itself is dirty. Those that match, follow or inherit from it
        // get new styles as well, and the oldest style of each is the one on screen.
        let mut compared = NodeBits::default();
        for (id, old_all) in &restyled {
            let id = *id;
            if !compared.insert(id) {
                continue;
            }
            let Some(el) = self.dom.element(id) else {
                continue;
            };
            // What an inline SVG holds has no boxes, and only shows in the snapshot of its root.
            // `svgs` has those that changed.
            if el.ns().is_svg() && inline_svg_root(&self.dom, id).is_some_and(|root| root != id) {
                continue;
            }
            let may_have_part = el.ns().is_html()
                && (*self.dom.tag_name(el) == local_name!("select")
                    || *self.dom.tag_name(el) == local_name!("input"));
            let unstored_part = may_have_part && self.dom.has_unstored_part(id);
            let Some(wrapper) = self.dom.stylo_data(id) else {
                continue;
            };
            let data = wrapper.borrow();
            let new_all = &data.styles;
            let Some(new) = new_all.get_primary() else {
                drop(data);
                continue;
            };
            let no_pseudos = old_all.pseudos.is_empty() && new_all.pseudos.is_empty();
            let old_primary = old_all.get_primary();
            if shows_selection && !no_pseudos {
                has_new_highlight |= highlight_changed(old_all, new_all);
            }
            let effects_changed = !no_pseudos
                || old_primary
                    .is_none_or(|old| !std::ptr::eq(old.get_effects(), new.get_effects()));
            if effects_changed {
                let reach = styles_filter_reach(new_all);
                if reach > 0.0 {
                    self.filter_reaches.insert(id, reach);
                    self.resource_nodes.insert(id);
                } else if !self.filter_reaches.is_empty() {
                    self.filter_reaches.remove(&id);
                }
            }
            let Some(old) = old_primary else {
                // A new element without a box, such as a `<style>`, asks for no layout.
                has_untracked_mutation |= !new.get_box().display.is_none();
                drop(data);
                continue;
            };
            let pseudo = if no_pseudos {
                PseudoChange::None
            } else {
                BOX_PSEUDOS
                    .iter()
                    .chain([&PseudoElement::FirstLine])
                    .map(|pseudo| {
                        let old = old_all.pseudos.get(pseudo).map(|style| &**style);
                        let restyled = new_all.pseudos.get(pseudo).map(|style| &**style);
                        pseudo_change(new, old, restyled)
                    })
                    .max()
                    .unwrap_or(PseudoChange::None)
            };
            // The button in a file input and the icon of a select have no stored style that could
            // tell what changed, and the size of the control follows from them.
            if pseudo == PseudoChange::Layout || unstored_part {
                drop(data);
                changed_nodes.push(id);
                self.dom.mark_layout_dirty(id);
                layout_style_changed = true;
                continue;
            }
            if pseudo != PseudoChange::None {
                changed_nodes.push(id);
                paint_nodes.push(id);
                ink_nodes.push(id);
            }
            paints_outside_boxes |= pseudo == PseudoChange::Far;
            if !std::ptr::eq(old.get_svg(), new.get_svg()) {
                moves |= old.get_svg().clip_path != new.get_svg().clip_path;
            }
            let RestyledLook {
                change,
                mut effect,
                changes_effects,
            } = style_change(old, new);
            if self.layout.is_resized_by_paint(id, old, new) {
                effect = RestyleEffect::Layout;
            }
            drop(data);
            match effect {
                RestyleEffect::None => {}
                RestyleEffect::Opacity => self.restyled.faded.push(id),
                RestyleEffect::Layout => {
                    // Stylo leaves the element unmarked if it takes this for a repaint, and
                    // layout would then keep the old style.
                    self.dom.mark_layout_dirty(id);
                    effects_need_layout = true;
                }
            }
            if changes_effects {
                let is_full_frame = fills_screen(self, id);
                let outside = (!is_full_frame).then(|| placed_outside(&self.dom, id));
                let outside = outside.flatten();
                paints_outside_boxes |= outside.is_none();
                let outside = outside.unwrap_or_default();
                changed_nodes.extend(&outside);
                ink_nodes.extend(&outside);
                paint_nodes.extend(outside);
            }
            match change {
                StyleChange::None => {}
                StyleChange::Paint => {
                    changed_nodes.push(id);
                    paint_nodes.push(id);
                }
                StyleChange::Ink => {
                    changed_nodes.push(id);
                    paint_nodes.push(id);
                    ink_nodes.push(id);
                }
                StyleChange::Layout => {
                    changed_nodes.push(id);
                    layout_style_changed = true;
                }
            }
        }
        for &(id, marker_damage) in self.dom.restyled_markers() {
            changed_nodes.push(id);
            if marker_damage.contains(Damage::LAYOUT) {
                layout_style_changed = true;
            } else {
                // An outside marker lies beside the border box of its item, which is all that a
                // plain repaint covers. The ink of the item includes the marker.
                paint_nodes.push(id);
                ink_nodes.push(id);
            }
        }
        self.moves_without_layout = self.moves_without_layout.wrapping_add(u32::from(moves));
        if has_new_highlight {
            // Selected text inherits its colours from here, and no list of nodes names it.
            // Stylo does not count the style of a highlight as a change of the element.
            damage.insert(Damage::PAINT);
            self.dom.mark_damage(Damage::PAINT);
            paints_outside_boxes = true;
        }
        for root in svgs.repainted {
            changed_nodes.push(root);
            paint_nodes.push(root);
            paints_outside_boxes |= !clips_to_box(&self.dom, root);
        }
        if paints_outside_boxes {
            // The rects of the listed nodes do not cover such paint. The root is never in the
            // paint list, which makes that list incomplete and the whole page damage.
            changed_nodes.push(self.dom.root());
        }
        let mut explained = compared;
        explained.extend(style_dirty);
        let (_, post_layout_dirty) = collect_dirty_nodes(&self.dom, LAYOUT_DIRTY_BITS);
        // A `<style>` or `<script>` that comes or goes makes no box, so neither the damage of its
        // list of children nor the marks of the list and in it ask for a layout.
        let hidden_changes = self
            .dom
            .child_changes()
            .filter(|_| !self.dom.child_changes_make_boxes() && !self.dom.has_unplaced_change());
        let has_hidden_changes = hidden_changes.is_some();
        let is_shown = |id: NodeId| {
            hidden_changes.is_none_or(|changes| {
                !changes.iter().any(|change| change.parent == id) && !self.dom.is_hidden(id)
            })
        };
        let marks = layout_dirty_nodes.iter().chain(&post_layout_dirty);
        let marked: Vec<NodeId> = marks.copied().filter(|&id| is_shown(id)).collect();
        // A layout mark on something that has no style is not about one: a text has other content,
        // or the document other style sheets.
        has_untracked_mutation |= (self.dom.has_unstyled_change() && !has_hidden_changes)
            || marked.iter().any(|&id| self.dom.element(id).is_none());
        let asks_for_boxes = !has_hidden_changes
            && (damage.contains(Damage::COUNTERS) || damage.contains(Damage::SLOTS));
        // Some effects, such as a transform, move what scripts measure without any new box. They
        // have to count as a layout, or whoever polls the layout epoch misses them.
        let layout_from_style_only = (has_hidden_changes || !marked.is_empty())
            && !has_untracked_mutation
            && !effects_need_layout
            && marked.iter().all(|&id| explained.contains(id))
            && !asks_for_boxes
            && !layout_style_changed
            && !replaced_dirty
            && !had_font_invalidation;
        let mut refined = damage;
        // Marks alone are no damage. The tick of an animation leaves none, even when it marks a box
        // that gets or loses a stacking context.
        if layout_from_style_only && !damage.is_empty() {
            refined
                .remove(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS);
            refined.insert(Damage::PAINT);
        }
        if refined == Damage::PAINT {
            // A control's checked state paints without a style change, whatever else changes. With
            // no change to name, any marked node may be the one that looks different.
            let is_named = !changed_nodes.is_empty();
            let marked = layout_dirty_nodes.iter().copied().filter(|&id| {
                is_form_control(&self.dom, id) || (!is_named && self.dom.element(id).is_some())
            });
            let marked: Vec<NodeId> = marked.collect();
            changed_nodes.extend(&marked);
            paint_nodes.extend(marked);
        }
        if refined | Damage::PAINT == Damage::PAINT {
            self.note_moved_ink(&ink_nodes, &restyled);
        }
        drop(redrawn);
        drop(restyled);
        self.dom.maybe_gc_rule_tree();
        let construct = refined.contains(Damage::CONSTRUCT_BOX);
        let root = self.dom.root();
        let layout_dirty = refined.contains(Damage::LAYOUT)
            || self.dom.is_layout_dirty(root)
            || self.dom.has_dirty_layout_descendants(root);
        let layout_changed = layout_dirty && !layout_from_style_only;
        self.last_resolve_damage = refined;
        self.pending_summary_damage.insert(refined);
        if refined != damage {
            let _ = self.dom.take_damage();
            self.dom.restore_damage(refined);
        }
        if has_hidden_changes && layout_from_style_only {
            self.dom.clear_unstyled_change();
        }
        self.background_attachment_changed = damage.contains(Damage::STYLE) || construct;
        self.last_resolve_had_construct_damage = construct;
        self.last_resolve_layout_changed = layout_changed;
        self.restyled.is_resolved = true;
        self.restyled.needs_layout |= layout_changed
            || construct
            || layout_style_changed
            || effects_need_layout
            || has_untracked_mutation
            || replaced_dirty
            || had_font_invalidation
            || layout_dirty_nodes
                .iter()
                .chain(&post_layout_dirty)
                .any(|&id| is_form_control(&self.dom, id));
        self.last_resolve_changed_nodes.extend(changed_nodes);
        self.last_resolve_paint_nodes.extend(paint_nodes);
        self.last_resolve_ink_nodes.extend(ink_nodes);
        layout_changed || construct
    }

    /// Run a style-only resolve pass and start demanded font faces.
    pub fn resolve_style_only(&mut self, now: f64) -> bool {
        self.flush_style(now, SvgUpdate::Draw)
    }

    /// Like `resolve_style_only`, for readers that can do without the pictures or the sizes of
    /// the inline SVGs that changed.
    pub(crate) fn flush_style(&mut self, now: f64, update: SvgUpdate) -> bool {
        self.clear_plan_style_cache();
        self.handle_messages();
        if self.has_pending_critical_resources() || self.dom.node_count() <= 1 {
            // The layout can go on without new styles, and takes the marks of the changed texts.
            // So nothing tells the next flush about them.
            self.font_needs = None;
            self.restyled.is_resolved = true;
            return false;
        }
        self.dom.flush_slot_assignments();
        self.resolve_style_and_svgs(now, update);
        self.start_needed_font_faces();
        true
    }

    /// Run incremental layout without resolving styles again, or only finish the restyles since
    /// the last layout if none of them can change it.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn layout_only(&mut self) {
        self.clear_plan_style_cache();
        let restyled = std::mem::take(&mut self.restyled);
        // Styles that wait for a render-blocking sheet are no work for a layout, and a pass on each
        // read would find nothing to do. Their damage has to come back, because the resolution that
        // follows the sheet reports no layout damage without it.
        let holds_styles = self.has_pending_critical_resources()
            && !self.replaced_layout_dirty
            && self.dom.layout_dirty_nodes().is_empty()
            && self.dom.take_lone_style_damage();
        let is_up_to_date = restyled.is_resolved
            && !restyled.needs_layout
            && self
                .layout
                .restyle(&mut self.dom, &self.text, &restyled.faded);
        if holds_styles {
            self.dom.mark_damage(Damage::STYLE);
        }
        if is_up_to_date {
            self.lay_out_fields();
            self.reveal_caret();
            self.enqueue_visible_lazy_images();
            return;
        }
        for node in restyled.faded {
            self.dom.mark_layout_dirty(node);
        }
        #[cfg(test)]
        LAYOUT_PASSES.set(LAYOUT_PASSES.get() + 1);
        self.layout
            .layout_document_incremental(&mut self.dom, &mut self.text);
        self.layout_passes = self.layout_passes.wrapping_add(1);
        self.note_generated_text();
        self.replaced_layout_dirty = false;
        self.seen_scroll = self.layout.scroll().clone();
        self.lay_out_fields();
        self.reveal_caret();
        self.enqueue_visible_lazy_images();
    }

    /// Lay out what the user or a script put into text fields. Their boxes stay, so a letter costs
    /// no layout of the page, and only the fields are drawn again.
    fn lay_out_fields(&mut self) {
        let (dom, text) = (&mut self.dom, &mut self.text);
        let changed = self.layout.lay_out_changed_fields(dom, text);
        if !changed.is_empty() {
            self.repaint_fields(changed);
        }
    }

    fn reveal_caret(&mut self) {
        let focused = self.dom.get_focussed_node_id();
        let field = self.field_to_reveal.take();
        let Some(field) = field.filter(|_| field == focused) else {
            return;
        };
        if self.layout.reveal_caret(&self.dom, &mut self.text, field) {
            self.repaint_scrolled_field(field);
        }
    }

    /// Paint a text field again that scrolled to or from its caret. As the damage of a scroll it
    /// would hide the nodes that a new focus restyles in the same frame.
    pub(crate) fn repaint_scrolled_field(&mut self, field: NodeId) {
        self.seen_scroll = self.layout.scroll().clone();
        self.repaint_fields(vec![field]);
    }

    fn repaint_fields(&mut self, fields: Vec<NodeId>) {
        self.last_resolve_changed_nodes.extend(fields.clone());
        self.last_resolve_paint_nodes.extend(fields);
        self.pending_summary_damage.insert(Damage::PAINT);
        self.dom.mark_damage(Damage::PAINT);
    }

    /// Resolve styles and run incremental layout.
    pub fn resolve_layout(&mut self, now: f64) {
        let _ = self.resolve_layout_changed(now);
    }

    /// Resolve styles and run incremental layout; true when boxes changed.
    pub fn resolve_layout_changed(&mut self, now: f64) -> bool {
        let passes = self.layout_passes;
        let changed = self.resolve_style(now);
        self.layout_only();
        self.settle_container_queries(now);
        changed || self.layout_passes != passes
    }

    fn settle_container_queries(&mut self, now: f64) {
        const MAX_SETTLE_PASSES: usize = 8;
        if !self.dom.has_size_container() {
            return;
        }
        for _ in 0..MAX_SETTLE_PASSES {
            let nodes = self.dom.size_container_nodes();
            let mut entries = Vec::with_capacity(nodes.len());
            {
                let view = self.layout.view();
                for node in nodes {
                    let Some(piece) = view.own_pieces(node).next() else {
                        continue;
                    };
                    let Some(Rounded(rect)) = view.content_box(piece) else {
                        continue;
                    };
                    entries.push((node, rect.width.max(0.0), rect.height.max(0.0)));
                }
            }
            let changed = self.dom.set_container_sizes(&entries);
            if !self.dom.restyle_for_container_sizes(&changed) {
                break;
            }
            let _ = self.resolve_style(now);
            self.layout_only();
        }
    }

    /// Resolve styles and force a full layout pass without cached subtrees.
    #[cfg(test)]
    pub fn resolve_layout_full(&mut self, now: f64) {
        let _ = self.resolve_style(now);
        self.restyled.needs_layout = true;
        self.dom.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT);
        self.layout.release_scratch();
        self.layout_only();
        self.settle_container_queries(now);
        self.last_resolve_had_construct_damage = true;
        self.last_resolve_layout_changed = true;
    }

    /// Update the document viewport dimensions.
    #[cfg(test)]
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.clear_plan_style_cache();
        let old = self.dom.viewport();
        let hidpi_scale = old.hidpi_scale;
        self.dom.set_viewport(Viewport {
            width,
            height,
            hidpi_scale,
        });
        if old.width != width || old.height != height {
            self.refresh_responsive_images();
            self.lazy_image_check = None;
            self.enqueue_visible_lazy_images();
        }
    }

    fn refresh_responsive_images(&mut self) {
        let nodes: Vec<NodeId> = self
            .dom
            .iter_nodes()
            .filter_map(|(id, links)| {
                if links.kind != NodeKind::Element {
                    return None;
                }
                let el = self.dom.element(id)?;
                if *self.dom.tag_name(el) != local_name!("img") || !el.ns().is_html() {
                    return None;
                }
                let has_srcset = self.dom.attr(id, &local_name!("srcset")).is_some();
                let in_picture = self
                    .dom
                    .links(id)
                    .and_then(|links| links.parent)
                    .is_some_and(|parent| {
                        self.dom.element(parent).is_some_and(|el| {
                            *self.dom.tag_name(el) == local_name!("picture") && el.ns().is_html()
                        })
                    });
                (has_srcset || in_picture).then_some(id)
            })
            .collect();
        for node in nodes {
            self.load_image_for_node(node);
        }
    }

    /// Store a canvas bitmap keyed by its DOM node.
    pub fn set_canvas_image(
        &mut self,
        node: NodeId,
        hash: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) {
        self.canvas_images.insert(
            node,
            CoreRasterImage {
                hash,
                width,
                height,
                rgba: Arc::new(rgba),
            },
        );
        self.resource_nodes.insert(node);
    }

    /// Store an iframe bitmap keyed by its DOM node.
    pub fn set_iframe_image(
        &mut self,
        node: NodeId,
        hash: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) {
        self.iframe_images.insert(
            node,
            CoreRasterImage {
                hash,
                width,
                height,
                rgba: Arc::new(rgba),
            },
        );
        self.resource_nodes.insert(node);
    }

    /// Drop a cached iframe bitmap.
    pub fn clear_iframe_image(&mut self, node: NodeId) {
        self.iframe_images.remove(&node);
    }

    /// Request a stylesheet for a link node (or `None` for an `@import`).
    pub fn request_stylesheet(&mut self, node_id: Option<NodeId>, url: &str) {
        if self.net_provider.is_none() {
            return;
        }
        let Some(resolved) = self.resolve_url(url) else {
            return;
        };
        if let Some(node) = node_id {
            if !self.link_wants_stylesheet(node)
                || self.loaded_stylesheets.contains_key(&node)
                || self.pending_link_stylesheets.contains_key(&node)
            {
                return;
            }
            let critical = self.is_critical_link(node);
            self.dom.set_linked_stylesheet_url(node, &resolved);
            self.pending_link_stylesheets
                .insert(node, (resolved.clone(), critical));
            self.resource_nodes.insert(node);
            if critical {
                self.pending_critical_resources += 1;
            }
        } else if !self.requested_stylesheets.insert(resolved.clone()) {
            return;
        }
        self.fetch_resource(resolved, "Stylesheet", node_id, None);
    }

    /// Request an image URL for backgrounds and masks.
    pub fn request_image_url(&mut self, url: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let resolved = if trimmed.starts_with("data:") {
            trimmed.to_string()
        } else {
            let Some(resolved) = self.resolve_url(trimmed) else {
                return;
            };
            resolved
        };
        if self.pending_svg_images.contains(&resolved)
            || self.pending_images.contains_key(&resolved)
        {
            // The recorded demand repaints on delivery and prevents a second request, even if
            // the `<img>` that started this one is removed first.
            self.pending_background_images.insert(resolved);
            return;
        }
        if self.image_cache.contains_key(&*resolved)
            || self.pending_background_images.contains(&resolved)
        {
            return;
        }
        if resolved.starts_with("data:") {
            if let Ok(bytes) = crate::resources::net::decode_data_url(&resolved) {
                self.deliver_image(&resolved, None, &bytes);
            }
            return;
        }
        self.pending_background_images.insert(resolved.clone());
        self.fetch_resource(resolved, "Image", None, None);
    }

    fn request_svg_image_url(&mut self, root: NodeId, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("data:") || trimmed.starts_with('#') {
            return;
        }
        let Some(resolved) = self.resolve_url(trimmed) else {
            return;
        };
        let image = self.svg_images.entry(resolved.clone()).or_default();
        image.refs.push((root, raw.to_string()));
        if image.bytes.is_some() {
            return;
        }
        if self.pending_svg_images.contains(&resolved)
            || self.pending_background_images.contains(&resolved)
            || self.pending_images.contains_key(&resolved)
        {
            return;
        }
        self.pending_svg_images.insert(resolved.clone());
        self.fetch_resource(resolved, "Image", None, None);
    }

    fn refresh_svg_image_refs(&mut self, svg_root: NodeId) {
        for image in self.svg_images.values_mut() {
            image.refs.retain(|(root, _)| *root != svg_root);
        }
        self.request_svg_images(svg_root);
    }

    /// The images that arrived for the inline SVG at `svg_root`.
    /// Its picture shares their bytes.
    fn images_in_svg(&self, svg_root: NodeId) -> SvgImages {
        let mut images = SvgImages::default();
        for image in self.svg_images.values() {
            let Some(bytes) = &image.bytes else {
                continue;
            };
            let refs = image.refs.iter().filter(|(root, _)| *root == svg_root);
            images.extend(refs.map(|(_, href)| (href.clone(), bytes.clone())));
        }
        images
    }

    /// Request the images in an inline SVG. The page asks for them as soon as it has the SVG, which
    /// is long before anything draws it.
    fn request_svg_images(&mut self, svg_root: NodeId) {
        let mut hrefs = Vec::new();
        let mut stack = vec![svg_root];
        while let Some(id) = stack.pop() {
            stack.extend(self.child_nodes(id));
            let is_image = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns().is_svg() && &**self.dom.tag_name(el) == "image");
            if !is_image {
                continue;
            }
            let href = self
                .dom
                .attr(id, &local_name!("href"))
                .or_else(|| {
                    self.dom
                        .attr_ns(id, NamespaceId::XLink, &local_name!("href"))
                })
                .map(str::to_string);
            if let Some(href) = href {
                hrefs.push(href);
            }
        }
        for href in hrefs {
            self.request_svg_image_url(svg_root, &href);
        }
    }

    /// Select and request the image source for an `<img>` node.
    pub fn load_image_for_node(&mut self, node: NodeId) {
        let is_img = self
            .dom
            .element(node)
            .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "img");
        if !is_img {
            return;
        }
        let resolved = self
            .select_image_source(node)
            .and_then(|source| Some((self.resolve_url(&source.url)?, source.density)));
        let Some((resolved, density)) = resolved else {
            self.deferred_lazy_images.remove(&node);
            self.remove_pending_image_node(node);
            self.clear_image_for_node(node);
            return;
        };
        let same_url = self.image_node_urls.get(&node).map(|url| &**url) == Some(&*resolved)
            && self.image_density(node) == density;
        let already_loaded = self.images.contains_key(&node);
        let already_pending = self
            .pending_images
            .get(&resolved)
            .is_some_and(|waiting| waiting.contains(&node));
        if same_url && (already_loaded || already_pending) {
            self.deferred_lazy_images.remove(&node);
            return;
        }
        self.remove_pending_image_node(node);
        if density == 1.0 {
            self.image_densities.remove(&node);
        } else {
            self.image_densities.insert(node, density);
            self.resource_nodes.insert(node);
        }
        if let Some((url, cached)) = self.image_cache.get_key_value(&*resolved) {
            self.deferred_lazy_images.remove(&node);
            let (url, cached) = (url.clone(), cached.clone());
            self.apply_image_to_node(&url, node, cached, 0);
            return;
        }
        if !self.force_lazy_images
            && self.is_lazy_image(node)
            && !self.is_lazy_image_near_viewport(node)
        {
            self.deferred_lazy_images.insert(node);
            self.lazy_image_check = None;
            self.resource_nodes.insert(node);
            if self.image_node_urls.contains_key(&node) || self.images.contains_key(&node) {
                self.clear_image_for_node(node);
            }
            return;
        }
        self.deferred_lazy_images.remove(&node);
        let pending_exists = self.pending_images.contains_key(&resolved)
            || self.pending_background_images.contains(&resolved)
            || self.pending_svg_images.contains(&resolved);
        let url: Arc<str> = resolved.as_str().into();
        self.image_node_urls.insert(node, url.clone());
        self.images.remove(&node);
        self.pending_images
            .entry(resolved.clone())
            .or_default()
            .insert(node);
        self.resource_nodes.insert(node);
        self.set_image_placeholder(node, url);
        if !pending_exists {
            self.fetch_resource(resolved, "Image", Some(node), None);
        }
    }

    fn is_lazy_image(&self, node: NodeId) -> bool {
        self.dom
            .attr(node, &local_name!("loading"))
            .is_some_and(|value| value.eq_ignore_ascii_case("lazy"))
    }

    fn is_lazy_image_near_viewport(&self, node: NodeId) -> bool {
        let Some(rect) = wave_layout::query::bounding_client_rect(
            self.layout.fragments(),
            node,
            self.layout.scroll(),
        ) else {
            return false;
        };
        let viewport = self.dom.viewport();
        rect_within_lazy_viewport(rect, viewport.width.max(0.0), viewport.height.max(0.0))
    }

    /// Request every deferred `loading="lazy"` image, for a print or a full-document pass.
    pub fn load_all_deferred_lazy_images(&mut self) {
        if self.deferred_lazy_images.is_empty() {
            return;
        }
        let candidates = in_id_order(self.deferred_lazy_images.iter().copied());
        self.deferred_lazy_images.clear();
        self.force_lazy_images = true;
        for node in candidates {
            if self.dom.is_in_document(node) {
                self.load_image_for_node(node);
            }
        }
        self.force_lazy_images = false;
    }

    /// Enqueue deferred `loading="lazy"` images that entered the viewport margin or lost `lazy`.
    pub(crate) fn enqueue_visible_lazy_images(&mut self) {
        if self.deferred_lazy_images.is_empty() {
            return;
        }
        let key = (self.layout.scroll().clone(), self.layout_passes);
        if self.lazy_image_check.as_ref() == Some(&key) {
            return;
        }
        self.lazy_image_check = Some(key);
        let candidates = in_id_order(self.deferred_lazy_images.iter().copied());
        let mut ready = Vec::new();
        for node in candidates {
            if !self.dom.is_in_document(node) {
                self.deferred_lazy_images.remove(&node);
                continue;
            }
            if !self.is_lazy_image(node) || self.is_lazy_image_near_viewport(node) {
                ready.push(node);
            }
        }
        for node in ready {
            self.deferred_lazy_images.remove(&node);
            self.load_image_for_node(node);
        }
    }

    /// Reload the `<img>` owned by a `<picture>` when one of its `<source>`s changes.
    pub(crate) fn reload_picture_for_source(&mut self, source: NodeId) {
        let Some(parent) = self.dom.links(source).and_then(|links| links.parent) else {
            return;
        };
        let is_picture = self
            .dom
            .element(parent)
            .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "picture");
        if !is_picture {
            return;
        }
        let mut child = self.dom.links(parent).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.dom.links(id).and_then(|links| links.next_sibling);
            let is_img = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "img");
            if is_img {
                self.load_image_for_node(id);
                return;
            }
        }
    }

    fn remove_pending_image_node(&mut self, node: NodeId) {
        let Some(url) = self.image_node_urls.get(&node) else {
            return;
        };
        let Some(waiting) = self.pending_images.get_mut(&**url) else {
            return;
        };
        waiting.remove(&node);
        if waiting.is_empty() {
            self.pending_images.remove(&**url);
        }
    }

    fn image_density(&self, node: NodeId) -> f64 {
        self.image_densities.get(&node).copied().unwrap_or(1.0)
    }

    fn clear_image_for_node(&mut self, node: NodeId) {
        self.image_node_urls.remove(&node);
        self.image_densities.remove(&node);
        self.images.remove(&node);
        if let Some(slot) = self.dom.replaced_mut(node) {
            *slot = None;
        }
        self.replaced_layout_dirty = true;
        self.dom.mark_node_dirty(node, false, true);
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    fn select_image_source(&self, target: NodeId) -> Option<ImageSource> {
        let viewport = self.dom.viewport();
        let dpr = if viewport.hidpi_scale.is_finite() && viewport.hidpi_scale > 0.0 {
            viewport.hidpi_scale
        } else {
            1.0
        };
        let width = if viewport.width > 0.0 {
            viewport.width
        } else {
            1280.0
        };
        if let Some(candidate) = self.picture_source_candidate(target, width, dpr) {
            return Some(candidate);
        }
        let src = self
            .dom
            .attr(target, &local_name!("src"))
            .filter(|src| !src.is_empty());
        if let Some(srcset) = self.dom.attr(target, &local_name!("srcset")) {
            let source_size = || match self.dom.attr(target, &local_name!("sizes")) {
                Some(sizes) => parse_sizes_attribute(&self.dom, sizes, width),
                None => width,
            };
            let candidates = srcset_candidates(srcset, src, source_size);
            return self.pick_image_candidate(&candidates, dpr);
        }
        src.map(|url| ImageSource {
            url: url.to_string(),
            density: 1.0,
        })
    }

    /// Pick from candidates sorted by density. A denser one costs nothing when it is here already.
    fn pick_image_candidate(&self, candidates: &[(&str, f64)], dpr: f32) -> Option<ImageSource> {
        let picked = pick_density(candidates, f64::from(dpr))?;
        let at_hand = |url: &str| {
            url.trim_start()
                .get(..5)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
                || self
                    .resolve_url(url)
                    .is_some_and(|url| self.image_cache.contains_key(&*url))
        };
        let (url, density) = candidates[picked + 1..]
            .iter()
            .rev()
            .find(|(url, _)| at_hand(url))
            .unwrap_or(&candidates[picked]);
        Some(ImageSource {
            url: (*url).to_string(),
            density: *density,
        })
    }

    fn picture_source_candidate(
        &self,
        target: NodeId,
        width: f32,
        dpr: f32,
    ) -> Option<ImageSource> {
        let parent = self.dom.links(target)?.parent?;
        let is_picture = self
            .dom
            .element(parent)
            .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "picture");
        if !is_picture {
            return None;
        }
        let mut child = self.dom.links(parent).and_then(|links| links.first_child());
        while let Some(id) = child {
            if id == target {
                break;
            }
            child = self.dom.links(id).and_then(|links| links.next_sibling);
            let is_source = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "source");
            if !is_source {
                continue;
            }
            if let Some(ty) = self.dom.attr(id, &local_name!("type")) {
                if !is_supported_picture_source_type(ty) {
                    continue;
                }
            }
            let media = self.dom.attr(id, &local_name!("media"));
            if !self.dom.media_matches(media) {
                continue;
            }
            let Some(srcset) = self.dom.attr(id, &local_name!("srcset")) else {
                continue;
            };
            let source_size = || match self.dom.attr(id, &local_name!("sizes")) {
                Some(sizes) => parse_sizes_attribute(&self.dom, sizes, width),
                None => width,
            };
            let candidates = srcset_candidates(srcset, None, source_size);
            if let Some(source) = self.pick_image_candidate(&candidates, dpr) {
                return Some(source);
            }
        }
        None
    }

    /// Demand matching `@font-face` entries for `document.fonts.load`.
    pub fn demand_font_faces(
        &mut self,
        families: &[String],
        italic: bool,
        weight: u16,
        text: &str,
    ) {
        if text.is_empty() || self.pending_font_faces.is_empty() {
            return;
        }
        let wanted: Vec<String> = families
            .iter()
            .map(|family| family.trim().to_ascii_lowercase())
            .filter(|family| !family.is_empty())
            .collect();
        if wanted.is_empty() {
            return;
        }
        let mut keys = Vec::new();
        for want in &wanted {
            let family_declared = self.declared_styles(want);
            if family_declared.is_empty() {
                continue;
            }
            for face in &self.pending_font_faces {
                if &face.family_lc != want {
                    continue;
                }
                let matches_style = face_matches_css_selection(
                    &family_declared,
                    italic,
                    weight,
                    face.italic,
                    (face.weight_min, face.weight_max),
                );
                if matches_style && face_covers_text(face.unicode_ranges.as_deref(), text) {
                    keys.push(face.key());
                }
            }
        }
        self.fetch_pending_keys(&keys);
    }

    /// Start pending faces whose families appear in computed styles.
    fn demand_families_in_order(
        &mut self,
        families: &[String],
        style: FontStyle,
        weight: u16,
        text: &str,
        load_all: bool,
    ) {
        #[cfg(test)]
        FONT_DEMANDS.set(FONT_DEMANDS.get() + 1);
        let keys = self.wanted_faces(families, style, weight, text, load_all);
        self.fetch_pending_keys(&keys);
    }

    /// The faces on hold that `text` in these families starts. The families after the first one
    /// that covers the text, or has a face left on hold, only count with `load_all`.
    fn wanted_faces(
        &self,
        families: &[String],
        style: FontStyle,
        weight: u16,
        text: &str,
        load_all: bool,
    ) -> Vec<FaceKey> {
        let mut wanted = Vec::new();
        let mut first = true;
        for family in families {
            let family_lc = family.to_ascii_lowercase();
            let (outcome, keys) =
                self.wanted_faces_of(family, &family_lc, style, weight, text, first);
            wanted.extend(keys);
            if outcome != FamilyDemandOutcome::Absent && !load_all {
                break;
            }
            first = false;
        }
        wanted
    }

    fn wanted_faces_of(
        &self,
        family: &str,
        family_lc: &str,
        style: FontStyle,
        weight: u16,
        text: &str,
        allow_empty: bool,
    ) -> (FamilyDemandOutcome, Vec<FaceKey>) {
        let italic = matches!(style, FontStyle::Italic | FontStyle::Oblique(_));
        let family_declared = self.declared_styles(family_lc);
        let mut keys = Vec::new();
        if !family_declared.is_empty() {
            let mut pending_selected = false;
            for face in &self.pending_font_faces {
                if face.family_lc != family_lc {
                    continue;
                }
                let matches_style = face_matches_css_selection(
                    &family_declared,
                    italic,
                    weight,
                    face.italic,
                    (face.weight_min, face.weight_max),
                );
                if !matches_style {
                    continue;
                }
                pending_selected = true;
                let covers = if text.is_empty() {
                    allow_empty && face.unicode_ranges.is_none()
                } else {
                    face_covers_text(face.unicode_ranges.as_deref(), text)
                };
                if covers {
                    keys.push(face.key());
                }
            }
            if pending_selected {
                return (FamilyDemandOutcome::Pending, keys);
            }
        }
        if self.family_registered(family)
            && self.registered_family_covers(family, weight, style, text)
        {
            return (FamilyDemandOutcome::Covered, keys);
        }
        (FamilyDemandOutcome::Absent, keys)
    }

    fn declared_styles(&self, family_lc: &str) -> Vec<(bool, (u16, u16))> {
        self.declared_font_faces
            .iter()
            .filter(|face| face.family_lc == family_lc)
            .map(|face| (face.italic, (face.weight_min, face.weight_max)))
            .collect()
    }

    fn fetch_pending_keys(&mut self, keys: &[(String, String, u16, u16, u8)]) {
        if keys.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        self.pending_font_faces.retain(|face| {
            if keys.contains(&face.key()) {
                ready.push(face.clone());
                false
            } else {
                true
            }
        });
        for face in ready {
            self.start_pending_font_face_fetch(face);
        }
        self.recheck_font_needs();
    }

    fn family_registered(&self, family: &str) -> bool {
        self.text
            .fonts
            .families_summary()
            .iter()
            .any(|summary| summary.name.eq_ignore_ascii_case(family))
    }

    fn registered_family_covers(
        &self,
        family: &str,
        weight: u16,
        style: FontStyle,
        text: &str,
    ) -> bool {
        if !self.family_registered(family) {
            return false;
        }
        const ABSENT: &str = "__ks_absent_font_family__";
        let weight = f32::from(weight);
        for ch in text
            .chars()
            .filter(|ch| !ch.is_whitespace() && !ch.is_control())
        {
            let Some(id) =
                self.text
                    .fonts
                    .resolve(&[family], GenericFamily::Serif, weight, style, Some(ch))
            else {
                return false;
            };
            let fallback =
                self.text
                    .fonts
                    .resolve(&[ABSENT], GenericFamily::Serif, weight, style, Some(ch));
            if Some(id) == fallback {
                return false;
            }
        }
        true
    }

    /// Whether a previously registered font family became stale.
    pub fn has_pending_font_invalidation(&self) -> bool {
        self.pending_font_invalidation
    }

    /// Lay out the blocks far from the screen that lost their children. Pages break at the lines
    /// of every block, so printing needs them all.
    pub(crate) fn lay_out_freed_blocks(&mut self) {
        self.layout
            .ensure_all_blocks_materialized(&self.dom, &mut self.text);
    }

    /// Lay the page out again with other fonts. A style only depends on them through lengths such
    /// as `ch`, for which the next flush restyles the page if any style ever used one.
    pub fn fonts_upgraded(&mut self) {
        self.pending_font_invalidation = true;
        self.recheck_font_needs();
        self.svg_measurements.clear();
        self.glyph_extents.clear();
        self.text.fonts = crate::resources::fonts::clone_wave_font_registry();
        self.text.release_scratch();
        self.layout.release_scratch();
        self.dom.mark_preserve_damage();
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.svgs.outdate_text();
    }

    /// Lay out again only the text whose computed font-family names one of `names`, or the whole
    /// page if most of it does.
    pub fn font_family_arrived(&mut self, names: &[String]) {
        self.text.fonts = crate::resources::fonts::clone_wave_font_registry();
        let texts = match self.generated_text_falls_back_to(names) {
            true => None,
            false => self.texts_of_family(names),
        };
        let Some(texts) = texts else {
            self.fonts_upgraded();
            return;
        };
        self.pending_font_invalidation = true;
        self.recheck_font_needs();
        self.svg_measurements.clear();
        self.glyph_extents.clear();
        self.text.release_scratch();
        self.svgs.outdate_text();
        for node in texts {
            self.dom.mark_layout_dirty(node);
        }
        self.dom.mark_damage(Damage::LAYOUT | Damage::PAINT);
    }

    /// Whether generated text without a font of its own would use a face of `names`. Such text
    /// has no node to mark, so the whole page is laid out again then.
    fn generated_text_falls_back_to(&self, names: &[String]) -> bool {
        let text: String = self.layout.boxes().synthetic_non_ascii().collect();
        style_resolves_to_any(&self.text.fonts, &BoxStyle::default(), &text, names)
    }

    /// Whether a pseudo-element of `id` names one of the families.
    fn pseudo_names_family(&self, id: NodeId, names: &[String]) -> bool {
        let others = [PseudoElement::FirstLine, PseudoElement::Marker];
        wave_dom::BOX_PSEUDOS
            .into_iter()
            .chain(others)
            .any(|pseudo| {
                let style = self.dom.probe_pseudo_style(id, pseudo);
                style.is_some_and(|cv| computed_names_family(&cv, names))
            })
    }

    /// The nodes to lay out again for a face of `names`. None if a pseudo-element uses it, which
    /// has no node to mark, or if most of the page does.
    fn texts_of_family(&self, names: &[String]) -> Option<Vec<NodeId>> {
        let most = self.dom.node_count() / 2;
        let mut marked = Vec::new();
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            let Some(el) = self.dom.element(id) else {
                continue;
            };
            if !font_demand::shows_text_element(&self.dom, el) {
                continue;
            }
            let mut texts = Vec::new();
            let mut child = self.dom.links(id).and_then(|links| links.first_child());
            while let Some(cid) = child {
                child = self.dom.links(cid).and_then(|links| links.next_sibling);
                if self.dom.is_text_node(cid) {
                    texts.push(cid);
                }
            }
            let mut style = None;
            let matched = self.dom.with_computed_style(id, |cv| {
                if computed_names_family(cv, names) {
                    return true;
                }
                if !texts.is_empty() {
                    style = Some(extract_box_style(cv));
                }
                false
            }) == Some(true);
            if self.pseudo_names_family(id, names) {
                return None;
            }
            if matched {
                marked.push(id);
                marked.extend(texts);
                if marked.len() > most {
                    return None;
                }
            } else if let Some(style) = style {
                for text in texts {
                    let Some(value) = self.dom.text(text) else {
                        continue;
                    };
                    if style_resolves_to_any(&self.text.fonts, &style, value, names) {
                        marked.push(text);
                    }
                }
            }
        }
        Some(marked)
    }

    /// Count of non-Latin text writes observed so far.
    pub fn non_latin_text_writes(&self) -> u32 {
        self.non_latin_text_writes
    }

    /// Count of non-Latin SVG text writes observed so far.
    pub fn svg_non_latin_text_writes(&self) -> u32 {
        self.svg_non_latin_text_writes
    }

    /// Record a non-Latin text write.
    pub fn note_non_latin_text_write(&mut self) {
        self.non_latin_text_writes = self.non_latin_text_writes.wrapping_add(1);
    }

    /// Record a non-Latin SVG text write.
    pub fn note_svg_non_latin_write(&mut self) {
        self.svg_non_latin_text_writes = self.svg_non_latin_text_writes.wrapping_add(1);
    }

    /// Counts generated text as one write when it first wants a kind of lazy face. Layout rebuilds
    /// the same markers over and over, and every counted write costs the page a font probe.
    fn note_generated_text(&mut self) {
        let chars = self.layout.boxes().synthetic_non_ascii();
        let wanted = crate::dom::source_scan::lazy_face_flags(chars);
        if wanted & !self.generated_text_faces == 0 {
            return;
        }
        self.generated_text_faces |= wanted;
        self.note_non_latin_text_write();
    }

    /// Whether in-document text, or text the last layout generated, holds a codepoint in `ranges`.
    /// One probe asks this once per lazy face, so ASCII text must cost it next to nothing.
    pub fn text_uses_codepoints(&mut self, ranges: &[(u32, u32)]) -> bool {
        self.text_uses_codepoint_groups(&[ranges.to_vec()])
            .into_iter()
            .next()
            .unwrap_or(false)
    }

    /// Answer every `ranges` group in one pass over the page's text.
    pub fn text_uses_codepoint_groups(&mut self, groups: &[Vec<(u32, u32)>]) -> Vec<bool> {
        let mut found = vec![false; groups.len()];
        if groups.is_empty() {
            return found;
        }
        let in_ranges = |cp: u32, ranges: &[(u32, u32)]| {
            ranges.iter().any(|&(start, end)| cp >= start && cp <= end)
        };
        let synthetic: Vec<char> = self.layout.boxes().synthetic_non_ascii().collect();
        let ascii_misses: Vec<bool> = groups
            .iter()
            .map(|ranges| ranges.iter().all(|&(start, _)| start > 0x7F))
            .collect();
        let mut pending = Vec::with_capacity(groups.len());
        for (index, ranges) in groups.iter().enumerate() {
            if synthetic.iter().any(|&ch| in_ranges(ch as u32, ranges)) {
                found[index] = true;
            } else {
                pending.push(index);
            }
        }
        if pending.is_empty() {
            return found;
        }
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Text {
                continue;
            }
            let Some(text) = self.dom.text(id) else {
                continue;
            };
            let ascii = text.is_ascii();
            let mut checking: Vec<usize> = pending
                .iter()
                .copied()
                .filter(|&index| !(ascii_misses[index] && ascii))
                .collect();
            if checking.is_empty() {
                continue;
            }
            for ch in text.chars() {
                let cp = ch as u32;
                checking.retain(|&index| {
                    if in_ranges(cp, &groups[index]) {
                        found[index] = true;
                        false
                    } else {
                        true
                    }
                });
                if checking.is_empty() {
                    break;
                }
            }
            pending.retain(|&index| !found[index]);
            if pending.is_empty() {
                break;
            }
        }
        found
    }

    /// Note that `node` changes, comes or goes. In an inline SVG this outdates the snapshot, which
    /// the next flush renews, and some of what was measured.
    pub(crate) fn note_svg_change(&mut self, node: NodeId) {
        let Some(root) = inline_svg_root(&self.dom, node) else {
            return;
        };
        self.svg_measurements.forget(&self.dom, root, node);
        let parent = self.dom.links(node).and_then(|links| links.parent);
        self.svg_changes.extend(parent.into_iter().chain([node]));
    }

    /// Refresh only the outdated inline SVG pictures that this clip can paint or that another
    /// element can reference by id. The rest stay outdated for a later frame or full resolve.
    pub(crate) fn refresh_svgs_in_clip(&mut self, clip: PhysicalRect) -> bool {
        let outdated = self.svgs.outdated_roots();
        if outdated.is_empty() {
            return false;
        }
        const MARGIN: f32 = 64.0;
        let clip = PhysicalRect {
            x: clip.x - MARGIN,
            y: clip.y - MARGIN,
            width: clip.width + 2.0 * MARGIN,
            height: clip.height + 2.0 * MARGIN,
        };
        let dom = &self.dom;
        let scroll = self.layout.scroll();
        let refresh = self.layout.with_view(dom, |view| {
            let mut refresh = Vec::new();
            for root in outdated {
                if !dom.is_in_document(root)
                    || svg_may_be_referenced(dom, root)
                    || svg_box_meets_clip(view, root, &clip, scroll)
                {
                    refresh.push(root);
                }
            }
            refresh
        });
        if refresh.is_empty() {
            return false;
        }
        self.refresh_svg_snapshots(refresh, false).needs_layout
    }

    /// Choosing another id prefix reads the whole document and refreshing a snapshot adds no ids
    /// to it, so all SVGs that cannot take the usual prefix share one choice.
    fn refresh_svg_snapshots(&mut self, nodes: Vec<NodeId>, force: bool) -> SvgChanges {
        let mut document_prefix = None;
        let mut changes = SvgChanges::default();
        for node in nodes {
            match self.refresh_svg_snapshot_inner(node, force, &mut document_prefix) {
                SvgChange::None => {}
                SvgChange::Paint => changes.repainted.push(node),
                SvgChange::Layout => changes.needs_layout = true,
            }
        }
        changes
    }

    fn refresh_svg_snapshot_inner(
        &mut self,
        node: NodeId,
        force: bool,
        document_prefix: &mut Option<String>,
    ) -> SvgChange {
        if !self.is_svg_shown(node) {
            self.svgs.leave(node);
            return SvgChange::None;
        }
        let mut prefix = SYNTHETIC_ID_PREFIX;
        let mut source = serialize_inline_svg(&self.dom, node, prefix);
        if source.has_reserved_id {
            prefix = document_prefix.get_or_insert_with(|| choose_id_prefix(&self.dom));
            source = serialize_inline_svg(&self.dom, node, prefix);
        }
        let had_images = self.svgs.get(node).is_some_and(|svg| svg.has_images());
        let images = match source.text.contains("<image") {
            true => self.images_in_svg(node),
            false => SvgImages::default(),
        };
        let Some(svg) = self.svgs.show(node, source, prefix, &images) else {
            return SvgChange::None;
        };
        if had_images || svg.has_images() {
            self.refresh_svg_image_refs(node);
        }
        let Some(size) = svg.size() else {
            return SvgChange::None;
        };
        let is_resized = self.set_svg_size(node, size);
        if !is_resized && !force {
            self.dom.mark_damage(Damage::PAINT);
            return SvgChange::Paint;
        }
        if is_resized && force {
            // The box takes its size from here and from no style, so the next cascade finds no
            // reason for a new one and would drop this damage.
            self.dom.mark_preserve_damage();
        }
        self.mark_svg_box(node);
        SvgChange::Layout
    }

    /// Whether the inline SVG at `root` can have a box. The sprite sheets of a page are hidden, and
    /// an SVG that borrows from one reads its elements.
    fn is_svg_shown(&self, root: NodeId) -> bool {
        let element = self.dom.element(root);
        let is_svg =
            element.is_some_and(|el| el.ns().is_svg() && &**self.dom.tag_name(el) == "svg");
        let style = self.dom.primary_styles(root);
        is_svg && style.is_some_and(|style| !style.get_box().get_display().is_none())
    }

    /// Give the box of an inline SVG its natural size.
    /// The result says whether that is another one than before.
    fn set_svg_size(&mut self, root: NodeId, size: SvgSnapshot) -> bool {
        let old = self.dom.element(root).and_then(|el| el.replaced());
        if matches!(old, Some(ReplacedData::Svg(old)) if **old == size) {
            return false;
        }
        if let Some(slot) = self.dom.replaced_mut(root) {
            *slot = Some(Box::new(ReplacedData::Svg(Box::new(size))));
        }
        true
    }

    fn mark_svg_box(&mut self, root: NodeId) {
        self.dom.mark_node_dirty(root, false, true);
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Renew only the natural sizes of `roots`, and say whether one changed.
    /// A size costs the same however large the SVG is.
    fn resize_svgs(&mut self, roots: &[NodeId]) -> bool {
        let mut is_resized = false;
        for &root in roots {
            if !self.is_svg_shown(root) {
                continue;
            }
            let source = serialize_root(&self.dom, root);
            let size = source.and_then(|source| natural_size(&source));
            if size.is_some_and(|size| self.set_svg_size(root, size)) {
                self.mark_svg_box(root);
                is_resized = true;
            }
        }
        is_resized
    }

    /// Whether a flush that did without them left pictures of inline SVGs outdated.
    /// No node is dirty for these any more.
    pub(crate) fn has_outdated_svgs(&self) -> bool {
        self.svgs.has_outdated()
    }

    /// Renew the snapshots of the inline SVGs that changed since the last resolve. Lengths in
    /// their attributes can follow the viewport, which makes a new one change any of them.
    fn refresh_changed_svgs(
        &mut self,
        restyled: &[(NodeId, ElementStyles)],
        mutated: &[NodeId],
        style_dirty: &[NodeId],
        update: SvgUpdate,
        all_new_roots: Option<Vec<NodeId>>,
    ) -> SvgChanges {
        self.forget_restyled_svg_elements(restyled);
        let viewport = self.dom.viewport();
        let viewport = (viewport.width, viewport.height);
        let same_viewport = self.svg_viewport.replace(viewport) == Some(viewport);
        if update == SvgUpdate::None {
            // This flush clears the marks of `style_dirty`, while those of `mutated` stay until
            // the next layout.
            if self.dom.has_svg_elements() {
                for &(node, _) in restyled {
                    if self.dom.element(node).is_some_and(|el| el.ns().is_svg())
                        && inline_svg_root(&self.dom, node).is_some()
                    {
                        self.svg_changes.insert(node);
                    }
                }
                let in_svg = |node: &NodeId| inline_svg_root(&self.dom, *node).is_some();
                self.svg_changes
                    .extend(style_dirty.iter().copied().filter(in_svg));
            }
            if let Some(roots) = all_new_roots {
                self.svg_changes.extend(roots);
            }
            return SvgChanges::default();
        }
        let noted = std::mem::take(&mut self.svg_changes).into_iter();
        let noted = noted.filter(|&node| self.dom.is_in_document(node));
        let mutated: Vec<NodeId> = mutated.iter().copied().chain(noted).collect();
        let roots = if let Some(roots) = all_new_roots {
            roots
        } else if !same_viewport {
            self.all_svg_roots()
        } else {
            self.changed_svg_roots(restyled, &mutated, style_dirty)
        };
        let needs_layout = update == SvgUpdate::Size && self.resize_svgs(&roots);
        self.svgs.outdate(roots);
        if update == SvgUpdate::Size {
            return SvgChanges {
                needs_layout,
                ..SvgChanges::default()
            };
        }
        let outdated = self.svgs.take_outdated();
        let changes = self.refresh_svg_snapshots(outdated, false);
        self.svg_images.retain(|_, image| !image.refs.is_empty());
        changes
    }

    fn forget_restyled_svg_elements(&mut self, restyled: &[(NodeId, ElementStyles)]) {
        if self.svg_measurements.is_empty() || !self.dom.has_svg_elements() {
            return;
        }
        for &(node, _) in restyled {
            if let Some(root) = inline_svg_root(&self.dom, node) {
                self.svg_measurements.forget_around(&self.dom, root, node);
            }
        }
    }

    /// Those of `restyled` that make an inline SVG look different. A new font can restyle all of
    /// the page, mostly to equal styles, and pictures with text are made again without this.
    fn redrawn_in_svgs(
        &self,
        restyled: &[(NodeId, ElementStyles)],
    ) -> Vec<(NodeId, ElementStyles)> {
        if !self.dom.has_svg_elements() {
            return Vec::new();
        }
        let is_redrawn = |(node, old): &&(NodeId, ElementStyles)| {
            inline_svg_root(&self.dom, *node).is_some()
                && element_styles(&self.dom, *node).is_none_or(|new| !draws_alike(old, &new))
        };
        restyled.iter().filter(is_redrawn).cloned().collect()
    }

    fn all_svg_roots(&self) -> Vec<NodeId> {
        if !self.dom.has_svg_elements() {
            return Vec::new();
        }
        count_visits(self.dom.node_count());
        self.dom
            .iter_nodes()
            .filter_map(|(id, links)| {
                if links.kind != NodeKind::Element {
                    return None;
                }
                is_inline_svg_root(&self.dom, id).then_some(id)
            })
            .collect()
    }

    /// The inline SVGs around everything that has another style, attribute, text or child list,
    /// and those that borrow such content. What an SVG inherits restyles its own elements.
    fn changed_svg_roots(
        &self,
        restyled: &[(NodeId, ElementStyles)],
        mutated: &[NodeId],
        style_dirty: &[NodeId],
    ) -> Vec<NodeId> {
        if !self.dom.has_svg_elements() {
            return Vec::new();
        }
        let restyled = restyled.iter().map(|&(node, _)| node);
        let changed = restyled.chain(mutated.iter().copied());
        let mut roots: FxHashSet<NodeId> = changed
            .filter_map(|node| inline_svg_root(&self.dom, node))
            .collect();
        if self.svgs.borrows() {
            // The parent of a removed node only counts as style dirty.
            // Nothing else tells that a borrowed shape is gone.
            roots.extend(self.svgs_borrowing(mutated.iter().chain(style_dirty)));
        }
        roots.into_iter().collect()
    }

    fn svgs_borrowing<'a>(&self, changed: impl Iterator<Item = &'a NodeId>) -> Vec<NodeId> {
        let mut around = FxHashSet::default();
        for &node in changed {
            let mut current = Some(node);
            while let Some(id) = current.filter(|&id| around.insert(id)) {
                current = self.dom.links(id).and_then(|links| links.parent);
            }
        }
        self.svgs.borrowing(&self.dom, &around)
    }

    /// Deliver a fetched stylesheet and queue its imports and font faces.
    pub fn deliver_stylesheet(&mut self, node_id: Option<NodeId>, url: &str, css: &str) {
        let mut shadow = None;
        if let Some(node) = node_id {
            let media = self
                .dom
                .attr(node, &local_name!("media"))
                .map(str::to_string);
            self.dom.set_linked_stylesheet_url(node, url);
            self.dom.add_linked_stylesheet(node, css, media.as_deref());
            let index = self.dom.author_stylesheets().count().saturating_sub(1);
            self.loaded_stylesheets.insert(node, index);
            self.loaded_stylesheet_media.insert(node, media);
            self.resource_nodes.insert(node);
            shadow = wave_dom::flat_tree::containing_shadow_root(&self.dom, node);
        } else if let Some(root) = self.import_shadow_roots.remove(url) {
            if self.dom.links(root).is_none() {
                return;
            }
            self.dom.add_shadow_stylesheet(root, css);
            shadow = Some(root);
        } else {
            self.dom.add_author_stylesheet(css);
        }
        self.queue_font_faces_from_document();
        // An imported sheet applies on its own, whatever the state of the one that imports it.
        // So one that is not in use must not bring any.
        if node_id.and_then(|node| self.dom.stylesheet_disabled(node)) != Some(true) {
            self.request_css_imports(url, css, shadow);
        }
        // A local sheet restyles only what its rules match, and the restyle reports the layout,
        // box and counter damage of what changed. Any other sheet sets the full damage itself.
        self.dom.mark_damage(Damage::STYLE | Damage::PAINT);
    }

    /// Deliver decoded image bytes for a node or background URL.
    pub fn deliver_image(&mut self, url: &str, node_id: Option<NodeId>, bytes: &[u8]) {
        self.deliver_image_with_meta(url, node_id, bytes, 0, None);
    }

    /// Deliver image bytes with renderer-mode resource key and dimensions.
    pub fn deliver_image_with_meta(
        &mut self,
        url: &str,
        node_id: Option<NodeId>,
        bytes: &[u8],
        resource_key: u64,
        dims: Option<(u32, u32)>,
    ) {
        let waiting = in_id_order(self.pending_images.remove(url).into_iter().flatten());
        let background = self.pending_background_images.remove(url);
        self.pending_svg_images.remove(url);
        let in_svg = self.svg_images.get(url);
        if in_svg.is_some_and(|image| !image.refs.is_empty()) {
            if !bytes.is_empty() {
                self.deliver_svg_image(url, bytes);
            }
            let svg_only = !background && waiting.is_empty() && node_id.is_none();
            if svg_only {
                return;
            }
        }
        let Some(data) = self.decode_image_data(url, bytes, resource_key, dims) else {
            let mut targets = waiting;
            if let Some(node) = node_id {
                if !targets.contains(&node) {
                    targets.push(node);
                }
            }
            self.mark_image_nodes_failed(url, &targets);
            return;
        };
        let url: Arc<str> = url.into();
        let cost_bytes = match &data {
            CoreImageData::Svg { .. } => bytes.len() * SVG_TREE_FACTOR,
            CoreImageData::Raster { rgba, .. } => rgba.len().max(bytes.len()),
        };
        if self.image_cache.insert(url.clone(), data.clone()).is_some() {
            self.image_costs.remove(&url);
        }
        let cost = IMAGE_ENTRY_BYTES + url.len() + cost_bytes;
        self.image_costs.add(url.clone(), cost);
        if background || node_id.is_none() {
            self.dom
                .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        for node in waiting {
            self.apply_image_to_node(&url, node, data.clone(), resource_key);
        }
        if self.image_costs.total > self.image_costs.sweep_at {
            self.forget_unused_images();
        }
    }

    /// Forget images that no element and no style names. A page that makes a new `data:` URL for
    /// each state would keep all of them otherwise.
    fn forget_unused_images(&mut self) {
        let mut in_styles = Vec::new();
        for (id, _) in self.dom.iter_nodes() {
            if let Some(styles) = element_styles(&self.dom, id) {
                collect_css_image_urls(&styles, &mut in_styles);
            }
        }
        let in_elements = self.image_node_urls.values().map(|url| &**url);
        let used = in_elements.chain(in_styles.iter().map(String::as_str));
        for url in self.image_costs.sweep(&used.collect()) {
            self.opaque_image_urls.remove(&url);
            self.image_cache.remove(&url);
        }
    }

    fn deliver_svg_image(&mut self, url: &str, bytes: &[u8]) {
        let Some(image) = self.svg_images.get_mut(url) else {
            return;
        };
        image.bytes = Some(Arc::new(bytes.to_vec()));
        let mut roots: Vec<NodeId> = image.refs.iter().map(|&(root, _)| root).collect();
        roots.sort_unstable_by_key(|root| root.raw());
        roots.dedup();
        roots.retain(|&root| self.dom.is_in_document(root));
        for &root in &roots {
            self.svgs.evict(root);
        }
        self.refresh_svg_snapshots(roots, true);
    }

    fn decode_image_data(
        &self,
        url: &str,
        bytes: &[u8],
        resource_key: u64,
        dims: Option<(u32, u32)>,
    ) -> Option<CoreImageData> {
        let hash = if bytes.is_empty() && resource_key != 0 {
            resource_key
        } else {
            crate::paint::scene_record::fx_hash_u64(bytes)
        };
        if bytes.is_empty() {
            let (width, height) = dims?;
            return Some(CoreImageData::Raster {
                hash,
                width,
                height,
                natural_width: width,
                natural_height: height,
                rgba: Arc::new(Vec::new()),
            });
        }
        if looks_like_svg(url, bytes) {
            let fragment = url.split_once('#').map(|(_, fragment)| fragment);
            if let Ok(parsed) = crate::svg_snapshot::parse_svg_image_data(bytes, fragment) {
                let viewport = parsed.viewport();
                return Some(CoreImageData::Svg {
                    hash,
                    width: parsed.tree.size().width(),
                    height: parsed.tree.size().height(),
                    tree: parsed.tree,
                    natural_width: parsed.natural_width,
                    natural_height: parsed.natural_height,
                    aspect_ratio: parsed.aspect_ratio,
                    viewport,
                    background: parsed.background,
                    relative: parsed.relative,
                });
            }
        }
        if self.dims_only_images {
            let dimensions = image::ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .ok()
                .and_then(|reader| reader.into_dimensions().ok());
            if let Some((width, height)) = dimensions {
                return Some(CoreImageData::Raster {
                    hash,
                    width,
                    height,
                    natural_width: width,
                    natural_height: height,
                    rgba: Arc::new(bytes.to_vec()),
                });
            }
        }
        let decoded = decode_raster(bytes)?;
        Some(CoreImageData::Raster {
            hash,
            width: decoded.width,
            height: decoded.height,
            natural_width: decoded.natural_width,
            natural_height: decoded.natural_height,
            rgba: Arc::new(decoded.rgba),
        })
    }

    /// Deliver and register a font face for `family`.
    #[cfg(test)]
    pub fn deliver_font(&mut self, family: &str, bytes: Vec<u8>) {
        self.deliver_font_face(family, "", "normal", 400.0, bytes, None);
    }

    fn deliver_font_face(
        &mut self,
        family: &str,
        url: &str,
        style_name: &str,
        weight: f32,
        bytes: Vec<u8>,
        descriptors: Option<FontFaceDescriptors>,
    ) {
        if family.is_empty() {
            return;
        }
        if bytes.is_empty() {
            let family_lc = family.to_ascii_lowercase();
            self.declared_font_faces
                .retain(|face| face.family_lc != family_lc);
            self.recheck_font_needs();
            if self.family_registered(family) {
                self.pending_font_invalidation = true;
            }
            return;
        }
        let before = self.text.fonts.generation();
        let count_before = self.text.fonts.len();
        let ok = crate::resources::fonts::register_delivered_font(
            &mut self.text.fonts,
            family,
            bytes,
            descriptors,
        );
        if ok {
            crate::resources::fonts::note_delivered_author_face(url, family, weight, style_name);
            let named = crate::resources::fonts::with_wave_font_registry(|registry| {
                registry.named_families_since(before)
            });
            if self.stylo_font_metrics_used || count_before < 2 {
                self.fonts_upgraded();
            } else if let Some(names) = named.filter(|names| !names.is_empty()) {
                self.font_family_arrived(&names);
            } else {
                self.fonts_upgraded();
            }
        }
    }

    fn apply_delivery(&mut self, delivery: Delivery) {
        match delivery.kind {
            "Stylesheet" => {
                let pending = delivery.node_id.and_then(|node| {
                    let matches = self
                        .pending_link_stylesheets
                        .get(&node)
                        .is_some_and(|(url, _)| url == &delivery.url);
                    if matches {
                        self.pending_link_stylesheets.remove(&node)
                    } else {
                        None
                    }
                });
                if let Some(node) = delivery.node_id {
                    if !self.link_accepts_stylesheet(node, &delivery.url) {
                        if pending.is_some_and(|(_, critical)| critical) {
                            self.pending_critical_resources =
                                self.pending_critical_resources.saturating_sub(1);
                        }
                        return;
                    }
                }
                if pending.is_some_and(|(_, critical)| critical) {
                    self.pending_critical_resources =
                        self.pending_critical_resources.saturating_sub(1);
                }
                let css = String::from_utf8_lossy(&delivery.bytes);
                self.deliver_stylesheet(delivery.node_id, &delivery.url, &css);
            }
            "Image" => {
                if delivery.failed {
                    self.fail_image_delivery(&delivery.url, delivery.node_id);
                } else {
                    self.deliver_image_with_meta(
                        &delivery.url,
                        delivery.node_id,
                        &delivery.bytes,
                        delivery.resource_key,
                        delivery.dims,
                    );
                }
            }
            "Font" => {
                let family = delivery.font_family.unwrap_or_default();
                let descriptors = delivery.font_descriptors;
                let style_name = descriptors
                    .as_ref()
                    .and_then(|desc| desc.style)
                    .map(|style| match style {
                        FontStyle::Italic => "italic",
                        FontStyle::Oblique(_) => "oblique",
                        FontStyle::Normal => "normal",
                    })
                    .unwrap_or("normal");
                let weight = descriptors
                    .as_ref()
                    .and_then(|desc| desc.weight_min)
                    .unwrap_or(400.0);
                self.deliver_font_face(
                    &family,
                    &delivery.url,
                    style_name,
                    weight,
                    delivery.bytes,
                    descriptors,
                );
            }
            _ => {}
        }
    }

    fn start_pending_font_face_fetch(&mut self, face: PendingFontFace) {
        let descriptors = face.descriptors();
        self.fetch_resource(
            face.url.clone(),
            "Font",
            face.node_id,
            Some((face.family.clone(), descriptors)),
        );
    }

    fn fetch_resource(
        &mut self,
        url: String,
        kind: &'static str,
        node_id: Option<NodeId>,
        font: Option<(String, FontFaceDescriptors)>,
    ) {
        let Some(provider) = self.net_provider.as_ref().cloned() else {
            return;
        };
        let Ok(parsed) = Url::parse(&url) else {
            return;
        };
        let mut request = Request::get(parsed);
        let cors =
            node_id.is_some_and(|node| self.dom.attr(node, &local_name!("crossorigin")).is_some());
        let content_type = match kind {
            "Stylesheet" => stylesheet_content_type(cors),
            "Image" => "image/*".to_string(),
            "Font" => "font/*".to_string(),
            _ => "application/octet-stream".to_string(),
        };
        request.content_type = Some(content_type);
        if kind == "Stylesheet" {
            request.headers.insert("accept", "text/css,*/*;q=0.1");
        }
        let (font_family, font_descriptors) = match font {
            Some((family, descriptors)) => (Some(family), Some(descriptors)),
            None => (None, None),
        };
        let handler = Box::new(DeliveryHandler {
            provider,
            pending_redraw: self.pending_redraw.clone(),
            kind,
            node_id,
            font_family,
            font_descriptors,
        });
        #[cfg(test)]
        record_fetch(&url, kind);
        if let Some(provider) = self.net_provider.as_ref() {
            provider.fetch(0, request, handler);
        }
    }

    /// Request the resources of one element that a streaming parse just added.
    fn scan_parsed_element(&mut self, node: NodeId) {
        if !self.dom.is_in_document(node) {
            return;
        }
        let Some(el) = self.dom.element(node) else {
            return;
        };
        let html = el.ns().is_html();
        let svg = el.ns().is_svg();
        let name = self.dom.tag_name(el).clone();
        if html {
            match &*name {
                "base" => self.dom.refresh_base_url(),
                "meta" => self.dom.note_inserted_meta(node),
                "link" => self.scan_link_node(node),
                "img" => self.scan_img_node(node),
                _ => {}
            }
        } else if svg && &*name == "image" {
            let Some(root) = inline_svg_root(&self.dom, node) else {
                return;
            };
            if !is_inline_svg_root(&self.dom, root) {
                return;
            }
            let href = self
                .dom
                .attr(node, &local_name!("href"))
                .or_else(|| {
                    self.dom
                        .attr_ns(node, NamespaceId::XLink, &local_name!("href"))
                })
                .map(str::to_string);
            if let Some(href) = href {
                self.request_svg_image_url(root, &href);
            }
        }
    }

    /// Scan initial link, image, and inline SVG nodes and queue their resources.
    pub fn scan_initial_resources(&mut self) {
        self.dom.refresh_base_url();
        self.dom.apply_initial_default_style(None);
        let nodes = self.dom.iter_nodes().map(|(id, _)| id);
        let nodes: Vec<NodeId> = nodes.filter(|&id| may_load(&self.dom, id)).collect();
        count_visits(nodes.len());
        for node in nodes {
            if !self.dom.is_in_document(node) {
                continue;
            }
            let Some(element) = self.dom.element(node) else {
                continue;
            };
            if element.ns().is_html() && &**self.dom.tag_name(element) == "link" {
                self.scan_link_node(node);
            } else if element.ns().is_html() && &**self.dom.tag_name(element) == "img" {
                self.scan_img_node(node);
            } else if element.ns().is_svg()
                && &**self.dom.tag_name(element) == "svg"
                && is_inline_svg_root(&self.dom, node)
            {
                self.request_svg_images(node);
            }
        }
        self.queue_font_faces_from_document();
        self.last_font_face_style_epoch = self.dom.style_text_epoch();
    }

    fn link_wants_stylesheet(&self, node: NodeId) -> bool {
        let Some(el) = self.dom.element(node) else {
            return false;
        };
        if !(el.ns().is_html() && &**self.dom.tag_name(el) == "link") {
            return false;
        }
        if !self.dom.is_in_document(node) {
            return false;
        }
        if self.dom.attr(node, &local_name!("disabled")).is_some() {
            return false;
        }
        self.dom.attr(node, &local_name!("rel")).is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
        })
    }

    /// Whether the page waits for the sheet of a link before it shows anything. It does not wait
    /// for a sheet that it does not use.
    fn is_critical_link(&mut self, node: NodeId) -> bool {
        self.link_media_matches(node) && !self.dom.starts_disabled(node)
    }

    fn link_media_matches(&self, node: NodeId) -> bool {
        self.dom
            .media_matches(self.dom.attr(node, &local_name!("media")))
    }

    fn link_accepts_stylesheet(&self, node: NodeId, url: &str) -> bool {
        if !self.link_wants_stylesheet(node) {
            return false;
        }
        self.dom.linked_stylesheet_url(node) == Some(url)
    }

    fn reconcile_link_stylesheets(&mut self) {
        let nodes: Vec<NodeId> = self.loaded_stylesheets.keys().copied().collect();
        for node in nodes {
            let valid = self.link_wants_stylesheet(node)
                && self.dom.attr(node, &local_name!("href")).is_some();
            if valid {
                continue;
            }
            self.clear_loaded_link(node);
        }
    }

    fn clear_loaded_link(&mut self, node: NodeId) {
        self.loaded_stylesheets.remove(&node);
        self.loaded_stylesheet_media.remove(&node);
        self.dom.remove_stylesheet_for_node(node);
    }

    fn take_pending_link(&mut self, node: NodeId) {
        if let Some((_, critical)) = self.pending_link_stylesheets.remove(&node) {
            if critical {
                self.pending_critical_resources = self.pending_critical_resources.saturating_sub(1);
            }
        }
    }

    /// Remove resource state for a subtree leaving the document tree.
    pub fn on_subtree_detached(&mut self, root: NodeId) {
        self.cleanup_detached_resources(root, true);
    }

    fn cleanup_detached_resources(&mut self, root: NodeId, include_root: bool) {
        self.note_svg_change(root);
        let has_nodes = !self.resource_nodes.is_empty()
            || self.svgs.keys().next().is_some()
            || !self.svg_measurements.is_empty();
        if has_nodes {
            let mut stack = Vec::new();
            if include_root {
                stack.push(root);
            } else {
                self.push_detached_children(root, &mut stack);
            }
            while let Some(node) = stack.pop() {
                #[cfg(test)]
                DETACH_VISITS.set(DETACH_VISITS.get() + 1);
                self.push_detached_children(node, &mut stack);
                if self.resource_nodes.remove(&node) {
                    self.detach_resource_node(node);
                }
                self.svgs.leave(node);
                self.svg_measurements.drop_svg(node);
            }
        }
        for image in self.svg_images.values_mut() {
            if image.refs.is_empty() {
                continue;
            }
            let dom = &self.dom;
            image
                .refs
                .retain(|(r, _)| !dom.is_descendant_of(*r, root, include_root));
        }
    }

    /// Push the light children, shadow root and template contents of `id`, which are the
    /// descendants that `is_descendant_of` counts under it.
    fn push_detached_children(&self, id: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.dom.links(id).and_then(|links| links.first_child());
        while let Some(cid) = child {
            stack.push(cid);
            child = self.dom.links(cid).and_then(|links| links.next_sibling);
        }
        stack.extend(self.dom.attached_shadow_root_id(id));
        stack.extend(self.dom.template_contents(id));
    }

    /// Drop every node-keyed resource entry of `node`, which left the document tree.
    fn detach_resource_node(&mut self, node: NodeId) {
        self.take_pending_link(node);
        if self.loaded_stylesheets.contains_key(&node)
            || self.loaded_stylesheet_media.contains_key(&node)
        {
            self.clear_loaded_link(node);
        }
        self.deferred_lazy_images.remove(&node);
        self.remove_pending_image_node(node);
        self.images.remove(&node);
        self.image_node_urls.remove(&node);
        self.image_densities.remove(&node);
        self.canvas_images.remove(&node);
        self.filter_reaches.remove(&node);
        self.iframe_images.remove(&node);
    }

    /// Scan link, image, SVG, and text nodes in a subtree that just entered the document.
    pub fn scan_inserted_subtree(&mut self, root: NodeId) {
        self.note_svg_change(root);
        if !self.dom.is_in_document(root) {
            return;
        }
        let root_in_svg = self.has_svg_ancestor(root);
        let mut stack = vec![(root, root_in_svg)];
        let mut saw_style = false;
        let mut saw_non_latin = false;
        let mut saw_svg_non_latin = false;
        while let Some((id, ancestor_svg)) = stack.pop() {
            let children = self.child_nodes(id);
            let tag = self.dom.element(id).map(|el| {
                (
                    el.ns().is_html(),
                    el.ns().is_svg(),
                    self.dom.tag_name(el).clone(),
                )
            });
            let in_svg = ancestor_svg || tag.as_ref().is_some_and(|(_, svg, _)| *svg);
            if self
                .dom
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Text)
                && self
                    .dom
                    .text(id)
                    .is_some_and(|text| contains_non_latin(text))
            {
                saw_non_latin = true;
                saw_svg_non_latin |= in_svg;
            }
            if let Some((html, svg, name)) = tag {
                if html && &*name == "link" {
                    self.scan_link_node(id);
                } else if html && &*name == "img" {
                    self.scan_img_node(id);
                } else if html && &*name == "source" {
                    self.reload_picture_for_source(id);
                } else if html && &*name == "meta" {
                    self.dom.note_inserted_meta(id);
                } else if html && &*name == "style" {
                    saw_style = true;
                } else if svg && &*name == "svg" && is_inline_svg_root(&self.dom, id) {
                    self.svg_changes.insert(id);
                    self.request_svg_images(id);
                }
            }
            stack.extend(children.into_iter().rev().map(|child| (child, in_svg)));
        }
        if saw_non_latin {
            self.note_non_latin_text_write();
        }
        if saw_svg_non_latin {
            self.note_svg_non_latin_write();
        }
        if saw_style {
            self.last_font_face_style_epoch = self.dom.style_text_epoch();
            self.queue_font_faces_from_document();
        }
    }

    fn has_svg_ancestor(&self, node: NodeId) -> bool {
        let mut current = self.dom.links(node).and_then(|links| links.parent);
        while let Some(id) = current {
            if self.dom.element(id).is_some_and(|el| el.ns().is_svg()) {
                return true;
            }
            current = self.dom.links(id).and_then(|links| links.parent);
        }
        false
    }

    fn note_non_latin_text_if_needed(&mut self, node: NodeId, text: &str) {
        if !contains_non_latin(text) {
            return;
        }
        if !self
            .dom
            .links(node)
            .is_some_and(|links| links.kind == NodeKind::Text)
            || !self.dom.is_in_document(node)
        {
            return;
        }
        self.note_non_latin_text_write();
        if self.has_svg_ancestor(node) {
            self.note_svg_non_latin_write();
        }
    }

    fn child_nodes(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut child = self.dom.links(id).and_then(|links| links.first_child());
        while let Some(cid) = child {
            out.push(cid);
            child = self.dom.links(cid).and_then(|links| links.next_sibling);
        }
        out
    }

    pub(crate) fn refresh_link_attributes(&mut self, node: NodeId) {
        let Some(el) = self.dom.element(node) else {
            return;
        };
        if !(el.ns().is_html() && &**self.dom.tag_name(el) == "link") {
            return;
        }
        if !self.link_wants_stylesheet(node) {
            self.take_pending_link(node);
            self.clear_loaded_link(node);
            return;
        }
        let Some(href) = self
            .dom
            .attr(node, &local_name!("href"))
            .map(str::to_string)
        else {
            self.take_pending_link(node);
            self.clear_loaded_link(node);
            return;
        };
        let Some(resolved) = self.resolve_url(&href) else {
            self.take_pending_link(node);
            self.clear_loaded_link(node);
            return;
        };
        let media = self
            .dom
            .attr(node, &local_name!("media"))
            .map(str::to_string);
        if self.loaded_stylesheets.contains_key(&node) {
            if self.dom.linked_stylesheet_url(node) == Some(resolved.as_str())
                && self.refresh_loaded_link_media(node, media)
            {
                return;
            }
            self.clear_loaded_link(node);
        }
        let critical = self.is_critical_link(node);
        if let Some((pending_url, pending_critical)) = self.pending_link_stylesheets.get_mut(&node)
        {
            if pending_url.as_str() == resolved.as_str() {
                if *pending_critical != critical {
                    *pending_critical = critical;
                    if critical {
                        self.pending_critical_resources += 1;
                    } else {
                        self.pending_critical_resources =
                            self.pending_critical_resources.saturating_sub(1);
                    }
                }
                return;
            }
        }
        self.take_pending_link(node);
        self.request_stylesheet(Some(node), &href);
    }

    /// Returns whether the link's sheet has `media` now. The text of a loaded sheet is not kept,
    /// so when the cascade no longer has the sheet the caller must request it again.
    fn refresh_loaded_link_media(&mut self, node: NodeId, media: Option<String>) -> bool {
        if self.loaded_stylesheet_media.get(&node) == Some(&media) {
            return true;
        }
        if !self.dom.set_linked_stylesheet_media(node, media.as_deref()) {
            return false;
        }
        self.loaded_stylesheet_media.insert(node, media);
        self.resource_nodes.insert(node);
        true
    }

    /// Request the images that new styles name. Returns whether a list marker or a `content`
    /// image gained its size: that changes boxes, so it has to happen here, between the cascade
    /// and layout.
    #[allow(clippy::drop_non_drop)]
    fn discover_css_images(&mut self, restyled: &[(NodeId, ElementStyles)], all_new: bool) -> bool {
        let mut urls = Vec::new();
        let mut content_urls = Vec::new();
        // Elements that share a style share its images, and most styles name none. One look per
        // style says so, instead of walking the images of every element that has it.
        let mut bare: FxHashSet<*const ComputedValues> = FxHashSet::default();
        let mut visit = |id: NodeId, old_all: &ElementStyles| {
            let Some(wrapper) = self.dom.stylo_data(id) else {
                return;
            };
            let data = wrapper.borrow();
            let styles = &data.styles;
            let no_pseudos = old_all.pseudos.is_empty() && styles.pseudos.is_empty();
            let same_images = no_pseudos
                && old_all
                    .get_primary()
                    .zip(styles.get_primary())
                    .is_some_and(|(old, new)| {
                        std::ptr::eq(old.get_background(), new.get_background())
                            && std::ptr::eq(old.get_border(), new.get_border())
                            && std::ptr::eq(old.get_svg(), new.get_svg())
                            && std::ptr::eq(old.get_list(), new.get_list())
                            && std::ptr::eq(old.get_counters(), new.get_counters())
                            && (std::ptr::eq(old.get_box(), new.get_box())
                                || !new.get_box().display.is_list_item())
                    });
            if same_images {
                drop(data);
                return;
            }
            if let Some(primary) = styles.get_primary() {
                let key: *const ComputedValues = &**primary;
                if !bare.contains(&key) {
                    let before = urls.len() + content_urls.len();
                    collect_background_urls(primary, &mut urls);
                    collect_content_urls(primary, &mut content_urls);
                    push_marker_image_url(primary, &mut urls, &mut self.marker_image_urls);
                    if urls.len() + content_urls.len() == before {
                        bare.insert(key);
                    }
                }
            }
            if !no_pseudos {
                for pseudo in BOX_PSEUDOS {
                    let Some(style) = styles.pseudos.get(&pseudo) else {
                        continue;
                    };
                    collect_background_urls(style, &mut urls);
                    collect_content_urls(style, &mut content_urls);
                }
            }
            drop(data);
        };
        if all_new {
            // Every element got its first style in this pass, and the list holds none of them.
            let empty = ElementStyles::default();
            for (id, links) in self.dom.iter_nodes() {
                if links.kind == NodeKind::Element {
                    visit(id, &empty);
                }
            }
        } else {
            for (id, old_all) in restyled {
                visit(*id, old_all);
            }
        }
        drop(visit);
        for url in content_urls {
            self.request_image_url(&url);
            self.content_image_urls.insert(url);
        }
        for url in urls {
            self.request_image_url(&url);
        }
        // An image can arrive long after the style that names it, and restyles nothing then.
        // Pages have few marker and content images, so asking for each costs less than a mark.
        let mut images_changed = false;
        for url in &self.content_image_urls {
            if let Some(image) = self.image_cache.get(url.as_str()) {
                images_changed |= self.dom.set_content_image_size(url, image.natural_size());
            }
        }
        for url in &self.marker_image_urls {
            if let Some(image) = self.image_cache.get(url.as_str()) {
                images_changed |= self.dom.set_marker_image_size(url, image.natural_size());
            }
        }
        images_changed
    }

    fn scan_link_node(&mut self, node: NodeId) {
        let rel = self.dom.attr(node, &local_name!("rel")).unwrap_or("");
        let is_stylesheet = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("stylesheet"));
        if !is_stylesheet {
            return;
        }
        let Some(href) = self
            .dom
            .attr(node, &local_name!("href"))
            .map(str::to_string)
        else {
            return;
        };
        self.request_stylesheet(Some(node), &href);
    }

    fn scan_img_node(&mut self, node: NodeId) {
        self.load_image_for_node(node);
    }

    fn resolve_url(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(url) = Url::parse(trimmed) {
            return Some(url.to_string());
        }
        let base = self.dom.base_url();
        base.join(trimmed).ok().map(|url| url.to_string())
    }

    /// Fetch what a sheet imports. The rules of a sheet in a shadow tree stay in that tree.
    fn request_css_imports(&mut self, sheet_url: &str, css: &str, shadow: Option<NodeId>) {
        let imports = extract_css_import_urls(css);
        if imports.is_empty() {
            return;
        }
        let base = Url::parse(sheet_url).ok();
        for import in imports {
            let resolved = base
                .as_ref()
                .and_then(|base| base.join(&import).ok())
                .map(|url| url.to_string())
                .or_else(|| self.resolve_url(&import));
            let Some(resolved) = resolved else {
                continue;
            };
            if self.requested_stylesheets.insert(resolved.clone()) {
                if let Some(shadow) = shadow {
                    self.import_shadow_roots.insert(resolved.clone(), shadow);
                }
                self.fetch_resource(resolved, "Stylesheet", None, None);
            }
        }
    }

    fn queue_font_faces_from_document(&mut self) {
        let rules = self.dom.collect_font_face_rules();
        if rules.is_empty() {
            return;
        }
        let guard = self.dom.shared_lock().read();
        let mut faces = Vec::new();
        for rule in &rules {
            let font_face = rule.read_with(&guard);
            if let Some(face) = pending_font_face_from_descriptors(&font_face.descriptors) {
                faces.push(face);
            }
        }
        drop(guard);
        self.add_font_faces(faces);
    }

    fn queue_owner_font_faces(&mut self, owner: NodeId) {
        let mut faces = Vec::new();
        self.dom.for_each_owner_font_face(owner, |descriptors| {
            if let Some(face) = pending_font_face_from_descriptors(descriptors) {
                faces.push(face);
            }
        });
        self.add_font_faces(faces);
    }

    fn add_font_faces(&mut self, faces: Vec<PendingFontFace>) {
        let mut has_new = false;
        for face in faces {
            let key = face.key();
            if self.seen_font_faces.insert(key.clone()) {
                self.pending_font_faces.push(face.clone());
                self.declared_font_faces.push(face);
                has_new = true;
                continue;
            }
            has_new |= merge_face_ranges(&mut self.pending_font_faces, &key, &face.unicode_ranges);
            merge_face_ranges(&mut self.declared_font_faces, &key, &face.unicode_ranges);
        }
        if has_new {
            self.recheck_font_needs();
        }
    }

    fn set_image_placeholder(&mut self, node: NodeId, url: Arc<str>) {
        let state = ImageResourceState {
            src: url,
            natural_width: 0.0,
            natural_height: 0.0,
            loaded: false,
            dims_only: self.dims_only_images,
            request_id: 0,
            failed: false,
        };
        if let Some(slot) = self.dom.replaced_mut(node) {
            *slot = Some(Box::new(ReplacedData::Image(state)));
        }
        self.dom.mark_node_dirty(node, false, true);
        self.dom.mark_damage(Damage::LAYOUT | Damage::PAINT);
    }

    fn apply_image_to_node(
        &mut self,
        url: &Arc<str>,
        node: NodeId,
        data: CoreImageData,
        resource_key: u64,
    ) {
        self.image_node_urls.insert(node, url.clone());
        self.resource_nodes.insert(node);
        let density = self.image_density(node);
        let (natural_w, natural_h) = match &data {
            CoreImageData::Raster {
                natural_width,
                natural_height,
                ..
            } => (*natural_width as f32, *natural_height as f32),
            CoreImageData::Svg { width, height, .. } => {
                (width.round().max(0.0), height.round().max(0.0))
            }
        };
        let svg_snapshot = match &data {
            CoreImageData::Svg {
                natural_width,
                natural_height,
                aspect_ratio,
                ..
            } => Some(SvgSnapshot {
                natural_width: natural_width.map(|width| per_css_px(width, density)),
                natural_height: natural_height.map(|height| per_css_px(height, density)),
                aspect_ratio: *aspect_ratio,
            }),
            CoreImageData::Raster { .. } => None,
        };
        self.images.insert(node, data);
        if let Some(snapshot) = svg_snapshot {
            if let Some(slot) = self.dom.replaced_mut(node) {
                *slot = Some(Box::new(ReplacedData::Svg(Box::new(snapshot))));
            }
        } else {
            let state = ImageResourceState {
                src: url.clone(),
                natural_width: per_css_px(natural_w, density),
                natural_height: per_css_px(natural_h, density),
                loaded: true,
                dims_only: self.dims_only_images,
                request_id: resource_key as u32,
                failed: false,
            };
            if let Some(slot) = self.dom.replaced_mut(node) {
                *slot = Some(Box::new(ReplacedData::Image(state)));
            }
        }
        self.replaced_layout_dirty = true;
        self.dom.mark_node_dirty(node, false, true);
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    fn fail_image_delivery(&mut self, url: &str, node_id: Option<NodeId>) {
        let mut targets = in_id_order(self.pending_images.remove(url).into_iter().flatten());
        self.pending_background_images.remove(url);
        self.pending_svg_images.remove(url);
        if let Some(node) = node_id {
            if !targets.contains(&node) {
                targets.push(node);
            }
        }
        self.mark_image_nodes_failed(url, &targets);
    }

    fn mark_image_nodes_failed(&mut self, url: &str, targets: &[NodeId]) {
        for &node in targets {
            let known = self.image_node_urls.get(&node);
            let Some(known) = known.filter(|known| ***known == *url).cloned() else {
                continue;
            };
            let is_img = self
                .dom
                .element(node)
                .is_some_and(|el| el.ns().is_html() && &**self.dom.tag_name(el) == "img");
            if !is_img {
                continue;
            }
            let state = ImageResourceState {
                src: known,
                natural_width: 0.0,
                natural_height: 0.0,
                loaded: false,
                dims_only: self.dims_only_images,
                request_id: 0,
                failed: true,
            };
            if let Some(slot) = self.dom.replaced_mut(node) {
                *slot = Some(Box::new(ReplacedData::Image(state)));
            }
            self.replaced_layout_dirty = true;
            self.dom.mark_node_dirty(node, false, true);
            self.dom
                .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
    }

    /// Paint the current layout into `scene`, clipping to `clip`.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn paint_into_recording_scene(
        &mut self,
        scene: &mut RecordingScene,
        clip: PhysicalRect,
        omit_bg: bool,
    ) {
        let mut cache = self.plan_style_cache.take().unwrap_or_default();
        self.paint_with(scene, clip, omit_bg, false, Some(&mut cache));
        self.plan_style_cache = Some(cache);
    }

    /// Paint what the viewport shows in `clip` to the same place of `scene`, and nothing around it.
    pub(crate) fn paint_page_part(
        &mut self,
        scene: &mut RecordingScene,
        clip: PhysicalRect,
        cache: Option<&mut wave_paint::stacking::PlanStyleCache>,
    ) {
        use anyrender::PaintScene as _;

        let (left, top) = (f64::from(clip.x), f64::from(clip.y));
        let (right, bottom) = (left + f64::from(clip.width), top + f64::from(clip.height));
        let shape = kurbo::Rect::new(left, top, right, bottom);
        scene.push_clip_layer(peniko::Fill::NonZero, kurbo::Affine::IDENTITY, &shape);
        self.paint_page(scene, clip, cache);
        scene.pop_layer();
    }

    /// Paint a page that shows only the rows in `clip`, without the lines just outside them.
    pub(crate) fn paint_page(
        &mut self,
        scene: &mut RecordingScene,
        clip: PhysicalRect,
        cache: Option<&mut wave_paint::stacking::PlanStyleCache>,
    ) {
        self.paint_with(scene, clip, true, true, cache);
    }

    fn paint_with(
        &mut self,
        scene: &mut RecordingScene,
        clip: PhysicalRect,
        omit_bg: bool,
        is_page_part: bool,
        mut cache: Option<&mut wave_paint::stacking::PlanStyleCache>,
    ) {
        self.layout.shape_visible_fields(&self.dom, &mut self.text);
        if let Some(cache) = cache.as_deref_mut().filter(|_| !is_page_part) {
            let stale = self.layout.take_paint_stale();
            let provider = WaveResourceProvider { doc: self };
            let styles = wave_paint::box_styles::BoxStyles::new(&self.dom, Some(&provider));
            let view = LayoutView::for_paint(self.layout.fragments());
            cache.repair(view, Some(styles), stale);
        }
        let viewport = self.dom.viewport();
        let view = self.layout.view();
        let root_scroll = view
            .root_piece()
            .map_or(PhysicalPoint::default(), |root| view.scroll_offset(root));
        scene.set_viewport(
            to_u32(viewport.width),
            to_u32(viewport.height),
            to_u32(root_scroll.x),
            to_u32(root_scroll.y),
        );
        let mut builder = std::mem::take(&mut self.paint);
        builder.set_omit_background(omit_bg);
        {
            let provider = WaveResourceProvider { doc: self };
            let mut sink = if is_page_part {
                WaveRecordingSink::for_page_part(scene, self, clip)
            } else {
                WaveRecordingSink::for_frame(scene, self, clip)
            };
            match cache {
                Some(cache) => {
                    builder.paint_document_with_resources_cached(
                        &self.dom,
                        self.layout.fragments(),
                        self.layout.scroll(),
                        clip,
                        &mut sink,
                        Some(&provider),
                        cache,
                    );
                }
                None => {
                    builder.paint_document_with_resources(
                        &self.dom,
                        self.layout.fragments(),
                        self.layout.scroll(),
                        clip,
                        &mut sink,
                        Some(&provider),
                    );
                }
            }
        }
        self.paint = builder;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FamilyDemandOutcome {
    Absent,
    Pending,
    Covered,
}

/// Named families in order, style, weight, and whether to load all of the families rather than
/// stop at the first that a pending or registered face provides.
type FontDemand = (Vec<String>, FontStyle, u16, bool);

/// Family, address, weights and style of a declared face, which `PendingFontFace::key` returns.
/// Faces that only differ in their characters share one.
type FaceKey = (String, String, u16, u16, u8);

// A layout costs as much for one restyled element as for the whole page, so tests count the
// passes to show which changes do without.
#[cfg(test)]
thread_local! {
    pub(crate) static LAYOUT_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BOX_STYLE_COMPARISONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    // Detach visits removed nodes; tests count them to bound work against page resources.
    pub(crate) static DETACH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// A flush looks at nodes in several steps, and any that looks at all of them makes one new color
// cost as much as the page is long.
#[cfg(test)]
thread_local! {
    pub(crate) static FLUSH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(crate) fn count_visits(nodes: usize) {
    #[cfg(test)]
    FLUSH_VISITS.set(FLUSH_VISITS.get() + nodes);
    let _ = nodes;
}

// Every demand reads its whole text, so tests count them to bound the work that a long page
// makes of one font.
#[cfg(test)]
thread_local! {
    pub(crate) static FONT_DEMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static FONT_TEXT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The filter reach of styles, skipping the check for the many styles that carry no filter.
fn styles_filter_reach(styles: &ElementStyles) -> f64 {
    let Some(primary) = styles.get_primary() else {
        return 0.0;
    };
    let effects = primary.get_effects();
    let plain = effects.filter.0.is_empty()
        && effects.backdrop_filter.0.is_empty()
        && styles.pseudos.is_empty();
    if plain {
        return 0.0;
    }
    filter_reach(styles)
}

/// Whether an SVG root or anything inside it can be referenced from outside by id.
fn svg_may_be_referenced(dom: &Document, root: NodeId) -> bool {
    const TAGS: [&str; 9] = [
        "defs",
        "filter",
        "clipPath",
        "mask",
        "linearGradient",
        "radialGradient",
        "pattern",
        "symbol",
        "marker",
    ];
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(el) = dom.element(id) {
            let name = &**dom.tag_name(el);
            if TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag)) {
                return true;
            }
        }
        let mut child = dom.links(id).and_then(|links| links.first_child());
        while let Some(id) = child {
            stack.push(id);
            child = dom.links(id).and_then(|links| links.next_sibling);
        }
    }
    false
}

/// Whether the client box of an SVG root meets the clip, or there is no box to test.
fn svg_box_meets_clip(
    view: LayoutView<'_>,
    root: NodeId,
    clip: &PhysicalRect,
    scroll: &ScrollState,
) -> bool {
    let Some(rect) = view.bounding_client_rect(root, scroll) else {
        return true;
    };
    rect.x <= clip.x + clip.width
        && rect.x + rect.width >= clip.x
        && rect.y <= clip.y + clip.height
        && rect.y + rect.height >= clip.y
}

/// The images that the styles of an element and its pseudo-elements name.
/// The page loads these, and keeps them for as long as a style names them.
fn collect_css_image_urls(styles: &ElementStyles, urls: &mut Vec<String>) {
    if let Some(primary) = styles.get_primary() {
        collect_background_urls(primary, urls);
        if let Some(url) = marker_image_url(primary) {
            urls.push(url.to_string());
        }
    }
    if !styles.pseudos.is_empty() {
        for pseudo in BOX_PSEUDOS {
            if let Some(style) = styles.pseudos.get(&pseudo) {
                collect_background_urls(style, urls);
            }
        }
    }
    collect_element_content_urls(styles, urls);
}

/// The `content: url()` images of an element and its pseudo-elements.
fn collect_element_content_urls(styles: &ElementStyles, urls: &mut Vec<String>) {
    if let Some(primary) = styles.get_primary() {
        collect_content_urls(primary, urls);
    }
    if styles.pseudos.is_empty() {
        return;
    }
    for pseudo in BOX_PSEUDOS {
        if let Some(style) = styles.pseudos.get(&pseudo) {
            collect_content_urls(style, urls);
        }
    }
}

fn collect_content_urls(styles: &ComputedValues, urls: &mut Vec<String>) {
    let style::values::computed::Content::Items(items) = styles.get_content() else {
        return;
    };
    let end = items.alt_start.min(items.items.len());
    for item in &items.items[..end] {
        let style::values::computed::ContentItem::Image(image) = item else {
            continue;
        };
        let style::values::generics::image::GenericImage::Url(url) = image else {
            continue;
        };
        let Some(parsed) = url.url() else {
            continue;
        };
        urls.push(parsed.as_str().to_string());
    }
}

fn collect_background_urls(styles: &style::properties::ComputedValues, urls: &mut Vec<String>) {
    let background = styles.get_background();
    collect_image_urls(&background.background_image.0, urls);
    let border = styles.get_border();
    collect_image_urls(std::slice::from_ref(&border.border_image_source), urls);
    let svg = styles.get_svg();
    collect_image_urls(&svg.mask_image.0, urls);
}

/// The `list-style-image` URL of a list item. The property inherits, so every descendant has the
/// value too, but only a list item has a marker to draw it in.
fn marker_image_url(styles: &ComputedValues) -> Option<&str> {
    if !styles.get_box().display.is_list_item() {
        return None;
    }
    let style::values::computed::Image::Url(url) = &styles.get_list().list_style_image else {
        return None;
    };
    Some(url.url()?.as_str())
}

/// Adds the style's marker image URL to `urls` and remembers it as a marker image.
fn push_marker_image_url(
    styles: &ComputedValues,
    urls: &mut Vec<String>,
    marker_image_urls: &mut FxHashSet<String>,
) {
    let Some(url) = marker_image_url(styles) else {
        return;
    };
    if !marker_image_urls.contains(url) {
        marker_image_urls.insert(url.to_string());
    }
    urls.push(url.to_string());
}

fn collect_image_urls(images: &[style::values::computed::Image], urls: &mut Vec<String>) {
    for image in images {
        let style::values::computed::Image::Url(url) = image else {
            continue;
        };
        if let Some(parsed) = url.url() {
            urls.push(parsed.as_str().to_string());
        }
    }
}

fn computed_names_family(cv: &ComputedValues, names: &[String]) -> bool {
    let font = cv.get_font();
    font.font_family.families.iter().any(|single| match single {
        SingleFontFamily::FamilyName(name) => names
            .iter()
            .any(|family| family.eq_ignore_ascii_case(&*name.name)),
        SingleFontFamily::Generic(_) => false,
    })
}

fn style_resolves_to_any(
    fonts: &FontRegistry,
    style: &BoxStyle,
    text: &str,
    names: &[String],
) -> bool {
    let mut seen = font_demand::CharSet::default();
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() || !seen.insert(ch) {
            continue;
        }
        let Some(id) = wave_layout::resolve_style_font(fonts, style, ch) else {
            continue;
        };
        let matches = fonts
            .font_family(id)
            .is_some_and(|family| names.iter().any(|name| name.eq_ignore_ascii_case(family)));
        if matches {
            return true;
        }
    }
    false
}

fn has_generic(style: &BoxStyle) -> bool {
    style
        .font_families
        .iter()
        .any(|family| matches!(family, FontFamilyEntry::Generic(_)))
}

fn named_families(style: &BoxStyle) -> Vec<String> {
    style
        .font_families
        .iter()
        .filter_map(|family| match family {
            FontFamilyEntry::Named(name) => Some(name.to_string()),
            FontFamilyEntry::Generic(_) => None,
        })
        .collect()
}

fn font_demand(style: &BoxStyle) -> Option<FontDemand> {
    let families = named_families(style);
    if families.is_empty() {
        return None;
    }
    let weight = style.font_weight.round().clamp(1.0, 1000.0) as u16;
    Some((families, style.font_style, weight, has_generic(style)))
}

/// Add the characters of a rule for a face that another rule declared. This returns whether the
/// face has more of them than before.
fn merge_face_ranges(
    faces: &mut [PendingFontFace],
    key: &(String, String, u16, u16, u8),
    ranges: &Option<Vec<(u32, u32)>>,
) -> bool {
    let Some(face) = faces.iter_mut().find(|face| &face.key() == key) else {
        return false;
    };
    match (&mut face.unicode_ranges, ranges) {
        (Some(current), Some(added)) => {
            let known = current.len();
            for &range in added {
                if !current.contains(&range) {
                    current.push(range);
                }
            }
            current.len() > known
        }
        (slot, None) => slot.take().is_some(),
        (None, _) => false,
    }
}

fn stylesheet_content_type(cors: bool) -> String {
    let mode = if cors { "cors" } else { "no-cors" };
    format!("text/css;ks-cors={mode}")
}

fn contains_non_latin(text: &str) -> bool {
    text.chars()
        .any(|ch| crate::dom::source_scan::is_non_latin_svg(ch as u32))
}

fn is_supported_picture_source_type(type_hint: &str) -> bool {
    let essence = type_hint.split(';').next().unwrap_or_default().trim();
    if essence.is_empty() {
        return true;
    }
    [
        "image/png",
        "image/x-png",
        "image/apng",
        "image/jpeg",
        "image/jpg",
        "image/pjpeg",
        "image/gif",
        "image/webp",
        "image/svg+xml",
    ]
    .iter()
    .any(|supported| essence.eq_ignore_ascii_case(supported))
}

#[derive(Clone, Copy)]
enum SrcsetDescriptor<'a> {
    Width(&'a str),
    Density(f64),
}

fn parse_srcset_positive_integer(value: &str) -> Option<&str> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = value.trim_start_matches('0');
    (!value.is_empty()).then_some(value)
}

fn parse_srcset_density(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    let mut i = 0;
    if bytes
        .first()
        .is_some_and(|byte| matches!(*byte, b'+' | b'-'))
    {
        i += 1;
    }
    let integer_start = i;
    while bytes.get(i).is_some_and(|byte| byte.is_ascii_digit()) {
        i += 1;
    }
    let mut has_digits = i > integer_start;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let fraction_start = i;
        while bytes.get(i).is_some_and(|byte| byte.is_ascii_digit()) {
            i += 1;
        }
        if i == fraction_start {
            return None;
        }
        has_digits = true;
    }
    if !has_digits {
        return None;
    }
    if bytes
        .get(i)
        .is_some_and(|byte| matches!(*byte, b'e' | b'E'))
    {
        i += 1;
        if bytes
            .get(i)
            .is_some_and(|byte| matches!(*byte, b'+' | b'-'))
        {
            i += 1;
        }
        let exponent_start = i;
        while bytes.get(i).is_some_and(|byte| byte.is_ascii_digit()) {
            i += 1;
        }
        if i == exponent_start {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let value = value.parse::<f64>().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn parse_srcset_descriptor(descriptor: &str) -> Option<SrcsetDescriptor<'_>> {
    let mut width = None;
    let mut height = None;
    let mut density = None;
    for token in descriptor.split_ascii_whitespace() {
        if let Some(value) = token.strip_suffix('w') {
            let value = parse_srcset_positive_integer(value)?;
            if width.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_suffix('h') {
            let value = parse_srcset_positive_integer(value)?;
            if height.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_suffix('x') {
            let value = parse_srcset_density(value)?;
            if density.replace(value).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    match (width, height, density) {
        (Some(width), None, None) | (Some(width), Some(_), None) => {
            Some(SrcsetDescriptor::Width(width))
        }
        (None, None, Some(density)) => Some(SrcsetDescriptor::Density(density)),
        (None, None, None) => Some(SrcsetDescriptor::Density(1.0)),
        _ => None,
    }
}

fn parse_srcset_entries(srcset: &str) -> Vec<(&str, Option<SrcsetDescriptor<'_>>)> {
    let bytes = srcset.as_bytes();
    let mut entries = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let url_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut url_end = i;
        let mut had_trailing_comma = false;
        if url_end > url_start && bytes[url_end - 1] == b',' {
            url_end -= 1;
            had_trailing_comma = true;
        }
        if url_end == url_start {
            continue;
        }
        let url = &srcset[url_start..url_end];
        let descriptor = if had_trailing_comma {
            ""
        } else {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() && bytes[i] != b'\n' {
                i += 1;
            }
            let desc_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            srcset[desc_start..i].trim()
        };
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
        entries.push((url, parse_srcset_descriptor(descriptor)));
    }
    entries
}

/// An image chosen for an `<img>`, with the number of its pixels in one CSS pixel.
struct ImageSource {
    url: String,
    density: f64,
}

/// A size in image pixels as CSS pixels. A quotient such as 30 / 1.2 has to stay whole.
fn per_css_px(size: f32, density: f64) -> f32 {
    (f64::from(size) / density) as f32
}

/// The candidates of a `srcset` sorted by density, the first of each density only.
/// `src` counts as a candidate of density 1 when no candidate states a width.
fn srcset_candidates<'a>(
    srcset: &'a str,
    src: Option<&'a str>,
    source_size: impl FnOnce() -> f32,
) -> Vec<(&'a str, f64)> {
    let entries = parse_srcset_entries(srcset);
    let has_width = entries
        .iter()
        .any(|(_, descriptor)| matches!(descriptor, Some(SrcsetDescriptor::Width(_))));
    let source_size = if has_width {
        f64::from(source_size()).max(f64::MIN_POSITIVE)
    } else {
        1.0
    };
    let mut candidates: Vec<(&str, f64)> = entries
        .into_iter()
        .filter_map(|(url, descriptor)| {
            let density = match descriptor? {
                SrcsetDescriptor::Width(width) => width.parse::<f64>().ok()? / source_size,
                SrcsetDescriptor::Density(density) => density,
            };
            Some((url, density))
        })
        .collect();
    if !has_width {
        candidates.extend(src.map(|src| (src, 1.0)));
    }
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
    candidates.dedup_by(|later, earlier| later.1 == earlier.1);
    candidates
}

/// Index of the candidate for a screen density: the next one up, unless the one below is closer
/// by ratio.
fn pick_density(candidates: &[(&str, f64)], dpr: f64) -> Option<usize> {
    for (index, pair) in candidates.windows(2).enumerate() {
        let (current, next) = (pair[0].1, pair[1].1);
        if next < dpr {
            continue;
        }
        let take_next = (dpr <= 1.0 && dpr > current) || dpr >= (current * next).sqrt();
        return Some(index + usize::from(take_next));
    }
    candidates.len().checked_sub(1)
}

// CSS Values and Units Level 4 requires at least 32 nested function levels.
const MAX_CALC_NESTING: u32 = 32;

fn parse_css_length_px(token: &str, viewport_width: f32) -> Option<f32> {
    parse_css_length_px_depth(token, viewport_width, 0)
}

fn parse_css_length_px_depth(token: &str, viewport_width: f32, depth: u32) -> Option<f32> {
    if depth > MAX_CALC_NESTING {
        return None;
    }
    let trimmed = token.trim();
    if trimmed == "0" {
        return Some(0.0);
    }
    if let Some(inner) = trimmed
        .strip_prefix("calc(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return eval_simple_calc_px(inner, viewport_width, depth + 1);
    }
    if trimmed.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (number, unit) = crate::style::values::parse_length_token(&lower)?;
    match unit {
        "px" => Some(number),
        "vw" => Some(viewport_width * (number / 100.0)),
        "rem" | "em" => Some(number * 16.0),
        _ => None,
    }
}

fn eval_simple_calc_px(expr: &str, viewport_width: f32, depth: u32) -> Option<f32> {
    if depth > MAX_CALC_NESTING {
        return None;
    }
    if let Some((lhs, rhs)) = expr.split_once(" - ") {
        let a = parse_css_length_px_depth(lhs, viewport_width, depth)?;
        let b = parse_css_length_px_depth(rhs, viewport_width, depth)?;
        return Some((a - b).max(0.0));
    }
    if let Some((lhs, rhs)) = expr.split_once(" + ") {
        let a = parse_css_length_px_depth(lhs, viewport_width, depth)?;
        let b = parse_css_length_px_depth(rhs, viewport_width, depth)?;
        return Some((a + b).max(0.0));
    }
    parse_css_length_px_depth(expr, viewport_width, depth)
}

fn find_media_condition_end(entry: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in entry.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let tail = entry[idx + 1..].trim_start();
                    if !tail.to_ascii_lowercase().starts_with("and ") {
                        return Some(idx + 1);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_sizes_attribute(dom: &Document, sizes: &str, width: f32) -> f32 {
    for raw in sizes.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let lower = entry.to_ascii_lowercase();
        let has_condition = entry.starts_with('(') || lower.starts_with("not ");
        let (condition, length_str) = if has_condition {
            match find_media_condition_end(entry) {
                Some(split_pos) => (Some(entry[..split_pos].trim()), entry[split_pos..].trim()),
                None => (None, entry),
            }
        } else {
            (None, entry)
        };
        let Some(px) = parse_css_length_px(length_str, width) else {
            continue;
        };
        if px < 0.0 {
            continue;
        }
        let matches = condition.is_none_or(|cond| dom.media_matches(Some(cond)));
        if matches {
            return px;
        }
    }
    width
}

fn pending_font_face_from_descriptors(
    descriptors: &FontFaceDescriptorsRule,
) -> Option<PendingFontFace> {
    let family = descriptors.font_family.as_ref()?;
    let family_name = family.name.to_string();
    let source_list = descriptors.src.as_ref()?;
    let url = preferred_font_source(source_list)?;
    let (weight_min, weight_max) = match descriptors.font_weight.as_ref().and_then(|r| r.compute())
    {
        Some(range) => (
            range.0.value().round().clamp(1.0, 1000.0) as u16,
            range.1.value().round().clamp(1.0, 1000.0) as u16,
        ),
        None => (400, 400),
    };
    let (style, style_tag, italic) = match descriptors.font_style.as_ref() {
        None => (FontStyle::Normal, 0u8, false),
        Some(FontStyleRange::Italic) => (FontStyle::Italic, 1u8, true),
        Some(FontStyleRange::Oblique(min, max)) => {
            let min_deg = min.degrees().unwrap_or(0.0);
            let max_deg = max.degrees().unwrap_or(min_deg);
            if min_deg == 0.0 && max_deg == 0.0 {
                (FontStyle::Normal, 0u8, false)
            } else {
                (FontStyle::Oblique(max_deg), 2u8, true)
            }
        }
    };
    let unicode_ranges = descriptors
        .unicode_range
        .as_ref()
        .map(|ranges| ranges.iter().map(|r| (r.start, r.end)).collect());
    Some(PendingFontFace {
        family_lc: family_name.to_ascii_lowercase(),
        family: family_name,
        url,
        weight_min,
        weight_max,
        italic,
        style,
        style_tag,
        unicode_ranges,
        node_id: None,
    })
}

fn preferred_font_source(source_list: &SourceList) -> Option<String> {
    for source in &source_list.0 {
        let Source::Url(url_source) = source else {
            continue;
        };
        let resolved = url_source.url.url().map(|url| url.as_ref().clone());
        let url = match &resolved {
            Some(url) => url.to_string(),
            None => {
                let Some(raw) = font_source_original(&url_source.url) else {
                    continue;
                };
                raw
            }
        };
        let format = font_source_format(url_source.format_hint.as_ref(), resolved.as_ref(), &url);
        let supported = matches!(
            format,
            FontFaceSourceFormatKeyword::None
                | FontFaceSourceFormatKeyword::Collection
                | FontFaceSourceFormatKeyword::Opentype
                | FontFaceSourceFormatKeyword::Truetype
                | FontFaceSourceFormatKeyword::Woff
                | FontFaceSourceFormatKeyword::Woff2
        );
        if supported {
            return Some(url);
        }
    }
    None
}

fn font_source_format(
    hint: Option<&FontFaceSourceFormat>,
    resolved: Option<&Url>,
    raw: &str,
) -> FontFaceSourceFormatKeyword {
    match hint {
        Some(FontFaceSourceFormat::Keyword(keyword)) => *keyword,
        Some(FontFaceSourceFormat::String(text)) => font_format_from_string(text),
        None => resolved.map_or_else(|| font_format_from_path(raw), font_format_from_extension),
    }
}

fn font_source_original(url: &style::values::specified::url::SpecifiedUrl) -> Option<String> {
    use style_traits::ToCss as _;
    let css = url.to_css_string();
    let inner = css.strip_prefix("url(")?.strip_suffix(')')?.trim();
    let unquoted = inner
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            inner
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(inner);
    (!unquoted.is_empty()).then(|| unquoted.to_string())
}

fn font_format_from_string(format: &str) -> FontFaceSourceFormatKeyword {
    const FORMATS: &[(&str, FontFaceSourceFormatKeyword)] = &[
        ("collection", FontFaceSourceFormatKeyword::Collection),
        ("opentype", FontFaceSourceFormatKeyword::Opentype),
        ("otf", FontFaceSourceFormatKeyword::Opentype),
        ("truetype", FontFaceSourceFormatKeyword::Truetype),
        ("ttf", FontFaceSourceFormatKeyword::Truetype),
        ("woff", FontFaceSourceFormatKeyword::Woff),
        ("woff2", FontFaceSourceFormatKeyword::Woff2),
    ];
    FORMATS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(format))
        .map_or(FontFaceSourceFormatKeyword::Unknown, |(_, format)| *format)
}

fn font_format_from_extension(url: &Url) -> FontFaceSourceFormatKeyword {
    font_format_from_path(url.path())
}

fn font_format_from_path(path: &str) -> FontFaceSourceFormatKeyword {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let file_name = path.rsplit('/').next().unwrap_or_default();
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return FontFaceSourceFormatKeyword::None;
    };
    match extension.to_ascii_lowercase().as_str() {
        "eot" => FontFaceSourceFormatKeyword::EmbeddedOpentype,
        "otf" => FontFaceSourceFormatKeyword::Opentype,
        "svg" => FontFaceSourceFormatKeyword::Svg,
        "ttc" => FontFaceSourceFormatKeyword::Collection,
        "ttf" => FontFaceSourceFormatKeyword::Truetype,
        "woff" => FontFaceSourceFormatKeyword::Woff,
        "woff2" => FontFaceSourceFormatKeyword::Woff2,
        _ => FontFaceSourceFormatKeyword::None,
    }
}

fn weight_range_rank(req: u16, range: (u16, u16)) -> (u8, u16) {
    if range.0 <= req && req <= range.1 {
        return (0, 0);
    }
    let weight = if req < range.0 { range.0 } else { range.1 };
    if (400..=500).contains(&req) {
        if weight > req && weight <= 500 {
            (1, weight - req)
        } else if weight < req {
            (2, req - weight)
        } else {
            (3, weight - 500)
        }
    } else if req < 400 {
        if weight < req {
            (1, req - weight)
        } else {
            (2, weight - req)
        }
    } else if weight > req {
        (1, weight - req)
    } else {
        (2, req - weight)
    }
}

fn face_matches_css_selection(
    declared: &[(bool, (u16, u16))],
    req_italic: bool,
    req_weight: u16,
    face_italic: bool,
    face_range: (u16, u16),
) -> bool {
    let has_exact_style = declared.iter().any(|(italic, _)| *italic == req_italic);
    let best_italic = if has_exact_style {
        req_italic
    } else {
        !req_italic
    };
    if face_italic != best_italic {
        return false;
    }
    let best_rank = declared
        .iter()
        .filter(|(italic, _)| *italic == best_italic)
        .map(|(_, range)| weight_range_rank(req_weight, *range))
        .min();
    best_rank == Some(weight_range_rank(req_weight, face_range))
}

fn face_covers_text(ranges: Option<&[(u32, u32)]>, text: &str) -> bool {
    let Some(ranges) = ranges else {
        return !text.is_empty();
    };
    text.chars().any(|ch| {
        let cp = ch as u32;
        ranges.iter().any(|&(start, end)| cp >= start && cp <= end)
    })
}

fn extract_css_import_urls(css: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = css;
    // A terminator missing from the rest of `css` stays missing as `rest` only moves forward.
    let (mut no_paren, mut no_double_quote, mut no_single_quote) = (false, false, false);
    while let Some(index) = rest.find("@import") {
        let after = &rest[index + "@import".len()..];
        let trimmed = after.trim_start();
        let url_after = trimmed.strip_prefix("url(").filter(|_| !no_paren);
        if let Some(after_url) = url_after {
            if let Some(end) = after_url.find(')') {
                let inner = after_url[..end].trim().trim_matches('"').trim_matches('\'');
                push_import_url(&mut urls, inner);
                rest = &after_url[end + 1..];
                continue;
            }
            no_paren = true;
        }
        let quote = trimmed
            .chars()
            .next()
            .filter(|ch| *ch == '"' || *ch == '\'');
        if let Some(quote) = quote {
            let missing = if quote == '"' {
                no_double_quote
            } else {
                no_single_quote
            };
            if !missing {
                let after_quote = &trimmed[1..];
                if let Some(end) = after_quote.find(quote) {
                    push_import_url(&mut urls, &after_quote[..end]);
                    rest = &after_quote[end + 1..];
                    continue;
                }
                if quote == '"' {
                    no_double_quote = true;
                } else {
                    no_single_quote = true;
                }
            }
        }
        rest = &rest[index + 1..];
    }
    urls
}

/// Adds an `@import` URL to `urls` unless it is empty.
fn push_import_url(urls: &mut Vec<String>, inner: &str) {
    if !inner.is_empty() {
        urls.push(inner.to_string());
    }
}

const STYLE_DIRTY_BITS: u8 = wave_dom::NODE_STYLE_DIRTY
    | wave_dom::NODE_STYLE_DESCENDANT_DIRTY
    | wave_dom::NODE_STYLE_SUBTREE_DIRTY;
const LAYOUT_DIRTY_BITS: u8 = wave_dom::NODE_LAYOUT_DIRTY | wave_dom::NODE_LAYOUT_DESCENDANT_DIRTY;

/// The nodes of a set, lowest id first. The order in a hash set depends on what it held before,
/// and nothing that a page can see should.
fn in_id_order(nodes: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
    let mut nodes: Vec<NodeId> = nodes.collect();
    nodes.sort_unstable_by_key(|node| node.raw());
    nodes
}

/// The nodes whose style is dirty and those whose layout is, as far as `bits` asks for them. One
/// walk finds both, because it reads all siblings of each marked node.
fn collect_dirty_nodes(dom: &Document, bits: u8) -> (Vec<NodeId>, Vec<NodeId>) {
    let root = dom.root();
    let (mut style, mut layout) = (Vec::new(), Vec::new());
    if dom
        .links(root)
        .is_none_or(|links| links.flags() & bits == 0)
    {
        return (style, layout);
    }
    let has_shadow_roots = dom.has_shadow_roots();
    let mut stack = vec![(root, false)];
    while let Some((id, forced)) = stack.pop() {
        let Some(links) = dom.links(id) else {
            continue;
        };
        if !forced && links.flags() & bits == 0 {
            continue;
        }
        let descend_all = forced
            || (bits & wave_dom::NODE_STYLE_SUBTREE_DIRTY != 0
                && links.flags() & wave_dom::NODE_STYLE_SUBTREE_DIRTY != 0);
        let marks = links.flags() & bits;
        if marks & wave_dom::NODE_STYLE_DIRTY != 0 || (descend_all && dom.element(id).is_some()) {
            style.push(id);
        }
        if marks & wave_dom::NODE_LAYOUT_DIRTY != 0 {
            layout.push(id);
        }
        // Inherited values reach slotted nodes through their slot, so a restyled subtree takes
        // them from there. Taking them from the host as well would double the walk per host.
        let follow_slots = has_shadow_roots && descend_all;
        let mut child = links.first_child();
        while let Some(child_id) = child {
            let Some(child_links) = dom.links(child_id) else {
                break;
            };
            let in_slot = follow_slots && dom.assigned_slot(child_id).is_some();
            if !in_slot && (descend_all || child_links.flags() & bits != 0) {
                stack.push((child_id, descend_all));
            }
            child = child_links.next_sibling;
        }
        if follow_slots {
            let assigned = dom.assigned_nodes(id).unwrap_or_default();
            stack.extend(assigned.iter().map(|&node| (node, true)));
        }
        if let Some(shadow) = dom.element(id).and_then(|el| el.shadow_root()) {
            let push_shadow = dom
                .links(shadow)
                .is_some_and(|links| descend_all || links.flags() & bits != 0);
            if push_shadow {
                stack.push((shadow, descend_all));
            }
        }
    }
    count_visits(style.len() + layout.len());
    (style, layout)
}

/// Whether an element can name a resource that the page loads. Few do, and to find out whether an
/// element is in the document takes a climb to the root.
fn may_load(dom: &Document, id: NodeId) -> bool {
    dom.element(id).is_some_and(|element| {
        let name = dom.tag_name(element);
        (element.ns().is_html() && matches!(&**name, "link" | "img"))
            || (element.ns().is_svg() && &**name == "svg")
    })
}

fn element_styles(dom: &Document, id: NodeId) -> Option<ElementStyles> {
    let data = dom.stylo_data(id)?.borrow();
    Some(data.styles.clone())
}

/// Whether `::selection` rules give an element other colours than before. Matching the same rules
/// again makes a new style each time, so the styles themselves do not tell.
fn highlight_changed(old: &ElementStyles, new: &ElementStyles) -> bool {
    let colors = |styles: &ElementStyles| {
        let style = styles.pseudos.get(&PseudoElement::Selection)?;
        let background = style.get_background().background_color.clone();
        Some((background, style.get_inherited_text().color))
    };
    colors(old) != colors(new)
}

/// Whether nothing that a replaced element draws can be outside of its box. Damage rects are
/// boxes, so they do not cover the rest.
pub(crate) fn clips_to_box(dom: &Document, node: NodeId) -> bool {
    use style::values::computed::Overflow;
    dom.with_computed_style(node, |styles| {
        let style = styles.get_box();
        style.overflow_x != Overflow::Visible && style.overflow_y != Overflow::Visible
    })
    .unwrap_or(false)
}

/// What a restyled pseudo-element asks for, from least to most. The ink of its element covers a
/// `Near` box, but may not cover a `Far` one, whose containing block can be further out.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum PseudoChange {
    None,
    Near,
    Far,
    Layout,
}

fn pseudo_change(
    origin: &ComputedValues,
    old: Option<&ComputedValues>,
    new: Option<&ComputedValues>,
) -> PseudoChange {
    let (old, new) = match (old, new) {
        (None, None) => return PseudoChange::None,
        (Some(old), Some(new)) => (old, new),
        _ => return PseudoChange::Layout,
    };
    let RestyledLook { change, effect, .. } = style_change(old, new);
    match (change, effect) {
        (StyleChange::None, _) => PseudoChange::None,
        (StyleChange::Paint | StyleChange::Ink, RestyleEffect::None) => {
            if is_near_pseudo(origin, new) {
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
pub(crate) fn is_near_pseudo(origin: &ComputedValues, pseudo: &ComputedValues) -> bool {
    match *pseudo.get_box().get_position() {
        Position::Absolute => *origin.get_box().get_position() != Position::Static,
        Position::Fixed => false,
        _ => !origin.get_box().display.is_contents(),
    }
}

/// Whether an element of an inline SVG goes into its source the same way with either style.
/// Attributes there can use custom properties, which no other property shows.
fn draws_alike(old: &ElementStyles, new: &ElementStyles) -> bool {
    let (Some(old), Some(new)) = (old.get_primary(), new.get_primary()) else {
        return false;
    };
    classify_style_change(old, new) == StyleChange::None
        && old.custom_properties() == new.custom_properties()
}

/// How a restyle shows, and what it changes in boxes and fragments. One that counts as a layout
/// is not compared any further.
fn style_change(old: &ComputedValues, new: &ComputedValues) -> RestyledLook {
    let (change, structs) = compare_styles(old, new);
    let is_repaint = matches!(change, StyleChange::Paint | StyleChange::Ink);
    let changes_effects = is_repaint && structs.effects;
    // Everything in a recolored element inherits the color, and extracting all their box styles
    // takes long.
    if !is_repaint || !structs.box_values {
        let effect = RestyleEffect::None;
        return RestyledLook {
            change,
            effect,
            changes_effects,
        };
    }
    #[cfg(test)]
    BOX_STYLE_COMPARISONS.set(BOX_STYLE_COMPARISONS.get() + 1);
    let effect = RestyleEffect::between(old, new);
    RestyledLook {
        change,
        effect,
        changes_effects,
    }
}

struct RestyledLook {
    change: StyleChange,
    effect: RestyleEffect,
    changes_effects: bool,
}

fn looks_like_svg(url: &str, bytes: &[u8]) -> bool {
    let typed = url
        .get(..18)
        .is_some_and(|start| start.eq_ignore_ascii_case("data:image/svg+xml"));
    if typed || url.to_ascii_lowercase().contains(".svg") {
        return true;
    }
    let trimmed = bytes.trim_ascii_start();
    [&b"<svg"[..], b"<?xml", b"<!--", b"<!DOCTYPE"]
        .iter()
        .any(|start| trimmed.starts_with(start))
        && bytes.windows(4).any(|window| window == b"<svg")
}

fn rgba_fits((width, height): (u32, u32), max_rgba_bytes: u64) -> bool {
    u128::from(width) * u128::from(height) * 4 <= u128::from(max_rgba_bytes)
}

struct DecodedRaster {
    width: u32,
    height: u32,
    natural_width: u32,
    natural_height: u32,
    rgba: Vec<u8>,
}

fn blank_raster((width, height): (u32, u32)) -> Option<DecodedRaster> {
    if !rgba_fits((width, height), MAX_IMAGE_RGBA_BYTES) {
        return None;
    }
    let cap = DEFAULT_DECODE_MAX_DIM;
    let (out_w, out_h) = if width > cap || height > cap {
        let scale = (cap as f64 / f64::from(width.max(height))).min(1.0);
        (
            ((f64::from(width) * scale).round() as u32).max(1),
            ((f64::from(height) * scale).round() as u32).max(1),
        )
    } else {
        (width, height)
    };
    let len = (out_w as usize)
        .checked_mul(out_h as usize)
        .and_then(|pixels| pixels.checked_mul(4))?;
    Some(DecodedRaster {
        width: out_w,
        height: out_h,
        natural_width: width,
        natural_height: height,
        rgba: vec![0u8; len],
    })
}

fn decode_raster(bytes: &[u8]) -> Option<DecodedRaster> {
    let dimensions = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if !rgba_fits(dimensions, MAX_IMAGE_RGBA_BYTES) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_DECODE_BYTES);
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let Ok(image) = reader.decode() else {
        return blank_raster(dimensions);
    };
    let (width, height) = (image.width(), image.height());
    let cap = DEFAULT_DECODE_MAX_DIM;
    let scaled = if width > cap || height > cap {
        image.resize(cap, cap, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let final_w = scaled.width();
    let final_h = scaled.height();
    Some(DecodedRaster {
        width: final_w,
        height: final_h,
        natural_width: width,
        natural_height: height,
        rgba: scaled.into_rgba8().into_raw(),
    })
}

fn to_u32(value: f32) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().min(u32::MAX as f32) as u32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_request_id(handle: &crate::DomHandle, url: &str) -> u32 {
        use crate::resources::net::pending_url;
        let provider = handle
            .doc_for_test()
            .borrow()
            .net_provider
            .clone()
            .expect("net provider");
        (1..=provider.pending_request_count() as u32)
            .find(|&id| pending_url(&provider, id).as_deref() == Some(url))
            .expect("request is pending")
    }

    #[test]
    fn a_compressed_image_keeps_its_size_above_the_decode_cap() {
        let dom = crate::DomHandle::new(
            "<html><body><img src='https://test.example/big.png'></body></html>",
            "https://test.example/",
        );
        let mut doc = dom.doc_for_test().borrow_mut();
        doc.dims_only_images = true;
        let mut png = Vec::new();
        crate::paint::png_fast::write_png_header(&mut png, 9000, 9000);
        crate::paint::png_fast::append_chunk(&mut png, b"IDAT", &[]);
        crate::paint::png_fast::append_chunk(&mut png, b"IEND", &[]);
        doc.deliver_image("https://test.example/big.png", None, &png);
        let data = doc
            .image_cache
            .get("https://test.example/big.png")
            .expect("the header gives a size");
        let CoreImageData::Raster { width, height, .. } = data else {
            panic!("a PNG header is a raster");
        };
        assert_eq!((*width, *height), (9000, 9000));
    }

    fn node(index: u32, generation: u8) -> NodeId {
        NodeId::from_parts(index, generation).expect("a small index")
    }

    #[test]
    fn node_log_keeps_order_and_drops_duplicates() {
        let mut log = NodeLog::default();
        log.extend(vec![
            node(3, 1),
            node(1, 1),
            node(3, 1),
            node(2, 1),
            node(1, 1),
        ]);
        assert_eq!(&*log, &[node(3, 1), node(1, 1), node(2, 1)]);
        assert!(log.has(node(2, 1)));
        assert!(!log.has(node(4, 1)));
        assert!(!log.has(node(3, 2)));
    }

    #[test]
    fn node_log_clear_forgets_every_node_and_its_storage() {
        let mut log = NodeLog::default();
        log.extend(vec![node(1, 1), node(70, 1), node(1, 2)]);
        log.clear();
        assert!(log.is_empty());
        assert!(!log.has(node(1, 1)));
        assert!(!log.has(node(1, 2)));
        assert!(log.seen.slots.is_empty());
        assert!(log.seen.reused.is_empty());
        log.extend(vec![node(1, 1)]);
        assert_eq!(&*log, &[node(1, 1)]);
    }

    #[test]
    fn a_reused_slot_with_a_new_generation_is_a_new_node() {
        let mut log = NodeLog::default();
        log.extend(vec![
            node(5, 1),
            node(5, 2),
            node(5, 2),
            node(5, 1),
            node(5, 3),
        ]);
        assert_eq!(&*log, &[node(5, 1), node(5, 2), node(5, 3)]);
        assert!(log.has(node(5, 1)));
        assert!(log.has(node(5, 2)));
        assert!(log.has(node(5, 3)));
        assert!(!log.has(node(5, 4)));
    }

    fn stream_variant(
        html: &str,
        sizes: &[usize],
        partial: bool,
    ) -> (String, Vec<String>, Vec<Option<[i64; 4]>>) {
        FETCH_LOG.with(|log| log.borrow_mut().clear());
        let mut stream = DocumentStream::open(
            "https://stream.test/",
            true,
            false,
            800,
            600,
            false,
            FontRegistry::new(),
            Arc::new(KitesurfNetProvider::new()),
            Arc::new(AtomicBool::new(false)),
            false,
        );
        let bytes = html.as_bytes();
        let mut at = 0;
        let mut index = 0;
        while at < bytes.len() {
            let wanted = sizes
                .get(index % sizes.len())
                .copied()
                .unwrap_or(bytes.len());
            let end = (at + wanted.max(1)).min(bytes.len());
            stream.feed(&bytes[at..end]);
            at = end;
            index += 1;
            if partial && at < bytes.len() {
                stream.layout_partial(0.0);
            }
        }
        let doc = stream.finish();
        let mut doc = doc.borrow_mut();
        let dom = doc.dom.inner_html(doc.dom.root());
        let requests = FETCH_LOG.with(|log| {
            log.borrow_mut()
                .drain(..)
                .map(|(url, kind)| format!("{kind} {url}"))
                .collect()
        });
        doc.resolve_layout(0.0);
        let mut rects = Vec::new();
        for (id, links) in doc.dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            let rect = doc.layout.bounding_client_rect(id).map(|rect| {
                let round = |value: f32| (value * 1000.0).round() as i64;
                [
                    round(rect.x),
                    round(rect.y),
                    round(rect.width),
                    round(rect.height),
                ]
            });
            rects.push(rect);
        }
        (dom, requests, rects)
    }

    const STREAM_PAGE: &str = concat!(
        "<!doctype html><html><head><link rel=stylesheet href=/a.css>",
        "<style>p{color:rgb(1,2,3)} @font-face{font-family:F;src:url(/f.woff2)}</style>",
        "</head><body><p id=p>caf\u{e9} \u{4e2d}\u{6587} \u{1f600}</p>",
        "<img src=/a.png><svg viewBox='0 0 10 10'><image href=/b.png/></svg>",
        "<table>foster<tr><td>cell</td></tr></table>",
        "<p><b>bold <i>italic</p> tail</p></body></html>"
    );

    #[test]
    fn streaming_chunks_match_one_shot_dom_resources_and_rects() {
        let one = stream_variant(STREAM_PAGE, &[STREAM_PAGE.len()], false);
        let bytes = stream_variant(STREAM_PAGE, &[1], false);
        let random = stream_variant(STREAM_PAGE, &[1, 2, 5, 3, 11, 7, 4, 13, 2, 9], false);
        assert_eq!(bytes.0, one.0, "1-byte DOM");
        assert_eq!(random.0, one.0, "random DOM");
        assert_eq!(bytes.1, one.1, "1-byte resources");
        assert_eq!(random.1, one.1, "random resources");
        assert_eq!(bytes.2, one.2, "1-byte rects");
        assert_eq!(random.2, one.2, "random rects");
        let partial = stream_variant(STREAM_PAGE, &[3, 7, 2, 11, 5], true);
        assert_eq!(partial.0, one.0, "partial DOM");
        assert_eq!(partial.1, one.1, "partial resources");
        assert_eq!(partial.2, one.2, "partial rects");
    }

    #[test]
    fn a_handle_from_a_streamed_parse_paints_the_final_page() {
        use crate::test_support::query_selector_id;
        let parts = [
            concat!(
                "<!doctype html><style>body{margin:0}p{margin:0;padding:2px 4px}",
                "#a{height:20px}</style><body><p id=a>first</p>"
            ),
            "<p id=b>second</p><div>",
            "middle</div><p id=c>third</p></body></html>",
        ];
        let page = parts.concat();
        let one = crate::DomHandle::new(&page, "https://stream.test/");
        one.resolve_layout();
        let one_scene = one.render_scene_raw(0, 0, 0, 0, false, false);
        let one_rect = one.test_get_inline_aware_rect(query_selector_id(&one, "#b"));
        let mut parse = crate::DomParse::new("https://stream.test/", false, false, None, None);
        let handle = parse.handle();
        parse.feed(parts[0].as_bytes());
        assert!(parse.layout_partial(), "the first piece changes the layout");
        let early = query_selector_id(&handle, "#a");
        let early_scene = handle.render_scene_raw(0, 0, 0, 0, false, false);
        assert!(!early_scene.is_empty(), "the first piece paints");
        parse.feed(parts[1].as_bytes());
        parse.feed(parts[2].as_bytes());
        let done = parse.finish();
        assert_eq!(query_selector_id(&done, "#a"), early);
        assert_eq!(handle.render_scene_raw(0, 0, 0, 0, false, false), one_scene);
        assert_eq!(done.render_scene_raw(0, 0, 0, 0, false, false), one_scene);
        let rect = handle.test_get_inline_aware_rect(query_selector_id(&handle, "#b"));
        assert_eq!(rect, one_rect);
    }

    fn open_stream() -> DocumentStream {
        DocumentStream::open(
            "https://stream.test/",
            true,
            false,
            800,
            600,
            false,
            FontRegistry::new(),
            Arc::new(KitesurfNetProvider::new()),
            Arc::new(AtomicBool::new(false)),
            false,
        )
    }

    fn element_rects(doc: &WaveDoc) -> Vec<Option<[i64; 4]>> {
        let mut rects = Vec::new();
        for (id, links) in doc.dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            let rect = doc.layout.bounding_client_rect(id).map(|rect| {
                let round = |value: f32| (value * 1000.0).round() as i64;
                [
                    round(rect.x),
                    round(rect.y),
                    round(rect.width),
                    round(rect.height),
                ]
            });
            rects.push(rect);
        }
        rects
    }

    fn boxes_laid_out(doc: &WaveDoc) -> u32 {
        (doc.layout.boxes().len() as u32).saturating_sub(doc.layout.last_cache_hits())
    }

    fn count_pass(doc: &WaveDoc, last_pass: &mut usize) -> u32 {
        let pass = LAYOUT_PASSES.get();
        if pass == *last_pass {
            return 0;
        }
        *last_pass = pass;
        boxes_laid_out(doc)
    }

    fn stream_chunked(html: &str, size: usize, stride: usize) -> (Vec<Option<[i64; 4]>>, u32) {
        LAYOUT_PASSES.set(0);
        let mut stream = open_stream();
        let bytes = html.as_bytes();
        let mut at = 0;
        let mut chunks = 0;
        let mut laid_out = 0;
        let mut last_pass = 0;
        while at < bytes.len() {
            let end = (at + size).min(bytes.len());
            stream.feed(&bytes[at..end]);
            at = end;
            chunks += 1;
            if at < bytes.len() && chunks % stride == 0 {
                stream.layout_partial(0.0);
                laid_out += count_pass(&stream.doc.borrow(), &mut last_pass);
            }
        }
        let doc = stream.finish();
        let mut doc = doc.borrow_mut();
        doc.resolve_layout(0.0);
        laid_out += count_pass(&doc, &mut last_pass);
        (element_rects(&doc), laid_out)
    }

    const STREAM_DOCS: [&str; 12] = [
        "<!doctype html><style>li:last-child{padding-right:11px} ul li:nth-last-child(2){padding-left:7px}</style><ul><li>a<ul><li>b</li><li>c</li></ul></li><li>d</li></ul>",
        "<!doctype html><style>table{border-collapse:collapse} td{padding:3px} tr:last-child td{padding-bottom:15px}</style><div>before</div><table>stray text<div>block</div><tr><td>cell</td><td>two</td></tr><tr><td>three</td><td>four</td></tr></table>",
        "<!doctype html><style>b{font-weight:bold} i{font-style:italic} p{padding:2px}</style><p><b>bold <i>italic</b> after</i> tail</p><div><b>a<i>b</b>c</i></div>",
        "<!doctype html><style>div>span:last-child{padding-right:20px} p:nth-last-child(2){margin-bottom:7px} h1+p{margin-top:13px} h1~p{padding-left:5px}</style><div><span>1</span><span>2</span><span>3</span></div><section><p>a</p><p>b</p><p>c</p></section><h1>t</h1><p>x</p><h1>u</h1><p>y</p>",
        "<!doctype html><body><p class=a>one</p><style>.a{color:red;padding:5px} p:last-child{margin-top:9px}</style><p class=a>two</p></body>",
        "<!doctype html><style>p{font-size:17px;width:120px}</style><p>hello world caf\u{e9} \u{4e2d}\u{6587} \u{1f600} end</p><p>supercalifragilistic word</p>",
        "<!doctype html><style>details{padding:4px} summary{font-weight:bold}</style><details open><summary>open</summary><p>inside open</p></details><details><summary>closed</summary><p>hidden</p></details>",
        "<!doctype html><style>.f{float:left;width:45px;height:20px} .c{clear:both} p{margin:0}</style><div class=f>a</div><div class=f>b</div><p>text beside floats and more text to wrap around them</p><div class=c>cleared</div>",
        "<!doctype html><style>.row{display:flex;gap:6px} .row>div{flex:1;padding:3px}</style><div class=row><div>a</div><div>bb</div><div>ccc</div></div>",
        "<!doctype html><html><head><style>html[lang=fr] p{padding-left:11px} body[class=late] p{margin-top:5px}</style></head><body><p>first</p><html lang=fr><body class=late><p>second</p></body></html>",
        "<!doctype html><style>p:empty{height:23px} h1+p{margin-top:13px} h1~p{padding-left:7px}</style><h1>t</h1><p></p><p>a</p><h1>u</h1><p>b</p><div></div>",
        "<!doctype html><style>table{width:200px} tr:last-child td{padding-bottom:15px} td:first-child{width:60px}</style><table>stray<b>bold<tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>",
    ];

    #[test]
    fn partial_layout_chunks_match_one_shot_rects() {
        for (index, base) in STREAM_DOCS.iter().enumerate() {
            let mut html = String::from(*base);
            for _ in 0..24 {
                html.push_str("<p class=pad>padding text for streaming layout checks</p>");
            }
            let one = stream_chunked(&html, html.len(), 1).0;
            for size in [1usize, 7, 64, 1000] {
                let stride = if size <= 7 { 16 } else { 1 };
                let chunked = stream_chunked(&html, size, stride).0;
                assert_eq!(
                    chunked, one,
                    "document {index} differs with {size}-byte chunks every {stride}"
                );
            }
        }
    }

    #[test]
    fn partial_layout_does_not_relay_out_the_page() {
        let mut html = String::from(
            "<!doctype html><html><head><style>p{margin:0;line-height:16px}</style></head><body>",
        );
        for index in 0..2000 {
            html.push_str(&format!("<p>paragraph number {index} with some text</p>"));
        }
        html.push_str("</body></html>");
        let one_shot = stream_chunked(&html, html.len(), 1).1;
        let chunk = (html.len() + 19) / 20;
        assert_eq!((html.len() + chunk - 1) / chunk, 20, "twenty chunks");
        let chunked = stream_chunked(&html, chunk, 1).1;
        assert!(
            chunked < one_shot * 2,
            "chunked laid out {chunked} boxes, one shot {one_shot}"
        );
    }

    #[test]
    fn an_open_style_waits_for_its_end_tag_during_partial_layout() {
        let mut stream = DocumentStream::open(
            "https://stream.test/",
            false,
            false,
            800,
            600,
            false,
            FontRegistry::new(),
            Arc::new(KitesurfNetProvider::new()),
            Arc::new(AtomicBool::new(false)),
            false,
        );
        stream.feed(b"<!doctype html><html><head><style>@font-face{font-family:F;src:url(/f.woff2)}p{color:rgb(1,2,3)}");
        stream.layout_partial(0.0);
        assert!(
            stream.doc.borrow().declared_font_faces.is_empty(),
            "an open style must not parse"
        );
        stream.feed(b"</style></head><body><p id=p>x</p></body></html>");
        assert_eq!(stream.doc.borrow().declared_font_faces.len(), 1);
        let doc = stream.finish();
        let mut doc = doc.borrow_mut();
        doc.resolve_layout(0.0);
        let paragraph = doc.dom.get_element_by_id("p").expect("paragraph");
        let color = *doc
            .dom
            .computed_style(paragraph)
            .expect("style")
            .get_color();
        assert_eq!(
            color,
            style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
        );
    }

    #[test]
    fn media_attributes_match_as_in_style_sheets() {
        let mut doc = Document::from_html("<p>");
        doc.set_viewport(Viewport {
            width: 800.0,
            height: 600.0,
            hidpi_scale: 1.0,
        });
        for media in [
            "",
            "screen and (min-width: 100px)",
            "(width >= 600px)",
            "(hover)",
            "(pointer: fine)",
            "(prefers-reduced-motion: reduce), screen",
        ] {
            assert!(doc.media_matches(Some(media)), "{media}");
        }
        for media in [
            "print",
            "(max-width: 100px)",
            "(prefers-reduced-motion: reduce)",
            "(unknown: 1)",
            "not (unknown: 1)",
        ] {
            assert!(!doc.media_matches(Some(media)), "{media}");
        }
        assert!(doc.media_matches(None));
    }

    #[test]
    fn a_streamed_page_waits_for_the_body_and_head_sheets_before_paint() {
        use crate::test_support::query_selector_id;
        let mut parse =
            crate::DomParse::new("https://stream.test/", false, false, Some(800), Some(600));
        let handle = parse.handle();
        parse.feed(b"<!doctype html><html><head>");
        assert!(!handle.may_paint_now(), "no body element yet");
        parse.feed(b"<link rel=stylesheet href=/a.css></head><body><p>x</p><script id=s></script>");
        let script = query_selector_id(&handle, "#s");
        assert!(
            !handle.may_paint_now(),
            "a head sheet still loading holds paint"
        );
        assert!(
            handle.is_script_blocked_by_pending_stylesheet(script),
            "the head sheet precedes the body script"
        );
        assert!(
            handle.deliver_resource_error(pending_request_id(&handle, "https://stream.test/a.css")),
            "the sheet request settles"
        );
        assert!(handle.may_paint_now(), "a failed load unblocks paint");
        assert!(
            !handle.is_script_blocked_by_pending_stylesheet(script),
            "a failed load unblocks the script"
        );
    }

    #[test]
    fn sheets_that_do_not_apply_do_not_hold_the_paint() {
        for head in [
            "<link rel=stylesheet href=/a.css media=print>",
            "<link rel=stylesheet href=/a.css media=\"(max-width: 100px)\">",
            "<link rel=alternate stylesheet href=/a.css title=alt>",
            "<link rel=stylesheet href=/a.css disabled>",
        ] {
            let mut parse =
                crate::DomParse::new("https://stream.test/", false, false, Some(800), Some(600));
            let handle = parse.handle();
            let html =
                format!("<!doctype html><html><head>{head}</head><body><p>x</p></body></html>");
            parse.feed(html.as_bytes());
            assert!(handle.may_paint_now(), "{head} holds the paint");
        }
    }

    #[test]
    fn a_body_sheet_blocks_only_the_scripts_after_it() {
        use crate::test_support::query_selector_id;
        let mut parse =
            crate::DomParse::new("https://stream.test/", false, false, Some(800), Some(600));
        let handle = parse.handle();
        parse.feed(
            b"<!doctype html><html><head></head><body>\
              <script id=before></script><link rel=stylesheet href=/a.css>\
              <script id=after></script><link rel=stylesheet href=/b.css media=print>\
              <script id=last></script></body></html>",
        );
        let before = query_selector_id(&handle, "#before");
        let after = query_selector_id(&handle, "#after");
        let last = query_selector_id(&handle, "#last");
        assert!(
            handle.may_paint_now(),
            "a body sheet does not hold the paint"
        );
        assert!(!handle.is_script_blocked_by_pending_stylesheet(before));
        assert!(handle.is_script_blocked_by_pending_stylesheet(after));
        assert!(
            handle.is_script_blocked_by_pending_stylesheet(last),
            "the body sheet precedes the last script"
        );
        let link = query_selector_id(&handle, "link");
        assert!(
            !handle.is_script_blocked_by_pending_stylesheet(link),
            "not a script"
        );
        let sheet = pending_request_id(&handle, "https://stream.test/a.css");
        assert!(handle.deliver_resource_error(sheet));
        assert!(
            !handle.is_script_blocked_by_pending_stylesheet(after),
            "a failed load unblocks the script"
        );
        assert!(
            !handle.is_script_blocked_by_pending_stylesheet(last),
            "print does not block a script"
        );
    }
}

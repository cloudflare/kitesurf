// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-container owner for the wave DOM, text, layout, and paint state.

use std::io::Cursor;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use html5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};
use style::font_face::{
    Descriptors as FontFaceDescriptorsRule, FontFaceSourceFormat, FontFaceSourceFormatKeyword,
    FontStyleRange, Source, SourceList,
};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::{ComputedValues, NonCustomPropertyId, PropertyDeclarationId};
use style::selector_parser::PseudoElement;
use url::Url;
use wave_dom::element::{ImageResourceState, NamespaceId, ReplacedData, SvgSnapshot};
use wave_dom::{Damage, Document, NaturalSize, NodeId, NodeKind, Viewport, BOX_PSEUDOS};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::marker_chars::MarkerChars;
use wave_layout::style_extract::{
    extract_box_style, BoxStyle, ContentPiece, DisplayMode, FontFamilyEntry,
};
use wave_layout::LayoutEngine;
use wave_paint::{DisplayListBuilder, Rgba8};
use wave_text::fonts::{FontFaceDescriptors, FontRegistry, FontStyle, GenericFamily, UnicodeRange};
use wave_text::TextContext;

use crate::paint::scene_record::RecordingScene;
use crate::paint::wave_sink::{WaveRecordingSink, WaveResourceProvider};
use crate::resources::net::{
    Bytes, Delivery, KitesurfNetProvider, NetHandler, Request, take_pending_image,
};

const DEFAULT_BASE_URL: &str = "https://kitesurf.local/";
const MAX_IMAGE_RGBA_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IMAGE_DECODE_BYTES: u64 = MAX_IMAGE_RGBA_BYTES * 2;
const DEFAULT_DECODE_MAX_DIM: u32 = 600;

/// Decoded image resource attached to an image node or background URL.
#[derive(Clone)]
pub enum CoreImageData {
    Raster {
        hash: u64,
        width: u32,
        height: u32,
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
    fn natural_size(&self) -> NaturalSize {
        match self {
            Self::Raster { width, height, .. } => NaturalSize {
                width: Some(*width as f32),
                height: Some(*height as f32),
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

    fn style_name(&self) -> &'static str {
        match self.style_tag {
            1 => "italic",
            2 => "oblique",
            _ => "normal",
        }
    }
}

struct ScrollWatchEntry {
    node: NodeId,
    fragment: wave_layout::FragmentId,
    offset: PhysicalPoint,
}

/// Distinct nodes in the order they were added. Damage piles up until a frame reads it, and a
/// theme switch adds every element, so a membership test must not search the list.
#[derive(Default)]
pub struct NodeLog {
    order: Vec<NodeId>,
    seen: FxHashSet<NodeId>,
}

impl NodeLog {
    fn extend(&mut self, nodes: Vec<NodeId>) {
        for node in nodes {
            if self.seen.insert(node) {
                self.order.push(node);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.order.clear();
        self.seen.clear();
    }
}

impl Deref for NodeLog {
    type Target = [NodeId];

    fn deref(&self) -> &Self::Target {
        &self.order
    }
}

/// Engine container bridging the wave crates to the recording paint scene.
pub struct WaveDoc {
    pub dom: Document,
    pub text: TextContext,
    pub layout: LayoutEngine,
    pub paint: DisplayListBuilder,
    pub images: FxHashMap<NodeId, CoreImageData>,
    /// Every delivered image by resolved URL. Backgrounds and masks paint from here, so it
    /// must not matter whether an `<img>` or a CSS image asked for the URL first.
    pub image_cache: FxHashMap<String, CoreImageData>,
    pub image_cache_urls: FxHashSet<String>,
    pub canvas_images: FxHashMap<NodeId, CoreRasterImage>,
    pub iframe_images: FxHashMap<NodeId, CoreRasterImage>,
    pub svg_snapshots: FxHashMap<NodeId, Arc<usvg::Tree>>,
    pub svg_snapshot_hashes: FxHashMap<NodeId, u64>,
    pub svg_id_prefixes: FxHashMap<NodeId, String>,
    pub pending_images: FxHashMap<String, Vec<NodeId>>,
    pub image_node_urls: FxHashMap<NodeId, String>,
    pub pending_background_images: FxHashSet<String>,
    pub pending_svg_images: FxHashSet<String>,
    pub svg_image_refs: FxHashMap<String, Vec<(NodeId, String)>>,
    pub svg_image_cached_hrefs: FxHashSet<String>,
    pub requested_stylesheets: FxHashSet<String>,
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
    pub scroll_damage_nodes: Vec<NodeId>,
    scroll_watch: Vec<ScrollWatchEntry>,
    pub background_attachment_changed: bool,
    pub net_provider: Option<Arc<KitesurfNetProvider>>,
    pub pending_critical_resources: usize,
    pub pending_font_faces: Vec<PendingFontFace>,
    pub declared_font_faces: Vec<PendingFontFace>,
    pub seen_font_faces: FxHashSet<(String, String, u16, u16, u8)>,
    pub loaded_stylesheets: FxHashMap<NodeId, usize>,
    pub loaded_stylesheet_css: FxHashMap<NodeId, String>,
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

struct DeliveryHandler {
    provider: Arc<KitesurfNetProvider>,
    pending_redraw: Arc<AtomicBool>,
    kind: &'static str,
    url: String,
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
    /// Create an empty document container with the given font registry.
    pub fn new(fonts: FontRegistry) -> Self {
        Self::from_document(Document::new(), fonts)
    }

    /// Wrap an existing document and font registry.
    pub fn from_document(dom: Document, fonts: FontRegistry) -> Self {
        let mut text = TextContext::new();
        text.fonts = fonts;
        let style_epoch = dom.style_text_epoch();
        Self {
            dom,
            text,
            layout: LayoutEngine::new(),
            paint: DisplayListBuilder::new(),
            images: FxHashMap::default(),
            image_cache: FxHashMap::default(),
            image_cache_urls: FxHashSet::default(),
            canvas_images: FxHashMap::default(),
            iframe_images: FxHashMap::default(),
            svg_snapshots: FxHashMap::default(),
            svg_snapshot_hashes: FxHashMap::default(),
            svg_id_prefixes: FxHashMap::default(),
            pending_images: FxHashMap::default(),
            image_node_urls: FxHashMap::default(),
            pending_background_images: FxHashSet::default(),
            pending_svg_images: FxHashSet::default(),
            svg_image_refs: FxHashMap::default(),
            svg_image_cached_hrefs: FxHashSet::default(),
            requested_stylesheets: FxHashSet::default(),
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
            scroll_damage_nodes: Vec::new(),
            scroll_watch: Vec::new(),
            background_attachment_changed: false,
            net_provider: None,
            pending_critical_resources: 0,
            pending_font_faces: Vec::new(),
            declared_font_faces: Vec::new(),
            seen_font_faces: FxHashSet::default(),
            loaded_stylesheets: FxHashMap::default(),
            loaded_stylesheet_css: FxHashMap::default(),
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
        let detached = !self.dom.is_in_document(node);
        let prior = if detached {
            self.dom.take_damage()
        } else {
            Damage::NONE
        };
        let ok = self.dom.set_text(node, text);
        if ok {
            if detached {
                let _ = self.dom.take_damage();
                self.dom.mark_damage(prior);
            }
            self.note_non_latin_text_if_needed(node, text);
        }
        ok
    }

    /// Append text to a text node and record non-Latin writes.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let detached = !self.dom.is_in_document(node);
        let prior = if detached {
            self.dom.take_damage()
        } else {
            Damage::NONE
        };
        let ok = self.dom.append_text_in_place(node, extra);
        if ok {
            if detached {
                let _ = self.dom.take_damage();
                self.dom.mark_damage(prior);
            }
            self.note_non_latin_text_if_needed(node, extra);
        }
        ok
    }

    /// Detach `node` and drop resource state for its subtree.
    pub fn detach_node(&mut self, node: NodeId) {
        let had_style = self.subtree_has_active_style_sheet(node);
        self.on_subtree_detached(node);
        self.dom.detach_node(node);
        if had_style {
            self.flush_style_invalidations();
        }
    }

    /// Remove and free `node`'s subtree, dropping its resource state first.
    pub fn remove_node(&mut self, node: NodeId) {
        let had_style = self.subtree_has_active_style_sheet(node);
        self.on_subtree_detached(node);
        self.dom.remove_node(node);
        self.dom.release_scratch();
        if had_style {
            self.flush_style_invalidations();
        }
    }

    fn subtree_has_active_style_sheet(&self, root: NodeId) -> bool {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let active = self.dom.element(id).is_some_and(|el| {
                el.ns.is_html()
                    && &*el.local_name == "style"
                    && el.flags & wave_dom::element::EL_HAS_STYLESHEET != 0
            });
            if active {
                return true;
            }
            stack.extend(self.child_nodes(id));
        }
        false
    }

    fn flush_style_invalidations(&mut self) {
        let _ = self.dom.resolve_styles_at(self.last_resolve_now);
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
        let resolved = Url::parse(base_url)
            .ok()
            .filter(|url| !url.cannot_be_a_base())
            .unwrap_or_else(|| Url::parse(DEFAULT_BASE_URL).expect("static URL must parse"));
        let viewport = Viewport {
            width: width.max(1) as f32,
            height: height.max(1) as f32,
            hidpi_scale: 1.0,
        };
        let dom = Document::parse_html_parts_deferred(parts, resolved, viewport, scripting);
        let mut doc =
            Self::from_document_with(dom, fonts, net_provider, pending_redraw, dims_only_images);
        doc.dom.set_color_scheme(dark);
        doc.scan_initial_resources();
        doc.handle_messages();
        doc
    }

    /// Append a user-agent stylesheet to the document cascade.
    pub fn add_ua_stylesheet(&mut self, css: &str) {
        self.dom.add_ua_stylesheet(css);
    }

    /// Set viewport dimensions, device scale, and color scheme preference.
    pub fn set_viewport_with_scale(&mut self, width: f32, height: f32, scale: f32, dark: bool) {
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
    }

    /// Store the terminal cell rounding grid.
    pub fn set_round_grid(&mut self, cw: f32, ch: f32) {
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
    pub fn pending_image_nodes(&self, url: &str) -> &[NodeId] {
        self.pending_images.get(url).map_or(&[], Vec::as_slice)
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
        self.image_cache_urls.contains(url)
    }

    /// Whether `node` is waiting on an in-flight image.
    pub fn node_has_pending_image(&self, node: NodeId) -> bool {
        self.pending_images
            .values()
            .any(|waiting| waiting.contains(&node))
    }

    /// Natural dimensions for a loaded image node.
    pub fn image_natural_size(&self, node: NodeId) -> Option<(u32, u32)> {
        match self.images.get(&node)? {
            CoreImageData::Raster { width, height, .. } => Some((*width, *height)),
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
                Some((to_u32(w), to_u32(h)))
            }
        }
    }

    /// Consume the background-attachment changed flag.
    pub fn take_background_attachment_changed(&mut self) -> bool {
        std::mem::take(&mut self.background_attachment_changed)
    }

    /// Drop stale style snapshots after a cascade panic.
    pub fn clear_style_snapshots(&mut self) {}

    /// Restyle the whole tree after a cascade panic.
    pub fn recover_from_layout_panic(&mut self) {
        let root = self.dom.root();
        self.dom
            .set_restyle_hint(root, RestyleHint::restyle_subtree());
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Record damage, attributing changed inner scroll offsets to their containers.
    pub(crate) fn mark_damage(&mut self, damage: Damage) {
        if damage == Damage::PAINT {
            self.record_changed_scrolls();
        }
        self.dom.mark_damage(damage);
    }

    fn record_changed_scrolls(&mut self) {
        if self.scroll_watch.is_empty() {
            return;
        }
        let scroll = self.layout.scroll();
        for entry in &mut self.scroll_watch {
            let current = scroll.get(entry.fragment);
            if (current.x - entry.offset.x).abs() <= 0.001
                && (current.y - entry.offset.y).abs() <= 0.001
            {
                continue;
            }
            entry.offset = current;
            if !self.scroll_damage_nodes.contains(&entry.node) {
                self.scroll_damage_nodes.push(entry.node);
            }
        }
    }

    fn refresh_scroll_watch(&mut self) {
        let mut watch = Vec::new();
        let root = self.layout.fragments().root();
        let Some(root) = root else {
            self.scroll_watch = watch;
            return;
        };
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(fragment) = self.layout.fragments().get(id) else {
                continue;
            };
            let mut child = fragment.first_child;
            while let Some(child_id) = child {
                child = self
                    .layout
                    .fragments()
                    .get(child_id)
                    .and_then(|node| node.next_sibling);
                stack.push(child_id);
            }
            if id == root || !fragment.clips_overflow() {
                continue;
            }
            let Some(node) = fragment.node_id else {
                continue;
            };
            let offset = self.layout.scroll().get(id);
            watch.push(ScrollWatchEntry {
                node,
                fragment: id,
                offset,
            });
        }
        self.scroll_watch = watch;
    }

    /// Resolve styles at timeline time `now` and record layout damage flags.
    pub fn resolve_style(&mut self, now: f64) -> bool {
        self.last_resolve_now = now;
        let had_font_invalidation = self.pending_font_invalidation;
        let previous_had_damage = !self.pending_summary_damage.is_empty();
        let replaced_dirty = self.replaced_layout_dirty;
        let style_dirty =
            collect_dirty_nodes(&self.dom, STYLE_DIRTY_BITS, wave_dom::NODE_STYLE_DIRTY);
        let layout_dirty_nodes =
            collect_dirty_nodes(&self.dom, LAYOUT_DIRTY_BITS, wave_dom::NODE_LAYOUT_DIRTY);
        let mut old_styles = Vec::new();
        let mut has_untracked_mutation = false;
        for &id in &style_dirty {
            if self.dom.element(id).is_none() {
                has_untracked_mutation = true;
                continue;
            }
            if let Some(style) = self.dom.computed_style(id) {
                old_styles.push((id, style, box_pseudo_styles(&self.dom, id)));
            } else {
                has_untracked_mutation = true;
            }
        }
        self.reconcile_link_stylesheets();
        let font_generation = crate::resources::fonts::stylo_font_metrics_generation();
        if self.stylo_font_metrics_used && self.stylo_font_metrics_generation != font_generation {
            self.dom.request_full_restyle();
        }
        self.dom.resolve_styles_at(now);
        self.stylo_font_metrics_used = crate::resources::fonts::take_stylo_font_metrics_used();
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
        let svg_changed = self.refresh_inline_svg_snapshots();
        let marker_images_changed = self.discover_css_images();
        let mut damage = self.dom.damage();
        if replaced_dirty {
            damage.insert(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        let mut changed_nodes = Vec::new();
        let mut paint_nodes = Vec::new();
        let mut ink_nodes = Vec::new();
        let mut layout_style_changed = svg_changed || marker_images_changed;
        for (id, old, old_pseudos) in old_styles {
            let Some(new) = self.dom.computed_style(id) else {
                continue;
            };
            let new_pseudos = box_pseudo_styles(&self.dom, id);
            if old_pseudos
                .iter()
                .zip(&new_pseudos)
                .any(|(old, new)| pseudo_style_changed(old.as_deref(), new.as_deref()))
            {
                changed_nodes.push(id);
                layout_style_changed = true;
                continue;
            }
            match classify_style_change(&old, &new) {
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
        let style_dirty_set: FxHashSet<NodeId> = style_dirty.into_iter().collect();
        let post_layout_dirty =
            collect_dirty_nodes(&self.dom, LAYOUT_DIRTY_BITS, wave_dom::NODE_LAYOUT_DIRTY);
        let layout_from_style_only = (!layout_dirty_nodes.is_empty()
            || !post_layout_dirty.is_empty())
            && !has_untracked_mutation
            && layout_dirty_nodes
                .iter()
                .all(|id| style_dirty_set.contains(id))
            && post_layout_dirty
                .iter()
                .all(|id| style_dirty_set.contains(id))
            && !damage.contains(Damage::COUNTERS)
            && !damage.contains(Damage::SLOTS)
            && !layout_style_changed
            && !replaced_dirty
            && !had_font_invalidation;
        let mut refined = damage;
        if layout_from_style_only {
            refined
                .remove(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS);
            refined.insert(Damage::PAINT);
        }
        // A control's checked state paints without a style change, so name the marked nodes.
        if refined == Damage::PAINT && paint_nodes.is_empty() && ink_nodes.is_empty() {
            paint_nodes = layout_dirty_nodes
                .iter()
                .copied()
                .filter(|&id| self.dom.element(id).is_some())
                .collect();
            changed_nodes = paint_nodes.clone();
        }
        if replaced_dirty {
            self.layout.release_scratch();
        }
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
            self.dom.mark_damage(refined);
        }
        self.background_attachment_changed = damage.contains(Damage::STYLE) || construct;
        self.last_resolve_had_construct_damage = construct;
        self.last_resolve_layout_changed = layout_changed;
        if !refined.is_empty() || !previous_had_damage {
            self.last_resolve_changed_nodes.extend(changed_nodes);
            self.last_resolve_paint_nodes.extend(paint_nodes);
            self.last_resolve_ink_nodes.extend(ink_nodes);
        }
        layout_changed || construct
    }

    /// Run a style-only resolve pass and start demanded font faces.
    pub fn resolve_style_only(&mut self, now: f64) -> bool {
        self.handle_messages();
        if self.has_pending_critical_resources() {
            return false;
        }
        if self.dom.node_count() <= 1 {
            return false;
        }
        self.dom.flush_slot_assignments();
        self.resolve_style(now);
        self.flush_needed_font_faces();
        true
    }

    /// Run incremental layout without resolving styles again.
    pub fn layout_only(&mut self) {
        self.layout
            .layout_document_incremental(&mut self.dom, &mut self.text);
        self.note_generated_text();
        self.replaced_layout_dirty = false;
        self.refresh_scroll_watch();
    }

    /// Resolve styles and run incremental layout.
    pub fn resolve_layout(&mut self, now: f64) {
        let _ = self.resolve_style(now);
        self.layout_only();
        self.settle_container_queries(now);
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
                let tree = self.layout.fragments();
                for node in nodes {
                    let Some(&frag_id) = tree.fragments_for_node(node).first() else {
                        continue;
                    };
                    let Some(fragment) = tree.get(frag_id) else {
                        continue;
                    };
                    let rect = fragment.content_rect(tree);
                    entries.push((node, rect.width.max(0.0), rect.height.max(0.0)));
                }
            }
            let changed = self.dom.set_container_sizes(&entries);
            if changed.is_empty() {
                break;
            }
            for node in changed {
                self.dom
                    .set_restyle_hint(node, RestyleHint::restyle_subtree());
            }
            let _ = self.resolve_style(now);
            self.layout_only();
        }
    }

    /// Resolve styles and force a full layout pass without cached subtrees.
    pub fn resolve_layout_full(&mut self, now: f64) {
        let _ = self.resolve_style(now);
        self.dom.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT);
        self.layout.release_scratch();
        self.layout_only();
        self.settle_container_queries(now);
        self.last_resolve_had_construct_damage = true;
        self.last_resolve_layout_changed = true;
    }

    /// Update the document viewport dimensions.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        let old = self.dom.viewport();
        let hidpi_scale = old.hidpi_scale;
        self.dom.set_viewport(Viewport {
            width,
            height,
            hidpi_scale,
        });
        if old.width != width || old.height != height {
            self.refresh_responsive_images();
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
                if !(el.ns.is_html() && &*el.local_name == "img") {
                    return None;
                }
                let has_srcset = self.dom.attr(id, &local_name!("srcset")).is_some();
                let in_picture = self
                    .dom
                    .links(id)
                    .and_then(|links| links.parent)
                    .is_some_and(|parent| {
                        self.dom
                            .element(parent)
                            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "picture")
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
    }

    /// Drop a cached iframe bitmap.
    pub fn clear_iframe_image(&mut self, node: NodeId) {
        self.iframe_images.remove(&node);
    }

    /// Store an inline SVG snapshot keyed by its DOM node.
    pub fn set_svg_snapshot(&mut self, node: NodeId, tree: Arc<usvg::Tree>) {
        self.svg_snapshots.insert(node, tree);
    }

    /// Synthetic id stamped on `node` inside the inline SVG rooted at `host`.
    pub fn svg_synthetic_id(&self, host: NodeId, node: NodeId) -> String {
        let prefix = self
            .svg_id_prefixes
            .get(&host)
            .map_or(crate::svg_snapshot::SYNTHETIC_ID_PREFIX, String::as_str);
        crate::svg_snapshot::synthetic_id(prefix, node)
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
            let critical = self.link_media_matches(node);
            self.dom.set_linked_stylesheet_url(node, &resolved);
            self.pending_link_stylesheets
                .insert(node, (resolved.clone(), critical));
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
        if self.image_cache_urls.contains(&resolved)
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
        self.svg_image_refs
            .entry(resolved.clone())
            .or_default()
            .push((root, raw.to_string()));
        if self.svg_image_cached_hrefs.contains(raw) {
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
        if !self.dom.is_in_document(svg_root)
            || !crate::svg_snapshot::is_inline_svg_root(&self.dom, svg_root)
        {
            return;
        }
        self.svg_image_refs.retain(|_, refs| {
            refs.retain(|(root, _)| *root != svg_root);
            !refs.is_empty()
        });
        let mut hrefs = Vec::new();
        let mut stack = vec![svg_root];
        while let Some(id) = stack.pop() {
            stack.extend(self.child_nodes(id));
            let is_image = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns.is_svg() && &*el.local_name == "image");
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
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "img");
        if !is_img {
            return;
        }
        let resolved = self
            .select_image_url(node)
            .and_then(|raw| self.resolve_url(&raw));
        let Some(resolved) = resolved else {
            self.remove_pending_image_node(node);
            self.clear_image_for_node(node);
            return;
        };
        let same_url = self.image_node_urls.get(&node) == Some(&resolved);
        let already_loaded = self.images.contains_key(&node);
        let already_pending = self
            .pending_images
            .get(&resolved)
            .is_some_and(|waiting| waiting.contains(&node));
        if same_url && (already_loaded || already_pending) {
            return;
        }
        self.remove_pending_image_node(node);
        if let Some(cached) = self.image_cache.get(&resolved).cloned() {
            self.image_node_urls.insert(node, resolved.clone());
            self.apply_image_to_node(&resolved, node, cached, 0);
            return;
        }
        let pending_exists = self.pending_images.contains_key(&resolved)
            || self.pending_background_images.contains(&resolved)
            || self.pending_svg_images.contains(&resolved);
        self.image_node_urls.insert(node, resolved.clone());
        self.images.remove(&node);
        self.pending_images
            .entry(resolved.clone())
            .or_default()
            .push(node);
        self.set_image_placeholder(node, &resolved);
        if !pending_exists {
            self.fetch_resource(resolved, "Image", Some(node), None);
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
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "picture");
        if !is_picture {
            return;
        }
        let mut child = self.dom.links(parent).and_then(|links| links.first_child);
        while let Some(id) = child {
            child = self.dom.links(id).and_then(|links| links.next_sibling);
            let is_img = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns.is_html() && &*el.local_name == "img");
            if is_img {
                self.load_image_for_node(id);
                return;
            }
        }
    }

    fn remove_pending_image_node(&mut self, node: NodeId) {
        self.pending_images.retain(|_, waiting| {
            waiting.retain(|&id| id != node);
            !waiting.is_empty()
        });
    }

    fn clear_image_for_node(&mut self, node: NodeId) {
        self.image_node_urls.remove(&node);
        self.images.remove(&node);
        if let Some(slot) = self.dom.replaced_mut(node) {
            *slot = None;
        }
        self.replaced_layout_dirty = true;
        self.dom.mark_node_dirty(node, false, true);
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    fn select_image_url(&self, target: NodeId) -> Option<String> {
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
        let height = if viewport.height > 0.0 {
            viewport.height
        } else {
            720.0
        };
        let print_media = self.dom.is_print_media();
        let dark = self.dom.is_dark_color_scheme();
        if let Some(candidate) =
            self.picture_source_candidate(target, width, height, print_media, dark, dpr)
        {
            return Some(candidate);
        }
        if let Some(srcset) = self.dom.attr(target, &local_name!("srcset")) {
            let sizes = self.dom.attr(target, &local_name!("sizes"));
            if let Some(candidate) = pick_srcset_candidate_for_viewport(
                srcset,
                sizes,
                width,
                height,
                print_media,
                dark,
                dpr,
            ) {
                return Some(candidate);
            }
        }
        self.dom
            .attr(target, &local_name!("src"))
            .filter(|src| !src.is_empty())
            .map(str::to_string)
    }

    fn picture_source_candidate(
        &self,
        target: NodeId,
        width: f32,
        height: f32,
        print_media: bool,
        dark: bool,
        dpr: f32,
    ) -> Option<String> {
        let parent = self.dom.links(target)?.parent?;
        let is_picture = self
            .dom
            .element(parent)
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "picture");
        if !is_picture {
            return None;
        }
        let img_sizes = self.dom.attr(target, &local_name!("sizes"));
        let mut child = self.dom.links(parent).and_then(|links| links.first_child);
        while let Some(id) = child {
            if id == target {
                break;
            }
            child = self.dom.links(id).and_then(|links| links.next_sibling);
            let is_source = self
                .dom
                .element(id)
                .is_some_and(|el| el.ns.is_html() && &*el.local_name == "source");
            if !is_source {
                continue;
            }
            if let Some(ty) = self.dom.attr(id, &local_name!("type")) {
                if !is_supported_picture_source_type(ty) {
                    continue;
                }
            }
            if let Some(media) = self.dom.attr(id, &local_name!("media")) {
                if !media_query_matches(Some(media), width, height, print_media, dark) {
                    continue;
                }
            }
            let Some(srcset) = self.dom.attr(id, &local_name!("srcset")) else {
                continue;
            };
            let sizes = self.dom.attr(id, &local_name!("sizes")).or(img_sizes);
            if let Some(candidate) = pick_srcset_candidate_for_viewport(
                srcset,
                sizes,
                width,
                height,
                print_media,
                dark,
                dpr,
            ) {
                return Some(candidate);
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
    pub fn flush_needed_font_faces(&mut self) {
        if self.pending_font_faces.is_empty() {
            return;
        }
        let mut active_text = String::new();
        let mut demands = Vec::new();
        let mut marker_chars = MarkerChars::new(&self.dom);
        let mut marker_demands = Vec::new();
        for (id, links) in self.dom.iter_nodes() {
            if !self.dom.is_in_document(id) {
                continue;
            }
            match links.kind {
                NodeKind::Text => {
                    if self.text_node_renders(id) {
                        if let Some(value) = self.dom.text(id) {
                            active_text.push_str(value);
                        }
                    }
                }
                NodeKind::Element
                    if self.element_renders(id) && !self.in_display_none_subtree(id) =>
                {
                    self.collect_element_font_demands(id, &mut active_text, &mut demands);
                    self.collect_marker_font_demand(id, &mut marker_chars, &mut marker_demands);
                }
                _ => {}
            }
        }
        // A demand asks only whether any or all characters are covered, and every element makes
        // one, so each of them would otherwise read the whole text of the page again.
        let mut seen = FxHashSet::default();
        active_text.retain(|ch| seen.insert(ch));
        for (families, style, weight, load_all) in demands {
            self.demand_families_in_order(&families, style, weight, &active_text, load_all);
        }
        for ((families, style, weight, load_all), chars) in marker_demands {
            if chars.is_empty() {
                continue;
            }
            let text: String = chars.into_iter().collect();
            self.demand_families_in_order(&families, style, weight, &text, load_all);
        }
    }

    fn collect_element_font_demands(
        &self,
        id: NodeId,
        active_text: &mut String,
        out: &mut Vec<FontDemand>,
    ) {
        if let Some(computed) = self.dom.primary_styles(id) {
            let style = extract_box_style(&computed);
            if style.display != DisplayMode::None {
                out.extend(font_demand(&style));
            }
        }
        let Some(el) = self.dom.element(id) else {
            return;
        };
        let data = el.stylo_data.borrow();
        for pseudo in BOX_PSEUDOS {
            let Some(cv) = data.styles.pseudos.get(&pseudo) else {
                continue;
            };
            let style = extract_box_style(cv);
            if style.display == DisplayMode::None || style.content_none() {
                continue;
            }
            let text = pseudo_content_text(&style);
            if text.is_empty() && !pseudo.is_first_letter() {
                continue;
            }
            active_text.push_str(&text);
            out.extend(font_demand(&style));
        }
    }

    /// A marker asks with its own characters, because the page's text would pick other subsets.
    /// Markers in one font share an entry, so a long list asks once instead of once per item.
    fn collect_marker_font_demand(
        &self,
        id: NodeId,
        marker_chars: &mut MarkerChars<'_>,
        out: &mut Vec<(FontDemand, FxHashSet<char>)>,
    ) {
        let Some(marker) = self.dom.probe_pseudo_style(id, PseudoElement::Marker) else {
            return;
        };
        let Some(item) = self.dom.primary_styles(id) else {
            return;
        };
        let style = extract_box_style(&marker);
        let Some(demand) = font_demand(&style) else {
            return;
        };
        let known = out.iter().position(|(other, _)| *other == demand);
        let index = known.unwrap_or_else(|| {
            out.push((demand, FxHashSet::default()));
            out.len() - 1
        });
        marker_chars.add(&item, &marker, &style, &mut out[index].1);
    }

    fn text_node_renders(&self, id: NodeId) -> bool {
        let mut current = self.dom.links(id).and_then(|links| links.parent);
        while let Some(node) = current {
            if let Some(el) = self.dom.element(node) {
                if el.ns.is_html()
                    && matches!(
                        &*el.local_name,
                        "script" | "style" | "noscript" | "template" | "title" | "head"
                    )
                {
                    return false;
                }
                if let Some(styles) = self.dom.primary_styles(node) {
                    if extract_box_style(&styles).display == DisplayMode::None {
                        return false;
                    }
                }
            }
            current = self.dom.links(node).and_then(|links| links.parent);
        }
        true
    }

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
        let mut first = true;
        for family in families {
            let family_lc = family.to_ascii_lowercase();
            let outcome = self.demand_font_family(family, &family_lc, style, weight, text, first);
            if outcome != FamilyDemandOutcome::Absent && !load_all {
                break;
            }
            first = false;
        }
    }

    fn demand_font_family(
        &mut self,
        family: &str,
        family_lc: &str,
        style: FontStyle,
        weight: u16,
        text: &str,
        allow_empty: bool,
    ) -> FamilyDemandOutcome {
        let italic = matches!(style, FontStyle::Italic | FontStyle::Oblique(_));
        let family_declared = self.declared_styles(family_lc);
        if !family_declared.is_empty() {
            let mut keys = Vec::new();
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
            self.fetch_pending_keys(&keys);
            if pending_selected {
                return FamilyDemandOutcome::Pending;
            }
            if self.family_registered(family)
                && self.registered_family_covers(family, weight, style, text)
            {
                return FamilyDemandOutcome::Covered;
            }
            return FamilyDemandOutcome::Absent;
        }
        if self.family_registered(family)
            && self.registered_family_covers(family, weight, style, text)
        {
            return FamilyDemandOutcome::Covered;
        }
        FamilyDemandOutcome::Absent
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
    }

    fn element_renders(&self, id: NodeId) -> bool {
        let Some(el) = self.dom.element(id) else {
            return false;
        };
        if !el.ns.is_html() {
            return true;
        }
        !matches!(
            &*el.local_name,
            "script" | "style" | "noscript" | "template" | "title" | "head"
        )
    }

    fn in_display_none_subtree(&self, id: NodeId) -> bool {
        let mut current = Some(id);
        while let Some(node) = current {
            if let Some(styles) = self.dom.primary_styles(node) {
                if extract_box_style(&styles).display == DisplayMode::None {
                    return true;
                }
            }
            current = self.dom.links(node).and_then(|links| links.parent);
        }
        false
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

    /// Mark font-relative styles and SVG snapshots dirty after font changes.
    pub fn fonts_upgraded(&mut self) {
        self.pending_font_invalidation = true;
        self.text.fonts = crate::resources::fonts::clone_wave_font_registry();
        self.text.release_scratch();
        self.layout.release_scratch();
        let nodes: Vec<NodeId> = self.dom.iter_nodes().map(|(id, _)| id).collect();
        for node in nodes {
            if self.dom.element(node).is_some() {
                self.dom
                    .set_restyle_hint(node, RestyleHint::restyle_subtree());
            } else {
                self.dom.mark_node_dirty(node, false, true);
            }
        }
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        let svg_nodes: Vec<NodeId> = self.svg_snapshots.keys().copied().collect();
        self.refresh_svg_snapshots(svg_nodes, true);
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
        let in_ranges = |ch: char| {
            let cp = ch as u32;
            ranges.iter().any(|&(start, end)| cp >= start && cp <= end)
        };
        if self.layout.boxes().synthetic_non_ascii().any(in_ranges) {
            return true;
        }
        let ascii_misses = ranges.iter().all(|&(start, _)| start > 0x7F);
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Text {
                continue;
            }
            let Some(text) = self.dom.text(id) else {
                continue;
            };
            if ascii_misses && text.is_ascii() {
                continue;
            }
            if text.chars().any(in_ranges) {
                return true;
            }
        }
        false
    }

    /// Serialize and re-parse an inline `<svg>` snapshot.
    pub fn refresh_svg_snapshot(&mut self, node: NodeId) {
        self.refresh_svg_snapshots(vec![node], true);
    }

    /// Choosing the id prefix reads the whole document and refreshing a snapshot adds no ids to
    /// it, so a page full of icons chooses one prefix for all of them on each resolve.
    fn refresh_svg_snapshots(&mut self, nodes: Vec<NodeId>, force: bool) -> bool {
        if nodes.is_empty() {
            return false;
        }
        let prefix = crate::svg_snapshot::choose_id_prefix(&self.dom);
        let mut changed = false;
        for node in nodes {
            changed |= self.refresh_svg_snapshot_inner(node, force, &prefix);
        }
        changed
    }

    fn refresh_svg_snapshot_inner(&mut self, node: NodeId, force: bool, prefix: &str) -> bool {
        let Some(element) = self.dom.element(node) else {
            return false;
        };
        if !element.ns.is_svg() || &*element.local_name != "svg" {
            return false;
        }
        let source = crate::svg_snapshot::serialize_inline_svg(&self.dom, node, prefix);
        let hash = crate::paint::scene_record::fx_hash_u64(source.as_bytes());
        if !force && self.svg_snapshot_hashes.get(&node).copied() == Some(hash) {
            return false;
        }
        let Ok(parsed) = crate::svg_snapshot::parse_svg_data(source.as_bytes(), None) else {
            return false;
        };
        self.svg_id_prefixes.insert(node, prefix.to_string());
        self.svg_snapshot_hashes.insert(node, hash);
        let tree = parsed.tree;
        self.svg_snapshots.insert(node, tree.clone());
        let snapshot = SvgSnapshot {
            tree: Some((*tree).clone()),
            natural_width: parsed.natural_width,
            natural_height: parsed.natural_height,
            aspect_ratio: parsed.aspect_ratio,
            source_hash: hash,
        };
        if let Some(slot) = self.dom.replaced_mut(node) {
            *slot = Some(Box::new(ReplacedData::Svg(Box::new(snapshot))));
        }
        self.dom.mark_node_dirty(node, false, true);
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.refresh_svg_image_refs(node);
        true
    }

    fn refresh_inline_svg_snapshots(&mut self) -> bool {
        let roots: Vec<NodeId> = self
            .dom
            .iter_nodes()
            .filter_map(|(id, links)| {
                if links.kind != NodeKind::Element {
                    return None;
                }
                crate::svg_snapshot::is_inline_svg_root(&self.dom, id).then_some(id)
            })
            .collect();
        self.refresh_svg_snapshots(roots, false)
    }

    /// Deliver a fetched stylesheet and queue its imports and font faces.
    pub fn deliver_stylesheet(&mut self, node_id: Option<NodeId>, url: &str, css: &str) {
        if let Some(node) = node_id {
            let media = self
                .dom
                .attr(node, &local_name!("media"))
                .map(str::to_string);
            self.dom.set_linked_stylesheet_url(node, url);
            self.dom.add_linked_stylesheet(node, css, media.as_deref());
            let index = self.dom.author_stylesheets().count().saturating_sub(1);
            self.loaded_stylesheets.insert(node, index);
            self.loaded_stylesheet_css.insert(node, css.to_string());
            self.loaded_stylesheet_media.insert(node, media);
        } else {
            self.dom.add_author_stylesheet(css);
        }
        self.queue_font_faces_from_document();
        self.request_css_imports(url, css);
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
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
        let waiting = self.pending_images.remove(url).unwrap_or_default();
        let background = self.pending_background_images.remove(url);
        self.pending_svg_images.remove(url);
        let svg_refs = self.svg_image_refs.get(url).cloned().unwrap_or_default();
        if !svg_refs.is_empty() {
            if !bytes.is_empty() {
                self.cache_svg_image_delivery(url, &svg_refs, bytes);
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
        self.image_cache_urls.insert(url.to_string());
        self.image_cache.insert(url.to_string(), data.clone());
        if background || node_id.is_none() {
            self.dom
                .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        for node in waiting {
            self.apply_image_to_node(url, node, data.clone(), resource_key);
        }
    }

    fn cache_svg_image_delivery(&mut self, url: &str, refs: &[(NodeId, String)], bytes: &[u8]) {
        crate::svg_snapshot::cache_svg_image_bytes(url, bytes);
        self.svg_image_cached_hrefs.insert(url.to_string());
        let mut roots = Vec::new();
        for (root, raw) in refs {
            crate::svg_snapshot::cache_svg_image_bytes(raw, bytes);
            self.svg_image_cached_hrefs.insert(raw.clone());
            if !roots.contains(root) {
                roots.push(*root);
            }
        }
        for root in roots {
            if self.dom.is_in_document(root) {
                self.refresh_svg_snapshot(root);
            }
        }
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
                if rgba_fits((width, height), MAX_IMAGE_RGBA_BYTES) {
                    return Some(CoreImageData::Raster {
                        hash,
                        width,
                        height,
                        rgba: Arc::new(bytes.to_vec()),
                    });
                }
                return None;
            }
        }
        let (width, height, rgba) = decode_raster(bytes)?;
        Some(CoreImageData::Raster {
            hash,
            width,
            height,
            rgba: Arc::new(rgba),
        })
    }

    /// Deliver and register a font face for `family`.
    pub fn deliver_font(&mut self, family: &str, bytes: Vec<u8>) {
        if family.is_empty() {
            return;
        }
        if bytes.is_empty() {
            if self.family_registered(family) {
                self.pending_font_invalidation = true;
            }
            return;
        }
        let ok = crate::resources::fonts::register_delivered_font(
            &mut self.text.fonts,
            family,
            bytes,
            None,
        );
        if ok {
            self.fonts_upgraded();
        }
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
            if self.family_registered(family) {
                self.pending_font_invalidation = true;
            }
            return;
        }
        let ok = crate::resources::fonts::register_delivered_font(
            &mut self.text.fonts,
            family,
            bytes,
            descriptors,
        );
        if ok {
            crate::resources::fonts::note_delivered_author_face(url, family, weight, style_name);
            self.fonts_upgraded();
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
                let css = String::from_utf8_lossy(&delivery.bytes).into_owned();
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
            url: url.clone(),
            node_id,
            font_family,
            font_descriptors,
        });
        if let Some(provider) = self.net_provider.as_ref() {
            provider.fetch(0, request, handler);
        }
    }

    /// Scan initial link, image, and inline SVG nodes and queue their resources.
    pub fn scan_initial_resources(&mut self) {
        self.dom.refresh_base_url();
        let nodes: Vec<NodeId> = self.dom.iter_nodes().map(|(id, _)| id).collect();
        for node in nodes {
            if !self.dom.is_in_document(node) {
                continue;
            }
            let Some(element) = self.dom.element(node) else {
                continue;
            };
            if element.ns.is_html() && &*element.local_name == "link" {
                self.scan_link_node(node);
            } else if element.ns.is_html() && &*element.local_name == "img" {
                self.scan_img_node(node);
            } else if element.ns.is_svg()
                && &*element.local_name == "svg"
                && crate::svg_snapshot::is_inline_svg_root(&self.dom, node)
            {
                self.refresh_svg_snapshot(node);
            }
        }
        self.queue_font_faces_from_document();
        self.last_font_face_style_epoch = self.dom.style_text_epoch();
    }

    fn link_wants_stylesheet(&self, node: NodeId) -> bool {
        let Some(el) = self.dom.element(node) else {
            return false;
        };
        if !(el.ns.is_html() && &*el.local_name == "link") {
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

    fn link_media_matches(&self, node: NodeId) -> bool {
        let viewport = self.dom.viewport();
        media_query_matches(
            self.dom.attr(node, &local_name!("media")),
            viewport.width,
            viewport.height,
            self.dom.is_print_media(),
            self.dom.is_dark_color_scheme(),
        )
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
        self.loaded_stylesheet_css.remove(&node);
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
        let mut stack = vec![root];
        let mut detached = FxHashSet::default();
        while let Some(id) = stack.pop() {
            let children = self.child_nodes(id);
            stack.extend(children);
            self.take_pending_link(id);
            self.clear_loaded_link(id);
            detached.insert(id);
        }
        for &id in &detached {
            self.images.remove(&id);
            self.image_node_urls.remove(&id);
            self.canvas_images.remove(&id);
            self.iframe_images.remove(&id);
            self.svg_snapshots.remove(&id);
            self.svg_snapshot_hashes.remove(&id);
            self.svg_id_prefixes.remove(&id);
        }
        self.pending_images.retain(|_, waiting| {
            waiting.retain(|id| !detached.contains(id));
            !waiting.is_empty()
        });
        self.svg_image_refs.retain(|_, refs| {
            refs.retain(|(root, _)| !detached.contains(root));
            !refs.is_empty()
        });
    }

    /// Scan link, image, SVG, and text nodes in a subtree that just entered the document.
    pub fn scan_inserted_subtree(&mut self, root: NodeId) {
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
            let tag = self
                .dom
                .element(id)
                .map(|el| (el.ns.is_html(), el.ns.is_svg(), el.local_name.clone()));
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
                } else if html && &*name == "style" {
                    saw_style = true;
                } else if svg
                    && &*name == "svg"
                    && crate::svg_snapshot::is_inline_svg_root(&self.dom, id)
                {
                    self.refresh_svg_snapshot(id);
                }
            }
            stack.extend(children.into_iter().map(|child| (child, in_svg)));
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
            if self.dom.element(id).is_some_and(|el| el.ns.is_svg()) {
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
        let mut child = self.dom.links(id).and_then(|links| links.first_child);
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
        if !(el.ns.is_html() && &*el.local_name == "link") {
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
            if self.dom.linked_stylesheet_url(node) == Some(resolved.as_str()) {
                self.refresh_loaded_link_media(node, media);
                return;
            }
            self.clear_loaded_link(node);
        }
        let critical = self.link_media_matches(node);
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

    fn refresh_loaded_link_media(&mut self, node: NodeId, media: Option<String>) {
        if self.loaded_stylesheet_media.get(&node) == Some(&media) {
            return;
        }
        let Some(css) = self.loaded_stylesheet_css.get(&node).cloned() else {
            return;
        };
        self.dom.add_linked_stylesheet(node, &css, media.as_deref());
        let index = self.dom.author_stylesheets().count().saturating_sub(1);
        self.loaded_stylesheets.insert(node, index);
        self.loaded_stylesheet_media.insert(node, media);
    }

    /// Request the images that styles name. Returns whether a list marker gained its image: that
    /// changes boxes, so it has to happen here, between the cascade and layout.
    fn discover_css_images(&mut self) -> bool {
        let mut urls = Vec::new();
        let mut marker_urls: Vec<String> = Vec::new();
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            if let Some(styles) = self.dom.primary_styles(id) {
                collect_background_urls(&styles, &mut urls);
                if let Some(url) = marker_image_url(&styles) {
                    if marker_urls.last().is_none_or(|last| last != url) {
                        marker_urls.push(url.to_string());
                    }
                }
            }
            let Some(el) = self.dom.element(id) else {
                continue;
            };
            let data = el.stylo_data.borrow();
            for pseudo in BOX_PSEUDOS {
                if let Some(styles) = data.styles.pseudos.get(&pseudo) {
                    collect_background_urls(styles, &mut urls);
                }
            }
        }
        for url in urls {
            self.request_image_url(&url);
        }
        let mut markers_changed = false;
        for url in marker_urls {
            self.request_image_url(&url);
            if let Some(image) = self.image_cache.get(&url) {
                markers_changed |= self.dom.set_marker_image_size(&url, image.natural_size());
            }
        }
        markers_changed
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

    fn request_css_imports(&mut self, sheet_url: &str, css: &str) {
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
        for face in faces {
            let key = face.key();
            if self.seen_font_faces.insert(key.clone()) {
                self.pending_font_faces.push(face.clone());
                self.declared_font_faces.push(face);
                continue;
            }
            merge_face_ranges(&mut self.pending_font_faces, &key, &face.unicode_ranges);
            merge_face_ranges(&mut self.declared_font_faces, &key, &face.unicode_ranges);
        }
    }

    fn set_image_placeholder(&mut self, node: NodeId, url: &str) {
        let state = ImageResourceState {
            src: url.to_string(),
            natural_width: 0,
            natural_height: 0,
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
        url: &str,
        node: NodeId,
        data: CoreImageData,
        resource_key: u64,
    ) {
        let (natural_w, natural_h) = match &data {
            CoreImageData::Raster { width, height, .. } => (*width, *height),
            CoreImageData::Svg { width, height, .. } => (
                width.round().max(0.0) as u32,
                height.round().max(0.0) as u32,
            ),
        };
        let svg_snapshot = match &data {
            CoreImageData::Svg {
                hash,
                natural_width,
                natural_height,
                aspect_ratio,
                ..
            } => Some(SvgSnapshot {
                tree: None,
                natural_width: *natural_width,
                natural_height: *natural_height,
                aspect_ratio: *aspect_ratio,
                source_hash: *hash,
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
                src: url.to_string(),
                natural_width: natural_w,
                natural_height: natural_h,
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
        let mut targets = self.pending_images.remove(url).unwrap_or_default();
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
            if self.image_node_urls.get(&node).map(String::as_str) != Some(url) {
                continue;
            }
            let is_img = self
                .dom
                .element(node)
                .is_some_and(|el| el.ns.is_html() && &*el.local_name == "img");
            if !is_img {
                continue;
            }
            let state = ImageResourceState {
                src: url.to_string(),
                natural_width: 0,
                natural_height: 0,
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
    pub fn paint_into_recording_scene(
        &mut self,
        scene: &mut RecordingScene,
        clip: PhysicalRect,
        omit_bg: bool,
    ) {
        let viewport = self.dom.viewport();
        let root_scroll = self
            .layout
            .fragments()
            .root()
            .map_or(PhysicalPoint::default(), |root| {
                self.layout.scroll().get(root)
            });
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
            let mut sink = WaveRecordingSink::new_at_origin(
                scene,
                self,
                [f64::from(clip.x), f64::from(clip.y)],
            );
            builder.paint_document_with_resources(
                &self.dom,
                self.layout.fragments(),
                self.layout.scroll(),
                clip,
                &mut sink,
                Some(&provider),
            );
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

// Every demand reads its whole text, so tests count them to bound the work that a long page
// makes of one font.
#[cfg(test)]
thread_local! {
    pub(crate) static FONT_DEMANDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn collect_background_urls(styles: &style::properties::ComputedValues, urls: &mut Vec<String>) {
    let background = styles.get_background();
    collect_image_urls(&background.background_image.0, urls);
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

fn pseudo_content_text(style: &BoxStyle) -> String {
    let mut text = String::new();
    if let Some(value) = style.content_text() {
        text.push_str(value);
    }
    for piece in style.content_pieces() {
        if let ContentPiece::String(value) = piece {
            text.push_str(value);
        }
    }
    text
}

fn merge_face_ranges(
    faces: &mut [PendingFontFace],
    key: &(String, String, u16, u16, u8),
    ranges: &Option<Vec<(u32, u32)>>,
) {
    let Some(face) = faces.iter_mut().find(|face| &face.key() == key) else {
        return;
    };
    match (&mut face.unicode_ranges, ranges) {
        (Some(current), Some(added)) => {
            for &range in added {
                if !current.contains(&range) {
                    current.push(range);
                }
            }
        }
        (slot, None) => *slot = None,
        (None, _) => {}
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

fn media_query_matches(
    media: Option<&str>,
    width: f32,
    height: f32,
    print_media: bool,
    dark: bool,
) -> bool {
    let Some(raw) = media.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    raw.split(',')
        .any(|query| single_media_query_matches(query.trim(), width, height, print_media, dark))
}

fn single_media_query_matches(
    query: &str,
    width: f32,
    height: f32,
    print_media: bool,
    dark: bool,
) -> bool {
    let lower = query.to_ascii_lowercase();
    let mut rest = lower.as_str();
    let mut negate = false;
    if let Some(stripped) = rest.strip_prefix("not ") {
        negate = true;
        rest = stripped.trim();
    } else if let Some(stripped) = rest.strip_prefix("only ") {
        rest = stripped.trim();
    }
    let mut parts = rest.split(" and ");
    let first = parts.next().unwrap_or_default().trim();
    let mut matched = if first.starts_with('(') {
        media_condition_matches(first, width, height, dark)
    } else {
        match first {
            "all" => true,
            "screen" => !print_media,
            "print" => print_media,
            "" => true,
            _ => false,
        }
    };
    if matched {
        matched = parts.all(|part| media_condition_matches(part.trim(), width, height, dark));
    }
    if negate {
        !matched
    } else {
        matched
    }
}

fn media_condition_matches(condition: &str, width: f32, height: f32, dark: bool) -> bool {
    let inner = condition
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    let Some((name, value)) = inner.split_once(':') else {
        return true;
    };
    let name = name.trim().to_ascii_lowercase();
    let value = value.trim().to_ascii_lowercase();
    match name.as_str() {
        "prefers-color-scheme" => match value.as_str() {
            "dark" => dark,
            "light" => !dark,
            _ => false,
        },
        "orientation" => match value.as_str() {
            "portrait" => height >= width,
            "landscape" => width > height,
            _ => true,
        },
        _ => {
            let Some(px) = parse_css_length_px(&value, width) else {
                return true;
            };
            match name.as_str() {
                "min-width" => width >= px,
                "max-width" => width <= px,
                "width" => (width - px).abs() < 0.5,
                "min-height" => height >= px,
                "max-height" => height <= px,
                "height" => (height - px).abs() < 0.5,
                _ => true,
            }
        }
    }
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

fn pick_srcset_candidate(srcset: &str) -> Option<String> {
    let mut best: Option<(&str, SrcsetDescriptor)> = None;
    for (url, descriptor) in parse_srcset_entries(srcset) {
        let Some(descriptor) = descriptor else {
            continue;
        };
        let take = match (&best, descriptor) {
            (None, _) => true,
            (Some((_, SrcsetDescriptor::Density(_))), SrcsetDescriptor::Width(_)) => true,
            (Some((_, SrcsetDescriptor::Width(_))), SrcsetDescriptor::Density(_)) => false,
            (Some((_, SrcsetDescriptor::Width(previous))), SrcsetDescriptor::Width(value)) => {
                (value.len(), value) > (previous.len(), *previous)
            }
            (Some((_, SrcsetDescriptor::Density(previous))), SrcsetDescriptor::Density(value)) => {
                value > *previous
            }
        };
        if take {
            best = Some((url, descriptor));
        }
    }
    best.map(|(url, _)| url.to_string())
}

const MAX_CALC_NESTING: u32 = 8;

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
    let lower = trimmed.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("px") {
        let value = num.trim().parse::<f32>().ok()?;
        return value.is_finite().then_some(value);
    }
    if let Some(num) = lower.strip_suffix("vw") {
        let value = num.trim().parse::<f32>().ok()?;
        return value
            .is_finite()
            .then_some(viewport_width * (value / 100.0));
    }
    if let Some(num) = lower
        .strip_suffix("rem")
        .or_else(|| lower.strip_suffix("em"))
    {
        let value = num.trim().parse::<f32>().ok()?;
        return value.is_finite().then_some(value * 16.0);
    }
    None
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

fn parse_sizes_attribute(
    sizes: &str,
    width: f32,
    height: f32,
    print_media: bool,
    dark: bool,
) -> f32 {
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
        let matches = condition
            .is_none_or(|cond| media_query_matches(Some(cond), width, height, print_media, dark));
        if matches {
            return px;
        }
    }
    width
}

fn pick_srcset_candidate_for_viewport(
    srcset: &str,
    sizes: Option<&str>,
    width: f32,
    height: f32,
    print_media: bool,
    dark: bool,
    dpr: f32,
) -> Option<String> {
    let mut width_candidates: Vec<(&str, f64)> = Vec::new();
    let mut has_width = false;
    for (url, descriptor) in parse_srcset_entries(srcset) {
        if let Some(SrcsetDescriptor::Width(width_str)) = descriptor {
            has_width = true;
            if let Ok(value) = width_str.parse::<f64>() {
                width_candidates.push((url, value));
            }
        }
    }
    if !has_width || width_candidates.is_empty() {
        return pick_srcset_candidate(srcset);
    }
    let source_size = sizes.map_or(width, |sizes| {
        parse_sizes_attribute(sizes, width, height, print_media, dark)
    });
    let target_width = f64::from(source_size * dpr);
    let best_ge = width_candidates
        .iter()
        .filter(|(_, value)| *value >= target_width)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((url, _)) = best_ge {
        return Some((*url).to_string());
    }
    width_candidates
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(url, _)| (*url).to_string())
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
    while let Some(index) = rest.find("@import") {
        let after = &rest[index + "@import".len()..];
        let trimmed = after.trim_start();
        if let Some(after_url) = trimmed.strip_prefix("url(") {
            if let Some(end) = after_url.find(')') {
                let inner = after_url[..end].trim().trim_matches('"').trim_matches('\'');
                if !inner.is_empty() {
                    urls.push(inner.to_string());
                }
                rest = &after_url[end + 1..];
                continue;
            }
        }
        let quote = trimmed
            .chars()
            .next()
            .filter(|ch| *ch == '"' || *ch == '\'');
        if let Some(quote) = quote {
            let after_quote = &trimmed[1..];
            if let Some(end) = after_quote.find(quote) {
                let inner = &after_quote[..end];
                if !inner.is_empty() {
                    urls.push(inner.to_string());
                }
                rest = &after_quote[end + 1..];
                continue;
            }
        }
        rest = &rest[index + 1..];
    }
    urls
}

const STYLE_DIRTY_BITS: u8 = wave_dom::NODE_STYLE_DIRTY
    | wave_dom::NODE_STYLE_DESCENDANT_DIRTY
    | wave_dom::NODE_STYLE_SUBTREE_DIRTY;
const LAYOUT_DIRTY_BITS: u8 = wave_dom::NODE_LAYOUT_DIRTY | wave_dom::NODE_LAYOUT_DESCENDANT_DIRTY;

fn collect_dirty_nodes(dom: &Document, bits: u8, self_bit: u8) -> Vec<NodeId> {
    let root = dom.root();
    let Some(root_links) = dom.links(root) else {
        return Vec::new();
    };
    if root_links.flags & bits == 0 {
        return Vec::new();
    }
    let has_shadow_roots = dom.has_shadow_roots();
    let mut out = Vec::new();
    let mut stack = vec![(root, false)];
    while let Some((id, forced)) = stack.pop() {
        let Some(links) = dom.links(id) else {
            continue;
        };
        if !forced && links.flags & bits == 0 {
            continue;
        }
        let descend_all = forced
            || (bits & wave_dom::NODE_STYLE_SUBTREE_DIRTY != 0
                && links.flags & wave_dom::NODE_STYLE_SUBTREE_DIRTY != 0);
        if links.flags & self_bit != 0 || (descend_all && dom.element(id).is_some()) {
            out.push(id);
        }
        // Inherited values reach slotted nodes through their slot, so a restyled subtree takes
        // them from there. Taking them from the host as well would double the walk per host.
        let follow_slots = has_shadow_roots && descend_all;
        let mut child = links.first_child;
        while let Some(child_id) = child {
            let Some(child_links) = dom.links(child_id) else {
                break;
            };
            let in_slot = follow_slots && dom.assigned_slot(child_id).is_some();
            if !in_slot && (descend_all || child_links.flags & bits != 0) {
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
                .is_some_and(|links| descend_all || links.flags & bits != 0);
            if push_shadow {
                stack.push((shadow, descend_all));
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
enum StyleChange {
    None,
    Paint,
    Ink,
    Layout,
}

#[derive(Clone, Copy)]
struct ClassifiedLonghand {
    id: style::properties::LonghandId,
    struct_bit: u32,
    overflow: bool,
}

const CLASSIFIED_PROPERTIES: &str = concat!(
    "border.layout=-moz-float-edge,border-block-end-style,border-block-end-width,",
    "border-block-start-style,border-block-start-width,border-bottom-style,",
    "border-bottom-width,border-inline-end-style,border-inline-end-width,",
    "border-inline-start-style,border-inline-start-width,border-left-style,",
    "border-left-width,border-right-style,border-right-width,border-top-style,",
    "border-top-width,box-decoration-break;",
    "box.layout=-moz-orient,-moz-scrollbar-inset-block,-moz-scrollbar-inset-inline,",
    "-moz-top-layer,-servo-top-layer,alignment-baseline,baseline-shift,baseline-source,",
    "block-step-align,block-step-insert,block-step-round,block-step-size,break-after,",
    "break-before,break-inside,clear,contain,container-type,content-visibility,display,",
    "fit-tolerance,float,line-clamp,overflow-block,overflow-inline,overflow-x,overflow-y,",
    "position,reading-flow,reading-order,resize,scrollbar-gutter,shape-image-threshold,",
    "shape-margin,shape-outside,will-change,zoom;",
    "box.overflow=offset-anchor,offset-distance,offset-path,offset-position,offset-rotate,",
    "perspective,perspective-origin,rotate,scale,transform,transform-box,transform-origin,",
    "transform-style,translate;",
    "column.layout=column-count,column-fill,column-height,column-rule-width,column-span,",
    "column-width,column-wrap;",
    "counters.layout=content,counter-increment,counter-reset,counter-set;",
    "effects.overflow=backdrop-filter,box-shadow,clip,filter;",
    "font.layout=-moz-math-variant,-moz-min-font-size-ratio,-x-lang,-x-text-scale,",
    "font-family,font-feature-settings,font-kerning,font-language-override,",
    "font-optical-sizing,font-palette,font-size,font-size-adjust,font-style,",
    "font-synthesis-position,font-synthesis-small-caps,font-synthesis-style,",
    "font-synthesis-weight,font-variant-alternates,font-variant-caps,",
    "font-variant-east-asian,font-variant-emoji,font-variant-ligatures,",
    "font-variant-numeric,font-variant-position,font-variation-settings,font-weight,",
    "font-width,line-height,math-shift,math-style;",
    "inherited_box.layout=-moz-box-collapse,direction,dominant-baseline,image-orientation,",
    "orphans,text-orientation,widows,writing-mode;",
    "inherited_svg.layout=marker-end,marker-mid,marker-start,stroke-linecap,",
    "stroke-linejoin,stroke-miterlimit,stroke-width,text-anchor;",
    "inherited_table.layout=border-collapse,border-spacing,caption-side;",
    "inherited_text.layout=-moz-control-character-visibility,-moz-text-size-adjust,",
    "-webkit-text-security,hyphenate-character,hyphenate-limit-chars,hyphens,",
    "letter-spacing,line-break,overflow-wrap,ruby-align,ruby-position,tab-size,text-align,",
    "text-align-all,text-align-last,text-autospace,text-autospace-size,text-box-edge,",
    "text-combine-upright,text-emphasis-position,text-group-align,text-indent,text-justify,",
    "text-rendering,text-transform,text-wrap-mode,text-wrap-style,white-space-collapse,",
    "word-break,word-spacing;",
    "inherited_text.overflow=-webkit-text-stroke-width,text-decoration-skip-ink,",
    "text-emphasis-style,text-shadow,text-underline-offset,text-underline-position;",
    "list.layout=list-style-image,list-style-position,list-style-type,quotes;",
    "margin.layout=margin-block-end,margin-block-start,margin-bottom,margin-inline-end,",
    "margin-inline-start,margin-left,margin-right,margin-top,margin-trim;",
    "margin.overflow=overflow-clip-margin;",
    "outline.overflow=outline-offset,outline-style,outline-width;",
    "padding.layout=padding-block-end,padding-block-start,padding-bottom,",
    "padding-inline-end,padding-inline-start,padding-left,padding-right,padding-top;",
    "page.layout=page,page-orientation,size;",
    "position.layout=align-content,align-items,align-self,aspect-ratio,block-size,bottom,",
    "box-sizing,column-gap,contain-intrinsic-block-size,contain-intrinsic-height,",
    "contain-intrinsic-inline-size,contain-intrinsic-width,flex-basis,flex-direction,",
    "flex-grow,flex-line-count,flex-shrink,flex-wrap,grid-auto-columns,grid-auto-flow,",
    "grid-auto-rows,grid-column-end,grid-column-start,grid-row-end,grid-row-start,",
    "grid-template-areas,grid-template-columns,grid-template-rows,height,inline-size,",
    "inset-block-end,inset-block-start,inset-inline-end,inset-inline-start,justify-content,",
    "justify-items,justify-self,left,max-block-size,max-height,max-inline-size,max-width,",
    "min-block-size,min-height,min-inline-size,min-width,object-fit,object-position,order,",
    "position-anchor,position-area,position-try-fallbacks,position-try-order,",
    "position-visibility,right,row-gap,top,width;",
    "svg.layout=cx,cy,d,r,rx,ry,vector-effect,x,y;",
    "table.layout=-x-span,table-layout;",
    "text.layout=initial-letter,text-box-trim,unicode-bidi;",
    "text.overflow=text-decoration-inset,text-decoration-line,text-decoration-style,",
    "text-decoration-thickness;",
    "ui.layout=-moz-force-broken-image-icon,field-sizing,scrollbar-width;",
    "ui.overflow=-moz-window-shadow,-moz-window-transform;",
    "xul.layout=-moz-box-align,-moz-box-direction,-moz-box-flex,-moz-box-ordinal-group,",
    "-moz-box-orient,-moz-box-pack;"
);

const STYLE_STRUCT_NAMES: [&str; 23] = [
    "background",
    "border",
    "box",
    "column",
    "counters",
    "effects",
    "font",
    "inherited_box",
    "inherited_svg",
    "inherited_table",
    "inherited_text",
    "inherited_ui",
    "list",
    "margin",
    "outline",
    "padding",
    "page",
    "position",
    "svg",
    "table",
    "text",
    "ui",
    "xul",
];

std::thread_local! {
    static CLASSIFIED_LONGHANDS: Vec<ClassifiedLonghand> = build_classified_longhands();
}

fn build_classified_longhands() -> Vec<ClassifiedLonghand> {
    let mut spec: FxHashMap<&str, (u32, bool)> = FxHashMap::default();
    for entry in CLASSIFIED_PROPERTIES.split(';') {
        let Some((key, names)) = entry.split_once('=') else {
            continue;
        };
        let Some((struct_name, kind)) = key.split_once('.') else {
            continue;
        };
        let Some(bit) = STYLE_STRUCT_NAMES
            .iter()
            .position(|name| *name == struct_name)
            .map(|index| 1u32 << index)
        else {
            continue;
        };
        let overflow = kind == "overflow";
        for name in names.split(',') {
            spec.insert(name, (bit, overflow));
        }
    }
    let mut out = Vec::new();
    for non_custom in NonCustomPropertyId::iter() {
        let Some(id) = non_custom.as_longhand() else {
            continue;
        };
        if let Some(&(struct_bit, overflow)) = spec.get(id.name()) {
            out.push(ClassifiedLonghand {
                id,
                struct_bit,
                overflow,
            });
        }
    }
    out
}

fn same_style_struct<T: PartialEq>(old: &T, new: &T) -> bool {
    std::ptr::eq(old, new) || old == new
}

type PseudoStyles = [Option<style::servo_arc::Arc<ComputedValues>>; BOX_PSEUDOS.len() + 1];

fn box_pseudo_styles(dom: &Document, id: NodeId) -> PseudoStyles {
    let Some(el) = dom.element(id) else {
        return PseudoStyles::default();
    };
    let data = el.stylo_data.borrow();
    let mut styles = PseudoStyles::default();
    for (slot, pseudo) in BOX_PSEUDOS
        .iter()
        .chain([&PseudoElement::FirstLine])
        .enumerate()
    {
        styles[slot] = data.styles.pseudos.get(pseudo).cloned();
    }
    drop(data);
    styles
}

fn pseudo_style_changed(old: Option<&ComputedValues>, new: Option<&ComputedValues>) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(old), Some(new)) => !matches!(classify_style_change(old, new), StyleChange::None),
        _ => true,
    }
}

fn changed_struct_mask(old: &ComputedValues, new: &ComputedValues) -> u32 {
    let mut mask = 0u32;
    if !same_style_struct(old.get_background(), new.get_background()) {
        mask |= 1 << 0;
    }
    if !same_style_struct(old.get_border(), new.get_border()) {
        mask |= 1 << 1;
    }
    if !same_style_struct(old.get_box(), new.get_box()) {
        mask |= 1 << 2;
    }
    if !same_style_struct(old.get_column(), new.get_column()) {
        mask |= 1 << 3;
    }
    if !same_style_struct(old.get_counters(), new.get_counters()) {
        mask |= 1 << 4;
    }
    if !same_style_struct(old.get_effects(), new.get_effects()) {
        mask |= 1 << 5;
    }
    if !same_style_struct(old.get_font(), new.get_font()) {
        mask |= 1 << 6;
    }
    if !same_style_struct(old.get_inherited_box(), new.get_inherited_box()) {
        mask |= 1 << 7;
    }
    if !same_style_struct(old.get_inherited_svg(), new.get_inherited_svg()) {
        mask |= 1 << 8;
    }
    if !same_style_struct(old.get_inherited_table(), new.get_inherited_table()) {
        mask |= 1 << 9;
    }
    if !same_style_struct(old.get_inherited_text(), new.get_inherited_text()) {
        mask |= 1 << 10;
    }
    if !same_style_struct(old.get_inherited_ui(), new.get_inherited_ui()) {
        mask |= 1 << 11;
    }
    if !same_style_struct(old.get_list(), new.get_list()) {
        mask |= 1 << 12;
    }
    if !same_style_struct(old.get_margin(), new.get_margin()) {
        mask |= 1 << 13;
    }
    if !same_style_struct(old.get_outline(), new.get_outline()) {
        mask |= 1 << 14;
    }
    if !same_style_struct(old.get_padding(), new.get_padding()) {
        mask |= 1 << 15;
    }
    if !same_style_struct(old.get_page(), new.get_page()) {
        mask |= 1 << 16;
    }
    if !same_style_struct(old.get_position(), new.get_position()) {
        mask |= 1 << 17;
    }
    if !same_style_struct(old.get_svg(), new.get_svg()) {
        mask |= 1 << 18;
    }
    if !same_style_struct(old.get_table(), new.get_table()) {
        mask |= 1 << 19;
    }
    if !same_style_struct(old.get_text(), new.get_text()) {
        mask |= 1 << 20;
    }
    if !same_style_struct(old.get_ui(), new.get_ui()) {
        mask |= 1 << 21;
    }
    if !same_style_struct(old.get_xul(), new.get_xul()) {
        mask |= 1 << 22;
    }
    mask
}

fn classify_style_change(old: &ComputedValues, new: &ComputedValues) -> StyleChange {
    if std::ptr::eq(old, new) {
        return StyleChange::None;
    }
    let mask = changed_struct_mask(old, new);
    if mask == 0 {
        return StyleChange::None;
    }
    let (layout, overflow) = CLASSIFIED_LONGHANDS.with(|properties| {
        let mut layout = false;
        let mut overflow = false;
        for prop in properties {
            if mask & prop.struct_bit == 0 {
                continue;
            }
            let old_value = old.computed_value_to_string(PropertyDeclarationId::Longhand(prop.id));
            let new_value = new.computed_value_to_string(PropertyDeclarationId::Longhand(prop.id));
            if old_value == new_value {
                continue;
            }
            if prop.overflow {
                overflow = true;
            } else {
                layout = true;
                break;
            }
        }
        (layout, overflow)
    });
    if layout {
        StyleChange::Layout
    } else if overflow {
        StyleChange::Ink
    } else {
        StyleChange::Paint
    }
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

fn blank_raster((width, height): (u32, u32)) -> Option<(u32, u32, Vec<u8>)> {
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
    Some((out_w, out_h, vec![0u8; len]))
}

fn decode_raster(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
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
    Some((final_w, final_h, scaled.into_rgba8().into_raw()))
}

fn to_u32(value: f32) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().min(u32::MAX as f32) as u32
    } else {
        0
    }
}

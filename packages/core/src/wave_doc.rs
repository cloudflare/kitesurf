// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-container owner for the wave DOM, text, layout, and paint state.

use std::io::Cursor;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use html5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};
use style::font_face::{
    Descriptors as FontFaceDescriptorsRule, FontFaceSourceFormat, FontFaceSourceFormatKeyword,
    FontStyleRange, Source, SourceList,
};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::selector_parser::PseudoElement;
use url::Url;
use wave_dom::element::{ImageResourceState, ReplacedData, SvgSnapshot};
use wave_dom::{Damage, Document, NodeId, NodeKind, Viewport};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::style_extract::{
    extract_box_style, BoxStyle, ContentPiece, DisplayMode, FontFamilyEntry,
};
use wave_layout::LayoutEngine;
use wave_paint::DisplayListBuilder;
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
    },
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

/// Engine container bridging the wave crates to the recording paint scene.
pub struct WaveDoc {
    pub dom: Document,
    pub text: TextContext,
    pub layout: LayoutEngine,
    pub paint: DisplayListBuilder,
    pub images: FxHashMap<NodeId, CoreImageData>,
    pub bg_images: FxHashMap<String, CoreImageData>,
    pub image_cache: FxHashMap<String, CoreImageData>,
    pub image_cache_urls: FxHashSet<String>,
    pub canvas_images: FxHashMap<NodeId, CoreRasterImage>,
    pub iframe_images: FxHashMap<NodeId, CoreRasterImage>,
    pub svg_snapshots: FxHashMap<NodeId, Arc<usvg::Tree>>,
    pub svg_snapshot_hashes: FxHashMap<NodeId, u64>,
    pub svg_id_prefixes: FxHashMap<NodeId, String>,
    pub pending_images: FxHashMap<String, Vec<NodeId>>,
    pub pending_background_images: FxHashSet<String>,
    pub requested_stylesheets: FxHashSet<String>,
    pub pending_redraw: Arc<AtomicBool>,
    pub last_resolve_layout_changed: bool,
    pub last_resolve_had_construct_damage: bool,
    pub dims_only_images: bool,
    pub round_grid: Option<(f32, f32)>,
    pub last_resolve_damage: Damage,
    pub background_attachment_changed: bool,
    pub net_provider: Option<Arc<KitesurfNetProvider>>,
    pub pending_critical_resources: usize,
    pub pending_font_faces: Vec<PendingFontFace>,
    pub declared_font_faces: Vec<PendingFontFace>,
    pub seen_font_faces: FxHashSet<(String, String, u16, u16, u8)>,
    pub loaded_stylesheets: FxHashMap<NodeId, usize>,
    pub pending_link_stylesheets: FxHashMap<NodeId, (String, bool)>,
    pub last_font_face_style_epoch: u32,
    pub pending_font_invalidation: bool,
    pub non_latin_text_writes: u32,
    pub svg_non_latin_text_writes: u32,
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
            bg_images: FxHashMap::default(),
            image_cache: FxHashMap::default(),
            image_cache_urls: FxHashSet::default(),
            canvas_images: FxHashMap::default(),
            iframe_images: FxHashMap::default(),
            svg_snapshots: FxHashMap::default(),
            svg_snapshot_hashes: FxHashMap::default(),
            svg_id_prefixes: FxHashMap::default(),
            pending_images: FxHashMap::default(),
            pending_background_images: FxHashSet::default(),
            requested_stylesheets: FxHashSet::default(),
            pending_redraw: Arc::new(AtomicBool::new(false)),
            last_resolve_layout_changed: false,
            last_resolve_had_construct_damage: false,
            dims_only_images: false,
            round_grid: None,
            last_resolve_damage: Damage::NONE,
            background_attachment_changed: false,
            net_provider: None,
            pending_critical_resources: 0,
            pending_font_faces: Vec::new(),
            declared_font_faces: Vec::new(),
            seen_font_faces: FxHashSet::default(),
            loaded_stylesheets: FxHashMap::default(),
            pending_link_stylesheets: FxHashMap::default(),
            last_font_face_style_epoch: style_epoch,
            pending_font_invalidation: false,
            non_latin_text_writes: 0,
            svg_non_latin_text_writes: 0,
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

    /// Detach `node` and drop resource state for its subtree.
    pub fn detach_node(&mut self, node: NodeId) {
        self.on_subtree_detached(node);
        self.dom.detach_node(node);
    }

    /// Remove and free `node`'s subtree, dropping its resource state first.
    pub fn remove_node(&mut self, node: NodeId) {
        self.on_subtree_detached(node);
        self.dom.remove_node(node);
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
        self.dom.set_viewport(Viewport {
            width,
            height,
            hidpi_scale: scale,
        });
        self.dom.set_color_scheme(dark);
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
            CoreImageData::Svg { width, height, .. } => Some((
                width.round().max(0.0) as u32,
                height.round().max(0.0) as u32,
            )),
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

    /// Resolve styles at timeline time `now` and record layout damage flags.
    pub fn resolve_style(&mut self, now: f64) -> bool {
        self.reconcile_link_stylesheets();
        self.dom.resolve_styles_at(now);
        self.pending_font_invalidation = false;
        let epoch = self.dom.style_text_epoch();
        if epoch != self.last_font_face_style_epoch {
            self.last_font_face_style_epoch = epoch;
            self.queue_font_faces_from_document();
        }
        self.refresh_inline_svg_snapshots();
        self.discover_background_images();
        let damage = self.dom.damage();
        let construct = damage.contains(Damage::CONSTRUCT_BOX);
        let root = self.dom.root();
        let layout_dirty = damage.contains(Damage::LAYOUT)
            || self.dom.is_layout_dirty(root)
            || self.dom.has_dirty_layout_descendants(root);
        self.last_resolve_damage = damage;
        self.background_attachment_changed = damage.contains(Damage::STYLE) || construct;
        self.last_resolve_had_construct_damage = construct;
        self.last_resolve_layout_changed = layout_dirty;
        layout_dirty || construct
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
        let hidpi_scale = self.dom.viewport().hidpi_scale;
        self.dom.set_viewport(Viewport {
            width,
            height,
            hidpi_scale,
        });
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
        if self.image_cache_urls.contains(&resolved)
            || self.bg_images.contains_key(&resolved)
            || self.pending_images.contains_key(&resolved)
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

    /// Request an image for an `<img>` node, attaching it as a placeholder waiter.
    pub fn request_image_for_node(&mut self, node: NodeId, url: &str) {
        let Some(resolved) = self.resolve_url(url) else {
            return;
        };
        if let Some(cached) = self.image_cache.get(&resolved).cloned() {
            self.apply_image_data(&resolved, Some(node), cached, 0);
            return;
        }
        if self
            .pending_images
            .get(&resolved)
            .is_some_and(|w| w.contains(&node))
        {
            return;
        }
        self.pending_images
            .entry(resolved.clone())
            .or_default()
            .push(node);
        self.set_image_placeholder(node, &resolved);
        self.fetch_resource(resolved, "Image", Some(node), None);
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
        let mut demands: Vec<(Vec<String>, FontStyle, u16, bool)> = Vec::new();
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
                NodeKind::Element => {
                    self.collect_element_font_demands(id, &mut active_text, &mut demands);
                }
                _ => {}
            }
        }
        for (families, style, weight, load_all) in demands {
            self.demand_families_in_order(&families, style, weight, &active_text, load_all);
        }
    }

    fn collect_element_font_demands(
        &self,
        id: NodeId,
        active_text: &mut String,
        out: &mut Vec<(Vec<String>, FontStyle, u16, bool)>,
    ) {
        if !self.element_renders(id) || self.in_display_none_subtree(id) {
            return;
        }
        if let Some(computed) = self.dom.primary_styles(id) {
            let style = extract_box_style(&computed);
            if style.display != DisplayMode::None {
                let families = named_families(&style);
                if !families.is_empty() {
                    let weight = style.font_weight.round().clamp(1.0, 1000.0) as u16;
                    let load_all = has_generic(&style);
                    out.push((families, style.font_style, weight, load_all));
                }
            }
        }
        let Some(el) = self.dom.element(id) else {
            return;
        };
        let data = el.stylo_data.borrow();
        for pseudo in [PseudoElement::Before, PseudoElement::After] {
            let Some(cv) = data.styles.pseudos.get(&pseudo) else {
                continue;
            };
            let style = extract_box_style(cv);
            if style.display == DisplayMode::None || style.content_none() {
                continue;
            }
            let text = pseudo_content_text(&style);
            if text.is_empty() {
                continue;
            }
            active_text.push_str(&text);
            let families = named_families(&style);
            if !families.is_empty() {
                let weight = style.font_weight.round().clamp(1.0, 1000.0) as u16;
                let load_all = has_generic(&style);
                out.push((families, style.font_style, weight, load_all));
            }
        }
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
        let root = self.dom.root();
        self.dom
            .set_restyle_hint(root, RestyleHint::restyle_subtree());
        self.dom
            .mark_damage(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        let svg_nodes: Vec<NodeId> = self.svg_snapshots.keys().copied().collect();
        for node in svg_nodes {
            self.refresh_svg_snapshot(node);
        }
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

    /// Whether any in-document text holds a codepoint in `ranges`.
    pub fn text_uses_codepoints(&mut self, ranges: &[(u32, u32)]) -> bool {
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Text {
                continue;
            }
            let Some(text) = self.dom.text(id) else {
                continue;
            };
            if text.chars().any(|ch| {
                let cp = ch as u32;
                ranges.iter().any(|&(start, end)| cp >= start && cp <= end)
            }) {
                return true;
            }
        }
        false
    }

    /// Serialize and re-parse an inline `<svg>` snapshot.
    pub fn refresh_svg_snapshot(&mut self, node: NodeId) {
        self.refresh_svg_snapshot_inner(node, true);
    }

    fn refresh_svg_snapshot_inner(&mut self, node: NodeId, force: bool) -> bool {
        let Some(element) = self.dom.element(node) else {
            return false;
        };
        if !element.ns.is_svg() || &*element.local_name != "svg" {
            return false;
        }
        let prefix = crate::svg_snapshot::choose_id_prefix(&self.dom);
        let source = crate::svg_snapshot::serialize_inline_svg(&self.dom, node, &prefix);
        let hash = crate::paint::scene_record::fx_hash_u64(source.as_bytes());
        if !force && self.svg_snapshot_hashes.get(&node).copied() == Some(hash) {
            return false;
        }
        let Ok(parsed) = crate::svg_snapshot::parse_svg_data(source.as_bytes()) else {
            return false;
        };
        self.svg_id_prefixes.insert(node, prefix);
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
        true
    }

    fn refresh_inline_svg_snapshots(&mut self) {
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
        for root in roots {
            self.refresh_svg_snapshot_inner(root, false);
        }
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
        let hash = if resource_key != 0 {
            resource_key
        } else {
            crate::paint::scene_record::fx_hash_u64(bytes)
        };
        if bytes.is_empty() {
            let Some((width, height)) = dims else {
                self.clear_pending_image_waiters(url);
                return;
            };
            let data = CoreImageData::Raster {
                hash,
                width,
                height,
                rgba: Arc::new(Vec::new()),
            };
            self.apply_image_data(url, node_id, data, resource_key);
            return;
        }
        if looks_like_svg(url, bytes) {
            if let Ok(parsed) = crate::svg_snapshot::parse_svg_data(bytes) {
                let width = parsed.tree.size().width();
                let height = parsed.tree.size().height();
                let data = CoreImageData::Svg {
                    hash,
                    tree: parsed.tree,
                    width,
                    height,
                    natural_width: parsed.natural_width,
                    natural_height: parsed.natural_height,
                    aspect_ratio: parsed.aspect_ratio,
                };
                self.apply_image_data(url, node_id, data, resource_key);
                return;
            }
        }
        let Some((width, height, rgba)) = decode_raster(bytes) else {
            self.clear_pending_image_waiters(url);
            return;
        };
        let data = CoreImageData::Raster {
            hash,
            width,
            height,
            rgba: Arc::new(rgba),
        };
        self.apply_image_data(url, node_id, data, resource_key);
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
                let pending = delivery
                    .node_id
                    .and_then(|node| self.pending_link_stylesheets.remove(&node));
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
                self.deliver_image_with_meta(
                    &delivery.url,
                    delivery.node_id,
                    &delivery.bytes,
                    delivery.resource_key,
                    delivery.dims,
                );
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
        request.content_type = Some(
            match kind {
                "Stylesheet" => "text/css",
                "Image" => "image/*",
                "Font" => "font/*",
                _ => "application/octet-stream",
            }
            .to_string(),
        );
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
        )
    }

    fn link_accepts_stylesheet(&self, node: NodeId, url: &str) -> bool {
        if !self.link_wants_stylesheet(node) {
            return false;
        }
        let Some(href) = self.dom.attr(node, &local_name!("href")) else {
            return false;
        };
        self.resolve_url(href).as_deref() == Some(url)
    }

    fn reconcile_link_stylesheets(&mut self) {
        let nodes: Vec<NodeId> = self.loaded_stylesheets.keys().copied().collect();
        for node in nodes {
            let valid = self.link_wants_stylesheet(node)
                && self.dom.attr(node, &local_name!("href")).is_some();
            if valid {
                continue;
            }
            self.dom.remove_stylesheet_for_node(node);
            self.loaded_stylesheets.remove(&node);
        }
    }

    /// Remove resource state for a subtree leaving the document tree.
    pub fn on_subtree_detached(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let children = self.child_nodes(id);
            stack.extend(children);
            if let Some((_, critical)) = self.pending_link_stylesheets.remove(&id) {
                if critical {
                    self.pending_critical_resources =
                        self.pending_critical_resources.saturating_sub(1);
                }
            }
            self.loaded_stylesheets.remove(&id);
            self.dom.remove_stylesheet_for_node(id);
        }
    }

    /// Scan link and image nodes in a subtree that just entered the document.
    pub fn scan_inserted_subtree(&mut self, root: NodeId) {
        if !self.dom.is_in_document(root) {
            return;
        }
        let mut stack = vec![root];
        let mut saw_style = false;
        while let Some(id) = stack.pop() {
            let children = self.child_nodes(id);
            let tag = self
                .dom
                .element(id)
                .map(|el| (el.ns.is_html(), el.ns.is_svg(), el.local_name.clone()));
            if let Some((html, svg, name)) = tag {
                if html && &*name == "link" {
                    self.scan_link_node(id);
                } else if html && &*name == "img" {
                    self.scan_img_node(id);
                } else if html && &*name == "style" {
                    saw_style = true;
                } else if svg
                    && &*name == "svg"
                    && crate::svg_snapshot::is_inline_svg_root(&self.dom, id)
                {
                    self.refresh_svg_snapshot(id);
                }
            }
            stack.extend(children);
        }
        if saw_style {
            self.last_font_face_style_epoch = self.dom.style_text_epoch();
            self.queue_font_faces_from_document();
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
        if let Some((_, critical)) = self.pending_link_stylesheets.remove(&node) {
            if critical {
                self.pending_critical_resources = self.pending_critical_resources.saturating_sub(1);
            }
        }
        if !self.link_wants_stylesheet(node) {
            self.loaded_stylesheets.remove(&node);
            self.dom.remove_stylesheet_for_node(node);
            return;
        }
        let Some(href) = self
            .dom
            .attr(node, &local_name!("href"))
            .map(str::to_string)
        else {
            self.loaded_stylesheets.remove(&node);
            self.dom.remove_stylesheet_for_node(node);
            return;
        };
        let Some(resolved) = self.resolve_url(&href) else {
            return;
        };
        if self.loaded_stylesheets.contains_key(&node) {
            if self.dom.linked_stylesheet_url(node) == Some(resolved.as_str()) {
                return;
            }
            self.loaded_stylesheets.remove(&node);
            self.dom.remove_stylesheet_for_node(node);
        }
        self.request_stylesheet(Some(node), &href);
    }

    fn discover_background_images(&mut self) {
        let mut urls = Vec::new();
        for (id, links) in self.dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            if let Some(styles) = self.dom.primary_styles(id) {
                collect_background_urls(&styles, &mut urls);
            }
            let Some(el) = self.dom.element(id) else {
                continue;
            };
            let data = el.stylo_data.borrow();
            for pseudo in [PseudoElement::Before, PseudoElement::After] {
                if let Some(styles) = data.styles.pseudos.get(&pseudo) {
                    collect_background_urls(styles, &mut urls);
                }
            }
        }
        for url in urls {
            self.request_image_url(&url);
        }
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
        let Some(src) = self.dom.attr(node, &local_name!("src")).map(str::to_string) else {
            return;
        };
        if src.is_empty() {
            return;
        }
        self.request_image_for_node(node, &src);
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
        };
        if let Some(slot) = self.dom.replaced_mut(node) {
            *slot = Some(Box::new(ReplacedData::Image(state)));
        }
        self.dom.mark_node_dirty(node, false, true);
        self.dom.mark_damage(Damage::LAYOUT | Damage::PAINT);
    }

    fn clear_pending_image_waiters(&mut self, url: &str) {
        self.pending_images.remove(url);
        self.pending_background_images.remove(url);
    }

    fn apply_image_data(
        &mut self,
        url: &str,
        node_id: Option<NodeId>,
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
        self.clear_pending_image_waiters(url);
        self.image_cache_urls.insert(url.to_string());
        self.image_cache.insert(url.to_string(), data.clone());
        if let Some(node) = node_id {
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
                };
                if let Some(slot) = self.dom.replaced_mut(node) {
                    *slot = Some(Box::new(ReplacedData::Image(state)));
                }
            }
            self.dom.mark_node_dirty(node, false, true);
        } else {
            self.bg_images.insert(url.to_string(), data);
        }
        self.dom
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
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
            let mut sink = WaveRecordingSink::new(scene, self);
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

fn collect_background_urls(styles: &style::properties::ComputedValues, urls: &mut Vec<String>) {
    let background = styles.get_background();
    collect_image_urls(&background.background_image.0, urls);
    let svg = styles.get_svg();
    collect_image_urls(&svg.mask_image.0, urls);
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

fn media_query_matches(media: Option<&str>, width: f32, height: f32, print_media: bool) -> bool {
    let Some(raw) = media.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    raw.split(',')
        .any(|query| single_media_query_matches(query.trim(), width, height, print_media))
}

fn single_media_query_matches(query: &str, width: f32, height: f32, print_media: bool) -> bool {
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
        media_condition_matches(first, width, height)
    } else {
        match first {
            "all" | "screen" => !print_media,
            "print" => print_media,
            "" => true,
            _ => false,
        }
    };
    if matched {
        matched = parts.all(|part| media_condition_matches(part.trim(), width, height));
    }
    if negate {
        !matched
    } else {
        matched
    }
}

fn media_condition_matches(condition: &str, width: f32, height: f32) -> bool {
    let inner = condition
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    let Some((name, value)) = inner.split_once(':') else {
        return true;
    };
    let name = name.trim();
    let value = value.trim();
    let px = value
        .strip_suffix("px")
        .and_then(|number| number.trim().parse::<f32>().ok());
    match name {
        "min-width" => px.is_some_and(|limit| width >= limit),
        "max-width" => px.is_some_and(|limit| width <= limit),
        "width" => px.is_some_and(|limit| (width - limit).abs() < 0.01),
        "min-height" => px.is_some_and(|limit| height >= limit),
        "max-height" => px.is_some_and(|limit| height <= limit),
        "height" => px.is_some_and(|limit| (height - limit).abs() < 0.01),
        "orientation" => match value {
            "portrait" => height >= width,
            "landscape" => width > height,
            _ => true,
        },
        _ => true,
    }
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

fn looks_like_svg(url: &str, bytes: &[u8]) -> bool {
    if url.to_ascii_lowercase().contains(".svg") {
        return true;
    }
    let trimmed = bytes.trim_ascii_start();
    (trimmed.starts_with(b"<svg") || trimmed.starts_with(b"<?xml"))
        && bytes.windows(4).any(|window| window == b"<svg")
}

fn rgba_fits((width, height): (u32, u32), max_rgba_bytes: u64) -> bool {
    u128::from(width) * u128::from(height) * 4 <= u128::from(max_rgba_bytes)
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
    let image = reader.decode().ok()?;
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

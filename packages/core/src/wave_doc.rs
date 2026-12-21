// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-container owner for the wave DOM, text, layout, and paint state.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use wave_dom::{Damage, Document, NodeId, Viewport};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::LayoutEngine;
use wave_paint::DisplayListBuilder;
use wave_text::fonts::FontRegistry;
use wave_text::TextContext;

use crate::paint::scene_record::RecordingScene;
use crate::paint::wave_sink::{WaveRecordingSink, WaveResourceProvider};

/// Decoded image resource attached to an image node or background URL.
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

/// Engine container bridging the wave crates to the recording paint scene.
pub struct WaveDoc {
    pub dom: Document,
    pub text: TextContext,
    pub layout: LayoutEngine,
    pub paint: DisplayListBuilder,
    pub images: FxHashMap<NodeId, CoreImageData>,
    pub bg_images: FxHashMap<String, CoreImageData>,
    pub canvas_images: FxHashMap<NodeId, CoreRasterImage>,
    pub iframe_images: FxHashMap<NodeId, CoreRasterImage>,
    pub svg_snapshots: FxHashMap<NodeId, Arc<usvg::Tree>>,
    pub pending_images: FxHashMap<String, Vec<NodeId>>,
    pub pending_redraw: Arc<AtomicBool>,
    pub last_resolve_layout_changed: bool,
    pub last_resolve_had_construct_damage: bool,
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

impl WaveDoc {
    /// Create an empty document container with the given font registry.
    pub fn new(fonts: FontRegistry) -> Self {
        Self::from_document(Document::new(), fonts)
    }

    /// Wrap an existing document and font registry.
    pub fn from_document(dom: Document, fonts: FontRegistry) -> Self {
        let mut text = TextContext::new();
        text.fonts = fonts;
        Self {
            dom,
            text,
            layout: LayoutEngine::new(),
            paint: DisplayListBuilder::new(),
            images: FxHashMap::default(),
            bg_images: FxHashMap::default(),
            canvas_images: FxHashMap::default(),
            iframe_images: FxHashMap::default(),
            svg_snapshots: FxHashMap::default(),
            pending_images: FxHashMap::default(),
            pending_redraw: Arc::new(AtomicBool::new(false)),
            last_resolve_layout_changed: false,
            last_resolve_had_construct_damage: false,
        }
    }

    /// Resolve styles at timeline time `now` and record layout damage flags.
    pub fn resolve_style(&mut self, now: f64) -> bool {
        self.dom.resolve_styles_at(now);
        let damage = self.dom.damage();
        let construct = damage.contains(Damage::CONSTRUCT_BOX);
        let root = self.dom.root();
        let layout_dirty = damage.contains(Damage::LAYOUT)
            || self.dom.is_layout_dirty(root)
            || self.dom.has_dirty_layout_descendants(root);
        self.last_resolve_had_construct_damage = construct;
        self.last_resolve_layout_changed = layout_dirty;
        layout_dirty || construct
    }

    /// Resolve styles and run incremental layout.
    pub fn resolve_layout(&mut self, now: f64) {
        let _ = self.resolve_style(now);
        self.layout
            .layout_document_incremental(&mut self.dom, &mut self.text);
    }

    /// Resolve styles and force a full layout pass without cached subtrees.
    pub fn resolve_layout_full(&mut self, now: f64) {
        let _ = self.resolve_style(now);
        self.dom.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT);
        self.layout.release_scratch();
        self.layout
            .layout_document_incremental(&mut self.dom, &mut self.text);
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

fn to_u32(value: f32) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().min(u32::MAX as f32) as u32
    } else {
        0
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host resource delivery: fetched bytes, font upgrades, and pending images.

use wasm_bindgen::prelude::*;
use wave_layout::geometry::PhysicalPoint;

use crate::DomHandle;

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "pendingAuthorFontUpgrades")]
    pub fn pending_author_font_upgrades(&self) -> Vec<String> {
        crate::resources::fonts::take_pending_author_upgrades()
    }

    /// Registers a face the page created with `new FontFace(...)` and relayouts.
    /// https://drafts.csswg.org/css-font-loading/#fontface-interface
    #[wasm_bindgen(js_name = "registerAuthorFontFace")]
    pub fn register_author_font_face(
        &self,
        family: &str,
        weight: f32,
        style: &str,
        bytes: Vec<u8>,
    ) -> bool {
        let registered =
            crate::resources::fonts::register_author_face(family, weight, style, bytes);
        if registered {
            if let Ok(mut d) = self.doc.try_borrow_mut() {
                d.fonts_upgraded();
            }
            self.layout_dirty.set(true);
        }
        registered
    }

    #[wasm_bindgen(js_name = "fontsUpgraded")]
    pub fn fonts_upgraded(&self) {
        if let Ok(mut d) = self.doc.try_borrow_mut() {
            d.fonts_upgraded();
        }
        self.layout_dirty.set(true);
    }

    #[wasm_bindgen(js_name = "nonLatinTextWrites")]
    pub fn non_latin_text_writes(&self) -> u32 {
        self.doc
            .try_borrow()
            .map_or(0, |d| d.non_latin_text_writes())
    }

    #[wasm_bindgen(js_name = "svgNonLatinTextWrites")]
    pub fn svg_non_latin_text_writes(&self) -> u32 {
        self.doc
            .try_borrow()
            .map_or(0, |d| d.svg_non_latin_text_writes())
    }

    #[wasm_bindgen(js_name = "textUsesCodepoints")]
    pub fn text_uses_codepoints(&self, ranges: Vec<u32>) -> bool {
        let pairs: Vec<(u32, u32)> = ranges
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[start, end]| (*start, *end))
            .collect();
        self.doc
            .try_borrow_mut()
            .is_ok_and(|mut d| d.text_uses_codepoints(&pairs))
    }

    #[wasm_bindgen(js_name = "textUsesCodepointGroups")]
    pub fn text_uses_codepoint_groups(&self, encoded: Vec<u32>) -> Vec<u8> {
        let Some(&group_count) = encoded.first() else {
            return Vec::new();
        };
        let group_count = group_count as usize;
        let mut cursor = 1usize;
        let Some(sizes) = encoded.get(cursor..cursor.saturating_add(group_count)) else {
            return Vec::new();
        };
        let mut groups = Vec::with_capacity(group_count);
        let mut pair_counts = Vec::with_capacity(group_count);
        for &pairs in sizes {
            pair_counts.push(pairs as usize);
        }
        cursor += group_count;
        for pairs in pair_counts {
            let len = pairs.saturating_mul(2);
            let Some(values) = encoded.get(cursor..cursor.saturating_add(len)) else {
                return Vec::new();
            };
            let group: Vec<(u32, u32)> = values
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[start, end]| (*start, *end))
                .collect();
            groups.push(group);
            cursor += len;
        }
        self.doc.try_borrow_mut().map_or_else(
            |_| vec![0; group_count],
            |mut d| {
                d.text_uses_codepoint_groups(&groups)
                    .into_iter()
                    .map(u8::from)
                    .collect()
            },
        )
    }

    #[wasm_bindgen(js_name = "deliverResource")]
    pub fn deliver_resource(&self, request_id: u32, bytes: Vec<u8>) -> bool {
        self.deliver_inner(request_id, bytes, 0, None)
    }

    #[wasm_bindgen(js_name = "deliverResourceMeta")]
    pub fn deliver_resource_meta(
        &self,
        request_id: u32,
        resource_key: &str,
        width: u32,
        height: u32,
    ) -> bool {
        let Ok(key) = resource_key.parse::<u64>() else {
            return false;
        };
        if key == 0 || width == 0 || height == 0 {
            return false;
        }
        self.deliver_inner(request_id, Vec::new(), key, Some((width, height)))
    }

    #[wasm_bindgen(js_name = "deliverFontResource")]
    pub fn deliver_font_resource(
        &self,
        request_id: u32,
        bytes: Vec<u8>,
        resource_key: &str,
    ) -> bool {
        let key = resource_key.parse::<u64>().unwrap_or(0);
        self.deliver_inner(request_id, bytes, key, None)
    }

    fn deliver_inner(
        &self,
        request_id: u32,
        bytes: Vec<u8>,
        key: u64,
        dims: Option<(u32, u32)>,
    ) -> bool {
        let dispatched =
            crate::resources::net::deliver_bytes(&self.net_provider, request_id, bytes, key, dims);
        if dispatched {
            if let Ok(mut d) = self.doc.try_borrow_mut() {
                self.drain_document_messages(&mut *d);
            }
            self.layout_dirty.set(true);
        }
        dispatched
    }

    /// Resolve `:hover` against the pointer's page position, as a browser does
    /// on every pointer move. Returns whether hover changed.
    /// https://drafts.csswg.org/selectors-4/#the-hover-pseudo
    #[wasm_bindgen(js_name = "setHoverAt")]
    pub fn set_hover_at(&self, x: f32, y: f32) -> bool {
        let needs_restyle = self.doc.try_borrow_mut().is_ok_and(|mut d| {
            let scroll = crate::layout::scroll::page_scroll(&d);
            let hit = d
                .layout
                .hit_test(PhysicalPoint {
                    x: x - scroll.x,
                    y: y - scroll.y,
                })
                .and_then(|result| result.node_id);
            d.dom.set_hover_node(hit)
        });
        if needs_restyle {
            self.layout_dirty.set(true);
        }
        needs_restyle
    }

    /// Settle a pending fetch with an empty body.
    /// Returns `false` if its request ID is no longer pending.
    #[wasm_bindgen(js_name = "deliverResourceError")]
    pub fn deliver_resource_error(&self, request_id: u32) -> bool {
        let Some(kind) = crate::resources::net::drop_pending(&self.net_provider, request_id) else {
            return false;
        };
        let (unblocked_critical, font_invalidated, replaced_dirty) = match self.doc.try_borrow_mut()
        {
            Ok(mut d) => {
                let was_blocked = d.has_pending_critical_resources();
                self.drain_document_messages(&mut *d);
                if kind == "Font" {
                    d.flush_needed_font_faces();
                    self.drain_document_messages(&mut *d);
                }
                (
                    was_blocked && !d.has_pending_critical_resources(),
                    d.has_pending_font_invalidation(),
                    d.replaced_layout_dirty,
                )
            }
            Err(_) => (false, false, false),
        };
        // Failed image loads that belong to no <img> element and other failed loads do not alter
        // layout; skip layout_dirty unless they unblocked critical resources or changed a box.
        let need_layout = unblocked_critical
            || match kind {
                "Image" => replaced_dirty,
                "Other" => false,
                "Font" => font_invalidated,
                _ => true,
            };
        if need_layout {
            self.layout_dirty.set(true);
        }
        true
    }

    fn redraw_pending(&self) -> bool {
        self.pending_redraw
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[wasm_bindgen(js_name = "pumpResourceMessages")]
    pub fn pump_resource_messages(&self) {
        if !self.redraw_pending() {
            return;
        }
        if let Ok(mut d) = self.doc.try_borrow_mut() {
            let applied = d.handle_messages();
            if applied > 0 {
                self.layout_dirty.set(true);
            }
        }
    }

    #[wasm_bindgen(js_name = "pendingImageNodes")]
    pub fn pending_image_nodes(&self, url: &str) -> Vec<u32> {
        match self.doc.try_borrow() {
            Ok(d) => d
                .pending_image_nodes(url)
                .iter()
                .map(|&id| self.external_node_id(id))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    #[wasm_bindgen(js_name = "discoverPendingImages")]
    pub fn discover_pending_images(&self) -> u32 {
        if self.net_provider.has_pending_sync_image() {
            self.layout_dirty.set(true);
        }
        if self.layout_dirty.get()
            || self.redraw_pending()
            || self.net_provider.has_pending_sync_layout_resource()
        {
            self.resolve_until_images_settle();
        }
        match self.doc.try_borrow() {
            Ok(d) => d.pending_images_count() as u32,
            Err(_) => 0,
        }
    }

    #[wasm_bindgen(js_name = "loadDeferredLazyImages")]
    pub fn load_deferred_lazy_images(&self) -> u32 {
        match self.doc.try_borrow_mut() {
            Ok(mut d) => {
                d.load_all_deferred_lazy_images();
                d.pending_images_count() as u32
            }
            Err(_) => 0,
        }
    }

    #[wasm_bindgen(js_name = "pendingImagesCount")]
    pub fn pending_images_count(&self) -> u32 {
        match self.doc.try_borrow() {
            Ok(d) => d.pending_images_count() as u32,
            Err(_) => 0,
        }
    }

    #[wasm_bindgen(js_name = "imageCacheHas")]
    pub fn image_cache_has(&self, url: &str) -> bool {
        match self.doc.try_borrow() {
            Ok(d) => d.image_cache_has(url),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "imageIsPending")]
    pub fn image_is_pending(&self, node_id: u32) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        match self.doc.try_borrow() {
            Ok(d) => d.node_has_pending_image(node_id),
            Err(_) => true,
        }
    }

    #[wasm_bindgen(js_name = "imageNaturalSize")]
    pub fn image_natural_size(&self, node_id: u32) -> Vec<u32> {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        doc.image_natural_size(node_id)
            .map_or_else(Vec::new, |(width, height)| vec![width, height])
    }
}

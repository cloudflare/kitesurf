// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Image and author `@font-face` resource store, provider and KSC0 resource encoding.

use std::sync::Arc;
use rustc_hash::{FxHashMap, FxHashSet};
use style::font_face::{FontStyleRange, Source};
use url::Url;
use wave_dom::element::{ImageResourceState, ReplacedData};
use wave_dom::{Damage, NodeId};
use wave_layout::geometry::PhysicalRect;
use wave_paint::ksc0_sink::{
    IMAGE_FORMAT_ENCODED, Ksc0Sink, font_data_key, fx_hash_u64, stable_font_hash,
};
use wave_paint::{ImageResource, PaintResourceProvider, ReplacedResource};
use wave_text::fonts::{FontFaceDescriptors, FontId, FontStyle};
use crate::state::{FetchHook, FetchResponse, WaveWindState, fetch_bytes, resolve_against};
use crate::traits::{WaveDocument, WaveElement, WavePage};

const HASH_MASK: u64 = 0x7fff_ffff_ffff_ffff;

#[derive(Clone, Debug)]
pub struct ImageAsset {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub hash: u64,
}
#[derive(Clone, Debug)]
pub struct FontAsset {
    pub face_ids: Vec<u32>,
    pub keys: Vec<u64>,
}
#[derive(Clone, Debug)]
pub struct FontFaceEntry {
    pub url: String,
    pub face_index: u32,
    pub sfnt: Vec<u8>,
}
#[derive(Default)]
pub struct ResourceStore {
    pub images: FxHashMap<u64, ImageAsset>,
    pub image_by_url: FxHashMap<String, u64>,
    pub fonts_by_url: FxHashMap<String, FontAsset>,
    pub font_faces: FxHashMap<u64, FontFaceEntry>,
    pub image_failed: FxHashSet<String>,
}

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}
fn le_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let mut marker = bytes[i + 1];
        while marker == 0xFF && i + 2 < bytes.len() {
            i += 1;
            marker = bytes[i + 1];
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        let len = usize::from(be_u16(bytes, i + 2)?);
        if len < 2 {
            return None;
        }
        let sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if sof {
            let (h, w) = (
                u32::from(be_u16(bytes, i + 5)?),
                u32::from(be_u16(bytes, i + 7)?),
            );
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += 2 + len;
    }
    None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = match &bytes[12..16] {
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] => (
            u32::from(le_u16(bytes, 26)? & 0x3FFF),
            u32::from(le_u16(bytes, 28)? & 0x3FFF),
        ),
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
            ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" if bytes.len() >= 30 => (
            1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]),
            1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]),
        ),
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

/// Parses intrinsic `(width, height)` from PNG, GIF, JPEG or WebP headers.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && bytes
            .get(12..16)
            .is_some_and(|chunk| chunk == b"IHDR".as_slice())
    {
        return Some((be_u32(bytes, 16)?, be_u32(bytes, 20)?));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (w, h) = (u32::from(le_u16(bytes, 6)?), u32::from(le_u16(bytes, 8)?));
        return (w > 0 && h > 0).then_some((w, h));
    }
    if bytes.starts_with(b"\xFF\xD8") {
        return jpeg_dimensions(bytes);
    }
    let webp = bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP";
    if webp { webp_dimensions(bytes) } else { None }
}

fn extension_matches(url: &str, extensions: &[&str]) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let file = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    extensions.iter().any(|ext| file.ends_with(ext))
}

fn is_image_resource(url: &str, content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    ct.starts_with("image/") || extension_matches(url, &[".png", ".jpg", ".jpeg", ".gif", ".webp"])
}

fn is_font_resource(url: &str, content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let font_ct = ct.starts_with("font/")
        || ct.starts_with("application/font-")
        || ct.starts_with("application/x-font-")
        || ct == "application/vnd.ms-fontobject";
    font_ct || extension_matches(url, &[".woff2", ".woff", ".ttf", ".otf", ".eot"])
}

impl ResourceStore {
    pub fn image_entry(&self, url: &str) -> Option<(u64, u32, u32)> {
        let hash = *self.image_by_url.get(url)?;
        let asset = self.images.get(&hash)?;
        Some((hash, asset.width, asset.height))
    }
    pub fn register_image(&mut self, url: &str, bytes: &[u8]) -> Option<(u64, u32, u32)> {
        if let Some(existing) = self.image_entry(url) {
            return Some(existing);
        }
        let (width, height) = image_dimensions(bytes)?;
        let hash = fx_hash_u64(bytes) & HASH_MASK;
        self.images.entry(hash).or_insert_with(|| ImageAsset {
            bytes: bytes.to_vec(),
            width,
            height,
            hash,
        });
        self.image_by_url.insert(url.to_owned(), hash);
        Some((hash, width, height))
    }
    pub fn register_preloaded(&mut self, url: &str, content_type: &str, body: &[u8]) {
        if body.is_empty() {
            return;
        }
        if is_image_resource(url, content_type) {
            let _ = self.register_image(url, body);
        } else if is_font_resource(url, content_type) {
            let asset = FontAsset {
                face_ids: Vec::new(),
                keys: Vec::new(),
            };
            self.fonts_by_url.entry(url.to_owned()).or_insert(asset);
        }
    }
}

pub struct WaveWindResourceProvider<'a> {
    pub doc: &'a wave_dom::Document,
    pub fonts: &'a wave_text::fonts::FontRegistry,
    pub images: &'a FxHashMap<u64, ImageAsset>,
    pub image_by_url: &'a FxHashMap<String, u64>,
}

impl PaintResourceProvider for WaveWindResourceProvider<'_> {
    fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
        let ReplacedData::Image(state) = self.doc.element(node)?.replaced()? else {
            return None;
        };
        if !state.loaded || state.failed {
            return None;
        }
        let hash = *self.image_by_url.get(&*state.src)?;
        let asset = self.images.get(&hash)?;
        let resource = ImageResource {
            image_hash: hash,
            natural_width: asset.width as f32,
            natural_height: asset.height as f32,
            object_fit: None,
        };
        Some(ReplacedResource::Image(resource))
    }
    fn background_image(&self, _node: NodeId, url: &str) -> Option<(u64, f32, f32)> {
        let hash = *self.image_by_url.get(url)?;
        let asset = self.images.get(&hash)?;
        Some((hash, asset.width as f32, asset.height as f32))
    }
    fn rounded_font_metrics(&self, font_id: u32, font_size_px: f32) -> Option<(f32, f32)> {
        let id = FontId::from_index(font_id)?;
        let mut metrics = self
            .fonts
            .metrics(id, font_size_px)
            .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size_px));
        metrics.ascent = metrics.ascent.round();
        metrics.descent = metrics.descent.round();
        Some((metrics.ascent, metrics.descent))
    }
}

fn register_used_resources(
    sink: &mut Ksc0Sink,
    page: &WavePage,
    images: &FxHashMap<u64, ImageAsset>,
) {
    for hash in sink.used_image_hashes() {
        if let Some(asset) = images.get(&hash) {
            let hint = [asset.width.to_le_bytes(), asset.height.to_le_bytes()].concat();
            sink.register_image_resource(
                hash,
                asset.width,
                asset.height,
                IMAGE_FORMAT_ENCODED,
                &hint,
            );
        }
    }
    for font_id in sink.used_font_ids() {
        let Some(id) = FontId::from_index(font_id) else {
            continue;
        };
        let Some((bytes, face_index)) = page.text.fonts.font_data(id) else {
            continue;
        };
        let upem = page
            .text
            .fonts
            .metrics(id, 1.0)
            .map(|m| u32::from(m.units_per_em))
            .unwrap_or(0);
        let upem = if upem == 0 { 1000 } else { upem };
        let blob_hash = fx_hash_u64(bytes);
        sink.register_font_resource(
            font_id,
            stable_font_hash(blob_hash),
            blob_hash,
            face_index,
            upem,
        );
    }
}

/// Paints `page` into `sink` with image/font resources and registers KSC0 resource entries.
pub fn paint_into_sink(
    page: &mut WavePage,
    resources: &ResourceStore,
    clip: PhysicalRect,
    sink: &mut Ksc0Sink,
) {
    page.ensure_layout();
    let mut builder = std::mem::take(&mut page.paint);
    {
        let WavePage {
            doc, layout, text, ..
        } = page;
        let provider = WaveWindResourceProvider {
            doc: &*doc,
            fonts: &text.fonts,
            images: &resources.images,
            image_by_url: &resources.image_by_url,
        };
        builder.paint_document_with_resources(
            doc,
            layout.fragments(),
            layout.scroll(),
            clip,
            sink,
            Some(&provider),
        );
    }
    page.paint = builder;
    register_used_resources(sink, page, &resources.images);
}

pub fn render_frame(page: &mut WavePage, resources: &ResourceStore) -> Vec<u8> {
    page.ensure_layout();
    let vp = page.doc.viewport();
    let clip = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: vp.width,
        height: vp.height,
    };
    let mut sink = Ksc0Sink::new(vp.width.max(1.0) as u32, vp.height.max(1.0) as u32, false);
    paint_into_sink(page, resources, clip, &mut sink);
    let bytes = sink.finish().to_vec();
    page.last_ksc0_ops = sink.op_count();
    page.last_ksc0_bytes = bytes.len();
    page.paint_runs += 1;
    bytes
}

pub fn render_page_ksc0(state: &mut WaveWindState) -> Vec<u8> {
    load_page_resources(state);
    let WaveWindState {
        page, resources, ..
    } = state;
    render_frame(page, resources)
}

struct PendingFace {
    family: String,
    url: String,
    weight_min: u16,
    weight_max: u16,
    style: FontStyle,
}

fn pending_font_face(descriptors: &style::font_face::Descriptors) -> Option<PendingFace> {
    let family = descriptors.font_family.as_ref()?.name.to_string();
    let url = descriptors
        .src
        .as_ref()?
        .0
        .iter()
        .find_map(|source| match source {
            Source::Url(url_source) => url_source.url.url().map(|url| url.to_string()),
            _ => None,
        })?;
    let (weight_min, weight_max) = match descriptors.font_weight.as_ref().and_then(|r| r.compute())
    {
        Some(range) => (
            range.0.value().round().clamp(1.0, 1000.0) as u16,
            range.1.value().round().clamp(1.0, 1000.0) as u16,
        ),
        None => (400, 400),
    };
    let style = match descriptors.font_style.as_ref() {
        Some(FontStyleRange::Italic) => FontStyle::Italic,
        Some(FontStyleRange::Oblique(_, max)) => FontStyle::Oblique(max.degrees().unwrap_or(0.0)),
        _ => FontStyle::Normal,
    };
    Some(PendingFace {
        family,
        url,
        weight_min,
        weight_max,
        style,
    })
}

fn apply_image_node(page: &mut WavePage, node: NodeId, url: &str, width: u32, height: u32) -> bool {
    let unchanged = page
        .doc
        .element(node)
        .and_then(|el| el.replaced())
        .is_some_and(|data| {
            matches!(data, ReplacedData::Image(img)
            if img.loaded && !img.failed && img.src.as_ref() == url)
        });
    if unchanged {
        return false;
    }
    let state = ImageResourceState {
        src: Arc::from(url),
        natural_width: width as f32,
        natural_height: height as f32,
        loaded: true,
        dims_only: false,
        request_id: 0,
        failed: false,
    };
    let Some(slot) = page.doc.replaced_mut(node) else {
        return false;
    };
    *slot = Some(Box::new(ReplacedData::Image(state)));
    page.doc.mark_node_dirty(node, false, true);
    page.doc
        .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    page.layout_dirty = true;
    true
}

fn load_fonts(
    page: &mut WavePage,
    base_url: &Url,
    resources: &mut ResourceStore,
    preloaded: &FxHashMap<String, FetchResponse>,
    fetch_hook: &mut Option<FetchHook>,
) {
    let rules = page.doc.collect_font_face_rules();
    let mut pending = Vec::new();
    {
        let guard = page.doc.shared_lock().read();
        for rule in &rules {
            if let Some(face) = pending_font_face(&rule.read_with(&guard).descriptors) {
                pending.push(face);
            }
        }
    }
    for face in pending {
        let resolved = resolve_against(base_url, &face.url);
        let registered = resources
            .fonts_by_url
            .get(&resolved)
            .is_some_and(|asset| !asset.face_ids.is_empty());
        if registered {
            continue;
        }
        let Some(bytes) = fetch_bytes(preloaded, fetch_hook, &resolved) else {
            continue;
        };
        let desc = FontFaceDescriptors {
            family: Some(face.family),
            weight_min: Some(f32::from(face.weight_min)),
            weight_max: Some(f32::from(face.weight_max)),
            style: Some(face.style),
            stretch: Some(100.0),
            unicode_ranges: Vec::new(),
        };
        let Ok(ids) = page.text.fonts.register_font_with_descriptors(bytes, desc) else {
            continue;
        };
        let (mut face_ids, mut keys) = (Vec::new(), Vec::new());
        for id in ids {
            face_ids.push(id.index());
            if let Some((sfnt, face_index)) = page.text.fonts.font_data(id) {
                let key = font_data_key(fx_hash_u64(sfnt), face_index);
                keys.push(key);
                let entry = FontFaceEntry {
                    url: resolved.clone(),
                    face_index,
                    sfnt: sfnt.to_vec(),
                };
                resources.font_faces.insert(key, entry);
            }
        }
        resources
            .fonts_by_url
            .insert(resolved, FontAsset { face_ids, keys });
        page.layout_dirty = true;
        page.doc
            .mark_damage(Damage::STYLE | Damage::LAYOUT | Damage::PAINT);
    }
}

fn load_images(
    page: &mut WavePage,
    base_url: &Url,
    resources: &mut ResourceStore,
    preloaded: &FxHashMap<String, FetchResponse>,
    fetch_hook: &mut Option<FetchHook>,
) -> bool {
    let root = page.document_root();
    let mut srcs = Vec::new();
    for node in page.get_elements_by_tag_name(root, "img") {
        let Some((_, raw)) = page.get_attribute(node, &markup5ever::local_name!("src")) else {
            continue;
        };
        let raw = raw.trim().to_owned();
        if !raw.is_empty() {
            srcs.push((node, resolve_against(base_url, &raw)));
        }
    }
    let mut dirty = false;
    for (node, url) in srcs {
        if let Some((_, width, height)) = resources.image_entry(&url) {
            dirty |= apply_image_node(page, node, &url, width, height);
            continue;
        }
        if resources.image_failed.contains(&url) {
            continue;
        }
        let Some(bytes) = fetch_bytes(preloaded, fetch_hook, &url) else {
            resources.image_failed.insert(url);
            continue;
        };
        let Some((_, width, height)) = resources.register_image(&url, &bytes) else {
            resources.image_failed.insert(url);
            continue;
        };
        dirty |= apply_image_node(page, node, &url, width, height);
    }
    dirty
}

/// Loads author `@font-face` fonts plus `<img>` and preloaded background images for the page.
pub fn load_page_resources(state: &mut WaveWindState) {
    let WaveWindState {
        page,
        url,
        resources,
        preloaded_resources,
        fetch_hook,
        ..
    } = state;
    let base_url: &Url = url;
    let preloaded: &FxHashMap<String, FetchResponse> = preloaded_resources;
    for (key, response) in preloaded.iter() {
        if response.status < 400 {
            resources.register_preloaded(key, &response.content_type, &response.body);
        }
    }
    load_fonts(page, base_url, resources, preloaded, fetch_hook);
    if load_images(page, base_url, resources, preloaded, fetch_hook) {
        page.layout_dirty = true;
        page.doc
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Image and author `@font-face` resource store, provider and KSC0 resource encoding.

use std::cell::RefCell;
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
use wave_paint::{ImageResource, PaintResourceProvider, ReplacedResource, SvgPaintCommand, SvgResource};
use wave_text::fonts::{FontFaceDescriptors, FontId, FontStyle};
use crate::state::{FetchHook, FetchResponse, WaveWindState, fetch_bytes, resolve_against};
use crate::traits::{WaveDocument, WaveElement, WavePage};

const HASH_MASK: u64 = 0x7fff_ffff_ffff_ffff;

pub const UA_FONT_PREFIX: &str = "https://kitesurf-fonts";
pub const IMAGE_FORMAT_ENGINE_REF: u8 = 3;
pub const ENGINE_IMAGE_MIME: &str = "application/x-kitesurf-engine-image";

#[derive(Clone, Debug)]
pub struct ImageAsset {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub hash: u64,
    pub content_type: String,
    pub pending: bool,
    pub engine_ref: bool,
    pub is_svg: bool,
    pub svg: RefCell<Option<Vec<SvgPaintCommand>>>,
}
#[derive(Clone, Debug)]
pub struct AuthorFontMeta {
    pub family: String,
    pub weight_min: f32,
    pub weight_max: f32,
    pub style: FontStyle,
}
#[derive(Clone, Debug)]
pub struct FontAsset {
    pub face_ids: Vec<u32>,
    pub keys: Vec<u64>,
    pub content_type: String,
    pub pending: bool,
    pub author: Option<AuthorFontMeta>,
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
    pub font_bytes: FxHashMap<String, Vec<u8>>,
    pub image_failed: FxHashSet<String>,
    pub ua_fonts: wave_text::fonts::FontRegistry,
    pub ua_font_faces: FxHashMap<u64, FontFaceEntry>,
    pub ua_families: Vec<String>,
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

fn raster_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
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
    if webp {
        return webp_dimensions(bytes);
    }
    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let rest = if bytes.starts_with(b"\xEF\xBB\xBF") {
        &bytes[3..]
    } else {
        bytes
    };
    rest.iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|&byte| byte == b'<')
}

fn svg_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !looks_like_svg(bytes) {
        return None;
    }
    crate::cdp::paint::svg_dimensions(bytes)
}

/// Parses intrinsic `(width, height)` from PNG, GIF, JPEG, WebP or SVG roots.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    raster_image_dimensions(bytes).or_else(|| svg_image_dimensions(bytes))
}

fn extension_matches(url: &str, extensions: &[&str]) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let file = path.rsplit('/').next().unwrap_or(path);
    let bytes = file.as_bytes();
    extensions.iter().any(|ext| {
        let ext = ext.as_bytes();
        bytes.len() >= ext.len() && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext)
    })
}

fn is_svg_url(url: &str) -> bool {
    let trimmed = url.trim_start();
    let prefix = "data:image/svg+xml";
    let data_svg = trimmed
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(prefix.as_bytes()));
    data_svg || extension_matches(url, &[".svg"])
}

pub(crate) fn is_image_resource(url: &str, content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    ct == ENGINE_IMAGE_MIME
        || ct.starts_with("image/")
        || extension_matches(url, &[".png", ".jpg", ".jpeg", ".gif", ".webp"])
        || is_svg_url(url)
}

pub(crate) fn is_font_resource(url: &str, content_type: &str) -> bool {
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

    /// Drops page-loaded assets and retains only resources preloaded since the previous load.
    pub fn begin_page(&mut self) {
        let had_assets = !self.images.is_empty()
            || !self.fonts_by_url.is_empty()
            || !self.font_faces.is_empty()
            || !self.font_bytes.is_empty();
        self.images.retain(|_, asset| asset.pending);
        self.image_by_url
            .retain(|_, hash| self.images.contains_key(hash));
        self.fonts_by_url.retain(|_, asset| asset.pending);
        self.font_bytes
            .retain(|url, _| self.fonts_by_url.contains_key(url));
        self.font_faces.clear();
        self.image_failed.clear();
        for asset in self.images.values_mut() {
            asset.pending = false;
        }
        for asset in self.fonts_by_url.values_mut() {
            asset.face_ids.clear();
            asset.keys.clear();
            asset.pending = false;
        }
        if had_assets {
            self.images.shrink_to_fit();
            self.image_by_url.shrink_to_fit();
            self.fonts_by_url.shrink_to_fit();
            self.font_faces.shrink_to_fit();
            self.font_bytes.shrink_to_fit();
            self.image_failed.shrink_to_fit();
        }
    }

    /// Returns true and marks the asset pending when `body` matches a preloaded image or font.
    pub fn matches_preloaded(&mut self, url: &str, content_type: &str, body: &[u8]) -> bool {
        if is_image_resource(url, content_type) {
            let Some(hash) = self.image_by_url.get(url).copied() else {
                return false;
            };
            let Some(asset) = self.images.get_mut(&hash) else {
                return false;
            };
            if asset.bytes.as_slice() != body {
                return false;
            }
            asset.pending = true;
            return true;
        }
        if is_font_resource(url, content_type) {
            let Some(asset) = self.fonts_by_url.get_mut(url) else {
                return false;
            };
            let Some(existing) = self.font_bytes.get(url) else {
                return false;
            };
            if existing.as_slice() != body {
                return false;
            }
            asset.pending = true;
            return true;
        }
        false
    }

    /// Returns preloaded image/font bytes as a temporary response for `fetch()` and XHR.
    pub fn fetch_preloaded(&self, url: &str) -> Option<FetchResponse> {
        if let Some(hash) = self.image_by_url.get(url)
            && let Some(asset) = self.images.get(hash)
        {
            return Some(FetchResponse {
                status: 200,
                content_type: asset.content_type.clone(),
                body: asset.bytes.clone(),
            });
        }
        let asset = self.fonts_by_url.get(url)?;
        if let Some(bytes) = self.font_bytes.get(url) {
            return Some(FetchResponse {
                status: 200,
                content_type: asset.content_type.clone(),
                body: bytes.clone(),
            });
        }
        let key = *asset.keys.first()?;
        let face = self.font_faces.get(&key)?;
        Some(FetchResponse {
            status: 200,
            content_type: asset.content_type.clone(),
            body: face.sfnt.clone(),
        })
    }

    pub fn register_image(&mut self, url: &str, bytes: Vec<u8>) -> Option<(u64, u32, u32)> {
        if let Some(existing) = self.image_entry(url) {
            return Some(existing);
        }
        self.insert_image(url, "", bytes, false)
    }

    pub fn register_preloaded_image(&mut self, url: &str, content_type: &str, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.image_failed.remove(url);
        if content_type.eq_ignore_ascii_case(ENGINE_IMAGE_MIME) && bytes.len() == 16 {
            let key = u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes"));
            let width = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
            let height = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
            if key != 0 && width > 0 && height > 0 {
                self.images.insert(
                    key,
                    ImageAsset {
                        bytes: Vec::new(),
                        width,
                        height,
                        hash: key,
                        content_type: ENGINE_IMAGE_MIME.to_owned(),
                        pending: true,
                        engine_ref: true,
                        is_svg: false,
                        svg: RefCell::new(None),
                    },
                );
                self.image_by_url.insert(url.to_owned(), key);
            }
            return;
        }
        if let Some(hash) = self.image_by_url.get(url).copied() {
            if let Some(asset) = self.images.get_mut(&hash)
                && asset.bytes.as_slice() == bytes.as_slice()
            {
                asset.pending = true;
                if !content_type.is_empty() {
                    asset.content_type = content_type.to_owned();
                }
                return;
            }
            let shared = self
                .image_by_url
                .iter()
                .any(|(other, &h)| h == hash && other != url);
            if !shared {
                self.images.remove(&hash);
            }
        }
        if self.insert_image(url, content_type, bytes, true).is_none() {
            self.image_by_url.remove(url);
        }
    }

    fn insert_image(
        &mut self,
        url: &str,
        content_type: &str,
        bytes: Vec<u8>,
        pending: bool,
    ) -> Option<(u64, u32, u32)> {
        let svg_dimensions = svg_image_dimensions(&bytes);
        let is_svg = svg_dimensions.is_some() || is_svg_url(url);
        let (width, height) = match svg_dimensions {
            Some(dims) => dims,
            None if is_svg => (300, 150),
            None => raster_image_dimensions(&bytes)?,
        };
        let hash = fx_hash_u64(&bytes) & HASH_MASK;
        self.images.entry(hash).or_insert_with(|| ImageAsset {
            bytes,
            width,
            height,
            hash,
            content_type: content_type.to_owned(),
            pending,
            engine_ref: false,
            is_svg,
            svg: RefCell::new(None),
        });
        if let Some(asset) = self.images.get_mut(&hash) {
            asset.pending |= pending;
        }
        self.image_by_url.insert(url.to_owned(), hash);
        Some((hash, width, height))
    }

    /// Registers a persistent UA system font (shaping bytes mapped to its raster asset path).
    pub fn register_ua_font(
        &mut self,
        page_fonts: &mut wave_text::fonts::FontRegistry,
        asset_path: &str,
        bytes: Vec<u8>,
    ) {
        if bytes.is_empty() {
            return;
        }
        let Ok(ids) = self.ua_fonts.register_font_bytes(bytes, None, Vec::new()) else {
            return;
        };
        if let Some(family) = ua_family_for_path(asset_path)
            && !self
                .ua_families
                .iter()
                .any(|name| name.eq_ignore_ascii_case(family))
        {
            self.ua_families.push(family.to_owned());
        }
        for id in ids {
            if let Some((sfnt, face_index)) = self.ua_fonts.font_data(id) {
                let key = font_data_key(fx_hash_u64(sfnt), face_index);
                self.ua_font_faces.insert(
                    key,
                    FontFaceEntry {
                        url: asset_path.to_owned(),
                        face_index,
                        sfnt: Vec::new(),
                    },
                );
            }
        }
        configure_ua_font_fallbacks(&mut self.ua_fonts, &self.ua_families);
        *page_fonts = self.ua_fonts.clone();
    }

    /// Copies persistent UA system fonts into a fresh page `FontRegistry`, then registers any
    /// author `@font-face` fonts preloaded with family metadata so they shape before first layout.
    pub fn apply_ua_fonts(&mut self, page_fonts: &mut wave_text::fonts::FontRegistry) {
        *page_fonts = self.ua_fonts.clone();
        let pending: Vec<String> = self
            .fonts_by_url
            .iter()
            .filter(|(_, asset)| asset.face_ids.is_empty() && asset.author.is_some())
            .map(|(url, _)| url.clone())
            .collect();
        for url in pending {
            self.register_early_author_font(page_fonts, &url);
        }
    }

    fn register_early_author_font(
        &mut self,
        page_fonts: &mut wave_text::fonts::FontRegistry,
        url: &str,
    ) {
        let Some(meta) = self.fonts_by_url.get(url).and_then(|a| a.author.clone()) else {
            return;
        };
        let Some(bytes) = self.font_bytes.remove(url) else {
            return;
        };
        let desc = FontFaceDescriptors {
            family: Some(meta.family),
            weight_min: Some(meta.weight_min),
            weight_max: Some(meta.weight_max),
            style: Some(meta.style),
            stretch: Some(100.0),
            unicode_ranges: Vec::new(),
        };
        let Ok(ids) = page_fonts.register_font_with_descriptors(bytes, desc) else {
            return;
        };
        let (mut face_ids, mut keys) = (Vec::new(), Vec::new());
        for id in ids {
            face_ids.push(id.index());
            if let Some((sfnt, face_index)) = page_fonts.font_data(id) {
                let key = font_data_key(fx_hash_u64(sfnt), face_index);
                keys.push(key);
                self.font_faces.insert(
                    key,
                    FontFaceEntry {
                        url: url.to_owned(),
                        face_index,
                        sfnt: sfnt.to_vec(),
                    },
                );
            }
        }
        if let Some(asset) = self.fonts_by_url.get_mut(url) {
            asset.face_ids = face_ids;
            asset.keys = keys;
        }
    }

    pub fn register_preloaded_font(&mut self, url: &str, content_type: &str, body: Vec<u8>) {
        if body.is_empty() {
            return;
        }
        let unchanged = self
            .font_bytes
            .get(url)
            .is_some_and(|existing| existing.as_slice() == body.as_slice());
        if !unchanged {
            self.font_bytes.insert(url.to_owned(), body);
        }
        let (stored_type, meta) = split_font_content_type(content_type);
        let asset = self
            .fonts_by_url
            .entry(url.to_owned())
            .or_insert_with(|| FontAsset {
                face_ids: Vec::new(),
                keys: Vec::new(),
                content_type: String::new(),
                pending: false,
                author: None,
            });
        asset.pending = true;
        if !stored_type.is_empty() {
            asset.content_type = stored_type;
        }
        if let Some(meta) = meta {
            asset.author = Some(meta);
        }
    }
}

fn parse_font_style_value(raw: &str) -> FontStyle {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("italic") {
        FontStyle::Italic
    } else if lower.starts_with("oblique") {
        FontStyle::Oblique(0.0)
    } else {
        FontStyle::Normal
    }
}

fn split_font_content_type(content_type: &str) -> (String, Option<AuthorFontMeta>) {
    let mut base = String::new();
    let mut family: Option<String> = None;
    let mut weight_min: Option<f32> = None;
    let mut weight_max: Option<f32> = None;
    let mut style = FontStyle::Normal;
    let mut saw_meta = false;
    for (index, part) in content_type.split(';').enumerate() {
        let trimmed = part.trim();
        if index == 0 {
            base = trimmed.to_owned();
            continue;
        }
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        let raw_bytes = crate::cdp::paint::percent_decode(value.trim());
        let decoded = String::from_utf8_lossy(&raw_bytes).into_owned();
        match name.trim().to_ascii_lowercase().as_str() {
            "x-kitesurf-font-family" => {
                saw_meta = true;
                if !decoded.is_empty() {
                    family = Some(decoded);
                }
            }
            "x-kitesurf-font-weight-min" => {
                saw_meta = true;
                weight_min = decoded.trim().parse::<f32>().ok();
            }
            "x-kitesurf-font-weight-max" => {
                saw_meta = true;
                weight_max = decoded.trim().parse::<f32>().ok();
            }
            "x-kitesurf-font-style" => {
                saw_meta = true;
                style = parse_font_style_value(&decoded);
            }
            _ => {}
        }
    }
    let stored = if saw_meta {
        base
    } else {
        content_type.to_owned()
    };
    let min = weight_min.unwrap_or(400.0).clamp(1.0, 1000.0);
    let max = weight_max.unwrap_or(min).max(min).clamp(1.0, 1000.0);
    let meta = family.map(|family| AuthorFontMeta {
        family,
        weight_min: min,
        weight_max: max,
        style,
    });
    (stored, meta)
}

pub struct WaveWindResourceProvider<'a> {
    pub doc: &'a wave_dom::Document,
    pub fonts: &'a wave_text::fonts::FontRegistry,
    pub images: &'a FxHashMap<u64, ImageAsset>,
    pub image_by_url: &'a FxHashMap<String, u64>,
}

fn lookup_image(
    images: &FxHashMap<u64, ImageAsset>,
    image_by_url: &FxHashMap<String, u64>,
    url: &str,
) -> Option<(u64, u32, u32)> {
    let entry = |key: &str| -> Option<(u64, u32, u32)> {
        let hash = *image_by_url.get(key)?;
        let asset = images.get(&hash)?;
        Some((hash, asset.width, asset.height))
    };
    if let Some(found) = entry(url) {
        return Some(found);
    }
    let trimmed = url.trim();
    if trimmed != url
        && let Some(found) = entry(trimmed)
    {
        return Some(found);
    }
    let base = trimmed.split_once('#').map_or(trimmed, |(base, _)| base);
    if base != trimmed { entry(base) } else { None }
}

impl PaintResourceProvider for WaveWindResourceProvider<'_> {
    fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
        if crate::dom_bindings::canvas2d::has_canvas_ops(node.raw())
            || crate::webgl::has_webgl_context(node.raw())
        {
            return Some(ReplacedResource::Canvas(wave_paint::CanvasResource {
                image_hash: 0,
            }));
        }
        let ReplacedData::Image(state) = self.doc.element(node)?.replaced()? else {
            return None;
        };
        if !state.loaded || state.failed {
            return None;
        }
        let (hash, _, _) = lookup_image(self.images, self.image_by_url, &state.src)?;
        let asset = self.images.get(&hash)?;
        if asset.is_svg {
            let bytes = &asset.bytes;
            let width = asset.width as f32;
            let height = asset.height as f32;
            let mut cached = asset.svg.borrow_mut();
            let commands = cached
                .get_or_insert_with(|| crate::cdp::paint::svg_paint_commands(bytes, width, height));
            return Some(ReplacedResource::Svg(SvgResource {
                commands: commands.clone(),
                natural_width: width,
                natural_height: height,
            }));
        }
        let resource = ImageResource {
            image_hash: hash,
            natural_width: asset.width as f32,
            natural_height: asset.height as f32,
            object_fit: None,
        };
        Some(ReplacedResource::Image(resource))
    }
    fn background_image(&self, _node: NodeId, url: &str) -> Option<(u64, f32, f32)> {
        let (hash, width, height) = lookup_image(self.images, self.image_by_url, url)?;
        Some((hash, width as f32, height as f32))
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
            let format = if asset.engine_ref {
                IMAGE_FORMAT_ENGINE_REF
            } else {
                IMAGE_FORMAT_ENCODED
            };
            sink.register_image_resource(hash, asset.width, asset.height, format, &hint);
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

fn ua_family_for_path(asset_path: &str) -> Option<&'static str> {
    if asset_path.contains("NotoSansMono") {
        Some("Noto Sans Mono")
    } else if asset_path.contains("NotoSansSymbols2") {
        Some("Noto Sans Symbols 2")
    } else if asset_path.contains("NotoSansSymbols") {
        Some("Noto Sans Symbols")
    } else if asset_path.contains("NotoSerif") {
        Some("Noto Serif")
    } else if asset_path.contains("NotoSans") {
        Some("Noto Sans")
    } else {
        None
    }
}

fn configure_ua_font_fallbacks(reg: &mut wave_text::fonts::FontRegistry, families: &[String]) {
    use wave_text::fonts::GenericFamily;
    let find = |needle: &str| {
        families
            .iter()
            .find(|name| name.eq_ignore_ascii_case(needle))
            .map(String::as_str)
    };
    let sans = find("Noto Sans").or_else(|| families.first().map(String::as_str));
    let Some(sans) = sans else { return };
    let serif = find("Noto Serif").unwrap_or(sans);
    let mono = find("Noto Sans Mono").unwrap_or(sans);
    for (generic, family) in [
        (GenericFamily::SansSerif, sans),
        (GenericFamily::SystemUi, sans),
        (GenericFamily::Serif, serif),
        (GenericFamily::Monospace, mono),
        (GenericFamily::Cursive, sans),
        (GenericFamily::Fantasy, sans),
        (GenericFamily::Emoji, sans),
    ] {
        reg.set_generic_family(generic, family);
    }
    for alias in [
        "Arial",
        "Helvetica",
        "Helvetica Neue",
        "Liberation Sans",
        "Segoe UI",
        "Roboto",
        "-apple-system",
        "BlinkMacSystemFont",
    ] {
        reg.register_family_alias(alias, sans);
    }
    for alias in [
        "Times",
        "Times New Roman",
        "Georgia",
        "Liberation Serif",
        "Linux Libertine",
    ] {
        reg.register_family_alias(alias, serif);
    }
    for alias in ["Courier", "Courier New", "Liberation Mono"] {
        reg.register_family_alias(alias, mono);
    }
    let refs: Vec<&str> = families.iter().map(String::as_str).collect();
    reg.set_fallback_families(&refs);
}

fn draw_canvas_node_callback(
    node: NodeId,
    rect: PhysicalRect,
    sink: &mut dyn wave_paint::PaintSink,
) -> bool {
    if crate::webgl::draw_webgl_canvas(node.raw(), rect, sink) {
        return true;
    }
    if !crate::dom_bindings::canvas2d::has_canvas_ops(node.raw()) {
        return false;
    }
    crate::dom_bindings::canvas2d::replay_canvas(node.raw(), rect, sink);
    true
}

type WebGlCanvasImage = (u32, u64, u32, u32, u8, Vec<u8>);

/// Registers each painted WebGL framebuffer as an inline KSC0 image resource.
fn register_webgl_images(sink: &mut Ksc0Sink, images: &[WebGlCanvasImage]) {
    if images.is_empty() {
        return;
    }
    let used: FxHashSet<u64> = sink.used_image_hashes().into_iter().collect();
    for (_, hash, width, height, format, bytes) in images {
        if *width > 0 && *height > 0 && used.contains(hash) {
            sink.register_image_resource(*hash, *width, *height, *format, bytes);
        }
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
    for asset in resources.images.values() {
        sink.set_image_dimensions(asset.hash, asset.width, asset.height);
    }
    let webgl_images = crate::webgl::collect_canvas_images(page);
    for &(_, hash, width, height, _, _) in &webgl_images {
        sink.set_image_dimensions(hash, width, height);
    }
    sink.set_canvas_drawer(draw_canvas_node_callback);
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
    register_webgl_images(sink, &webgl_images);
}

pub fn render_frame(page: &mut WavePage, resources: &ResourceStore) -> Vec<u8> {
    page.ensure_layout();
    page.layout
        .ensure_visible_inline_shaped(&page.doc, &mut page.text);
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
    let scroll_x = state.scroll_x.max(0.0) as f32;
    let scroll_y = state.scroll_y.max(0.0) as f32;
    let WaveWindState {
        page, resources, ..
    } = state;
    page.layout.set_page_scroll(scroll_x, scroll_y);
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
        let content_type = resources
            .fonts_by_url
            .get(&resolved)
            .map(|asset| asset.content_type.clone())
            .unwrap_or_default();
        let registered = resources
            .fonts_by_url
            .get(&resolved)
            .is_some_and(|asset| !asset.face_ids.is_empty());
        if registered {
            continue;
        }
        let bytes = resources
            .font_bytes
            .remove(&resolved)
            .or_else(|| {
                let base = resolved
                    .split_once('#')
                    .map_or(resolved.as_str(), |(base, _)| base);
                resources.font_bytes.remove(base)
            })
            .or_else(|| fetch_bytes(preloaded, fetch_hook, &resolved));
        let Some(bytes) = bytes else {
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
        let author = resources
            .fonts_by_url
            .get(&resolved)
            .and_then(|asset| asset.author.clone());
        resources.fonts_by_url.insert(
            resolved,
            FontAsset {
                face_ids,
                keys,
                content_type,
                pending: false,
                author,
            },
        );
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
            let url = resolve_against(base_url, &raw);
            srcs.push((node, raw, url));
        }
    }
    let mut dirty = false;
    for (node, raw, url) in srcs {
        if let Some((_, width, height)) = resources.image_entry(&url) {
            dirty |= apply_image_node(page, node, &url, width, height);
            continue;
        }
        if resources.image_failed.contains(&url) {
            continue;
        }
        let fetched = crate::cdp::paint::decode_svg_data_url(&raw)
            .or_else(|| fetch_bytes(preloaded, fetch_hook, &url));
        let Some(bytes) = fetched else {
            resources.image_failed.insert(url);
            continue;
        };
        let Some((_, width, height)) = resources.register_image(&url, bytes) else {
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
    load_fonts(page, base_url, resources, preloaded, fetch_hook);
    if load_images(page, base_url, resources, preloaded, fetch_hook) {
        page.layout_dirty = true;
        page.doc
            .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }
}

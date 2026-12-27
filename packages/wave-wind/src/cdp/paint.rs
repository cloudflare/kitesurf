// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Screenshot scene recording, paint resource export and background suppression for wave-wind.

use std::cell::RefCell;

use rustc_hash::FxHashMap;
use wave_layout::geometry::PhysicalRect;
use wave_paint::ksc0_sink::{IMAGE_FORMAT_ENCODED, Ksc0Sink};
use wave_paint::{ClipShape, PaintSink, Rgba8, SvgPaintCommand};

use crate::resources::{FontFaceEntry, ImageAsset, ResourceStore, load_page_resources, paint_into_sink};
use crate::state::{WaveWindState, base64_decode};
use crate::traits::WavePage;

use super::host_bridge::base64_encode;
use super::json::{CdpResult, Json, json_obj};

/// Raster coordinates are u16, so no scene clip can exceed this side length.
const MAX_CLIP_DIM: f64 = 65535.0;
const BATCH_KIND_IMAGE: u8 = 2;
const BATCH_KIND_FONT_DATA: u8 = 3;

#[derive(Default)]
struct PaintConfig {
    suppress_backgrounds: bool,
}

thread_local! {
    static PAINT_CONFIG: RefCell<PaintConfig> = RefCell::new(PaintConfig::default());
}

/// True while `setSuppressBackgrounds` has asked screenshots to skip the canvas fill.
fn suppress_backgrounds() -> bool {
    PAINT_CONFIG.with(|cell| cell.borrow().suppress_backgrounds)
}

fn store_suppress_backgrounds(enabled: bool) -> bool {
    PAINT_CONFIG.with(|cell| {
        let mut config = cell.borrow_mut();
        let changed = config.suppress_backgrounds != enabled;
        config.suppress_backgrounds = enabled;
        changed
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SceneClip {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

fn read_clip(params: &Json) -> Option<SceneClip> {
    let clip = params.get("clip")?;
    let x = clip.get("x").and_then(Json::as_f64)?;
    let y = clip.get("y").and_then(Json::as_f64)?;
    let width = clip.get("width").and_then(Json::as_f64)?;
    let height = clip.get("height").and_then(Json::as_f64)?;
    if ![x, y, width, height].iter().all(|v| v.is_finite()) || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(SceneClip {
        x: x.floor() as i32,
        y: y.floor() as i32,
        width: width.ceil().clamp(1.0, MAX_CLIP_DIM) as u32,
        height: height.ceil().clamp(1.0, MAX_CLIP_DIM) as u32,
    })
}

struct SceneFrame {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

struct ClipPlan {
    out_w: u32,
    out_h: u32,
    clip_rect: PhysicalRect,
}

fn plan_clip(
    clip: Option<SceneClip>,
    page: &WavePage,
    entry_scroll: (f32, f32),
    document_crop: bool,
) -> ClipPlan {
    let viewport = page.doc.viewport();
    let Some(clip) = clip else {
        let w = viewport.width.max(1.0).round() as u32;
        let h = viewport.height.max(1.0).round() as u32;
        return ClipPlan {
            out_w: w,
            out_h: h,
            clip_rect: PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: w as f32,
                height: h as f32,
            },
        };
    };
    let overhang_x = (-clip.x).max(0) as u32;
    let overhang_y = (-clip.y).max(0) as u32;
    let w = clip
        .width
        .saturating_sub(overhang_x)
        .min(MAX_CLIP_DIM as u32);
    let h = clip
        .height
        .saturating_sub(overhang_y)
        .min(MAX_CLIP_DIM as u32);
    let sx = clip.x.max(0) as f32;
    let sy = clip.y.max(0) as f32;
    let (x, y) = if document_crop {
        (sx, sy)
    } else {
        (sx - entry_scroll.0, sy - entry_scroll.1)
    };
    ClipPlan {
        out_w: w,
        out_h: h,
        clip_rect: PhysicalRect {
            x,
            y,
            width: w as f32,
            height: h as f32,
        },
    }
}

fn prepare_visible_inline_text(page: &mut WavePage, paint_scroll: (f32, f32), rows: (f32, f32)) {
    let keep = page.layout.inline_keep_extent();
    page.layout.evict_far_text();
    page.layout.set_page_scroll(paint_scroll.0, paint_scroll.1);
    let extent = keep.map_or(rows, |k| (k.0.min(rows.0), k.1.max(rows.1)));
    page.layout.set_inline_keep_extent(Some(extent));
    if page.layout.auto_visibility_changed() {
        page.layout
            .layout_document_incremental(&mut page.doc, &mut page.text);
    }
    page.layout
        .ensure_visible_inline_shaped(&page.doc, &mut page.text);
    page.layout.set_inline_keep_extent(keep);
}

fn render_scene_frame(
    page: &mut WavePage,
    resources: &ResourceStore,
    scroll_x: f64,
    scroll_y: f64,
    clip: Option<SceneClip>,
    omit_background: bool,
    document_crop: bool,
) -> SceneFrame {
    page.ensure_layout();
    let entry_scroll = (scroll_x.max(0.0) as f32, scroll_y.max(0.0) as f32);
    let plan = plan_clip(clip, page, entry_scroll, document_crop);
    if plan.out_w == 0 || plan.out_h == 0 {
        return SceneFrame {
            bytes: Vec::new(),
            width: 0,
            height: 0,
        };
    }
    let (paint_scroll, rows) = if document_crop {
        (
            (0.0, 0.0),
            (plan.clip_rect.y, plan.clip_rect.y + plan.clip_rect.height),
        )
    } else {
        (
            entry_scroll,
            (
                entry_scroll.1 + plan.clip_rect.y,
                entry_scroll.1 + plan.clip_rect.y + plan.clip_rect.height,
            ),
        )
    };
    prepare_visible_inline_text(page, paint_scroll, rows);
    let mut sink = Ksc0Sink::new(plan.out_w, plan.out_h, false);
    let offset_x = -f64::from(plan.clip_rect.x);
    let offset_y = -f64::from(plan.clip_rect.y);
    if offset_x != 0.0 || offset_y != 0.0 {
        sink.push_transform([1.0, 0.0, 0.0, 1.0, offset_x, offset_y]);
    }
    page.paint
        .set_omit_background(omit_background || suppress_backgrounds());
    paint_into_sink(page, resources, plan.clip_rect, &mut sink);
    page.paint.set_omit_background(false);
    if document_crop {
        page.layout.set_page_scroll(entry_scroll.0, entry_scroll.1);
    }
    page.last_ksc0_ops = sink.op_count();
    let bytes = sink.finish().to_vec();
    page.last_ksc0_bytes = bytes.len();
    page.paint_runs += 1;
    SceneFrame {
        bytes,
        width: plan.out_w,
        height: plan.out_h,
    }
}

/// `__ks.recordScene`: records a KSC0 frame, clipped and/or transparent as requested.
pub(super) fn cdp_record_scene(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let clip = read_clip(params);
    let omit_background = params
        .get("omitBackground")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let document_crop = params
        .get("documentCrop")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let (scroll_x, scroll_y, frame) = {
        let mut state = engine.state.borrow_mut();
        load_page_resources(&mut state);
        let scroll_x = state.scroll_x;
        let scroll_y = state.scroll_y;
        let WaveWindState {
            page, resources, ..
        } = &mut *state;
        let frame = render_scene_frame(
            page,
            resources,
            scroll_x,
            scroll_y,
            clip,
            omit_background,
            document_crop,
        );
        (scroll_x, scroll_y, frame)
    };
    let binary = params
        .get("binary")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let scene_field = if binary {
        let scene_len = frame.bytes.len();
        crate::store_last_scene(frame.bytes);
        ("sceneLen", Json::Number(scene_len as f64))
    } else {
        ("sceneBase64", Json::String(base64_encode(&frame.bytes)))
    };
    Ok(json_obj(vec![
        scene_field,
        ("width", Json::Number(f64::from(frame.width))),
        ("height", Json::Number(f64::from(frame.height))),
        ("scrollX", Json::Number(scroll_x)),
        ("scrollY", Json::Number(scroll_y)),
    ]))
}

fn hash_list(params: &Json, base64_key: &str, array_key: &str) -> Vec<u64> {
    let bytes = if let Some(encoded) = params.get(base64_key).and_then(Json::as_str) {
        base64_decode(encoded)
    } else if let Some(Json::Array(items)) = params.get(array_key) {
        items
            .iter()
            .filter_map(Json::as_u32)
            .map(|value| value as u8)
            .collect()
    } else {
        Vec::new()
    };
    bytes
        .chunks_exact(8)
        .map(|chunk| u64::from_le_bytes(chunk.try_into().expect("8 byte hash")))
        .collect()
}

fn encode_paint_resources(
    resources: &ResourceStore,
    image_hashes: &[u64],
    font_keys: &[u64],
) -> Vec<u8> {
    let mut images: Vec<&ImageAsset> = image_hashes
        .iter()
        .filter_map(|hash| resources.images.get(hash))
        .collect();
    images.sort_unstable_by_key(|asset| asset.hash);
    images.dedup_by_key(|asset| asset.hash);
    let mut fonts: Vec<(u64, &FontFaceEntry)> = font_keys
        .iter()
        .filter_map(|key| {
            resources
                .font_faces
                .get(key)
                .or_else(|| resources.ua_font_faces.get(key))
                .map(|face| (*key, face))
        })
        .collect();
    fonts.sort_unstable_by_key(|(key, _)| *key);
    fonts.dedup_by_key(|(key, _)| *key);
    let mut out = Vec::new();
    let count = (images.len() + fonts.len()) as u32;
    out.extend_from_slice(&count.to_le_bytes());
    for asset in images {
        let format = if asset.engine_ref {
            crate::resources::IMAGE_FORMAT_ENGINE_REF
        } else {
            IMAGE_FORMAT_ENCODED
        };
        let payload_len = 17 + asset.bytes.len() as u32;
        out.push(BATCH_KIND_IMAGE);
        out.extend_from_slice(&asset.hash.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&asset.width.to_le_bytes());
        out.extend_from_slice(&asset.height.to_le_bytes());
        out.push(format);
        out.extend_from_slice(&asset.width.to_le_bytes());
        out.extend_from_slice(&asset.height.to_le_bytes());
        out.extend_from_slice(&asset.bytes);
    }
    for (key, face) in fonts {
        let is_asset =
            face.face_index == 0 && face.sfnt.is_empty() && face.url.starts_with("/fonts/");
        let body: &[u8] = if is_asset {
            face.url.as_bytes()
        } else {
            &face.sfnt
        };
        out.push(BATCH_KIND_FONT_DATA);
        out.extend_from_slice(&key.to_le_bytes());
        out.extend_from_slice(&(5 + body.len() as u32).to_le_bytes());
        out.push(u8::from(is_asset));
        out.extend_from_slice(&face.face_index.to_le_bytes());
        out.extend_from_slice(body);
    }
    out
}

const SVG_DEFAULT_WIDTH: u32 = 300;
const SVG_DEFAULT_HEIGHT: u32 = 150;
type SvgRules = Vec<(String, Vec<(String, String)>)>;
const SVG_SKIP_TAGS: &[&str] = &[
    "defs",
    "clippath",
    "mask",
    "pattern",
    "lineargradient",
    "radialgradient",
    "symbol",
    "marker",
    "style",
    "title",
    "desc",
    "metadata",
    "script",
    "filter",
    "text",
];

struct SvgScanner<'a> {
    src: &'a str,
    pos: usize,
}

struct SvgTag<'a> {
    name: &'a str,
    attrs: Vec<(&'a str, &'a str)>,
    closing: bool,
    self_closing: bool,
}

impl<'a> SvgScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn skip_bang_tag(&self, start: usize) -> usize {
        let bytes = self.src.as_bytes();
        let mut i = start;
        let mut quote = 0u8;
        while i < bytes.len() {
            let byte = bytes[i];
            if quote != 0 {
                if byte == quote {
                    quote = 0;
                }
            } else if byte == b'"' || byte == b'\'' {
                quote = byte;
            } else if byte == b'>' {
                return i + 1;
            }
            i += 1;
        }
        bytes.len()
    }

    fn scan_attr_value(&self, i: &mut usize) -> &'a str {
        let bytes = self.src.as_bytes();
        if *i < bytes.len() && (bytes[*i] == b'"' || bytes[*i] == b'\'') {
            let quote = bytes[*i];
            *i += 1;
            let start = *i;
            while *i < bytes.len() && bytes[*i] != quote {
                *i += 1;
            }
            let value = &self.src[start..*i];
            if *i < bytes.len() {
                *i += 1;
            }
            return value;
        }
        let start = *i;
        while *i < bytes.len() && !bytes[*i].is_ascii_whitespace() && bytes[*i] != b'>' {
            *i += 1;
        }
        &self.src[start..*i]
    }

    fn scan_attributes(&self, mut i: usize) -> (Vec<(&'a str, &'a str)>, usize, bool) {
        let bytes = self.src.as_bytes();
        let mut attrs = Vec::new();
        let mut self_closing = false;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' {
                self_closing = true;
                i += 1;
                continue;
            }
            let attr_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'=' | b'>' | b'/')
            {
                i += 1;
            }
            if i == attr_start {
                i += 1;
                continue;
            }
            let attr_name = &self.src[attr_start..i];
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut value = "";
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = self.scan_attr_value(&mut i);
            }
            attrs.push((attr_name, value));
        }
        (attrs, i, self_closing)
    }

    fn next_tag(&mut self) -> Option<SvgTag<'a>> {
        let bytes = self.src.as_bytes();
        loop {
            let rest = &self.src[self.pos..];
            let lt = rest.find('<')?;
            self.pos += lt;
            let after = &self.src[self.pos..];
            if after.starts_with("<!--") {
                self.pos = self.src[self.pos + 4..]
                    .find("-->")
                    .map_or(self.src.len(), |offset| self.pos + 4 + offset + 3);
                continue;
            }
            if after.starts_with("<?") {
                self.pos = self.src[self.pos + 2..]
                    .find("?>")
                    .map_or(self.src.len(), |offset| self.pos + 2 + offset + 2);
                continue;
            }
            if after.starts_with("<![CDATA[") {
                self.pos = self.src[self.pos + 9..]
                    .find("]]>")
                    .map_or(self.src.len(), |offset| self.pos + 9 + offset + 3);
                continue;
            }
            if after.starts_with("<!") {
                self.pos = self.skip_bang_tag(self.pos + 2);
                continue;
            }
            let mut i = self.pos + 1;
            let closing = bytes.get(i) == Some(&b'/');
            if closing {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let name_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'>' | b'/')
            {
                i += 1;
            }
            if i == name_start {
                self.pos = (self.pos + 1).min(self.src.len());
                continue;
            }
            let name = &self.src[name_start..i];
            let (attrs, next_pos, self_closing) = self.scan_attributes(i);
            self.pos = next_pos;
            return Some(SvgTag {
                name,
                attrs,
                closing,
                self_closing,
            });
        }
    }
}

fn attr<'a>(tag: &SvgTag<'a>, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| *value)
}

fn first_open_tag<'a>(scanner: &mut SvgScanner<'a>) -> Option<SvgTag<'a>> {
    loop {
        let tag = scanner.next_tag()?;
        if !tag.closing {
            return Some(tag);
        }
    }
}

fn svg_root_tag<'a>(text: &'a str) -> Option<SvgTag<'a>> {
    let mut scanner = SvgScanner::new(text);
    let tag = first_open_tag(&mut scanner)?;
    tag.name.eq_ignore_ascii_case("svg").then_some(tag)
}

fn skip_sep(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
        *i += 1;
    }
}

fn read_number(source: &str, i: &mut usize) -> Option<f64> {
    let bytes = source.as_bytes();
    skip_sep(bytes, i);
    let start = *i;
    if *i < bytes.len() && matches!(bytes[*i], b'+' | b'-') {
        *i += 1;
    }
    let mut digits = 0usize;
    while *i < bytes.len() && bytes[*i].is_ascii_digit() {
        *i += 1;
        digits += 1;
    }
    if *i < bytes.len() && bytes[*i] == b'.' {
        *i += 1;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        *i = start;
        return None;
    }
    if *i < bytes.len() && matches!(bytes[*i], b'e' | b'E') {
        let save = *i;
        *i += 1;
        if *i < bytes.len() && matches!(bytes[*i], b'+' | b'-') {
            *i += 1;
        }
        let exp_start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == exp_start {
            *i = save;
        }
    }
    source[start..*i].parse::<f64>().ok()
}

fn read_flag(source: &str, i: &mut usize) -> Option<bool> {
    let bytes = source.as_bytes();
    skip_sep(bytes, i);
    if *i < bytes.len() && matches!(bytes[*i], b'0' | b'1') {
        let value = bytes[*i] == b'1';
        *i += 1;
        Some(value)
    } else {
        read_number(source, i).map(|value| value != 0.0)
    }
}

fn parse_length_px(value: &str) -> Option<f32> {
    let value = value.trim();
    if value.is_empty() || value.ends_with('%') {
        return None;
    }
    let mut i = 0usize;
    let number = read_number(value, &mut i)?;
    let unit = value[i..].trim().to_ascii_lowercase();
    let scale = match unit.as_str() {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        "em" | "rem" => 16.0,
        "ex" => 8.0,
        _ => return None,
    };
    let px = number * scale;
    px.is_finite().then_some(px as f32)
}

fn parse_view_box(value: &str) -> Option<[f64; 4]> {
    let mut numbers = [0.0f64; 4];
    let mut i = 0usize;
    for slot in &mut numbers {
        *slot = read_number(value, &mut i)?;
    }
    skip_sep(value.as_bytes(), &mut i);
    (i == value.len()).then_some(numbers)
}

fn round_dimension(value: f32) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 1;
    }
    value.round().min(u32::MAX as f32) as u32
}

pub(crate) fn svg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let tag = svg_root_tag(text)?;
    let width = attr(&tag, "width")
        .and_then(parse_length_px)
        .filter(|value| *value > 0.0);
    let height = attr(&tag, "height")
        .and_then(parse_length_px)
        .filter(|value| *value > 0.0);
    let view_box = attr(&tag, "viewbox")
        .and_then(parse_view_box)
        .filter(|view| view[2] > 0.0 && view[3] > 0.0);
    let (out_w, out_h) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => match view_box {
            Some(view) => (w, w * (view[3] as f32 / view[2] as f32)),
            None => (w, SVG_DEFAULT_HEIGHT as f32),
        },
        (None, Some(h)) => match view_box {
            Some(view) => (h * (view[2] as f32 / view[3] as f32), h),
            None => (SVG_DEFAULT_WIDTH as f32, h),
        },
        (None, None) => match view_box {
            Some(view) => (view[2] as f32, view[3] as f32),
            None => (SVG_DEFAULT_WIDTH as f32, SVG_DEFAULT_HEIGHT as f32),
        },
    };
    Some((round_dimension(out_w), round_dimension(out_h)))
}

fn has_prefix_ascii(value: &str, prefix: &str) -> bool {
    value
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

pub(crate) fn decode_svg_data_url(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if !has_prefix_ascii(trimmed, "data:image/svg+xml") {
        return None;
    }
    let (meta, payload) = trimmed.split_once(',')?;
    if !has_prefix_ascii(meta, "data:image/svg+xml") {
        return None;
    }
    let base64 = meta
        .split(';')
        .skip(1)
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    Some(if base64 {
        base64_decode(payload)
    } else {
        percent_decode(payload)
    })
}

#[derive(Clone, Copy)]
struct Affine2 {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Affine2 {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translate(x: f64, y: f64) -> Self {
        Self {
            e: x,
            f: y,
            ..Self::IDENTITY
        }
    }

    fn scale(x: f64, y: f64) -> Self {
        Self {
            a: x,
            d: y,
            ..Self::IDENTITY
        }
    }

    fn rotate(radians: f64) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            a: cos,
            b: sin,
            c: -sin,
            d: cos,
            e: 0.0,
            f: 0.0,
        }
    }

    fn mul(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

fn parse_transform(value: &str) -> Affine2 {
    let bytes = value.as_bytes();
    let mut result = Affine2::IDENTITY;
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'-') {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = &value[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'(' {
            continue;
        }
        i += 1;
        let mut args = [0.0f64; 6];
        let mut count = 0usize;
        loop {
            skip_sep(bytes, &mut i);
            if i >= bytes.len() || bytes[i] == b')' {
                if i < bytes.len() {
                    i += 1;
                }
                break;
            }
            match read_number(value, &mut i) {
                Some(number) => {
                    if count < args.len() {
                        args[count] = number;
                    }
                    count += 1;
                }
                None => i += 1,
            }
        }
        let arg = |index: usize| args.get(index).copied().unwrap_or(0.0);
        let local = match name.to_ascii_lowercase().as_str() {
            "translate" => Affine2::translate(arg(0), if count > 1 { arg(1) } else { 0.0 }),
            "scale" => Affine2::scale(arg(0), if count > 1 { arg(1) } else { arg(0) }),
            "rotate" => {
                let rotation = Affine2::rotate(arg(0).to_radians());
                if count >= 3 {
                    Affine2::translate(arg(1), arg(2))
                        .mul(rotation)
                        .mul(Affine2::translate(-arg(1), -arg(2)))
                } else {
                    rotation
                }
            }
            "matrix" if count >= 6 => Affine2 {
                a: arg(0),
                b: arg(1),
                c: arg(2),
                d: arg(3),
                e: arg(4),
                f: arg(5),
            },
            "skewx" => Affine2 {
                c: arg(0).to_radians().tan(),
                ..Affine2::IDENTITY
            },
            "skewy" => Affine2 {
                b: arg(0).to_radians().tan(),
                ..Affine2::IDENTITY
            },
            _ => Affine2::IDENTITY,
        };
        result = result.mul(local);
    }
    result
}

fn view_box_transform(view: [f64; 4], preserve: &str, width: f64, height: f64) -> Affine2 {
    let (min_x, min_y, vb_w, vb_h) = (view[0], view[1], view[2], view[3]);
    let mut parts = preserve.split_ascii_whitespace();
    let align = parts.next().unwrap_or("xMidYMid");
    let slice = parts
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case("slice"));
    if align.eq_ignore_ascii_case("none") {
        let sx = width / vb_w;
        let sy = height / vb_h;
        return Affine2 {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: -min_x * sx,
            f: -min_y * sy,
        };
    }
    let sx = width / vb_w;
    let sy = height / vb_h;
    let scale = if slice { sx.max(sy) } else { sx.min(sy) };
    let extra_x = width - vb_w * scale;
    let extra_y = height - vb_h * scale;
    let align_x = if align.contains("xMin") {
        0.0
    } else if align.contains("xMax") {
        extra_x
    } else {
        extra_x * 0.5
    };
    let align_y = if align.contains("YMin") {
        0.0
    } else if align.contains("YMax") {
        extra_y
    } else {
        extra_y * 0.5
    };
    Affine2 {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: scale,
        e: align_x - min_x * scale,
        f: align_y - min_y * scale,
    }
}

#[derive(Clone, Copy)]
enum SvgPaint {
    None,
    Color(Rgba8),
}

#[derive(Clone, Copy)]
struct SvgState {
    fill: SvgPaint,
    stroke: SvgPaint,
    stroke_width: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    opacity: f32,
    color: Rgba8,
    transform: Affine2,
    hidden: bool,
    display_none: bool,
}

fn default_svg_state() -> SvgState {
    SvgState {
        fill: SvgPaint::Color(Rgba8::BLACK),
        stroke: SvgPaint::None,
        stroke_width: 1.0,
        fill_opacity: 1.0,
        stroke_opacity: 1.0,
        opacity: 1.0,
        color: Rgba8::BLACK,
        transform: Affine2::IDENTITY,
        hidden: false,
        display_none: false,
    }
}

fn parse_alpha(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    if let Some(percent) = trimmed.strip_suffix('%') {
        return percent
            .trim()
            .parse::<f32>()
            .ok()
            .map(|v| (v / 100.0).clamp(0.0, 1.0));
    }
    trimmed.parse::<f32>().ok().map(|v| v.clamp(0.0, 1.0))
}

fn parse_color(value: &str) -> Option<Rgba8> {
    if let Some(hex) = value.strip_prefix('#') {
        let bytes = hex.as_bytes();
        let digit = |index: usize| bytes.get(index).and_then(|byte| hex_digit(*byte));
        return match bytes.len() {
            3 => Some(Rgba8::new(
                digit(0)? * 17,
                digit(1)? * 17,
                digit(2)? * 17,
                255,
            )),
            4 => Some(Rgba8::new(
                digit(0)? * 17,
                digit(1)? * 17,
                digit(2)? * 17,
                digit(3)? * 17,
            )),
            6 => Some(Rgba8::new(
                (digit(0)? << 4) | digit(1)?,
                (digit(2)? << 4) | digit(3)?,
                (digit(4)? << 4) | digit(5)?,
                255,
            )),
            8 => Some(Rgba8::new(
                (digit(0)? << 4) | digit(1)?,
                (digit(2)? << 4) | digit(3)?,
                (digit(4)? << 4) | digit(5)?,
                (digit(6)? << 4) | digit(7)?,
            )),
            _ => None,
        };
    }
    if let Some(rest) = value
        .strip_prefix("rgb(")
        .or_else(|| value.strip_prefix("rgba("))
    {
        let inner = rest.strip_suffix(')').unwrap_or(rest);
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        let channel = |part: &str| -> u8 {
            if let Some(percent) = part.strip_suffix('%') {
                let value = percent.trim().parse::<f32>().unwrap_or(0.0);
                (value * 2.55).round().clamp(0.0, 255.0) as u8
            } else {
                let value = part.trim().parse::<f32>().unwrap_or(0.0);
                value.round().clamp(0.0, 255.0) as u8
            }
        };
        let alpha = |part: &str| -> u8 {
            if let Some(percent) = part.strip_suffix('%') {
                let value = percent.trim().parse::<f32>().unwrap_or(100.0);
                (value * 2.55).round().clamp(0.0, 255.0) as u8
            } else {
                let value = part.trim().parse::<f32>().unwrap_or(1.0);
                (value * 255.0).round().clamp(0.0, 255.0) as u8
            }
        };
        let red = channel(parts.first()?);
        let green = channel(parts.get(1)?);
        let blue = channel(parts.get(2)?);
        let alpha = parts.get(3).map_or(255, |part| alpha(part));
        return Some(Rgba8::new(red, green, blue, alpha));
    }
    let named = match value {
        "black" => [0, 0, 0, 255],
        "white" => [255, 255, 255, 255],
        "red" => [255, 0, 0, 255],
        "green" => [0, 128, 0, 255],
        "lime" => [0, 255, 0, 255],
        "blue" => [0, 0, 255, 255],
        "yellow" => [255, 255, 0, 255],
        "cyan" | "aqua" => [0, 255, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255, 255],
        "gray" | "grey" => [128, 128, 128, 255],
        "silver" => [192, 192, 192, 255],
        "maroon" => [128, 0, 0, 255],
        "olive" => [128, 128, 0, 255],
        "navy" => [0, 0, 128, 255],
        "teal" => [0, 128, 128, 255],
        "purple" => [128, 0, 128, 255],
        "orange" => [255, 165, 0, 255],
        "darkgray" | "darkgrey" => [169, 169, 169, 255],
        "lightgray" | "lightgrey" => [211, 211, 211, 255],
        _ => return None,
    };
    Some(Rgba8::new(named[0], named[1], named[2], named[3]))
}

fn parse_paint(value: &str, gradients: &FxHashMap<String, Rgba8>, current: Rgba8) -> SvgPaint {
    let value = value.trim();
    if value.is_empty() {
        return SvgPaint::Color(Rgba8::BLACK);
    }
    let lower = value.to_ascii_lowercase();
    if lower == "none" || lower == "transparent" {
        return SvgPaint::None;
    }
    if lower == "currentcolor" {
        return SvgPaint::Color(current);
    }
    if lower.starts_with("url(") {
        let end = value.find(')').unwrap_or(value.len());
        let inner = value[4..end]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim_start_matches('#');
        if let Some(color) = gradients.get(inner) {
            return SvgPaint::Color(*color);
        }
        let fallback = value.get(end + 1..).map_or("", str::trim);
        if !fallback.is_empty() {
            return parse_paint(fallback, gradients, current);
        }
        return SvgPaint::Color(Rgba8::BLACK);
    }
    if let Some(color) = parse_color(&lower) {
        return SvgPaint::Color(color);
    }
    SvgPaint::Color(Rgba8::BLACK)
}

fn apply_property(
    state: &mut SvgState,
    name: &str,
    value: &str,
    gradients: &FxHashMap<String, Rgba8>,
) {
    let value = value.trim();
    if name.eq_ignore_ascii_case("fill") {
        state.fill = parse_paint(value, gradients, state.color);
    } else if name.eq_ignore_ascii_case("stroke") {
        state.stroke = parse_paint(value, gradients, state.color);
    } else if name.eq_ignore_ascii_case("stroke-width")
        && let Some(width) = parse_length_px(value)
    {
        state.stroke_width = width;
    } else if name.eq_ignore_ascii_case("fill-opacity")
        && let Some(opacity) = parse_alpha(value)
    {
        state.fill_opacity = opacity;
    } else if name.eq_ignore_ascii_case("stroke-opacity")
        && let Some(opacity) = parse_alpha(value)
    {
        state.stroke_opacity = opacity;
    } else if name.eq_ignore_ascii_case("opacity")
        && let Some(opacity) = parse_alpha(value)
    {
        state.opacity = opacity;
    } else if name.eq_ignore_ascii_case("color")
        && let SvgPaint::Color(color) = parse_paint(value, gradients, state.color)
    {
        state.color = color;
    } else if name.eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none") {
        state.display_none = true;
    } else if name.eq_ignore_ascii_case("visibility") {
        if value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse") {
            state.hidden = true;
        } else if value.eq_ignore_ascii_case("visible") {
            state.hidden = false;
        }
    } else if name.eq_ignore_ascii_case("transform") {
        state.transform = state.transform.mul(parse_transform(value));
    }
}

fn style_value<'a>(tag: &SvgTag<'a>, name: &str) -> Option<&'a str> {
    let style = attr(tag, "style")?;
    style.split(';').find_map(|part| {
        let (key, value) = part.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn parse_declarations(text: &str) -> Vec<(&str, &str)> {
    text.split(';')
        .filter_map(|part| {
            let (key, value) = part.split_once(':')?;
            (!key.trim().is_empty() && !value.trim().is_empty())
                .then_some((key.trim(), value.trim()))
        })
        .collect()
}

fn parse_css_rules(css: &str) -> SvgRules {
    let mut rules = Vec::new();
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open + 1..].find('}') else {
            break;
        };
        let selector = rest[..open].trim();
        let body = &rest[open + 1..open + 1 + close];
        let declarations: Vec<(String, String)> = parse_declarations(body)
            .into_iter()
            .map(|(key, value)| (key.to_ascii_lowercase(), value.to_owned()))
            .collect();
        if !selector.is_empty() && !declarations.is_empty() {
            rules.push((selector.to_owned(), declarations));
        }
        rest = &rest[open + 1 + close + 1..];
    }
    rules
}

fn selector_matches(selector: &str, tag: &SvgTag) -> bool {
    let selector = selector.trim();
    if selector == "*" {
        return true;
    }
    if let Some(class) = selector.strip_prefix('.') {
        return attr(tag, "class").is_some_and(|classes| {
            classes
                .split_ascii_whitespace()
                .any(|item| item == class.trim())
        });
    }
    if let Some(id) = selector.strip_prefix('#') {
        return attr(tag, "id").is_some_and(|value| value.trim() == id.trim());
    }
    selector
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && tag.name.eq_ignore_ascii_case(selector)
}

fn apply_css_rules(
    state: &mut SvgState,
    tag: &SvgTag,
    rules: &SvgRules,
    gradients: &FxHashMap<String, Rgba8>,
) {
    for (selector, declarations) in rules {
        if !selector.split(',').any(|part| selector_matches(part, tag)) {
            continue;
        }
        for (name, value) in declarations {
            apply_property(state, name, value, gradients);
        }
    }
}

fn build_element_state(
    parent: &SvgState,
    tag: &SvgTag,
    gradients: &FxHashMap<String, Rgba8>,
    rules: &SvgRules,
) -> SvgState {
    let mut state = *parent;
    let parent_opacity = parent.opacity;
    state.opacity = 1.0;
    for &(name, value) in &tag.attrs {
        apply_property(&mut state, name, value, gradients);
    }
    apply_css_rules(&mut state, tag, rules, gradients);
    if let Some(style) = attr(tag, "style") {
        for (name, value) in parse_declarations(style) {
            apply_property(&mut state, name, value, gradients);
        }
    }
    state.opacity = (state.opacity * parent_opacity).clamp(0.0, 1.0);
    state
}

fn is_svg_skip_tag(name: &str) -> bool {
    SVG_SKIP_TAGS
        .iter()
        .any(|tag| name.eq_ignore_ascii_case(tag))
}

fn find_close_tag_start(text: &str, name: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let needle = name.as_bytes();
    let mut i = 0usize;
    while i + needle.len() + 2 <= bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + needle.len()].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn skip_element_content(scanner: &mut SvgScanner, text: &str, name: &str) {
    let rest = &text[scanner.pos..];
    let Some(start) = find_close_tag_start(rest, name) else {
        scanner.pos = text.len();
        return;
    };
    let after = &rest[start..];
    let end = after
        .find('>')
        .map_or(rest.len(), |offset| start + offset + 1);
    scanner.pos += end;
}

fn collect_svg_resources(text: &str) -> (FxHashMap<String, Rgba8>, SvgRules) {
    let mut gradients = FxHashMap::default();
    let mut rules = Vec::new();
    let mut scanner = SvgScanner::new(text);
    let mut active: Option<(String, Vec<Rgba8>)> = None;
    while let Some(tag) = scanner.next_tag() {
        if tag.closing {
            if is_gradient_tag(tag.name)
                && let Some((id, stops)) = active.take()
                && !stops.is_empty()
            {
                gradients.insert(id, average_color(&stops));
            }
            continue;
        }
        if tag.name.eq_ignore_ascii_case("style") && !tag.self_closing {
            let start = scanner.pos;
            let rest = &text[start..];
            if let Some(close) = find_close_tag_start(rest, "style") {
                rules.extend(parse_css_rules(&rest[..close]));
            }
            skip_element_content(&mut scanner, text, "style");
            continue;
        }
        if is_gradient_tag(tag.name) && !tag.self_closing {
            if let Some((id, stops)) = active.take()
                && !stops.is_empty()
            {
                gradients.insert(id, average_color(&stops));
            }
            active = attr(&tag, "id").map(|id| (id.to_owned(), Vec::new()));
            continue;
        }
        if !tag.name.eq_ignore_ascii_case("stop") {
            continue;
        }
        let Some((_, stops)) = active.as_mut() else {
            continue;
        };
        let Some(paint) = attr(&tag, "stop-color").or_else(|| style_value(&tag, "stop-color"))
        else {
            continue;
        };
        let SvgPaint::Color(mut color) = parse_paint(paint, &gradients, Rgba8::BLACK) else {
            continue;
        };
        let opacity = attr(&tag, "stop-opacity")
            .or_else(|| style_value(&tag, "stop-opacity"))
            .and_then(parse_alpha);
        if let Some(opacity) = opacity {
            color.0[3] = (f32::from(color.0[3]) * opacity).round() as u8;
        }
        stops.push(color);
    }
    (gradients, rules)
}

fn is_gradient_tag(name: &str) -> bool {
    name.eq_ignore_ascii_case("lineargradient") || name.eq_ignore_ascii_case("radialgradient")
}

fn average_color(colors: &[Rgba8]) -> Rgba8 {
    let mut sums = [0u32; 4];
    for color in colors {
        for (sum, channel) in sums.iter_mut().zip(color.0) {
            *sum += u32::from(channel);
        }
    }
    let count = colors.len().max(1) as u32;
    Rgba8::new(
        (sums[0] / count) as u8,
        (sums[1] / count) as u8,
        (sums[2] / count) as u8,
        (sums[3] / count) as u8,
    )
}

#[derive(Clone, Copy)]
enum SvgSeg {
    Move(f64, f64),
    Line(f64, f64),
    Quad(f64, f64, f64, f64),
    Curve(f64, f64, f64, f64, f64, f64),
    Close,
}

fn push_move(out: &mut Vec<SvgSeg>, xf: Affine2, point: (f64, f64)) {
    let (x, y) = xf.apply(point.0, point.1);
    out.push(SvgSeg::Move(x, y));
}

fn push_line(out: &mut Vec<SvgSeg>, xf: Affine2, point: (f64, f64)) {
    let (x, y) = xf.apply(point.0, point.1);
    out.push(SvgSeg::Line(x, y));
}

fn push_quad(out: &mut Vec<SvgSeg>, xf: Affine2, control: (f64, f64), point: (f64, f64)) {
    let (cx, cy) = xf.apply(control.0, control.1);
    let (x, y) = xf.apply(point.0, point.1);
    out.push(SvgSeg::Quad(cx, cy, x, y));
}

fn push_curve(
    out: &mut Vec<SvgSeg>,
    xf: Affine2,
    control1: (f64, f64),
    control2: (f64, f64),
    point: (f64, f64),
) {
    let (c1x, c1y) = xf.apply(control1.0, control1.1);
    let (c2x, c2y) = xf.apply(control2.0, control2.1);
    let (x, y) = xf.apply(point.0, point.1);
    out.push(SvgSeg::Curve(c1x, c1y, c2x, c2y, x, y));
}

fn ellipse_point(cx: f64, cy: f64, rx: f64, ry: f64, phi: f64, angle: f64) -> (f64, f64) {
    let (sin_a, cos_a) = angle.sin_cos();
    let (sin_p, cos_p) = phi.sin_cos();
    let x = rx * cos_a;
    let y = ry * sin_a;
    (cx + x * cos_p - y * sin_p, cy + x * sin_p + y * cos_p)
}

fn ellipse_tangent(rx: f64, ry: f64, phi: f64, angle: f64) -> (f64, f64) {
    let (sin_a, cos_a) = angle.sin_cos();
    let (sin_p, cos_p) = phi.sin_cos();
    let x = -rx * sin_a;
    let y = ry * cos_a;
    (x * cos_p - y * sin_p, x * sin_p + y * cos_p)
}

#[allow(clippy::too_many_arguments)]
fn push_arc(
    out: &mut Vec<SvgSeg>,
    xf: Affine2,
    from: (f64, f64),
    to: (f64, f64),
    rx: f64,
    ry: f64,
    rotation_deg: f64,
    large_arc: bool,
    sweep: bool,
) {
    if (from.0 - to.0).abs() < 1e-12 && (from.1 - to.1).abs() < 1e-12 {
        return;
    }
    if !rx.is_finite() || !ry.is_finite() || rx.abs() < 1e-12 || ry.abs() < 1e-12 {
        push_line(out, xf, to);
        return;
    }
    let (rx, ry) = (rx.abs(), ry.abs());
    let phi = rotation_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx = (from.0 - to.0) / 2.0;
    let dy = (from.1 - to.1) / 2.0;
    let x1p = cos_p * dx + sin_p * dy;
    let y1p = -sin_p * dx + cos_p * dy;
    let mut rx2 = rx * rx;
    let mut ry2 = ry * ry;
    let lambda = x1p * x1p / rx2 + y1p * y1p / ry2;
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx2 *= scale * scale;
        ry2 *= scale * scale;
    }
    let eff_rx = rx2.sqrt();
    let eff_ry = ry2.sqrt();
    let num = rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p;
    let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
    let sign = if large_arc != sweep { 1.0 } else { -1.0 };
    let coef = if den.abs() < 1e-12 {
        0.0
    } else {
        sign * (num.max(0.0) / den).sqrt()
    };
    let cxp = coef * eff_rx * y1p / eff_ry;
    let cyp = -coef * eff_ry * x1p / eff_rx;
    let cx = cos_p * cxp - sin_p * cyp + (from.0 + to.0) / 2.0;
    let cy = sin_p * cxp + cos_p * cyp + (from.1 + to.1) / 2.0;
    let ux = (x1p - cxp) / eff_rx;
    let uy = (y1p - cyp) / eff_ry;
    let vx = (-x1p - cxp) / eff_rx;
    let vy = (-y1p - cyp) / eff_ry;
    let theta1 = uy.atan2(ux);
    let mut delta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !sweep && delta > 0.0 {
        delta -= std::f64::consts::TAU;
    }
    if sweep && delta < 0.0 {
        delta += std::f64::consts::TAU;
    }
    if delta == 0.0 {
        push_line(out, xf, to);
        return;
    }
    let segments = (delta.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = delta / segments as f64;
    let alpha = (4.0 / 3.0) * (step / 4.0).tan();
    for index in 0..segments {
        let t1 = theta1 + step * index as f64;
        let t2 = t1 + step;
        let p1 = ellipse_point(cx, cy, eff_rx, eff_ry, phi, t1);
        let p2 = ellipse_point(cx, cy, eff_rx, eff_ry, phi, t2);
        let d1 = ellipse_tangent(eff_rx, eff_ry, phi, t1);
        let d2 = ellipse_tangent(eff_rx, eff_ry, phi, t2);
        let c1 = (p1.0 + alpha * d1.0, p1.1 + alpha * d1.1);
        let c2 = (p2.0 - alpha * d2.0, p2.1 - alpha * d2.1);
        push_curve(out, xf, c1, c2, p2);
    }
}

fn parse_svg_path(data: &str, xf: Affine2, out: &mut Vec<SvgSeg>) {
    let bytes = data.as_bytes();
    let mut i = 0usize;
    let mut cmd: Option<u8> = None;
    let mut cur = (0.0f64, 0.0f64);
    let mut start = (0.0f64, 0.0f64);
    let mut last_cubic: Option<(f64, f64)> = None;
    let mut last_quad: Option<(f64, f64)> = None;
    let mut need_move = true;
    while i < bytes.len() {
        skip_sep(bytes, &mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            let ch = bytes[i];
            i += 1;
            if ch == b'Z' || ch == b'z' {
                out.push(SvgSeg::Close);
                cur = start;
                last_cubic = None;
                last_quad = None;
                need_move = true;
                cmd = None;
                continue;
            }
            cmd = Some(ch);
            continue;
        }
        let Some(ch) = cmd else {
            i += 1;
            continue;
        };
        let rel = ch.is_ascii_lowercase();
        let base = if rel { cur } else { (0.0, 0.0) };
        let upper = ch.to_ascii_uppercase();
        if upper == b'M' {
            let Some(x) = read_number(data, &mut i) else {
                break;
            };
            let Some(y) = read_number(data, &mut i) else {
                break;
            };
            let point = (base.0 + x, base.1 + y);
            push_move(out, xf, point);
            cur = point;
            start = point;
            need_move = false;
            last_cubic = None;
            last_quad = None;
            cmd = Some(if rel { b'l' } else { b'L' });
        } else if upper == b'L' || upper == b'T' {
            let Some(x) = read_number(data, &mut i) else {
                break;
            };
            let Some(y) = read_number(data, &mut i) else {
                break;
            };
            let point = (base.0 + x, base.1 + y);
            if need_move {
                push_move(out, xf, cur);
                need_move = false;
            }
            if upper == b'L' {
                push_line(out, xf, point);
            } else {
                let control =
                    last_quad.map_or(cur, |(lx, ly)| (2.0 * cur.0 - lx, 2.0 * cur.1 - ly));
                push_quad(out, xf, control, point);
                last_quad = Some(control);
            }
            cur = point;
            if upper == b'L' {
                last_quad = None;
            }
            last_cubic = None;
        } else if upper == b'H' || upper == b'V' {
            let Some(value) = read_number(data, &mut i) else {
                break;
            };
            let point = if upper == b'H' {
                (base.0 + value, cur.1)
            } else {
                (cur.0, base.1 + value)
            };
            if need_move {
                push_move(out, xf, cur);
                need_move = false;
            }
            push_line(out, xf, point);
            cur = point;
            last_cubic = None;
            last_quad = None;
        } else if upper == b'C' || upper == b'S' || upper == b'Q' {
            let control1;
            let mut control2 = cur;
            let point;
            if upper == b'C' {
                let Some(c1x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(c1y) = read_number(data, &mut i) else {
                    break;
                };
                let Some(c2x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(c2y) = read_number(data, &mut i) else {
                    break;
                };
                let Some(x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(y) = read_number(data, &mut i) else {
                    break;
                };
                control1 = (base.0 + c1x, base.1 + c1y);
                control2 = (base.0 + c2x, base.1 + c2y);
                point = (base.0 + x, base.1 + y);
            } else if upper == b'S' {
                let Some(c2x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(c2y) = read_number(data, &mut i) else {
                    break;
                };
                let Some(x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(y) = read_number(data, &mut i) else {
                    break;
                };
                control1 = last_cubic.map_or(cur, |(lx, ly)| (2.0 * cur.0 - lx, 2.0 * cur.1 - ly));
                control2 = (base.0 + c2x, base.1 + c2y);
                point = (base.0 + x, base.1 + y);
            } else {
                let Some(cx) = read_number(data, &mut i) else {
                    break;
                };
                let Some(cy) = read_number(data, &mut i) else {
                    break;
                };
                let Some(x) = read_number(data, &mut i) else {
                    break;
                };
                let Some(y) = read_number(data, &mut i) else {
                    break;
                };
                control1 = (base.0 + cx, base.1 + cy);
                point = (base.0 + x, base.1 + y);
            }
            if need_move {
                push_move(out, xf, cur);
                need_move = false;
            }
            if upper == b'Q' {
                push_quad(out, xf, control1, point);
                last_quad = Some(control1);
                last_cubic = None;
            } else {
                push_curve(out, xf, control1, control2, point);
                last_cubic = Some(control2);
                last_quad = None;
            }
            cur = point;
        } else if upper == b'A' {
            let Some(rx) = read_number(data, &mut i) else {
                break;
            };
            let Some(ry) = read_number(data, &mut i) else {
                break;
            };
            let Some(rot) = read_number(data, &mut i) else {
                break;
            };
            let Some(large) = read_flag(data, &mut i) else {
                break;
            };
            let Some(sweep) = read_flag(data, &mut i) else {
                break;
            };
            let Some(x) = read_number(data, &mut i) else {
                break;
            };
            let Some(y) = read_number(data, &mut i) else {
                break;
            };
            let point = (base.0 + x, base.1 + y);
            if need_move {
                push_move(out, xf, cur);
                need_move = false;
            }
            push_arc(out, xf, cur, point, rx, ry, rot, large, sweep);
            cur = point;
            last_cubic = None;
            last_quad = None;
        } else {
            cmd = None;
            i += 1;
        }
    }
}

fn shape_number(tag: &SvgTag, name: &str, default: f64) -> f64 {
    attr(tag, name)
        .and_then(parse_length_px)
        .map_or(default, f64::from)
}

fn ellipse_segments(out: &mut Vec<SvgSeg>, xf: Affine2, cx: f64, cy: f64, rx: f64, ry: f64) {
    let k = 0.552_284_749_830_793_6;
    let ox = rx * k;
    let oy = ry * k;
    push_move(out, xf, (cx + rx, cy));
    push_curve(
        out,
        xf,
        (cx + rx, cy + oy),
        (cx + ox, cy + ry),
        (cx, cy + ry),
    );
    push_curve(
        out,
        xf,
        (cx - ox, cy + ry),
        (cx - rx, cy + oy),
        (cx - rx, cy),
    );
    push_curve(
        out,
        xf,
        (cx - rx, cy - oy),
        (cx - ox, cy - ry),
        (cx, cy - ry),
    );
    push_curve(
        out,
        xf,
        (cx + ox, cy - ry),
        (cx + rx, cy - oy),
        (cx + rx, cy),
    );
    out.push(SvgSeg::Close);
}

fn rect_segments(out: &mut Vec<SvgSeg>, xf: Affine2, x: f64, y: f64, w: f64, h: f64) {
    push_move(out, xf, (x, y));
    push_line(out, xf, (x + w, y));
    push_line(out, xf, (x + w, y + h));
    push_line(out, xf, (x, y + h));
    out.push(SvgSeg::Close);
}

#[allow(clippy::too_many_arguments)]
fn rounded_rect_segments(
    out: &mut Vec<SvgSeg>,
    xf: Affine2,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    rx: f64,
    ry: f64,
) {
    let k = 0.552_284_749_830_793_6;
    push_move(out, xf, (x + rx, y));
    push_line(out, xf, (x + w - rx, y));
    push_curve(
        out,
        xf,
        (x + w - rx + rx * k, y),
        (x + w, y + ry - ry * k),
        (x + w, y + ry),
    );
    push_line(out, xf, (x + w, y + h - ry));
    push_curve(
        out,
        xf,
        (x + w, y + h - ry + ry * k),
        (x + w - rx + rx * k, y + h),
        (x + w - rx, y + h),
    );
    push_line(out, xf, (x + rx, y + h));
    push_curve(
        out,
        xf,
        (x + rx - rx * k, y + h),
        (x, y + h - ry + ry * k),
        (x, y + h - ry),
    );
    push_line(out, xf, (x, y + ry));
    push_curve(
        out,
        xf,
        (x, y + ry - ry * k),
        (x + rx - rx * k, y),
        (x + rx, y),
    );
    out.push(SvgSeg::Close);
}

fn polygon_segments(out: &mut Vec<SvgSeg>, xf: Affine2, points: &str, close: bool) {
    let mut i = 0usize;
    let mut first = true;
    loop {
        skip_sep(points.as_bytes(), &mut i);
        if i >= points.len() {
            break;
        }
        let Some(x) = read_number(points, &mut i) else {
            break;
        };
        let Some(y) = read_number(points, &mut i) else {
            break;
        };
        if first {
            push_move(out, xf, (x, y));
            first = false;
        } else {
            push_line(out, xf, (x, y));
        }
    }
    if close && !first {
        out.push(SvgSeg::Close);
    }
}

fn svg_shape_segments(tag: &SvgTag, xf: Affine2) -> Option<Vec<SvgSeg>> {
    let name = tag.name;
    let mut out = Vec::new();
    if name.eq_ignore_ascii_case("path") {
        parse_svg_path(attr(tag, "d")?, xf, &mut out);
        return Some(out);
    }
    if name.eq_ignore_ascii_case("rect") {
        let (x, y) = (shape_number(tag, "x", 0.0), shape_number(tag, "y", 0.0));
        let (w, h) = (
            shape_number(tag, "width", 0.0),
            shape_number(tag, "height", 0.0),
        );
        if w <= 0.0 || h <= 0.0 {
            return Some(out);
        }
        let mut rx = shape_number(tag, "rx", 0.0);
        let mut ry = shape_number(tag, "ry", 0.0);
        if rx <= 0.0 && ry > 0.0 {
            rx = ry;
        } else if ry <= 0.0 && rx > 0.0 {
            ry = rx;
        }
        let rx = rx.min(w * 0.5).max(0.0);
        let ry = ry.min(h * 0.5).max(0.0);
        if rx > 0.0 && ry > 0.0 {
            rounded_rect_segments(&mut out, xf, x, y, w, h, rx, ry);
        } else {
            rect_segments(&mut out, xf, x, y, w, h);
        }
        return Some(out);
    }
    if name.eq_ignore_ascii_case("circle") || name.eq_ignore_ascii_case("ellipse") {
        let (cx, cy) = (shape_number(tag, "cx", 0.0), shape_number(tag, "cy", 0.0));
        let (rx, ry) = if name.eq_ignore_ascii_case("circle") {
            let r = shape_number(tag, "r", 0.0);
            (r, r)
        } else {
            (shape_number(tag, "rx", 0.0), shape_number(tag, "ry", 0.0))
        };
        if rx > 0.0 && ry > 0.0 {
            ellipse_segments(&mut out, xf, cx, cy, rx, ry);
        }
        return Some(out);
    }
    if name.eq_ignore_ascii_case("line") {
        let x1 = shape_number(tag, "x1", 0.0);
        let y1 = shape_number(tag, "y1", 0.0);
        let x2 = shape_number(tag, "x2", 0.0);
        let y2 = shape_number(tag, "y2", 0.0);
        push_move(&mut out, xf, (x1, y1));
        push_line(&mut out, xf, (x2, y2));
        return Some(out);
    }
    if name.eq_ignore_ascii_case("polyline") || name.eq_ignore_ascii_case("polygon") {
        let points = attr(tag, "points")?;
        polygon_segments(&mut out, xf, points, name.eq_ignore_ascii_case("polygon"));
        return Some(out);
    }
    None
}

fn apply_color_alpha(color: Rgba8, alpha: f32) -> Rgba8 {
    let alpha = (f32::from(color.0[3]) * alpha).round().clamp(0.0, 255.0) as u8;
    Rgba8::new(color.0[0], color.0[1], color.0[2], alpha)
}

fn svg_fill_color(state: &SvgState) -> Option<Rgba8> {
    match state.fill {
        SvgPaint::None => None,
        SvgPaint::Color(color) => {
            let alpha = state.opacity * state.fill_opacity;
            (alpha > 0.0).then(|| apply_color_alpha(color, alpha))
        }
    }
}

fn svg_stroke_color(state: &SvgState) -> Option<(f32, Rgba8)> {
    if !state.stroke_width.is_finite() || state.stroke_width <= 0.0 {
        return None;
    }
    match state.stroke {
        SvgPaint::None => None,
        SvgPaint::Color(color) => {
            let alpha = state.opacity * state.stroke_opacity;
            (alpha > 0.0).then(|| (state.stroke_width, apply_color_alpha(color, alpha)))
        }
    }
}

fn emit_svg_commands(
    commands: &mut Vec<SvgPaintCommand>,
    segs: &[SvgSeg],
    fill: Option<Rgba8>,
    stroke: Option<(f32, Rgba8)>,
) {
    if fill.is_none() && stroke.is_none() {
        return;
    }
    let clip = ClipShape::Path(Default::default());
    let ClipShape::Path(mut path) = clip else {
        return;
    };
    for seg in segs {
        match *seg {
            SvgSeg::Move(x, y) => path.move_to((x, y)),
            SvgSeg::Line(x, y) => path.line_to((x, y)),
            SvgSeg::Quad(cx, cy, x, y) => path.quad_to((cx, cy), (x, y)),
            SvgSeg::Curve(c1x, c1y, c2x, c2y, x, y) => {
                path.curve_to((c1x, c1y), (c2x, c2y), (x, y));
            }
            SvgSeg::Close => path.close_path(),
        }
    }
    if let Some(color) = fill
        && !color.is_transparent()
    {
        commands.push(SvgPaintCommand::FillPath {
            path: path.clone(),
            color,
        });
    }
    if let Some((width, color)) = stroke
        && !color.is_transparent()
    {
        commands.push(SvgPaintCommand::StrokePath { path, width, color });
    }
}

fn apply_root_transform(
    state: &mut SvgState,
    tag: &SvgTag,
    root_done: &mut bool,
    width: f64,
    height: f64,
) {
    if *root_done || !tag.name.eq_ignore_ascii_case("svg") {
        return;
    }
    *root_done = true;
    let Some(view_box) = attr(tag, "viewbox").and_then(parse_view_box) else {
        return;
    };
    let preserve = attr(tag, "preserveAspectRatio").unwrap_or("xMidYMid meet");
    state.transform = state
        .transform
        .mul(view_box_transform(view_box, preserve, width, height));
}

fn paint_svg_element(commands: &mut Vec<SvgPaintCommand>, tag: &SvgTag, state: &SvgState) {
    if state.display_none || state.hidden {
        return;
    }
    let Some(segs) = svg_shape_segments(tag, state.transform) else {
        return;
    };
    if segs.is_empty() {
        return;
    }
    let is_line = tag.name.eq_ignore_ascii_case("line");
    let fill = if is_line { None } else { svg_fill_color(state) };
    let stroke = svg_stroke_color(state);
    emit_svg_commands(commands, &segs, fill, stroke);
}

fn pop_svg_frame(stack: &mut Vec<(&str, SvgState, bool)>, name: &str) {
    while let Some((top, _, _)) = stack.pop() {
        if top.eq_ignore_ascii_case(name) {
            break;
        }
    }
}

pub(crate) fn svg_paint_commands(bytes: &[u8], width: f32, height: f32) -> Vec<SvgPaintCommand> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (gradients, rules) = collect_svg_resources(text);
    let mut commands = Vec::new();
    let mut scanner = SvgScanner::new(text);
    let mut stack: Vec<(&str, SvgState, bool)> = Vec::new();
    let mut root_done = false;
    while let Some(tag) = scanner.next_tag() {
        if tag.closing {
            pop_svg_frame(&mut stack, tag.name);
            continue;
        }
        if tag.name.eq_ignore_ascii_case("style") && !tag.self_closing {
            skip_element_content(&mut scanner, text, "style");
            continue;
        }
        let skip = stack.last().is_some_and(|frame| frame.2) || is_svg_skip_tag(tag.name);
        let parent = stack.last().map_or_else(default_svg_state, |frame| frame.1);
        let mut state = if skip {
            parent
        } else {
            build_element_state(&parent, &tag, &gradients, &rules)
        };
        if !skip {
            apply_root_transform(
                &mut state,
                &tag,
                &mut root_done,
                f64::from(width),
                f64::from(height),
            );
            paint_svg_element(&mut commands, &tag, &state);
        }
        if !tag.self_closing {
            stack.push((tag.name, state, skip));
        }
    }
    commands
}

fn font_url_bytes(resources: &ResourceStore, url: &str, key: &str) -> Option<Vec<u8>> {
    if !url.is_empty() {
        let base = url.split_once('#').map_or(url, |(base, _)| base);
        let asset = resources
            .fonts_by_url
            .get(url)
            .or_else(|| resources.fonts_by_url.get(base));
        if let Some(face) = asset
            .and_then(|asset| asset.keys.first())
            .and_then(|key| resources.font_faces.get(key))
        {
            return Some(face.sfnt.clone());
        }
    }
    if key.is_empty() {
        return None;
    }
    if let Ok(parsed) = key.parse::<u64>()
        && let Some(face) = resources.font_faces.get(&parsed)
    {
        return Some(face.sfnt.clone());
    }
    let asset = resources.fonts_by_url.get(key)?;
    let face = asset
        .keys
        .first()
        .and_then(|key| resources.font_faces.get(key))?;
    Some(face.sfnt.clone())
}

/// `__ks.getPaintResources`: encodes the image/font batch for missing KSC0 resource hashes.
pub(super) fn cdp_get_paint_resources(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let image_hashes = hash_list(params, "imageHashesBase64", "imageHashes");
    let font_keys = hash_list(params, "fontDataHashesBase64", "fontDataHashes");
    let batch = {
        let state = engine.state.borrow();
        encode_paint_resources(&state.resources, &image_hashes, &font_keys)
    };
    Ok(json_obj(vec![(
        "batchBase64",
        Json::String(base64_encode(&batch)),
    )]))
}

/// `__ks.getFontUrlData`: returns preloaded/registered author font bytes as base64.
pub(super) fn cdp_get_font_url_data(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let url = params.get("url").and_then(Json::as_str).unwrap_or("");
    let key = params.get("key").and_then(Json::as_str).unwrap_or("");
    let bytes = {
        let state = engine.state.borrow();
        font_url_bytes(&state.resources, url, key)
    };
    let value = bytes.map_or(Json::Null, |bytes| Json::String(base64_encode(&bytes)));
    Ok(json_obj(vec![("bytesBase64", value)]))
}

/// `__ks.refetchImage`: drop-v8 emits only encoded image refs, so engine-store keys stay null.
pub(super) fn cdp_refetch_image(_engine: &mut crate::WaveWindEngine, _params: &Json) -> CdpResult {
    Ok(json_obj(vec![("key", Json::Null)]))
}

/// `__ks.setSuppressBackgrounds`: toggles the thread-local background paint switch.
pub(super) fn cdp_set_suppress_backgrounds(
    _engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let enabled = params
        .get("enabled")
        .and_then(Json::as_bool)
        .or_else(|| params.get("suppress").and_then(Json::as_bool))
        .unwrap_or(false);
    let changed = store_suppress_backgrounds(enabled);
    Ok(json_obj(vec![
        ("ok", Json::Bool(true)),
        ("changed", Json::Bool(changed)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::json::parse_json;

    fn decode_base64(input: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len() * 3 / 4);
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in input.bytes() {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => continue,
            };
            buffer = (buffer << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((buffer >> bits) & 0xFF) as u8);
            }
        }
        out
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn load(html: &str) -> crate::WaveWindEngine {
        let mut engine = crate::WaveWindEngine::new(200.0, 100.0).expect("engine");
        let metrics = engine.load_page("https://example.test/", html, &[], false, true);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        engine
    }

    #[test]
    fn record_scene_full_frame_encodes_ksc0_header() {
        let mut engine = load(
            "<!doctype html><html><body style='margin:0'>\
             <div style='width:20px;height:10px;background:#c00'></div></body></html>",
        );
        let params = parse_json("{}").expect("params");
        let result = cdp_record_scene(&mut engine, &params).expect("record scene");
        let encoded = result
            .get("sceneBase64")
            .and_then(Json::as_str)
            .expect("sceneBase64");
        let bytes = decode_base64(encoded);
        assert_eq!(&bytes[0..4], b"KSC0");
        assert_eq!(u32_at(&bytes, 8), 200);
        assert_eq!(u32_at(&bytes, 12), 100);
        assert_eq!(result.get("width").and_then(Json::as_f64), Some(200.0));
        assert_eq!(result.get("height").and_then(Json::as_f64), Some(100.0));
    }

    #[test]
    fn record_scene_clip_and_omit_background_sets_viewport_and_flags() {
        let mut engine = load(
            "<!doctype html><html><body style='margin:0'>\
             <div style='width:120px;height:40px;background:#c00'></div></body></html>",
        );
        let params = parse_json(
            r#"{"clip":{"x":10,"y":10,"width":60,"height":30,"scale":1},"omitBackground":true}"#,
        )
        .expect("params");
        let result = cdp_record_scene(&mut engine, &params).expect("record scene");
        assert_eq!(result.get("width").and_then(Json::as_f64), Some(60.0));
        assert_eq!(result.get("height").and_then(Json::as_f64), Some(30.0));
        let encoded = result
            .get("sceneBase64")
            .and_then(Json::as_str)
            .expect("sceneBase64");
        let bytes = decode_base64(encoded);
        assert_eq!(&bytes[0..4], b"KSC0");
        assert_eq!(u32_at(&bytes, 8), 60);
        assert_eq!(u32_at(&bytes, 12), 30);
        let flags = u32_at(&bytes, 41);
        assert_eq!(flags & (1 << 2), 0, "opaque background flag must be clear");
    }

    #[test]
    fn suppress_backgrounds_toggles_and_reports_change() {
        let mut engine = load("<!doctype html><html><body></body></html>");
        let on = parse_json(r#"{"enabled":true}"#).expect("params");
        let first = cdp_set_suppress_backgrounds(&mut engine, &on).expect("enable");
        assert_eq!(first.get("changed").and_then(Json::as_bool), Some(true));
        assert!(suppress_backgrounds());
        let second = cdp_set_suppress_backgrounds(&mut engine, &on).expect("repeat");
        assert_eq!(second.get("changed").and_then(Json::as_bool), Some(false));
        let off = parse_json(r#"{"enabled":false}"#).expect("params");
        let third = cdp_set_suppress_backgrounds(&mut engine, &off).expect("disable");
        assert_eq!(third.get("changed").and_then(Json::as_bool), Some(true));
        assert!(!suppress_backgrounds());
    }

    #[test]
    fn get_paint_resources_returns_empty_batch() {
        let mut engine = load("<!doctype html><html><body></body></html>");
        let params = parse_json("{}").expect("params");
        let result = cdp_get_paint_resources(&mut engine, &params).expect("resources");
        assert_eq!(
            result.get("batchBase64").and_then(Json::as_str),
            Some("AAAAAA==")
        );
    }

    // 1x1 green PNG.
    const GREEN_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn image_dimensions_parses_png_and_gif_headers() {
        assert_eq!(crate::resources::image_dimensions(GREEN_PNG), Some((1, 1)));
        let gif = b"GIF89a\x20\x00\x10\x00\x00";
        assert_eq!(crate::resources::image_dimensions(gif), Some((32, 16)));
    }

    #[test]
    fn get_paint_resources_encodes_encoded_image_entry() {
        let mut engine = load("<!doctype html><html><body></body></html>");
        let hash = {
            let mut state = engine.state.borrow_mut();
            let (hash, width, height) = state
                .resources
                .register_image("data:image/png;base64,x", GREEN_PNG.to_vec())
                .expect("image");
            assert_eq!((width, height), (1, 1));
            hash
        };
        let encoded = base64_encode(&hash.to_le_bytes());
        let params =
            parse_json(&format!(r#"{{"imageHashesBase64":"{encoded}"}}"#)).expect("params");
        let result = cdp_get_paint_resources(&mut engine, &params).expect("resources");
        let batch = decode_base64(
            result
                .get("batchBase64")
                .and_then(Json::as_str)
                .expect("batchBase64"),
        );
        assert_eq!(u32_at(&batch, 0), 1);
        assert_eq!(batch[4], 2);
        assert_eq!(&batch[5..13], hash.to_le_bytes().as_slice());
        assert_eq!(u32_at(&batch, 13) as usize, 17 + GREEN_PNG.len());
        assert_eq!(
            (u32_at(&batch, 17), u32_at(&batch, 21), batch[25]),
            (1, 1, 2)
        );
        assert_eq!(&batch[34..], GREEN_PNG);
    }
}

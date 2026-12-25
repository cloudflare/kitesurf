// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Screenshot scene recording, paint resource export and background suppression for wave-wind.

use std::cell::RefCell;

use wave_layout::geometry::PhysicalRect;
use wave_paint::PaintSink;
use wave_paint::ksc0_sink::{IMAGE_FORMAT_ENCODED, Ksc0Sink};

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
    if document_crop {
        page.layout.set_page_scroll(0.0, 0.0);
    } else {
        page.layout.set_page_scroll(entry_scroll.0, entry_scroll.1);
    }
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
    Ok(json_obj(vec![
        ("sceneBase64", Json::String(base64_encode(&frame.bytes))),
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
        let is_asset = face.face_index == 0
            && (face.url.starts_with("/fonts/")
                || face.url.starts_with("http://")
                || face.url.starts_with("https://"));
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

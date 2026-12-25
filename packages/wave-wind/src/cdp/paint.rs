// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Screenshot scene recording, paint resource export and background suppression for wave-wind.

use std::cell::RefCell;

use wave_layout::geometry::PhysicalRect;
use wave_paint::PaintSink;
use wave_paint::ksc0_sink::Ksc0Sink;

use crate::traits::WavePage;

use super::host_bridge::base64_encode;
use super::json::{CdpResult, Json, json_obj};

/// Raster coordinates are u16, so no scene clip can exceed this side length.
const MAX_CLIP_DIM: f64 = 65535.0;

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
    page.paint.paint_document(
        &page.doc,
        page.layout.fragments(),
        page.layout.scroll(),
        plan.clip_rect,
        &mut sink,
    );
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
        let scroll_x = state.scroll_x;
        let scroll_y = state.scroll_y;
        let frame = render_scene_frame(
            &mut state.page,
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

/// `__ks.getPaintResources`: wave-wind embeds no external image resources yet.
pub(super) fn cdp_get_paint_resources(
    _engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    Ok(json_obj(vec![("batchBase64", Json::String(String::new()))]))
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
        assert_eq!(result.get("batchBase64").and_then(Json::as_str), Some(""));
    }
}

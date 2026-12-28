// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `<canvas>` 2D API on `DomHandle`.

use std::panic;
use std::sync::Arc;

use blitz_dom::local_name;
use wasm_bindgen::prelude::*;

use crate::DomHandle;
use crate::paint::canvas2d::ResolvedImage;

/// Allocations one image decode may make: the RGBA output plus decoder state.
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Largest encoded image dimension accepted before the pixel-count cap rejects it.
const MAX_DECODE_DIM: u32 = 4096;

/// Decoded pixel cap (4096 × 2048 = 32 MiB RGBA8) that fits the isolate budget.
const MAX_DECODE_PIXELS: u64 = 4096 * 2048;

// Decodes encoded image bytes into oriented RGBA8 pixels, clamping to `max_dim`
// when larger than the caller's canvas limit. Header dimensions are checked
// before decoding so a decode bomb allocates no pixels.
#[cold]
#[inline(never)]
fn decode_oriented_rgba(bytes: &[u8], max_dim: u32) -> Option<(u32, u32, Vec<u8>)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > MAX_DECODE_DIM
        || height > MAX_DECODE_DIM
        || u64::from(width) * u64::from(height) > MAX_DECODE_PIXELS
    {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    use image::ImageDecoder as _;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    decoded.apply_orientation(orientation);
    let rgba = decoded.into_rgba8();
    let (out_w, out_h) = (rgba.width(), rgba.height());
    let swapped = matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    );
    let expected = if swapped {
        (height, width)
    } else {
        (width, height)
    };
    if (out_w, out_h) != expected
        || out_w > MAX_DECODE_DIM
        || out_h > MAX_DECODE_DIM
        || u64::from(out_w) * u64::from(out_h) > MAX_DECODE_PIXELS
    {
        return None;
    }
    if out_w > max_dim || out_h > max_dim {
        let scale = (max_dim as f64) / (out_w.max(out_h) as f64);
        let scaled_w = ((out_w as f64) * scale).round().max(1.0) as u32;
        let scaled_h = ((out_h as f64) * scale).round().max(1.0) as u32;
        let resized = image::imageops::resize(
            &rgba,
            scaled_w,
            scaled_h,
            image::imageops::FilterType::Triangle,
        );
        return Some((scaled_w, scaled_h, resized.into_raw()));
    }
    Some((out_w, out_h, rgba.into_raw()))
}

// Decodes encoded image bytes into `[rgba8..., width_le, height_le]` for the
// page shim; the 8-byte trailer avoids a second full-size Vec.
#[cold]
#[inline(never)]
fn decode_image_bytes_inner(bytes: &[u8]) -> Option<Vec<u8>> {
    let (out_w, out_h, mut raw) = decode_oriented_rgba(bytes, MAX_DECODE_DIM)?;
    raw.extend_from_slice(&out_w.to_le_bytes());
    raw.extend_from_slice(&out_h.to_le_bytes());
    Some(raw)
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "setCanvasPixels")]
    pub fn set_canvas_pixels(&self, node_id: u32, width: u32, height: u32, rgba: &[u8]) -> i32 {
        const MAX_CANVAS_DIM: u32 = 4096;
        if width == 0 || height == 0 || width > MAX_CANVAS_DIM || height > MAX_CANVAS_DIM {
            return -1;
        }
        let expected = (width as usize) * (height as usize) * 4;
        if rgba.len() != expected {
            return -1;
        }
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return -2,
        };
        let rc = doc.kitesurf_set_canvas_image(internal_id, width, height, Arc::new(rgba.to_vec()));
        drop(doc);
        if rc == 1 {
            self.layout_dirty.set(true);
        }
        rc
    }

    #[wasm_bindgen(js_name = "clearCanvasPixels")]
    pub fn clear_canvas_pixels(&self, node_id: u32) {
        let internal_id = self.resolve_node_id(node_id);
        if let Ok(mut d) = self.doc.try_borrow_mut() {
            if let Some(internal_id) = internal_id {
                d.kitesurf_clear_canvas_image(internal_id);
                drop(d);
                self.layout_dirty.set(true);
            }
        }
        if let Ok(mut reg) = self.canvas2d.try_borrow_mut() {
            reg.release(node_id);
        }
        if let Ok(mut reg) = self.webgl.try_borrow_mut() {
            reg.release(node_id);
        }
        #[cfg(target_arch = "wasm32")]
        crate::js::webgl_fastpath::release(node_id);
    }

    #[wasm_bindgen(
        js_name = "canvasSourceInfo",
        unchecked_return_type = "{ kind: \"canvas\" | \"img\"; src: string } | null"
    )]
    pub fn canvas_source_info(&self, node_id: u32) -> Result<JsValue, JsError> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Ok(JsValue::NULL);
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Ok(JsValue::NULL),
        };
        let Some(element) = doc
            .get_node(internal_id)
            .and_then(|node| node.element_data())
        else {
            return Ok(JsValue::NULL);
        };
        let kind = if element
            .name
            .local
            .eq_ignore_ascii_case(&local_name!("canvas"))
        {
            "canvas"
        } else if element.name.local.eq_ignore_ascii_case(&local_name!("img")) {
            "img"
        } else {
            return Ok(JsValue::NULL);
        };
        #[derive(serde::Serialize)]
        struct SourceInfo<'a> {
            kind: &'static str,
            src: &'a str,
        }
        let src = element
            .attrs
            .iter()
            .find(|attribute| {
                attribute
                    .name
                    .local
                    .eq_ignore_ascii_case(&local_name!("src"))
            })
            .map(|attribute| attribute.value.as_str())
            .unwrap_or("");
        let result = serde_wasm_bindgen::to_value(&SourceInfo { kind, src })
            .map_err(|error| JsError::new(&error.to_string()));
        drop(doc);
        result
    }

    #[wasm_bindgen(js_name = "canvasApplyOps")]
    pub fn canvas_apply_ops(&self, node_id: u32, ops_json: &str) -> i32 {
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return -2,
        };
        let doc_cell = &self.doc;
        let node_handles = &self.node_handles;
        // The ops come from the page realm, so a drawImage can name any node. Only an <img> or
        // presented <canvas> (e.g. WebGL) is valid: an <iframe> holds a cross-origin child frame.
        let is_img = |el: &&blitz_dom::node::ElementData| {
            el.name.local.eq_ignore_ascii_case(&local_name!("img"))
        };
        let is_img_or_canvas = |el: &&blitz_dom::node::ElementData| {
            el.name.local.eq_ignore_ascii_case(&local_name!("img"))
                || el.name.local.eq_ignore_ascii_case(&local_name!("canvas"))
        };
        let mut resolve = |id: u32| -> Option<ResolvedImage> {
            let internal_id = node_handles.borrow().resolve(id)?;
            let encoded = {
                let doc = doc_cell.try_borrow().ok()?;
                let node = doc.get_node(internal_id)?;
                let el = node.element_data().filter(is_img_or_canvas)?;
                let img = el.raster_image_data()?;
                if !img.encoded {
                    return Some(ResolvedImage {
                        width: img.width,
                        height: img.height,
                        rgba: img.data.clone(),
                    });
                }
                if !is_img(&el) {
                    return None;
                }
                img.data.clone()
            };
            // Decode encoded <img> bytes with EXIF orientation applied instead of
            // materializing unoriented pixels into the document.
            let (width, height, raw) =
                decode_oriented_rgba(encoded.data(), crate::paint::canvas2d::MAX_CANVAS_DIM)?;
            Some(ResolvedImage {
                width,
                height,
                rgba: peniko::Blob::new(Arc::new(raw)),
            })
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            reg.apply_ops(node_id, ops_json, &mut resolve)
        }));
        match result {
            Ok(rc) => rc,
            Err(_) => {
                reg.release(node_id);
                -3
            }
        }
    }

    #[wasm_bindgen(js_name = "canvasFlush")]
    pub fn canvas_flush(&self, node_id: u32) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return -2,
        };
        let rendered = panic::catch_unwind(panic::AssertUnwindSafe(|| reg.flush(node_id)));
        let (w, h, rgba) = match rendered {
            Ok(Some(t)) => t,
            Ok(None) => return 2,
            Err(_) => {
                reg.release(node_id);
                return -3;
            }
        };
        drop(reg);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return -2,
        };
        let rc = doc.kitesurf_set_canvas_image(internal_id, w, h, rgba);
        drop(doc);
        if rc == 1 {
            self.layout_dirty.set(true);
        }
        rc
    }

    #[wasm_bindgen(js_name = "canvasPutImageData")]
    pub fn canvas_put_image_data(
        &self,
        node_id: u32,
        dx: f64,
        dy: f64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> i32 {
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return -2,
        };
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            reg.put_image_data(node_id, dx, dy, width, height, rgba);
        }));
        match result {
            Ok(()) => 0,
            Err(_) => {
                reg.release(node_id);
                -3
            }
        }
    }

    #[wasm_bindgen(js_name = "canvasGetImageData")]
    pub fn canvas_get_image_data(
        &self,
        node_id: u32,
        sx: i32,
        sy: i32,
        sw: u32,
        sh: u32,
    ) -> Vec<u8> {
        if sw == 0 || sh == 0 || sw > 4096 || sh > 4096 {
            return Vec::new();
        }
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            reg.get_image_data(node_id, sx as i64, sy as i64, sw, sh)
        }))
        .unwrap_or_default()
    }

    /// Decodes encoded image bytes into `[rgba8..., width_le, height_le]`, or empty on failure.
    #[wasm_bindgen(js_name = "decodeImageBytes")]
    #[inline(never)]
    pub fn decode_image_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        panic::catch_unwind(panic::AssertUnwindSafe(|| decode_image_bytes_inner(bytes)))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "canvasEncodePng")]
    pub fn canvas_encode_png(&self, node_id: u32) -> Vec<u8> {
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let png = panic::catch_unwind(panic::AssertUnwindSafe(|| reg.encode_png(node_id)))
            .unwrap_or_default();
        drop(reg);
        if !png.is_empty() {
            return png;
        }
        // A WebGL canvas has no 2D surface, so its framebuffer is the only exportable image.
        self.encode_webgl_png(node_id)
    }

    // Separate from `canvas_encode_png` so wasm32 CFGStackify never sees two catch_unwind regions.
    #[inline(never)]
    fn encode_webgl_png(&self, node_id: u32) -> Vec<u8> {
        let mut webgl = match self.webgl.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        panic::catch_unwind(panic::AssertUnwindSafe(|| webgl.encode_png(node_id)))
            .unwrap_or_default()
    }

    /// False when the `<img>` holds an SVG whose bytes came from another origin, which a redirect
    /// can cause whatever its URL says. Other images from another origin keep no pixels.
    #[wasm_bindgen(js_name = "imageBytesAreOriginClean")]
    pub fn image_bytes_are_origin_clean(&self, node_id: u32) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return false;
        };
        doc.get_node(internal_id)
            .and_then(|node| node.element_data())
            .is_some_and(|element| element.svg_image_data().is_none_or(|svg| svg.origin_clean))
    }

    #[wasm_bindgen(js_name = "canvasIsOriginClean")]
    pub fn canvas_is_origin_clean(&self, node_id: u32) -> bool {
        let clean_2d = match self.canvas2d.try_borrow() {
            Ok(reg) => reg.is_origin_clean(node_id),
            Err(_) => false,
        };
        if !clean_2d {
            return false;
        }
        match self.webgl.try_borrow() {
            Ok(reg) => !reg.tainted.contains(&node_id),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "canvasIsPointInPath")]
    pub fn canvas_is_point_in_path(&self, node_id: u32, x: f64, y: f64, even_odd: bool) -> bool {
        match self.canvas2d.try_borrow_mut() {
            Ok(mut reg) => reg.is_point_in_path(node_id, x, y, even_odd),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "canvasIsPointInStroke")]
    pub fn canvas_is_point_in_stroke(&self, node_id: u32, x: f64, y: f64) -> bool {
        match self.canvas2d.try_borrow_mut() {
            Ok(mut reg) => reg.is_point_in_stroke(node_id, x, y),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "canvasSerializeColor")]
    pub fn canvas_serialize_color(&self, css: &str) -> String {
        crate::paint::canvas2d::serialize_css_color(css).unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "canvasMeasureText")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the text metrics options as flat arguments."
    )]
    pub fn canvas_measure_text(
        &self,
        text: &str,
        font: &str,
        letter_spacing: Option<String>,
        word_spacing: Option<String>,
        align: Option<String>,
        lang: Option<String>,
        kerning: Option<String>,
    ) -> String {
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            crate::paint::canvas2d::measure_text_styled(
                text,
                font,
                letter_spacing,
                word_spacing,
                align,
                lang,
                kerning,
            )
        }))
        .unwrap_or_else(|_| "{\"width\":0}".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::decode_image_bytes_inner;

    fn jpeg_with_exif_orientation(width: u16, height: u16, rgba: &[u8], tag: u8) -> Vec<u8> {
        let mut jpeg = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, 100);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
        encoder
            .encode(rgba, width, height, jpeg_encoder::ColorType::Rgba)
            .expect("jpeg encode");
        let mut exif = Vec::new();
        exif.extend_from_slice(b"Exif\0\0");
        exif.extend_from_slice(b"MM\0*");
        exif.extend_from_slice(&8u32.to_be_bytes());
        exif.extend_from_slice(&1u16.to_be_bytes());
        exif.extend_from_slice(&0x0112u16.to_be_bytes());
        exif.extend_from_slice(&3u16.to_be_bytes());
        exif.extend_from_slice(&1u32.to_be_bytes());
        exif.extend_from_slice(&[0, tag, 0, 0]);
        exif.extend_from_slice(&0u32.to_be_bytes());
        let mut out = Vec::with_capacity(jpeg.len() + exif.len() + 4);
        out.extend_from_slice(&jpeg[..2]);
        out.extend_from_slice(&[0xff, 0xe1]);
        out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn red_blue_split_pixels(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..height {
            for x in 0..width {
                if x < width / 2 {
                    pixels.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    pixels.extend_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        pixels
    }

    #[test]
    fn decode_image_bytes_applies_exif_orientation() {
        let pixels = red_blue_split_pixels(16, 8);
        let oriented = jpeg_with_exif_orientation(16, 8, &pixels, 6);
        let raw = decode_image_bytes_inner(&oriented).expect("oriented decode");
        assert_eq!(raw.len(), 8 * 16 * 4 + 8);
        let trailer = &raw[raw.len() - 8..];
        assert_eq!(&trailer[..4], &8u32.to_le_bytes());
        assert_eq!(&trailer[4..], &16u32.to_le_bytes());
        assert!(
            raw[0] > 180 && raw[2] < 80,
            "top-left should be red: {raw:?}"
        );
        let bottom = 8 * 8 * 4;
        assert!(
            raw[bottom + 2] > 180 && raw[bottom] < 80,
            "bottom-left should be blue: {raw:?}"
        );

        let plain = jpeg_with_exif_orientation(16, 8, &pixels, 1);
        let raw = decode_image_bytes_inner(&plain).expect("plain decode");
        let trailer = &raw[raw.len() - 8..];
        assert_eq!(&trailer[..4], &16u32.to_le_bytes());
        assert_eq!(&trailer[4..], &8u32.to_le_bytes());
    }
}

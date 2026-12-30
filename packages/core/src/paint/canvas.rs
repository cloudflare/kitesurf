// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `<canvas>` 2D API on `DomHandle`.

use std::panic;

use html5ever::local_name;
use wasm_bindgen::prelude::*;
use wave_dom::Damage;

use crate::DomHandle;
use crate::paint::canvas2d::{RasterImage, ResolvedImage};
use crate::paint::canvas_svg::SvgSource;
use crate::paint::scene_record::{image_hash_u64, mix64};
use crate::wave_doc::CoreImageData;

pub(crate) fn raster_hash(width: u32, height: u32, rgba: &[u8]) -> u64 {
    mix64(image_hash_u64(rgba) ^ ((u64::from(width)) << 32), height)
}

fn is_canvas(doc: &crate::wave_doc::WaveDoc, node: crate::NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| *doc.tag_name(el) == local_name!("canvas"))
}

fn store_canvas_pixels(
    doc: &mut crate::wave_doc::WaveDoc,
    node: crate::NodeId,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> i32 {
    if !is_canvas(doc, node) {
        return -1;
    }
    let size_changed = doc
        .canvas_images
        .get(&node)
        .is_none_or(|image| image.width != width || image.height != height);
    let hash = raster_hash(width, height, &rgba);
    doc.set_canvas_image(node, hash, width, height, rgba);
    if size_changed {
        doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        1
    } else {
        doc.mark_repainted(node);
        0
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "clearCanvasPixels")]
    pub fn clear_canvas_pixels(&self, node_id: u32) {
        let internal_id = self.resolve_node_id(node_id);
        if let Ok(mut d) = self.doc.try_borrow_mut() {
            if let Some(internal_id) = internal_id {
                if is_canvas(&d, internal_id) && d.canvas_images.remove(&internal_id).is_some() {
                    d.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
                    drop(d);
                    self.layout_dirty.set(true);
                }
            }
        }
        if let Ok(mut reg) = self.canvas2d.try_borrow_mut() {
            reg.release(node_id);
        }
    }

    #[wasm_bindgen(
        js_name = "canvasSourceInfo",
        unchecked_return_type = "{ kind: \"canvas\" | \"img\"; src: string; opaque: boolean } | null"
    )]
    pub fn canvas_source_info(&self, node_id: u32) -> Result<JsValue, JsError> {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return Ok(JsValue::NULL);
        };
        let Some(doc) = self.borrow_doc() else {
            return Ok(JsValue::NULL);
        };
        let Some(element) = doc.element(internal_id) else {
            return Ok(JsValue::NULL);
        };
        let kind = if *doc.tag_name(element) == local_name!("canvas") {
            "canvas"
        } else if *doc.tag_name(element) == local_name!("img") {
            "img"
        } else {
            return Ok(JsValue::NULL);
        };
        #[derive(serde::Serialize)]
        struct SourceInfo<'a> {
            kind: &'static str,
            src: &'a str,
            opaque: bool,
        }
        let src = doc.attr(internal_id, &local_name!("src")).unwrap_or("");
        let opaque = kind == "img"
            && doc
                .image_node_urls
                .get(&internal_id)
                .is_some_and(|url| doc.opaque_image_urls.contains(url));
        let result = crate::json_js::to_js(&SourceInfo { kind, src, opaque });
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
        // The ops come from the page realm, so a drawImage can name any node. Only an <img> is
        // an image source: an <iframe> also holds a raster, its cross-origin child's frame.
        let mut resolve = |id: u32| -> Option<ResolvedImage> {
            let internal_id = node_handles.borrow().resolve(id)?;
            let doc = doc_cell.try_borrow().ok()?;
            let element = doc.element(internal_id)?;
            if *doc.tag_name(element) != local_name!("img") {
                return None;
            }
            if doc
                .image_node_urls
                .get(&internal_id)
                .is_some_and(|url| doc.opaque_image_urls.contains(url))
            {
                return None;
            }
            match doc.images.get(&internal_id)? {
                CoreImageData::Raster {
                    width,
                    height,
                    natural_width,
                    natural_height,
                    rgba,
                    ..
                } if !rgba.is_empty() => Some(ResolvedImage::Raster(RasterImage {
                    width: *width,
                    height: *height,
                    natural_width: *natural_width,
                    natural_height: *natural_height,
                    bytes: rgba.clone(),
                })),
                image => SvgSource::new(doc_cell, image).map(ResolvedImage::Svg),
            }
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
        let Some(mut doc) = self.borrow_doc_mut() else {
            return -2;
        };
        let rgba = std::sync::Arc::try_unwrap(rgba).unwrap_or_else(|arc| (*arc).clone());
        let rc = store_canvas_pixels(&mut doc, internal_id, w, h, rgba);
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

    #[wasm_bindgen(js_name = "canvasEncodePng")]
    pub fn canvas_encode_png(&self, node_id: u32) -> Vec<u8> {
        let mut reg = match self.canvas2d.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        panic::catch_unwind(panic::AssertUnwindSafe(|| reg.encode_png(node_id))).unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "canvasIsOriginClean")]
    pub fn canvas_is_origin_clean(&self, node_id: u32) -> bool {
        match self.canvas2d.try_borrow() {
            Ok(reg) => reg.is_origin_clean(node_id),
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
impl DomHandle {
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
        let Some(mut doc) = self.borrow_doc_mut() else {
            return -2;
        };
        let rc = store_canvas_pixels(&mut doc, internal_id, width, height, rgba.to_vec());
        drop(doc);
        if rc == 1 {
            self.layout_dirty.set(true);
        }
        rc
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Encodes RGBA frames as PNG, JPEG, WebP, or raw bytes for screenshot and scene output.

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
use std::ops::Range;
use anyrender::PaintScene as _;
#[cfg(feature = "blitz")]
use kurbo::Shape as _;
#[cfg(feature = "blitz")]
use wasm_bindgen::prelude::*;

#[cfg(feature = "blitz")]
use crate::paint::scene_decode::build_filter;
use crate::paint::scene_decode::{
    affine, compose_from_u8, decoded_stroke, fill_bez_path, image_sampler, mix_from_u8,
};

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
const JPEG_444_QUALITY_THRESHOLD: u8 = 90;
#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
const JPEG_420_MCU_EDGE_PIXELS: u32 = 16;
#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
const JPEG_444_MCU_EDGE_PIXELS: u32 = 8;
#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
const JPEG_MARKER_BYTES: usize = 2;
#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
const RGBA_BYTES_PER_PIXEL: usize = 4;
#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
const RGBA_SCAN_BLOCK_BYTES: usize = 64;

// One RGBA frame must stay well inside wasm32's 32-bit address space and the worker's heap.
const MAX_RENDER_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Copy, Clone)]
pub(crate) struct RenderSize {
    width: u32,
    height: u32,
    bytes: usize,
}

impl RenderSize {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err(format!("invalid render size {width}x{height}"));
        }
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .filter(|&p| p <= MAX_RENDER_PIXELS)
            .ok_or_else(|| {
                format!("render size {width}x{height} exceeds {MAX_RENDER_PIXELS} pixels")
            })?;
        let bytes = usize::try_from(pixels)
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| format!("render size {width}x{height} overflows"))?;
        Ok(Self {
            width,
            height,
            bytes,
        })
    }

    pub(crate) fn width(self) -> u32 {
        self.width
    }

    pub(crate) fn height(self) -> u32 {
        self.height
    }

    #[cfg(any(
        feature = "blitz",
        feature = "scene-rasterizer-wasm",
        feature = "native-host",
        test
    ))]
    pub(crate) fn pixels(self) -> usize {
        self.bytes / RGBA_BYTES_PER_PIXEL
    }

    pub(crate) fn bytes(self) -> usize {
        self.bytes
    }

    #[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
    fn stride(self) -> usize {
        self.width as usize * 4
    }

    #[cfg(any(
        feature = "blitz",
        feature = "scene-rasterizer-wasm",
        feature = "native-host",
        test
    ))]
    fn jpeg_dimensions(self) -> Result<(u16, u16), String> {
        let err = || {
            format!(
                "render size {}x{} exceeds JPEG limits",
                self.width, self.height
            )
        };
        let width = u16::try_from(self.width).map_err(|_| err())?;
        let height = u16::try_from(self.height).map_err(|_| err())?;
        Ok((width, height))
    }

    #[cfg(any(
        feature = "blitz",
        feature = "scene-rasterizer-wasm",
        feature = "native-host",
        test
    ))]
    fn check_buffer(self, buffer: &[u8]) -> Result<(), String> {
        if buffer.len() < self.bytes {
            return Err(format!(
                "render buffer too small: {} bytes for {}x{}",
                buffer.len(),
                self.width,
                self.height
            ));
        }
        Ok(())
    }
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
#[derive(Copy, Clone)]
pub(crate) enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Rgba,
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
impl ImageFormat {
    pub(crate) fn from_str(s: &str) -> ImageFormat {
        if s.eq_ignore_ascii_case("jpeg") || s.eq_ignore_ascii_case("jpg") {
            ImageFormat::Jpeg
        } else if s.eq_ignore_ascii_case("webp") {
            ImageFormat::Webp
        } else if s.eq_ignore_ascii_case("rgba") {
            ImageFormat::Rgba
        } else {
            ImageFormat::Png
        }
    }
}

#[cfg(feature = "blitz")]
pub(crate) fn paint_document_to_image(
    document: &mut crate::wave_doc::WaveDoc,
    width: u32,
    height: u32,
    format: ImageFormat,
    quality: u8,
) -> Result<Vec<u8>, String> {
    paint_document_to_image_scrolled(document, width, height, format, quality, (0, 0), false)
}

/// Paint a viewport-sized slice of a resolved document.
/// Scroll offsets are document-space CSS pixels; the painter translates the root
/// by their negatives. Over-budget SVG layers are skipped, not errors.
#[cfg(feature = "blitz")]
pub(crate) fn paint_document_to_image_scrolled(
    document: &mut crate::wave_doc::WaveDoc,
    width: u32,
    height: u32,
    format: ImageFormat,
    quality: u8,
    scroll: (u32, u32),
    omit_background: bool,
) -> Result<Vec<u8>, String> {
    use wave_layout::geometry::PhysicalRect;

    use crate::paint::render::{has_evicted_inline, root_scroll};
    use crate::paint::scene_record::RecordingScene;
    use crate::wave_doc::WaveDoc;

    let size = RenderSize::new(width, height)?;
    let render_w = size.width();
    let render_h = size.height();
    let (scroll_x, scroll_y) = scroll;
    let effective_omit_bg =
        omit_background && matches!(format, ImageFormat::Png | ImageFormat::Webp);

    let entry_scroll = root_scroll(document);
    let entry_keep = document.layout.inline_keep_extent();
    document
        .layout
        .set_inline_keep_extent(Some((0.0, f32::INFINITY)));
    document
        .layout
        .set_page_scroll(scroll_x as f32, scroll_y as f32);
    {
        let WaveDoc {
            dom, layout, text, ..
        } = document;
        if has_evicted_inline(layout.view()) || layout.auto_visibility_changed() {
            layout.layout_document_incremental(dom, text);
        }
        layout.ensure_visible_inline_shaped(dom, text);
    }

    let mut recording = RecordingScene::for_replay();
    // A local frame decodes its own images; an encoded image is a host resource.
    recording.raw_images = true;
    let clip = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: render_w as f32,
        height: render_h as f32,
    };
    document.paint_into_recording_scene(&mut recording, clip, effective_omit_bg);
    recording.set_viewport(render_w, render_h, scroll_x, scroll_y);
    recording.set_render_region(scroll_y, render_h);

    document
        .layout
        .set_page_scroll(entry_scroll.x, entry_scroll.y);
    let auto_changed = document.layout.set_inline_keep_extent(entry_keep);
    if auto_changed {
        document.mark_damage(
            wave_dom::Damage::CONSTRUCT_BOX | wave_dom::Damage::LAYOUT | wave_dom::Damage::PAINT,
        );
    }

    let mut buffer = rasterize_recording(recording, size)?;

    match format {
        ImageFormat::Png => encode_png(&buffer, render_w, render_h),
        ImageFormat::Jpeg => encode_jpeg(&mut buffer, render_w, render_h, quality),
        ImageFormat::Webp => encode_webp(&buffer, render_w, render_h),
        ImageFormat::Rgba => encode_png(&buffer, render_w, render_h),
    }
}

/// The premultiplied RGBA pixels of a scene that holds its own images.
pub(crate) fn rasterize_recording(
    recording: crate::paint::scene_record::RecordingScene,
    size: RenderSize,
) -> Result<Vec<u8>, String> {
    use anyrender::ImageRenderer as _;
    use anyrender_vello_cpu::VelloCpuImageRenderer;
    use kurbo::Affine;

    let width = size.width();
    let height = size.height();

    #[cfg(feature = "blitz")]
    let mut recording = recording;
    #[cfg(feature = "blitz")]
    let fonts = recording.drain_font_bytes();
    let framed = recording.finish_framed();
    #[cfg(feature = "blitz")]
    let scene = build_screenshot_scene(&framed, &fonts)?;
    #[cfg(not(feature = "blitz"))]
    let scene = build_screenshot_scene(&framed)?;
    // The decoded scene owns its fonts and images; free both staging buffers before pixels.
    drop(framed);
    #[cfg(feature = "blitz")]
    drop(fonts);
    let mut buffer = vec![0u8; size.bytes()];
    let mut renderer = VelloCpuImageRenderer::new(width, height);
    renderer.render(
        |painter| scene.replay(painter, Affine::IDENTITY),
        &mut buffer,
    );
    Ok(buffer)
}

fn build_screenshot_scene(
    framed: &[u8],
    #[cfg(feature = "blitz")] fonts: &[(u64, peniko::Blob<u8>, u32)],
) -> Result<anyrender::Scene, String> {
    #[cfg(feature = "blitz")]
    use peniko::FontData;

    use crate::paint::scene_decode;
    use crate::paint::scene_replay::decode_inline_images;

    let header = scene_decode::parse_header(framed).map_err(|e| e.to_string())?;
    let mut resources =
        scene_decode::parse_resources(framed, &header).map_err(|e| e.to_string())?;
    let images = decode_inline_images(&mut resources);
    #[cfg(feature = "blitz")]
    let font_map: std::collections::HashMap<u64, FontData> = fonts
        .iter()
        .map(|(key, blob, index)| (*key, FontData::new(blob.clone(), *index)))
        .collect();
    let mut scene = anyrender::Scene::new();
    let mut visitor = ScreenshotReplay {
        scene: &mut scene,
        images: &images,
        #[cfg(feature = "blitz")]
        fonts: &font_map,
        #[cfg(feature = "blitz")]
        font_meta: &resources.font_meta,
        path: kurbo::BezPath::new(),
        #[cfg(feature = "blitz")]
        pending_filter: None,
        #[cfg(feature = "blitz")]
        pending_backdrop: None,
        aliased: false,
        even_odd_clip: false,
    };
    scene_decode::decode(framed, &mut visitor).map_err(|e| e.to_string())?;
    Ok(scene)
}

struct ScreenshotReplay<'a> {
    scene: &'a mut anyrender::Scene,
    images: &'a std::collections::HashMap<u64, peniko::ImageData>,
    #[cfg(feature = "blitz")]
    fonts: &'a std::collections::HashMap<u64, peniko::FontData>,
    #[cfg(feature = "blitz")]
    font_meta: &'a std::collections::HashMap<u32, crate::paint::scene_decode::DecodedFontMeta>,
    path: kurbo::BezPath,
    #[cfg(feature = "blitz")]
    pending_filter: Option<Vec<crate::paint::scene_decode::DecodedFilterEffect>>,
    #[cfg(feature = "blitz")]
    pending_backdrop: Option<Vec<crate::paint::scene_decode::DecodedFilterEffect>>,
    aliased: bool,
    even_odd_clip: bool,
}

enum ResolvedPaint {
    Solid(peniko::Color),
    Gradient(peniko::Gradient),
    Image(peniko::ImageBrush),
}

impl ResolvedPaint {
    fn resolve(
        paint: &crate::paint::scene_decode::DecodedPaint,
        images: &std::collections::HashMap<u64, peniko::ImageData>,
    ) -> Option<Self> {
        use crate::paint::scene_decode::DecodedPaint;
        match paint {
            DecodedPaint::Solid { r, g, b, a } => Some(ResolvedPaint::Solid(
                peniko::Color::from_rgba8(*r, *g, *b, *a),
            )),
            DecodedPaint::Gradient(g) => Some(ResolvedPaint::Gradient(g.to_peniko_gradient())),
            DecodedPaint::Image { content_hash } => images.get(content_hash).map(|image| {
                ResolvedPaint::Image(peniko::ImageBrush {
                    image: image.clone(),
                    sampler: image_sampler(),
                })
            }),
        }
    }

    fn as_ref(&self) -> anyrender::PaintRef<'_> {
        match self {
            ResolvedPaint::Solid(color) => anyrender::PaintRef::Solid(*color),
            ResolvedPaint::Gradient(gradient) => anyrender::PaintRef::Gradient(gradient),
            ResolvedPaint::Image(brush) => anyrender::PaintRef::Image(brush.as_ref()),
        }
    }

    fn brush_transform(&self, transform: Option<kurbo::Affine>) -> Option<kurbo::Affine> {
        match self {
            ResolvedPaint::Solid(_) => None,
            _ => transform,
        }
    }
}

impl ScreenshotReplay<'_> {
    fn take_aa(&mut self) -> anyrender::AntiAliasing {
        if std::mem::take(&mut self.aliased) {
            anyrender::AntiAliasing::Disabled
        } else {
            anyrender::AntiAliasing::Enabled
        }
    }

    fn take_fill(&mut self) -> peniko::Fill {
        if std::mem::take(&mut self.even_odd_clip) {
            peniko::Fill::EvenOdd
        } else {
            peniko::Fill::NonZero
        }
    }

    fn fill_with_paint(
        &mut self,
        rule: peniko::Fill,
        t: kurbo::Affine,
        brush_transform: Option<kurbo::Affine>,
        paint: &crate::paint::scene_decode::DecodedPaint,
        path: &impl kurbo::Shape,
        aa: anyrender::AntiAliasing,
    ) {
        let Some(brush) = ResolvedPaint::resolve(paint, self.images) else {
            return;
        };
        let bt = brush.brush_transform(brush_transform);
        self.scene.fill(rule, t, brush.as_ref(), bt, path, aa);
    }
}

impl crate::paint::scene_decode::SceneVisitor for ScreenshotReplay<'_> {
    #[cfg(feature = "blitz")]
    fn on_layer_filter(&mut self, effects: &[crate::paint::scene_decode::DecodedFilterEffect]) {
        self.pending_filter = Some(effects.to_vec());
    }

    #[cfg(feature = "blitz")]
    fn on_backdrop_filter(&mut self, effects: &[crate::paint::scene_decode::DecodedFilterEffect]) {
        self.pending_backdrop = Some(effects.to_vec());
    }

    fn on_push_layer(
        &mut self,
        blend_mix: u8,
        blend_compose: u8,
        alpha: f32,
        transform: crate::paint::scene_decode::DecodedTransform,
        clip_path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        use peniko::BlendMode;
        let fill = self.take_fill();
        let blend = BlendMode::new(mix_from_u8(blend_mix), compose_from_u8(blend_compose));
        fill_bez_path(&mut self.path, clip_path);
        #[cfg(feature = "blitz")]
        let bounds = self.path.bounding_box();
        #[cfg(feature = "blitz")]
        let filter = self
            .pending_filter
            .take()
            .and_then(|effects| build_filter(&effects, bounds))
            .map(std::sync::Arc::new);
        #[cfg(feature = "blitz")]
        let backdrop = self
            .pending_backdrop
            .take()
            .and_then(|effects| build_filter(&effects, bounds))
            .map(std::sync::Arc::new);
        #[cfg(not(feature = "blitz"))]
        let (filter, backdrop): (
            Option<std::sync::Arc<anyrender::Filter>>,
            Option<std::sync::Arc<anyrender::Filter>>,
        ) = (None, None);
        self.scene.push_layer(
            fill,
            blend,
            alpha,
            affine(transform),
            &self.path,
            filter,
            backdrop,
        );
    }

    fn on_push_clip_layer(
        &mut self,
        transform: crate::paint::scene_decode::DecodedTransform,
        clip_path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        let fill = self.take_fill();
        fill_bez_path(&mut self.path, clip_path);
        self.scene
            .push_clip_layer(fill, affine(transform), &self.path);
    }

    fn on_pop_layer(&mut self) {
        self.scene.pop_layer();
    }

    fn on_fill(
        &mut self,
        fill_rule: crate::paint::scene_decode::DecodedFillRule,
        transform: crate::paint::scene_decode::DecodedTransform,
        brush_transform: Option<crate::paint::scene_decode::DecodedTransform>,
        paint: crate::paint::scene_decode::DecodedPaint,
        path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        use crate::paint::scene_decode::DecodedFillRule;
        use peniko::Fill;
        let rule = match fill_rule {
            DecodedFillRule::NonZero => Fill::NonZero,
            DecodedFillRule::EvenOdd => Fill::EvenOdd,
        };
        let aa = self.take_aa();
        let mut p = std::mem::take(&mut self.path);
        fill_bez_path(&mut p, path);
        self.fill_with_paint(
            rule,
            affine(transform),
            brush_transform.map(affine),
            &paint,
            &p,
            aa,
        );
        self.path = p;
    }

    fn on_stroke(
        &mut self,
        width: f32,
        miter_limit: f32,
        cap: crate::paint::scene_decode::DecodedCap,
        join: crate::paint::scene_decode::DecodedJoin,
        dash_offset: f32,
        dashes: &[f32],
        transform: crate::paint::scene_decode::DecodedTransform,
        brush_transform: Option<crate::paint::scene_decode::DecodedTransform>,
        paint: crate::paint::scene_decode::DecodedPaint,
        path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        let style = decoded_stroke(width, miter_limit, cap, join, dash_offset, dashes);
        fill_bez_path(&mut self.path, path);
        let t = affine(transform);
        let aa = self.take_aa();
        let Some(brush) = ResolvedPaint::resolve(&paint, self.images) else {
            return;
        };
        let bt = brush.brush_transform(brush_transform.map(affine));
        self.scene
            .stroke(&style, t, brush.as_ref(), bt, &self.path, aa);
    }

    fn on_glyph_run(
        &mut self,
        font_id: u32,
        font_size: f32,
        normalized_coords: &[i16],
        transform: crate::paint::scene_decode::DecodedTransform,
        paint: crate::paint::scene_decode::DecodedPaint,
        glyphs: &[(u32, f32, f32)],
    ) {
        #[cfg(not(feature = "blitz"))]
        let _ = (
            font_id,
            font_size,
            normalized_coords,
            transform,
            paint,
            glyphs,
        );
        #[cfg(feature = "blitz")]
        {
            use crate::paint::scene_decode::DecodedPaint;
            use crate::paint::scene_record::font_data_key;
            use anyrender::GlyphPixelSnap;
            use peniko::Fill;
            let Some(meta) = self.font_meta.get(&font_id) else {
                return;
            };
            let Some(font) = self
                .fonts
                .get(&font_data_key(meta.blob_hash, meta.face_index))
            else {
                return;
            };
            let glyph_iter = glyphs.iter().map(|(id, x, y)| anyrender::Glyph {
                id: *id,
                x: *x,
                y: *y,
            });
            let t = affine(transform);
            let DecodedPaint::Solid { r, g, b, a } = paint else {
                return;
            };
            self.scene.draw_glyphs(
                font,
                font_size,
                GlyphPixelSnap::Hinted,
                normalized_coords,
                kurbo::Vec2::ZERO,
                Fill::NonZero,
                peniko::Color::from_rgba8(r, g, b, a),
                1.0,
                t,
                None,
                glyph_iter,
                anyrender::AntiAliasing::Enabled,
            );
        }
    }

    #[cfg(feature = "blitz")]
    fn on_box_shadow(
        &mut self,
        transform: crate::paint::scene_decode::DecodedTransform,
        shadow: &crate::paint::scene_decode::DecodedBoxShadow,
    ) {
        let (box_shape, kind) = crate::paint::scene_decode::box_shadow_geometry(shadow);
        let (cr, cg, cb, ca) = shadow.rgba;
        self.scene.draw_box_shadow(
            affine(transform),
            &box_shape,
            kurbo::Vec2::new(f64::from(shadow.offset.0), f64::from(shadow.offset.1)),
            f64::from(shadow.spread),
            f64::from(shadow.std_dev),
            peniko::Color::from_rgba8(cr, cg, cb, ca),
            kind,
        );
    }

    fn on_push_mask_layer(
        &mut self,
        mode: crate::paint::scene_decode::DecodedMaskMode,
        transform: crate::paint::scene_decode::DecodedTransform,
        clip_path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        use crate::paint::scene_decode::DecodedMaskMode;
        let fill = self.take_fill();
        let mode = match mode {
            DecodedMaskMode::Alpha => anyrender::MaskMode::Alpha,
            DecodedMaskMode::Luminance => anyrender::MaskMode::Luminance,
        };
        fill_bez_path(&mut self.path, clip_path);
        self.scene
            .push_mask_layer(fill, mode, affine(transform), &self.path);
    }

    fn on_aliased(&mut self) {
        self.aliased = true;
    }

    fn on_even_odd_clip(&mut self) {
        self.even_odd_clip = true;
    }

    fn on_glyph_text(&mut self, _text: &str, _glyph_ranges: &[core::ops::Range<usize>]) {}
}

#[cfg(feature = "blitz")]
#[wasm_bindgen]
/// Compatibility export for callers that only need PNG output.
pub fn ks_render_html_to_png(html: &str, base_url: &str, width: u32, height: u32) -> Vec<u8> {
    ks_render_html_to_image(html, base_url, width, height, "png", 80)
}

/// Render HTML to PNG, JPEG, or WebP; unknown formats and RGBA fall back to PNG.
/// Quality is clamped to 1 to 100 and applies only to JPEG. HTTP resources are
/// not fetched, so callers must inline their stylesheets and external images.
/// An unusable base URL uses `https://kitesurf.local/`; failures return empty bytes.
#[cfg(feature = "blitz")]
#[wasm_bindgen]
pub fn ks_render_html_to_image(
    html: &str,
    base_url: &str,
    width: u32,
    height: u32,
    format: &str,
    quality: u32,
) -> Vec<u8> {
    let fmt = ImageFormat::from_str(format);
    let q = quality.clamp(1, 100) as u8;
    try_render(html, base_url, width, height, fmt, q).unwrap_or_default()
}

#[cfg(feature = "blitz")]
fn try_render(
    html: &str,
    base_url: &str,
    width: u32,
    height: u32,
    format: ImageFormat,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let size = RenderSize::new(width, height)?;
    let resolved_base = match url::Url::parse(base_url) {
        Ok(u) if !u.cannot_be_a_base() => base_url.to_string(),
        _ => "https://kitesurf.local/".to_string(),
    };

    // The HTML comes from a page DOM whose scripts ran, so its <noscript> content is text
    // and must stay inert when it is parsed again here.
    let mut document = crate::parse_html_document(
        html,
        &resolved_base,
        true,
        size.width(),
        size.height(),
        false,
    );

    document.handle_messages();
    #[cfg(test)]
    let _cascade_guard = crate::STYLE_CASCADE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    layout_and_paint(&mut document, size.width(), size.height(), format, quality)
}

/// Lay out a parsed document and encode one frame of it.
#[cfg(feature = "blitz")]
pub(crate) fn layout_and_paint(
    document: &mut crate::wave_doc::WaveDoc,
    width: u32,
    height: u32,
    format: ImageFormat,
    quality: u8,
) -> Result<Vec<u8>, String> {
    document.resolve_layout(0.0);
    document.handle_messages();
    document.resolve_layout(0.0);

    paint_document_to_image(document, width, height, format, quality)
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
pub(crate) fn encode_webp(buffer: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    use image::codecs::webp::WebPEncoder;
    use image::ExtendedColorType;
    let mut out = Vec::new();
    let encoder = WebPEncoder::new_lossless(&mut out);
    encoder
        .encode(buffer, width, height, ExtendedColorType::Rgba8)
        .map_err(|e| format!("webp encode: {}", e))?;
    Ok(out)
}

pub(crate) fn encode_png(buffer: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    crate::paint::png_fast::encode_png_rgba(buffer, width, height)
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
pub(crate) fn encode_jpeg(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let size = RenderSize::new(width, height)?;
    size.check_buffer(buffer)?;
    composite_rgba_over_white_in_place(buffer);
    encode_jpeg_rgba(buffer, width, height, quality)
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
pub(crate) fn encode_jpeg_retained(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    quality: u8,
    opaque: bool,
    scratch: &mut Vec<u8>,
) -> Result<Vec<u8>, String> {
    let size = RenderSize::new(width, height)?;
    size.check_buffer(buffer)?;
    if opaque {
        return encode_jpeg_rgba(buffer, width, height, quality);
    }
    let encoded = {
        let input = RetainedJpegInput::new(buffer, scratch);
        encode_jpeg_rgba(input.bytes(), width, height, quality)
    };
    scratch.clear();
    encoded
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
fn jpeg_sampling(quality: u8) -> (jpeg_encoder::SamplingFactor, u32, usize) {
    if quality < JPEG_444_QUALITY_THRESHOLD {
        (
            jpeg_encoder::SamplingFactor::F_2_2,
            JPEG_420_MCU_EDGE_PIXELS,
            8,
        )
    } else {
        (
            jpeg_encoder::SamplingFactor::F_1_1,
            JPEG_444_MCU_EDGE_PIXELS,
            4,
        )
    }
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
pub(crate) fn encode_jpeg_rgba(
    buffer: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    use jpeg_encoder::{ColorType, Encoder};
    let size = RenderSize::new(width, height)?;
    size.check_buffer(buffer)?;
    let (enc_w, enc_h) = size.jpeg_dimensions()?;
    let (sampling, mcu, cap_divisor) = jpeg_sampling(quality);
    let init_cap = (size.pixels() / cap_divisor).max(8192);
    let mut out = Vec::with_capacity(init_cap);
    let mut encoder = Encoder::new(&mut out, quality);
    encoder.set_sampling_factor(sampling);
    encoder.set_restart_interval(size.width().div_ceil(mcu) as u16);
    encoder
        .encode(buffer, enc_w, enc_h, ColorType::Rgba)
        .map_err(|e| format!("jpeg encode: {}", e))?;
    Ok(out)
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
pub(crate) struct JpegRowCache {
    width: u32,
    height: u32,
    quality: u8,
    jpeg: Vec<u8>,
    header_len: usize,
    rows: Vec<Range<usize>>,
    hashes: Vec<u64>,
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
impl JpegRowCache {
    pub(crate) fn encode(
        buffer: &mut [u8],
        width: u32,
        height: u32,
        quality: u8,
        opaque: bool,
        scratch: &mut Vec<u8>,
    ) -> Result<(Vec<u8>, Self), String> {
        let size = RenderSize::new(width, height)?;
        size.check_buffer(buffer)?;
        let jpeg = encode_jpeg_retained(buffer, width, height, quality, opaque, scratch)?;
        let (header_len, rows) = split_jpeg_rows(&jpeg)?;
        if rows.len() != height.div_ceil(jpeg_sampling(quality).1) as usize {
            return Err(format!("jpeg row split: {} segments", rows.len()));
        }
        let cache = Self {
            width,
            height,
            quality,
            jpeg,
            header_len,
            rows,
            hashes: Vec::new(),
        };
        Ok((cache.jpeg.clone(), cache))
    }

    pub(crate) fn encode_reusing(
        buffer: &mut [u8],
        width: u32,
        height: u32,
        quality: u8,
        sources: &[JpegRowCache],
        opaque: bool,
        scratch: &mut Vec<u8>,
    ) -> Result<Option<(Vec<u8>, Self)>, String> {
        let size = RenderSize::new(width, height)?;
        size.check_buffer(buffer)?;
        let hashes = row_hashes(buffer, size, quality);
        let sources: Vec<&Self> = sources
            .iter()
            .filter(|s| s.matches(width, height, quality) && s.hashes.len() == hashes.len())
            .collect();
        let found: Vec<Option<&[u8]>> = hashes
            .iter()
            .map(|h| {
                sources.iter().find_map(|s| {
                    let k = s.hashes.iter().position(|x| x == h)?;
                    Some(&s.jpeg[s.rows[k].clone()])
                })
            })
            .collect();
        let Some(header) = sources.first().map(|s| &s.jpeg[..s.header_len]) else {
            return Ok(None);
        };
        if found.iter().all(Option::is_none) {
            return Ok(None);
        }
        let mcu = jpeg_sampling(quality).1 as usize;
        let stride = size.stride();
        let mut bands: Vec<(usize, Vec<u8>, Vec<Range<usize>>)> = Vec::new();
        let mut r = 0;
        while r < found.len() {
            if found[r].is_some() {
                r += 1;
                continue;
            }
            let r0 = r;
            while r < found.len() && found[r].is_none() {
                r += 1;
            }
            let (py0, py1) = (r0 * mcu, (r * mcu).min(size.height() as usize));
            let band = encode_jpeg_retained(
                &mut buffer[py0 * stride..py1 * stride],
                width,
                (py1 - py0) as u32,
                quality,
                opaque,
                scratch,
            )?;
            let (_, ranges) = split_jpeg_rows(&band)?;
            if ranges.len() != r - r0 {
                return Err(format!("jpeg band split: {} segments", ranges.len()));
            }
            bands.push((r0, band, ranges));
        }
        let segments = found
            .iter()
            .enumerate()
            .map(|(i, seg)| {
                seg.or_else(|| {
                    let (r0, band, ranges) = bands.iter().rev().find(|(r0, ..)| *r0 <= i)?;
                    Some(&band[ranges[i - r0].clone()])
                })
                .ok_or_else(|| format!("jpeg reuse: row {i} has no segment"))
            })
            .collect::<Result<Vec<&[u8]>, String>>()?;
        let (jpeg, rows) = assemble_rows(header, segments.len(), |i| segments[i]);
        let cache = Self {
            width,
            height,
            quality,
            jpeg,
            header_len: header.len(),
            rows,
            hashes,
        };
        Ok(Some((cache.jpeg.clone(), cache)))
    }

    pub(crate) fn hash_rows(&mut self, buffer: &[u8]) {
        if self.hashes.is_empty() {
            if let Ok(size) = RenderSize::new(self.width, self.height) {
                self.hashes = row_hashes(buffer, size, self.quality);
            }
        }
    }

    pub(crate) fn matches(&self, width: u32, height: u32, quality: u8) -> bool {
        self.width == width && self.height == height && self.quality == quality
    }

    pub(crate) fn encode_rows(
        &mut self,
        buffer: &mut [u8],
        y0: u32,
        y1: u32,
        opaque: bool,
        scratch: &mut Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        let size = RenderSize::new(self.width, self.height)?;
        size.check_buffer(buffer)?;
        let mcu = jpeg_sampling(self.quality).1;
        let r0 = (y0 / mcu) as usize;
        let r1 = (y1.min(self.height).div_ceil(mcu) as usize).min(self.rows.len());
        if r0 >= r1 {
            return Ok(self.jpeg.clone());
        }
        let stride = size.stride();
        let py0 = r0 * mcu as usize;
        let py1 = (r1 * mcu as usize).min(self.height as usize);
        let band = encode_jpeg_retained(
            &mut buffer[py0 * stride..py1 * stride],
            self.width,
            (py1 - py0) as u32,
            self.quality,
            opaque,
            scratch,
        )?;
        let (_, band_rows) = split_jpeg_rows(&band)?;
        if band_rows.len() != r1 - r0 {
            return Err(format!("jpeg band split: {} segments", band_rows.len()));
        }
        let segment = |i: usize| -> &[u8] {
            if (r0..r1).contains(&i) {
                &band[band_rows[i - r0].clone()]
            } else {
                &self.jpeg[self.rows[i].clone()]
            }
        };
        let (jpeg, rows) = assemble_rows(&self.jpeg[..self.header_len], self.rows.len(), segment);
        self.jpeg = jpeg;
        self.rows = rows;
        self.hashes.clear();
        Ok(self.jpeg.clone())
    }
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
fn assemble_rows<'a>(
    header: &[u8],
    n: usize,
    segment: impl Fn(usize) -> &'a [u8],
) -> (Vec<u8>, Vec<Range<usize>>) {
    let len = header.len()
        + (0..n)
            .map(|i| segment(i).len() + JPEG_MARKER_BYTES)
            .sum::<usize>()
        + JPEG_MARKER_BYTES;
    let mut out = Vec::with_capacity(len);
    let mut rows = Vec::with_capacity(n);
    out.extend_from_slice(header);
    for i in 0..n {
        if i > 0 {
            out.extend_from_slice(&[0xFF, 0xD0 + ((i - 1) % 8) as u8]);
        }
        let start = out.len();
        out.extend_from_slice(segment(i));
        rows.push(start..out.len());
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    (out, rows)
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
fn row_hashes(buffer: &[u8], size: RenderSize, quality: u8) -> Vec<u64> {
    use std::hash::BuildHasher;
    let row_bytes = size.stride() * jpeg_sampling(quality).1 as usize;
    let state = foldhash::fast::FixedState::default();
    buffer
        .chunks(row_bytes)
        .map(|row| state.hash_one(row))
        .collect()
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
#[inline]
fn find_byte_ff(bytes: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let ff = u8x16_splat(0xFF);
        let (chunks, _) = bytes.as_chunks::<16>();
        for chunk in chunks {
            let v = crate::paint::png_fast::load_v128(chunk);
            let mask = u8x16_bitmask(u8x16_eq(v, ff));
            if mask != 0 {
                return Some(i + mask.trailing_zeros() as usize);
            }
            i += 16;
        }
    }
    while i < bytes.len() {
        if bytes[i] == 0xFF {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
pub(crate) fn split_jpeg_rows(bytes: &[u8]) -> Result<(usize, Vec<Range<usize>>), String> {
    let err = || "jpeg row split: malformed stream".to_string();
    let mut pos = 2;
    let header_end = loop {
        let segment = bytes.get(pos..pos + 4).ok_or_else(err)?;
        if segment[0] != 0xFF {
            return Err(err());
        }
        let end = pos + 2 + u16::from_be_bytes([segment[2], segment[3]]) as usize;
        if segment[1] == 0xDA {
            break end;
        }
        pos = end;
    };
    let mut rows = Vec::new();
    let mut start = header_end;
    let mut i = header_end;
    while let Some(off) = bytes.get(i..).and_then(find_byte_ff) {
        i += off;
        let next = *bytes.get(i + 1).ok_or_else(err)?;
        if (0xD0..=0xD7).contains(&next) || next == 0xD9 {
            rows.push(start..i);
            if next == 0xD9 {
                return Ok((header_end, rows));
            }
            start = i + 2;
        }
        i += 2;
    }
    Err(err())
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
const JPEG_ALPHA_BACKUP_RECORD_BYTES: usize = 7;

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
struct RetainedJpegInput<'a> {
    buffer: &'a mut [u8],
    scratch: &'a mut Vec<u8>,
    sparse: bool,
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
impl<'a> RetainedJpegInput<'a> {
    fn new(buffer: &'a mut [u8], scratch: &'a mut Vec<u8>) -> Self {
        scratch.clear();
        let mut input = Self {
            buffer,
            scratch,
            sparse: true,
        };
        input.sparse = composite_rgba_over_white_sparse(input.buffer, input.scratch);
        if !input.sparse {
            input.scratch.extend_from_slice(input.buffer);
            composite_rgba_over_white_in_place(input.scratch);
        }
        input
    }

    fn bytes(&self) -> &[u8] {
        if self.sparse {
            self.buffer
        } else {
            self.scratch
        }
    }
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
impl Drop for RetainedJpegInput<'_> {
    fn drop(&mut self) {
        if self.sparse {
            restore_alpha_backup(self.buffer, self.scratch);
        }
    }
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
fn stage_alpha_pixels(
    pixels: &mut [[u8; RGBA_BYTES_PER_PIXEL]],
    processed: usize,
    backup: &mut Vec<u8>,
    buffer_len: usize,
) -> bool {
    for (pixel, px) in pixels.iter_mut().enumerate() {
        if px[3] == 255 {
            continue;
        }
        if backup.len().saturating_add(JPEG_ALPHA_BACKUP_RECORD_BYTES) > buffer_len {
            return false;
        }
        let byte_offset = processed + pixel * RGBA_BYTES_PER_PIXEL;
        backup.extend_from_slice(&(byte_offset as u32).to_le_bytes());
        backup.extend_from_slice(&px[..3]);
        composite_rgba_pixel_over_white(px);
    }
    true
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
fn composite_rgba_over_white_sparse(buffer: &mut [u8], backup: &mut Vec<u8>) -> bool {
    let buffer_len = buffer.len();
    if buffer_len > u32::MAX as usize {
        return false;
    }

    let mut sparse = true;
    let mut processed = 0;
    let (blocks, remainder) = buffer.as_chunks_mut::<RGBA_SCAN_BLOCK_BYTES>();
    for block in blocks {
        if rgba_block_all_opaque(block) {
            processed += RGBA_SCAN_BLOCK_BYTES;
            continue;
        }
        let pixels = block.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0;
        if !stage_alpha_pixels(pixels, processed, backup, buffer_len) {
            sparse = false;
            break;
        }
        processed += RGBA_SCAN_BLOCK_BYTES;
    }
    if sparse {
        let pixels = remainder.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0;
        sparse = stage_alpha_pixels(pixels, processed, backup, buffer_len);
    }

    if !sparse {
        restore_alpha_backup(buffer, backup);
        backup.clear();
    }
    sparse
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
#[inline(always)]
fn rgba_block_all_opaque(block: &[u8; RGBA_SCAN_BLOCK_BYTES]) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;

        // One bitmask test covers all 64 bytes: the four per-chunk `all_true` tests each
        // needed their own compare and early branch, and ANDed comparison masks keep bit 7
        // set in every lane, so a single `u8x16_bitmask` decides the block.
        let alpha = u32x4_splat(255);
        let mut masks = i32x4_splat(-1);
        for chunk in block.as_chunks::<16>().0 {
            let rgba = crate::paint::png_fast::load_v128(chunk);
            masks = v128_and(masks, u32x4_eq(u32x4_shr(rgba, 24), alpha));
        }
        u8x16_bitmask(masks) == 0xFFFF
    }

    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let alphas: u32 = (block[3] as u32)
            & (block[7] as u32)
            & (block[11] as u32)
            & (block[15] as u32)
            & (block[19] as u32)
            & (block[23] as u32)
            & (block[27] as u32)
            & (block[31] as u32)
            & (block[35] as u32)
            & (block[39] as u32)
            & (block[43] as u32)
            & (block[47] as u32)
            & (block[51] as u32)
            & (block[55] as u32)
            & (block[59] as u32)
            & (block[63] as u32);
        alphas == 255
    }
}

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
fn restore_alpha_backup(buffer: &mut [u8], backup: &[u8]) {
    for record in backup.as_chunks::<JPEG_ALPHA_BACKUP_RECORD_BYTES>().0 {
        let offset = u32::from_le_bytes([record[0], record[1], record[2], record[3]]) as usize;
        if let Some(end) = offset.checked_add(3) {
            if let Some(pixel) = buffer.get_mut(offset..end) {
                pixel.copy_from_slice(&record[4..7]);
            }
        }
    }
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
fn composite_rgba_over_white_in_place(buffer: &mut [u8]) {
    let (blocks, remainder) = buffer.as_chunks_mut::<RGBA_SCAN_BLOCK_BYTES>();
    for block in blocks {
        if rgba_block_all_opaque(block) {
            continue;
        }
        for px in block.as_chunks_mut::<RGBA_BYTES_PER_PIXEL>().0.iter_mut() {
            composite_rgba_pixel_over_white(px);
        }
    }
    for px in remainder
        .as_chunks_mut::<RGBA_BYTES_PER_PIXEL>()
        .0
        .iter_mut()
    {
        composite_rgba_pixel_over_white(px);
    }
}

#[cfg(any(
    feature = "blitz",
    feature = "scene-rasterizer-wasm",
    feature = "native-host",
    test
))]
#[inline(always)]
fn composite_rgba_pixel_over_white(px: &mut [u8]) {
    let a = px[3] as u32;
    if a == 255 {
        return;
    }
    let inv = 255 - a;
    let bias = 127u32;
    let r = px[0] as u32;
    let g = px[1] as u32;
    let b = px[2] as u32;
    px[0] = ((r * a + 255 * inv + bias) / 255) as u8;
    px[1] = ((g * a + 255 * inv + bias) / 255) as u8;
    px[2] = ((b * a + 255 * inv + bias) / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::{
        encode_jpeg, encode_jpeg_retained, encode_jpeg_rgba, JpegRowCache, RenderSize,
        RetainedJpegInput,
    };

    #[test]
    fn row_cache_splice_matches_full_encode() {
        const WIDTH: u32 = 203;
        const HEIGHT: u32 = 75;
        let mut seed = 0x2545_f491_u32;
        let mut frame: Vec<u8> = (0..WIDTH * HEIGHT * 4)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i % 4 == 3 {
                    255
                } else {
                    (seed >> 24) as u8
                }
            })
            .collect();
        for quality in [80, 95] {
            let mut scratch = Vec::new();
            let (_, mut cache) =
                JpegRowCache::encode(&mut frame, WIDTH, HEIGHT, quality, false, &mut scratch)
                    .unwrap();
            for (y0, y1) in [(0, 1), (17, 40), (70, HEIGHT), (0, HEIGHT), (30, 30)] {
                for y in y0..y1 {
                    let row = (y * WIDTH * 4) as usize;
                    for px in frame[row + 40..row + 160].as_chunks_mut::<4>().0.iter_mut() {
                        px[0] = px[0].wrapping_add(97);
                        px[2] = px[2].wrapping_sub(31);
                    }
                }
                let spliced = cache
                    .encode_rows(&mut frame, y0, y1, false, &mut scratch)
                    .unwrap();
                let full = encode_jpeg_retained(
                    &mut frame.clone(),
                    WIDTH,
                    HEIGHT,
                    quality,
                    false,
                    &mut scratch,
                )
                .unwrap();
                assert!(
                    spliced == full,
                    "q{quality} rows {y0}..{y1}: splice differs from full encode"
                );
            }
        }
    }

    #[test]
    fn retained_jpeg_matches_composited_output_and_restores_sparse_alpha() {
        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 48;
        let mut original = vec![255; (WIDTH * HEIGHT * 4) as usize];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let offset = ((y * WIDTH + x) * 4) as usize;
                original[offset] = (x * 3) as u8;
                original[offset + 1] = (y * 5) as u8;
                original[offset + 2] = (x + y) as u8;
            }
        }
        original[3] = 0;
        original[7] = 128;

        let mut composited = original.clone();
        let expected = encode_jpeg(&mut composited, WIDTH, HEIGHT, 80).unwrap();
        let mut retained = original.clone();
        let mut scratch = Vec::new();
        let input = RetainedJpegInput::new(&mut retained, &mut scratch);
        assert!(input.sparse, "fixture exercises sparse alpha staging");
        assert!(
            !input.scratch.is_empty() && input.scratch.len() < original.len(),
            "sparse alpha stages only the changed pixels"
        );
        let actual = encode_jpeg_rgba(input.bytes(), WIDTH, HEIGHT, 80).unwrap();
        drop(input);

        assert_eq!(actual, expected, "sparse alpha keeps JPEG output unchanged");
        assert_eq!(retained, original, "retained RGBA pixels are restored");
    }

    #[test]
    fn render_size_rejects_overflowing_dimensions() {
        assert!(RenderSize::new(65_536, 65_536).is_err());
        assert!(RenderSize::new(0, 1).is_err());
        assert!(RenderSize::new(1, 0).is_err());
        let valid = RenderSize::new(2, 2).unwrap();
        assert_eq!((valid.pixels(), valid.bytes()), (4, 16));
        let mut pixels = vec![255u8; 16];
        assert!(encode_jpeg_rgba(&mut pixels, 2, 2, 80).is_ok());
        assert!(encode_jpeg_rgba(&mut vec![0u8; 65_536 * 4], 65_536, 1, 80).is_err());
        assert!(encode_jpeg_rgba(&mut pixels, 65_536, 65_536, 80).is_err());
    }
}

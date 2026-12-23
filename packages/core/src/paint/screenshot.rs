// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Encodes RGBA frames as PNG, JPEG, WebP, or raw bytes for screenshot and scene output.

#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
use std::ops::Range;
#[cfg(feature = "blitz")]
use anyrender::PaintScene as _;
#[cfg(feature = "blitz")]
use kurbo::Shape as _;
#[cfg(feature = "blitz")]
use wasm_bindgen::prelude::*;

const JPEG_444_QUALITY_THRESHOLD: u8 = 90;
const JPEG_420_MCU_EDGE_PIXELS: u32 = 16;
const JPEG_444_MCU_EDGE_PIXELS: u32 = 8;
#[cfg(any(feature = "scene-rasterizer-wasm", feature = "native-host", test))]
const JPEG_MARKER_BYTES: usize = 2;
const RGBA_BYTES_PER_PIXEL: usize = 4;
const RGBA_SCAN_BLOCK_BYTES: usize = 64;

#[derive(Copy, Clone)]
pub(crate) enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Rgba,
}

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

    let render_w = width;
    let render_h = height;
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
        if has_evicted_inline(layout.fragments()) || layout.auto_visibility_changed() {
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

    let mut buffer = rasterize_recording(recording, render_w, render_h)?;

    match format {
        ImageFormat::Png => encode_png(&buffer, render_w, render_h),
        ImageFormat::Jpeg => encode_jpeg(&mut buffer, render_w, render_h, quality),
        ImageFormat::Webp => encode_webp(&buffer, render_w, render_h),
        ImageFormat::Rgba => encode_png(&buffer, render_w, render_h),
    }
}

/// The premultiplied RGBA pixels of a scene that holds its own images.
#[cfg(feature = "blitz")]
pub(crate) fn rasterize_recording(
    mut recording: crate::paint::scene_record::RecordingScene,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    use anyrender::ImageRenderer as _;
    use anyrender_vello_cpu::VelloCpuImageRenderer;
    use kurbo::Affine;

    let fonts = recording.drain_font_bytes();
    let framed = recording.finish_framed();
    let scene = build_screenshot_scene(&framed, &fonts)?;
    let mut buffer = vec![0u8; (width as usize) * (height as usize) * 4];
    let mut renderer = VelloCpuImageRenderer::new(width, height);
    renderer.render(
        |painter| scene.replay(painter, Affine::IDENTITY),
        &mut buffer,
    );
    Ok(buffer)
}

#[cfg(feature = "blitz")]
fn build_screenshot_scene(
    framed: &[u8],
    fonts: &[(u64, peniko::Blob<u8>, u32)],
) -> Result<anyrender::Scene, String> {
    use peniko::FontData;

    use crate::paint::scene_decode;
    use crate::paint::scene_replay::decode_inline_images;

    let header = scene_decode::parse_header(framed).map_err(|e| e.to_string())?;
    let mut resources =
        scene_decode::parse_resources(framed, &header).map_err(|e| e.to_string())?;
    let images = decode_inline_images(&mut resources);
    let font_map: std::collections::HashMap<u64, FontData> = fonts
        .iter()
        .map(|(key, blob, index)| (*key, FontData::new(blob.clone(), *index)))
        .collect();
    let mut scene = anyrender::Scene::new();
    let mut visitor = ScreenshotReplay {
        scene: &mut scene,
        images: &images,
        fonts: &font_map,
        font_meta: &resources.font_meta,
        path: kurbo::BezPath::new(),
        pending_filter: None,
        pending_backdrop: None,
        aliased: false,
    };
    scene_decode::decode(framed, &mut visitor).map_err(|e| e.to_string())?;
    Ok(scene)
}

#[cfg(feature = "blitz")]
struct ScreenshotReplay<'a> {
    scene: &'a mut anyrender::Scene,
    images: &'a std::collections::HashMap<u64, peniko::ImageData>,
    fonts: &'a std::collections::HashMap<u64, peniko::FontData>,
    font_meta: &'a std::collections::HashMap<u32, crate::paint::scene_decode::DecodedFontMeta>,
    path: kurbo::BezPath,
    pending_filter: Option<Vec<crate::paint::scene_decode::DecodedFilterEffect>>,
    pending_backdrop: Option<Vec<crate::paint::scene_decode::DecodedFilterEffect>>,
    aliased: bool,
}

#[cfg(feature = "blitz")]
impl ScreenshotReplay<'_> {
    fn take_aa(&mut self) -> anyrender::AntiAliasing {
        if std::mem::take(&mut self.aliased) {
            anyrender::AntiAliasing::Disabled
        } else {
            anyrender::AntiAliasing::Enabled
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
        use crate::paint::scene_decode::DecodedPaint;
        use peniko::ImageBrush;
        match paint {
            DecodedPaint::Solid { r, g, b, a } => {
                self.scene.fill(
                    rule,
                    t,
                    peniko::Color::from_rgba8(*r, *g, *b, *a),
                    None,
                    path,
                    aa,
                );
            }
            DecodedPaint::Gradient(g) => {
                let gradient = decoded_gradient(g);
                self.scene
                    .fill(rule, t, &gradient, brush_transform, path, aa);
            }
            DecodedPaint::Image { content_hash } => {
                if let Some(image) = self.images.get(content_hash) {
                    let brush = ImageBrush {
                        image: image.clone(),
                        sampler: image_sampler(),
                    };
                    self.scene
                        .fill(rule, t, brush.as_ref(), brush_transform, path, aa);
                }
            }
            DecodedPaint::Pattern { .. } => {}
        }
    }
}

#[cfg(feature = "blitz")]
impl crate::paint::scene_decode::SceneVisitor for ScreenshotReplay<'_> {
    fn on_layer_filter(&mut self, effects: &[crate::paint::scene_decode::DecodedFilterEffect]) {
        self.pending_filter = Some(effects.to_vec());
    }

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
        use peniko::{BlendMode, Fill};
        let blend = BlendMode::new(mix_from_u8(blend_mix), compose_from_u8(blend_compose));
        fill_bez_path(&mut self.path, clip_path);
        let bounds = self.path.bounding_box();
        let filter = self
            .pending_filter
            .take()
            .and_then(|effects| build_filter(&effects, bounds))
            .map(std::sync::Arc::new);
        let backdrop = self
            .pending_backdrop
            .take()
            .and_then(|effects| build_filter(&effects, bounds))
            .map(std::sync::Arc::new);
        self.scene.push_layer(
            Fill::NonZero,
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
        use peniko::Fill;
        fill_bez_path(&mut self.path, clip_path);
        self.scene
            .push_clip_layer(Fill::NonZero, affine(transform), &self.path);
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
        use crate::paint::scene_decode::{DecodedCap, DecodedJoin, DecodedPaint};
        use peniko::ImageBrush;
        let kcap = match cap {
            DecodedCap::Butt => kurbo::Cap::Butt,
            DecodedCap::Round => kurbo::Cap::Round,
            DecodedCap::Square => kurbo::Cap::Square,
        };
        let kjoin = match join {
            DecodedJoin::Miter => kurbo::Join::Miter,
            DecodedJoin::Round => kurbo::Join::Round,
            DecodedJoin::Bevel => kurbo::Join::Bevel,
        };
        let mut style = kurbo::Stroke::new(f64::from(width))
            .with_caps(kcap)
            .with_join(kjoin)
            .with_miter_limit(f64::from(miter_limit));
        if !dashes.is_empty() {
            style = style.with_dashes(f64::from(dash_offset), dashes.iter().map(|d| f64::from(*d)));
        }
        fill_bez_path(&mut self.path, path);
        let t = affine(transform);
        let bt = brush_transform.map(affine);
        let aa = self.take_aa();
        match &paint {
            DecodedPaint::Solid { r, g, b, a } => {
                self.scene.stroke(
                    &style,
                    t,
                    peniko::Color::from_rgba8(*r, *g, *b, *a),
                    None,
                    &self.path,
                    aa,
                );
            }
            DecodedPaint::Gradient(g) => {
                let gradient = decoded_gradient(g);
                self.scene.stroke(&style, t, &gradient, bt, &self.path, aa);
            }
            DecodedPaint::Image { content_hash } => {
                if let Some(image) = self.images.get(content_hash) {
                    let brush = ImageBrush {
                        image: image.clone(),
                        sampler: image_sampler(),
                    };
                    self.scene
                        .stroke(&style, t, brush.as_ref(), bt, &self.path, aa);
                }
            }
            DecodedPaint::Pattern { .. } => {}
        }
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

    fn on_box_shadow(
        &mut self,
        transform: crate::paint::scene_decode::DecodedTransform,
        shadow: &crate::paint::scene_decode::DecodedBoxShadow,
    ) {
        use crate::paint::scene_decode::DecodedBoxShadowKind;
        use anyrender::{BoxShadowKind, NonUniformRoundedRect, NonUniformRoundedRectRadii};
        let [x0, y0, x1, y1] = shadow.rect.map(f64::from);
        let r = shadow.radii.map(f64::from);
        let box_shape = NonUniformRoundedRect::new(
            kurbo::Rect::new(x0, y0, x1, y1),
            NonUniformRoundedRectRadii {
                top_left: kurbo::Vec2::new(r[0], r[1]),
                top_right: kurbo::Vec2::new(r[2], r[3]),
                bottom_right: kurbo::Vec2::new(r[4], r[5]),
                bottom_left: kurbo::Vec2::new(r[6], r[7]),
            },
        );
        let (cr, cg, cb, ca) = shadow.rgba;
        self.scene.draw_box_shadow(
            affine(transform),
            &box_shape,
            kurbo::Vec2::new(f64::from(shadow.offset.0), f64::from(shadow.offset.1)),
            f64::from(shadow.spread),
            f64::from(shadow.std_dev),
            peniko::Color::from_rgba8(cr, cg, cb, ca),
            match shadow.kind {
                DecodedBoxShadowKind::Outset => BoxShadowKind::Outset,
                DecodedBoxShadowKind::OutsetUnclipped => BoxShadowKind::OutsetUnclipped,
                DecodedBoxShadowKind::Inset => BoxShadowKind::Inset,
            },
        );
    }

    fn on_push_mask_layer(
        &mut self,
        mode: crate::paint::scene_decode::DecodedMaskMode,
        transform: crate::paint::scene_decode::DecodedTransform,
        clip_path: &[crate::paint::scene_decode::DecodedPathEl],
    ) {
        use crate::paint::scene_decode::DecodedMaskMode;
        use peniko::Fill;
        let mode = match mode {
            DecodedMaskMode::Alpha => anyrender::MaskMode::Alpha,
            DecodedMaskMode::Luminance => anyrender::MaskMode::Luminance,
        };
        fill_bez_path(&mut self.path, clip_path);
        self.scene
            .push_mask_layer(Fill::NonZero, mode, affine(transform), &self.path);
    }

    fn on_aliased(&mut self) {
        self.aliased = true;
    }

    fn on_glyph_text(&mut self, _text: &str, _glyph_ranges: &[core::ops::Range<usize>]) {}
}

#[cfg(feature = "blitz")]
fn affine(t: crate::paint::scene_decode::DecodedTransform) -> kurbo::Affine {
    let c = t.0;
    kurbo::Affine::new([
        f64::from(c[0]),
        f64::from(c[1]),
        f64::from(c[2]),
        f64::from(c[3]),
        f64::from(c[4]),
        f64::from(c[5]),
    ])
}

#[cfg(feature = "blitz")]
fn fill_bez_path(path: &mut kurbo::BezPath, els: &[crate::paint::scene_decode::DecodedPathEl]) {
    use crate::paint::scene_decode::DecodedPathEl;
    path.truncate(0);
    for el in els {
        match *el {
            DecodedPathEl::Move { x, y } => {
                path.move_to(kurbo::Point::new(f64::from(x), f64::from(y)));
            }
            DecodedPathEl::Line { x, y } => {
                path.line_to(kurbo::Point::new(f64::from(x), f64::from(y)));
            }
            DecodedPathEl::Quad { cx, cy, x, y } => {
                path.quad_to(
                    kurbo::Point::new(f64::from(cx), f64::from(cy)),
                    kurbo::Point::new(f64::from(x), f64::from(y)),
                );
            }
            DecodedPathEl::Curve {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                path.curve_to(
                    kurbo::Point::new(f64::from(c1x), f64::from(c1y)),
                    kurbo::Point::new(f64::from(c2x), f64::from(c2y)),
                    kurbo::Point::new(f64::from(x), f64::from(y)),
                );
            }
            DecodedPathEl::Close => path.close_path(),
        }
    }
}

#[cfg(feature = "blitz")]
fn mix_from_u8(v: u8) -> peniko::Mix {
    use peniko::Mix::*;
    match v {
        1 => Multiply,
        2 => Screen,
        3 => Overlay,
        4 => Darken,
        5 => Lighten,
        6 => ColorDodge,
        7 => ColorBurn,
        8 => HardLight,
        9 => SoftLight,
        10 => Difference,
        11 => Exclusion,
        12 => Hue,
        13 => Saturation,
        14 => Color,
        15 => Luminosity,
        _ => Normal,
    }
}

#[cfg(feature = "blitz")]
fn compose_from_u8(v: u8) -> peniko::Compose {
    use peniko::Compose::*;
    match v {
        0 => Clear,
        1 => Copy,
        2 => Dest,
        4 => DestOver,
        5 => SrcIn,
        6 => DestIn,
        7 => SrcOut,
        8 => DestOut,
        9 => SrcAtop,
        10 => DestAtop,
        11 => Xor,
        12 => Plus,
        13 => PlusLighter,
        _ => SrcOver,
    }
}

#[cfg(feature = "blitz")]
fn image_sampler() -> peniko::ImageSampler {
    peniko::ImageSampler {
        x_extend: peniko::Extend::Repeat,
        y_extend: peniko::Extend::Repeat,
        quality: peniko::ImageQuality::Medium,
        alpha: 1.0,
    }
}

#[cfg(feature = "blitz")]
fn decoded_gradient(g: &crate::paint::scene_decode::DecodedGradient) -> peniko::Gradient {
    use crate::paint::scene_decode::DecodedGradientKind;
    use peniko::color::HueDirection;
    use peniko::{
        Extend, Gradient, GradientKind, InterpolationAlphaSpace, LinearGradientPosition,
        RadialGradientPosition, SweepGradientPosition,
    };
    let kind = match g.kind {
        DecodedGradientKind::Linear { start, end } => {
            GradientKind::Linear(LinearGradientPosition {
                start: kurbo::Point::new(f64::from(start.0), f64::from(start.1)),
                end: kurbo::Point::new(f64::from(end.0), f64::from(end.1)),
            })
        }
        DecodedGradientKind::Radial {
            start_center,
            start_radius,
            end_center,
            end_radius,
        } => GradientKind::Radial(RadialGradientPosition {
            start_center: kurbo::Point::new(f64::from(start_center.0), f64::from(start_center.1)),
            start_radius,
            end_center: kurbo::Point::new(f64::from(end_center.0), f64::from(end_center.1)),
            end_radius,
        }),
        DecodedGradientKind::Sweep {
            center,
            start_angle,
            end_angle,
        } => GradientKind::Sweep(SweepGradientPosition {
            center: kurbo::Point::new(f64::from(center.0), f64::from(center.1)),
            start_angle,
            end_angle,
        }),
    };
    let extend = match g.extend {
        1 => Extend::Repeat,
        2 => Extend::Reflect,
        _ => Extend::Pad,
    };
    let hue_direction = match g.hue_direction {
        1 => HueDirection::Longer,
        2 => HueDirection::Increasing,
        3 => HueDirection::Decreasing,
        _ => HueDirection::Shorter,
    };
    let interpolation_alpha_space = match g.interpolation_alpha_space {
        1 => InterpolationAlphaSpace::Unpremultiplied,
        _ => InterpolationAlphaSpace::Premultiplied,
    };
    let mut gradient = Gradient {
        kind,
        extend,
        interpolation_cs: color_space_tag(g.interpolation_cs),
        hue_direction,
        interpolation_alpha_space,
        stops: Default::default(),
    };
    gradient.stops.0.reserve(g.stops.len());
    for stop in g.stops.iter() {
        gradient.stops.0.push(peniko::ColorStop {
            offset: stop.offset,
            color: peniko::color::DynamicColor {
                cs: color_space_tag(stop.cs),
                flags: peniko::color::Flags::default(),
                components: stop.components,
            },
        });
    }
    gradient
}

#[cfg(feature = "blitz")]
fn color_space_tag(v: u8) -> peniko::color::ColorSpaceTag {
    use peniko::color::ColorSpaceTag;
    match v {
        1 => ColorSpaceTag::LinearSrgb,
        2 => ColorSpaceTag::Lab,
        3 => ColorSpaceTag::Lch,
        4 => ColorSpaceTag::Hsl,
        5 => ColorSpaceTag::Hwb,
        6 => ColorSpaceTag::Oklab,
        7 => ColorSpaceTag::Oklch,
        8 => ColorSpaceTag::DisplayP3,
        9 => ColorSpaceTag::A98Rgb,
        10 => ColorSpaceTag::ProphotoRgb,
        11 => ColorSpaceTag::Rec2020,
        12 => ColorSpaceTag::AcesCg,
        13 => ColorSpaceTag::XyzD50,
        14 => ColorSpaceTag::XyzD65,
        15 => ColorSpaceTag::Aces2065_1,
        _ => ColorSpaceTag::Srgb,
    }
}

#[cfg(feature = "blitz")]
fn build_filter(
    effects: &[crate::paint::scene_decode::DecodedFilterEffect],
    bounds: kurbo::Rect,
) -> Option<anyrender::Filter> {
    use crate::paint::scene_decode::DecodedFilterEffect;
    use anyrender::filters::{EdgeMode, FilterEffect};
    if effects.is_empty() {
        return None;
    }
    let decode_edge = |mode: u8| -> EdgeMode {
        match mode {
            1 => EdgeMode::Wrap,
            2 => EdgeMode::Mirror,
            3 => EdgeMode::None,
            _ => EdgeMode::Duplicate,
        }
    };
    Some(anyrender::Filter::linear_list(
        effects.iter().map(|effect| match *effect {
            DecodedFilterEffect::GaussianBlur {
                std_deviation,
                edge_mode,
            } => {
                let mut e = FilterEffect::blur(std_deviation);
                if let FilterEffect::GaussianBlur(ref mut b) = e {
                    b.edge_mode = decode_edge(edge_mode);
                }
                e
            }
            DecodedFilterEffect::ColorMatrix { matrix } => {
                let mut e = FilterEffect::opacity(1.0);
                if let FilterEffect::ColorMatrix(ref mut cm) = e {
                    cm.0 = matrix;
                }
                e
            }
            DecodedFilterEffect::DropShadow {
                dx,
                dy,
                std_deviation,
                rgba,
                edge_mode,
            } => {
                let color = peniko::Color::from_rgba8(
                    (rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                );
                let mut e = FilterEffect::drop_shadow(dx, dy, std_deviation, color);
                if let FilterEffect::DropShadow(ref mut s) = e {
                    s.edge_mode = decode_edge(edge_mode);
                }
                e
            }
        }),
        bounds,
    ))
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
    let resolved_base = match url::Url::parse(base_url) {
        Ok(u) if !u.cannot_be_a_base() => base_url.to_string(),
        _ => "https://kitesurf.local/".to_string(),
    };

    // The HTML comes from a page DOM whose scripts ran, so its <noscript> content is text
    // and must stay inert when it is parsed again here.
    let mut document = crate::parse_html_document(html, &resolved_base, true, width, height, false);

    document.handle_messages();
    #[cfg(test)]
    let _cascade_guard = crate::STYLE_CASCADE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    layout_and_paint(&mut document, width, height, format, quality)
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

pub(crate) fn encode_jpeg(
    buffer: &mut [u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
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

pub(crate) fn encode_jpeg_rgba(
    buffer: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, String> {
    use jpeg_encoder::{ColorType, Encoder};
    let (sampling, mcu, cap_divisor) = jpeg_sampling(quality);
    let init_cap = ((width as usize * height as usize) / cap_divisor).max(8192);
    let mut out = Vec::with_capacity(init_cap);
    let mut encoder = Encoder::new(&mut out, quality);
    encoder.set_sampling_factor(sampling);
    encoder.set_restart_interval(width.div_ceil(mcu) as u16);
    encoder
        .encode(buffer, width as u16, height as u16, ColorType::Rgba)
        .map_err(|e| format!("jpeg encode: {:?}", e))?;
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
        let hashes = row_hashes(buffer, width, quality);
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
        let stride = width as usize * RGBA_BYTES_PER_PIXEL;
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
            let (py0, py1) = (r0 * mcu, (r * mcu).min(height as usize));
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
            self.hashes = row_hashes(buffer, self.width, self.quality);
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
        let mcu = jpeg_sampling(self.quality).1;
        let r0 = (y0 / mcu) as usize;
        let r1 = (y1.min(self.height).div_ceil(mcu) as usize).min(self.rows.len());
        if r0 >= r1 {
            return Ok(self.jpeg.clone());
        }
        let stride = self.width as usize * RGBA_BYTES_PER_PIXEL;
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
fn row_hashes(buffer: &[u8], width: u32, quality: u8) -> Vec<u64> {
    use std::hash::BuildHasher;
    let row_bytes = width as usize * RGBA_BYTES_PER_PIXEL * jpeg_sampling(quality).1 as usize;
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
        for (pixel, px) in block
            .as_chunks_mut::<RGBA_BYTES_PER_PIXEL>()
            .0
            .iter_mut()
            .enumerate()
        {
            if px[3] == 255 {
                continue;
            }
            if backup.len().saturating_add(JPEG_ALPHA_BACKUP_RECORD_BYTES) > buffer_len {
                sparse = false;
                break;
            }
            let byte_offset = processed + pixel * RGBA_BYTES_PER_PIXEL;
            backup.extend_from_slice(&(byte_offset as u32).to_le_bytes());
            backup.extend_from_slice(&px[..3]);
            composite_rgba_pixel_over_white(px);
        }
        if !sparse {
            break;
        }
        processed += RGBA_SCAN_BLOCK_BYTES;
    }
    if sparse {
        for (pixel, px) in remainder
            .as_chunks_mut::<RGBA_BYTES_PER_PIXEL>()
            .0
            .iter_mut()
            .enumerate()
        {
            if px[3] == 255 {
                continue;
            }
            if backup.len().saturating_add(JPEG_ALPHA_BACKUP_RECORD_BYTES) > buffer_len {
                sparse = false;
                break;
            }
            let byte_offset = processed + pixel * RGBA_BYTES_PER_PIXEL;
            backup.extend_from_slice(&(byte_offset as u32).to_le_bytes());
            backup.extend_from_slice(&px[..3]);
            composite_rgba_pixel_over_white(px);
        }
    }

    if !sparse {
        restore_alpha_backup(buffer, backup);
        backup.clear();
    }
    sparse
}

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
    use super::{encode_jpeg, encode_jpeg_retained, encode_jpeg_rgba, JpegRowCache, RetainedJpegInput};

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
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wave_paint::PaintSink` adapter onto the KSC0 `RecordingScene`.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::f64::consts::SQRT_2;
use std::rc::Rc;
use std::sync::Arc;

use anyrender::{
    AntiAliasing, BoxShadowKind, Glyph as AnyGlyph, GlyphPixelSnap, MaskMode, PaintRef,
    PaintScene as _, ScenePart,
};
use kurbo::{Affine, BezPath, Rect, Shape as _, Stroke, Vec2};
use peniko::{
    color::ColorSpaceTag, BlendMode, Blob, Brush, BrushRef, Color, Compose, Extend, Fill, FontData,
    Gradient, ImageAlphaType, ImageBrush, ImageData, ImageFormat, Mix,
};
use rustc_hash::FxHashMap;
use wave_dom::NodeId;
use wave_layout::box_tree::PseudoSource;
use wave_layout::geometry::PhysicalRect;
use wave_layout::style_extract::{extract_box_style, FontFamilyEntry};
use wave_layout::BoxId;
use wave_paint::borders_shadows::{build_contour_path_elliptical, CornerRadius, CornerShape};
use wave_paint::effects_replaced::{self, MaskCompositeKind, MaskModeKind, MaskPaintSink, MaskSpec};
use wave_paint::{
    BlendModeKind, BoxShadowParams, CanvasResource, ClipShape, FilterOp, GlyphRunStyle,
    GradientSpace, GradientStop, ImageResource, PaintGlyph, PaintGlyphRun, PaintPartKind,
    PaintResourceProvider, PaintSink, ReplacedResource, Rgba8, SvgResource,
};
use wave_text::fonts::{FontFamilyRef, FontId, FontStyle, GenericFamily};
use wave_text::shape::{ShapeRunOptions, ShapeRunParams, ShapedBuffer, Shaper};

use crate::paint::scene_record::{
    mix64, remember_blob_hash, GlyphFields, RecordingScene, ENGINE_KEY_MARKER,
};

impl GlyphFields for PaintGlyph {
    fn id(self) -> u32 {
        self.glyph_id
    }
    fn x(self) -> f32 {
        self.x
    }
    fn y(self) -> f32 {
        self.y
    }
}
use crate::paint::canvas::raster_hash;
use crate::paint::screenshot::{rasterize_recording, RenderSize};
use crate::svg_snapshot::{decode_svg_raster, image_transform};
use crate::wave_doc::{CoreImageData, WaveDoc};

const LAYER_CLIP_BOUND: f64 = 1.0e5;
/// A backdrop filter blurs what is around its box, so what is this close to a frame can still show
/// in it.
const FRAME_MARGIN: f64 = 64.0;
const DEFAULT_FORM_FONT_SIZE: f32 = 16.0;
const MAX_PATTERN_DEPTH: usize = 16;
const MAX_PATTERN_TILES: usize = 4096;
const ISOLATION_ALPHA: f32 = 1.0 - f32::EPSILON;
const SYNTHETIC_OBLIQUE_SKEW: f64 = 0.249_328_052_466_949_5;

enum ResolvedClip {
    Rect(Rect),
    Rounded(RoundedShape),
    Path(BezPath, Fill),
}

/// A rounded rect whose contour is built only when the scene has not recorded an equal one.
struct RoundedShape {
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    name: u64,
}

impl RoundedShape {
    fn new(rect: PhysicalRect, radii: [CornerRadius; 4]) -> Self {
        let mut name = 0x9e37_79b9_7f4a_7c15u64;
        for value in [rect.x, rect.y, rect.width, rect.height] {
            name = mix64(name ^ u64::from(value.to_bits()), 0);
        }
        for corner in radii {
            name = mix64(name ^ u64::from(corner.rx.to_bits()), corner.ry.to_bits());
        }
        Self { rect, radii, name }
    }

    fn path(&self, scene: &mut RecordingScene, fold: bool) -> BezPath {
        if scene.name_next_path(self.name, fold) {
            BezPath::new()
        } else {
            build_contour_path_elliptical(self.rect, self.radii, CornerShape::Round)
        }
    }
}

impl ResolvedClip {
    fn from_clip(clip: ClipShape) -> Self {
        match clip {
            ClipShape::Rect(rect) => Self::Rect(to_kurbo_rect(rect)),
            ClipShape::RoundedRect { rect, radii } => {
                Self::Rounded(RoundedShape::new(rect, radii.map(CornerRadius::circular)))
            }
            ClipShape::RoundedRectElliptical { rect, radii } => {
                Self::Rounded(RoundedShape::new(rect, radii))
            }
            ClipShape::Path(path) => Self::Path(path, Fill::NonZero),
            ClipShape::EvenOddPath(path) => Self::Path(path, Fill::EvenOdd),
        }
    }

    fn unbounded() -> Self {
        Self::Rect(unbounded_rect())
    }
}

fn unbounded_rect() -> Rect {
    Rect::new(
        -LAYER_CLIP_BOUND,
        -LAYER_CLIP_BOUND,
        LAYER_CLIP_BOUND,
        LAYER_CLIP_BOUND,
    )
}

fn intersect_bounds(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x0.max(b.x0), a.y0.max(b.y0));
    let (x1, y1) = (a.x1.min(b.x1), a.y1.min(b.y1));
    if x0 <= x1 && y0 <= y1 {
        Rect::new(x0, y0, x1, y1)
    } else {
        Rect::new(0.0, 0.0, 0.0, 0.0)
    }
}

fn font_family_refs(entries: &[FontFamilyEntry]) -> Vec<FontFamilyRef<'_>> {
    entries
        .iter()
        .map(|family| match family {
            FontFamilyEntry::Named(name) => FontFamilyRef::Named(name.as_ref()),
            FontFamilyEntry::Generic(generic) => FontFamilyRef::Generic(*generic),
        })
        .collect()
}

/// Host resource callbacks backed by a [`WaveDoc`].
pub(crate) struct WaveResourceProvider<'a> {
    pub doc: &'a WaveDoc,
}

impl PaintResourceProvider for WaveResourceProvider<'_> {
    fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
        if let Some(image) = self.doc.canvas_images.get(&node) {
            return Some(ReplacedResource::Canvas(CanvasResource {
                image_hash: image.hash,
            }));
        }
        if let Some(image) = self.doc.iframe_images.get(&node) {
            return Some(ReplacedResource::Iframe {
                image_hash: image.hash,
            });
        }
        match self.doc.images.get(&node) {
            Some(CoreImageData::Raster {
                hash,
                natural_width,
                natural_height,
                ..
            }) => Some(ReplacedResource::Image(ImageResource {
                image_hash: *hash,
                natural_width: *natural_width as f32,
                natural_height: *natural_height as f32,
                object_fit: None,
            })),
            Some(CoreImageData::Svg {
                tree,
                width,
                height,
                ..
            }) => Some(ReplacedResource::Svg(SvgResource {
                commands: Vec::new(),
                natural_width: if *width > 0.0 {
                    *width
                } else {
                    tree.size().width()
                },
                natural_height: if *height > 0.0 {
                    *height
                } else {
                    tree.size().height()
                },
            })),
            None => None,
        }
    }

    fn background_image(&self, _node: NodeId, url: &str) -> Option<(u64, f32, f32)> {
        background_image_entry(self.doc, url)
    }

    fn content_image(&self, box_id: BoxId) -> Option<(u64, f32, f32)> {
        let url = self.doc.layout.boxes().content_image_url(box_id)?;
        background_image_entry(self.doc, url)
    }

    fn synthetic_oblique(
        &self,
        families: &[FontFamilyEntry],
        weight: f32,
        style: FontStyle,
        stretch: f32,
    ) -> bool {
        let families = font_family_refs(families);
        self.doc
            .text
            .fonts
            .resolve_ordered_detailed(&families, weight, style, stretch, None)
            .is_some_and(|resolved| resolved.synthetic_oblique)
    }

    fn rounded_font_metrics(&self, font_id: u32, font_size_px: f32) -> Option<(f32, f32)> {
        let id = FontId::from_index(font_id)?;
        let mut metrics = self
            .doc
            .text
            .fonts
            .metrics(id, font_size_px)
            .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size_px));
        metrics.ascent = metrics.ascent.round();
        metrics.descent = metrics.descent.round();
        Some((metrics.ascent, metrics.descent))
    }

    fn font_ink_bounds(&self, font_id: u32, font_size_px: f32) -> Option<[f32; 4]> {
        let id = FontId::from_index(font_id)?;
        face_ink_bounds(self.doc, id, font_size_px)
    }

    fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> {
        self.doc.layout.boxes().generating_pseudo(box_id)
    }

    fn pseudo_box(&self, box_id: BoxId) -> Option<PseudoSource> {
        self.doc.layout.boxes().pseudo_box(box_id)
    }
}

fn background_image_entry(doc: &WaveDoc, url: &str) -> Option<(u64, f32, f32)> {
    match doc.image_cache.get(url)? {
        CoreImageData::Raster {
            hash,
            natural_width,
            natural_height,
            ..
        } => Some((*hash, *natural_width as f32, *natural_height as f32)),
        CoreImageData::Svg {
            hash,
            natural_width,
            natural_height,
            aspect_ratio,
            ..
        } => {
            let (width, height) =
                svg_background_intrinsic(*natural_width, *natural_height, *aspect_ratio);
            Some((*hash, width, height))
        }
    }
}

/// The face's own glyph box at `font_size_px` and one em around it, relative to a glyph origin
/// with y up. Bold and variable outlines pass the box, and a bitmap font can leave it empty.
#[cold]
#[inline(never)]
fn face_ink_bounds(doc: &WaveDoc, font_id: FontId, font_size_px: f32) -> Option<[f32; 4]> {
    use skrifa::raw::{FontRef, TableProvider};
    let (blob, face_index) = doc.text.fonts.font_blob(font_id)?;
    let font = FontRef::from_index(blob.data(), face_index).ok()?;
    let head = font.head().ok()?;
    let upem = f32::from(head.units_per_em());
    if upem <= 0.0 || !font_size_px.is_finite() {
        return None;
    }
    let scale = font_size_px / upem;
    let em = font_size_px.abs();
    Some([
        f32::from(head.x_min()) * scale - em,
        f32::from(head.y_min()) * scale - em,
        f32::from(head.x_max()) * scale + em,
        f32::from(head.y_max()) * scale + em,
    ])
}

fn resolve_form_font(doc: &WaveDoc, node: Option<NodeId>, sample: Option<char>) -> Option<FontId> {
    if let Some(node_id) = node {
        let resolved = doc
            .dom
            .with_computed_style(node_id, |cv| {
                let box_style = extract_box_style(cv);
                let mut families = font_family_refs(&box_style.font_families);
                if !families
                    .iter()
                    .any(|family| matches!(family, FontFamilyRef::Generic(_)))
                {
                    families.push(FontFamilyRef::Generic(box_style.generic_family));
                }
                doc.text
                    .fonts
                    .resolve_ordered_detailed(
                        &families,
                        box_style.font_weight,
                        box_style.font_style,
                        box_style.font_stretch(),
                        sample,
                    )
                    .map(|face| face.id)
            })
            .flatten();
        if resolved.is_some() {
            return resolved;
        }
    }
    doc.text.fonts.resolve(
        &[],
        GenericFamily::SansSerif,
        400.0,
        FontStyle::Normal,
        sample,
    )
}

struct ActivePart {
    node: Option<NodeId>,
    scene_part_emitted: bool,
    mask: Option<Rc<MaskSpec>>,
}

/// The image that a hash stands for.
/// Backgrounds only name their image by that, and once more for each tile.
#[derive(Clone)]
enum HashedImage<'a> {
    Raster(u32, u32, &'a Arc<Vec<u8>>),
    Generated(u32, u32, Arc<Vec<u8>>),
    Svg(&'a CoreImageData),
}

#[cfg(test)]
thread_local! {
    pub(crate) static SVG_PATHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static IMAGE_SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A path of an SVG with its coordinates scaled up for the scene. `name` is the same for equal
/// ones, which the scene copies, so most are never converted.
struct SvgShape<'a> {
    path: &'a usvg::tiny_skia_path::Path,
    scale: f64,
    name: u64,
    bez: OnceCell<BezPath>,
}

impl<'a> SvgShape<'a> {
    fn new(path: &'a usvg::tiny_skia_path::Path, scale: f64) -> Self {
        let points = path.points().iter();
        let points = points.map(|p| u64::from(p.x.to_bits()) << 32 | u64::from(p.y.to_bits()));
        let verbs = path.verbs().iter().map(|&verb| verb as u64);
        let words = points.chain(verbs).chain([scale.to_bits()]);
        Self {
            path,
            scale,
            name: words.fold(path.len() as u64 + 1, |hash, word| mix64(hash ^ word, 0)),
            bez: OnceCell::new(),
        }
    }

    fn bez(&self) -> &BezPath {
        self.bez.get_or_init(|| {
            #[cfg(test)]
            SVG_PATHS.set(SVG_PATHS.get() + 1);
            let mut bez = usvg_path_to_bez(self.path);
            bez.apply_affine(Affine::scale(self.scale));
            bez
        })
    }

    /// What to give to the next fill or stroke of `scene`, which is nothing if it has an equal
    /// path already.
    fn for_scene(&self, scene: &mut RecordingScene, is_fill: bool) -> Cow<'_, BezPath> {
        match scene.name_next_path(self.name, is_fill) {
            true => Cow::Owned(BezPath::new()),
            false => Cow::Borrowed(self.bez()),
        }
    }
}

/// Bridges `wave_paint` sink calls onto `RecordingScene` ops.
pub(crate) struct WaveRecordingSink<'a> {
    scene: &'a mut RecordingScene,
    doc: &'a WaveDoc,
    /// How many `srcdoc` frames of this sink are inside each other.
    srcdoc_depth: u8,
    transforms: smallvec::SmallVec<[Affine; 8]>,
    pending_layer_filter: Option<Arc<anyrender::Filter>>,
    part_stack: Vec<ActivePart>,
    /// Nearest masked ancestor's mask per node, valid while this sink records one frame.
    part_masks: FxHashMap<NodeId, Option<Rc<MaskSpec>>>,
    /// The last node asked for its mask and its answer, so its parts skip the map.
    last_part_mask: Option<(NodeId, Option<Rc<MaskSpec>>)>,
    mask_layer_depth: u32,
    pseudo_depth: u32,
    shaper: Shaper,
    shaped: ShapedBuffer,
    form_glyphs: Vec<PaintGlyph>,
    text_hint: String,
    text_hint_active: bool,
    text_ranges: Vec<std::ops::Range<usize>>,
    glyph_run_style: Option<GlyphRunStyle>,
    gradient_space: ColorSpaceTag,
    pattern_stack: Vec<usize>,
    images_by_hash: FxHashMap<u64, Option<HashedImage<'a>>>,
    /// The part of the scene that shows. Large SVGs are often only partly in it.
    /// It is `None` if that is not known.
    frame: Option<Rect>,
    /// Device-space bounds of the open clip layers, intersected down the chain.
    clip_bounds: Vec<Rect>,
    is_page_part: bool,
    /// How deep in the scene each open layer with a filter is. These can move what is drawn into
    /// the frame.
    filter_depths: Vec<u32>,
    font_bounds: FxHashMap<(u32, u32), Option<[f32; 4]>>,
    /// The last four glyph run fonts and weights with their normalized coordinates. The font
    /// registry is fixed while a sink records, so the same pair always yields the same
    /// coordinates. No font index or finite weight bits reach `u32::MAX`.
    coords_cache: [CoordsEntry; COORDS_CACHE_ENTRIES],
    coords_next: usize,
    /// Resolved text fill colours per part node: (text colour, -webkit-text-fill-color).
    glyph_colors: FxHashMap<NodeId, (Rgba8, Rgba8)>,
}

const COORDS_CACHE_ENTRIES: usize = 4;

struct CoordsEntry {
    font: u32,
    weight: u32,
    coords: smallvec::SmallVec<[i16; 8]>,
}

impl<'a> WaveRecordingSink<'a> {
    /// Create a sink recording into `scene` with resources from `doc`.
    pub(crate) fn new(scene: &'a mut RecordingScene, doc: &'a WaveDoc) -> Self {
        Self {
            scene,
            doc,
            srcdoc_depth: 0,
            transforms: smallvec::SmallVec::from_slice(&[Affine::IDENTITY]),
            pending_layer_filter: None,
            part_stack: Vec::new(),
            part_masks: FxHashMap::default(),
            last_part_mask: None,
            mask_layer_depth: 0,
            pseudo_depth: 0,
            shaper: Shaper::new(),
            shaped: ShapedBuffer::default(),
            form_glyphs: Vec::new(),
            text_hint: String::new(),
            text_hint_active: false,
            text_ranges: Vec::new(),
            glyph_run_style: None,
            gradient_space: ColorSpaceTag::Srgb,
            pattern_stack: Vec::new(),
            images_by_hash: FxHashMap::default(),
            frame: None,
            clip_bounds: Vec::new(),
            is_page_part: false,
            filter_depths: Vec::new(),
            font_bounds: FxHashMap::default(),
            coords_cache: std::array::from_fn(|_| CoordsEntry {
                font: u32::MAX,
                weight: u32::MAX,
                coords: smallvec::SmallVec::new(),
            }),
            coords_next: 0,
            glyph_colors: FxHashMap::default(),
        }
    }

    /// Create a sink for the part of the viewport in `clip`, which starts at the origin of the
    /// scene.
    pub(crate) fn for_frame(
        scene: &'a mut RecordingScene,
        doc: &'a WaveDoc,
        clip: PhysicalRect,
    ) -> Self {
        let mut sink = Self::new(scene, doc);
        if clip.x != 0.0 || clip.y != 0.0 {
            let origin = (-f64::from(clip.x), -f64::from(clip.y));
            sink.transforms = smallvec::SmallVec::from_slice(&[Affine::translate(origin)]);
        }
        let frame = Rect::new(0.0, 0.0, f64::from(clip.width), f64::from(clip.height));
        sink.frame = Some(frame.inflate(FRAME_MARGIN, FRAME_MARGIN));
        sink
    }

    /// Create a sink for the part of the viewport in `clip`, which keeps its place in the scene. It
    /// is smaller by half a layout unit, so that lines which only touch the part stay out of it.
    pub(crate) fn for_page_part(
        scene: &'a mut RecordingScene,
        doc: &'a WaveDoc,
        clip: PhysicalRect,
    ) -> Self {
        let mut sink = Self::new(scene, doc);
        let (left, top) = (f64::from(clip.x), f64::from(clip.y));
        let (right, bottom) = (left + f64::from(clip.width), top + f64::from(clip.height));
        sink.frame = Some(Rect::new(left, top, right, bottom).inset(-1.0 / 128.0));
        sink.is_page_part = true;
        sink
    }

    /// Whether nothing with these bounds shows in the frame.
    /// Whole boxes were left out before, but not the parts of a picture.
    fn is_outside(&self, bounds: Rect, transform: Affine) -> bool {
        if !self.filter_depths.is_empty() {
            return false;
        }
        let bounds = transform.transform_rect_bbox(bounds);
        let clip = self.clip_bounds.last().copied();
        if clip.is_some_and(|clip| !clip.overlaps(bounds)) {
            return true;
        }
        let Some(frame) = self.frame else {
            return false;
        };
        !frame.overlaps(bounds)
    }

    fn image_by_hash(&mut self, hash: u64) -> Option<HashedImage<'a>> {
        let doc = self.doc;
        let search = || {
            #[cfg(test)]
            IMAGE_SEARCHES.set(IMAGE_SEARCHES.get() + 1);
            let raster = find_raster_by_hash(doc, hash);
            let raster =
                raster.map(|(width, height, rgba)| HashedImage::Raster(width, height, rgba));
            raster.or_else(|| find_svg_by_hash(doc, hash).map(HashedImage::Svg))
        };
        self.images_by_hash
            .entry(hash)
            .or_insert_with(search)
            .clone()
    }

    /// Rasterize `tile` into straight RGBA by painting it into a fresh scene.
    fn rasterize_tile(
        &mut self,
        tile: PhysicalRect,
        paint: impl FnOnce(&mut Self),
    ) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        let [a, b, c, d, ..] = self.current_transform().as_coeffs();
        let pixels = |size: f32, scale: f64| (f64::from(size) * scale).ceil().max(1.0) as u32;
        let width = pixels(tile.width, a.hypot(b));
        let height = pixels(tile.height, c.hypot(d));
        let size = RenderSize::new(width, height).ok()?;
        let saved_scene = std::mem::replace(self.scene, RecordingScene::for_replay());
        let saved_transforms = std::mem::take(&mut self.transforms);
        let saved_clips = std::mem::take(&mut self.clip_bounds);
        let saved_frame = self.frame.take();
        // The picture has whole pixels, so a tile with a fraction is stretched to fill them.
        let scale_x = f64::from(width) / f64::from(tile.width);
        let scale_y = f64::from(height) / f64::from(tile.height);
        self.transforms.push(
            Affine::scale_non_uniform(scale_x, scale_y)
                * Affine::translate((-f64::from(tile.x), -f64::from(tile.y))),
        );
        self.scene.set_viewport(width, height, 0, 0);
        paint(self);
        let tile_scene = std::mem::replace(self.scene, saved_scene);
        self.transforms = saved_transforms;
        self.clip_bounds = saved_clips;
        self.frame = saved_frame;
        let mut pixels = rasterize_recording(tile_scene, size).ok()?;
        unpremultiply_rgba(&mut pixels);
        Some((width, height, Arc::new(pixels)))
    }

    /// Rasterize the SVG at the size of `tile` once, and return the hash its pixels go by.
    fn rasterize_svg_tile(&mut self, tile: PhysicalRect, image_hash: u64) -> Option<u64> {
        let coeffs = self.current_transform().as_coeffs().map(f64::to_bits);
        let mut hash = mix64(image_hash, tile.width.to_bits());
        hash = mix64(hash, tile.height.to_bits());
        for bits in &coeffs[..4] {
            hash = mix64(mix64(hash, *bits as u32), (bits >> 32) as u32);
        }
        if self.images_by_hash.contains_key(&hash) {
            return Some(hash);
        }
        let Some(HashedImage::Svg(image)) = self.image_by_hash(image_hash) else {
            return None;
        };
        let (width, height, rgba) =
            self.rasterize_tile(tile, |sink| sink.paint_image_data(tile, image))?;
        self.images_by_hash
            .insert(hash, Some(HashedImage::Generated(width, height, rgba)));
        Some(hash)
    }

    fn current_transform(&self) -> Affine {
        self.transforms.last().copied().unwrap_or(Affine::IDENTITY)
    }

    fn part_mask_for(&mut self, node: NodeId) -> Option<Rc<MaskSpec>> {
        match &self.last_part_mask {
            Some((last_node, last_mask)) if *last_node == node => return last_mask.clone(),
            _ => {}
        }
        let mask = self.lookup_part_mask(node);
        self.last_part_mask = Some((node, mask.clone()));
        mask
    }

    /// The mask of `node` or its nearest masked ancestor. One walk caches every node it passes.
    fn lookup_part_mask(&mut self, node: NodeId) -> Option<Rc<MaskSpec>> {
        let doc = self.doc;
        let mut current = Some(node);
        let mut visited: smallvec::SmallVec<[NodeId; 8]> = smallvec::SmallVec::new();
        let mut found = None;
        while let Some(id) = current {
            if let Some(cached) = self.part_masks.get(&id) {
                found = cached.clone();
                break;
            }
            visited.push(id);
            let has_mask = doc
                .dom
                .with_computed_style(id, effects_replaced::has_mask_image)
                .unwrap_or(false);
            if has_mask {
                found = self.compute_part_mask(id).map(Rc::new);
                break;
            }
            current = doc.links(id).and_then(|links| links.parent);
        }
        for id in visited {
            self.part_masks.insert(id, found.clone());
        }
        found
    }

    /// The mask of one masked ancestor, the same for every descendant part that asks for it.
    #[inline(never)]
    fn compute_part_mask(&self, masked: NodeId) -> Option<MaskSpec> {
        let doc = self.doc;
        let view = doc.layout.view();
        let border_rect = view
            .bounding_client_rect(masked, doc.layout.scroll())?
            .pixel_snapped();
        let piece = view.first_piece(masked)?;
        let edges = view.edges(piece)?;
        let border = edges.border;
        let padding = edges.padding;
        let padding_rect = PhysicalRect {
            x: border_rect.x + border.left,
            y: border_rect.y + border.top,
            width: (border_rect.width - border.left - border.right).max(0.0),
            height: (border_rect.height - border.top - border.bottom).max(0.0),
        };
        let content_rect = PhysicalRect {
            x: padding_rect.x + padding.left,
            y: padding_rect.y + padding.top,
            width: (padding_rect.width - padding.left - padding.right).max(0.0),
            height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
        };
        let provider = WaveResourceProvider { doc };
        doc.dom
            .with_computed_style(masked, |cv| {
                let radii = wave_paint::style_extract::border_radii(cv, border_rect);
                effects_replaced::extract_mask_spec(
                    cv,
                    Some(masked),
                    border_rect,
                    padding_rect,
                    content_rect,
                    radii,
                    border,
                    padding,
                    Some(&provider as &dyn PaintResourceProvider),
                )
            })
            .flatten()
    }

    fn push_active_part(
        &mut self,
        node: Option<NodeId>,
        scene_part_emitted: bool,
        mask: Option<Rc<MaskSpec>>,
    ) {
        if let Some(spec) = &mask {
            self.push_part_mask_layer(spec);
        }
        if node.is_none() {
            self.pseudo_depth += 1;
        }
        self.part_stack.push(ActivePart {
            node,
            scene_part_emitted,
            mask,
        });
    }

    #[cold]
    #[inline(never)]
    fn push_part_mask_layer(&mut self, spec: &Rc<MaskSpec>) {
        self.push_scene_layer(
            BlendModeKind::Normal,
            ISOLATION_ALPHA,
            Some(spec.clip.clone()),
            None,
            None,
        );
    }

    /// Whether a pseudo-element is being drawn. A first letter names its text node as a part,
    /// but its fill is resolved and the mask of its element is already applied.
    fn is_in_pseudo(&self) -> bool {
        self.pseudo_depth > 0
    }

    fn glyph_fill_color_at(&mut self, id: NodeId, fallback: Rgba8) -> Option<Rgba8> {
        let doc = self.doc;
        let cached = self.glyph_colors.get(&id).copied();
        let (normal, resolved) = match cached {
            Some(colors) => colors,
            None => {
                let colors = doc.dom.with_computed_style(id, |cv| {
                    let text = cv.get_inherited_text();
                    let normal = wave_paint::style_extract::absolute_to_rgba8(&text.color);
                    let resolved = wave_paint::style_extract::resolve_color(
                        &text._webkit_text_fill_color,
                        &text.color,
                    );
                    (normal, resolved)
                })?;
                self.glyph_colors.insert(id, colors);
                colors
            }
        };
        // A caller-chosen colour (placeholder, shadow, mask) keeps its RGB.
        if fallback.0[..3] != normal.0[..3] {
            return Some(fallback);
        }
        Some(apply_fallback_alpha(fallback, normal, resolved))
    }

    fn glyph_fill_color(&mut self, fallback: Rgba8) -> Rgba8 {
        if self.mask_layer_depth > 0 || self.is_in_pseudo() {
            return fallback;
        }
        let Some(node) = self.part_stack.last().and_then(|part| part.node) else {
            return fallback;
        };
        if let Some(color) = self.glyph_fill_color_at(node, fallback) {
            return color;
        }
        self.glyph_fill_color_ancestor(node, fallback)
    }

    /// Only a part whose own node has no computed style walks up the tree.
    #[cold]
    #[inline(never)]
    fn glyph_fill_color_ancestor(&mut self, node: NodeId, fallback: Rgba8) -> Rgba8 {
        let doc = self.doc;
        let mut current = doc.links(node).and_then(|links| links.parent);
        while let Some(id) = current {
            if let Some(color) = self.glyph_fill_color_at(id, fallback) {
                return color;
            }
            current = doc.links(id).and_then(|links| links.parent);
        }
        fallback
    }

    fn push_clip_shape(&mut self, clip: ClipShape) {
        self.push_clip_bounds(&clip);
        let transform = self.current_transform();
        match ResolvedClip::from_clip(clip) {
            ResolvedClip::Rect(rect) => {
                self.scene.push_clip_layer(Fill::NonZero, transform, &rect);
            }
            ResolvedClip::Rounded(shape) => {
                let path = shape.path(self.scene, true);
                self.scene.push_clip_layer(Fill::NonZero, transform, &path);
            }
            ResolvedClip::Path(path, fill) => {
                self.scene.push_clip_layer(fill, transform, &path);
            }
        }
    }

    fn push_clip_bounds(&mut self, clip: &ClipShape) {
        let rect = match clip {
            ClipShape::Rect(rect)
            | ClipShape::RoundedRect { rect, .. }
            | ClipShape::RoundedRectElliptical { rect, .. } => to_kurbo_rect(*rect),
            ClipShape::Path(path) | ClipShape::EvenOddPath(path) => path.bounding_box(),
        };
        let bounds = self
            .current_transform()
            .transform_rect_bbox(rect.inflate(1.0, 1.0));
        let finite = bounds.x0.is_finite()
            && bounds.y0.is_finite()
            && bounds.x1.is_finite()
            && bounds.y1.is_finite();
        let bounds = if finite { bounds } else { unbounded_rect() };
        let bounds = self
            .clip_bounds
            .last()
            .map_or(bounds, |parent| intersect_bounds(*parent, bounds));
        self.clip_bounds.push(bounds);
    }

    fn push_scene_layer(
        &mut self,
        blend: BlendModeKind,
        alpha: f32,
        clip: Option<ClipShape>,
        filter: Option<Arc<anyrender::Filter>>,
        backdrop: Option<Arc<anyrender::Filter>>,
    ) {
        let transform = self.current_transform();
        let resolved = clip.map_or_else(ResolvedClip::unbounded, ResolvedClip::from_clip);
        let blend = blend_mode(blend);
        let alpha = alpha.clamp(0.0, 1.0);
        match resolved {
            ResolvedClip::Rect(rect) => {
                self.scene.push_layer(
                    Fill::NonZero,
                    blend,
                    alpha,
                    transform,
                    &rect,
                    filter,
                    backdrop,
                );
            }
            ResolvedClip::Rounded(shape) => {
                let path = shape.path(self.scene, false);
                self.scene.push_layer(
                    Fill::NonZero,
                    blend,
                    alpha,
                    transform,
                    &path,
                    filter,
                    backdrop,
                );
            }
            ResolvedClip::Path(path, fill) => {
                self.scene
                    .push_layer(fill, blend, alpha, transform, &path, filter, backdrop);
            }
        }
    }

    fn image_transform(&self, rect: PhysicalRect, width: u32, height: u32) -> Option<Affine> {
        let img_w = f64::from(width);
        let img_h = f64::from(height);
        if img_w <= 0.0 || img_h <= 0.0 {
            return None;
        }
        Some(
            self.current_transform()
                * Affine::translate((f64::from(rect.x), f64::from(rect.y)))
                * Affine::scale_non_uniform(
                    f64::from(rect.width) / img_w,
                    f64::from(rect.height) / img_h,
                ),
        )
    }

    fn paint_srcdoc(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        // A srcdoc without a frame bitmap has no renderer of its own. Each level parses and
        // paints inside the paint of the one around it, all on the small Wasm stack.
        const MAX_SRCDOC_DEPTH: u8 = 8;
        let is_too_deep = self.srcdoc_depth >= MAX_SRCDOC_DEPTH;
        if is_too_deep || !(rect.width > 0.0 && rect.height > 0.0) {
            return false;
        }
        let Some(html) = self.doc.attr(node, &html5ever::LocalName::from("srcdoc")) else {
            return false;
        };
        let mut child = crate::parse_html_document(
            html,
            self.doc.base_url().as_str(),
            false,
            rect.width.ceil() as u32,
            rect.height.ceil() as u32,
            self.doc.is_dark_color_scheme(),
        );
        child.resolve_layout(0.0);
        let mut builder = std::mem::take(&mut child.paint);
        let provider = WaveResourceProvider { doc: &child };
        let transform =
            self.current_transform() * Affine::translate((f64::from(rect.x), f64::from(rect.y)));
        self.push_clip(ClipShape::Rect(rect));
        let mut sink = WaveRecordingSink::new(self.scene, &child);
        sink.srcdoc_depth = self.srcdoc_depth + 1;
        sink.frame = self.frame.filter(|_| self.filter_depths.is_empty());
        sink.transforms[0] = transform;
        builder.paint_document_with_resources(
            &child.dom,
            child.layout.fragments(),
            child.layout.scroll(),
            PhysicalRect {
                x: 0.0,
                y: 0.0,
                ..rect
            },
            &mut sink,
            Some(&provider),
        );
        self.pop_clip();
        true
    }

    fn paint_raster(&mut self, rect: PhysicalRect, width: u32, height: u32, rgba: &Arc<Vec<u8>>) {
        let Some(transform) = self.image_transform(rect, width, height) else {
            return;
        };
        self.paint_raster_transformed(transform, width, height, rgba);
    }

    fn paint_raster_image(
        &mut self,
        rect: PhysicalRect,
        width: u32,
        height: u32,
        rgba: &Arc<Vec<u8>>,
        hash: u64,
    ) {
        let Some(transform) = self.image_transform(rect, width, height) else {
            return;
        };
        if let Some(data) = raster_blob(rgba, width, height, hash) {
            self.paint_image_blob(transform, width, height, data);
        }
    }

    fn paint_raster_transformed(
        &mut self,
        transform: Affine,
        width: u32,
        height: u32,
        rgba: &Arc<Vec<u8>>,
    ) {
        if width == 0 || height == 0 || rgba.is_empty() {
            return;
        }
        // A payload whose length differs from RGBA holds encoded container bytes.
        let data = Blob::new(rgba.clone());
        self.paint_image_blob(transform, width, height, data);
    }

    fn paint_image_blob(&mut self, transform: Affine, width: u32, height: u32, data: Blob<u8>) {
        let brush = ImageBrush::new(rgba_image(width, height, data));
        let shape = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        self.scene.fill(
            Fill::NonZero,
            transform,
            brush.as_ref(),
            None,
            &shape,
            AntiAliasing::Enabled,
        );
    }

    fn paint_svg_tree(&mut self, rect: PhysicalRect, tree: &usvg::Tree) {
        let Some((tree_w, tree_h, rect_w, rect_h)) = svg_tree_sizes(rect, tree) else {
            return;
        };
        // Default preserveAspectRatio (xMidYMid meet): fit inside the box and center.
        let scale = (rect_w / tree_w).min(rect_h / tree_h);
        let offset_x = (rect_w - tree_w * scale) * 0.5;
        let offset_y = (rect_h - tree_h * scale) * 0.5;
        let base = self.current_transform()
            * Affine::translate((f64::from(rect.x) + offset_x, f64::from(rect.y) + offset_y))
            * Affine::scale_non_uniform(scale, scale);
        self.paint_svg_group(tree.root(), base);
    }

    fn paint_svg_tree_at_origin(&mut self, rect: PhysicalRect, tree: &usvg::Tree) {
        let base =
            self.current_transform() * Affine::translate((f64::from(rect.x), f64::from(rect.y)));
        self.paint_svg_group(tree.root(), base);
    }

    fn paint_svg_tree_mapped(&mut self, rect: PhysicalRect, tree: &usvg::Tree, transform: Affine) {
        let base = self.current_transform()
            * Affine::translate((f64::from(rect.x), f64::from(rect.y)))
            * transform;
        self.paint_svg_group(tree.root(), base);
    }

    fn push_svg_effect_layer(&mut self, blend: BlendModeKind, alpha: f32) {
        let rect = Rect::new(
            -LAYER_CLIP_BOUND,
            -LAYER_CLIP_BOUND,
            LAYER_CLIP_BOUND,
            LAYER_CLIP_BOUND,
        );
        self.scene.push_layer(
            Fill::NonZero,
            blend_mode(blend),
            alpha.clamp(0.0, 1.0),
            Affine::IDENTITY,
            &rect,
            None,
            None,
        );
    }

    fn push_svg_clip_chain(&mut self, clip: &usvg::ClipPath, space: Affine) -> usize {
        let mut count = 0usize;
        let mut current = Some(clip);
        while let Some(clip) = current {
            if let Some(path) = svg_clip_path_shape(clip, space) {
                self.scene
                    .push_clip_layer(Fill::NonZero, Affine::IDENTITY, &path);
                count += 1;
            }
            current = clip.clip_path();
        }
        count
    }

    fn paint_svg_group(&mut self, group: &usvg::Group, base: Affine) {
        let opacity = group.opacity().get();
        if opacity <= 0.0 {
            return;
        }
        let group_transform = base * usvg_transform(group.abs_transform());
        let clip_count = group
            .clip_path()
            .map_or(0, |clip| self.push_svg_clip_chain(clip, group_transform));
        let blend = usvg_blend_mode(group.blend_mode());
        let needs_layer = opacity < 1.0 || blend != BlendModeKind::Normal || group.isolate();
        if needs_layer {
            self.push_svg_effect_layer(blend, opacity);
        }
        if let Some(mask) = group.mask() {
            self.push_svg_effect_layer(BlendModeKind::Normal, ISOLATION_ALPHA);
            for child in group.children() {
                self.paint_svg_node(child, base);
            }
            self.paint_svg_mask(mask, group_transform);
            self.scene.pop_layer();
        } else {
            for child in group.children() {
                self.paint_svg_node(child, base);
            }
        }
        if needs_layer {
            self.scene.pop_layer();
        }
        for _ in 0..clip_count {
            self.scene.pop_layer();
        }
    }

    fn paint_svg_mask(&mut self, mask: &usvg::Mask, space: Affine) {
        let rect = mask.rect();
        let shape = Rect::new(
            f64::from(rect.x()),
            f64::from(rect.y()),
            f64::from(rect.right()),
            f64::from(rect.bottom()),
        );
        let mode = match mask.kind() {
            usvg::MaskType::Alpha => MaskMode::Alpha,
            usvg::MaskType::Luminance => MaskMode::Luminance,
        };
        self.scene
            .push_mask_layer(Fill::NonZero, mode, space, &shape);
        self.paint_svg_group(mask.root(), space);
        self.scene.pop_layer();
    }

    fn paint_svg_node(&mut self, node: &usvg::Node, base: Affine) {
        match node {
            usvg::Node::Group(group) => self.paint_svg_group(group, base),
            usvg::Node::Path(path) => self.paint_svg_path(path, base),
            usvg::Node::Text(text) => self.paint_svg_group(text.flattened(), base),
            usvg::Node::Image(image) => self.paint_svg_image(image, base),
        }
    }

    fn paint_svg_image(&mut self, image: &usvg::Image, base: Affine) {
        if !image.is_visible() {
            return;
        }
        let image_transform = base * usvg_transform(image.abs_transform());
        match image.kind() {
            usvg::ImageKind::SVG(tree) => self.paint_svg_group(tree.root(), image_transform),
            kind => {
                let bytes = match kind {
                    usvg::ImageKind::PNG(bytes)
                    | usvg::ImageKind::JPEG(bytes)
                    | usvg::ImageKind::GIF(bytes)
                    | usvg::ImageKind::WEBP(bytes) => bytes,
                    _ => return,
                };
                let size = image.size();
                if size.width() <= 0.0 || size.height() <= 0.0 {
                    return;
                }
                let bounds = Rect::new(0.0, 0.0, size.width().into(), size.height().into());
                if self.is_outside(bounds, image_transform) {
                    return;
                }
                if self.doc.dims_only_images && !self.scene.raw_images {
                    // The renderer decodes it like the other images of the page, and keeps that
                    // for the next frames.
                    let (width, height) = (to_u32(size.width()), to_u32(size.height()));
                    self.paint_raster_transformed(image_transform, width, height, bytes);
                    return;
                }
                let Some((width, height, rgba)) = decode_svg_raster(bytes.as_slice()) else {
                    return;
                };
                let scale = Affine::scale_non_uniform(
                    f64::from(size.width()) / f64::from(width),
                    f64::from(size.height()) / f64::from(height),
                );
                let rgba = Arc::new(rgba);
                self.paint_raster_transformed(image_transform * scale, width, height, &rgba);
            }
        }
    }

    fn paint_svg_path(&mut self, path: &usvg::Path, base: Affine) {
        if !path.is_visible() {
            return;
        }
        if path.data().is_empty() {
            return;
        }
        let path_affine = base * usvg_transform(path.abs_transform());
        let bounds = path.data().bounds();
        let reach = path.stroke().map_or(0.0, stroke_reach);
        let bounds = Rect::new(
            bounds.left().into(),
            bounds.top().into(),
            bounds.right().into(),
            bounds.bottom().into(),
        );
        if self.is_outside(bounds.inflate(reach, reach), path_affine) {
            return;
        }
        // KSC0 paths quantize to 1/8 px before the transform; scale tiny
        // viewBox coordinates up first and compensate in the transform.
        let scale = svg_coordinate_scale(path_affine);
        let shape = SvgShape::new(path.data(), scale);
        let path_affine = path_affine * Affine::scale(1.0 / scale);
        let aa = if path.rendering_mode().use_shape_antialiasing() {
            AntiAliasing::Enabled
        } else {
            AntiAliasing::Disabled
        };
        let fill_first = matches!(path.paint_order(), usvg::PaintOrder::FillAndStroke);
        if fill_first {
            self.paint_svg_fill(path, &shape, path_affine, aa);
            self.paint_svg_stroke(path, &shape, path_affine, aa);
        } else {
            self.paint_svg_stroke(path, &shape, path_affine, aa);
            self.paint_svg_fill(path, &shape, path_affine, aa);
        }
    }

    fn paint_svg_fill(
        &mut self,
        path: &usvg::Path,
        shape: &SvgShape<'_>,
        affine: Affine,
        aa: AntiAliasing,
    ) {
        let Some(fill) = path.fill() else {
            return;
        };
        let scale = shape.scale;
        if let usvg::Paint::Pattern(pattern) = fill.paint() {
            self.paint_svg_pattern_fill(fill, pattern, shape.bez(), affine, scale);
            return;
        }
        let Some((brush, brush_transform)) = svg_brush(fill.paint(), fill.opacity().get()) else {
            return;
        };
        let brush_transform = brush_transform.map(|t| Affine::scale(scale) * t);
        let rule = match fill.rule() {
            usvg::FillRule::NonZero => Fill::NonZero,
            usvg::FillRule::EvenOdd => Fill::EvenOdd,
        };
        let brush_ref = BrushRef::from(&brush);
        let paint = PaintRef::from(brush_ref);
        let bez = shape.for_scene(self.scene, true);
        self.scene
            .fill(rule, affine, paint, brush_transform, &*bez, aa);
    }

    fn paint_svg_pattern_fill(
        &mut self,
        fill: &usvg::Fill,
        pattern: &Arc<usvg::Pattern>,
        bez: &BezPath,
        affine: Affine,
        scale: f64,
    ) {
        let key = Arc::as_ptr(pattern) as usize;
        if self.pattern_stack.len() >= MAX_PATTERN_DEPTH || self.pattern_stack.contains(&key) {
            return;
        }
        let rect = pattern.rect();
        let width = f64::from(rect.width());
        let height = f64::from(rect.height());
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return;
        }
        let pattern_transform = Affine::scale(scale) * usvg_transform(pattern.transform());
        let grid = pattern_transform
            .inverse()
            .transform_rect_bbox(bez.bounding_box());
        if !grid.x0.is_finite()
            || !grid.y0.is_finite()
            || !grid.x1.is_finite()
            || !grid.y1.is_finite()
        {
            return;
        }
        let origin_x = f64::from(rect.x());
        let origin_y = f64::from(rect.y());
        let start_x = ((grid.x0 - origin_x) / width).floor() as i64;
        let end_x = ((grid.x1 - origin_x) / width).ceil() as i64;
        let start_y = ((grid.y0 - origin_y) / height).floor() as i64;
        let end_y = ((grid.y1 - origin_y) / height).ceil() as i64;
        if end_x <= start_x || end_y <= start_y {
            return;
        }
        let rule = match fill.rule() {
            usvg::FillRule::NonZero => Fill::NonZero,
            usvg::FillRule::EvenOdd => Fill::EvenOdd,
        };
        let opacity = fill.opacity().get();
        self.scene.push_clip_layer(rule, affine, bez);
        if opacity < 1.0 {
            self.push_scene_layer(BlendModeKind::Normal, opacity, None, None, None);
        }
        self.pattern_stack.push(key);
        let mut painted = 0usize;
        'tiles: for j in start_y..end_y {
            for i in start_x..end_x {
                if painted >= MAX_PATTERN_TILES {
                    break 'tiles;
                }
                painted += 1;
                let tx = origin_x + i as f64 * width;
                let ty = origin_y + j as f64 * height;
                let tile = affine * pattern_transform * Affine::translate((tx, ty));
                self.paint_svg_group(pattern.root(), tile);
            }
        }
        self.pattern_stack.pop();
        if opacity < 1.0 {
            self.scene.pop_layer();
        }
        self.scene.pop_layer();
    }

    fn paint_svg_stroke(
        &mut self,
        path: &usvg::Path,
        shape: &SvgShape<'_>,
        affine: Affine,
        aa: AntiAliasing,
    ) {
        let Some(stroke) = path.stroke() else {
            return;
        };
        let scale = shape.scale;
        let Some((brush, brush_transform)) = svg_brush(stroke.paint(), stroke.opacity().get())
        else {
            return;
        };
        let brush_transform = brush_transform.map(|t| Affine::scale(scale) * t);
        let mut style = Stroke::new(f64::from(stroke.width().get()) * scale)
            .with_miter_limit(f64::from(stroke.miterlimit().get()))
            .with_caps(match stroke.linecap() {
                usvg::LineCap::Butt => kurbo::Cap::Butt,
                usvg::LineCap::Round => kurbo::Cap::Round,
                usvg::LineCap::Square => kurbo::Cap::Square,
            })
            .with_join(match stroke.linejoin() {
                usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => kurbo::Join::Miter,
                usvg::LineJoin::Round => kurbo::Join::Round,
                usvg::LineJoin::Bevel => kurbo::Join::Bevel,
            });
        if let Some(dashes) = stroke.dasharray() {
            style = style.with_dashes(
                f64::from(stroke.dashoffset()) * scale,
                dashes.iter().map(|d| f64::from(*d) * scale),
            );
        }
        let brush_ref = BrushRef::from(&brush);
        let paint = PaintRef::from(brush_ref);
        let bez = shape.for_scene(self.scene, false);
        self.scene
            .stroke(&style, affine, paint, brush_transform, &*bez, aa);
    }

    /// Paint `image` in a box of `size` whose corner is the origin of `transform`.
    pub(crate) fn paint_image_at(
        &mut self,
        transform: Affine,
        size: (f64, f64),
        image: &CoreImageData,
    ) {
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: size.0 as f32,
            height: size.1 as f32,
        };
        self.transforms.push(transform);
        self.paint_image_data(rect, image);
        self.transforms.pop();
    }

    fn paint_image_data(&mut self, rect: PhysicalRect, image: &CoreImageData) {
        match image {
            CoreImageData::Raster {
                hash,
                width,
                height,
                rgba,
                ..
            } => self.paint_raster_image(rect, *width, *height, rgba, *hash),
            CoreImageData::Svg {
                tree,
                viewport,
                background,
                relative,
                ..
            } => {
                // The root is the canvas of the image, so its background also fills the bars that
                // `preserveAspectRatio` can leave around the viewBox.
                if let Some(color) = background {
                    self.fill_rect(rect, *color);
                }
                let (width, height) = (f64::from(rect.width), f64::from(rect.height));
                let relative = relative
                    .as_ref()
                    .and_then(|svg| svg.tree(viewport, width, height));
                let tree = relative.as_ref().unwrap_or(tree);
                let transform = image_transform(viewport, width, height);
                self.paint_svg_tree_mapped(rect, tree, transform);
            }
        }
    }

    fn paint_gradient_rect(
        &mut self,
        rect: PhysicalRect,
        mut gradient: Gradient,
        brush_transform: Option<Affine>,
    ) {
        gradient.interpolation_cs = self.gradient_space;
        let transform = self.current_transform();
        let shape = to_kurbo_rect(rect);
        self.scene.fill(
            Fill::NonZero,
            transform,
            &gradient,
            brush_transform,
            &shape,
            AntiAliasing::Enabled,
        );
    }

    /// The stops' window, or `None` after painting a single stop or nothing.
    fn gradient_window_or_paint(
        &mut self,
        rect: PhysicalRect,
        stops: &[GradientStop],
        extend: Extend,
    ) -> Option<(f32, f32)> {
        match stops.len() {
            0 => None,
            1 => {
                self.fill_rect(rect, stops[0].color);
                None
            }
            _ => Some(gradient_window(stops, extend)),
        }
    }

    fn paint_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
        extend: Extend,
    ) {
        let Some(window) = self.gradient_window_or_paint(rect, stops, extend) else {
            return;
        };
        let along = |t: f32| {
            (
                f64::from(start[0] + (end[0] - start[0]) * t),
                f64::from(start[1] + (end[1] - start[1]) * t),
            )
        };
        let mut gradient = Gradient::new_linear(along(window.0), along(window.1));
        gradient.extend = extend;
        fill_gradient_stops(&mut gradient, stops, window);
        self.paint_gradient_rect(rect, gradient, None);
    }

    fn paint_radial_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
        repeating: bool,
    ) {
        let extend = if repeating {
            Extend::Repeat
        } else {
            Extend::Pad
        };
        let Some(window) = self.gradient_window_or_paint(rect, stops, extend) else {
            return;
        };
        let rx = radii[0].max(0.0);
        let ry = radii[1].max(0.0);
        let elliptical = rx > 0.0 && ry > 0.0 && (rx - ry).abs() > f32::EPSILON;
        let radius = if elliptical { rx } else { rx.max(ry) };
        if radius <= 0.0 {
            return;
        }
        let at = (f64::from(center[0]), f64::from(center[1]));
        let mut gradient =
            Gradient::new_two_point_radial(at, radius * window.0.max(0.0), at, radius * window.1);
        gradient.extend = extend;
        fill_gradient_stops(&mut gradient, stops, window);
        let brush_transform = elliptical.then(|| {
            let scale_y = f64::from(ry / rx);
            Affine::new([
                1.0,
                0.0,
                0.0,
                scale_y,
                0.0,
                f64::from(center[1]) * (1.0 - scale_y),
            ])
        });
        self.paint_gradient_rect(rect, gradient, brush_transform);
    }

    fn paint_conic_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
        repeating: bool,
    ) {
        let base = angle_deg.to_radians() - core::f32::consts::FRAC_PI_2;
        let extend = if repeating {
            Extend::Repeat
        } else {
            Extend::Pad
        };
        let Some(window) = self.gradient_window_or_paint(rect, stops, extend) else {
            return;
        };
        let (start_angle, end_angle) = (
            base + window.0 * core::f32::consts::TAU,
            base + window.1 * core::f32::consts::TAU,
        );
        let mut gradient = Gradient::new_sweep(
            (f64::from(center[0]), f64::from(center[1])),
            start_angle,
            end_angle,
        );
        gradient.extend = extend;
        fill_gradient_stops(&mut gradient, stops, window);
        self.paint_gradient_rect(rect, gradient, None);
    }

    /// The ink bounds of a run in its own coordinates, or `None` when the face bounds are unknown.
    fn glyph_run_ink_bounds(
        &mut self,
        run: &PaintGlyphRun<'_>,
        font_id: FontId,
        style: GlyphRunStyle,
    ) -> Option<Rect> {
        let key = (run.font_id, run.font_size_px.to_bits());
        let bounds = match self.font_bounds.get(&key) {
            Some(bounds) => *bounds,
            None => self.fill_font_bounds(key, font_id, run.font_size_px),
        };
        let [fx0, fy0, fx1, fy1] = bounds?;
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for g in run.glyphs {
            min_x = min_x.min(g.x);
            max_x = max_x.max(g.x);
            min_y = min_y.min(g.y);
            max_y = max_y.max(g.y);
        }
        if !min_x.is_finite() {
            return None;
        }
        let (min_x, max_x, min_y, max_y) = (
            f64::from(min_x),
            f64::from(max_x),
            f64::from(min_y),
            f64::from(max_y),
        );
        let lean = if style.synthetic_oblique {
            SYNTHETIC_OBLIQUE_SKEW * f64::from(fy1.max(-fy0).max(0.0))
        } else {
            0.0
        };
        Some(Rect::new(
            min_x + f64::from(fx0) - lean,
            min_y - f64::from(fy1),
            max_x + f64::from(fx1) + lean,
            max_y - f64::from(fy0),
        ))
    }

    /// The cache slot for a font and weight pair, filling an entry on a miss.
    fn coords_slot(&mut self, font_id: FontId, run_font_id: u32, weight: f32) -> usize {
        let weight_bits = weight.to_bits();
        if let Some(slot) = self
            .coords_cache
            .iter()
            .position(|entry| entry.font == run_font_id && entry.weight == weight_bits)
        {
            return slot;
        }
        self.fill_coords(font_id, run_font_id, weight)
    }

    #[cold]
    #[inline(never)]
    fn fill_coords(&mut self, font_id: FontId, run_font_id: u32, weight: f32) -> usize {
        let coords = self.doc.text.fonts.normalized_coords(font_id, weight, None);
        let slot = self.coords_next;
        self.coords_next = (slot + 1) % COORDS_CACHE_ENTRIES;
        let entry = &mut self.coords_cache[slot];
        entry.font = run_font_id;
        entry.weight = weight.to_bits();
        entry.coords.clear();
        entry.coords.extend_from_slice(&coords);
        slot
    }

    #[cold]
    #[inline(never)]
    fn fill_font_bounds(
        &mut self,
        key: (u32, u32),
        font_id: FontId,
        font_size_px: f32,
    ) -> Option<[f32; 4]> {
        let bounds = face_ink_bounds(self.doc, font_id, font_size_px);
        self.font_bounds.insert(key, bounds);
        bounds
    }

    /// Record a run's source text for the PDF text layer, reusing the range buffer.
    #[inline(never)]
    fn record_glyph_text(&mut self, run: &PaintGlyphRun<'_>) {
        if !std::mem::take(&mut self.text_hint_active) || !self.scene.wants_glyph_text() {
            return;
        }
        self.text_ranges.clear();
        self.text_ranges.reserve(run.glyphs.len());
        self.text_ranges.extend(
            run.glyphs
                .iter()
                .map(|g| (g.source_start as usize)..(g.source_end as usize)),
        );
        self.scene.glyph_text(&self.text_hint, &self.text_ranges);
    }

    fn draw_glyph_run_inner(&mut self, run: PaintGlyphRun<'_>) {
        if run.glyphs.is_empty() {
            return;
        }
        let doc = self.doc;
        let Some(font_id) = FontId::from_index(run.font_id) else {
            return;
        };
        let style = self.glyph_run_style.unwrap_or_default();
        let weight = if style.weight.is_finite() && style.weight > 0.0 {
            style.weight
        } else {
            400.0
        };
        let slot = self.coords_slot(font_id, run.font_id, weight);
        let color = self.glyph_fill_color(run.color);
        let Some((blob, face_index)) = doc.text.fonts.font_blob(font_id) else {
            return;
        };
        let transform = self.current_transform();
        if (self.frame.is_some() || !self.clip_bounds.is_empty()) && self.filter_depths.is_empty() {
            if let Some(bounds) = self.glyph_run_ink_bounds(&run, font_id, style) {
                if self.is_outside(bounds, transform) {
                    return;
                }
            }
        }
        let font = FontData::new(blob.clone(), face_index);
        if self.text_hint_active {
            self.record_glyph_text(&run);
        }
        if style.synthetic_oblique {
            self.draw_glyph_run_oblique(&font, &run, slot, transform, color);
            return;
        }
        let coords = &self.coords_cache[slot].coords;
        self.scene.draw_paint_glyph_run(
            &font,
            run.font_size_px,
            coords,
            transform,
            to_peniko_color(color),
            run.glyphs,
        );
    }

    #[cold]
    #[inline(never)]
    fn draw_glyph_run_oblique(
        &mut self,
        font: &FontData,
        run: &PaintGlyphRun<'_>,
        slot: usize,
        transform: Affine,
        color: Rgba8,
    ) {
        let glyphs = run.glyphs.iter().map(|g| AnyGlyph {
            id: g.glyph_id,
            x: g.x,
            y: g.y,
        });
        self.scene.draw_glyphs(
            font,
            run.font_size_px,
            GlyphPixelSnap::Hinted,
            &self.coords_cache[slot].coords,
            Vec2::ZERO,
            Fill::NonZero,
            to_peniko_color(color),
            1.0,
            transform,
            Some(Affine::skew(SYNTHETIC_OBLIQUE_SKEW, 0.0)),
            glyphs,
            AntiAliasing::Enabled,
        );
    }

    #[cold]
    #[inline(never)]
    fn pop_part_mask_layer(&mut self, spec: &Rc<MaskSpec>) {
        effects_replaced::paint_mask_layers(self, spec.as_ref());
        self.scene.pop_layer();
    }
}

impl PaintSink for WaveRecordingSink<'_> {
    fn push_transform(&mut self, matrix: [f64; 6]) {
        let next = self.current_transform() * Affine::new(matrix);
        self.transforms.push(next);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    fn push_clip(&mut self, clip: ClipShape) {
        self.push_clip_shape(clip);
    }

    fn pop_clip(&mut self) {
        self.clip_bounds.pop();
        self.scene.pop_layer();
    }

    fn push_mask_layer(&mut self, clip: ClipShape) {
        let transform = self.current_transform();
        match ResolvedClip::from_clip(clip) {
            ResolvedClip::Rect(rect) => {
                self.scene
                    .push_mask_layer(Fill::NonZero, MaskMode::Alpha, transform, &rect);
            }
            ResolvedClip::Rounded(shape) => {
                let path = shape.path(self.scene, false);
                self.scene
                    .push_mask_layer(Fill::NonZero, MaskMode::Alpha, transform, &path);
            }
            ResolvedClip::Path(path, fill) => {
                self.scene
                    .push_mask_layer(fill, MaskMode::Alpha, transform, &path);
            }
        }
        self.mask_layer_depth = self.mask_layer_depth.saturating_add(1);
    }

    fn pop_mask_layer(&mut self) {
        self.scene.pop_layer();
        self.mask_layer_depth = self.mask_layer_depth.saturating_sub(1);
    }

    fn push_isolation_layer(&mut self) {
        self.push_scene_layer(BlendModeKind::Normal, ISOLATION_ALPHA, None, None, None);
    }

    fn push_opacity(&mut self, alpha: f32) {
        self.push_scene_layer(BlendModeKind::Normal, alpha, None, None, None);
    }

    fn pop_opacity(&mut self) {
        self.scene.pop_layer();
    }

    fn push_layer_filter(&mut self, filters: &[FilterOp]) {
        self.pending_layer_filter = build_filter(filters);
    }

    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
        let filter = self.pending_layer_filter.take();
        if filter.is_some() {
            self.filter_depths.push(self.scene.depth());
        }
        self.push_scene_layer(blend, alpha, clip, filter, None);
    }

    fn pop_layer(&mut self) {
        self.scene.pop_layer();
        let depth = self.scene.depth();
        self.filter_depths.pop_if(|open| *open >= depth);
    }

    fn push_backdrop_filter(&mut self, clip: ClipShape, filters: &[FilterOp]) {
        let backdrop = build_filter(filters);
        self.push_scene_layer(BlendModeKind::Normal, 1.0, Some(clip), None, backdrop);
    }

    fn pop_backdrop_filter(&mut self) {
        self.scene.pop_layer();
    }

    fn set_viewport_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
        let viewport = self.doc.dom.viewport();
        self.scene.set_viewport(
            to_u32(viewport.width),
            to_u32(viewport.height),
            to_u32(scroll_x),
            to_u32(scroll_y),
        );
    }

    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        let transform = self.current_transform();
        let shape = to_kurbo_rect(rect);
        if self.is_outside(shape, transform) {
            return;
        }
        let rgba = peniko::color::Rgba8 {
            r: color.0[0],
            g: color.0[1],
            b: color.0[2],
            a: color.0[3],
        };
        self.scene.fill_solid_rect(transform, rgba, shape);
    }

    fn fill_rounded_rect(&mut self, rect: PhysicalRect, radii: [f32; 4], color: Rgba8) {
        if radii.iter().all(|&radius| radius <= 0.0) {
            self.fill_rect(rect, color);
            return;
        }
        let transform = self.current_transform();
        if self.is_outside(to_kurbo_rect(rect), transform) {
            return;
        }
        let shape = RoundedShape::new(rect, radii.map(CornerRadius::circular));
        let path = shape.path(self.scene, true);
        self.scene.fill(
            Fill::NonZero,
            transform,
            to_peniko_color(color),
            None,
            &path,
            AntiAliasing::Enabled,
        );
    }

    fn stroke_rect(&mut self, rect: PhysicalRect, width: f32, color: Rgba8) {
        let transform = self.current_transform();
        let shape = to_kurbo_rect(rect);
        let style = Stroke::new(f64::from(width));
        self.scene.stroke(
            &style,
            transform,
            to_peniko_color(color),
            None,
            &shape,
            AntiAliasing::Enabled,
        );
    }

    fn fill_path(&mut self, path: &BezPath, color: Rgba8) {
        let transform = self.current_transform();
        if (self.frame.is_some() || !self.clip_bounds.is_empty())
            && self.is_outside(path.control_box(), transform)
        {
            return;
        }
        self.scene.fill(
            Fill::NonZero,
            transform,
            to_peniko_color(color),
            None,
            path,
            AntiAliasing::Enabled,
        );
    }

    fn stroke_path(&mut self, path: &BezPath, width: f32, color: Rgba8) {
        let transform = self.current_transform();
        let style = Stroke::new(f64::from(width));
        self.scene.stroke(
            &style,
            transform,
            to_peniko_color(color),
            None,
            path,
            AntiAliasing::Enabled,
        );
    }

    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        let transform = self.current_transform();
        let rect = to_kurbo_rect(shadow.rect);
        // The blur is gone at 2.5 times its radius. An inset shadow stays in the box.
        let offset = shadow.offset_x.abs().max(shadow.offset_y.abs());
        let reach = offset + shadow.spread_radius.max(0.0) + 2.5 * shadow.blur_radius.max(0.0);
        if self.is_outside(rect.inflate(f64::from(reach), f64::from(reach)), transform) {
            return;
        }
        let pairs = shadow.radii_xy.unwrap_or_else(|| {
            let mut pairs = [0.0_f32; 8];
            for (index, radius) in shadow.radii.iter().enumerate() {
                pairs[index * 2] = *radius;
                pairs[index * 2 + 1] = *radius;
            }
            pairs
        });
        let radii = anyrender::NonUniformRoundedRectRadii {
            top_left: Vec2::new(f64::from(pairs[0]), f64::from(pairs[1])),
            top_right: Vec2::new(f64::from(pairs[2]), f64::from(pairs[3])),
            bottom_right: Vec2::new(f64::from(pairs[4]), f64::from(pairs[5])),
            bottom_left: Vec2::new(f64::from(pairs[6]), f64::from(pairs[7])),
        };
        let box_shape = anyrender::NonUniformRoundedRect::new(rect, radii);
        let kind = if shadow.inset {
            BoxShadowKind::Inset
        } else {
            BoxShadowKind::Outset
        };
        self.scene.draw_box_shadow(
            transform,
            &box_shape,
            Vec2::new(f64::from(shadow.offset_x), f64::from(shadow.offset_y)),
            f64::from(shadow.spread_radius),
            f64::from(shadow.blur_radius) * 0.5,
            to_peniko_color(shadow.color),
            kind,
        );
    }

    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        self.draw_glyph_run_inner(run);
    }

    fn bounds_outside(&self, bounds: PhysicalRect) -> bool {
        let finite = bounds.x.is_finite()
            && bounds.y.is_finite()
            && bounds.width.is_finite()
            && bounds.height.is_finite();
        if !finite {
            return false;
        }
        let rect = Rect::new(
            f64::from(bounds.x),
            f64::from(bounds.y),
            f64::from(bounds.x + bounds.width),
            f64::from(bounds.y + bounds.height),
        );
        self.is_outside(rect, self.current_transform())
    }

    fn set_gradient_space(&mut self, space: GradientSpace) {
        self.gradient_space = to_peniko_space(space);
    }

    fn draw_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.paint_linear_gradient(rect, start, end, stops, Extend::Pad);
    }

    fn draw_radial_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.paint_radial_gradient(rect, center, radii, stops, false);
    }

    fn draw_conic_gradient(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        self.paint_conic_gradient(rect, center, angle_deg, stops, false);
    }

    fn draw_linear_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        start: [f32; 2],
        end: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.paint_linear_gradient(rect, start, end, stops, Extend::Repeat);
    }

    fn draw_radial_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        radii: [f32; 2],
        stops: &[GradientStop],
    ) {
        self.paint_radial_gradient(rect, center, radii, stops, true);
    }

    fn draw_conic_gradient_repeating(
        &mut self,
        rect: PhysicalRect,
        center: [f32; 2],
        angle_deg: f32,
        stops: &[GradientStop],
    ) {
        self.paint_conic_gradient(rect, center, angle_deg, stops, true);
    }

    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        match self.image_by_hash(image_hash) {
            Some(HashedImage::Raster(width, height, rgba)) => {
                self.paint_raster_image(rect, width, height, rgba, image_hash);
            }
            Some(HashedImage::Generated(width, height, rgba)) => {
                self.paint_raster_image(rect, width, height, &rgba, image_hash);
            }
            Some(HashedImage::Svg(image)) => self.paint_image_data(rect, image),
            None => {}
        }
    }

    fn image_steps(&mut self, image_hash: u64) -> usize {
        match self.image_by_hash(image_hash) {
            Some(HashedImage::Svg(CoreImageData::Svg { tree, .. })) => {
                svg_path_steps(tree.root()).max(1)
            }
            _ => 1,
        }
    }

    fn fill_image_repeat(
        &mut self,
        area: PhysicalRect,
        tile: PhysicalRect,
        image_hash: u64,
    ) -> bool {
        let mut image_hash = image_hash;
        if matches!(self.image_by_hash(image_hash), Some(HashedImage::Svg(_))) {
            let Some(hash) = self.rasterize_svg_tile(tile, image_hash) else {
                return false;
            };
            image_hash = hash;
        }
        let (width, height, rgba) = match self.image_by_hash(image_hash) {
            Some(HashedImage::Raster(width, height, rgba)) => (width, height, Arc::clone(rgba)),
            Some(HashedImage::Generated(width, height, rgba)) => (width, height, rgba),
            Some(HashedImage::Svg(_)) | None => return false,
        };
        let Some(transform) = self.image_transform(tile, width, height) else {
            return true;
        };
        // Replay samples every image with a repeat extend, so the area mapped into image space
        // paints the whole tile grid in one fill. Its f32 edges must stay finite on the wire.
        let (sx, sy) = (width as f32 / tile.width, height as f32 / tile.height);
        let edges = [
            (area.x - tile.x) * sx,
            (area.y - tile.y) * sy,
            (area.x + area.width - tile.x) * sx,
            (area.y + area.height - tile.y) * sy,
        ];
        if !edges.iter().all(|edge| edge.is_finite()) {
            return true;
        }
        let Some(data) = raster_blob(&rgba, width, height, image_hash) else {
            return true;
        };
        let [x0, y0, x1, y1] = edges.map(f64::from);
        let image = rgba_image(width, height, data);
        let brush = ImageBrush::new(image).with_extend(Extend::Repeat);
        self.scene.fill(
            Fill::NonZero,
            transform,
            brush.as_ref(),
            None,
            &Rect::new(x0, y0, x1, y1),
            AntiAliasing::Enabled,
        );
        true
    }

    fn rasterize_gradient_tile<F>(&mut self, tile: PhysicalRect, draw: &mut F) -> Option<u64>
    where
        F: FnMut(&mut Self, PhysicalRect, f32, f32),
    {
        let (width, height, rgba) = self.rasterize_tile(tile, |sink| draw(sink, tile, 0.0, 0.0))?;
        let hash = raster_hash(width, height, rgba.as_slice());
        self.images_by_hash
            .insert(hash, Some(HashedImage::Generated(width, height, rgba)));
        Some(hash)
    }

    fn draw_svg_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        let doc = self.doc;
        if doc.svgs.get(node).is_some() {
            let Some(tree) = doc.svgs.tree(node) else {
                return true;
            };
            let view_box = html5ever::LocalName::from("viewBox");
            let view_box_lower = html5ever::LocalName::from("viewbox");
            let has_viewbox =
                doc.attr(node, &view_box).is_some() || doc.attr(node, &view_box_lower).is_some();
            if has_viewbox {
                self.paint_svg_tree(rect, tree);
            } else {
                // An inline svg without a viewBox draws user units 1:1 in its CSS box.
                self.paint_svg_tree_at_origin(rect, tree);
            }
            return true;
        }
        let Some(image) = doc.images.get(&node) else {
            return false;
        };
        self.paint_image_data(rect, image);
        true
    }

    fn draw_canvas_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        let doc = self.doc;
        if let Some(image) = doc.canvas_images.get(&node) {
            self.paint_raster(rect, image.width, image.height, &image.rgba);
            return true;
        }
        let Some(image) = doc.images.get(&node) else {
            return false;
        };
        self.paint_image_data(rect, image);
        true
    }

    fn draw_iframe_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        let doc = self.doc;
        if let Some(image) = doc.iframe_images.get(&node) {
            self.paint_raster(rect, image.width, image.height, &image.rgba);
            return true;
        }
        let Some(image) = doc.images.get(&node) else {
            return self.paint_srcdoc(node, rect);
        };
        self.paint_image_data(rect, image);
        true
    }

    fn draw_image_node(&mut self, node: NodeId, rect: PhysicalRect, src: &str) -> bool {
        let doc = self.doc;
        if let Some(image) = doc.images.get(&node).or_else(|| doc.image_cache.get(src)) {
            self.paint_image_data(rect, image);
            return true;
        }
        false
    }

    fn wants_text_run_hint(&self) -> bool {
        self.scene.wants_glyph_text()
    }

    fn omits_lines_outside(&self) -> bool {
        self.is_page_part
    }

    fn begin_text_run_hint(&mut self, text: &str) {
        self.text_hint.clear();
        self.text_hint.push_str(text);
        self.text_hint_active = true;
    }

    fn end_text_run_hint(&mut self) {
        self.text_hint_active = false;
    }

    fn set_glyph_run_style(&mut self, style: Option<GlyphRunStyle>) {
        self.glyph_run_style = style;
    }

    fn form_text_baseline_shift(&self, text: &str, font_size: f32) -> Option<f32> {
        let node = self.part_stack.last().and_then(|part| part.node);
        let font = resolve_form_font(self.doc, node, text.chars().next())?;
        let metrics = self.doc.text.fonts.metrics(font, font_size)?;
        Some((metrics.ascent.round() - metrics.descent.abs().round()) * 0.5)
    }

    fn draw_form_control_text(&mut self, rect: PhysicalRect, text: &str, color: Rgba8) {
        if text.is_empty() {
            return;
        }
        let doc = self.doc;
        let active_node = self.part_stack.last().and_then(|part| part.node);
        let Some(resolved) = resolve_form_font(doc, active_node, text.chars().next()) else {
            return;
        };
        let Some((blob, face_index)) = doc.text.fonts.font_blob(resolved) else {
            return;
        };
        let height = if rect.height.is_finite() {
            rect.height.max(1.0)
        } else {
            DEFAULT_FORM_FONT_SIZE
        };
        let font_size_px = height.clamp(1.0, 256.0);
        let mut shaped = std::mem::take(&mut self.shaped);
        shaped.clear();
        let params = ShapeRunParams {
            font_id: resolved.index(),
            font_generation: doc.text.fonts.generation(),
            font_bytes: blob.data(),
            font_blob: Some(blob),
            face_index,
            font_size_px,
            text,
            source_offset: 0,
            is_rtl: false,
            is_vertical: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            options: ShapeRunOptions::default(),
        };
        self.shaper.shape_run(params, &mut shaped);
        let x = if rect.x.is_finite() { rect.x } else { 0.0 };
        let baseline_y = if rect.y.is_finite() {
            rect.y + rect.height.max(0.0)
        } else {
            0.0
        };
        let run_count = shaped.runs.len();
        let mut glyph_buf = std::mem::take(&mut self.form_glyphs);
        let mut pen_x = x;
        for run_index in 0..run_count {
            let Some(run) = shaped.runs.get(run_index).copied() else {
                continue;
            };
            glyph_buf.clear();
            let start = run.glyph_start as usize;
            let end = start.saturating_add(run.glyph_len as usize);
            let glyphs = shaped.glyphs.get(start..end).unwrap_or(&[]);
            for (index, glyph) in glyphs.iter().enumerate() {
                let next_cluster = glyphs
                    .get(index + 1)
                    .map(|next| next.cluster)
                    .unwrap_or(text.len() as u32);
                glyph_buf.push(PaintGlyph {
                    glyph_id: glyph.glyph_id,
                    x: pen_x + glyph.x_offset,
                    y: baseline_y + glyph.y_offset,
                    source_start: glyph.cluster,
                    source_end: next_cluster.max(glyph.cluster),
                });
                pen_x += if run.is_vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                };
            }
            if !glyph_buf.is_empty() {
                self.draw_glyph_run_inner(PaintGlyphRun {
                    font_id: run.font_id,
                    font_size_px: run.font_size_px,
                    color,
                    baseline_y,
                    is_vertical: run.is_vertical,
                    glyphs: &glyph_buf,
                });
            }
        }
        self.form_glyphs = glyph_buf;
        self.shaped = shaped;
    }

    fn begin_part(&mut self, node: NodeId, part: PaintPartKind) {
        // The parent frame already owns these drawing operations. Child node IDs belong
        // to a different document and could alias an unrelated node in the embedding page.
        let scene_part_emitted = match scene_part(part) {
            Some(scene_part) if self.srcdoc_depth == 0 => {
                self.scene.begin_part(u64::from(node.raw()), scene_part);
                true
            }
            _ => false,
        };
        let mask = if self.is_in_pseudo() {
            None
        } else {
            self.part_mask_for(node)
        };
        self.push_active_part(Some(node), scene_part_emitted, mask);
    }

    fn end_part(&mut self) {
        let Some(active) = self.part_stack.pop() else {
            return;
        };
        if active.node.is_none() {
            self.pseudo_depth = self.pseudo_depth.saturating_sub(1);
        }
        if let Some(spec) = &active.mask {
            self.pop_part_mask_layer(spec);
        }
        if active.scene_part_emitted {
            self.scene.end_part();
        }
    }

    // No node goes on the stack: glyphs would take the fill of `origin`, and a scene part
    // would report the pseudo-element's box as the element.
    fn begin_pseudo(&mut self, origin: NodeId, mask: Option<MaskSpec>) {
        let mask = match mask {
            Some(spec) => Some(Rc::new(spec)),
            None => self.part_mask_for(origin),
        };
        self.push_active_part(None, false, mask);
    }

    fn end_pseudo(&mut self) {
        self.end_part();
    }
}

impl MaskPaintSink for WaveRecordingSink<'_> {
    fn push_mask_layer_mode(&mut self, clip: ClipShape, mode: MaskModeKind) {
        let transform = self.current_transform();
        let mask_mode = match mode {
            MaskModeKind::Alpha => MaskMode::Alpha,
            MaskModeKind::Luminance => MaskMode::Luminance,
        };
        match ResolvedClip::from_clip(clip) {
            ResolvedClip::Rect(rect) => {
                self.scene
                    .push_mask_layer(Fill::NonZero, mask_mode, transform, &rect);
            }
            ResolvedClip::Rounded(shape) => {
                let path = shape.path(self.scene, false);
                self.scene
                    .push_mask_layer(Fill::NonZero, mask_mode, transform, &path);
            }
            ResolvedClip::Path(path, fill) => {
                self.scene
                    .push_mask_layer(fill, mask_mode, transform, &path);
            }
        }
        self.mask_layer_depth = self.mask_layer_depth.saturating_add(1);
    }

    fn push_mask_compose_layer(&mut self, clip: ClipShape, composite: MaskCompositeKind) {
        let transform = self.current_transform();
        let compose = match composite {
            MaskCompositeKind::Add => Compose::SrcOver,
            MaskCompositeKind::Subtract => Compose::SrcOut,
            MaskCompositeKind::Intersect => Compose::SrcIn,
            MaskCompositeKind::Exclude => Compose::Xor,
        };
        let blend = BlendMode::new(Mix::Normal, compose);
        match ResolvedClip::from_clip(clip) {
            ResolvedClip::Rect(rect) => {
                self.scene
                    .push_layer(Fill::NonZero, blend, 1.0, transform, &rect, None, None);
            }
            ResolvedClip::Rounded(shape) => {
                let path = shape.path(self.scene, false);
                self.scene
                    .push_layer(Fill::NonZero, blend, 1.0, transform, &path, None, None);
            }
            ResolvedClip::Path(path, fill) => {
                self.scene
                    .push_layer(fill, blend, 1.0, transform, &path, None, None);
            }
        }
    }
}

fn to_kurbo_rect(rect: PhysicalRect) -> Rect {
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    Rect::new(
        x0,
        y0,
        x0 + f64::from(rect.width),
        y0 + f64::from(rect.height),
    )
}

fn to_peniko_color(color: Rgba8) -> Color {
    Color::from_rgba8(color.0[0], color.0[1], color.0[2], color.0[3])
}

fn to_peniko_space(space: GradientSpace) -> ColorSpaceTag {
    match space {
        GradientSpace::Srgb => ColorSpaceTag::Srgb,
        GradientSpace::LinearSrgb => ColorSpaceTag::LinearSrgb,
        GradientSpace::Lab => ColorSpaceTag::Lab,
        GradientSpace::Lch => ColorSpaceTag::Lch,
        GradientSpace::Hsl => ColorSpaceTag::Hsl,
        GradientSpace::Hwb => ColorSpaceTag::Hwb,
        GradientSpace::Oklab => ColorSpaceTag::Oklab,
        GradientSpace::Oklch => ColorSpaceTag::Oklch,
        GradientSpace::DisplayP3 => ColorSpaceTag::DisplayP3,
        GradientSpace::A98Rgb => ColorSpaceTag::A98Rgb,
        GradientSpace::ProphotoRgb => ColorSpaceTag::ProphotoRgb,
        GradientSpace::Rec2020 => ColorSpaceTag::Rec2020,
        GradientSpace::XyzD50 => ColorSpaceTag::XyzD50,
        GradientSpace::XyzD65 => ColorSpaceTag::XyzD65,
    }
}

fn to_u32(value: f32) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().min(u32::MAX as f32) as u32
    } else {
        0
    }
}

/// The parameter window the stops span: vello keeps every offset in 0..1 and repeats only that
/// range, so a repeat uses the stops' own span and a pad widens to cover the outer stops.
fn gradient_window(stops: &[GradientStop], extend: Extend) -> (f32, f32) {
    let first = stops[0].offset;
    let last = stops[stops.len() - 1].offset;
    if matches!(extend, Extend::Repeat) && last > first {
        (first, last)
    } else {
        (first.min(0.0), last.max(1.0))
    }
}

fn fill_gradient_stops(gradient: &mut Gradient, stops: &[GradientStop], window: (f32, f32)) {
    let (lo, hi) = window;
    let span = (hi - lo).max(f32::EPSILON);
    gradient.stops.0.reserve(stops.len());
    for stop in stops {
        gradient.stops.0.push(peniko::ColorStop {
            offset: ((stop.offset - lo) / span).clamp(0.0, 1.0),
            color: peniko::color::DynamicColor::from_alpha_color(to_peniko_color(stop.color)),
        });
    }
}

fn blend_mode(blend: BlendModeKind) -> BlendMode {
    use peniko::{Compose, Mix};
    let mix = match blend {
        BlendModeKind::Normal => Mix::Normal,
        BlendModeKind::Multiply => Mix::Multiply,
        BlendModeKind::Screen => Mix::Screen,
        BlendModeKind::Overlay => Mix::Overlay,
        BlendModeKind::Darken => Mix::Darken,
        BlendModeKind::Lighten => Mix::Lighten,
        BlendModeKind::ColorDodge => Mix::ColorDodge,
        BlendModeKind::ColorBurn => Mix::ColorBurn,
        BlendModeKind::HardLight => Mix::HardLight,
        BlendModeKind::SoftLight => Mix::SoftLight,
        BlendModeKind::Difference => Mix::Difference,
        BlendModeKind::Exclusion => Mix::Exclusion,
        BlendModeKind::Hue => Mix::Hue,
        BlendModeKind::Saturation => Mix::Saturation,
        BlendModeKind::Color => Mix::Color,
        BlendModeKind::Luminosity => Mix::Luminosity,
    };
    BlendMode::new(mix, Compose::SrcOver)
}

fn build_filter(filters: &[FilterOp]) -> Option<Arc<anyrender::Filter>> {
    use crate::paint::scene_decode::{build_filter, DecodedFilterEffect};
    let effects: Vec<DecodedFilterEffect> = filters
        .iter()
        .map(|filter| match *filter {
            FilterOp::GaussianBlur(std_dev) => DecodedFilterEffect::GaussianBlur {
                std_deviation: std_dev.max(0.0),
                edge_mode: 0,
            },
            FilterOp::ColorMatrix(matrix) => DecodedFilterEffect::ColorMatrix { matrix },
            FilterOp::DropShadow {
                dx,
                dy,
                blur,
                color,
            } => DecodedFilterEffect::DropShadow {
                dx,
                dy,
                std_deviation: blur.max(0.0),
                rgba: color.0.map(|channel| f32::from(channel) / 255.0),
                edge_mode: 0,
            },
        })
        .collect();
    build_filter(&effects, Rect::new(0.0, 0.0, 0.0, 0.0)).map(Arc::new)
}

fn scene_part(part: PaintPartKind) -> Option<ScenePart> {
    match part {
        PaintPartKind::Background => Some(ScenePart::Background),
        PaintPartKind::Border => Some(ScenePart::Border),
        PaintPartKind::Outline => Some(ScenePart::Outline),
        PaintPartKind::TableBorder => Some(ScenePart::TableBorder),
        PaintPartKind::TableRowBackground => Some(ScenePart::TableRowBackground),
        PaintPartKind::TextDecoration => Some(ScenePart::TextDecoration),
        PaintPartKind::Marker => Some(ScenePart::Marker),
        PaintPartKind::Checkbox { checked } => Some(ScenePart::Checkbox { checked }),
        PaintPartKind::Radio { checked } => Some(ScenePart::Radio { checked }),
        PaintPartKind::Text
        | PaintPartKind::Image
        | PaintPartKind::Svg
        | PaintPartKind::FormControl
        | PaintPartKind::Canvas
        | PaintPartKind::Iframe => None,
    }
}

/// Straight RGBA of premultiplied `pixels`.
/// How many path segments the group draws. Its text counts by its outlines.
fn svg_path_steps(group: &usvg::Group) -> usize {
    let steps = |node: &usvg::Node| match node {
        usvg::Node::Group(group) => svg_path_steps(group),
        usvg::Node::Path(path) => path.data().len(),
        usvg::Node::Image(_) => 1,
        usvg::Node::Text(text) => svg_path_steps(text.flattened()),
    };
    group.children().iter().map(steps).sum()
}

fn unpremultiply_rgba(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha) as u8;
            }
        }
    }
}

fn raster_blob(rgba: &Arc<Vec<u8>>, width: u32, height: u32, hash: u64) -> Option<Blob<u8>> {
    if !rgba.is_empty() {
        let blob = Blob::new(rgba.clone());
        let raw_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4));
        if raw_len != Some(rgba.len()) {
            remember_blob_hash(&blob, hash);
        }
        return Some(blob);
    }
    if hash & ENGINE_KEY_MARKER == 0 {
        return None;
    }
    let data: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(Vec::<u8>::new());
    Some(Blob::from_raw_parts(data, hash))
}

fn rgba_image(width: u32, height: u32, data: Blob<u8>) -> ImageData {
    ImageData {
        data,
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width,
        height,
    }
}

fn find_raster_by_hash(doc: &WaveDoc, hash: u64) -> Option<(u32, u32, &Arc<Vec<u8>>)> {
    for image in doc.canvas_images.values().chain(doc.iframe_images.values()) {
        if image.hash == hash {
            return Some((image.width, image.height, &image.rgba));
        }
    }
    for image in doc.image_cache.values().chain(doc.images.values()) {
        if let CoreImageData::Raster {
            hash: image_hash,
            width,
            height,
            rgba,
            ..
        } = image
        {
            if *image_hash == hash {
                return Some((*width, *height, rgba));
            }
        }
    }
    None
}

fn find_svg_by_hash(doc: &WaveDoc, hash: u64) -> Option<&CoreImageData> {
    let mut images = doc.image_cache.values().chain(doc.images.values());
    images.find(|image| match image {
        CoreImageData::Svg {
            hash: image_hash, ..
        } => *image_hash == hash,
        CoreImageData::Raster { .. } => false,
    })
}

fn svg_tree_sizes(rect: PhysicalRect, tree: &usvg::Tree) -> Option<(f64, f64, f64, f64)> {
    let size = tree.size();
    let tree_w = f64::from(size.width());
    let tree_h = f64::from(size.height());
    let rect_w = f64::from(rect.width);
    let rect_h = f64::from(rect.height);
    if tree_w <= 0.0 || tree_h <= 0.0 || rect_w <= 0.0 || rect_h <= 0.0 {
        return None;
    }
    Some((tree_w, tree_h, rect_w, rect_h))
}

fn apply_fallback_alpha(fallback: Rgba8, normal: Rgba8, resolved: Rgba8) -> Rgba8 {
    let normal_alpha = f32::from(normal.0[3]);
    let factor = if normal_alpha > 0.0 {
        f32::from(fallback.0[3]) / normal_alpha
    } else {
        1.0
    };
    let alpha = (f32::from(resolved.0[3]) * factor)
        .clamp(0.0, 255.0)
        .round() as u8;
    Rgba8::new(resolved.0[0], resolved.0[1], resolved.0[2], alpha)
}

/// How far from its path a stroke can draw, with the tips of its miter joins and the corners of
/// its square caps.
fn stroke_reach(stroke: &usvg::Stroke) -> f64 {
    let tips = f64::from(stroke.miterlimit().get()).max(SQRT_2);
    f64::from(stroke.width().get()) / 2.0 * tips
}

fn svg_coordinate_scale(affine: Affine) -> f64 {
    let c = affine.as_coeffs();
    let scale = c[0].hypot(c[1]).max(c[2].hypot(c[3]));
    if scale.is_finite() && scale > 1.0 {
        scale
    } else {
        1.0
    }
}

fn svg_background_intrinsic(
    natural_width: Option<f32>,
    natural_height: Option<f32>,
    aspect_ratio: Option<f32>,
) -> (f32, f32) {
    let width = natural_width.filter(|value| value.is_finite() && *value > 0.0);
    let height = natural_height.filter(|value| value.is_finite() && *value > 0.0);
    let ratio = aspect_ratio.filter(|value| value.is_finite() && *value > 0.0);
    match (width, height) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) => match ratio {
            Some(ratio) => (width, width / ratio),
            None => (width, 0.0),
        },
        (None, Some(height)) => match ratio {
            Some(ratio) => (height * ratio, height),
            None => (0.0, height),
        },
        (None, None) => match ratio {
            Some(ratio) => (-ratio, 0.0),
            None => (0.0, 0.0),
        },
    }
}

fn usvg_blend_mode(blend: usvg::BlendMode) -> BlendModeKind {
    use usvg::BlendMode as U;
    match blend {
        U::Normal | U::PlusLighter => BlendModeKind::Normal,
        U::Multiply => BlendModeKind::Multiply,
        U::Screen => BlendModeKind::Screen,
        U::Overlay => BlendModeKind::Overlay,
        U::Darken => BlendModeKind::Darken,
        U::Lighten => BlendModeKind::Lighten,
        U::ColorDodge => BlendModeKind::ColorDodge,
        U::ColorBurn => BlendModeKind::ColorBurn,
        U::HardLight => BlendModeKind::HardLight,
        U::SoftLight => BlendModeKind::SoftLight,
        U::Difference => BlendModeKind::Difference,
        U::Exclusion => BlendModeKind::Exclusion,
        U::Hue => BlendModeKind::Hue,
        U::Saturation => BlendModeKind::Saturation,
        U::Color => BlendModeKind::Color,
        U::Luminosity => BlendModeKind::Luminosity,
    }
}

fn svg_clip_path_shape(clip: &usvg::ClipPath, space: Affine) -> Option<BezPath> {
    let clip_space = space * usvg_transform(clip.transform());
    let mut path = BezPath::new();
    collect_svg_clip_group(clip.root(), clip_space, &mut path);
    (!path.elements().is_empty()).then_some(path)
}

fn collect_svg_clip_group(group: &usvg::Group, base: Affine, out: &mut BezPath) {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_svg_clip_group(child, base, out),
            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                let mut bez = usvg_path_to_bez(path.data());
                if bez.elements().is_empty() {
                    continue;
                }
                bez.apply_affine(base * usvg_transform(path.abs_transform()));
                out.extend(bez.iter());
            }
            usvg::Node::Text(text) => collect_svg_clip_group(text.flattened(), base, out),
            usvg::Node::Image(_) => {}
        }
    }
}

pub(crate) fn usvg_transform(transform: usvg::Transform) -> Affine {
    Affine::new([
        f64::from(transform.sx),
        f64::from(transform.ky),
        f64::from(transform.kx),
        f64::from(transform.sy),
        f64::from(transform.tx),
        f64::from(transform.ty),
    ])
}

pub(crate) fn usvg_path_to_bez(path: &usvg::tiny_skia_path::Path) -> BezPath {
    use usvg::tiny_skia_path::PathSegment;
    let mut bez = BezPath::new();
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => {
                bez.move_to((f64::from(p.x), f64::from(p.y)));
            }
            PathSegment::LineTo(p) => {
                bez.line_to((f64::from(p.x), f64::from(p.y)));
            }
            PathSegment::QuadTo(c, p) => {
                bez.quad_to(
                    (f64::from(c.x), f64::from(c.y)),
                    (f64::from(p.x), f64::from(p.y)),
                );
            }
            PathSegment::CubicTo(c1, c2, p) => {
                bez.curve_to(
                    (f64::from(c1.x), f64::from(c1.y)),
                    (f64::from(c2.x), f64::from(c2.y)),
                    (f64::from(p.x), f64::from(p.y)),
                );
            }
            PathSegment::Close => bez.close_path(),
        }
    }
    bez
}

fn svg_brush(paint: &usvg::Paint, opacity: f32) -> Option<(Brush, Option<Affine>)> {
    let opacity = opacity.clamp(0.0, 1.0);
    match paint {
        usvg::Paint::Color(color) => {
            let alpha = (opacity * 255.0).round() as u8;
            Some((
                Brush::Solid(Color::from_rgba8(color.red, color.green, color.blue, alpha)),
                None,
            ))
        }
        usvg::Paint::LinearGradient(gradient) => {
            let mut out = Gradient::new_linear(
                (f64::from(gradient.x1()), f64::from(gradient.y1())),
                (f64::from(gradient.x2()), f64::from(gradient.y2())),
            );
            out.extend = svg_extend(gradient.spread_method());
            fill_svg_stops(&mut out, gradient.stops(), opacity);
            if out.stops.0.is_empty() {
                return None;
            }
            Some((
                Brush::Gradient(out),
                Some(usvg_transform(gradient.transform())),
            ))
        }
        usvg::Paint::RadialGradient(gradient) => {
            let mut out = Gradient::new_two_point_radial(
                (f64::from(gradient.fx()), f64::from(gradient.fy())),
                gradient.fr().get(),
                (f64::from(gradient.cx()), f64::from(gradient.cy())),
                gradient.r().get(),
            );
            out.extend = svg_extend(gradient.spread_method());
            fill_svg_stops(&mut out, gradient.stops(), opacity);
            if out.stops.0.is_empty() {
                return None;
            }
            Some((
                Brush::Gradient(out),
                Some(usvg_transform(gradient.transform())),
            ))
        }
        usvg::Paint::Pattern(_) => None,
    }
}

fn svg_extend(spread: usvg::SpreadMethod) -> Extend {
    match spread {
        usvg::SpreadMethod::Pad => Extend::Pad,
        usvg::SpreadMethod::Reflect => Extend::Reflect,
        usvg::SpreadMethod::Repeat => Extend::Repeat,
    }
}

fn fill_svg_stops(gradient: &mut Gradient, stops: &[usvg::Stop], opacity: f32) {
    for stop in stops {
        let color = stop.color();
        let alpha = (opacity * stop.opacity().get()).clamp(0.0, 1.0);
        gradient.stops.0.push(peniko::ColorStop {
            offset: stop.offset().get(),
            color: peniko::color::DynamicColor::from_alpha_color(Color::from_rgba8(
                color.red,
                color.green,
                color.blue,
                (alpha * 255.0).round() as u8,
            )),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::WaveRecordingSink;
    use crate::paint::scene_decode::{decode, DecodedPaint, SceneVisitor, StatsVisitor};
    use crate::paint::scene_record::{RecordingScene, FONT_DATA_REF_BLOB, RBI_RESOURCE_KIND_FONT_DATA};
    use crate::paint::scene_replay::{replay_into, ResourceStore};
    use crate::wave_doc::WaveDoc;
    use wave_dom::element::{NamespaceId, ReplacedData};
    use wave_dom::{Damage, Document};
    use wave_layout::geometry::PhysicalRect;
    use wave_text::fonts::FontRegistry;

    const VIEWPORT: PhysicalRect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 120.0,
    };

    fn test_fonts() -> FontRegistry {
        let mut fonts = FontRegistry::new();
        let bytes: &[u8] = include_bytes!("../../../engine/public/fonts/NotoSans.ttf");
        fonts
            .register_font_bytes(bytes.to_vec(), Some("Noto Sans"), Vec::new())
            .expect("font registers");
        fonts
    }

    fn font_batch(scene: &mut RecordingScene) -> Vec<u8> {
        let entries = scene.drain_font_bytes();
        let mut batch = Vec::new();
        batch.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (hash, blob, index) in &entries {
            let body = blob.data();
            batch.push(RBI_RESOURCE_KIND_FONT_DATA);
            batch.extend_from_slice(&hash.to_le_bytes());
            batch.extend_from_slice(&((body.len() + 5) as u32).to_le_bytes());
            batch.push(FONT_DATA_REF_BLOB);
            batch.extend_from_slice(&index.to_le_bytes());
            batch.extend_from_slice(body);
        }
        batch
    }

    fn patterned_rgba(side: u32, base: [u8; 3]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((side * side * 4) as usize);
        for index in 0..side * side {
            let shift = (index % 256) as u8;
            rgba.extend_from_slice(&[
                base[0].wrapping_add(shift),
                base[1].wrapping_sub(shift),
                base[2],
                255,
            ]);
        }
        rgba
    }

    #[test]
    fn html_paints_into_decodable_scene_with_glyphs_and_effects() {
        let html = "<!doctype html><html><head><style>\
            body{margin:0}\
            #box{width:120px;height:60px;border:2px solid rgb(0,0,0);\
            background-image:linear-gradient(to right, rgb(255,0,0), rgb(0,0,255));\
            box-shadow:2px 3px 4px rgb(0,0,0);color:rgb(0,0,0);font-size:16px}\
            #solid{width:20px;height:20px;background:rgb(0,255,0)}\
            </style></head><body>\
            <div id=\"box\">Hello</div><div id=\"solid\"></div></body></html>";
        let mut doc = WaveDoc::from_document(Document::from_html(html), test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        doc.resolve_layout(0.0);
        let mut scene = RecordingScene::for_replay();
        scene.set_viewport(200, 120, 0, 0);
        doc.paint_into_recording_scene(&mut scene, VIEWPORT, false);
        assert!(scene.glyph_run_count() > 0, "text produced a glyph run");
        assert!(scene.fill_count() > 0, "fills were recorded");
        let batch = font_batch(&mut scene);
        let bytes = scene.finish_framed();

        let mut stats = StatsVisitor::default();
        let header = decode(&bytes, &mut stats).expect("decode");
        assert_eq!(header.viewport_w, 200);
        assert_eq!(header.viewport_h, 120);
        assert!(stats.fill > 0, "fills decoded");
        assert!(stats.gradient_paints > 0, "gradients decoded");
        assert!(stats.box_shadow > 0, "box shadows decoded");
        assert!(stats.glyph_run + stats.text_run > 0, "glyphs decoded");
        assert!(!stats.distinct_font_ids.is_empty(), "font table populated");

        let mut store = ResourceStore::default();
        assert_eq!(store.put_batch(&batch), 1, "font resource stored");
        let mut target = RecordingScene::for_replay();
        let replay = replay_into(&bytes, &store, &mut target).expect("replay");
        assert_eq!(replay.missing_fonts, 0);
        assert_eq!(replay.missing_images, 0);
        assert!(target.glyph_run_count() > 0, "glyph run replayed");
        assert!(target.glyph_count() > 0, "glyphs replayed");
    }

    #[test]
    fn canvas_iframe_and_omit_background_round_trip() {
        let html =
            "<!doctype html><html><head><style>body{margin:0}iframe{border:0}</style></head><body>\
            <canvas id=\"cv\" width=\"10\" height=\"10\"></canvas>\
            <iframe id=\"fr\" width=\"10\" height=\"10\"></iframe></body></html>";
        let mut dom = Document::from_html(html);
        let cv = dom.query_selector(dom.root(), "#cv").unwrap().unwrap();
        let fr = dom.query_selector(dom.root(), "#fr").unwrap().unwrap();
        dom.element_mut(cv).unwrap().ensure_rare().replaced =
            Some(Box::new(ReplacedData::Canvas {
                canvas_id: 1,
                width: 10,
                height: 10,
            }));
        dom.element_mut(fr).unwrap().ensure_rare().replaced =
            Some(Box::new(ReplacedData::Iframe {
                width: 10,
                height: 10,
            }));
        let mut doc = WaveDoc::from_document(dom, test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        doc.resolve_layout(0.0);
        let red = patterned_rgba(10, [255, 40, 20]);
        let blue = patterned_rgba(10, [20, 40, 255]);
        doc.set_canvas_image(cv, 111, 10, 10, red);
        doc.set_iframe_image(fr, 222, 10, 10, blue);

        let mut scene = RecordingScene::new();
        scene.set_viewport(200, 120, 0, 0);
        doc.paint_into_recording_scene(&mut scene, VIEWPORT, true);
        assert_eq!(scene.image_count(), 2, "canvas and iframe images recorded");
        let bytes = scene.finish_framed();
        let mut stats = StatsVisitor::default();
        decode(&bytes, &mut stats).expect("decode");
        assert_eq!(stats.image_paints, 2);
        assert_eq!(stats.solid_paints, 0, "omit_background skips white fill");

        let store = ResourceStore::default();
        let mut target = RecordingScene::for_replay();
        let replay = replay_into(&bytes, &store, &mut target).expect("replay");
        assert_eq!(replay.missing_images, 0);
        assert_eq!(target.image_count(), 2);
    }

    #[derive(Default)]
    struct SolidFillVisitor {
        colors: Vec<(u8, u8, u8, u8)>,
        glyph_colors: Vec<(u8, u8, u8, u8)>,
    }

    impl SceneVisitor for SolidFillVisitor {
        fn on_push_layer(
            &mut self,
            _mix: u8,
            _compose: u8,
            _alpha: f32,
            _t: crate::paint::scene_decode::DecodedTransform,
            _clip: &[crate::paint::scene_decode::DecodedPathEl],
        ) {
        }

        fn on_push_clip_layer(
            &mut self,
            _t: crate::paint::scene_decode::DecodedTransform,
            _clip: &[crate::paint::scene_decode::DecodedPathEl],
        ) {
        }

        fn on_pop_layer(&mut self) {}

        fn on_fill(
            &mut self,
            _rule: crate::paint::scene_decode::DecodedFillRule,
            _t: crate::paint::scene_decode::DecodedTransform,
            _bt: Option<crate::paint::scene_decode::DecodedTransform>,
            paint: DecodedPaint,
            _path: &[crate::paint::scene_decode::DecodedPathEl],
        ) {
            if let DecodedPaint::Solid { r, g, b, a } = paint {
                self.colors.push((r, g, b, a));
            }
        }

        fn on_stroke(
            &mut self,
            _w: f32,
            _m: f32,
            _c: crate::paint::scene_decode::DecodedCap,
            _j: crate::paint::scene_decode::DecodedJoin,
            _do: f32,
            _dashes: &[f32],
            _t: crate::paint::scene_decode::DecodedTransform,
            _bt: Option<crate::paint::scene_decode::DecodedTransform>,
            _paint: DecodedPaint,
            _path: &[crate::paint::scene_decode::DecodedPathEl],
        ) {
        }

        fn on_glyph_run(
            &mut self,
            _font_id: u32,
            _font_size: f32,
            _coords: &[i16],
            _t: crate::paint::scene_decode::DecodedTransform,
            paint: DecodedPaint,
            _glyphs: &[(u32, f32, f32)],
        ) {
            if let DecodedPaint::Solid { r, g, b, a } = paint {
                self.glyph_colors.push((r, g, b, a));
            }
        }
    }

    #[test]
    fn omit_background_suppresses_white_fill_only() {
        let html = "<!doctype html><html><head><style>body{margin:0}\
            html{background:rgb(255,0,0)}</style></head><body></body></html>";
        let mut doc = WaveDoc::from_document(Document::from_html(html), test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        doc.resolve_layout(0.0);
        let mut scene = RecordingScene::new();
        scene.set_viewport(200, 120, 0, 0);
        doc.paint_into_recording_scene(&mut scene, VIEWPORT, true);
        let bytes = scene.finish_framed();
        let mut visitor = SolidFillVisitor::default();
        decode(&bytes, &mut visitor).expect("decode");
        assert!(
            visitor.colors.contains(&(255, 0, 0, 255)),
            "canvas background kept"
        );
        assert!(
            !visitor.colors.contains(&(255, 255, 255, 255)),
            "white skipped"
        );
    }

    fn glyph_colors(doc: &mut WaveDoc) -> Vec<(u8, u8, u8, u8)> {
        let mut scene = RecordingScene::for_replay();
        scene.set_viewport(200, 120, 0, 0);
        doc.paint_into_recording_scene(&mut scene, VIEWPORT, false);
        let mut visitor = SolidFillVisitor::default();
        decode(&scene.finish_framed(), &mut visitor).expect("decode");
        visitor.glyph_colors
    }

    #[test]
    fn a_color_only_pseudo_restyle_repaints_without_layout() {
        let html = "<!doctype html><html><head><style>body{margin:0}\
            p::before{content:\"x\";color:rgb(255,0,0)} p.on::before{color:rgb(0,128,0)}\
            li::marker{color:rgb(255,0,0)} li.on::marker{color:rgb(0,128,0)}\
            li span{visibility:hidden}</style></head><body>\
            <p></p><ol><li><span>a</span></li></ol></body></html>";
        let mut doc = WaveDoc::from_document(Document::from_html(html), test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        doc.resolve_layout(0.0);
        let before = glyph_colors(&mut doc);
        assert!(before.len() >= 2, "::before and marker: {before:?}");
        assert!(before.iter().all(|c| *c == (255, 0, 0, 255)), "{before:?}");
        for selector in ["p", "li"] {
            let root = doc.dom.root();
            let node = doc.dom.query_selector(root, selector).unwrap().unwrap();
            let attr = html5ever::LocalName::from("class");
            assert!(doc.dom.set_attr(node, attr, NamespaceId::None, None, "on"));
        }
        assert!(!doc.resolve_style(0.0), "a color must not need layout");
        assert!(doc.last_resolve_damage.contains(Damage::PAINT));
        doc.layout_only();
        let after = glyph_colors(&mut doc);
        assert_eq!(after.len(), before.len());
        assert!(after.iter().all(|c| *c == (0, 128, 0, 255)), "{after:?}");
    }

    #[test]
    fn markers_and_generated_text_take_the_inherited_text_fill() {
        let html = "<!doctype html><html><head><style>body{margin:0}\
            :root{color:rgb(255,0,0);-webkit-text-fill-color:rgb(0,128,0)}\
            #gen::before{content:\"x\"} li span{visibility:hidden}</style></head><body>\
            <div id=\"gen\"></div><ol><li><span>a</span></li></ol><p>t</p></body></html>";
        let mut doc = WaveDoc::from_document(Document::from_html(html), test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        doc.resolve_layout(0.0);
        let mut scene = RecordingScene::for_replay();
        scene.set_viewport(200, 120, 0, 0);
        doc.paint_into_recording_scene(&mut scene, VIEWPORT, false);
        let bytes = scene.finish_framed();
        let mut visitor = SolidFillVisitor::default();
        decode(&bytes, &mut visitor).expect("decode");
        assert!(
            visitor.glyph_colors.len() >= 3,
            "::before, marker and paragraph runs: {:?}",
            visitor.glyph_colors
        );
        assert!(
            visitor
                .glyph_colors
                .iter()
                .all(|color| *color == (0, 128, 0, 255)),
            "every run takes the fill, not color or black: {:?}",
            visitor.glyph_colors
        );
    }

    #[test]
    fn sink_maps_filters_parts_and_form_text() {
        let mut doc = WaveDoc::from_document(Document::new(), test_fonts());
        doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
        let mut scene = RecordingScene::new();
        scene.set_viewport(200, 120, 0, 0);
        let mut sink = WaveRecordingSink::new(&mut scene, &doc);
        use wave_paint::PaintSink as _;
        sink.push_layer_filter(&[wave_paint::FilterOp::GaussianBlur(2.0)]);
        sink.push_layer(wave_paint::BlendModeKind::Normal, 0.5, None);
        sink.begin_part(
            wave_dom::NodeId::from_index(1).unwrap(),
            wave_paint::PaintPartKind::Border,
        );
        sink.draw_form_control_text(
            PhysicalRect {
                x: 4.0,
                y: 4.0,
                width: 60.0,
                height: 16.0,
            },
            "Hi",
            wave_paint::Rgba8::BLACK,
        );
        sink.end_part();
        sink.pop_layer();
        let bytes = scene.finish_framed();
        let mut stats = StatsVisitor::default();
        decode(&bytes, &mut stats).expect("decode");
        assert_eq!(stats.push_layer, 1);
        assert_eq!(stats.pop_layer, 1);
        assert!(stats.glyph_run + stats.text_run > 0, "form text shaped");
        assert_ne!(
            stats.count_by_tag[crate::paint::scene_record::TAG_LAYER_FILTER as usize],
            0
        );
    }

    #[test]
    fn masked_ancestors_still_mask_descendant_parts() {
        let css = "body{margin:0}#m{width:40px;height:20px;%MASK}\
            #c{width:20px;height:10px;background:rgb(255,0,0)}";
        let tag = crate::paint::scene_record::TAG_PUSH_MASK_LAYER as usize;
        for (mask, expect_mask) in [
            ("mask-image:linear-gradient(90deg,#000,transparent)", true),
            ("", false),
        ] {
            let html = format!(
                "<!doctype html><html><head><style>{}</style></head>\
                 <body><div id=\"m\"><div id=\"c\"></div></div></body></html>",
                css.replace("%MASK", mask)
            );
            let mut doc = WaveDoc::from_document(Document::from_html(&html), test_fonts());
            doc.set_viewport(VIEWPORT.width, VIEWPORT.height);
            doc.resolve_layout(0.0);
            let mut scene = RecordingScene::for_replay();
            scene.set_viewport(200, 120, 0, 0);
            doc.paint_into_recording_scene(&mut scene, VIEWPORT, false);
            let mut stats = StatsVisitor::default();
            decode(&scene.finish_framed(), &mut stats).expect("decode");
            assert_eq!(stats.count_by_tag[tag] != 0, expect_mask, "{mask}");
        }
    }
}

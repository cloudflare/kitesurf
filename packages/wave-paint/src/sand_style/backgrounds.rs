// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backgrounds from a Sand computed style, sharing the Stylo geometry and stop code.

use sand::computed::bg_filters::{
    BgImage, GradientStop as SandStop, LineDir, RadialExtent as SandRadialExtent, RadialShape,
    SideDir, StopPos,
};
use sand::computed::{ColorRef, LengthPct, StyleId, StylePool};
use sand::properties::ext::{ExtValue, Sep};
use sand::properties::PropertyId;
use sand::values::color::{Color, ColorSpace};
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};

use super::borders::border_corner_shapes;
use super::{resolve_color, resolve_length};
use crate::backgrounds_text::BackgroundLayer;
use crate::borders_shadows::{build_shaped_contour, CornerRadius, CornerShape};
use crate::style_extract::{
    add_edges, corner_direction_degrees, extent_radii, inset_radii, layer_geometry_of,
    normalize_stops, nth_layer, rounded_clip_shape, BoxKind, IntrinsicSize, LayerGeometry,
    LayerSize, RadialExtent,
};
use crate::{ClipShape, GradientSpace, GradientStop, PaintResourceProvider, Rgba8};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clip {
    BorderBox,
    PaddingBox,
    ContentBox,
    Text,
    BorderArea,
}

impl Clip {
    /// The box that an image layer with this clip is cut to.
    fn layer_box(self) -> BoxKind {
        match self {
            Self::PaddingBox => BoxKind::PaddingBox,
            Self::ContentBox => BoxKind::ContentBox,
            Self::BorderBox | Self::Text | Self::BorderArea => BoxKind::BorderBox,
        }
    }
}

fn clip_keyword(word: &str) -> Option<Clip> {
    Some(match word {
        "border-box" => Clip::BorderBox,
        "padding-box" => Clip::PaddingBox,
        "content-box" => Clip::ContentBox,
        "text" => Clip::Text,
        "border-area" => Clip::BorderArea,
        _ => return None,
    })
}

/// The box rects, radii and edges a background layer resolves against.
#[derive(Clone, Copy)]
struct BoxData {
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
}

pub(super) fn map_prop<T>(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    f: impl Fn(&ExtValue) -> Option<T>,
) -> Vec<T> {
    let mut items = Vec::new();
    if let Some(value) = pool.ext_value(pool.get(style).ext, prop) {
        match value {
            ExtValue::List {
                sep: Sep::Comma,
                items: list,
            } => items.extend(list.iter()),
            other => items.push(other),
        }
    }
    items.into_iter().filter_map(f).collect()
}

fn clip_layers(pool: &StylePool, style: StyleId) -> Vec<Clip> {
    map_prop(pool, style, PropertyId::BackgroundClip, clip_item)
}

/// Map one `background-clip` layer value to its clip, unwrapping the
/// single-keyword space list that `AnyOrder` produces for `text` and `border-area`.
fn clip_item(item: &ExtValue) -> Option<Clip> {
    match item {
        ExtValue::Keyword(word) => clip_keyword(word),
        ExtValue::List {
            sep: Sep::Space,
            items,
        } => match items.as_ref() {
            [single] => clip_item(single),
            _ => None,
        },
        _ => None,
    }
}

/// Map a box keyword to the box it names, for origin properties.
pub(super) fn origin_keyword(word: &str) -> Option<BoxKind> {
    Some(match word {
        "border-box" => BoxKind::BorderBox,
        "padding-box" => BoxKind::PaddingBox,
        "content-box" => BoxKind::ContentBox,
        _ => return None,
    })
}

/// Map a clip keyword to the box an image layer is cut to.
pub(super) fn clip_box_kind(word: &str) -> Option<BoxKind> {
    clip_keyword(word).map(Clip::layer_box)
}

fn origin_kind(value: &ExtValue) -> Option<BoxKind> {
    match value {
        ExtValue::Keyword(word) => origin_keyword(word),
        _ => None,
    }
}

pub(super) fn length_item(value: &ExtValue) -> Option<LengthPct> {
    match value {
        ExtValue::LengthPct(lp) => Some(*lp),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum SandSize {
    Auto,
    Cover,
    Contain,
    Explicit([Option<LengthPct>; 2]),
}

pub(super) fn size_layer(value: &ExtValue) -> Option<SandSize> {
    let side = |value: &ExtValue| match value {
        ExtValue::Keyword("auto") => Some(None),
        ExtValue::LengthPct(lp) => Some(Some(*lp)),
        _ => None,
    };
    match value {
        ExtValue::Keyword("auto") => Some(SandSize::Auto),
        ExtValue::Keyword("cover") => Some(SandSize::Cover),
        ExtValue::Keyword("contain") => Some(SandSize::Contain),
        ExtValue::List {
            sep: Sep::Space,
            items,
        } if items.len() == 2 => Some(SandSize::Explicit([
            side(items.first()?)?,
            side(items.get(1)?)?,
        ])),
        _ => None,
    }
}

fn repeat_axis(word: &str) -> Option<bool> {
    match word {
        "no-repeat" => Some(false),
        "repeat" | "space" | "round" => Some(true),
        _ => None,
    }
}

pub(super) fn repeat_layer(value: &ExtValue) -> Option<[bool; 2]> {
    let axis = |value: &ExtValue| match value {
        ExtValue::Keyword(word) => repeat_axis(word),
        _ => None,
    };
    match value {
        ExtValue::Keyword("repeat-x") => Some([true, false]),
        ExtValue::Keyword("repeat-y") => Some([false, true]),
        ExtValue::Keyword(word) => repeat_axis(word).map(|repeat| [repeat, repeat]),
        ExtValue::List {
            sep: Sep::Space,
            items,
        } if items.len() == 2 => Some([axis(items.first()?)?, axis(items.get(1)?)?]),
        _ => None,
    }
}

struct SandLayerLists {
    clip: Vec<Clip>,
    origin: Vec<BoxKind>,
    size: Vec<SandSize>,
    repeat: Vec<[bool; 2]>,
    position_x: Vec<LengthPct>,
    position_y: Vec<LengthPct>,
}

impl SandLayerLists {
    fn read(pool: &StylePool, style: StyleId) -> Self {
        let prop = |prop| map_prop(pool, style, prop, length_item);
        Self {
            clip: clip_layers(pool, style),
            origin: map_prop(pool, style, PropertyId::BackgroundOrigin, origin_kind),
            size: map_prop(pool, style, PropertyId::BackgroundSize, size_layer),
            repeat: map_prop(pool, style, PropertyId::BackgroundRepeat, repeat_layer),
            position_x: prop(PropertyId::BackgroundPositionX),
            position_y: prop(PropertyId::BackgroundPositionY),
        }
    }
}

pub(super) fn position_offset(pool: &StylePool, value: LengthPct, free: f32) -> f32 {
    let basis = if free.is_finite() { free } else { 0.0 };
    let resolved = resolve_length(pool, value, basis);
    if resolved.is_finite() {
        resolved
    } else {
        0.0
    }
}

pub(super) fn resolve_sand_size(pool: &StylePool, size: &SandSize, origin: [f32; 2]) -> LayerSize {
    let axis = |value: LengthPct, basis: f32| {
        let resolved = resolve_length(pool, value, basis.max(0.0));
        resolved.is_finite().then_some(resolved.max(0.0))
    };
    match size {
        SandSize::Auto => LayerSize::Explicit([None, None]),
        SandSize::Cover => LayerSize::Cover,
        SandSize::Contain => LayerSize::Contain,
        SandSize::Explicit([width, height]) => LayerSize::Explicit([
            width.and_then(|lp| axis(lp, origin[0])),
            height.and_then(|lp| axis(lp, origin[1])),
        ]),
    }
}

fn stop_color(pool: &StylePool, style: StyleId, color: Option<Color>) -> Rgba8 {
    match color {
        None => resolve_color(pool, style, ColorRef::CURRENT),
        Some(color) => Rgba8(color.to_rgba8()),
    }
}

fn collect_stops(
    pool: &StylePool,
    style: StyleId,
    stops: &[SandStop],
    offset: impl Fn(StopPos) -> f32,
) -> Vec<GradientStop> {
    let raw = stops
        .iter()
        .filter_map(|item| match item {
            SandStop::Stop { color, position } => Some((
                (*position).map(|pos| offset(pos)),
                stop_color(pool, style, *color),
            )),
            SandStop::Hint(_) => None,
        })
        .collect();
    normalize_stops(raw)
}

fn stops_linear(
    pool: &StylePool,
    style: StyleId,
    stops: &[SandStop],
    line_length: f32,
) -> Vec<GradientStop> {
    collect_stops(pool, style, stops, |pos| match pos {
        StopPos::Lp(lp) => {
            let p = position_offset(pool, lp, line_length);
            if line_length > 0.0 {
                p / line_length
            } else {
                0.0
            }
        }
        StopPos::Angle(deg) => deg / 360.0,
    })
}

fn stops_conic(pool: &StylePool, style: StyleId, stops: &[SandStop]) -> Vec<GradientStop> {
    collect_stops(pool, style, stops, |pos| match pos {
        StopPos::Angle(deg) => deg / 360.0,
        StopPos::Lp(lp) => resolve_length(pool, lp, 360.0) / 360.0,
    })
}

fn gradient_space(space: ColorSpace) -> GradientSpace {
    match space {
        ColorSpace::Srgb => GradientSpace::Srgb,
        ColorSpace::Hsl => GradientSpace::Hsl,
        ColorSpace::Hwb => GradientSpace::Hwb,
        ColorSpace::Lab => GradientSpace::Lab,
        ColorSpace::Lch => GradientSpace::Lch,
        ColorSpace::Oklab => GradientSpace::Oklab,
        ColorSpace::Oklch => GradientSpace::Oklch,
        ColorSpace::DisplayP3 => GradientSpace::DisplayP3,
        ColorSpace::SrgbLinear | ColorSpace::DisplayP3Linear => GradientSpace::LinearSrgb,
        ColorSpace::A98Rgb => GradientSpace::A98Rgb,
        ColorSpace::ProphotoRgb => GradientSpace::ProphotoRgb,
        ColorSpace::Rec2020 => GradientSpace::Rec2020,
        ColorSpace::XyzD50 => GradientSpace::XyzD50,
        ColorSpace::XyzD65 => GradientSpace::XyzD65,
    }
}

fn line_degrees(dir: LineDir, width: f32, height: f32) -> f32 {
    match dir {
        LineDir::Angle(angle) => angle,
        LineDir::Side(SideDir::Top) => 0.0,
        LineDir::Side(SideDir::Right) => 90.0,
        LineDir::Side(SideDir::Bottom) => 180.0,
        LineDir::Side(SideDir::Left) => 270.0,
        LineDir::Side(SideDir::RightTop) => corner_direction_degrees(1.0, -1.0, width, height),
        LineDir::Side(SideDir::RightBottom) => corner_direction_degrees(1.0, 1.0, width, height),
        LineDir::Side(SideDir::LeftBottom) => corner_direction_degrees(-1.0, 1.0, width, height),
        LineDir::Side(SideDir::LeftTop) => corner_direction_degrees(-1.0, -1.0, width, height),
    }
}

fn extent_kind(extent: SandRadialExtent) -> RadialExtent {
    match extent {
        SandRadialExtent::ClosestSide => RadialExtent::ClosestSide,
        SandRadialExtent::ClosestCorner => RadialExtent::ClosestCorner,
        SandRadialExtent::FarthestSide => RadialExtent::FarthestSide,
        SandRadialExtent::FarthestCorner => RadialExtent::FarthestCorner,
    }
}

fn gradient_center(
    pool: &StylePool,
    rect: PhysicalRect,
    position: Option<(LengthPct, LengthPct)>,
) -> [f32; 2] {
    let (px, py) = position.unwrap_or((LengthPct::Pct(50.0), LengthPct::Pct(50.0)));
    [
        rect.x + position_offset(pool, px, rect.width),
        rect.y + position_offset(pool, py, rect.height),
    ]
}

/// Lower one Sand gradient image into a background layer that fills `geometry`.
pub(crate) fn gradient_layer(
    pool: &StylePool,
    style: StyleId,
    gradient: &BgImage,
    geometry: &LayerGeometry,
) -> BackgroundLayer {
    let rect = geometry.paint_rect;
    let (repeat, clip) = (geometry.repeat, Some(geometry.clip.clone()));
    match gradient {
        BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
            ..
        } => {
            let angle_deg = line_degrees(*dir, rect.width, rect.height);
            let (start, end) = crate::backgrounds_text::linear_gradient_endpoints(rect, angle_deg);
            let length = (end[0] - start[0]).hypot(end[1] - start[1]);
            BackgroundLayer::LinearGradient {
                rect,
                angle_deg,
                stops: stops_linear(pool, style, stops, length),
                space: gradient_space(interp.space),
                repeating: *repeating,
                repeat,
                clip,
            }
        }
        BgImage::RadialGradient {
            shape,
            position,
            stops,
            repeating,
            interp,
            ..
        } => {
            let center = gradient_center(pool, rect, *position);
            let [rx, ry] = match *shape {
                RadialShape::Circle(radius) => {
                    let r = resolve_length(pool, radius, 0.0).max(0.0);
                    [r, r]
                }
                RadialShape::Extent { circle, extent } => {
                    extent_radii(extent_kind(extent), center, rect, circle)
                }
                RadialShape::Ellipse(rx, ry) => [
                    resolve_length(pool, rx, rect.width).max(0.0),
                    resolve_length(pool, ry, rect.height).max(0.0),
                ],
            };
            BackgroundLayer::RadialGradient {
                rect,
                center,
                radii: [rx, ry],
                stops: stops_linear(pool, style, stops, rx),
                space: gradient_space(interp.space),
                repeating: *repeating,
                repeat,
                clip,
            }
        }
        BgImage::ConicGradient {
            from_deg,
            position,
            stops,
            repeating,
            interp,
        } => BackgroundLayer::ConicGradient {
            rect,
            center: gradient_center(pool, rect, *position),
            angle_deg: *from_deg,
            stops: stops_conic(pool, style, stops),
            space: gradient_space(interp.space),
            repeating: *repeating,
            repeat,
            clip,
        },
        _ => unreachable!("gradient_layer requires a gradient image"),
    }
}

#[inline(never)]
fn image_layer(
    pool: &StylePool,
    style: StyleId,
    image: &BgImage,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &dyn Fn(IntrinsicSize) -> LayerGeometry,
) -> Option<BackgroundLayer> {
    match image {
        BgImage::None | BgImage::Raw(_) | BgImage::ImageSet(_) | BgImage::CrossFade(_, _) => None,
        BgImage::Url(url) => {
            let (hash, width, height) =
                provider.and_then(|p| node.and_then(|n| p.background_image(n, url)))?;
            let g = geometry(IntrinsicSize::from_provider(width, height));
            if g.tile_size[0] <= 0.0 || g.tile_size[1] <= 0.0 {
                return None;
            }
            Some(BackgroundLayer::TiledImage {
                image_hash: hash,
                tile_size: PhysicalSize {
                    width: g.tile_size[0],
                    height: g.tile_size[1],
                },
                tile_position: PhysicalPoint {
                    x: g.tile_position[0],
                    y: g.tile_position[1],
                },
                repeat_x: g.repeat[0],
                repeat_y: g.repeat[1],
                clip: Some(g.clip),
            })
        }
        BgImage::LinearGradient { .. }
        | BgImage::RadialGradient { .. }
        | BgImage::ConicGradient { .. } => {
            let g = geometry(IntrinsicSize::None);
            if g.tile_size[0] <= 0.0 || g.tile_size[1] <= 0.0 {
                return None;
            }
            Some(gradient_layer(pool, style, image, &g))
        }
    }
}

/// Extract a Sand CSS image as one layer that fills `rect`, for a border-image source.
pub fn image_layer_filling(
    pool: &StylePool,
    style: StyleId,
    image: &BgImage,
    node: Option<NodeId>,
    rect: PhysicalRect,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BackgroundLayer> {
    image_layer(pool, style, image, node, provider, &|_| LayerGeometry {
        paint_rect: rect,
        tile_size: [rect.width, rect.height],
        tile_position: [rect.x, rect.y],
        repeat: [false, false],
        clip: ClipShape::Rect(rect),
        clip_rect: rect,
    })
}

/// The image of a list marker, which fills `rect`.
pub fn extract_marker_image_layer(
    pool: &StylePool,
    style: StyleId,
    node: NodeId,
    rect: PhysicalRect,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BackgroundLayer> {
    let ext = pool.get(style).ext;
    let image = match pool.ext_value(ext, PropertyId::ListStyleImage) {
        Some(ExtValue::Image(image)) => image.as_ref(),
        _ => return None,
    };
    image_layer_filling(pool, style, image, Some(node), rect, provider)
}

/// Whether a Sand computed style paints any background color or image.
pub fn has_background(pool: &StylePool, style: StyleId) -> bool {
    let paint = pool.paint(pool.get(style).paint);
    if !resolve_color(pool, style, paint.background_color).is_transparent() {
        return true;
    }
    pool.effects(paint.effects)
        .background_images
        .iter()
        .any(|image| !matches!(image, BgImage::None))
}

/// Whether any background layer clips to the text glyphs.
pub fn has_background_clip_text(pool: &StylePool, style: StyleId) -> bool {
    clip_layers(pool, style)
        .iter()
        .any(|clip| matches!(clip, Clip::Text))
}

/// Whether an opaque border-box background hides anything beneath the border shape.
pub fn background_covers_border_box(pool: &StylePool, style: StyleId) -> bool {
    let paint = pool.paint(pool.get(style).paint);
    if resolve_color(pool, style, paint.background_color).0[3] < 255 {
        return false;
    }
    let clip = clip_layers(pool, style)
        .last()
        .copied()
        .unwrap_or(Clip::BorderBox);
    matches!(clip, Clip::BorderBox)
}

/// Whether the background layer at `index` uses fixed attachment.
pub fn background_attachment_fixed(pool: &StylePool, style: StyleId, index: usize) -> bool {
    let fixed = map_prop(pool, style, PropertyId::BackgroundAttachment, |item| {
        Some(matches!(item, ExtValue::Keyword("fixed")))
    });
    nth_layer(&fixed, index).copied().unwrap_or(false)
}

/// The solid background-color layer of a box, or None when the color is transparent.
#[allow(clippy::too_many_arguments)]
pub fn solid_background_layer(
    pool: &StylePool,
    style: StyleId,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> Option<BackgroundLayer> {
    let solid = resolve_color(
        pool,
        style,
        pool.paint(pool.get(style).paint).background_color,
    );
    if solid.is_transparent() {
        return None;
    }
    let solid_clip = clip_layers(pool, style)
        .last()
        .copied()
        .unwrap_or(Clip::BorderBox);
    let clip = match solid_clip {
        Clip::BorderBox | Clip::PaddingBox | Clip::ContentBox => {
            let (rect, inset_edges, include_padding) = match solid_clip {
                Clip::BorderBox => (border_rect, PhysicalEdges::default(), false),
                Clip::PaddingBox => (padding_rect, border, false),
                _ => (content_rect, add_edges(border, padding), true),
            };
            let shapes = if radii.iter().any(|r| !r.is_zero()) {
                border_corner_shapes(pool, style)
            } else {
                [CornerShape::Round; 4]
            };
            if shapes
                .iter()
                .any(|shape| !matches!(shape, CornerShape::Round))
            {
                Some(ClipShape::Path(build_shaped_contour(
                    border_rect,
                    radii,
                    shapes,
                    inset_edges,
                )))
            } else if matches!(solid_clip, Clip::BorderBox) {
                None
            } else {
                Some(rounded_clip_shape(
                    rect,
                    inset_radii(radii, border, padding, include_padding),
                ))
            }
        }
        Clip::Text | Clip::BorderArea => None,
    };
    Some(BackgroundLayer::Solid { color: solid, clip })
}

#[allow(clippy::too_many_arguments)]
fn extract_image_layer(
    pool: &StylePool,
    style: StyleId,
    image: &BgImage,
    lists: &SandLayerLists,
    index: usize,
    node: Option<NodeId>,
    boxes: &BoxData,
    shapes: [CornerShape; 4],
    provider: Option<&dyn PaintResourceProvider>,
    fixed_viewport: Option<PhysicalRect>,
) -> Option<BackgroundLayer> {
    let geometry = |natural: IntrinsicSize| {
        let clip_kind = nth_layer(&lists.clip, index)
            .copied()
            .unwrap_or(Clip::BorderBox);
        let origin_kind = nth_layer(&lists.origin, index)
            .copied()
            .unwrap_or(BoxKind::PaddingBox);
        let size_spec = nth_layer(&lists.size, index)
            .cloned()
            .unwrap_or(SandSize::Auto);
        let repeat = nth_layer(&lists.repeat, index)
            .copied()
            .unwrap_or([true, true]);
        let size = |origin: [f32; 2]| resolve_sand_size(pool, &size_spec, origin);
        let position = |axis: usize, free: f32| {
            let list = if axis == 0 {
                &lists.position_x
            } else {
                &lists.position_y
            };
            nth_layer(list, index).map_or(0.0, |lp| position_offset(pool, *lp, free))
        };
        layer_geometry_of(
            clip_kind.layer_box(),
            origin_kind,
            &size,
            repeat,
            &position,
            boxes.border_rect,
            boxes.padding_rect,
            boxes.content_rect,
            boxes.radii,
            shapes,
            boxes.border,
            boxes.padding,
            natural,
            fixed_viewport,
        )
    };
    image_layer(pool, style, image, node, provider, &geometry)
}

#[allow(clippy::too_many_arguments)]
fn extract_layers(
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
    boxes: &BoxData,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
    text_clip: bool,
) -> Vec<BackgroundLayer> {
    let clips = clip_layers(pool, style);
    let solid_clip = clips.last().copied().unwrap_or(Clip::BorderBox);
    let solid_layer = if matches!(solid_clip, Clip::Text) == text_clip {
        solid_background_layer(
            pool,
            style,
            boxes.border_rect,
            boxes.padding_rect,
            boxes.content_rect,
            boxes.radii,
            boxes.border,
            boxes.padding,
        )
    } else {
        None
    };
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    let images = effects.background_images.as_slice();
    let plain_images = match images {
        [] => true,
        [image] => matches!(image, BgImage::None),
        _ => false,
    };
    if plain_images {
        return solid_layer.into_iter().collect();
    }
    let lists = SandLayerLists::read(pool, style);
    let shapes = border_corner_shapes(pool, style);
    let mut layers: Vec<BackgroundLayer> = solid_layer.into_iter().collect();
    for index in (0..images.len()).rev() {
        let image = &images[index];
        if matches!(image, BgImage::None) {
            continue;
        }
        let clip_kind = nth_layer(&lists.clip, index)
            .copied()
            .unwrap_or(Clip::BorderBox);
        if matches!(clip_kind, Clip::Text) != text_clip {
            continue;
        }
        let fixed_viewport = if background_attachment_fixed(pool, style, index) {
            viewport_rect
        } else {
            None
        };
        if let Some(layer) = extract_image_layer(
            pool,
            style,
            image,
            &lists,
            index,
            node,
            boxes,
            shapes,
            provider,
            fixed_viewport,
        ) {
            layers.push(layer);
        }
    }
    layers
}

fn box_data(
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> BoxData {
    BoxData {
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    }
}

/// Extract all Sand background layers bottom-to-top for a box.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_layers(
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Vec<BackgroundLayer> {
    let boxes = box_data(
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    );
    extract_layers(pool, style, node, &boxes, provider, None, false)
}

/// Extract Sand background layers with a viewport rect for fixed-attachment layers.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_layers_with_viewport(
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
) -> Vec<BackgroundLayer> {
    let boxes = box_data(
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    );
    extract_layers(pool, style, node, &boxes, provider, viewport_rect, false)
}

/// Extract only the Sand background layers whose `background-clip` is `text`.
#[allow(clippy::too_many_arguments)]
pub fn extract_background_clip_text_layers(
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
    viewport_rect: Option<PhysicalRect>,
) -> Vec<BackgroundLayer> {
    let boxes = box_data(
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    );
    extract_layers(pool, style, node, &boxes, provider, viewport_rect, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sand_style::test_support::{stylo, with_sand};
    use crate::style_extract as sx;
    use style::properties::ComputedValues;

    const BORDER_RECT: PhysicalRect = PhysicalRect {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 100.0,
    };
    const PADDING_RECT: PhysicalRect = PhysicalRect {
        x: 15.0,
        y: 25.0,
        width: 190.0,
        height: 90.0,
    };
    const CONTENT_RECT: PhysicalRect = PhysicalRect {
        x: 22.0,
        y: 32.0,
        width: 176.0,
        height: 76.0,
    };
    const BORDER: PhysicalEdges = PhysicalEdges {
        top: 5.0,
        right: 5.0,
        bottom: 5.0,
        left: 5.0,
    };
    const PADDING: PhysicalEdges = PhysicalEdges {
        top: 7.0,
        right: 7.0,
        bottom: 7.0,
        left: 7.0,
    };
    const RADII: [CornerRadius; 4] = [
        CornerRadius::new(12.0, 8.0),
        CornerRadius::new(4.0, 4.0),
        CornerRadius::new(0.0, 0.0),
        CornerRadius::new(6.0, 10.0),
    ];
    const VIEWPORT: PhysicalRect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 320.0,
        height: 240.0,
    };

    fn push_token(token: &mut String, shape: &mut String, nums: &mut Vec<f32>) {
        if token.is_empty() {
            return;
        }
        match token.parse::<f32>() {
            Ok(number) => {
                nums.push(number);
                shape.push('#');
            }
            Err(_) => shape.push_str(token),
        }
        token.clear();
    }

    fn debug_parts(value: &impl std::fmt::Debug) -> (String, Vec<f32>) {
        let (mut shape, mut nums, mut token) = (String::new(), Vec::new(), String::new());
        for ch in format!("{value:?}").chars() {
            if ch.is_ascii_digit() || matches!(ch, '.' | '-') {
                token.push(ch);
                continue;
            }
            push_token(&mut token, &mut shape, &mut nums);
            shape.push(ch);
        }
        push_token(&mut token, &mut shape, &mut nums);
        (shape, nums)
    }

    fn assert_layers(actual: &[BackgroundLayer], expected: &[BackgroundLayer], css: &str) {
        assert_eq!(
            actual.len(),
            expected.len(),
            "{css}: {actual:?} != {expected:?}"
        );
        for (a, e) in actual.iter().zip(expected) {
            let (ashape, anums) = debug_parts(a);
            let (eshape, enums) = debug_parts(e);
            assert_eq!(ashape, eshape, "{css}: {a:?} != {e:?}");
            assert_eq!(anums.len(), enums.len(), "{css}: {a:?} != {e:?}");
            for (x, y) in anums.iter().zip(&enums) {
                assert!((x - y).abs() <= 1e-3, "{css}: {a:?} != {e:?}");
            }
        }
    }

    fn option_slice(layer: &Option<BackgroundLayer>) -> &[BackgroundLayer] {
        match layer {
            Some(layer) => std::slice::from_ref(layer),
            None => &[],
        }
    }

    fn stylo_all(
        cv: &ComputedValues,
        node: NodeId,
    ) -> (
        [Vec<BackgroundLayer>; 3],
        [Option<BackgroundLayer>; 2],
        [bool; 5],
    ) {
        let view = Some(VIEWPORT);
        (
            [
                sx::extract_background_layers(
                    cv,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                ),
                sx::extract_background_layers_with_viewport(
                    cv,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                    view,
                ),
                sx::extract_background_clip_text_layers(
                    cv,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                    view,
                ),
            ],
            [
                sx::solid_background_layer(
                    cv,
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                ),
                sx::extract_marker_image_layer(cv, node, BORDER_RECT, &sx::current_color(cv), None),
            ],
            [
                sx::has_background(cv),
                sx::has_background_clip_text(cv),
                sx::background_covers_border_box(cv),
                sx::background_attachment_fixed(cv, 0),
                sx::background_attachment_fixed(cv, 1),
            ],
        )
    }

    fn sand_all(
        pool: &StylePool,
        style: StyleId,
        node: NodeId,
    ) -> (
        [Vec<BackgroundLayer>; 3],
        [Option<BackgroundLayer>; 2],
        [bool; 5],
    ) {
        let view = Some(VIEWPORT);
        (
            [
                extract_background_layers(
                    pool,
                    style,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                ),
                extract_background_layers_with_viewport(
                    pool,
                    style,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                    view,
                ),
                extract_background_clip_text_layers(
                    pool,
                    style,
                    Some(node),
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                    None,
                    view,
                ),
            ],
            [
                solid_background_layer(
                    pool,
                    style,
                    BORDER_RECT,
                    PADDING_RECT,
                    CONTENT_RECT,
                    RADII,
                    BORDER,
                    PADDING,
                ),
                extract_marker_image_layer(pool, style, node, BORDER_RECT, None),
            ],
            [
                has_background(pool, style),
                has_background_clip_text(pool, style),
                background_covers_border_box(pool, style),
                background_attachment_fixed(pool, style, 0),
                background_attachment_fixed(pool, style, 1),
            ],
        )
    }

    fn check(css: &str) {
        let (doc, cv) = stylo(css);
        let node = doc.root();
        let (stylo_sets, stylo_opts, stylo_bools) = stylo_all(&cv, node);
        with_sand(css, |pool, style| {
            let (sand_sets, sand_opts, sand_bools) = sand_all(pool, style, node);
            assert_eq!(sand_bools, stylo_bools, "{css}");
            for (a, e) in sand_sets.iter().zip(&stylo_sets) {
                assert_layers(a, e, css);
            }
            for (a, e) in sand_opts.iter().zip(&stylo_opts) {
                assert_layers(option_slice(a), option_slice(e), css);
            }
        });
    }

    /// Stylo drops `border-area`, which Chrome 159 supports, so this has no Stylo side.
    #[test]
    fn a_border_area_background_does_not_cover_the_border_box() {
        for (clip, covers) in [("border-area", false), ("border-box", true)] {
            let css = format!("background-color: red; background-clip: {clip}");
            with_sand(&css, |pool, style| {
                assert_eq!(background_covers_border_box(pool, style), covers, "{css}");
            });
        }
    }

    #[test]
    fn sand_backgrounds_match_stylo() {
        let cases = [
            "background-color: red",
            "background-color: rgb(10 20 30 / 50%)",
            "background-image: linear-gradient(red, blue)",
            "background-image: linear-gradient(to right top, red 10%, blue 90%)",
            "background-image: linear-gradient(to left bottom, red, blue)",
            "background-image: linear-gradient(to left top, red, blue)",
            "background-image: linear-gradient(45deg, currentcolor, blue)",
            "background-image: linear-gradient(red, 30%, blue)",
            "background-image: repeating-linear-gradient(90deg, red 0 10px, blue 20px)",
            "background-image: radial-gradient(circle, red, blue)",
            "background-image: radial-gradient(circle closest-side at 25% 75%, red, blue)",
            "background-image: radial-gradient(circle farthest-corner at 25% 75%, red, blue)",
            "background-image: radial-gradient(ellipse closest-corner at 25% 75%, red, blue)",
            "background-image: radial-gradient(ellipse farthest-side at right bottom, red, blue)",
            "background-image: radial-gradient(50px 30px at calc(10px + 5%) center, red, blue)",
            "background-image: radial-gradient(20px at 30% 70%, red, blue)",
            "background-image: conic-gradient(from 45deg at 30% 70%, red 0deg, blue 90deg)",
            "background-image: conic-gradient(red, 10%, blue)",
            "background-image: repeating-conic-gradient(red 0%, blue 25%)",
            "background-image: linear-gradient(red, blue), url(a.png)",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-size: cover; background-position: right bottom; background-repeat: no-repeat",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-size: 50px, contain; background-position: 10% 20%, calc(50% + 5px) 30px; background-repeat: repeat-x, space round",
            "background-image: linear-gradient(red, blue); background-size: cover",
            "background-image: linear-gradient(red, blue); background-size: contain",
            "background-image: linear-gradient(red, blue); background-size: auto",
            "background-image: linear-gradient(red, blue); background-size: auto 30px",
            "background-image: linear-gradient(red, blue); background-size: 40px",
            "background-image: linear-gradient(red, blue); background-size: 50% 25%",
            "background-image: linear-gradient(red, blue); background-position: right bottom",
            "background-image: linear-gradient(red, blue); background-position: calc(10px + 5%) calc(50% - 10px)",
            "background-image: linear-gradient(red, blue); background-clip: border-box; background-origin: border-box",
            "background-image: linear-gradient(red, blue); background-clip: padding-box; background-origin: padding-box",
            "background-image: linear-gradient(red, blue); background-clip: content-box; background-origin: content-box",
            "background-image: linear-gradient(red, blue); background-clip: text",
            "background-image: linear-gradient(red, blue); background-clip: border-area",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-clip: content-box, text; background-origin: border-box, content-box",
            "background-color: red; background-clip: text",
            "background-color: red; background-clip: padding-box",
            "background-color: red; background-clip: content-box",
            "background-image: linear-gradient(red, blue); background-attachment: fixed",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-attachment: fixed, scroll",
            "border-radius: 12px 4px; background-image: linear-gradient(red, blue)",
            "border-radius: 12px; corner-shape: squircle; background-image: linear-gradient(red, blue)",
            "border-radius: 12px; corner-shape: bevel; background-color: red",
            "list-style-image: linear-gradient(red, blue)",
        ];
        for css in cases {
            check(css);
        }
    }
}

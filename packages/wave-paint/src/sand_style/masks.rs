// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Masks and border-image from a Sand computed style, sharing the Stylo paint code.

use sand::computed::bg_filters::BgImage;
use sand::computed::{LengthPct, StyleId, StylePool};
use sand::properties::ext::{ExtValue, Sep};
use sand::properties::PropertyId;
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};

use super::backgrounds::{
    clip_box_kind, gradient_layer, image_layer_filling, length_item, map_prop, origin_keyword,
    position_offset, repeat_layer, resolve_sand_size, size_layer, SandSize,
};
use super::resolve_length;
use crate::backgrounds_text::BackgroundLayer;
use crate::border_image::{border_image_spec, source_from_layer, BorderImageSpec, RepeatMode, Source};
use crate::borders_shadows::{CornerRadius, CornerShape};
use crate::effects_replaced::{MaskCompositeKind, MaskLayerSpec, MaskModeKind, MaskSpec};
use crate::style_extract::{
    layer_geometry_of, nth_layer, rounded_clip_shape, BoxKind, IntrinsicSize, LayerGeometry,
};
use crate::{rect, PaintResourceProvider};

fn keyword_prop<T>(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    map: impl Fn(&str) -> Option<T>,
) -> Vec<T> {
    map_prop(pool, style, prop, |item| match item {
        ExtValue::Keyword(word) => map(word),
        _ => None,
    })
}

fn mask_image_item(value: &ExtValue) -> Option<BgImage> {
    match value {
        ExtValue::Image(image) => Some(image.as_ref().clone()),
        _ => None,
    }
}

fn mask_clip_kind(word: &str) -> Option<BoxKind> {
    match word {
        "fill-box" | "stroke-box" | "view-box" | "no-clip" => Some(BoxKind::BorderBox),
        _ => clip_box_kind(word),
    }
}

fn mask_origin_kind(word: &str) -> Option<BoxKind> {
    match word {
        "fill-box" | "stroke-box" | "view-box" => Some(BoxKind::BorderBox),
        _ => origin_keyword(word),
    }
}

fn mask_mode_keyword(word: &str) -> Option<MaskModeKind> {
    Some(match word {
        "luminance" => MaskModeKind::Luminance,
        "alpha" | "match-source" => MaskModeKind::Alpha,
        _ => return None,
    })
}

fn mask_composite_keyword(word: &str) -> Option<MaskCompositeKind> {
    Some(match word {
        "add" => MaskCompositeKind::Add,
        "subtract" => MaskCompositeKind::Subtract,
        "intersect" => MaskCompositeKind::Intersect,
        "exclude" => MaskCompositeKind::Exclude,
        _ => return None,
    })
}

struct MaskLists {
    images: Vec<BgImage>,
    clip: Vec<BoxKind>,
    origin: Vec<BoxKind>,
    size: Vec<SandSize>,
    repeat: Vec<[bool; 2]>,
    position_x: Vec<LengthPct>,
    position_y: Vec<LengthPct>,
    mode: Vec<MaskModeKind>,
    composite: Vec<MaskCompositeKind>,
}

impl MaskLists {
    fn read(pool: &StylePool, style: StyleId) -> Self {
        Self {
            images: map_prop(pool, style, PropertyId::MaskImage, mask_image_item),
            clip: keyword_prop(pool, style, PropertyId::MaskClip, mask_clip_kind),
            origin: keyword_prop(pool, style, PropertyId::MaskOrigin, mask_origin_kind),
            size: map_prop(pool, style, PropertyId::MaskSize, size_layer),
            repeat: map_prop(pool, style, PropertyId::MaskRepeat, repeat_layer),
            position_x: map_prop(pool, style, PropertyId::MaskPositionX, length_item),
            position_y: map_prop(pool, style, PropertyId::MaskPositionY, length_item),
            mode: keyword_prop(pool, style, PropertyId::MaskMode, mask_mode_keyword),
            composite: keyword_prop(
                pool,
                style,
                PropertyId::MaskComposite,
                mask_composite_keyword,
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mask_geometry(
    pool: &StylePool,
    lists: &MaskLists,
    index: usize,
    natural: IntrinsicSize,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> LayerGeometry {
    let size_spec = nth_layer(&lists.size, index).unwrap_or(&SandSize::Auto);
    let size = |origin: [f32; 2]| resolve_sand_size(pool, size_spec, origin);
    let position = |axis: usize, free: f32| {
        let list = if axis == 0 {
            &lists.position_x
        } else {
            &lists.position_y
        };
        nth_layer(list, index).map_or(0.0, |lp| position_offset(pool, *lp, free))
    };
    layer_geometry_of(
        nth_layer(&lists.clip, index)
            .copied()
            .unwrap_or(BoxKind::BorderBox),
        nth_layer(&lists.origin, index)
            .copied()
            .unwrap_or(BoxKind::BorderBox),
        &size,
        nth_layer(&lists.repeat, index)
            .copied()
            .unwrap_or([true, true]),
        &position,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        [CornerShape::Round; 4],
        border,
        padding,
        natural,
        None,
    )
}

/// Whether a Sand style carries any non-`none` CSS `mask-image` layer.
#[must_use]
pub fn has_mask_image(pool: &StylePool, style: StyleId) -> bool {
    let images = map_prop(pool, style, PropertyId::MaskImage, mask_image_item);
    !images.is_empty() && images.iter().any(|image| !matches!(image, BgImage::None))
}

#[inline(never)]
fn mask_image_natural(
    image: &BgImage,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
) -> IntrinsicSize {
    let BgImage::Url(url) = image else {
        return IntrinsicSize::None;
    };
    let (Some(provider), Some(node)) = (provider, node) else {
        return IntrinsicSize::None;
    };
    let Some((_, width, height)) = provider.background_image(node, url) else {
        return IntrinsicSize::None;
    };
    if width > 0.0 && height > 0.0 {
        IntrinsicSize::Size([width, height])
    } else {
        IntrinsicSize::None
    }
}

#[inline(never)]
fn mask_image_source(
    pool: &StylePool,
    style: StyleId,
    image: &BgImage,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &LayerGeometry,
) -> Option<BackgroundLayer> {
    match image {
        BgImage::None | BgImage::Raw(_) | BgImage::ImageSet(_) | BgImage::CrossFade(_, _) => None,
        BgImage::Url(url) => {
            let (hash, _, _) =
                provider.and_then(|p| node.and_then(|n| p.background_image(n, url)))?;
            if geometry.tile_size[0] <= 0.0 || geometry.tile_size[1] <= 0.0 {
                return None;
            }
            Some(BackgroundLayer::TiledImage {
                image_hash: hash,
                tile_size: PhysicalSize {
                    width: geometry.tile_size[0],
                    height: geometry.tile_size[1],
                },
                tile_position: PhysicalPoint {
                    x: geometry.tile_position[0],
                    y: geometry.tile_position[1],
                },
                repeat_x: geometry.repeat[0],
                repeat_y: geometry.repeat[1],
                clip: Some(geometry.clip.clone()),
            })
        }
        BgImage::LinearGradient { .. }
        | BgImage::RadialGradient { .. }
        | BgImage::ConicGradient { .. } => {
            let rect = geometry.paint_rect;
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return None;
            }
            Some(gradient_layer(pool, style, image, geometry))
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn extract_mask_layers(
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
) -> Option<MaskSpec> {
    let lists = MaskLists::read(pool, style);
    let mut layers = Vec::with_capacity(lists.images.len());
    for (index, image) in lists.images.iter().enumerate() {
        let natural = mask_image_natural(image, node, provider);
        let geometry = mask_geometry(
            pool,
            &lists,
            index,
            natural,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            border,
            padding,
        );
        let source = mask_image_source(pool, style, image, node, provider, &geometry);
        layers.push(MaskLayerSpec {
            clip: geometry.clip,
            clip_rect: geometry.clip_rect,
            mode: nth_layer(&lists.mode, index)
                .copied()
                .unwrap_or(MaskModeKind::Alpha),
            composite: nth_layer(&lists.composite, index)
                .copied()
                .unwrap_or(MaskCompositeKind::Add),
            source,
        });
    }
    Some(MaskSpec {
        clip: rounded_clip_shape(border_rect, radii),
        border_rect,
        layers,
    })
}

/// Resolve the element's CSS mask into concrete layers for painting.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn extract_mask_spec(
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
) -> Option<MaskSpec> {
    if !has_mask_image(pool, style) {
        return None;
    }
    extract_mask_layers(
        pool,
        style,
        node,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
        provider,
    )
}

fn border_image_image(pool: &StylePool, style: StyleId) -> Option<&BgImage> {
    match pool.ext_value(pool.get(style).ext, PropertyId::BorderImageSource) {
        Some(ExtValue::Image(image)) => Some(image.as_ref()),
        _ => None,
    }
}

/// Whether a Sand style has a `border-image-source` that replaces its border styles.
pub fn has_border_image_source(pool: &StylePool, style: StyleId) -> bool {
    border_image_image(pool, style).is_some_and(|image| !matches!(image, BgImage::None))
}

fn expand_sides<T: Copy>(sides: &[T]) -> Option<[T; 4]> {
    Some(match sides {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

fn space_items(value: &ExtValue) -> Vec<&ExtValue> {
    match value {
        ExtValue::List {
            sep: Sep::Space,
            items,
        } => items.iter().collect(),
        other => vec![other],
    }
}

fn rect_sides(value: Option<&ExtValue>) -> Option<[Option<&ExtValue>; 4]> {
    let Some(value) = value else {
        return Some([None; 4]);
    };
    Some(expand_sides(&space_items(value))?.map(Some))
}

fn resolve_outset_side(side: Option<&ExtValue>, border_width: f32) -> Option<f32> {
    let resolved = match side {
        None => 0.0,
        Some(ExtValue::Number(number)) => number * border_width,
        Some(ExtValue::Px(px)) => *px,
        Some(_) => return None,
    };
    Some(if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    })
}

fn resolve_slice_side(side: Option<&ExtValue>, basis: f32) -> Option<f32> {
    let resolved = match side {
        None => basis,
        Some(ExtValue::Number(number)) => *number,
        Some(ExtValue::Percent(percent)) => percent / 100.0 * basis,
        Some(_) => return None,
    };
    Some(if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    })
}

fn resolve_width_side(
    pool: &StylePool,
    side: Option<&ExtValue>,
    border_width: f32,
    basis: f32,
) -> Option<f32> {
    let resolved = match side {
        None => border_width,
        Some(ExtValue::Keyword("auto")) => border_width,
        Some(ExtValue::Number(number)) => number * border_width,
        Some(ExtValue::LengthPct(lp)) => resolve_length(pool, *lp, basis.max(0.0)),
        Some(_) => return None,
    };
    Some(if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    })
}

fn repeat_mode_keyword(word: &str) -> Option<RepeatMode> {
    Some(match word {
        "stretch" => RepeatMode::Stretch,
        "repeat" => RepeatMode::Repeat,
        "round" => RepeatMode::Round,
        "space" => RepeatMode::Space,
        _ => return None,
    })
}

fn repeat_modes(value: Option<&ExtValue>) -> Option<[RepeatMode; 2]> {
    let Some(value) = value else {
        return Some([RepeatMode::Stretch, RepeatMode::Stretch]);
    };
    match value {
        ExtValue::Keyword(word) => repeat_mode_keyword(word).map(|mode| [mode, mode]),
        ExtValue::List {
            sep: Sep::Space,
            items,
        } if items.len() == 2 => {
            let axis = |item: &ExtValue| match item {
                ExtValue::Keyword(word) => repeat_mode_keyword(word),
                _ => None,
            };
            Some([axis(items.first()?)?, axis(items.get(1)?)?])
        }
        _ => None,
    }
}

fn slice_sides(value: Option<&ExtValue>) -> Option<([Option<&ExtValue>; 4], bool)> {
    let Some(value) = value else {
        return Some(([None; 4], false));
    };
    let mut sides = Vec::new();
    let mut fill = false;
    for item in space_items(value) {
        match item {
            ExtValue::Keyword("fill") => fill = true,
            other => sides.push(other),
        }
    }
    Some((expand_sides(&sides)?.map(Some), fill))
}

fn border_image_source(
    pool: &StylePool,
    style: StyleId,
    image: &BgImage,
    node: Option<NodeId>,
    area: PhysicalRect,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<(Source, PhysicalRect)> {
    match image {
        BgImage::Url(url) => {
            let (hash, width, height) =
                provider.and_then(|p| node.and_then(|n| p.background_image(n, url)))?;
            if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
                return None;
            }
            let source = Source::Image {
                hash,
                size: [width, height],
            };
            Some((source, rect(0.0, 0.0, width, height)))
        }
        image => {
            let layer = image_layer_filling(pool, style, image, node, area, provider)?;
            let source = source_from_layer(layer)?;
            Some((source, area))
        }
    }
}

/// Resolve the border image of a Sand style into the shared paint spec.
#[allow(clippy::too_many_arguments)]
pub fn extract_border_image(
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    border: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BorderImageSpec> {
    let image = border_image_image(pool, style)?;
    if matches!(image, BgImage::None) {
        return None;
    }
    let ext = pool.get(style).ext;
    let widths = [border.top, border.right, border.bottom, border.left];
    let outset = rect_sides(pool.ext_value(ext, PropertyId::BorderImageOutset))?;
    let out = [
        resolve_outset_side(outset[0], widths[0])?,
        resolve_outset_side(outset[1], widths[1])?,
        resolve_outset_side(outset[2], widths[2])?,
        resolve_outset_side(outset[3], widths[3])?,
    ];
    let area = rect(
        bounds.x - out[3],
        bounds.y - out[0],
        bounds.width + out[3] + out[1],
        bounds.height + out[0] + out[2],
    );
    if !(area.width.is_finite() && area.height.is_finite())
        || area.width <= 0.0
        || area.height <= 0.0
    {
        return None;
    }
    let (source, source_rect) = border_image_source(pool, style, image, node, area, provider)?;
    let (slice, fill) = slice_sides(pool.ext_value(ext, PropertyId::BorderImageSlice))?;
    let raw_slice = [
        resolve_slice_side(slice[0], source_rect.height)?,
        resolve_slice_side(slice[1], source_rect.width)?,
        resolve_slice_side(slice[2], source_rect.height)?,
        resolve_slice_side(slice[3], source_rect.width)?,
    ];
    let width_items = rect_sides(pool.ext_value(ext, PropertyId::BorderImageWidth))?;
    let raw_widths = [
        resolve_width_side(pool, width_items[0], widths[0], area.height)?,
        resolve_width_side(pool, width_items[1], widths[1], area.width)?,
        resolve_width_side(pool, width_items[2], widths[2], area.height)?,
        resolve_width_side(pool, width_items[3], widths[3], area.width)?,
    ];
    let repeat = repeat_modes(pool.ext_value(ext, PropertyId::BorderImageRepeat))?;
    Some(border_image_spec(
        source,
        source_rect,
        area,
        raw_slice,
        raw_widths,
        repeat,
        fill,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::border_image::{
        has_border_image_source as stylo_has_border_image_source, resolve_border_image,
    };
    use crate::effects_replaced::{
        extract_mask_spec as stylo_extract_mask_spec, has_mask_image as stylo_has_mask_image,
    };
    use crate::sand_style::test_support::{stylo, with_sand};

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

    fn assert_debug(actual: &impl std::fmt::Debug, expected: &impl std::fmt::Debug, css: &str) {
        let (ashape, anums) = debug_parts(actual);
        let (eshape, enums) = debug_parts(expected);
        assert_eq!(ashape, eshape, "{css}: {actual:?} != {expected:?}");
        assert_eq!(
            anums.len(),
            enums.len(),
            "{css}: {actual:?} != {expected:?}"
        );
        for (x, y) in anums.iter().zip(&enums) {
            assert!((x - y).abs() <= 1e-3, "{css}: {actual:?} != {expected:?}");
        }
    }

    fn check_mask(css: &str) {
        let (doc, cv) = stylo(css);
        let node = doc.root();
        let stylo_has = stylo_has_mask_image(&cv);
        let stylo_spec = stylo_extract_mask_spec(
            &cv,
            Some(node),
            BORDER_RECT,
            PADDING_RECT,
            CONTENT_RECT,
            RADII,
            BORDER,
            PADDING,
            None,
        );
        with_sand(css, |pool, style| {
            assert_eq!(has_mask_image(pool, style), stylo_has, "{css}");
            let sand_spec = extract_mask_spec(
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
            );
            match (&sand_spec, &stylo_spec) {
                (Some(sand), Some(stylo)) => assert_debug(sand, stylo, css),
                (None, None) => {}
                _ => panic!("{css}: {sand_spec:?} != {stylo_spec:?}"),
            }
        });
    }

    fn check_border_image(css: &str) {
        let (doc, cv) = stylo(css);
        let node = doc.root();
        let stylo_has = stylo_has_border_image_source(&cv);
        let stylo_spec = resolve_border_image(&cv, Some(node), BORDER_RECT, BORDER, None);
        with_sand(css, |pool, style| {
            assert_eq!(has_border_image_source(pool, style), stylo_has, "{css}");
            let sand_spec =
                extract_border_image(pool, style, Some(node), BORDER_RECT, BORDER, None);
            match (&sand_spec, &stylo_spec) {
                (Some(sand), Some(stylo)) => assert_debug(sand, stylo, css),
                (None, None) => {}
                _ => panic!("{css}: {sand_spec:?} != {stylo_spec:?}"),
            }
        });
    }

    #[test]
    fn sand_masks_match_stylo() {
        let cases = [
            "mask-image: none",
            "mask-image: linear-gradient(red, blue)",
            "mask-image: linear-gradient(red, blue); mask-mode: luminance",
            "mask-image: linear-gradient(red, blue); mask-mode: alpha",
            "mask-image: linear-gradient(red, blue), linear-gradient(lime, black); mask-composite: subtract, intersect",
            "mask-image: linear-gradient(red, blue), linear-gradient(lime, black); mask-mode: alpha, luminance; mask-composite: add, exclude",
            "mask-image: linear-gradient(red, blue), none",
            "mask-image: linear-gradient(red, blue); mask-size: 50px 30px; mask-position: 10px 20px; mask-repeat: no-repeat",
            "mask-image: linear-gradient(red, blue); mask-size: cover; mask-repeat: repeat-x",
            "mask-image: linear-gradient(red, blue); mask-size: contain; mask-repeat: space round",
            "mask-image: linear-gradient(red, blue); mask-size: auto 30px; mask-position: right bottom",
            "mask-image: linear-gradient(red, blue); mask-size: 50% 25%; mask-position: calc(10px + 5%) calc(50% - 10px)",
            "mask-image: linear-gradient(red, blue); mask-clip: padding-box; mask-origin: content-box",
            "mask-image: linear-gradient(red, blue); mask-clip: content-box; mask-origin: padding-box",
            "mask-image: linear-gradient(red, blue); mask-clip: border-box; mask-origin: border-box",
            "mask-image: radial-gradient(circle closest-side at 25% 75%, red, blue)",
            "mask-image: radial-gradient(ellipse farthest-corner at 25% 75%, red, blue)",
            "mask-image: conic-gradient(from 45deg at 30% 70%, red 0deg, blue 90deg)",
            "mask-image: url(a.png)",
            "mask-image: linear-gradient(red, blue); border-radius: 12px 4px",
        ];
        for css in cases {
            check_mask(css);
        }
    }

    #[test]
    fn sand_border_image_matches_stylo() {
        let cases = [
            "border-image-source: none",
            "border-image-source: linear-gradient(red, blue)",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 30%",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 10 20 fill",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 10% 20% 30% 40%",
            "border-image-source: linear-gradient(red, blue); border-image-width: 2px 10% 3 auto",
            "border-image-source: linear-gradient(red, blue); border-image-width: 2",
            "border-image-source: linear-gradient(red, blue); border-image-outset: 1px 2",
            "border-image-source: linear-gradient(red, blue); border-image-repeat: round space",
            "border-image-source: linear-gradient(red, blue); border-image-repeat: round",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 50% 10%; border-image-width: 5px; border-image-outset: 2px; border-image-repeat: repeat",
            "border-image-source: url(a.png)",
            "border-image-source: conic-gradient(from 45deg, red, blue); border-image-slice: 20%",
        ];
        for css in cases {
            check_border_image(css);
        }
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG attribute text and style stamps read from a Sand computed style.

use kurbo::{Affine, Vec2};
use sand::computed::shadows_transforms::compose_2d_matrix;
use sand::computed::{BlendMode, ColorRef, DisplayMode, LengthPct, StyleId, StylePool, Visibility};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::values::color::ColorSpace;
use wave_dom::element::{ElementData, NamespaceId};
use wave_dom::{Document, NodeId};

/// The kind of an SVG `fill` or `stroke` value, read from Sand's `ExtValue`.
#[derive(Clone, Debug)]
pub enum PaintKind {
    None,
    ContextFill,
    ContextStroke,
    Url(String),
    CurrentColor,
    Color(ColorRef),
}

/// Parse a `fill` or `stroke` value; `None` stands for the property's initial value.
fn paint_kind(value: Option<&ExtValue>) -> Option<PaintKind> {
    Some(match value? {
        ExtValue::Keyword("none") => PaintKind::None,
        ExtValue::Keyword("context-fill") => PaintKind::ContextFill,
        ExtValue::Keyword("context-stroke") => PaintKind::ContextStroke,
        ExtValue::Url(url) => PaintKind::Url(url.to_string()),
        ExtValue::List { items, .. } => match items.as_ref() {
            [ExtValue::Url(url), _] => PaintKind::Url(url.to_string()),
            _ => return None,
        },
        ExtValue::Color(color) if color.is_current() => PaintKind::CurrentColor,
        ExtValue::Color(color) => PaintKind::Color(*color),
        _ => return None,
    })
}

/// The `fill` value of `style`.
pub fn fill_kind(pool: &StylePool, style: StyleId) -> PaintKind {
    let ext = pool.get(style).ext;
    paint_kind(pool.ext_value(ext, PropertyId::Fill)).unwrap_or(PaintKind::Color(ColorRef::BLACK))
}

/// The `stroke` value of `style`.
pub fn stroke_kind(pool: &StylePool, style: StyleId) -> PaintKind {
    let ext = pool.get(style).ext;
    paint_kind(pool.ext_value(ext, PropertyId::Stroke)).unwrap_or(PaintKind::None)
}

fn current_color(pool: &StylePool, style: StyleId) -> ColorRef {
    pool.paint(pool.get(style).paint).color
}

fn same_color(pool: &StylePool, a: ColorRef, b: ColorRef) -> bool {
    pool.color(a) == pool.color(b)
}

/// The value of custom property `name` on `style`.
pub fn custom_property_value(pool: &StylePool, style: StyleId, name: &str) -> Option<String> {
    if !name.starts_with("--") {
        return None;
    }
    let atom = pool.lookup_atom(name)?;
    let value = pool.get_custom_prop(pool.get(style).custom_props, atom)?;
    Some(value.to_owned())
}

/// Substitute `var()` references in `input` from `style`'s custom properties.
pub fn substitute_css_vars(input: &str, pool: &StylePool, style: StyleId) -> Option<String> {
    substitute_css_vars_bounded(input, pool, style, 0)
}

fn substitute_css_vars_bounded(
    input: &str,
    pool: &StylePool,
    style: StyleId,
    depth: usize,
) -> Option<String> {
    if depth >= MAX_VAR_DEPTH || input.len() > MAX_VAR_OUTPUT_BYTES {
        return None;
    }
    if !input.contains("var(") {
        return Some(input.to_string());
    }
    let mut out = String::new();
    let mut rest = input;
    while let Some(position) = rest.find("var(") {
        out.push_str(&rest[..position]);
        if out.len() > MAX_VAR_OUTPUT_BYTES {
            return None;
        }
        let after = &rest[position + 4..];
        let end = find_closing_paren(after)?;
        let inner = &after[..end];
        let (name, fallback) = split_var_arguments(inner);
        let resolved = custom_property_value(pool, style, name.trim()).or_else(|| {
            let fallback = fallback?.trim();
            substitute_css_vars_bounded(fallback, pool, style, depth + 1)
        })?;
        if out.len().saturating_add(resolved.len()) > MAX_VAR_OUTPUT_BYTES {
            return None;
        }
        out.push_str(&resolved);
        rest = &after[end + 1..];
    }
    if out.len().saturating_add(rest.len()) > MAX_VAR_OUTPUT_BYTES {
        return None;
    }
    out.push_str(rest);
    Some(out)
}

/// Write `element`'s attributes with Sand styles in place of Stylo's.
#[allow(clippy::too_many_arguments)]
pub fn write_attrs(
    out: &mut String,
    doc: &Document,
    element: &ElementData,
    nesting: usize,
    styles: Option<(&StylePool, StyleId)>,
    stamps: &[(&'static str, String)],
    mut style_stamp: Option<String>,
    transform_stamped: bool,
    stamp_id: Option<&str>,
    keeps_names: bool,
    verbatim: bool,
    root_font_px: f32,
    has_reserved_id: &mut bool,
    parse_color: impl Fn(&str) -> Option<String>,
) {
    let viewport = doc.viewport();
    let viewport = (viewport.width, viewport.height);
    let mut has_style_attr = false;
    let pool = doc.attr_pool();
    for attr in element.attrs(pool) {
        let local = &**pool.names.name(attr.name);
        let attr_ns = attr.name.ns();
        if attr_ns == NamespaceId::Xmlns || local == "xmlns" || local.starts_with("xmlns:") {
            continue;
        }
        if stamps.iter().any(|(name, _)| *name == local) {
            continue;
        }
        if stamp_id.is_some() && local == "id" {
            continue;
        }
        if !keeps_names && is_name(local) {
            continue;
        }
        if attr_ns == NamespaceId::Custom {
            continue;
        }
        if local.contains(':') && !local.starts_with("xlink:") && !local.starts_with("xml:") {
            continue;
        }
        let prefix = match attr_ns {
            NamespaceId::XLink => "xlink:",
            NamespaceId::Xml => "xml:",
            _ => "",
        };
        let mut value = doc.strings().get(attr.value).to_string();
        if value.contains("var(") {
            if let Some(resolved) =
                styles.and_then(|(pool, style)| substitute_css_vars(&value, pool, style))
            {
                value = resolved;
            }
        }
        if local == "style" {
            has_style_attr = true;
            // Declarations that a script changed are written as CSS serializes them, in lower
            // case, and usvg only knows this keyword with the capital that authors use.
            if value.contains("currentcolor") {
                value = value.replace("currentcolor", "currentColor");
            }
            if transform_stamped {
                value = strip_transform_declarations(&value);
            }
            if let Some(stamp) = style_stamp.take() {
                if !value.is_empty() {
                    value.push(';');
                }
                value.push_str(&stamp);
            }
            if nesting == 0 && !verbatim {
                if !value.is_empty() {
                    value.push(';');
                }
                value.push_str("background-color:initial!important");
            }
        } else if local == "id" {
            // Hoisted targets keep the ids that authors gave them, so theirs can collide with
            // a synthetic one as well.
            *has_reserved_id |= value.starts_with(SVG_SNAPSHOT_SEED);
        }
        if SVG_COLOR_ATTRS.contains(&local) {
            value = normalize_color_attr(&value, &parse_color);
        } else if local == "font-size" {
            if let Some(px) = resolve_font_size_attr(&value, root_font_px) {
                value = format!("{px}");
            }
        } else if SVG_GEOMETRY_ATTRS.contains(&local) {
            if let Some(px) = resolve_viewport_unit(&value, viewport, root_font_px) {
                value = format!("{px}");
            }
        }
        out.push(' ');
        out.push_str(prefix);
        out.push_str(local);
        out.push_str("=\"");
        escape_attr(&value, out);
        out.push('"');
    }
    if nesting == 0 && !verbatim && !has_style_attr {
        out.push_str(" style=\"background-color:initial!important\"");
    }
    if let Some(stamp) = style_stamp.take() {
        out.push_str(" style=\"");
        escape_attr(&stamp, out);
        out.push('"');
    }
    for (name, value) in stamps {
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        escape_attr(value, out);
        out.push('"');
    }
    if let Some(id) = stamp_id {
        out.push_str(" id=\"");
        escape_attr(id, out);
        out.push('"');
    }
}

/// The font size that Stylo calls the computed size: the used size without zoom.
fn computed_font_size(pool: &StylePool, style: StyleId) -> f32 {
    let size = pool.get(style).font_size;
    let zoom = pool.effective_zoom(style);
    if zoom == 1.0 {
        size
    } else {
        size / zoom
    }
}

/// Stamp the style of `node` onto its SVG attributes.
#[allow(clippy::too_many_arguments)]
pub fn collect_stamps(
    doc: &Document,
    _node: NodeId,
    element: &ElementData,
    nesting: usize,
    pool: &StylePool,
    style: StyleId,
    parent: Option<StyleId>,
    stamps: &mut Vec<(&'static str, String)>,
    style_stamp: &mut Option<String>,
    transform_stamped: &mut bool,
) {
    let local: &str = doc.tag_name(element);
    let parent_paint = parent.map(|parent| pool.paint(pool.get(parent).paint));
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let font_size = computed_font_size(pool, style);
    let mut own = 0u8;
    let attr_pool = doc.attr_pool();
    for attr in element.attrs(attr_pool) {
        if attr.name.ns() != NamespaceId::None {
            continue;
        }
        own |= match &**attr_pool.names.name(attr.name) {
            "font-size" => 1,
            "fill" => 2,
            "stroke" => 4,
            "color" => 8,
            "fill-opacity" => 16,
            "stroke-opacity" => 32,
            _ => 0,
        };
    }
    let has_font_size_attr = own & 1 != 0;
    let parent_font_size = parent.map(|parent| computed_font_size(pool, parent));
    let differs_from_parent = parent_font_size
        .map_or((font_size - 16.0).abs() > f32::EPSILON, |parent| {
            (font_size - parent).abs() > f32::EPSILON
        });
    let should_stamp_font_size = if has_font_size_attr {
        differs_from_parent
    } else if nesting == 0 {
        (font_size - 16.0).abs() > f32::EPSILON
    } else {
        differs_from_parent
    };
    if should_stamp_font_size {
        stamps.push(("font-size", format!("{font_size}")));
    }
    if nesting > 0 {
        if paint.opacity != 1.0 {
            stamps.push(("opacity", format!("{}", paint.opacity)));
        }
        if paint.mix_blend_mode != BlendMode::Normal {
            let text = match pool.serialize_property(style, "mix-blend-mode") {
                Some(text) => text,
                None => paint.mix_blend_mode.as_str().to_owned(),
            };
            *style_stamp = Some(format!("mix-blend-mode:{text}"));
        }
    }
    if box_.display == DisplayMode::None {
        stamps.push(("display", "none".to_string()));
    }
    let visibility = paint.visibility;
    if nesting == 0 && visibility != Visibility::Visible {
        stamps.push(("visibility", "hidden".to_string()));
    } else if nesting > 0 {
        let parent_visibility = parent_paint.map(|paint| paint.visibility);
        if parent_visibility != Some(visibility) {
            let value = if visibility == Visibility::Visible {
                "visible"
            } else {
                "hidden"
            };
            stamps.push(("visibility", value.to_string()));
        }
    }
    if nesting > 0 && element.ns().is_svg() {
        if let Some(matrix) = svg_transform_attr(pool, style) {
            stamps.push(("transform", matrix));
            *transform_stamped = true;
        }
    }
    if !is_paint_element(local) {
        return;
    }
    let has_own_fill = own & 2 != 0;
    let has_own_stroke = own & 4 != 0;
    let has_own_color = own & 8 != 0;
    let fill = fill_kind(pool, style);
    let stroke = stroke_kind(pool, style);
    let fill_is_initial = is_initial_fill(pool, &fill);
    let stroke_is_none = matches!(stroke, PaintKind::None);
    let parent_fill = parent.map(|parent| fill_kind(pool, parent));
    if should_stamp_paint(
        &fill,
        parent_fill.as_ref(),
        pool,
        style,
        parent,
        nesting,
        has_own_fill,
        fill_is_initial,
    ) {
        if let Some(fill) = paint_attr_for(&fill, pool, style, nesting) {
            stamps.push(("fill", fill));
        }
    }
    let parent_stroke = parent.map(|parent| stroke_kind(pool, parent));
    if should_stamp_paint(
        &stroke,
        parent_stroke.as_ref(),
        pool,
        style,
        parent,
        nesting,
        has_own_stroke,
        stroke_is_none,
    ) {
        if let Some(stroke) = paint_attr_for(&stroke, pool, style, nesting) {
            stamps.push(("stroke", stroke));
        }
    }
    if nesting == 0 && !has_own_color {
        stamps.push(("color", srgb_color_attr(pool, paint.color)));
    } else if nesting > 0 {
        let parent_color = parent_paint.map(|paint| paint.color);
        let differs = match parent_color {
            Some(parent_color) => !same_color(pool, parent_color, paint.color),
            None => true,
        };
        if differs {
            stamps.push(("color", srgb_color_attr(pool, paint.color)));
        }
    }
    let ext = box_.ext;
    let fill_opacity = svg_opacity_value(pool.ext_value(ext, PropertyId::FillOpacity));
    let parent_fill_opacity = parent.map(|parent| {
        let ext = pool.get(parent).ext;
        svg_opacity_value(pool.ext_value(ext, PropertyId::FillOpacity))
    });
    stamp_opacity(
        stamps,
        "fill-opacity",
        fill_opacity,
        parent_fill_opacity,
        nesting,
        own & 16 != 0,
    );
    let stroke_opacity = svg_opacity_value(pool.ext_value(ext, PropertyId::StrokeOpacity));
    let parent_stroke_opacity = parent.map(|parent| {
        let ext = pool.get(parent).ext;
        svg_opacity_value(pool.ext_value(ext, PropertyId::StrokeOpacity))
    });
    stamp_opacity(
        stamps,
        "stroke-opacity",
        stroke_opacity,
        parent_stroke_opacity,
        nesting,
        own & 32 != 0,
    );
}

/// Whether `kind` differs from its parent or is not the initial paint.
#[allow(clippy::too_many_arguments)]
pub fn should_stamp_paint(
    kind: &PaintKind,
    parent_kind: Option<&PaintKind>,
    pool: &StylePool,
    style: StyleId,
    parent: Option<StyleId>,
    nesting: usize,
    has_own: bool,
    is_default: bool,
) -> bool {
    if nesting == 0 {
        let inherits = parent_kind
            .zip(parent)
            .is_some_and(|(parent_kind, parent)| {
                same_paint_as_parent(kind, parent_kind, pool, style, parent)
            });
        if inherits {
            !has_own && !is_default
        } else {
            !is_default || has_own
        }
    } else {
        match (parent_kind, parent) {
            (Some(parent_kind), Some(parent)) => {
                !same_paint_as_parent(kind, parent_kind, pool, style, parent)
            }
            _ => !is_default,
        }
    }
}

fn same_paint(pool: &StylePool, a: &PaintKind, b: &PaintKind) -> bool {
    match (a, b) {
        (PaintKind::None, PaintKind::None)
        | (PaintKind::ContextFill, PaintKind::ContextFill)
        | (PaintKind::ContextStroke, PaintKind::ContextStroke)
        | (PaintKind::CurrentColor, PaintKind::CurrentColor) => true,
        (PaintKind::Url(a), PaintKind::Url(b)) => a == b,
        (PaintKind::Color(a), PaintKind::Color(b)) => same_color(pool, *a, *b),
        _ => false,
    }
}

/// Whether `kind` equals its parent's paint and current color.
pub fn same_paint_as_parent(
    kind: &PaintKind,
    parent_kind: &PaintKind,
    pool: &StylePool,
    style: StyleId,
    parent: StyleId,
) -> bool {
    same_paint(pool, kind, parent_kind)
        && (!matches!(kind, PaintKind::CurrentColor)
            || same_color(
                pool,
                current_color(pool, style),
                current_color(pool, parent),
            ))
}

fn is_initial_fill(pool: &StylePool, kind: &PaintKind) -> bool {
    let PaintKind::Color(color) = kind else {
        return false;
    };
    let srgb = pool.color(*color).convert(ColorSpace::Srgb);
    srgb.components == [0.0, 0.0, 0.0] && srgb.alpha == 1.0
}

/// The `fill` or `stroke` attribute text for `kind` at `nesting` depth.
pub fn paint_attr_for(
    kind: &PaintKind,
    pool: &StylePool,
    style: StyleId,
    nesting: usize,
) -> Option<String> {
    if nesting == 0 && matches!(kind, PaintKind::CurrentColor) {
        return Some("currentColor".to_string());
    }
    paint_attr(kind, pool, style)
}

/// The attribute text for `kind`, with `currentcolor` resolved against `style`.
pub fn paint_attr(kind: &PaintKind, pool: &StylePool, style: StyleId) -> Option<String> {
    match kind {
        PaintKind::None => Some("none".to_string()),
        PaintKind::ContextFill | PaintKind::ContextStroke => None,
        PaintKind::Url(url) => url.rfind('#').map(|at| format!("url({})", &url[at..])),
        PaintKind::CurrentColor => Some(srgb_color_attr(pool, current_color(pool, style))),
        PaintKind::Color(color) => Some(srgb_color_attr(pool, *color)),
    }
}

fn srgb_color_attr(pool: &StylePool, color: ColorRef) -> String {
    let srgb = pool.color(color).convert(ColorSpace::Srgb);
    let to_u8 = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = (
        to_u8(srgb.components[0]),
        to_u8(srgb.components[1]),
        to_u8(srgb.components[2]),
    );
    let alpha = if srgb.alpha.is_nan() {
        1.0
    } else {
        srgb.alpha.clamp(0.0, 1.0)
    };
    if alpha >= 1.0 {
        format!("rgb({r},{g},{b})")
    } else {
        format!("rgba({r},{g},{b},{alpha})")
    }
}

fn svg_opacity_value(value: Option<&ExtValue>) -> f32 {
    match value {
        Some(ExtValue::Number(value)) => *value,
        _ => 1.0,
    }
}

/// The SVG `matrix(...)` attribute for `style`'s transform.
pub fn svg_transform_attr(pool: &StylePool, style: StyleId) -> Option<String> {
    let [a, b, c, d, e, f] = css_transform(pool, style)?.as_coeffs();
    Some(format!("matrix({a} {b} {c} {d} {e} {f})"))
}

fn length_px_at_zero(pool: &StylePool, value: LengthPct) -> f32 {
    match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(_) => 0.0,
        LengthPct::Calc { px, .. } => px,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, 0.0),
    }
}

fn sand_translate(pool: &StylePool, value: &ExtValue) -> Option<Vec2> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let (x, y) = match items.as_ref() {
        [ExtValue::LengthPct(x)] => (*x, LengthPct::Px(0.0)),
        [ExtValue::LengthPct(x), ExtValue::LengthPct(y)] => (*x, *y),
        [ExtValue::LengthPct(x), ExtValue::LengthPct(y), ExtValue::Px(_)] => (*x, *y),
        _ => return None,
    };
    Some(Vec2::new(
        f64::from(length_px_at_zero(pool, x)),
        f64::from(length_px_at_zero(pool, y)),
    ))
}

fn sand_rotate(value: &ExtValue) -> Option<f64> {
    match value {
        ExtValue::Angle(deg) => Some(f64::from(*deg).to_radians()),
        ExtValue::List { items, .. } => match items.as_ref() {
            [ExtValue::Keyword("z"), ExtValue::Angle(deg)] => Some(f64::from(*deg).to_radians()),
            [ExtValue::Number(x), ExtValue::Number(y), ExtValue::Number(z), ExtValue::Angle(deg)]
                if *x == 0.0 && *y == 0.0 && *z != 0.0 =>
            {
                Some(f64::from(*deg).to_radians() * f64::from(z.signum()))
            }
            _ => None,
        },
        _ => None,
    }
}

fn sand_scale(value: &ExtValue) -> Option<Vec2> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let (x, y) = match items.as_ref() {
        [ExtValue::Number(x)] => (*x, *x),
        [ExtValue::Number(x), ExtValue::Number(y)] => (*x, *y),
        [ExtValue::Number(x), ExtValue::Number(y), ExtValue::Number(_)] => (*x, *y),
        _ => return None,
    };
    Some(Vec2::new(f64::from(x), f64::from(y)))
}

fn transform_origin_px(pool: &StylePool, value: Option<&ExtValue>) -> Vec2 {
    let Some(ExtValue::List { items, .. }) = value else {
        return Vec2::new(0.0, 0.0);
    };
    let mut parts = [0.0f64; 2];
    for (slot, item) in parts.iter_mut().zip(items.iter()) {
        if let ExtValue::LengthPct(lp) = item {
            *slot = f64::from(length_px_at_zero(pool, *lp));
        }
    }
    Vec2::new(parts[0], parts[1])
}

/// The transform that CSS gives an element, resolved against a zero-size reference box.
pub fn css_transform(pool: &StylePool, style: StyleId) -> Option<Affine> {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    let ext = box_.ext;
    let translate = match pool.ext_value(ext, PropertyId::Translate) {
        None | Some(ExtValue::Keyword("none")) => None,
        Some(value) => Some(sand_translate(pool, value)?),
    };
    let rotate = match pool.ext_value(ext, PropertyId::Rotate) {
        None | Some(ExtValue::Keyword("none")) => None,
        Some(value) => Some(sand_rotate(value)?),
    };
    let scale = match pool.ext_value(ext, PropertyId::Scale) {
        None | Some(ExtValue::Keyword("none")) => None,
        Some(value) => Some(sand_scale(value)?),
    };
    let transform = if effects.transforms.is_empty() {
        None
    } else {
        let matrix = compose_2d_matrix(&effects.transforms, 0.0, 0.0);
        Some(Affine::new(matrix.map(f64::from)))
    };
    if translate.is_none() && rotate.is_none() && scale.is_none() && transform.is_none() {
        return None;
    }
    let origin = transform_origin_px(pool, pool.ext_value(ext, PropertyId::TransformOrigin));
    let origin_translation = Affine::translate(origin);
    let mut resolved = Affine::IDENTITY;
    if let Some(translation) = translate {
        resolved *= Affine::translate(translation);
    }
    if let Some(rotation) = rotate {
        resolved *= Affine::rotate(rotation);
    }
    if let Some(scale) = scale {
        resolved *= Affine::scale_non_uniform(scale.x, scale.y);
    }
    if let Some(transform) = transform {
        resolved *= transform;
    }
    resolved = origin_translation * resolved * origin_translation.inverse();
    (resolved != Affine::IDENTITY).then_some(resolved)
}

/// Default prefix for synthetic SVG descendant ids used by geometry lookups.
pub const SVG_SNAPSHOT_SEED: &str = "__ks_n_";

/// Attributes whose color values usvg needs in normalized form.
pub const SVG_COLOR_ATTRS: [&str; 6] = [
    "fill",
    "stroke",
    "stop-color",
    "flood-color",
    "lighting-color",
    "color",
];

/// Attributes whose lengths usvg resolves against the viewport.
pub const SVG_GEOMETRY_ATTRS: [&str; 12] = [
    "x",
    "y",
    "width",
    "height",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "dx",
    "dy",
    "stroke-width",
];

/// Index of the `)` that closes a `var(` argument list starting in `input`.
pub fn find_closing_paren(input: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Split a `var()` argument list into its name and fallback.
pub fn split_var_arguments(input: &str) -> (&str, Option<&str>) {
    let mut depth = 0usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return (&input[..index], Some(&input[index + 1..])),
            _ => {}
        }
    }
    (input, None)
}

/// Maximum nesting depth of `var()` substitution.
pub const MAX_VAR_DEPTH: usize = 32;
/// Chrome caps var() expansion at 2 MiB.
pub const MAX_VAR_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Resolve a `rem` font-size attribute against the root font size.
pub fn resolve_font_size_attr(value: &str, root_font_px: f32) -> Option<f32> {
    let trimmed = value.trim();
    let number = trimmed.strip_suffix("rem")?;
    let number: f32 = number.trim().parse().ok()?;
    let px = number * root_font_px;
    px.is_finite().then_some(px)
}

/// Attributes that only name an element. They show through the selectors of a `<style>` in the
/// SVG alone, and lists give every icon others.
pub fn is_name(attribute: &str) -> bool {
    matches!(attribute, "class" | "role")
        || attribute.starts_with("aria-")
        || attribute.starts_with("data-")
}

/// Push an opacity stamp when it differs from the parent or is not the initial value.
pub fn stamp_opacity(
    stamps: &mut Vec<(&'static str, String)>,
    name: &'static str,
    opacity: f32,
    parent_opacity: Option<f32>,
    nesting: usize,
    has_own: bool,
) {
    let differs = parent_opacity != Some(opacity);
    if (differs || (nesting == 0 && opacity != 1.0)) && (opacity != 1.0 || has_own) {
        stamps.push((name, format!("{opacity}")));
    }
}

/// Whether `local` names an element that paints with fill and stroke.
pub fn is_paint_element(local: &str) -> bool {
    matches!(
        local,
        "svg"
            | "g"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "tspan"
            | "textPath"
            | "use"
    )
}

/// Drop `transform` and `transform-origin` declarations from an inline style.
pub fn strip_transform_declarations(style: &str) -> String {
    style
        .split(';')
        .filter(|declaration| {
            let property = declaration
                .split_once(':')
                .map_or("", |(name, _)| name)
                .trim();
            !property.eq_ignore_ascii_case("transform")
                && !property.eq_ignore_ascii_case("transform-origin")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Resolve a viewport or `rem` length attribute to px.
pub fn resolve_viewport_unit(value: &str, viewport: (f32, f32), root_font_px: f32) -> Option<f32> {
    let value = value.trim();
    let number_len = value
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .len();
    let (number, unit) = value.split_at(number_len);
    let number: f32 = number.trim().parse().ok()?;
    if unit == "rem" {
        return Some(number * root_font_px);
    }
    let (width, height) = viewport;
    let basis = match unit {
        "vh" => height,
        "vw" => width,
        "vmin" => width.min(height),
        "vmax" => width.max(height),
        _ => return None,
    };
    Some(number * basis / 100.0)
}

const CSS_COLOR_FUNCTIONS: [&str; 8] = [
    "var(",
    "color-mix(",
    "light-dark(",
    "oklch(",
    "oklab(",
    "lch(",
    "lab(",
    "color(",
];

fn needs_css_resolution(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value == "none" || value.eq_ignore_ascii_case("currentcolor") {
        return false;
    }
    if value.starts_with("url(") {
        return false;
    }
    CSS_COLOR_FUNCTIONS
        .iter()
        .any(|function| value.contains(function))
}

/// Normalize a color attribute value, parsing CSS color functions with `parse_color`.
pub fn normalize_color_attr(value: &str, parse_color: impl Fn(&str) -> Option<String>) -> String {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return "currentColor".to_string();
    }
    if !needs_css_resolution(trimmed) {
        return value.to_string();
    }
    parse_color(trimmed).unwrap_or_else(|| value.to_string())
}

/// Escape XML characters of `value` into `out`, quoting double quotes when asked.
#[inline(never)]
pub fn escape_into(value: &str, out: &mut String, escape_quotes: bool) {
    let mut start = 0;
    for (index, ch) in value.char_indices() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if escape_quotes => "&quot;",
            _ => continue,
        };
        out.push_str(&value[start..index]);
        out.push_str(entity);
        start = index + ch.len_utf8();
    }
    out.push_str(&value[start..]);
}

/// Escape XML characters of `value` into `out`, quoting double quotes too.
pub fn escape_attr(value: &str, out: &mut String) {
    escape_into(value, out, true);
}

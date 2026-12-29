// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transform, effect flags and anchor positioning from a Sand computed style.

use sand::computed::bg_filters::BgImage;
use sand::computed::shadows_transforms::{TransformLength, TransformOp as SandTransformOp};
use sand::computed::{
    AlignValue, BlendMode, ComputedBox, EffectsStyle, ExtId, LengthPct as SLen,
    LengthPctAuto as SAuto, RareLayout, StyleId, StylePool,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::values::calc::{AnchorSide as SandAnchorSide, AnchorSideKeyword, AnchorSizeKeyword, CalcNode};
use smallvec::SmallVec;
use super::counter_styles::IdentName;
use super::lengths;
use super::position_area::position_area;
use crate::style_extract::{
    apply_transform, fitted_length_pct, AnchorFn, AnchorFnKind, AnchorRare, AnchorSide,
    AnchorSizeKind, BoxStyle, LengthPct, LengthPctAuto, RareBoxStyle, TransformOp, TransformOpKind,
    FLAG_HAS_BACKDROP_FILTER, FLAG_HAS_CLIP_PATH, FLAG_HAS_FILTER, FLAG_HAS_ISOLATION,
    FLAG_HAS_MASK, FLAG_HAS_MIX_BLEND_MODE, FLAG_HAS_PERSPECTIVE, FLAG_HAS_TRANSFORM,
};

macro_rules! map_variants {
    ($value:expr, $from:ty => $to:ty { $($variant:ident),* $(,)? }) => {
        match $value { $(<$from>::$variant => <$to>::$variant,)* }
    };
}

/// Whether a value is `none`, which Sand also stores as no value.
pub fn is_none(value: Option<&ExtValue>) -> bool {
    matches!(value, None | Some(ExtValue::Keyword("none")))
}

fn has_mask(value: Option<&ExtValue>) -> bool {
    let present = |item: &ExtValue| match item {
        ExtValue::Keyword("none") => false,
        ExtValue::Image(image) => !matches!(image.as_ref(), BgImage::None),
        _ => true,
    };
    match value {
        None => false,
        Some(ExtValue::List { items, .. }) => items.iter().any(present),
        Some(value) => present(value),
    }
}

pub(crate) fn fill(
    pool: &StylePool,
    style: StyleId,
    out: &mut BoxStyle,
    rare: &mut RareBoxStyle,
    flags: &mut u32,
) {
    let _ = out;
    let mut set_flag = |condition: bool, bit: u32| {
        if condition {
            *flags |= bit;
        }
    };
    let box_ = pool.get(style);
    let rare_layout = pool.rare_layout(box_.rare_layout);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    let ext_value = |prop| pool.ext_value(box_.ext, prop);
    let has_transform = !effects.transforms.is_empty()
        || !is_none(ext_value(PropertyId::Translate))
        || !is_none(ext_value(PropertyId::Rotate))
        || !is_none(ext_value(PropertyId::Scale));
    let (origin_pct, origin_px) = transform_origin(pool, ext_value(PropertyId::TransformOrigin));
    rare.transform_origin_pct = origin_pct;
    if has_transform {
        let ops = sand_transform_ops(pool, box_.ext, effects);
        apply_transform(rare, ops, origin_pct, origin_px);
    } else {
        rare.transform = None;
    }
    rare.anchor = anchor_rare(pool, box_, rare_layout);
    set_flag(has_transform, FLAG_HAS_TRANSFORM);
    set_flag(
        !is_none(ext_value(PropertyId::BackdropFilter)),
        FLAG_HAS_BACKDROP_FILTER,
    );
    set_flag(!effects.filters.is_empty(), FLAG_HAS_FILTER);
    let isolated = matches!(
        ext_value(PropertyId::Isolation),
        Some(ExtValue::Keyword("isolate"))
    );
    set_flag(isolated, FLAG_HAS_ISOLATION);
    set_flag(
        paint.mix_blend_mode != BlendMode::Normal,
        FLAG_HAS_MIX_BLEND_MODE,
    );
    set_flag(effects.clip_path.is_some(), FLAG_HAS_CLIP_PATH);
    set_flag(has_mask(ext_value(PropertyId::MaskImage)), FLAG_HAS_MASK);
    set_flag(
        !is_none(ext_value(PropertyId::Perspective)),
        FLAG_HAS_PERSPECTIVE,
    );
}

fn transform_origin(pool: &StylePool, value: Option<&ExtValue>) -> ([f32; 2], [f32; 2]) {
    let Some(ExtValue::List { items, .. }) = value else {
        return ([0.5, 0.5], [0.0, 0.0]);
    };
    let mut parts = [(0.0, 0.5); 2];
    for (slot, item) in parts.iter_mut().zip(items.iter()) {
        if let ExtValue::LengthPct(lp) = item {
            *slot = origin_parts(pool, *lp);
        }
    }
    ([parts[0].1, parts[1].1], [parts[0].0, parts[1].0])
}

fn origin_parts(pool: &StylePool, value: SLen) -> (f32, f32) {
    match value {
        SLen::Px(px) => (px, 0.0),
        SLen::Pct(pct) => (0.0, pct / 100.0),
        SLen::Calc { px, pct } => (px, pct / 100.0),
        SLen::Expr(id) => {
            let start = pool.resolve_calc_expr(id, 0.0);
            (start, pool.resolve_calc_expr(id, 1.0) - start)
        }
    }
}

fn transform_length(pool: &StylePool, value: &TransformLength) -> Option<LengthPct> {
    match value {
        TransformLength::Lp(lp) => lengths::length_pct(pool, *lp),
        TransformLength::Expr(node) => Some(fitted_length_pct(|basis| node.resolve(basis, 0.0))),
    }
}

fn sand_translate(pool: &StylePool, value: &ExtValue) -> Option<TransformOp> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let (x, y, z) = match items.as_ref() {
        [ExtValue::LengthPct(x)] => (*x, SLen::Px(0.0), 0.0),
        [ExtValue::LengthPct(x), ExtValue::LengthPct(y)] => (*x, *y, 0.0),
        [ExtValue::LengthPct(x), ExtValue::LengthPct(y), ExtValue::Px(z)] => (*x, *y, *z),
        _ => return None,
    };
    Some(TransformOp {
        kind: TransformOpKind::Translate(
            lengths::length_pct(pool, x)?,
            lengths::length_pct(pool, y)?,
            z,
        ),
        is_3d: z != 0.0,
    })
}

fn sand_rotate(value: &ExtValue) -> Option<TransformOp> {
    let (x, y, z, degrees, is_3d) = match value {
        ExtValue::Angle(degrees) => (0.0, 0.0, 1.0, *degrees, false),
        ExtValue::List { items, .. } => match items.as_ref() {
            [ExtValue::Keyword("x"), ExtValue::Angle(angle)] => (1.0, 0.0, 0.0, *angle, true),
            [ExtValue::Keyword("y"), ExtValue::Angle(angle)] => (0.0, 1.0, 0.0, *angle, true),
            [ExtValue::Keyword("z"), ExtValue::Angle(angle)] => (0.0, 0.0, 1.0, *angle, true),
            [ExtValue::Number(x), ExtValue::Number(y), ExtValue::Number(z), ExtValue::Angle(angle)] => {
                (*x, *y, *z, *angle, true)
            }
            _ => return None,
        },
        _ => return None,
    };
    Some(TransformOp {
        kind: TransformOpKind::Rotate(x, y, z, degrees.to_radians()),
        is_3d,
    })
}

fn sand_scale(value: &ExtValue) -> Option<TransformOp> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let (x, y, z) = match items.as_ref() {
        [ExtValue::Number(x)] => (*x, *x, 1.0),
        [ExtValue::Number(x), ExtValue::Number(y)] => (*x, *y, 1.0),
        [ExtValue::Number(x), ExtValue::Number(y), ExtValue::Number(z)] => (*x, *y, *z),
        _ => return None,
    };
    Some(TransformOp {
        kind: TransformOpKind::Scale(x, y, z),
        is_3d: z != 1.0,
    })
}

pub fn sand_transform_op(pool: &StylePool, op: &SandTransformOp) -> Option<TransformOp> {
    let (kind, is_3d) = match op {
        SandTransformOp::Translate(x, y) => (
            TransformOpKind::Translate(transform_length(pool, x)?, transform_length(pool, y)?, 0.0),
            false,
        ),
        SandTransformOp::TranslateX(x) => (
            TransformOpKind::Translate(transform_length(pool, x)?, LengthPct::Px(0.0), 0.0),
            false,
        ),
        SandTransformOp::TranslateY(y) => (
            TransformOpKind::Translate(LengthPct::Px(0.0), transform_length(pool, y)?, 0.0),
            false,
        ),
        SandTransformOp::TranslateZ(z) => (
            TransformOpKind::Translate(LengthPct::Px(0.0), LengthPct::Px(0.0), *z),
            true,
        ),
        SandTransformOp::Translate3D(x, y, z) => (
            TransformOpKind::Translate(transform_length(pool, x)?, transform_length(pool, y)?, *z),
            true,
        ),
        SandTransformOp::Scale(x, y) => (TransformOpKind::Scale(*x, *y, 1.0), false),
        SandTransformOp::ScaleX(x) => (TransformOpKind::Scale(*x, 1.0, 1.0), false),
        SandTransformOp::ScaleY(y) => (TransformOpKind::Scale(1.0, *y, 1.0), false),
        SandTransformOp::ScaleZ(z) => (TransformOpKind::Scale(1.0, 1.0, *z), true),
        SandTransformOp::Scale3D(x, y, z) => (TransformOpKind::Scale(*x, *y, *z), true),
        SandTransformOp::Rotate(deg) => (
            TransformOpKind::Rotate(0.0, 0.0, 1.0, deg.to_radians()),
            false,
        ),
        SandTransformOp::RotateZ(deg) => (
            TransformOpKind::Rotate(0.0, 0.0, 1.0, deg.to_radians()),
            true,
        ),
        SandTransformOp::RotateX(deg) => (
            TransformOpKind::Rotate(1.0, 0.0, 0.0, deg.to_radians()),
            true,
        ),
        SandTransformOp::RotateY(deg) => (
            TransformOpKind::Rotate(0.0, 1.0, 0.0, deg.to_radians()),
            true,
        ),
        SandTransformOp::Rotate3D(x, y, z, deg) => {
            (TransformOpKind::Rotate(*x, *y, *z, deg.to_radians()), true)
        }
        SandTransformOp::Skew(ax, ay) => (
            TransformOpKind::Skew(ax.to_radians(), ay.to_radians()),
            false,
        ),
        SandTransformOp::SkewX(ax) => (TransformOpKind::Skew(ax.to_radians(), 0.0), false),
        SandTransformOp::SkewY(ay) => (TransformOpKind::Skew(0.0, ay.to_radians()), false),
        SandTransformOp::Matrix(m) => (TransformOpKind::Matrix(*m), false),
        SandTransformOp::Matrix3D(m) => (TransformOpKind::Matrix3D(*m), true),
        SandTransformOp::Perspective(distance) => (TransformOpKind::Perspective(*distance), true),
    };
    Some(TransformOp { kind, is_3d })
}

fn sand_transform_ops(
    pool: &StylePool,
    ext_id: ExtId,
    effects: &EffectsStyle,
) -> Option<Box<[TransformOp]>> {
    let mut ops: SmallVec<[TransformOp; 8]> = SmallVec::new();
    match pool.ext_value(ext_id, PropertyId::Translate) {
        None | Some(ExtValue::Keyword("none")) => {}
        Some(value) => ops.push(sand_translate(pool, value)?),
    }
    match pool.ext_value(ext_id, PropertyId::Rotate) {
        None | Some(ExtValue::Keyword("none")) => {}
        Some(value) => ops.push(sand_rotate(value)?),
    }
    match pool.ext_value(ext_id, PropertyId::Scale) {
        None | Some(ExtValue::Keyword("none")) => {}
        Some(value) => ops.push(sand_scale(value)?),
    }
    for op in &effects.transforms {
        ops.push(sand_transform_op(pool, op)?);
    }
    Some(ops.into_vec().into_boxed_slice())
}

fn anchor_side(side: &SandAnchorSide) -> AnchorSide {
    match side {
        SandAnchorSide::Percentage(pct) => AnchorSide::Percent(*pct / 100.0),
        SandAnchorSide::Keyword(keyword) => {
            map_variants!(keyword, AnchorSideKeyword => AnchorSide {
                Inside, Outside, Top, Right, Bottom, Left, Start, End, SelfStart, SelfEnd, Center,
            })
        }
    }
}

fn anchor_size_kind(size: Option<AnchorSizeKeyword>) -> AnchorSizeKind {
    match size {
        None => AnchorSizeKind::PropertyAxis,
        Some(keyword) => map_variants!(keyword, AnchorSizeKeyword => AnchorSizeKind {
            Width, Height, Block, Inline, SelfBlock, SelfInline,
        }),
    }
}

/// Which anchor property a value belongs to, for its fallback default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AnchorKind {
    Inset,
    Margin,
    Size,
}

impl AnchorKind {
    fn default_fallback(self) -> LengthPctAuto {
        if self == Self::Margin {
            LengthPctAuto::Px(0.0)
        } else {
            LengthPctAuto::Auto
        }
    }

    fn accepts(self, node: &CalcNode) -> bool {
        match node {
            CalcNode::AnchorSize(_) => true,
            CalcNode::Anchor(_) => self == Self::Inset,
            _ => false,
        }
    }
}

/// The direct `anchor()` or `anchor-size()` of a value, past its non-negative wrapper.
fn direct_anchor(node: &CalcNode) -> &CalcNode {
    let mut node = node;
    while let CalcNode::NonNegative(child) = node {
        node = &**child;
    }
    node
}

/// The length field of an anchor property, or None when its value has no anchor.
pub(crate) fn anchor_length(
    pool: &StylePool,
    value: SAuto,
    kind: AnchorKind,
) -> Option<LengthPctAuto> {
    let SAuto::Expr(id) = value else {
        return None;
    };
    let node = pool.calc_expr(id);
    let direct = direct_anchor(node);
    if kind.accepts(direct) {
        return Some(anchor_fallback(pool, direct, kind));
    }
    lengths::contains_anchor(node).then_some(LengthPctAuto::Auto)
}

fn anchor_fallback(pool: &StylePool, node: &CalcNode, kind: AnchorKind) -> LengthPctAuto {
    let fallback = match node {
        CalcNode::Anchor(anchor) => anchor.fallback.as_deref(),
        CalcNode::AnchorSize(anchor) => anchor.fallback.as_deref(),
        _ => None,
    };
    match fallback {
        Some(fallback) => anchor_fallback_value(pool, fallback, kind),
        None => kind.default_fallback(),
    }
}

fn anchor_fallback_value(pool: &StylePool, node: &CalcNode, kind: AnchorKind) -> LengthPctAuto {
    let direct = direct_anchor(node);
    if kind.accepts(direct) {
        return anchor_fallback(pool, direct, kind);
    }
    if lengths::contains_anchor(node) {
        return LengthPctAuto::Auto;
    }
    lengths::node_value(node).unwrap_or(LengthPctAuto::Auto)
}

fn anchor_fn(pool: &StylePool, value: SAuto, kind: AnchorKind) -> Option<AnchorFn> {
    let SAuto::Expr(id) = value else {
        return None;
    };
    let node = direct_anchor(pool.calc_expr(id));
    if !kind.accepts(node) {
        return None;
    }
    let (name, fn_kind, fallback) = match node {
        CalcNode::Anchor(anchor) => (
            anchor.target.as_deref(),
            AnchorFnKind::Side(anchor_side(&anchor.side)),
            anchor.fallback.as_deref(),
        ),
        CalcNode::AnchorSize(anchor) => (
            anchor.target.as_deref(),
            AnchorFnKind::Size(anchor_size_kind(anchor.size)),
            anchor.fallback.as_deref(),
        ),
        _ => return None,
    };
    Some(AnchorFn {
        name: name.filter(|n| !n.is_empty()).map(IdentName::from),
        kind: fn_kind,
        fallback: fallback.map(|fb| anchor_fallback_value(pool, fb, kind)),
    })
}

fn ext_names(value: Option<&ExtValue>) -> Box<[IdentName]> {
    match value {
        Some(ExtValue::Ident(name)) => Box::new([IdentName::from(&**name)]),
        Some(ExtValue::List { items, .. }) => items
            .iter()
            .filter_map(|item| match item {
                ExtValue::Ident(name) => Some(IdentName::from(&**name)),
                _ => None,
            })
            .collect(),
        _ => Vec::new().into_boxed_slice(),
    }
}

fn anchor_scope(value: Option<&ExtValue>) -> (Box<[IdentName]>, bool) {
    match value {
        Some(ExtValue::Keyword("all")) => (Vec::new().into_boxed_slice(), true),
        Some(ExtValue::Keyword("none")) | None => (Vec::new().into_boxed_slice(), false),
        other => (ext_names(other), false),
    }
}

fn anchor_rare(
    pool: &StylePool,
    box_: &ComputedBox,
    rare_layout: &RareLayout,
) -> Option<Box<AnchorRare>> {
    let insets = rare_layout
        .inset
        .map(|value| anchor_fn(pool, value, AnchorKind::Inset));
    let margins = box_
        .margin
        .map(|value| anchor_fn(pool, value, AnchorKind::Margin));
    let sizes = [box_.width, box_.height].map(|value| anchor_fn(pool, value, AnchorKind::Size));
    let ext_value = |prop| pool.ext_value(box_.ext, prop);
    let names = ext_names(ext_value(PropertyId::AnchorName));
    let (scope, scope_all) = anchor_scope(ext_value(PropertyId::AnchorScope));
    let default = match ext_value(PropertyId::PositionAnchor) {
        Some(ExtValue::Ident(name)) => Some(IdentName::from(&**name)),
        _ => None,
    };
    let area = position_area(ext_value(PropertyId::PositionArea));
    let justify_center = rare_layout.justify_self == AlignValue::AnchorCenter;
    let align_center = rare_layout.align_self == AlignValue::AnchorCenter;
    let plain = insets.iter().all(Option::is_none)
        && margins.iter().all(Option::is_none)
        && sizes.iter().all(Option::is_none)
        && names.is_empty()
        && scope.is_empty()
        && !scope_all
        && default.is_none()
        && area.is_none()
        && !justify_center
        && !align_center;
    if plain {
        return None;
    }
    Some(Box::new(AnchorRare {
        insets,
        margins,
        sizes,
        names,
        scope,
        scope_all,
        default_anchor: default,
        area,
        justify_anchor_center: justify_center,
        align_anchor_center: align_center,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sand::cascade::resolve_document;
    use sand::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
    use sand::SandConfig;
    use sand::DomView;

    fn sand_style(declarations: &str) -> BoxStyle {
        let mut dom = TestDom::new();
        let div = dom.create_element("div");
        dom.set_attr(div, "style", declarations);
        dom.append_child(dom.root(), div);
        let config = SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[],
        );
        crate::sand_style::box_style(&styles.pool, styles.style_for(1))
    }

    fn stylo_style(declarations: &str) -> BoxStyle {
        use markup5ever::LocalName;
        use wave_dom::element::NamespaceId;
        use wave_dom::Document;
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        crate::style_extract::extract_box_style(&computed)
    }

    #[test]
    fn sand_deferred_transform_matches_stylo() {
        let css = "translate: 50% 10px; rotate: 90deg;";
        let sand = sand_style(css);
        let stylo = stylo_style(css);
        sand.resolve_deferred_transform(100.0, 40.0);
        stylo.resolve_deferred_transform(100.0, 40.0);
        let expected = stylo.transform().expect("stylo matrix");
        let actual = sand.transform().expect("sand matrix");
        for (a, b) in actual.iter().zip(expected.iter()) {
            assert!(
                (a - b).abs() < 1e-4,
                "expected {expected:?}, got {actual:?}"
            );
        }
    }

    #[test]
    fn sand_anchor_fields_match_stylo() {
        let cases = [
            "left: anchor(left, 5px);",
            "top: anchor(--a bottom);",
            "left: calc(anchor(--x left, calc(anchor(--x left, 20%) + 20px)) + 20px);",
            "height: anchor-size(--x height, anchor-size(--a1 width));",
            "width: anchor-size(--a width, 50%);",
            "position-area: top left;",
            "margin-left: anchor-size(width);",
        ];
        for css in cases {
            let sand = sand_style(css);
            let stylo = stylo_style(css);
            assert_eq!(sand.anchor_rare(), stylo.anchor_rare(), "{css}");
            assert_eq!(sand.inset(), stylo.inset(), "{css}");
            assert_eq!(sand.margin, stylo.margin, "{css}");
            assert_eq!(sand.width, stylo.width, "{css}");
            assert_eq!(sand.height, stylo.height, "{css}");
        }
    }
}

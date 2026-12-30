// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of `getComputedStyle`'s style lookup and serialization, reading Sand styles.
//! Value readers live in `wave_layout::sand_style::computed` and are called, not copied.

use sand::cascade::DocumentStyles;
use sand::computed::{Direction, StyleId, StylePool, WritingMode};
use sand::properties::{property_meta, resolve_logical_property, PropertyId, ShorthandId};
use sand::selectors::PseudoElement;
use serde::Serialize;
use wave_dom::flat_tree;
use wave_dom::{Document, NodeId};
use wave_layout::sand_style::computed::{
    anchor_zero_inset_used_value, min_size_used_value, own_value_longhand, resolved_value,
    sticky_inset_used_value, unresolved_alternative, used_box_metric, LonghandContext,
};

use crate::wave_doc::WaveDoc;

/// One `getComputedStyle` entry, serialized for CDP.
#[derive(Serialize)]
pub(crate) struct CdpComputedProp {
    pub(crate) name: String,
    pub(crate) value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    computed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unresolved: Option<String>,
}

impl CdpComputedProp {
    /// A resolved value, keeping the plain computed serialization only when it differs.
    fn resolved(
        name: &str,
        value: String,
        computed: Option<String>,
        unresolved: Option<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            computed: computed.filter(|computed| computed != &value),
            value,
            unresolved,
        }
    }
}

/// The node's Sand style, `None` outside the flat tree. Sand styles every node, including
/// `display: none` subtrees, so no on-demand resolution is needed.
pub fn element_styles(doc: &Document, node: NodeId) -> Option<StyleId> {
    if !connected_to_document(doc, node) {
        return None;
    }
    doc.style_id(node)
}

/// Whether the node's flat-tree parent chain reaches the document root.
fn connected_to_document(doc: &Document, node: NodeId) -> bool {
    let root_id = doc.root();
    let mut current = Some(node);
    for _ in 0..4096 {
        let Some(id) = current else {
            return false;
        };
        if id == root_id {
            return true;
        }
        current = flat_tree::flat_parent(doc, id);
    }
    false
}

/// Visit every supported longhand property id, in Sand table order.
pub fn for_each_longhand(mut visit: impl FnMut(PropertyId)) {
    for id in sand::properties::longhands() {
        visit(id);
    }
}

/// The Sand pseudo-element for a `getComputedStyle` pseudo name.
pub fn pseudo_element(name: &str) -> Option<PseudoElement> {
    let normalized = name.trim().trim_start_matches(':').to_ascii_lowercase();
    Some(match normalized.as_str() {
        "before" => PseudoElement::Before,
        "after" => PseudoElement::After,
        "selection" => PseudoElement::Selection,
        "first-letter" => PseudoElement::FirstLetter,
        "first-line" => PseudoElement::FirstLine,
        "marker" => PseudoElement::Marker,
        _ => return None,
    })
}

/// The pseudo-element's longhands, or an empty list when Sand stores no style for it.
pub fn computed_pseudo_props(doc: &Document, node: NodeId, pseudo: &str) -> Vec<CdpComputedProp> {
    let Some(pseudo) = pseudo_element(pseudo) else {
        return Vec::new();
    };
    if element_styles(doc, node).is_none() {
        return Vec::new();
    }
    let Some(probed) = doc.pseudo_id_or_initial(node, pseudo) else {
        return Vec::new();
    };
    let styles = doc.styles();
    let pool = &styles.pool;
    let mut out = Vec::new();
    for_each_longhand(|id| {
        let Some(computed) = plain_computed_value(pool, probed.style, id) else {
            return;
        };
        let Some(value) = resolved_value(pool, probed.style, id) else {
            return;
        };
        out.push(CdpComputedProp::resolved(
            property_meta(id).name(),
            value,
            computed,
            None,
        ));
    });
    out
}

/// Every longhand's `getComputedStyle` entry for `node`.
pub fn computed_props(
    doc: &WaveDoc,
    node: NodeId,
    styles: &DocumentStyles,
    resolved_insets: Option<[Option<f32>; 4]>,
) -> Vec<CdpComputedProp> {
    let Some(style) = element_styles(&doc.dom, node) else {
        return Vec::new();
    };
    let cx = longhand_context(doc, node, styles, style);
    let mut out = Vec::new();
    for_each_longhand(|id| {
        out.extend(resolved_longhand(
            doc,
            node,
            &styles.pool,
            style,
            &cx,
            id,
            resolved_insets,
        ));
    });
    out
}

fn longhand_context(
    doc: &WaveDoc,
    node: NodeId,
    styles: &DocumentStyles,
    style: StyleId,
) -> LonghandContext {
    LonghandContext::new(&doc.dom, node, &styles.pool, style, |id| {
        doc.dom.style_id(id)
    })
}

/// One longhand's `getComputedStyle` entry, `None` when Sand cannot serialize it.
pub fn resolved_longhand(
    doc: &WaveDoc,
    node: NodeId,
    pool: &StylePool,
    style: StyleId,
    cx: &LonghandContext,
    prop: PropertyId,
    resolved_insets: Option<[Option<f32>; 4]>,
) -> Option<CdpComputedProp> {
    let computed = plain_computed_value(pool, style, prop)?;
    if let Some((name, value)) = own_value_longhand(&doc.layout, node, pool, style, prop) {
        return Some(CdpComputedProp::resolved(name, value, computed, None));
    }
    let mut value = match resolved_value(pool, style, prop) {
        Some(value) => value,
        None => {
            let used = used_box_metric(&doc.layout, node, pool, style, prop, "", cx)?;
            return Some(CdpComputedProp::resolved(
                property_meta(prop).name(),
                used,
                computed,
                None,
            ));
        }
    };
    value = used_box_metric(&doc.layout, node, pool, style, prop, &value, cx).unwrap_or(value);
    value = min_size_used_value(&doc.layout, node, prop, &value, cx).unwrap_or(value);
    value = sticky_inset_used_value(
        &doc.dom,
        &doc.layout,
        node,
        pool,
        style,
        prop,
        cx,
        resolved_insets,
    )
    .unwrap_or(value);
    value = anchor_zero_inset_used_value(&doc.layout, node, prop, &value, cx).unwrap_or(value);
    let unresolved = resolved_value_with(pool, style, prop, Some(ShorthandId::TextDecoration))
        .filter(|alternative| alternative != &value);
    Some(CdpComputedProp::resolved(
        property_meta(prop).name(),
        value,
        computed,
        unresolved,
    ))
}

/// `--name`'s value with var() substituted, "" when unset. `name` has no leading dashes.
pub fn computed_custom_property(pool: &StylePool, style: StyleId, name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let full = format!("--{name}");
    Some(match pool.serialize_property(style, &full) {
        // An unset, guaranteed-invalid or cyclic property serializes as the empty string.
        None => String::new(),
        Some(css) => {
            if css.trim().eq_ignore_ascii_case("initial") {
                String::new()
            } else if css.is_empty() {
                // A set property whose value is only whitespace keeps one space.
                " ".to_string()
            } else {
                css
            }
        }
    })
}

/// One longhand or custom property's value, as `getComputedStyle` reports it.
pub fn computed_style_value(
    doc: &WaveDoc,
    node: NodeId,
    styles: &DocumentStyles,
    name: &str,
    resolved_insets: Option<[Option<f32>; 4]>,
) -> Option<String> {
    let style = element_styles(&doc.dom, node)?;
    if let Some(custom) = name.strip_prefix("--") {
        return computed_custom_property(&styles.pool, style, custom);
    }
    let id = sand::properties::lookup_property(name)?;
    if id == PropertyId::Custom || property_meta(id).name() != name {
        return None;
    }
    if computed_style_overrides(id) {
        let cx = longhand_context(doc, node, styles, style);
        return Some(
            resolved_longhand(doc, node, &styles.pool, style, &cx, id, resolved_insets)?.value,
        );
    }
    resolved_value(&styles.pool, style, id)
}

pub(crate) fn computed_style_overrides(prop: PropertyId) -> bool {
    is_size_longhand(prop)
        || is_box_edge(prop)
        || is_inset_longhand(prop)
        || is_min_size_longhand(prop)
        || matches!(
            property_meta(prop).name(),
            "grid-template-columns"
                | "grid-template-rows"
                | "transform"
                | "transform-origin"
                | "perspective-origin"
        )
}

fn physical_name(prop: PropertyId) -> &'static str {
    property_meta(resolve_logical_property(
        prop,
        WritingMode::HorizontalTb,
        Direction::Ltr,
    ))
    .name()
}

fn is_box_edge(prop: PropertyId) -> bool {
    [
        "margin-top",
        "margin-right",
        "margin-bottom",
        "margin-left",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
    ]
    .contains(&physical_name(prop))
}

fn is_inset_longhand(prop: PropertyId) -> bool {
    ["top", "right", "bottom", "left"].contains(&physical_name(prop))
}

fn is_size_longhand(prop: PropertyId) -> bool {
    ["width", "height", "inline-size", "block-size"].contains(&property_meta(prop).name())
}

fn is_min_size_longhand(prop: PropertyId) -> bool {
    [
        "min-width",
        "min-height",
        "min-inline-size",
        "min-block-size",
    ]
    .contains(&property_meta(prop).name())
}

/// Whether Typed OM may need the plain computed serialization in addition to CSSOM's
/// resolved value. Most longhands are byte-for-byte identical.
fn needs_plain_computed_value(prop: PropertyId) -> bool {
    matches!(
        prop,
        PropertyId::AccentColor
            | PropertyId::AnimationDuration
            | PropertyId::BackdropFilter
            | PropertyId::BackgroundColor
            | PropertyId::BackgroundImage
            | PropertyId::BorderBlockEndColor
            | PropertyId::BorderBlockStartColor
            | PropertyId::BorderBottomColor
            | PropertyId::BorderImageSource
            | PropertyId::BorderInlineEndColor
            | PropertyId::BorderInlineStartColor
            | PropertyId::BorderLeftColor
            | PropertyId::BorderRightColor
            | PropertyId::BorderTopColor
            | PropertyId::BoxShadow
            | PropertyId::CaretColor
            | PropertyId::ColumnRuleColor
            | PropertyId::Color
            | PropertyId::Content
            | PropertyId::Fill
            | PropertyId::Filter
            | PropertyId::ListStyleImage
            | PropertyId::MaskImage
            | PropertyId::OutlineColor
            | PropertyId::ScrollbarColor
            | PropertyId::ShapeOutside
            | PropertyId::Stroke
            | PropertyId::TextDecorationColor
            | PropertyId::TextEmphasisColor
            | PropertyId::TextShadow
            | PropertyId::WebkitTextFillColor
    ) || computed_style_overrides(prop)
}

/// Sand twin of `style::computed::plain_computed_value`: the computed serialization when
/// Typed OM may need it beside CSSOM's resolved value.
fn plain_computed_value(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
) -> Option<Option<String>> {
    if !needs_plain_computed_value(prop) {
        return Some(None);
    }
    Some(Some(resolved_value(pool, style, prop)?))
}

/// Sand twin of `style::computed::resolved_value_with`: one longhand's CSS text, with a
/// shorthand context deciding how `text-decoration-color: currentcolor` serializes.
pub(crate) fn resolved_value_with(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    for_property: Option<ShorthandId>,
) -> Option<String> {
    let value = resolved_value(pool, style, prop)?;
    match for_property {
        Some(ShorthandId::TextDecoration) => {
            Some(unresolved_alternative(pool, style, prop, &value).unwrap_or(value))
        }
        _ => Some(value),
    }
}

/// Sand twin of `style_change::write_computed_value`: appends one longhand's CSS text.
pub(crate) fn write_computed_value(
    pool: &StylePool,
    style: StyleId,
    prop: PropertyId,
    dest: &mut String,
) -> bool {
    let Some(css) = pool.serialize_property(style, property_meta(prop).name()) else {
        return false;
    };
    dest.push_str(&css);
    true
}
#[cfg(test)]
mod tests;

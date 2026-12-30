// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed and resolved style values for `getComputedStyle` and CDP.

use ::style::logical_geometry::{PhysicalSide, WritingMode};
use ::style::properties::{
    property_counts, ComputedValues, LonghandId, NonCustomPropertyId, PropertyId, ShorthandId,
};
use ::style::servo_arc::Arc;
use ::style::values::computed::length_percentage::Unpacked;
use ::style::values::computed::{
    Content, ContentItem, Length, LengthPercentage, Margin, MaxSize, Size, Transform,
};
use ::style::values::specified::box_::{Display, DisplayInside, DisplayOutside};
use serde::Serialize;
use std::cell::{Ref, RefCell};
use wasm_bindgen::prelude::*;
use wave_dom::flat_tree;
use wave_dom::{Document, NodeId};
use wave_layout::sand_style::computed::{
    containing_block_size, grid_template_resolved, is_replaced_element,
    layout_parent_is_flex_or_grid, node_layout_size, push_number_g6, raw_sticky_insets,
    snap_near_zero,
};
use wave_layout::view::Rounded;

use crate::style::cssom::{cssom_property_name, guarded};
use crate::wave_doc::WaveDoc;
use style_traits::ToCss as _;
use crate::{DomHandle, LayoutMode};

/// Borrow the document for a computed style read, first unlocking an offscreen
/// `content-visibility: auto` subtree that holds `node` so the read sees real styles.
fn borrow_for_read(doc: &RefCell<WaveDoc>, node: Option<NodeId>) -> Option<Ref<'_, WaveDoc>> {
    let Some(node) = node else {
        return doc.try_borrow().ok();
    };
    if let Ok(mut inner) = doc.try_borrow_mut() {
        inner.ensure_subtree_styled(node);
        crate::layout::geometry::ensure_node_inline_shaped(&mut inner, node);
    }
    doc.try_borrow().ok()
}

/// The style traversal culls `display: none` subtrees, so their elements store no styles;
/// `getComputedStyle` still reports them, resolved on demand and not stored.
fn element_styles(doc: &Document, node: NodeId) -> Option<Arc<ComputedValues>> {
    // A node outside the document tree has no computed style, even if it kept
    // styles from before it was removed.
    if !connected_to_document(doc, node) {
        return None;
    }
    match doc.primary_styles(node) {
        Some(styles) => Some(styles),
        None if in_undisplayed_subtree(doc, node) => doc.resolve_undisplayed_style(node),
        None => None,
    }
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

/// Whether an unstyled element's nearest styled ancestor is `display: none`. Otherwise it is
/// outside the flat tree (a slot's fallback beside assigned nodes, or an unassigned host child),
/// which browsers give no computed style.
fn in_undisplayed_subtree(doc: &Document, node: NodeId) -> bool {
    let mut cur = flat_tree::flat_parent(doc, node);
    while let Some(id) = cur {
        if let Some(styles) = doc.primary_styles(id) {
            return styles.get_box().get_display().is_none();
        }
        cur = flat_tree::flat_parent(doc, id);
    }
    false
}

/// Per-element facts that decide whether a longhand reports a used value from layout.
#[derive(Clone, Copy)]
struct LonghandContext {
    has_box: bool,
    rendered_layout_box: bool,
    width_applies: bool,
    layout_margin_available: bool,
}

impl LonghandContext {
    fn new(doc: &WaveDoc, node: NodeId, styles: &ComputedValues) -> Self {
        Self {
            has_box: has_own_box(styles),
            rendered_layout_box: rendered_layout_box(doc, node, styles),
            width_applies: width_applies(doc, node, styles),
            layout_margin_available: layout_margin_available(styles),
        }
    }

    /// Whether the used size and box metrics come from this element's layout box.
    fn has_layout_box(&self) -> bool {
        self.has_box && self.rendered_layout_box && self.width_applies
    }
}

fn display_is_boxless(display: Display) -> bool {
    (display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None)
        || display.inside() == DisplayInside::Contents
}

/// Whether the element generates a box at all: `display: none` and `contents` do not.
pub(crate) fn has_own_box(styles: &ComputedValues) -> bool {
    !display_is_boxless(*styles.get_box().get_display())
}

/// Whether the element is replaced because of its `content` value: an image
/// item in `content` replaces the element's contents, so its descendants are
/// not laid out and have no used box metrics.
/// <https://drafts.csswg.org/css-content-3/#content-property>
fn content_replaces_element(styles: &ComputedValues) -> bool {
    match styles.get_counters().content {
        Content::Items(ref items) => items
            .items
            .iter()
            .any(|item| matches!(*item, ContentItem::Image(..))),
        _ => false,
    }
}

/// Whether the element has a layout box connected to the document, not only a computed display.
fn rendered_layout_box(doc: &Document, node: NodeId, styles: &ComputedValues) -> bool {
    let no_box =
        |d: Display| d.outside() == DisplayOutside::None && d.inside() == DisplayInside::None;
    let root_id = doc.root();
    let mut connected = node == root_id;
    let mut has_box = styles.get_box().get_display().outside() != DisplayOutside::None;
    let mut cur = doc.links(node).and_then(|links| links.parent);
    while has_box {
        let Some(pid) = cur else { break };
        if doc.is_element(pid) {
            let parent_styles = doc.primary_styles(pid);
            if let Some(parent_styles) = parent_styles.as_ref() {
                if no_box(*parent_styles.get_box().get_display()) {
                    has_box = false;
                    break;
                }
                if content_replaces_element(parent_styles) {
                    has_box = false;
                    break;
                }
            }
        }
        if pid == root_id {
            connected = true;
            break;
        }
        cur = doc.links(pid).and_then(|links| links.parent);
    }
    has_box && connected
}

/// Whether a width resolves here. An element styled on demand has no box, and layout needs
/// stored styles.
fn width_applies(doc: &Document, node: NodeId, styles: &ComputedValues) -> bool {
    if doc.primary_styles(node).is_none() {
        return false;
    }
    let display = *styles.get_box().get_display();
    is_replaced_element(doc, node)
        || display.outside() != DisplayOutside::Inline
        || display.inside() != DisplayInside::Flow
}

/// Whether layout resolves this element's margins: a floating or inline box has none of its own.
fn layout_margin_available(styles: &ComputedValues) -> bool {
    !(*styles.get_box().get_float()).is_floating()
        && !matches!(
            styles.get_box().get_display().outside(),
            DisplayOutside::Inline | DisplayOutside::InternalTable
        )
}

type Props = Vec<CdpComputedProp>;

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

fn props_js(props: Option<Vec<CdpComputedProp>>) -> Result<JsValue, JsError> {
    match props {
        Some(props) => crate::json_js::to_js(&props),
        None => Ok(JsValue::NULL),
    }
}

/// Whether Typed OM may need the plain computed serialization in addition to
/// CSSOM's resolved value. Most longhands are byte-for-byte identical, so
/// serializing both for every bulk style fetch only doubles their work.
#[inline(never)]
fn needs_plain_computed_value(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::AccentColor
            | LonghandId::AnimationDuration
            | LonghandId::BackdropFilter
            | LonghandId::BackgroundColor
            | LonghandId::BackgroundImage
            | LonghandId::BorderBlockEndColor
            | LonghandId::BorderBlockStartColor
            | LonghandId::BorderBottomColor
            | LonghandId::BorderImageSource
            | LonghandId::BorderInlineEndColor
            | LonghandId::BorderInlineStartColor
            | LonghandId::BorderLeftColor
            | LonghandId::BorderRightColor
            | LonghandId::BorderTopColor
            | LonghandId::BoxShadow
            | LonghandId::CaretColor
            | LonghandId::ColumnRuleColor
            | LonghandId::Color
            | LonghandId::Content
            | LonghandId::Fill
            | LonghandId::Filter
            | LonghandId::ListStyleImage
            | LonghandId::MaskImage
            | LonghandId::OutlineColor
            | LonghandId::ScrollbarColor
            | LonghandId::ShapeOutside
            | LonghandId::Stroke
            | LonghandId::TextDecorationColor
            | LonghandId::TextEmphasisColor
            | LonghandId::TextShadow
            | LonghandId::WebkitTextFillColor
    ) || computed_style_overrides(id)
}

#[inline(never)]
fn computed_style_overrides(id: LonghandId) -> bool {
    is_size_longhand(id)
        || box_edge(id, WritingMode::empty()).is_some()
        || is_inset_longhand(id)
        || is_min_size_longhand(id)
        || matches!(
            id,
            LonghandId::GridTemplateColumns
                | LonghandId::GridTemplateRows
                | LonghandId::Transform
                | LonghandId::TransformOrigin
                | LonghandId::PerspectiveOrigin
        )
}

// ---- helpers ------------------------------------------------------

/// Serialize CSSOM's resolved transform as Blink's `matrix()` or `matrix3d()` value.
/// Percentages use the border box; numbers use six significant digits.
pub(crate) fn resolved_transform(transform: &Transform, width: f32, height: f32) -> String {
    if transform.0.is_empty() {
        return "none".to_string();
    }
    let reference = euclid::default::Rect::new(
        euclid::point2(Length::new(0.0), Length::new(0.0)),
        euclid::size2(Length::new(width), Length::new(height)),
    );
    let Ok((m, _)) = transform.to_transform_3d_matrix_f64(Some(&reference)) else {
        return "none".to_string();
    };
    // Blink chooses matrix() by the matrix being affine, not by the functions used, so
    // translateZ(0) still reads back as 2D. Snap first: rotateX(360deg) leaves sin's ~2e-16.
    let a = m.to_array().map(snap_near_zero);
    let affine = [2, 3, 6, 7, 8, 9, 11, 14].iter().all(|&i| a[i] == 0.0)
        && (a[10] - 1.0).abs() < 1e-12
        && (a[15] - 1.0).abs() < 1e-12;
    // One buffer for the whole value: no per-number String and no join.
    let mut out = String::with_capacity(96);
    if affine {
        out.push_str("matrix(");
        for (slot, &index) in [0usize, 1, 4, 5, 12, 13].iter().enumerate() {
            if slot > 0 {
                out.push_str(", ");
            }
            push_number_g6(&mut out, a[index]);
        }
    } else {
        out.push_str("matrix3d(");
        for (slot, &value) in a.iter().enumerate() {
            if slot > 0 {
                out.push_str(", ");
            }
            push_number_g6(&mut out, value);
        }
    }
    out.push(')');
    out
}

/// C's `%.6g` value on its own, as the resolved-transform test pins it.
#[cfg(test)]
pub(crate) fn css_number_g6(v: f64) -> String {
    let mut out = String::new();
    push_number_g6(&mut out, v);
    out
}

fn for_each_longhand(mut visit: impl FnMut(LonghandId)) {
    for id in NonCustomPropertyId::iter().filter_map(NonCustomPropertyId::as_longhand) {
        visit(id);
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "computedStylePseudo")]
    pub fn computed_style_pseudo(&self, node_id: u32, pseudo: &str) -> Result<JsValue, JsError> {
        props_js(self.computed_pseudo_props(node_id, pseudo))
    }

    /// The pseudo-element's longhands, or an empty list when the pseudo does not
    /// exist. `None` while the document is borrowed.
    pub(crate) fn computed_pseudo_props(&self, node_id: u32, pseudo: &str) -> Option<Props> {
        use ::style::selector_parser::PseudoElement as P;
        use ::style::stylist::RuleInclusion;
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = borrow_for_read(&self.doc, internal_id)?;
        let normalized = pseudo.trim().trim_start_matches(':').to_ascii_lowercase();
        let result = guarded(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            let Some(primary) = element_styles(&doc, node) else {
                return Vec::new();
            };
            let pseudo_enum = match normalized.as_str() {
                "before" => P::Before,
                "after" => P::After,
                "selection" => P::Selection,
                "first-letter" => P::FirstLetter,
                "first-line" => P::FirstLine,
                "marker" => P::Marker,
                _ => return Vec::new(),
            };
            let use_eager =
                pseudo_enum.is_eager() && !pseudo_enum.is_lazy_painted_highlight_pseudo();
            let lazy = || {
                let lock = doc.shared_lock();
                let guard = lock.read();
                let guards = ::style::shared_lock::StylesheetGuards::same(&guard);
                wave_dom::stylo_bridge::with_doc(&doc, |scope| {
                    doc.stylist().lazily_compute_pseudo_element_style(
                        &guards,
                        scope.node(node),
                        &pseudo_enum,
                        RuleInclusion::All,
                        &primary,
                        false,
                        None,
                    )
                })
            };
            let stored = if use_eager {
                doc.stylo_data(node)
                    .and_then(|data| data.borrow().styles.pseudos.get(&pseudo_enum).cloned())
            } else {
                None
            };
            let styles = if use_eager {
                stored.or_else(lazy)
            } else {
                lazy()
            };
            let Some(styles) = styles else {
                return Vec::new();
            };
            let mut out: Vec<CdpComputedProp> = Vec::with_capacity(property_counts::LONGHANDS);
            for_each_longhand(|id| {
                let Some(computed) = plain_computed_value(&styles, id) else {
                    return;
                };
                let Some(value) = resolved_value(&styles, id) else {
                    return;
                };
                out.push(CdpComputedProp::resolved(
                    cssom_property_name(id),
                    value,
                    computed,
                    None,
                ));
            });
            out
        });
        Some(result)
    }

    #[wasm_bindgen(js_name = "computedStyle")]
    pub fn computed_style(&self, node_id: u32) -> Result<JsValue, JsError> {
        props_js(self.computed_props(node_id))
    }

    /// Every longhand's `getComputedStyle` entry; `None` while the document is borrowed.
    pub(crate) fn computed_props(&self, node_id: u32) -> Option<Props> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = borrow_for_read(&self.doc, internal_id)?;
        let result = guarded(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            let Some(styles) = element_styles(&doc, node) else {
                return Vec::new();
            };
            let cx = LonghandContext::new(&doc, node, &styles);
            let mut out: Vec<CdpComputedProp> = Vec::with_capacity(property_counts::LONGHANDS);
            for_each_longhand(|id| {
                out.extend(self.resolved_longhand(&doc, node, &styles, &cx, id));
            });
            out
        });
        Some(result)
    }

    /// One longhand's `getComputedStyle` entry, `None` when Stylo cannot serialize it. Needs
    /// up-to-date layout: sizes, margins, paddings and transforms read used values.
    fn resolved_longhand(
        &self,
        doc: &WaveDoc,
        node: NodeId,
        styles: &ComputedValues,
        cx: &LonghandContext,
        id: LonghandId,
    ) -> Option<CdpComputedProp> {
        let computed = plain_computed_value(styles, id)?;
        if let Some((name, value)) = own_value_longhand(doc, node, styles, id) {
            return Some(CdpComputedProp::resolved(name, value, computed, None));
        }

        let mut value = match resolved_value(styles, id) {
            Some(value) => value,
            None => {
                let used = used_box_metric(doc, node, styles, id, "", cx)?;
                return Some(CdpComputedProp::resolved(
                    cssom_property_name(id),
                    used,
                    computed,
                    None,
                ));
            }
        };
        value = used_box_metric(doc, node, styles, id, &value, cx).unwrap_or(value);
        value = min_size_used_value(doc, node, id, &value, cx).unwrap_or(value);
        value = self
            .sticky_inset_used_value(doc, node, styles, id, cx)
            .unwrap_or(value);
        value = anchor_zero_inset_used_value(doc, node, id, &value, cx).unwrap_or(value);

        let unresolved = unresolved_alternative(styles, id, &value);
        Some(CdpComputedProp::resolved(
            cssom_property_name(id),
            value,
            computed,
            unresolved,
        ))
    }

    /// A sticky element's inset reports its resolved offset before over-constraint adjustment.
    fn sticky_inset_used_value(
        &self,
        doc: &WaveDoc,
        node: NodeId,
        styles: &ComputedValues,
        id: LonghandId,
        cx: &LonghandContext,
    ) -> Option<String> {
        if !cx.has_box || !is_inset_longhand(id) {
            return None;
        }
        use ::style::properties::generated::longhands::position::computed_value::T as Position;
        if *styles.get_box().get_position() != Position::Sticky {
            return None;
        }
        let wm = WritingMode::new(styles.get_inherited_box());
        let index = physical_side_index(inset_side(id, wm)?);
        let insets = raw_sticky_insets(doc, &doc.layout, node)
            .or_else(|| self.sticky_resolved_insets(node))?;
        Some(Length::new(insets[index]?).to_css_string())
    }

    // `--name`'s computed value with var() substituted, "" when unset. Scripts parseInt() CSS
    // variables read this way, and "" for a set one gave them NaN.
    fn computed_custom_property(&self, node_id: u32, name: &str) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        self.ensure_style();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = borrow_for_read(&self.doc, Some(internal_id))?;
        guarded(|| {
            let styles = element_styles(&doc, internal_id)?;
            let atom = ::stylo_atoms::Atom::from(name);
            Some(match styles.custom_properties().get_for_cssom(&atom) {
                // An unset, guaranteed-invalid (`initial`) or cyclic property
                // serializes as the empty string.
                None => String::new(),
                Some(value) => {
                    let css = value.to_css_string();
                    if css.trim().eq_ignore_ascii_case("initial") {
                        String::new()
                    } else if css.is_empty() {
                        // A set property whose value is only whitespace keeps
                        // one space, as getComputedStyle reports it.
                        " ".to_string()
                    } else {
                        css
                    }
                }
            })
        })
    }

    #[wasm_bindgen(js_name = "computedStyleValue")]
    pub fn computed_style_value(&self, node_id: u32, name: &str) -> Option<String> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        // computedStyle's bulk list holds longhands only, so a custom property answers here.
        if let Some(custom) = name.strip_prefix("--") {
            return self.computed_custom_property(node_id, custom);
        }
        let property = PropertyId::parse_enabled_for_all_content(name).ok()?;
        if let Ok(shorthand) = property.as_shorthand() {
            return self.computed_shorthand(node_id, shorthand, name);
        }
        let id = property.longhand_id()?;
        if NonCustomPropertyId::from(id).name() != name {
            return None;
        }
        self.computed_longhand(node_id, id)
    }
}

impl DomHandle {
    fn computed_longhand(&self, node_id: u32, id: LonghandId) -> Option<String> {
        if computed_style_overrides(id) {
            // Used values: lay out and resolve exactly as the bulk computedStyle does.
            self.ensure_layout();
            let internal_id = self.resolve_node_id(node_id)?;
            let doc = borrow_for_read(&self.doc, Some(internal_id))?;
            return guarded(|| {
                let styles = element_styles(&doc, internal_id)?;
                let cx = LonghandContext::new(&doc, internal_id, &styles);
                Some(
                    self.resolved_longhand(&doc, internal_id, &styles, &cx, id)?
                        .value,
                )
            });
        }
        self.ensure_style();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = borrow_for_read(&self.doc, Some(internal_id))?;
        guarded(|| {
            let styles = element_styles(&doc, internal_id)?;
            resolved_value(&styles, id)
        })
    }

    /// A shorthand put together from its own longhands. `None` leaves the answer to the bulk list:
    /// `text-decoration` reads its color in another form, and `all` has no value.
    fn computed_shorthand(&self, node_id: u32, id: ShorthandId, name: &str) -> Option<String> {
        if NonCustomPropertyId::from(id).name() != name
            || matches!(id, ShorthandId::TextDecoration | ShorthandId::All)
        {
            return None;
        }
        let mut css = String::new();
        for longhand in id.longhands() {
            let value = self.computed_longhand(node_id, longhand)?;
            let longhand = cssom_property_name(longhand);
            // `-webkit-line-clamp` is also the name of the longhand that it sets.
            if longhand == name {
                return Some(value);
            }
            css.push_str(longhand);
            css.push_str(": ");
            css.push_str(&value);
            css.push_str("; ");
        }
        Some(crate::style::cssom::ks_get_property_value(&css, name))
    }
}

/// Longhands for the physical and logical inset offsets.
fn is_inset_longhand(id: LonghandId) -> bool {
    inset_side(id, WritingMode::empty()).is_some()
}

/// A longhand whose value comes from the box or transform rather than Stylo's resolved value.
fn own_value_longhand(
    doc: &WaveDoc,
    node: NodeId,
    styles: &ComputedValues,
    id: LonghandId,
) -> Option<(&'static str, String)> {
    match id {
        LonghandId::GridTemplateColumns | LonghandId::GridTemplateRows => {
            let columns = id == LonghandId::GridTemplateColumns;
            let value = grid_template_resolved(&doc.layout, node, columns)?;
            Some((NonCustomPropertyId::from(id).name(), value))
        }
        LonghandId::Transform => Some(("transform", transform_value(doc, node, styles))),
        LonghandId::TransformOrigin | LonghandId::PerspectiveOrigin => {
            let value = origin_value(doc, node, styles, id);
            Some((NonCustomPropertyId::from(id).name(), value))
        }
        _ => None,
    }
}

/// Blink's resolved `transform`: `none` without a box, else the matrix of the used size.
fn transform_value(doc: &WaveDoc, node: NodeId, styles: &ComputedValues) -> String {
    if display_is_boxless(*styles.get_box().get_display()) {
        return "none".to_string();
    }
    let (width, height) = node_layout_size(&doc.layout, node);
    resolved_transform(styles.get_box().get_transform(), width, height)
}

/// `transform-origin` or `perspective-origin` resolved against the used border box.
fn origin_value(doc: &WaveDoc, node: NodeId, styles: &ComputedValues, id: LonghandId) -> String {
    let (width, height) = node_layout_size(&doc.layout, node);
    let box_style = styles.get_box();
    let px = |l: Length| l.to_css_string();
    let (x, y, depth) = if id == LonghandId::TransformOrigin {
        let origin = box_style.get_transform_origin().clone();
        (
            origin.horizontal.resolve(Length::new(width)),
            origin.vertical.resolve(Length::new(height)),
            Some(origin.depth),
        )
    } else {
        let origin = box_style.get_perspective_origin().clone();
        (
            origin.horizontal.resolve(Length::new(width)),
            origin.vertical.resolve(Length::new(height)),
            None,
        )
    };
    match depth {
        Some(depth) if depth.px() != 0.0 => format!("{} {} {}", px(x), px(y), px(depth)),
        _ => format!("{} {}", px(x), px(y)),
    }
}

fn plain_computed_value(styles: &ComputedValues, id: LonghandId) -> Option<Option<String>> {
    let mut computed = needs_plain_computed_value(id).then(String::new);
    if let Some(plain) = computed.as_mut() {
        if styles.computed_or_resolved_value(id, None, plain).is_err() {
            return None;
        }
    }
    Some(computed)
}

fn resolved_value_with(
    styles: &ComputedValues,
    id: LonghandId,
    for_property: PropertyId,
) -> Option<String> {
    let mut value = String::new();
    let mut ctx = ::style::values::resolved::Context {
        style: styles,
        for_property,
        current_longhand: None,
    };
    styles
        .computed_or_resolved_value(id, Some(&mut ctx), &mut value)
        .ok()?;
    Some(value)
}

/// Stylo's CSSOM resolved value for one longhand.
pub(crate) fn resolved_value(styles: &ComputedValues, id: LonghandId) -> Option<String> {
    resolved_value_with(styles, id, PropertyId::NonCustom(id.into()))
}

fn is_size_longhand(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::Width | LonghandId::Height | LonghandId::InlineSize | LonghandId::BlockSize
    )
}

/// Longhands whose used value is read from the laid-out box.
fn is_used_box_metric(id: LonghandId) -> bool {
    is_size_longhand(id) || box_edge(id, WritingMode::empty()).is_some()
}

/// The used size, margin, or padding this longhand reports from layout, when it has one.
fn used_box_metric(
    doc: &WaveDoc,
    node: NodeId,
    styles: &ComputedValues,
    id: LonghandId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_layout_box() || !is_used_box_metric(id) {
        return None;
    }
    if let Some(used) = resolved_box_edge(doc, node, styles, id, cx) {
        return Some(used);
    }
    let is_margin = is_margin_longhand(id);
    // CSSOM §4.2: margins resolve to their used value whenever the element has a
    // layout box, including `auto` margins (e.g. `margin: 0 auto` centering).
    // https://drafts.csswg.org/cssom/#resolved-value
    let wants_used = is_size_longhand(id) || (is_margin && value == "auto") || value.contains('%');
    if !wants_used || (is_margin && !cx.layout_margin_available) {
        return None;
    }

    let px = |v: f32| Length::new(if v.is_nan() { 0.0 } else { v }).to_css_string();
    let view = doc.layout.view();
    let piece = view.own_pieces(node).next()?;
    let Rounded(border_rect) = view.border_box(piece)?;
    let edges = view.edges(piece)?;
    let padding = edges.padding;
    let border = edges.border;
    let margin = view.margin(piece)?;
    let wm = WritingMode::new(styles.get_inherited_box());
    let logical_vertical = wm.is_vertical();
    let border_box = *styles.get_box_sizing()
        == ::style::properties::generated::longhands::box_sizing::computed_value::T::BorderBox;
    let content_width =
        border_rect.width - padding.left - padding.right - border.left - border.right;
    let content_height =
        border_rect.height - padding.top - padding.bottom - border.top - border.bottom;
    let (mut used_width, mut used_height) = if border_box {
        (border_rect.width, border_rect.height)
    } else {
        (content_width, content_height)
    };
    if let Some(width) = resolved_definite_axis(doc, node, styles, true) {
        used_width = width;
    }
    if let Some(height) = resolved_definite_axis(doc, node, styles, false) {
        used_height = height;
    }
    let margins = [margin.top, margin.right, margin.bottom, margin.left];
    let paddings = [padding.top, padding.right, padding.bottom, padding.left];
    let (inline_size, block_size) = if logical_vertical {
        (used_height, used_width)
    } else {
        (used_width, used_height)
    };
    Some(match id {
        LonghandId::Width => px(used_width),
        LonghandId::Height => px(used_height),
        LonghandId::InlineSize => px(inline_size),
        LonghandId::BlockSize => px(block_size),
        _ => match box_edge_side(id, wm) {
            Some(side) if is_margin => px(margins[physical_side_index(side)]),
            Some(side) => px(paddings[physical_side_index(side)]),
            None => unreachable!(),
        },
    })
}

fn resolve_lp_px(lp: &LengthPercentage, basis: f32) -> Option<f32> {
    let px = lp.resolve(Length::new(basis)).px();
    px.is_finite().then_some(px)
}

fn resolve_margin_px(margin: &Margin, basis: f32) -> Option<f32> {
    match margin {
        Margin::LengthPercentage(lp) => resolve_lp_px(lp, basis),
        Margin::Auto | Margin::AnchorSizeFunction(_) | Margin::AnchorContainingCalcFunction(_) => {
            None
        }
    }
}

/// A physical side's slot in a top, right, bottom, left array.
fn physical_side_index(side: PhysicalSide) -> usize {
    match side {
        PhysicalSide::Top => 0,
        PhysicalSide::Right => 1,
        PhysicalSide::Bottom => 2,
        PhysicalSide::Left => 3,
    }
}

fn box_edge(id: LonghandId, wm: WritingMode) -> Option<(PhysicalSide, bool)> {
    let (side, margin) = match id.to_physical(wm) {
        LonghandId::MarginTop => (PhysicalSide::Top, true),
        LonghandId::PaddingTop => (PhysicalSide::Top, false),
        LonghandId::MarginRight => (PhysicalSide::Right, true),
        LonghandId::PaddingRight => (PhysicalSide::Right, false),
        LonghandId::MarginBottom => (PhysicalSide::Bottom, true),
        LonghandId::PaddingBottom => (PhysicalSide::Bottom, false),
        LonghandId::MarginLeft => (PhysicalSide::Left, true),
        LonghandId::PaddingLeft => (PhysicalSide::Left, false),
        _ => return None,
    };
    Some((side, margin))
}

fn box_edge_side(id: LonghandId, wm: WritingMode) -> Option<PhysicalSide> {
    Some(box_edge(id, wm)?.0)
}

fn is_margin_longhand(id: LonghandId) -> bool {
    box_edge(id, WritingMode::empty()).is_some_and(|(_, margin)| margin)
}

fn inset_side(id: LonghandId, wm: WritingMode) -> Option<PhysicalSide> {
    Some(match id.to_physical(wm) {
        LonghandId::Top => PhysicalSide::Top,
        LonghandId::Right => PhysicalSide::Right,
        LonghandId::Bottom => PhysicalSide::Bottom,
        LonghandId::Left => PhysicalSide::Left,
        _ => return None,
    })
}

/// An inset or margin that an anchor places reports `auto` as `0px`.
fn anchor_zero_inset_used_value(
    doc: &WaveDoc,
    node: NodeId,
    id: LonghandId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_layout_box() || value != "auto" {
        return None;
    }
    let horizontal = match id {
        LonghandId::Left | LonghandId::Right | LonghandId::MarginLeft | LonghandId::MarginRight => {
            true
        }
        LonghandId::Top | LonghandId::Bottom | LonghandId::MarginTop | LonghandId::MarginBottom => {
            false
        }
        _ => return None,
    };
    let view = doc.layout.view();
    let piece = view.own_pieces(node).next()?;
    let axes = view.anchor_zero_axes(piece)?;
    let bit = if horizontal { 1 } else { 2 };
    (axes & bit != 0).then(|| "0px".to_string())
}

fn resolved_box_edge(
    doc: &WaveDoc,
    node: NodeId,
    styles: &ComputedValues,
    id: LonghandId,
    cx: &LonghandContext,
) -> Option<String> {
    let wm = WritingMode::new(styles.get_inherited_box());
    let side = box_edge_side(id, wm)?;
    let (width, height) = containing_block_size(&doc.layout, node)?;
    let basis = if wm.is_vertical() { height } else { width };
    let px = if is_margin_longhand(id) {
        if !cx.layout_margin_available {
            return None;
        }
        let margin = styles.get_margin();
        let sides = [
            &margin.margin_top,
            &margin.margin_right,
            &margin.margin_bottom,
            &margin.margin_left,
        ];
        resolve_margin_px(sides[physical_side_index(side)], basis)?
    } else {
        let padding = styles.get_padding();
        let sides = [
            &padding.padding_top.0,
            &padding.padding_right.0,
            &padding.padding_bottom.0,
            &padding.padding_left.0,
        ];
        resolve_lp_px(sides[physical_side_index(side)], basis)?.max(0.0)
    };
    Some(Length::new(px).to_css_string())
}

/// Resolve a definite `width` or `height` against the containing block, keeping sub-pixel
/// values that rounded fragment geometry loses.
fn resolved_definite_axis(
    doc: &WaveDoc,
    node: NodeId,
    styles: &ComputedValues,
    horizontal: bool,
) -> Option<f32> {
    let pos = styles.get_position();
    let size = if horizontal { &pos.width } else { &pos.height };
    let Size::LengthPercentage(lp) = size else {
        return None;
    };
    if !horizontal && depends_on_basis(&lp.0, 1.0) {
        return None;
    }
    if horizontal {
        let view = doc.layout.view();
        let grid_item = view
            .own_pieces(node)
            .next()
            .and_then(|piece| view.parent(piece))
            .is_some_and(|parent| view.grid_info(parent).is_some());
        if grid_item && depends_on_basis(&lp.0, 100.0) {
            return None;
        }
    }
    let (width, height) = containing_block_size(&doc.layout, node)?;
    let basis = if horizontal { width } else { height };
    let raw = lp.0.resolve(Length::new(basis)).px();
    if !raw.is_finite() {
        return None;
    }
    let value = raw.max(0.0);
    let (min, max) = if horizontal {
        (
            definite_min(&pos.min_width, basis)?,
            definite_max(&pos.max_width, basis)?,
        )
    } else {
        (
            definite_min(&pos.min_height, basis)?,
            definite_max(&pos.max_height, basis)?,
        )
    };
    Some(value.clamp(min, max.max(min)))
}

fn is_min_size_longhand(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::MinWidth
            | LonghandId::MinHeight
            | LonghandId::MinInlineSize
            | LonghandId::MinBlockSize
    )
}

fn depends_on_basis(lp: &LengthPercentage, high: f32) -> bool {
    match lp.unpack() {
        Unpacked::Percentage(_) => true,
        Unpacked::Calc(calc) => {
            calc.resolve(Length::new(0.0)).px() != calc.resolve(Length::new(high)).px()
        }
        Unpacked::Length(_) => false,
    }
}

fn definite_min(size: &Size, basis: f32) -> Option<f32> {
    match size {
        Size::LengthPercentage(lp) => resolve_lp_px(&lp.0, basis).map(|value| value.max(0.0)),
        Size::Auto => Some(0.0),
        _ => None,
    }
}

fn definite_max(size: &MaxSize, basis: f32) -> Option<f32> {
    match size {
        MaxSize::LengthPercentage(lp) => resolve_lp_px(&lp.0, basis).map(|value| value.max(0.0)),
        MaxSize::None => Some(f32::INFINITY),
        _ => None,
    }
}

/// `min-*: auto` reads as `0px` outside a flex or grid item, where Stylo leaves it unresolved.
fn min_size_used_value(
    doc: &WaveDoc,
    node: NodeId,
    id: LonghandId,
    value: &str,
    cx: &LonghandContext,
) -> Option<String> {
    if !cx.has_box || value != "auto" {
        return None;
    }
    if !is_min_size_longhand(id) || layout_parent_is_flex_or_grid(&doc.layout, node) {
        return None;
    }
    Some("0px".to_string())
}

/// Typed OM's `computed` alternative for `text-decoration-color`, when the shorthand differs.
fn unresolved_alternative(styles: &ComputedValues, id: LonghandId, value: &str) -> Option<String> {
    if id != LonghandId::TextDecorationColor {
        return None;
    }
    let alternative = resolved_value_with(
        styles,
        id,
        PropertyId::NonCustom(ShorthandId::TextDecoration.into()),
    )?;
    (alternative != value).then_some(alternative)
}

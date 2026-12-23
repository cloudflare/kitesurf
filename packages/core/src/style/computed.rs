// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed and resolved style values for `getComputedStyle` and CDP.

use std::panic;

use ::style::logical_geometry::{LogicalSide, PhysicalSide, WritingMode};
use ::style::properties::{property_counts, LonghandId, NonCustomPropertyId, ShorthandId};
use ::style::values::computed::{Length, LengthPercentage, Margin};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wave_dom::flat_tree;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::FragmentPayload;
use wave_layout::style_extract::{
    BoxStyle, DisplayMode, GridLine, GridLineNameList, GridTrackList, PositionKind, TrackSize,
};

use crate::style::cssom::cssom_property_name;
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

/// The style traversal culls `display: none` subtrees, so their elements store no styles;
/// `getComputedStyle` still reports them, resolved on demand and not stored.
fn element_styles(
    doc: &Document,
    node: NodeId,
) -> Option<::style::servo_arc::Arc<::style::properties::ComputedValues>> {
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

struct ExpandedAxis {
    len: usize,
    before: usize,
    repeated: usize,
    auto_count: usize,
}

fn grid_template_resolved(doc: &WaveDoc, node_id: NodeId, columns: bool) -> Option<String> {
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node_id)
        .iter()
        .copied()
        .find(|&id| {
            tree.get(id)
                .is_some_and(|f| matches!(f.payload(), FragmentPayload::Grid(_)))
        })?;
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Grid(index) = fragment.payload() else {
        return None;
    };
    let info = tree.grid_info(index)?;
    let boxes = doc.layout.boxes();
    let style = boxes.style(fragment.box_id)?;
    let list = if columns {
        &style.grid_template_columns
    } else {
        &style.grid_template_rows
    };
    if matches!(list, GridTrackList::Subgrid) {
        return None;
    }
    let sizes = if columns {
        &info.col_sizes
    } else {
        &info.row_sizes
    };
    let content = if columns {
        let width = fragment.border_rect.width;
        let padding = style.padding[1].resolve_or_zero(Some(width))
            + style.padding[3].resolve_or_zero(Some(width));
        (width - padding - style.border[1] - style.border[3]).max(0.0)
    } else {
        let height = fragment.border_rect.height;
        let padding = style.padding[0].resolve_or_zero(Some(height))
            + style.padding[2].resolve_or_zero(Some(height));
        (height - padding - style.border[0] - style.border[2]).max(0.0)
    };
    let gap = if columns {
        style.column_gap.resolve(content).max(0.0)
    } else {
        style.row_gap.resolve(content).max(0.0)
    };
    let mut expanded = expand_axis(list, content, gap)?;
    expanded.len = expanded.len.max(area_extent(style, columns));
    let explicit_len = expanded.len;
    let has_items = boxes.children(fragment.box_id).any(|child| {
        boxes.style(child).is_some_and(|child_style| {
            !matches!(
                child_style.position,
                PositionKind::Absolute | PositionKind::Fixed
            )
        })
    });
    if explicit_len == 0 && !has_items {
        return None;
    }
    let mut least_start = 0isize;
    for child in boxes.children(fragment.box_id) {
        let Some(child_style) = boxes.style(child) else {
            continue;
        };
        if matches!(
            child_style.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) {
            continue;
        }
        let (start_line, end_line) = if columns {
            child_style.grid_column
        } else {
            child_style.grid_row
        };
        let index = |line: GridLine| match line {
            GridLine::Line(n) if n > 0 => Some(isize::from(n) - 1),
            GridLine::Line(n) if n < 0 => Some(explicit_len as isize + 1 + isize::from(n)),
            _ => None,
        };
        let start = index(start_line)
            .or_else(|| index(end_line).map(|end| end - 1))
            .unwrap_or(0);
        least_start = least_start.min(start);
    }
    let total = sizes.len();
    let leading = usize::try_from(least_start.saturating_neg())
        .unwrap_or(0)
        .min(total);
    let kept_explicit = total - leading;
    let kept_explicit_len = kept_explicit.min(explicit_len);
    let explicit_sizes = build_explicit_sizes(&expanded, sizes, leading, kept_explicit_len);
    let names = axis_names(style, columns, explicit_len, expanded.auto_count);
    let mut tokens: Vec<String> = Vec::new();
    for &size in &sizes[..leading] {
        tokens.push(format_px(size));
    }
    for (idx, &size) in explicit_sizes.iter().enumerate() {
        push_names(&mut tokens, names.get(idx));
        tokens.push(format_px(size));
    }
    push_names(&mut tokens, names.get(explicit_sizes.len()));
    for &size in sizes.iter().skip(leading + explicit_len) {
        tokens.push(format_px(size));
    }
    Some(tokens.join(" "))
}

fn format_px(size: f32) -> String {
    let snapped = (size * 60.0).round() / 60.0;
    let snapped = if snapped == 0.0 { 0.0 } else { snapped };
    format!("{snapped}px")
}

fn push_names(tokens: &mut Vec<String>, names: Option<&Vec<String>>) {
    if let Some(names) = names {
        if !names.is_empty() {
            tokens.push(format!("[{}]", names.join(" ")));
        }
    }
}

fn area_extent(style: &BoxStyle, columns: bool) -> usize {
    style.grid_rare().map_or(0, |grid| {
        grid.areas
            .iter()
            .map(|area| {
                if columns {
                    area.col_end.saturating_sub(1) as usize
                } else {
                    area.row_end.saturating_sub(1) as usize
                }
            })
            .max()
            .unwrap_or(0)
    })
}

fn auto_repeat_px(track: &TrackSize, basis: f32) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some((*px).max(0.0)),
        TrackSize::Percent(pct) => Some((basis * pct).max(0.0)),
        TrackSize::Calc { px, pct } => Some((px + basis * pct).max(0.0)),
        TrackSize::Math(math) => Some(math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, max) => {
            let min_px = auto_repeat_px(min, basis);
            match auto_repeat_px(max, basis) {
                Some(max_px) => Some(max_px.max(min_px.unwrap_or(0.0))),
                None => min_px,
            }
        }
        _ => None,
    }
}

fn expand_axis(list: &GridTrackList, basis: f32, gap: f32) -> Option<ExpandedAxis> {
    match list {
        GridTrackList::Tracks(tracks) => Some(ExpandedAxis {
            len: tracks.len(),
            before: tracks.len(),
            repeated: 0,
            auto_count: 0,
        }),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => {
            let repeat_sum: f32 = repeated
                .iter()
                .map(|track| auto_repeat_px(track, basis).unwrap_or(0.0))
                .sum();
            let fixed_non_repeat: f32 = before
                .iter()
                .chain(after.iter())
                .filter_map(|track| auto_repeat_px(track, basis))
                .sum();
            let fixed_count = before.len() + after.len();
            let denominator = repeat_sum + gap.max(0.0) * repeated.len() as f32;
            let count = if repeated.is_empty() || denominator <= 0.0 {
                1
            } else {
                let numerator =
                    basis - fixed_non_repeat - gap.max(0.0) * (fixed_count as f32 - 1.0);
                let raw = (numerator / denominator).max(0.0);
                (raw.floor() as usize).max(1).min(1024)
            };
            let repeated_len = repeated.len().saturating_mul(count);
            Some(ExpandedAxis {
                len: before.len() + repeated_len + after.len(),
                before: before.len(),
                repeated: repeated_len,
                auto_count: count,
            })
        }
        GridTrackList::Subgrid => None,
    }
}

fn build_explicit_sizes(
    expanded: &ExpandedAxis,
    sizes: &[f32],
    leading: usize,
    kept_len: usize,
) -> Vec<f32> {
    let end = leading.saturating_add(kept_len).min(sizes.len());
    let kept = &sizes[leading.min(end)..end];
    if expanded.repeated == 0 {
        let mut out = kept.to_vec();
        out.resize(expanded.len, 0.0);
        return out;
    }
    let after_len = expanded
        .len
        .saturating_sub(expanded.before + expanded.repeated);
    let mut out = Vec::with_capacity(expanded.len);
    let mut cursor = 0usize;
    for _ in 0..expanded.before {
        out.push(kept.get(cursor).copied().unwrap_or(0.0));
        cursor += 1;
    }
    let kept_repeat = kept.len().saturating_sub(expanded.before + after_len);
    for index in 0..expanded.repeated {
        if index < kept_repeat {
            out.push(kept.get(cursor).copied().unwrap_or(0.0));
            cursor += 1;
        } else {
            out.push(0.0);
        }
    }
    for _ in 0..after_len {
        out.push(kept.get(cursor).copied().unwrap_or(0.0));
        cursor += 1;
    }
    out
}

fn expand_names(raw: &GridLineNameList, auto_count: usize) -> Vec<Vec<String>> {
    if !raw.auto_repeat {
        return raw.before.clone();
    }
    let mut out = raw.before.clone();
    if out.is_empty() {
        out.push(Vec::new());
    }
    let rlen = raw.repeated.len().saturating_sub(1);
    for _ in 0..auto_count {
        if let Some(first) = raw.repeated.first() {
            if let Some(last) = out.last_mut() {
                last.extend(first.iter().cloned());
            }
        }
        for index in 0..rlen {
            out.push(raw.repeated.get(index + 1).cloned().unwrap_or_default());
        }
    }
    if let Some(first) = raw.after.first() {
        if let Some(last) = out.last_mut() {
            last.extend(first.iter().cloned());
        }
    }
    for boundary in raw.after.iter().skip(1) {
        out.push(boundary.clone());
    }
    out
}

fn axis_names(
    style: &BoxStyle,
    columns: bool,
    explicit_len: usize,
    auto_count: usize,
) -> Vec<Vec<String>> {
    let mut names = style.grid_rare().map_or_else(
        || vec![Vec::new(); explicit_len + 1],
        |grid| {
            let raw = if columns {
                &grid.col_names
            } else {
                &grid.row_names
            };
            expand_names(raw, auto_count)
        },
    );
    if names.len() < explicit_len + 1 {
        names.resize_with(explicit_len + 1, Vec::new);
    }
    if let Some(grid) = style.grid_rare() {
        for area in &grid.areas {
            let (start, end) = if columns {
                (area.col_start, area.col_end)
            } else {
                (area.row_start, area.row_end)
            };
            let start = start.saturating_sub(1) as usize;
            let end = end.saturating_sub(1) as usize;
            if start < names.len() {
                let name = format!("{}-start", area.name);
                if !names[start].contains(&name) {
                    names[start].push(name);
                }
            }
            if end < names.len() {
                let name = format!("{}-end", area.name);
                if !names[end].contains(&name) {
                    names[end].push(name);
                }
            }
        }
    }
    names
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
    fn new(doc: &WaveDoc, node: NodeId, styles: &::style::properties::ComputedValues) -> Self {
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

/// Whether the element generates a box at all: `display: none` and `contents` do not.
fn has_own_box(styles: &::style::properties::ComputedValues) -> bool {
    use ::style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = *styles.get_box().get_display();
    !(display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None)
        && display.inside() != DisplayInside::Contents
}

/// Whether the element is replaced because of its `content` value: an image
/// item in `content` replaces the element's contents, so its descendants are
/// not laid out and have no used box metrics.
/// <https://drafts.csswg.org/css-content-3/#content-property>
fn content_replaces_element(styles: &::style::properties::ComputedValues) -> bool {
    use ::style::values::computed::{Content, ContentItem};
    match styles.get_counters().content {
        Content::Items(ref items) => items
            .items
            .iter()
            .any(|item| matches!(*item, ContentItem::Image(..))),
        _ => false,
    }
}

/// Whether the element has a layout box connected to the document, not only a computed display.
fn rendered_layout_box(
    doc: &Document,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
) -> bool {
    use ::style::values::specified::box_::DisplayOutside;
    let no_box = |d: ::style::values::specified::box_::Display| {
        use ::style::values::specified::box_::{DisplayInside, DisplayOutside};
        d.outside() == DisplayOutside::None && d.inside() == DisplayInside::None
    };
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

/// Whether the element is replaced by tag, matching the layout engine's leaf boxes.
fn is_replaced_element(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    matches!(
        &*el.local_name,
        "img" | "svg" | "canvas" | "video" | "embed" | "iframe"
    )
}

/// Whether a width resolves here. An element styled on demand has no box, and layout needs
/// stored styles.
fn width_applies(
    doc: &Document,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
) -> bool {
    use ::style::values::specified::box_::{DisplayInside, DisplayOutside};
    if doc.primary_styles(node).is_none() {
        return false;
    }
    let display = *styles.get_box().get_display();
    is_replaced_element(doc, node)
        || display.outside() != DisplayOutside::Inline
        || display.inside() != DisplayInside::Flow
}

/// Whether layout resolves this element's margins: a floating or inline box has none of its own.
fn layout_margin_available(styles: &::style::properties::ComputedValues) -> bool {
    use ::style::values::specified::box_::DisplayOutside;
    !(*styles.get_box().get_float()).is_floating()
        && !matches!(
            styles.get_box().get_display().outside(),
            DisplayOutside::Inline | DisplayOutside::InternalTable
        )
}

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

/// Whether Typed OM may need the plain computed serialization in addition to
/// CSSOM's resolved value. Most longhands are byte-for-byte identical, so
/// serializing both for every bulk style fetch only doubles their work.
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

fn computed_style_overrides(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::GridTemplateColumns
            | LonghandId::GridTemplateRows
            | LonghandId::Transform
            | LonghandId::TransformOrigin
            | LonghandId::PerspectiveOrigin
            | LonghandId::Width
            | LonghandId::Height
            | LonghandId::InlineSize
            | LonghandId::BlockSize
            | LonghandId::MarginTop
            | LonghandId::MarginRight
            | LonghandId::MarginBottom
            | LonghandId::MarginLeft
            | LonghandId::MarginBlockStart
            | LonghandId::MarginBlockEnd
            | LonghandId::MarginInlineStart
            | LonghandId::MarginInlineEnd
            | LonghandId::PaddingTop
            | LonghandId::PaddingRight
            | LonghandId::PaddingBottom
            | LonghandId::PaddingLeft
            | LonghandId::PaddingBlockStart
            | LonghandId::PaddingBlockEnd
            | LonghandId::PaddingInlineStart
            | LonghandId::PaddingInlineEnd
            | LonghandId::MinWidth
            | LonghandId::MinHeight
            | LonghandId::MinInlineSize
            | LonghandId::MinBlockSize
            | LonghandId::Top
            | LonghandId::Right
            | LonghandId::Bottom
            | LonghandId::Left
            | LonghandId::InsetBlockStart
            | LonghandId::InsetBlockEnd
            | LonghandId::InsetInlineStart
            | LonghandId::InsetInlineEnd
    )
}

// ---- helpers ------------------------------------------------------

/// Serialize CSSOM's resolved transform as Blink's `matrix()` or `matrix3d()` value.
/// Percentages use the border box; numbers use six significant digits.
fn resolved_transform(
    transform: &::style::values::computed::Transform,
    width: f32,
    height: f32,
) -> String {
    type CLen = ::style::values::computed::Length;
    if transform.0.is_empty() {
        return "none".to_string();
    }
    let reference = euclid::default::Rect::new(
        euclid::point2(CLen::new(0.0), CLen::new(0.0)),
        euclid::size2(CLen::new(width), CLen::new(height)),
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
    let (name, values) = if affine {
        ("matrix", vec![a[0], a[1], a[4], a[5], a[12], a[13]])
    } else {
        ("matrix3d", a.to_vec())
    };
    let values: Vec<String> = values.into_iter().map(css_number_g6).collect();
    format!("{name}({})", values.join(", "))
}

/// Snap trigonometric residue so quarter-turn rotations match Blink.
fn snap_near_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 {
        0.0
    } else {
        v
    }
}

/// C's `%.6g`, which Blink's resolved-value numbers follow, with near-zero snapped to 0.
pub(crate) fn css_number_g6(v: f64) -> String {
    let v = snap_near_zero(v);
    if v == 0.0 {
        return "0".to_string();
    }
    let trim = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    let sci = format!("{v:.5e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..6).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim(mantissa.to_string()), exponent.abs());
    }
    let decimals = (5 - exponent).max(0) as usize;
    trim(format!("{v:.decimals$}"))
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "computedStylePseudo")]
    pub fn computed_style_pseudo(&self, node_id: u32, pseudo: &str) -> Result<JsValue, JsError> {
        match self.computed_pseudo_props(node_id, pseudo) {
            Some(props) => {
                serde_wasm_bindgen::to_value(&props).map_err(|e| JsError::new(&e.to_string()))
            }
            None => Ok(JsValue::NULL),
        }
    }

    /// The pseudo-element's longhands, or an empty list when the pseudo does not
    /// exist. `None` while the document is borrowed.
    pub(crate) fn computed_pseudo_props(
        &self,
        node_id: u32,
        pseudo: &str,
    ) -> Option<Vec<CdpComputedProp>> {
        use ::style::selector_parser::PseudoElement as P;
        use ::style::stylist::RuleInclusion;
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = self.doc.try_borrow().ok()?;
        let normalized = pseudo.trim().trim_start_matches(':').to_ascii_lowercase();
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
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
                let _doc_guard = wave_dom::stylo_bridge::DocGuard::set(&doc);
                doc.stylist().lazily_compute_pseudo_element_style(
                    &guards,
                    wave_dom::stylo_bridge::WaveNode::new(node),
                    &pseudo_enum,
                    RuleInclusion::All,
                    &primary,
                    false,
                    None,
                )
            };
            let stored = if use_eager {
                doc.element(node).and_then(|el| {
                    let data = el.stylo_data.borrow();
                    data.styles.pseudos.get(&pseudo_enum).cloned()
                })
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
            let n = property_counts::LONGHANDS;
            let mut out: Vec<CdpComputedProp> = Vec::with_capacity(n);
            // SAFETY: LonghandId is repr(u16) with consecutive values from the
            // generated property list that defines `LONGHANDS`.
            for i in 0..(n as u16) {
                let id: LonghandId = unsafe { std::mem::transmute::<u16, LonghandId>(i) };
                let mut computed = needs_plain_computed_value(id).then(String::new);
                if let Some(computed) = computed.as_mut() {
                    if styles
                        .computed_or_resolved_value(id, None, computed)
                        .is_err()
                    {
                        continue;
                    }
                }
                let mut value = String::new();
                let mut resolved_ctx = ::style::values::resolved::Context {
                    style: &styles,
                    for_property: ::style::properties::PropertyId::NonCustom(id.into()),
                    current_longhand: None,
                };
                if styles
                    .computed_or_resolved_value(id, Some(&mut resolved_ctx), &mut value)
                    .is_err()
                {
                    continue;
                }
                let name = cssom_property_name(id);
                out.push(CdpComputedProp {
                    name: name.to_string(),
                    computed: computed.filter(|computed| computed != &value),
                    value,
                    unresolved: None,
                });
            }
            out
        }));
        Some(result.unwrap_or_default())
    }

    #[wasm_bindgen(js_name = "computedStyle")]
    pub fn computed_style(&self, node_id: u32) -> Result<JsValue, JsError> {
        match self.computed_props(node_id) {
            Some(props) => {
                serde_wasm_bindgen::to_value(&props).map_err(|e| JsError::new(&e.to_string()))
            }
            None => Ok(JsValue::NULL),
        }
    }

    /// Every longhand's `getComputedStyle` entry; `None` while the document is borrowed.
    pub(crate) fn computed_props(&self, node_id: u32) -> Option<Vec<CdpComputedProp>> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = self.doc.try_borrow().ok()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            let Some(styles) = element_styles(&doc, node) else {
                return Vec::new();
            };
            let cx = LonghandContext::new(&doc, node, &styles);
            let n = property_counts::LONGHANDS;
            let mut out: Vec<CdpComputedProp> = Vec::with_capacity(n);
            // SAFETY: LonghandId is repr(u16) with consecutive values from the
            // generated property list that defines `LONGHANDS`.
            for i in 0..(n as u16) {
                let id: LonghandId = unsafe { std::mem::transmute::<u16, LonghandId>(i) };
                out.extend(self.resolved_longhand(&doc, node, &styles, &cx, id));
            }
            out
        }));
        Some(result.unwrap_or_default())
    }

    /// One longhand's `getComputedStyle` entry, `None` when Stylo cannot serialize it. Needs
    /// up-to-date layout: sizes, margins, paddings and transforms read used values.
    fn resolved_longhand(
        &self,
        doc: &WaveDoc,
        node: NodeId,
        styles: &::style::properties::ComputedValues,
        cx: &LonghandContext,
        id: LonghandId,
    ) -> Option<CdpComputedProp> {
        let mut computed = needs_plain_computed_value(id).then(String::new);
        if let Some(plain) = computed.as_mut() {
            if styles.computed_or_resolved_value(id, None, plain).is_err() {
                return None;
            }
        }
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
        if let Some(used) = used_box_metric(doc, node, styles, id, &value, cx) {
            value = used;
        }
        if let Some(used) = min_size_used_value(doc, node, id, &value, cx) {
            value = used;
        }
        if let Some(used) = self.sticky_inset_used_value(doc, node, styles, id, cx) {
            value = used;
        }
        if let Some(used) = anchor_zero_inset_used_value(doc, node, id, &value, cx) {
            value = used;
        }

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
        styles: &::style::properties::ComputedValues,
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
        let physical = match id {
            LonghandId::Top => PhysicalSide::Top,
            LonghandId::Right => PhysicalSide::Right,
            LonghandId::Bottom => PhysicalSide::Bottom,
            LonghandId::Left => PhysicalSide::Left,
            LonghandId::InsetBlockStart => LogicalSide::BlockStart.to_physical(wm),
            LonghandId::InsetBlockEnd => LogicalSide::BlockEnd.to_physical(wm),
            LonghandId::InsetInlineStart => LogicalSide::InlineStart.to_physical(wm),
            LonghandId::InsetInlineEnd => LogicalSide::InlineEnd.to_physical(wm),
            _ => return None,
        };
        let index = match physical {
            PhysicalSide::Top => 0,
            PhysicalSide::Right => 1,
            PhysicalSide::Bottom => 2,
            PhysicalSide::Left => 3,
        };
        use style_traits::ToCss as _;
        type CLen = ::style::values::computed::Length;
        let insets =
            Self::raw_sticky_insets(doc, node).or_else(|| self.sticky_resolved_insets(node))?;
        Some(CLen::new(insets[index]?).to_css_string())
    }

    /// Sticky insets resolved against the per-axis scrollport before adjustment.
    fn raw_sticky_insets(doc: &WaveDoc, node: NodeId) -> Option<[Option<f32>; 4]> {
        let tree = doc.layout.fragments();
        let fragment = tree
            .fragments_for_node(node)
            .iter()
            .copied()
            .find_map(|frag_id| {
                let fragment = tree.get(frag_id)?;
                matches!(fragment.payload(), FragmentPayload::Sticky(_)).then_some(fragment)
            })?;
        let box_style = doc.layout.boxes().style(fragment.box_id)?;
        let viewport = doc.viewport();
        let viewport = wave_layout::geometry::PhysicalSize {
            width: viewport.width,
            height: viewport.height,
        };
        wave_layout::query::sticky_raw_insets(tree, node, box_style.inset, viewport)
    }

    // `--name`'s computed value with var() substituted, "" when unset. Scripts parseInt() CSS
    // variables read this way, and "" for a set one gave them NaN.
    fn computed_custom_property(&self, node_id: u32, name: &str) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        self.ensure_style();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            use style_traits::ToCss as _;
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
        }))
        .ok()
        .flatten()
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
        let id = ::style::properties::PropertyId::parse_enabled_for_all_content(name)
            .ok()?
            .longhand_id()?;
        if NonCustomPropertyId::from(id).name() != name {
            return None;
        }
        if computed_style_overrides(id) {
            // Used values: lay out and resolve exactly as the bulk computedStyle does.
            self.ensure_layout();
            let internal_id = self.resolve_node_id(node_id)?;
            let doc = self.doc.try_borrow().ok()?;
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let styles = element_styles(&doc, internal_id)?;
                let cx = LonghandContext::new(&doc, internal_id, &styles);
                Some(
                    self.resolved_longhand(&doc, internal_id, &styles, &cx, id)?
                        .value,
                )
            }))
            .ok()
            .flatten();
        }
        self.ensure_style();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let styles = element_styles(&doc, internal_id)?;
            let mut value = String::new();
            let mut ctx = ::style::values::resolved::Context {
                style: &styles,
                for_property: ::style::properties::PropertyId::NonCustom(id.into()),
                current_longhand: None,
            };
            styles
                .computed_or_resolved_value(id, Some(&mut ctx), &mut value)
                .ok()?;
            Some(value)
        }))
        .ok()
        .flatten()
    }
}

/// Longhands for the physical and logical inset offsets.
fn is_inset_longhand(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::Top
            | LonghandId::Right
            | LonghandId::Bottom
            | LonghandId::Left
            | LonghandId::InsetBlockStart
            | LonghandId::InsetBlockEnd
            | LonghandId::InsetInlineStart
            | LonghandId::InsetInlineEnd
    )
}

/// A longhand whose value comes from the box or transform rather than Stylo's resolved value.
fn own_value_longhand(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
    id: LonghandId,
) -> Option<(&'static str, String)> {
    match id {
        LonghandId::GridTemplateColumns | LonghandId::GridTemplateRows => {
            let columns = id == LonghandId::GridTemplateColumns;
            let value = grid_template_resolved(doc, node, columns)?;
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

fn node_layout_size(doc: &WaveDoc, node: NodeId) -> (f32, f32) {
    let tree = doc.layout.fragments();
    tree.fragments_for_node(node)
        .first()
        .and_then(|&id| tree.get(id))
        .map_or((0.0, 0.0), |f| (f.border_rect.width, f.border_rect.height))
}

/// Blink's resolved `transform`: `none` without a box, else the matrix of the used size.
fn transform_value(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
) -> String {
    use ::style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = *styles.get_box().get_display();
    let boxless = (display.outside() == DisplayOutside::None
        && display.inside() == DisplayInside::None)
        || display.inside() == DisplayInside::Contents;
    if boxless {
        return "none".to_string();
    }
    let (width, height) = node_layout_size(doc, node);
    resolved_transform(styles.get_box().get_transform(), width, height)
}

/// `transform-origin` or `perspective-origin` resolved against the used border box.
fn origin_value(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
    id: LonghandId,
) -> String {
    use style_traits::ToCss as _;
    type CLen = ::style::values::computed::Length;
    let (width, height) = node_layout_size(doc, node);
    let box_style = styles.get_box();
    let px = |l: CLen| l.to_css_string();
    if id == LonghandId::TransformOrigin {
        let origin = box_style.get_transform_origin().clone();
        let x = origin.horizontal.resolve(CLen::new(width));
        let y = origin.vertical.resolve(CLen::new(height));
        return if origin.depth.px() == 0.0 {
            format!("{} {}", px(x), px(y))
        } else {
            format!("{} {} {}", px(x), px(y), px(origin.depth))
        };
    }
    let origin = box_style.get_perspective_origin().clone();
    let x = origin.horizontal.resolve(CLen::new(width));
    let y = origin.vertical.resolve(CLen::new(height));
    format!("{} {}", px(x), px(y))
}

/// Stylo's CSSOM resolved value for one longhand.
fn resolved_value(styles: &::style::properties::ComputedValues, id: LonghandId) -> Option<String> {
    let mut value = String::new();
    let mut ctx = ::style::values::resolved::Context {
        style: styles,
        for_property: ::style::properties::PropertyId::NonCustom(id.into()),
        current_longhand: None,
    };
    styles
        .computed_or_resolved_value(id, Some(&mut ctx), &mut value)
        .ok()?;
    Some(value)
}

/// Longhands whose used value is read from the laid-out box.
fn is_used_box_metric(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::Width
            | LonghandId::Height
            | LonghandId::InlineSize
            | LonghandId::BlockSize
            | LonghandId::MarginTop
            | LonghandId::MarginRight
            | LonghandId::MarginBottom
            | LonghandId::MarginLeft
            | LonghandId::MarginBlockStart
            | LonghandId::MarginBlockEnd
            | LonghandId::MarginInlineStart
            | LonghandId::MarginInlineEnd
            | LonghandId::PaddingTop
            | LonghandId::PaddingRight
            | LonghandId::PaddingBottom
            | LonghandId::PaddingLeft
            | LonghandId::PaddingBlockStart
            | LonghandId::PaddingBlockEnd
            | LonghandId::PaddingInlineStart
            | LonghandId::PaddingInlineEnd
    )
}

/// The used size, margin, or padding this longhand reports from layout, when it has one.
fn used_box_metric(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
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
    let is_size = matches!(
        id,
        LonghandId::Width | LonghandId::Height | LonghandId::InlineSize | LonghandId::BlockSize
    );
    let is_margin = matches!(
        id,
        LonghandId::MarginTop
            | LonghandId::MarginRight
            | LonghandId::MarginBottom
            | LonghandId::MarginLeft
            | LonghandId::MarginBlockStart
            | LonghandId::MarginBlockEnd
            | LonghandId::MarginInlineStart
            | LonghandId::MarginInlineEnd
    );
    // CSSOM §4.2: margins resolve to their used value whenever the element has a
    // layout box, including `auto` margins (e.g. `margin: 0 auto` centering).
    // https://drafts.csswg.org/cssom/#resolved-value
    let is_auto_margin = is_margin && value == "auto";
    if !(is_size || is_auto_margin || value.contains('%'))
        || (is_margin && !cx.layout_margin_available)
    {
        return None;
    }

    use style_traits::ToCss as _;
    type CLen = ::style::values::computed::Length;
    let px = |v: f32| CLen::new(if v.is_nan() { 0.0 } else { v }).to_css_string();
    let tree = doc.layout.fragments();
    let &frag_id = tree.fragments_for_node(node).first()?;
    let fragment = tree.get(frag_id)?;
    let border_rect = fragment.border_rect;
    let padding = fragment.padding(tree);
    let border = fragment.border(tree);
    let margin = fragment.margin(tree);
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
    let margin_at = |side: LogicalSide| -> f32 {
        match side.to_physical(wm) {
            PhysicalSide::Top => margin.top,
            PhysicalSide::Right => margin.right,
            PhysicalSide::Bottom => margin.bottom,
            PhysicalSide::Left => margin.left,
        }
    };
    let padding_at = |side: LogicalSide| -> f32 {
        match side.to_physical(wm) {
            PhysicalSide::Top => padding.top,
            PhysicalSide::Right => padding.right,
            PhysicalSide::Bottom => padding.bottom,
            PhysicalSide::Left => padding.left,
        }
    };
    Some(match id {
        LonghandId::Width => px(used_width),
        LonghandId::Height => px(used_height),
        LonghandId::InlineSize => px(if logical_vertical {
            used_height
        } else {
            used_width
        }),
        LonghandId::BlockSize => px(if logical_vertical {
            used_width
        } else {
            used_height
        }),
        LonghandId::MarginTop => px(margin.top),
        LonghandId::MarginRight => px(margin.right),
        LonghandId::MarginBottom => px(margin.bottom),
        LonghandId::MarginLeft => px(margin.left),
        LonghandId::MarginBlockStart => px(margin_at(LogicalSide::BlockStart)),
        LonghandId::MarginBlockEnd => px(margin_at(LogicalSide::BlockEnd)),
        LonghandId::MarginInlineStart => px(margin_at(LogicalSide::InlineStart)),
        LonghandId::MarginInlineEnd => px(margin_at(LogicalSide::InlineEnd)),
        LonghandId::PaddingTop => px(padding.top),
        LonghandId::PaddingRight => px(padding.right),
        LonghandId::PaddingBottom => px(padding.bottom),
        LonghandId::PaddingLeft => px(padding.left),
        LonghandId::PaddingBlockStart => px(padding_at(LogicalSide::BlockStart)),
        LonghandId::PaddingBlockEnd => px(padding_at(LogicalSide::BlockEnd)),
        LonghandId::PaddingInlineStart => px(padding_at(LogicalSide::InlineStart)),
        LonghandId::PaddingInlineEnd => px(padding_at(LogicalSide::InlineEnd)),
        _ => unreachable!(),
    })
}

fn containing_block_size(doc: &WaveDoc, node: NodeId) -> Option<(f32, f32)> {
    use wave_layout::style_extract::PositionKind;
    let tree = doc.layout.fragments();
    let boxes = doc.layout.boxes();
    let fragment = tree.get(*tree.fragments_for_node(node).first()?)?;
    let parent = tree.get(fragment.parent?)?;
    let oof = boxes.style(fragment.box_id).is_some_and(|style| {
        matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
    });
    let rect = if oof {
        parent.padding_rect(tree)
    } else {
        parent.content_rect(tree)
    };
    Some((rect.width.max(0.0), rect.height.max(0.0)))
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

fn box_edge_side(id: LonghandId, wm: WritingMode) -> Option<PhysicalSide> {
    match id {
        LonghandId::MarginTop | LonghandId::PaddingTop => Some(PhysicalSide::Top),
        LonghandId::MarginRight | LonghandId::PaddingRight => Some(PhysicalSide::Right),
        LonghandId::MarginBottom | LonghandId::PaddingBottom => Some(PhysicalSide::Bottom),
        LonghandId::MarginLeft | LonghandId::PaddingLeft => Some(PhysicalSide::Left),
        LonghandId::MarginBlockStart | LonghandId::PaddingBlockStart => {
            Some(LogicalSide::BlockStart.to_physical(wm))
        }
        LonghandId::MarginBlockEnd | LonghandId::PaddingBlockEnd => {
            Some(LogicalSide::BlockEnd.to_physical(wm))
        }
        LonghandId::MarginInlineStart | LonghandId::PaddingInlineStart => {
            Some(LogicalSide::InlineStart.to_physical(wm))
        }
        LonghandId::MarginInlineEnd | LonghandId::PaddingInlineEnd => {
            Some(LogicalSide::InlineEnd.to_physical(wm))
        }
        _ => None,
    }
}

fn is_margin_longhand(id: LonghandId) -> bool {
    matches!(
        id,
        LonghandId::MarginTop
            | LonghandId::MarginRight
            | LonghandId::MarginBottom
            | LonghandId::MarginLeft
            | LonghandId::MarginBlockStart
            | LonghandId::MarginBlockEnd
            | LonghandId::MarginInlineStart
            | LonghandId::MarginInlineEnd
    )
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
    let tree = doc.layout.fragments();
    let &frag_id = tree.fragments_for_node(node).first()?;
    let axes = tree.get(frag_id)?.anchor_zero_axes();
    let bit = if horizontal { 1 } else { 2 };
    (axes & bit != 0).then(|| "0px".to_string())
}

fn resolved_box_edge(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
    id: LonghandId,
    cx: &LonghandContext,
) -> Option<String> {
    use style_traits::ToCss as _;
    type CLen = ::style::values::computed::Length;
    let wm = WritingMode::new(styles.get_inherited_box());
    let side = box_edge_side(id, wm)?;
    let (width, height) = containing_block_size(doc, node)?;
    let basis = if wm.is_vertical() { height } else { width };
    let px = if is_margin_longhand(id) {
        if !cx.layout_margin_available {
            return None;
        }
        let margin = styles.get_margin();
        let value = match side {
            PhysicalSide::Top => &margin.margin_top,
            PhysicalSide::Right => &margin.margin_right,
            PhysicalSide::Bottom => &margin.margin_bottom,
            PhysicalSide::Left => &margin.margin_left,
        };
        resolve_margin_px(value, basis)?
    } else {
        let padding = styles.get_padding();
        let value = match side {
            PhysicalSide::Top => &padding.padding_top.0,
            PhysicalSide::Right => &padding.padding_right.0,
            PhysicalSide::Bottom => &padding.padding_bottom.0,
            PhysicalSide::Left => &padding.padding_left.0,
        };
        resolve_lp_px(value, basis)?.max(0.0)
    };
    Some(CLen::new(px).to_css_string())
}

/// Resolve a definite `width` or `height` against the containing block, keeping sub-pixel
/// values that rounded fragment geometry loses.
fn resolved_definite_axis(
    doc: &WaveDoc,
    node: NodeId,
    styles: &::style::properties::ComputedValues,
    horizontal: bool,
) -> Option<f32> {
    use ::style::values::computed::length_percentage::Unpacked;
    use ::style::values::computed::{MaxSize, Size};
    let pos = styles.get_position();
    let size = if horizontal { &pos.width } else { &pos.height };
    let Size::LengthPercentage(lp) = size else {
        return None;
    };
    if !horizontal {
        match lp.0.unpack() {
            Unpacked::Length(_) => {}
            Unpacked::Calc(calc)
                if calc.resolve(Length::new(0.0)).px() == calc.resolve(Length::new(1.0)).px() => {}
            _ => return None,
        }
    }
    if horizontal {
        let tree = doc.layout.fragments();
        let grid_item = tree
            .fragments_for_node(node)
            .first()
            .copied()
            .and_then(|id| tree.get(id))
            .and_then(|fragment| fragment.parent)
            .and_then(|parent| tree.get(parent))
            .is_some_and(|parent| matches!(parent.payload(), FragmentPayload::Grid(_)));
        if grid_item {
            let depends_on_basis = match lp.0.unpack() {
                Unpacked::Percentage(_) => true,
                Unpacked::Calc(calc) => {
                    calc.resolve(Length::new(0.0)).px() != calc.resolve(Length::new(100.0)).px()
                }
                _ => false,
            };
            if depends_on_basis {
                return None;
            }
        }
    }
    let (width, height) = containing_block_size(doc, node)?;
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

fn definite_min(size: &::style::values::computed::Size, basis: f32) -> Option<f32> {
    use ::style::values::computed::Size;
    match size {
        Size::LengthPercentage(lp) => resolve_lp_px(&lp.0, basis).map(|value| value.max(0.0)),
        Size::Auto => Some(0.0),
        _ => None,
    }
}

fn definite_max(size: &::style::values::computed::MaxSize, basis: f32) -> Option<f32> {
    use ::style::values::computed::MaxSize;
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
    if !matches!(
        id,
        LonghandId::MinWidth
            | LonghandId::MinHeight
            | LonghandId::MinInlineSize
            | LonghandId::MinBlockSize
    ) {
        return None;
    }
    if layout_parent_is_flex_or_grid(doc, node) {
        return None;
    }
    Some("0px".to_string())
}

fn layout_parent_is_flex_or_grid(doc: &WaveDoc, node: NodeId) -> bool {
    let tree = doc.layout.fragments();
    let Some(&frag_id) = tree.fragments_for_node(node).first() else {
        return false;
    };
    let Some(fragment) = tree.get(frag_id) else {
        return false;
    };
    let boxes = doc.layout.boxes();
    let Some(parent) = boxes.get(fragment.box_id).and_then(|b| b.parent) else {
        return false;
    };
    boxes.style(parent).is_some_and(|style| {
        matches!(
            style.display,
            DisplayMode::Flex
                | DisplayMode::InlineFlex
                | DisplayMode::Grid
                | DisplayMode::InlineGrid
        )
    })
}

/// Typed OM's `computed` alternative for `text-decoration-color`, when the shorthand differs.
fn unresolved_alternative(
    styles: &::style::properties::ComputedValues,
    id: LonghandId,
    value: &str,
) -> Option<String> {
    if id != LonghandId::TextDecorationColor {
        return None;
    }
    let mut alternative = String::new();
    let mut ctx = ::style::values::resolved::Context {
        style: styles,
        for_property: ::style::properties::PropertyId::NonCustom(
            ShorthandId::TextDecoration.into(),
        ),
        current_longhand: None,
    };
    match styles.computed_or_resolved_value(id, Some(&mut ctx), &mut alternative) {
        Ok(()) if alternative != value => Some(alternative),
        _ => None,
    }
}

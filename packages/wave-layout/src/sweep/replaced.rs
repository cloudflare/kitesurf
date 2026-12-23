// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size, intrinsic widths and baselines of replaced boxes and form controls, from the DOM and
//! their style, without a box tree. The old engine stays the reference.

use wave_dom::{Document, NaturalSize, NodeId};
use wave_text::TextContext;

use crate::box_tree::BoxMetadata;
use crate::context::ConstraintSpace;
use crate::fc::replaced_oof;
use crate::geometry::PhysicalSize;
use crate::style_extract::BoxStyle;

/// Why a replaced box has no size from the DOM and its style alone.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Refusal {
    /// No element to read the size from.
    NoNode,
    /// The text of the field and the room for it decide the size.
    SizedByText,
}

/// Whether the element makes a replaced box, as the box builder decides it.
pub(super) fn is_replaced(doc: &Document, node: NodeId, style: &BoxStyle) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let listbox = crate::box_builder::listbox_rows(doc, node, el).is_some();
    crate::box_builder::box_kind_for_element(doc, node, el, style.display, listbox)
        == Some(crate::box_tree::BoxKind::Replaced)
}

/// Natural dimensions, ratio and control data of a replaced element from the DOM and its style.
pub(super) fn meta(
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    text: &mut TextContext,
) -> Result<BoxMetadata, Refusal> {
    let el = doc.element(node).ok_or(Refusal::NoNode)?;
    if replaced_oof::sizes_itself_by_text(doc, node) {
        return Err(Refusal::SizedByText);
    }
    let mut meta = BoxMetadata {
        col_span: 1,
        row_span: 1,
        ..BoxMetadata::default()
    };
    crate::box_builder::populate_replaced_metadata(
        doc,
        node,
        el,
        &mut meta,
        style,
        Some(&text.fonts),
    );
    Ok(replaced_oof::control_metadata_of(
        Some(doc),
        Some(node),
        style,
        meta,
        false,
        text,
    ))
}

/// Natural size of the image that replaces the marker of the list item `item`.
pub(super) fn marker_natural(doc: &Document, item: NodeId) -> Option<NaturalSize> {
    doc.with_computed_style(item, |cv| crate::box_builder::marker_image_size(doc, cv))
        .flatten()
}

/// Metadata of a `list-style-image` marker box, which has no element of its own.
pub(super) fn marker_meta(
    style: &BoxStyle,
    natural: NaturalSize,
    text: &mut TextContext,
) -> BoxMetadata {
    let meta = BoxMetadata {
        natural_width: natural.width,
        natural_height: natural.height,
        aspect_ratio: natural.aspect_ratio,
        col_span: 1,
        row_span: 1,
        ..BoxMetadata::default()
    };
    replaced_oof::control_metadata_of(None, None, style, meta, true, text)
}

/// The border box size of a replaced box at `space`, as `layout_replaced` works it out: the used
/// size of an item when the container gives one, and its own size otherwise.
pub(super) fn size(style: &BoxStyle, meta: &BoxMetadata, space: &ConstraintSpace) -> PhysicalSize {
    if space.used_inline.is_some() || space.used_block.is_some() {
        replaced_oof::used_replaced_size(style, meta, space)
    } else {
        replaced_oof::resolve_replaced_size(style, meta, space)
    }
}

/// Whether the box fills its container because nothing but a ratio says how big it is.
pub(super) fn fills_available(style: &BoxStyle, meta: &BoxMetadata) -> bool {
    replaced_oof::fills_available(style, meta)
}

/// The min-content and max-content inline sizes of a replaced box.
pub(super) fn intrinsic(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> (f32, f32) {
    let sizes = replaced_oof::measure_replaced_of(style, meta, space);
    (sizes.min_content, sizes.max_content)
}

/// First and last baseline of a replaced box from its border box top. Only controls have a
/// baseline of their own; another replaced box has none and sits on its block end.
pub(super) fn baselines(
    doc: Option<&Document>,
    node: Option<NodeId>,
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
    text: &mut TextContext,
) -> (Option<f32>, Option<f32>) {
    replaced_oof::replaced_baselines(doc, node, style, meta, space, text)
}

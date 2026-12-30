//! Style flags and transforms applied to a laid out fragment.

use super::LayoutCtx;
use crate::box_tree::{is_inline_level_box, BoxKind, StyleId};
use crate::fragment::FragmentTree;
use crate::style_extract::{BoxStyle, PositionKind};
use crate::FragmentId;

/// Resolve a deferred transform and store the transform and perspective of a fragment.
#[cold]
#[inline(never)]
fn apply_transform_style_flags(
    fragments: &mut FragmentTree,
    style: &BoxStyle,
    frag_id: FragmentId,
) {
    if style.display.is_ruby_part() {
        if style.has_transform() {
            if let Some(fragment) = fragments.get(frag_id) {
                style.resolve_deferred_transform(
                    fragment.border_rect.width,
                    fragment.border_rect.height,
                );
            }
        }
        return;
    }
    if style.has_transform() {
        if let Some(fragment) = fragments.get(frag_id) {
            style.resolve_deferred_transform(
                fragment.border_rect.width,
                fragment.border_rect.height,
            );
        }
        let origin = style.transform_origin_pct();
        fragments.set_transform(frag_id, style.transform(), origin);
        fragments.set_perspective_transform(frag_id, style.transform_perspective(), origin);
        return;
    }
    if fragments.has_transforms() {
        fragments.set_transform(frag_id, None, [0.5, 0.5]);
    }
    if fragments.has_perspective() {
        fragments.set_perspective_transform(frag_id, None, [0.5, 0.5]);
    }
}

impl<'a> LayoutCtx<'a> {
    #[inline(never)]
    pub(super) fn apply_style_flags_of(
        &mut self,
        style_id: StyleId,
        node_id: Option<wave_dom::NodeId>,
        kind: BoxKind,
        frag_id: FragmentId,
    ) {
        let style: &BoxStyle = self.boxes.style_by_id(style_id);
        apply_transform_style_flags(self.fragments, style, frag_id);
        let element_name = node_id
            .zip(self.doc)
            .and_then(|(node_id, doc)| doc.element(node_id).map(|el| &**doc.tag_name(el)));
        let is_body = element_name == Some("body");
        let fixed = style.position == PositionKind::Fixed;
        let offset_root = fixed || is_body || element_name == Some("html");
        let table_part = matches!(
            kind,
            BoxKind::TableCell | BoxKind::Table | BoxKind::TableRow
        );
        let inline_level = is_inline_level_box(kind, style.display);
        if let Some(fragment) = self.fragments.get_mut(frag_id) {
            fragment.set_visibility_hidden(style.visibility_hidden());
            fragment.set_pointer_events_none(style.pointer_events_none());
            fragment.set_skips_contents(style.skips_contents());
            fragment.set_offset_root(offset_root);
            fragment.set_is_body(is_body);
            fragment.set_table_part(table_part);
            fragment.set_fixed_position(fixed);
            fragment.set_inline_level(inline_level);
        }
        self.fragments.set_fixed_cb(frag_id, style.is_fixed_cb());
    }
}

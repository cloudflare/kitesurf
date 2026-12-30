// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restyles that need no layout. Boxes and fragments only hold what layout reads from a style,
//! and paint takes colors and the like from the document.

use style::properties::ComputedValues;
use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

use crate::box_tree::BoxKind;
use crate::style_extract::{extract_box_style, paints_own_box, BoxStyle, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

/// What a restyle of an element changes in its boxes and fragments. `Opacity` only changes the
/// stacking context of its own box, which `LayoutEngine::restyle` can update in place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestyleEffect {
    None,
    Opacity,
    Layout,
}

impl RestyleEffect {
    /// Compare everything that layout reads from the two styles, except whether an inline element
    /// paints a box. `LayoutEngine::is_resized_by_paint` tells for which ones that matters.
    pub fn between(old: &ComputedValues, new: &ComputedValues) -> Self {
        if std::ptr::eq(old, new) {
            return Self::None;
        }
        let (old_box, new_box) = (extract_box_style(old), extract_box_style(new));
        let reads_other = old.get_box().appearance != new.get_box().appearance
            || old.get_inherited_box().visibility != new.get_inherited_box().visibility;
        if reads_other {
            return Self::Layout;
        }
        if is_same_style(&old_box, &new_box) {
            return Self::None;
        }
        // An inline element has no fragment of its own, and its lines hold copies of the opacity.
        // Those are not worth a search, so it takes a layout.
        let is_inline = new_box.display.is_inline_element();
        if !is_inline && is_same_style(&old_box.with_opacity_of(&new_box), &new_box) {
            Self::Opacity
        } else {
            Self::Layout
        }
    }
}

/// Compares every field directly, which also covers the deferred transforms that wait for the
/// size of the box. Hashing both styles first would only repeat that comparison.
pub(crate) fn is_same_style(a: &BoxStyle, b: &BoxStyle) -> bool {
    a == b
}

/// Everything besides the document's content and styles that a layout depends on. A layout with
/// other inputs can build another tree although no node is dirty.
#[derive(Debug, PartialEq)]
pub(crate) struct LayoutInputs {
    viewport: (f32, f32),
    is_quirky: bool,
    pub(crate) is_terminal: bool,
    style_epoch: u32,
    font_generation: u32,
    round_grid: Option<(f32, f32)>,
    inline_keep_extent: Option<(f32, f32)>,
    inline_eviction_disabled: bool,
}

struct Fade {
    fragment: FragmentId,
    box_id: BoxId,
    style: BoxStyle,
    stacks: bool,
}

impl LayoutEngine {
    pub(crate) fn inputs(&self, doc: &Document, text: &TextContext) -> LayoutInputs {
        let viewport = self.page_viewport(doc);
        LayoutInputs {
            viewport: (viewport.width, viewport.height),
            is_quirky: doc.quirks_mode() == style::context::QuirksMode::Quirks,
            is_terminal: doc.is_terminal_mode(),
            style_epoch: doc.layout_style_epoch(),
            font_generation: text.fonts.generation(),
            round_grid: self.round_grid,
            inline_keep_extent: self.inline_keep_extent,
            inline_eviction_disabled: self.inline_eviction_disabled,
        }
    }

    /// Whether the rects of `node` change because it starts or stops to paint a box. Only an inline
    /// element with a child that reaches over its own box reports another rect then.
    pub fn is_resized_by_paint(
        &self,
        node: NodeId,
        old: &ComputedValues,
        new: &ComputedValues,
    ) -> bool {
        self.fragments.is_wide_span(node)
            && paints_own_box(old) != paints_own_box(new)
            && extract_box_style(new).joins_children()
    }

    /// Finish a restyle without a layout, or return false if it needs one. The caller has checked
    /// that every layout-dirty node has no `RestyleEffect`, or `Opacity` and is in `faded`.
    pub fn restyle(&mut self, doc: &mut Document, text: &TextContext, faded: &[NodeId]) -> bool {
        let mut damage = doc.damage();
        damage.remove(Damage::PAINT);
        let is_current = self.fragments.root().is_some()
            && self.laid_out_with.as_ref() == Some(&self.inputs(doc, text));
        if !damage.is_empty()
            || !is_current
            || doc.has_unstyled_change()
            || self.auto_pending
            || self.auto_boxes_dirty
        {
            return false;
        }
        let fades = faded.iter().filter(|&&node| !is_hidden(doc, node));
        let fades: Option<Vec<Fade>> = fades.map(|&node| self.plan_fade(doc, node)).collect();
        let Some(fades) = fades else {
            return false;
        };
        self.fade(&fades);
        doc.clear_all_layout_dirty();
        true
    }

    /// Find the box of `node` and its style with the new opacity. `None` asks for a layout: the
    /// node has no single box, or its stacking context can change the order of other boxes.
    fn plan_fade(&self, doc: &Document, node: NodeId) -> Option<Fade> {
        let new = doc.with_computed_style(node, extract_box_style)?;
        let &[id] = self.fragments.fragments_for_node(node) else {
            return None;
        };
        let fragment = self.fragments.get(id)?;
        let box_node = self.boxes.get(fragment.box_id)?;
        let old = self.boxes.style(fragment.box_id)?;
        let style = old.with_opacity_of(&new);
        let parent = box_node.parent.and_then(|parent| self.boxes.get(parent));
        let is_item = parent.is_some_and(|node| matches!(node.kind, BoxKind::Flex | BoxKind::Grid));
        let stacks = style.creates_stacking_context(is_item);
        let is_known = box_node.node_id == Some(node)
            && old.creates_stacking_context(is_item) == fragment.is_stacking_context();
        let reorders = stacks != fragment.is_stacking_context()
            && style.position == PositionKind::Static
            && self.is_among_placed_boxes(id);
        (is_known && !reorders).then_some(Fade {
            fragment: id,
            box_id: fragment.box_id,
            style,
            stacks,
        })
    }

    /// Whether an out-of-flow box is a sibling of the fragment or of one around it. Layout orders
    /// such boxes among their siblings by the stacking contexts in them.
    fn is_among_placed_boxes(&self, id: FragmentId) -> bool {
        let is_placed = |id: FragmentId| {
            let box_id = self.fragments.get(id).map(|fragment| fragment.box_id);
            let node = box_id.and_then(|id| self.boxes.get(id));
            node.is_some_and(|node| {
                let position = self.boxes.style_by_id(node.style_id).position;
                !node.is_outside_marker()
                    && matches!(position, PositionKind::Absolute | PositionKind::Fixed)
            })
        };
        let parent = |id: FragmentId| self.fragments.get(id)?.parent;
        std::iter::successors(parent(id), |&id| parent(id))
            .any(|id| self.fragments.children(id).any(is_placed))
    }

    /// Update the boxes too, so that the next layout does not see an old style. The layouts that
    /// have the boxes in them stay valid, because their fragments are updated in place.
    fn fade(&mut self, fades: &[Fade]) {
        if !fades.is_empty() {
            self.places.take();
        }
        let mut restyled = Vec::with_capacity(fades.len());
        for fade in fades {
            let hash = fade.style.hash64();
            let known = self.boxes.find_style_with_hash(&fade.style, hash);
            let style = known.unwrap_or_else(|| {
                let style = fade.style.clone();
                self.boxes.push_style_hashed(style, hash)
            });
            restyled.push((fade.box_id, style));
        }
        for id in self.boxes.restyle_boxes(restyled) {
            self.cache.invalidate_box(id);
        }
        for fade in fades {
            if let Some(fragment) = self.fragments.get_mut(fade.fragment) {
                fragment.set_stacking_context(fade.stacks);
            }
        }
    }
}

fn is_hidden(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| cv.get_box().display.is_none())
        .unwrap_or(false)
}

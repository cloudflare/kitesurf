// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes of a `<fieldset>` with a rendered `<legend>`. The legend is no flex or grid item, so an
//! anonymous flex or grid container below it holds the rest of the content.

use wave_dom::element::ElementData;
use wave_dom::flat_tree::flat_children;
use wave_dom::NodeId;

use super::Builder;
use crate::box_tree::{BoxKind, BoxNode, StyleId};
use crate::style_extract::{AlignValue, BoxStyle, DisplayMode, FloatSide, GridTrackList, PositionKind};
use crate::BoxId;

fn is_out_of_flow(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        || style.float != FloatSide::None
}

impl Builder<'_> {
    /// The first `<legend>` child of the fieldset `node` that is in flow.
    #[inline(never)]
    pub(super) fn rendered_legend(&mut self, node: NodeId, el: &ElementData) -> Option<NodeId> {
        if !el.ns().is_html() || &**self.doc.tag_name(el) != "fieldset" {
            return None;
        }
        let doc = self.doc;
        flat_children(doc, node).into_iter().find(|&child| {
            let Some(el) = doc.element(child) else {
                return false;
            };
            if !el.ns().is_html() || &**doc.tag_name(el) != "legend" {
                return false;
            }
            let style = self.element_style(child, el).id;
            let style = self.tree.style_by_id(style);
            !matches!(style.display, DisplayMode::None | DisplayMode::Contents)
                && !is_out_of_flow(style)
        })
    }

    /// A fieldset is no table, whatever its `display` says.
    #[inline(never)]
    pub(super) fn fieldset_style(&mut self, el: &ElementData, base: StyleId) -> StyleId {
        let display = match self.tree.style_by_id(base).display {
            DisplayMode::Table => DisplayMode::FlowRoot,
            DisplayMode::InlineTable => DisplayMode::InlineBlock,
            _ => return base,
        };
        if !el.ns().is_html() || &**self.doc.tag_name(el) != "fieldset" {
            return base;
        }
        self.with_display(base, display)
    }

    /// The style of a rendered legend, which is always block-level.
    #[inline(never)]
    pub(super) fn legend_style(&mut self, base: StyleId) -> StyleId {
        let display = match self.tree.style_by_id(base).display {
            DisplayMode::Inline | DisplayMode::InlineBlock => DisplayMode::Block,
            DisplayMode::InlineFlex => DisplayMode::Flex,
            DisplayMode::InlineGrid => DisplayMode::Grid,
            DisplayMode::InlineTable => DisplayMode::Table,
            _ => return base,
        };
        self.with_display(base, display)
    }

    /// Whether the content of the element goes into a container of its own. A fieldset is never
    /// a subgrid, because its items are not in the box that is the grid item.
    pub(super) fn wraps_fieldset_content(
        &self,
        el: &ElementData,
        legend: Option<NodeId>,
        kind: BoxKind,
        style: StyleId,
    ) -> bool {
        let style = self.tree.style_by_id(style);
        let is_subgrid = |tracks: &GridTrackList| matches!(tracks, GridTrackList::Subgrid);
        match kind {
            BoxKind::Flex => legend.is_some(),
            BoxKind::Grid => {
                legend.is_some()
                    || (el.ns().is_html()
                        && &**self.doc.tag_name(el) == "fieldset"
                        && (is_subgrid(style.grid_template_columns())
                            || is_subgrid(style.grid_template_rows())))
            }
            _ => false,
        }
    }

    /// Style and kind of the box around the legend and the content of a flex or grid fieldset.
    #[inline(never)]
    pub(super) fn fieldset_frame(&mut self, base: StyleId) -> (StyleId, BoxKind) {
        let mut frame = self.tree.style_by_id(base).clone();
        let kind = match frame.display {
            DisplayMode::InlineFlex | DisplayMode::InlineGrid => BoxKind::InlineBlock,
            _ => BoxKind::Block,
        };
        frame.display = match kind {
            BoxKind::InlineBlock => DisplayMode::InlineBlock,
            _ => DisplayMode::FlowRoot,
        };
        frame.set_rare(|rare| rare.align_content = AlignValue::Normal);
        (self.tree.push_style(frame), kind)
    }

    /// Move the boxes on the stack from `mark` into an anonymous container of `kind`, all but
    /// the legend, which stays before it.
    #[inline(never)]
    pub(super) fn wrap_fieldset_content(
        &mut self,
        legend: Option<NodeId>,
        base: StyleId,
        kind: BoxKind,
        mark: usize,
    ) {
        let content = BoxStyle::for_fieldset_content(self.tree.style_by_id(base));
        let content = self.tree.push_style(content);
        let container = self.tree.alloc_box(BoxNode::new(kind, None, content));
        let children: Vec<BoxId> = self.child_stack.drain(mark..).collect();
        let mut kept = Vec::with_capacity(children.len());
        for child in children {
            let node = self.tree.get(child).and_then(|child| child.node_id);
            if node.is_some() && node == legend {
                self.child_stack.push(child);
            } else {
                kept.push(child);
            }
        }
        self.tree.append_children(container, kept);
        self.child_stack.push(container);
    }
}

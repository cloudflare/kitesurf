// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby box construction: wrap base and annotation children into ruby containers.

use super::Builder;
use crate::box_tree::{BoxKind, BoxNode, StyleId};
use crate::style_extract::{DisplayMode, FloatSide, PositionKind};
use crate::BoxId;

impl Builder<'_> {
    fn box_display(&self, id: BoxId) -> Option<DisplayMode> {
        self.tree.get(id).map(|node| {
            let style = self.tree.style_by_id(node.style_id);
            if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
                || style.float != FloatSide::None
            {
                DisplayMode::Block
            } else {
                style.display
            }
        })
    }

    fn is_br_box(&self, id: BoxId) -> bool {
        self.tree
            .get(id)
            .and_then(|node| node.node_id)
            .and_then(|node| self.doc.element(node))
            .is_some_and(|el| &*el.local_name == "br")
    }

    fn is_ruby_br_host(&self, id: BoxId) -> bool {
        self.tree
            .get(id)
            .and_then(|node| node.node_id)
            .and_then(|node| self.doc.element(node))
            .is_some_and(|el| matches!(&*el.local_name, "rb" | "rbc" | "rt" | "rtc"))
    }

    fn replace_ruby_br(&mut self, child: BoxId) -> BoxId {
        if self.is_br_box(child) {
            let style = self
                .tree
                .get(child)
                .map_or(StyleId::default(), |node| node.style_id);
            let text_style = self.text_style_for(style);
            return self.tree.alloc_synthetic_text(" ".to_owned(), text_style);
        }
        if !self.is_ruby_br_host(child) {
            return child;
        }
        let original: Vec<BoxId> = self.tree.children(child).collect();
        let rewritten: Vec<BoxId> = original
            .iter()
            .map(|&kid| self.replace_ruby_br(kid))
            .collect();
        if rewritten == original {
            return child;
        }
        let Some(node) = self.tree.get(child) else {
            return child;
        };
        let (kind, node_id, style_id, extra_idx, flags) = (
            node.kind,
            node.node_id,
            node.style_id,
            node.extra_idx,
            node.flags,
        );
        let mut fresh = BoxNode::new(kind, node_id, style_id);
        fresh.extra_idx = extra_idx;
        fresh.flags = flags;
        let new_id = self.tree.alloc_box(fresh);
        for kid in rewritten {
            self.tree.append_child(new_id, kid);
        }
        new_id
    }

    /// Split the children of a ruby into columns. Each annotation takes the content since the
    /// previous one as its base; content without an annotation stays ordinary inline content.
    pub(super) fn fixup_ruby_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
    ) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(children.len());
        let mut base = Vec::new();
        for child in children {
            let child = self.replace_ruby_br(child);
            if self.is_ruby_text(child) {
                let column = self.ruby_column(&base, child, style);
                base.clear();
                out.push(column);
            } else {
                base.push(child);
            }
        }
        out.extend(base);
        out
    }

    /// Give each annotation outside a ruby a column of its own, with an empty base.
    pub(super) fn wrap_orphan_annotations(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
    ) -> Vec<BoxId> {
        children
            .into_iter()
            .map(|child| {
                if self.is_ruby_text(child) {
                    self.ruby_column(&[], child, style)
                } else {
                    child
                }
            })
            .collect()
    }

    fn is_ruby_text(&self, id: BoxId) -> bool {
        self.box_display(id) == Some(DisplayMode::RubyText)
    }

    fn ruby_column(&mut self, content: &[BoxId], annotation: BoxId, style: StyleId) -> BoxId {
        let column = self.alloc_anonymous_display(BoxKind::Ruby, style, DisplayMode::Ruby);
        let base =
            self.alloc_anonymous_display(BoxKind::Inline, style, DisplayMode::RubyBaseContainer);
        for &child in content {
            self.tree.append_child(base, child);
        }
        self.tree.append_child(column, base);
        self.tree.append_child(column, annotation);
        column
    }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby box construction: wrap base and annotation children into ruby containers.

use super::Builder;
use crate::box_tree::{BoxKind, StyleId};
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

    fn is_collapsible_whitespace(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        if node.kind != BoxKind::Text {
            return false;
        }
        if !self
            .tree
            .style_by_id(node.style_id)
            .white_space
            .collapses_spaces()
        {
            return false;
        }
        node.node_id
            .and_then(|n| self.doc.text(n))
            .is_some_and(|text| {
                text.chars()
                    .all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'))
            })
    }

    fn run_is_collapsible_whitespace(&self, run: &[BoxId]) -> bool {
        !run.is_empty() && run.iter().all(|&id| self.is_collapsible_whitespace(id))
    }

    fn is_out_of_flow(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        let style = self.tree.style_by_id(node.style_id);
        matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            || style.float != FloatSide::None
    }

    pub(super) fn fixup_ruby_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
    ) -> Vec<BoxId> {
        let mut flow = Vec::with_capacity(children.len());
        let mut out_of_flow = Vec::new();
        for &child in &children {
            if self.is_out_of_flow(child) {
                out_of_flow.push(child);
            } else {
                flow.push(child);
            }
        }
        let mut kept: Vec<BoxId> = Vec::with_capacity(flow.len());
        let mut seen_annotation = false;
        let mut index = 0usize;
        while index < flow.len() {
            if self.box_display(flow[index]) == Some(DisplayMode::RubyText) {
                kept.push(flow[index]);
                seen_annotation = true;
                index += 1;
                continue;
            }
            let start = index;
            while index < flow.len() && self.box_display(flow[index]) != Some(DisplayMode::RubyText)
            {
                index += 1;
            }
            let run = &flow[start..index];
            if seen_annotation && self.run_is_collapsible_whitespace(run) {
                continue;
            }
            kept.extend_from_slice(run);
        }
        let mut out = Vec::new();
        let mut index = 0usize;
        while index < kept.len() {
            let base_start = index;
            while index < kept.len() && self.box_display(kept[index]) != Some(DisplayMode::RubyText)
            {
                index += 1;
            }
            let annotations_start = index;
            while index < kept.len() && self.box_display(kept[index]) == Some(DisplayMode::RubyText)
            {
                index += 1;
            }
            if base_start == index {
                break;
            }
            let base_container = self.alloc_anonymous_display(
                BoxKind::Inline,
                style,
                DisplayMode::RubyBaseContainer,
            );
            if base_start < annotations_start {
                let base =
                    self.alloc_anonymous_display(BoxKind::Inline, style, DisplayMode::RubyBase);
                for &child in &kept[base_start..annotations_start] {
                    self.tree.append_child(base, child);
                }
                self.tree.append_child(base_container, base);
            }
            out.push(base_container);
            if annotations_start < index {
                let text_container = self.alloc_anonymous_display(
                    BoxKind::Inline,
                    style,
                    DisplayMode::RubyTextContainer,
                );
                for &child in &kept[annotations_start..index] {
                    self.tree.append_child(text_container, child);
                }
                out.push(text_container);
            }
        }
        out.extend(out_of_flow);
        out
    }
}

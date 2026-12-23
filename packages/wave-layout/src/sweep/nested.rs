// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Complete a formatting context without moving the outer walk's cursor.

use std::collections::BTreeMap;

use wave_dom::NodeId;

use super::{Records, Sweep};
use crate::sweep::flow::{resolve, Used, FRAME_PLACED};
use crate::sweep::island::{Island, Reason, REASONS};
use crate::sweep::styles::is_special;
use crate::style_extract::DisplayMode;

#[derive(Debug, Default)]
pub(in crate::sweep) struct Stats {
    handled: usize,
    leaves: BTreeMap<&'static str, usize>,
}

impl Stats {
    pub(in crate::sweep) fn json(&self) -> String {
        format!(",\"nested\":{},\"leaves\":{:?}", self.handled, self.leaves)
    }
}

#[derive(Clone, Copy)]
struct Mark {
    block: u32,
    paragraph: u32,
    positioned: usize,
}

impl Records {
    fn mark(&self) -> Mark {
        Mark {
            block: self.blocks.len(),
            paragraph: self.paragraphs.len(),
            positioned: self.positioned.len(),
        }
    }

    fn rollback(&mut self, mark: Mark) {
        self.blocks.truncate(mark.block);
        self.paragraphs.truncate(mark.paragraph);
        self.positioned.truncate(mark.positioned);
    }
}

impl Sweep<'_, '_> {
    pub(in crate::sweep) fn inline_block(&mut self, node: NodeId, style: Option<u32>) {
        if self.depth != 0
            || !style
                .is_some_and(|id| self.styles.get(id).style.display == DisplayMode::InlineBlock)
        {
            return;
        }
        let Some(parent) = self.state.frames.last() else {
            return;
        };
        let parent = parent.record;
        let old = self.islands.block(node, Reason::Atomic);
        self.outer(parent, node, &old);
    }

    pub(in crate::sweep) fn outer(&mut self, parent: u32, node: NodeId, old: &Island) {
        let layout = self.islands.layout;
        let fragment = layout
            .fragment_of(node)
            .and_then(|id| layout.fragments.get(id));
        let style = self.doc.element(node).and_then(|el| self.styles.of(el));
        let (Some(fragment), Some(style)) = (fragment, style) else {
            self.push_island_at(parent, node, old);
            return;
        };
        let padding = fragment.padding(layout.fragments);
        let border = fragment.border(layout.fragments);
        let own = &self.styles.get(style).style;
        let mut used = resolve(own, old.rect.width, None);
        used.edge_left = border.left + padding.left;
        used.edge_top = border.top + padding.top;
        used.edges_x = padding.left + padding.right + border.left + border.right;
        used.edges_y = padding.top + padding.bottom + border.top + border.bottom;
        used.width = (old.rect.width - used.edges_x).max(0.0);
        let positioned = self.styles.get(style).role == crate::sweep::styles::Role::OutOfFlow;
        let stretched = positioned && !own.inset[0].is_auto() && !own.inset[2].is_auto();
        used.height = (!own.height.is_auto() || stretched)
            .then_some((old.rect.height - used.edges_y).max(0.0));
        match self.nested(node, style, parent, used) {
            Ok(record) => {
                if let Some(root) = self.records.blocks.get_mut(record) {
                    root.x = old.rect.x;
                    root.y = old.rect.y;
                    root.width = old.rect.width;
                }
            }
            Err(reason) => {
                *self.records.stats.leaves.entry(reason).or_default() += 1;
                self.push_island_at(parent, node, old);
            }
        }
    }

    fn nested(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
    ) -> Result<u32, &'static str> {
        let own = &self.styles.get(style).style;
        if self.doc.element(node).is_none_or(is_special) {
            return Err("special");
        }
        if !matches!(
            own.display,
            DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::InlineBlock
        ) || own.is_multicol()
            || own.writing_mode.is_vertical()
            || own.has_size_containment()
            || own.skips_contents()
            || own.aspect_ratio.is_some()
            || own.line_clamp.is_some()
        {
            return Err("style");
        }
        let mark = self.records.mark();
        let saved = std::mem::replace(&mut self.state.frames, self.pool.pop().unwrap_or_default());
        self.depth += 1;
        self.start_at(node, style, parent, used);
        while self.refusal.is_none() {
            let Some(frame) = self.state.frames.last() else {
                break;
            };
            match frame.next {
                Some(next) => self.visit(next),
                None => self.close(),
            }
        }
        self.depth -= 1;
        self.state.frames.clear();
        self.pool
            .push(std::mem::replace(&mut self.state.frames, saved));
        if let Some(reason) = self.refusal.take() {
            self.records.rollback(mark);
            return Err(REASONS[reason as usize].1);
        }
        self.records.stats.handled += 1;
        Ok(mark.block)
    }

    fn start_at(&mut self, node: NodeId, style: u32, parent: u32, used: Used) {
        let index = self.build_frame(node, style, used, parent, true);
        self.state.frames[index].flags |= FRAME_PLACED;
        self.start_generated(index);
    }
}
